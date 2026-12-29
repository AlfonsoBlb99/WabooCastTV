use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{HeaderMap, Uri};
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::capabilities::VideoCaps;
use crate::playback::{
    self, PlaybackCommand, PlaybackReport, PlaybackState, PlaybackStateEvent, PlaybackStateStore,
};
use crate::queue::{QueueEvent, QueueSnapshot};
use crate::subtitles::{SubtitleEvent, SubtitleSelection, SubtitleSource};
use crate::{
    apply_series_preferences, cleanup_removed_item, is_ass_source, is_watched_95, preferred_audio,
    record_audio_preference, record_subtitle_preference, AppState,
};

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsClientMessage {
    Command {
        command_id: String,
        command: PlaybackCommand,
    },
    CommandAck {
        command_id: String,
    },
    Select {
        id: String,
    },
    Next,
    Prev,
    Ended {
        id: String,
    },
    SubtitleSet {
        enabled: bool,
        #[serde(default)]
        source: Option<SubtitleSource>,
        #[serde(default)]
        burn_in: bool,
    },
    PlaybackReport {
        playing: bool,
        buffering: bool,
        position_ms: u64,
        duration_ms: u64,
        speed: f32,
        volume: u8,
        #[serde(default)]
        current_id: Option<String>,
        #[serde(default)]
        audio_track: usize,
    },
    PlaybackPause,
    PlaybackResume,
    PlaybackToggle,
    Seek {
        position_ms: u64,
    },
    SeekRelative {
        delta_ms: i64,
    },
    SetSpeed {
        speed: f32,
    },
    SetVolume {
        volume: u8,
    },
    SetAudioTrack {
        media_id: Option<String>,
        track_index: usize,
    },
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WsErrorEvent<'a> {
    Error { message: &'a str },
}

fn is_player_ws_query(query: Option<&str>) -> bool {
    query
        .map(|q| {
            q.split('&')
                .any(|pair| pair == "role=player" || pair == "client=android")
        })
        .unwrap_or(false)
}

struct WsSessionGuard {
    playback: PlaybackStateStore,
    is_player: bool,
}

impl WsSessionGuard {
    fn new(playback: PlaybackStateStore, is_player: bool) -> Self {
        if is_player {
            let count = playback.register_player(true);
            println!("Android TV client connected via WebSocket (active players: {count})");
        } else {
            println!("WebSocket client connected (role: controller)");
        }
        Self {
            playback,
            is_player,
        }
    }

    fn promote_to_player(&mut self) {
        if !self.is_player {
            self.is_player = true;
            let count = self.playback.register_player(false);
            println!("Android TV client registered via playback report (active players: {count})");
        }
    }
}

impl Drop for WsSessionGuard {
    fn drop(&mut self) {
        if self.is_player {
            let remaining = self.playback.unregister_player();
            println!("Android TV client disconnected (active players: {remaining})");
        } else {
            println!("WebSocket client disconnected (role: controller)");
        }
    }
}

pub(super) async fn ws_handler(
    ws: WebSocketUpgrade,
    uri: Uri,
    headers: HeaderMap,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let is_player = is_player_ws_query(uri.query());
    let current_only = is_player
        && uri
            .query()
            .is_some_and(|q| q.split('&').any(|pair| pair == "queue=current"));
    let caps = VideoCaps::from_headers(&headers);
    ws.on_upgrade(move |socket| handle_socket(socket, state, is_player, current_only, caps))
}

// A stalled peer must not indefinitely retain its player session.
async fn send_ws_text(socket: &mut WebSocket, text: String) -> bool {
    matches!(
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            socket.send(Message::Text(text.into())),
        )
        .await,
        Ok(Ok(()))
    )
}

async fn send_queue_state(
    state: &AppState,
    socket: &mut WebSocket,
    mut snapshot: QueueSnapshot,
    current_only: bool,
    caps: Option<&VideoCaps>,
) -> bool {
    // Bind audio to its episode so a separate command cannot overtake the queue.
    snapshot.audio_track = snapshot
        .current_id
        .as_deref()
        .map(|id| preferred_audio(state, id));
    if current_only {
        snapshot.items = snapshot
            .items
            .iter()
            .filter(|item| snapshot.current_id.as_ref() == Some(&item.id))
            .cloned()
            .collect();
    }
    if let Some(caps) = caps {
        caps.apply_to_queue(&mut snapshot);
    }
    let Ok(text) = serde_json::to_string(&QueueEvent::QueueState { queue: snapshot }) else {
        return false;
    };
    send_ws_text(socket, text).await
}

async fn send_subtitle_state(socket: &mut WebSocket, selection: SubtitleSelection) -> bool {
    let Ok(text) = serde_json::to_string(&SubtitleEvent::SubtitleState {
        subtitle: selection,
    }) else {
        return false;
    };
    send_ws_text(socket, text).await
}

async fn send_playback_state(socket: &mut WebSocket, playback: PlaybackState) -> bool {
    let Ok(text) = serde_json::to_string(&PlaybackStateEvent::PlaybackState { playback }) else {
        return false;
    };
    send_ws_text(socket, text).await
}

async fn send_playback_command(socket: &mut WebSocket, cmd: PlaybackCommand) -> bool {
    let Ok(text) = serde_json::to_string(&cmd) else {
        return false;
    };
    send_ws_text(socket, text).await
}

async fn send_ws_error(socket: &mut WebSocket, message: &str) -> bool {
    let Ok(text) = serde_json::to_string(&WsErrorEvent::Error { message }) else {
        return false;
    };
    send_ws_text(socket, text).await
}

async fn handle_socket(
    mut socket: WebSocket,
    state: AppState,
    is_player: bool,
    current_only: bool,
    caps: Option<VideoCaps>,
) {
    let queue = state.queue.clone();
    let subtitles = state.subtitles.clone();
    let playback = state.playback.clone();
    let mut session_guard = WsSessionGuard::new(playback.clone(), is_player);
    // Subscribe before taking initial snapshots so no broadcast update is missed.
    let mut queue_rx = queue.subscribe();
    let mut sub_rx = subtitles.subscribe();
    let mut playback_state_rx = playback.subscribe_state();
    let mut playback_cmd_rx = playback.subscribe_commands();
    let init_queue = queue.snapshot();
    let mut last_sent_queue_rev = init_queue.revision;
    if !send_queue_state(&state, &mut socket, init_queue, current_only, caps.as_ref()).await {
        return;
    }
    if !send_subtitle_state(&mut socket, subtitles.selection()).await {
        return;
    }
    if !send_playback_state(&mut socket, playback.snapshot()).await {
        return;
    }

    let mut shutdown = state.auth.shutdown_listener();
    let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(2));
    heartbeat.tick().await;
    let mut last_seen = tokio::time::Instant::now();
    loop {
        tokio::select! {
            _ = async { let _ = shutdown.wait_for(|requested| *requested).await; } => {
                let _ = socket.send(Message::Close(Some(axum::extract::ws::CloseFrame {
                    code: 4001,
                    reason: "Server stopped".into(),
                }))).await;
                break;
            }
            _ = heartbeat.tick(), if session_guard.is_player => {
                if last_seen.elapsed().as_secs() >= 5 ||
                    !matches!(tokio::time::timeout(std::time::Duration::from_secs(1), socket.send(Message::Ping(Default::default()))).await, Ok(Ok(()))) {
                    break;
                }
            }
            broadcast_res = queue_rx.recv() => {
                match broadcast_res {
                    Ok(snapshot) => {
                        if snapshot.revision <= last_sent_queue_rev {
                            continue;
                        }
                        last_sent_queue_rev = snapshot.revision;
                        if !send_queue_state(&state, &mut socket, snapshot, current_only, caps.as_ref()).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        let snap = queue.snapshot();
                        last_sent_queue_rev = snap.revision;
                        if !send_queue_state(&state, &mut socket, snap, current_only, caps.as_ref()).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            sub_res = sub_rx.recv() => {
                match sub_res {
                    Ok(selection) => {
                        if !send_subtitle_state(&mut socket, selection).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if !send_subtitle_state(&mut socket, subtitles.selection()).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            pb_state_res = playback_state_rx.recv() => {
                match pb_state_res {
                    Ok(state) => {
                        if !send_playback_state(&mut socket, state).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if !send_playback_state(&mut socket, playback.snapshot()).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            pb_cmd_res = playback_cmd_rx.recv() => {
                match pb_cmd_res {
                    Ok(playback::ControlFrame::Command(cmd, None)) => {
                        if !send_playback_command(&mut socket, cmd).await { break; }
                    }
                    Ok(playback::ControlFrame::Command(cmd, Some(id))) if session_guard.is_player => {
                        let mut json = serde_json::json!(cmd);
                        json["command_id"] = id.into();
                        if !send_ws_text(&mut socket, json.to_string()).await { break; }
                    }
                    Ok(playback::ControlFrame::Ack(id)) if !session_guard.is_player => {
                        let json = serde_json::json!({"type":"command_ack","command_id":id});
                        if !send_ws_text(&mut socket, json.to_string()).await { break; }
                    }
                    Ok(_) => {}
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                last_seen = tokio::time::Instant::now();
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str::<WsClientMessage>(&text) {
                            Ok(WsClientMessage::Command { command_id, command }) => {
                                if command_id.is_empty() || command_id.len() > 80 {
                                    if !send_ws_error(&mut socket, "ID inválido").await { break; }
                                } else {
                                    if let PlaybackCommand::SetAudioTrack { track_index } = command {
                                        record_audio_preference(&state, track_index);
                                    }
                                    if let Err(msg) = playback.dispatch_tracked(command, Some(command_id.clone())) {
                                        let json = serde_json::json!({"type":"command_error","command_id":command_id,"message":msg});
                                        if !send_ws_text(&mut socket, json.to_string()).await { break; }
                                    }
                                }
                            }
                            Ok(WsClientMessage::CommandAck { command_id }) => {
                                if session_guard.is_player && command_id.len() <= 80 { playback.acknowledge(command_id); }
                            }
                            Ok(WsClientMessage::Select { id }) => {
                                let remove_prev = queue
                                    .current_id()
                                    .filter(|prev| prev != &id && is_watched_95(&state, prev));
                                match queue.select_removing_prev(&id, remove_prev.as_deref()) {
                                    Some((snap, removed)) => {
                                        if let Some(ref removed_id) = removed {
                                            cleanup_removed_item(&state, removed_id);
                                        }
                                        if let Some(ref cur) = snap.current_id {
                                            apply_series_preferences(&state, cur).await;
                                        }
                                    }
                                    None => {
                                        if !send_ws_error(&mut socket, "item not found").await {
                                            break;
                                        }
                                    }
                                }
                            }
                            Ok(WsClientMessage::Next) => {
                                let remove_cur = queue
                                    .current_id()
                                    .filter(|cur| is_watched_95(&state, cur));
                                let (snap, removed) = queue.advance_removing_if(remove_cur.as_deref());
                                if let Some(ref removed_id) = removed {
                                    cleanup_removed_item(&state, removed_id);
                                }
                                if let Some(ref cur) = snap.current_id {
                                    apply_series_preferences(&state, cur).await;
                                }
                            }
                            Ok(WsClientMessage::Prev) => {
                                let snap = queue.previous();
                                if let Some(ref cur) = snap.current_id {
                                    apply_series_preferences(&state, cur).await;
                                }
                            }
                            Ok(WsClientMessage::Ended { id }) => {
                                let remove_ended = is_watched_95(&state, &id);
                                if let Some((snap, removed)) = queue.handle_ended_removing(&id, remove_ended) {
                                    if let Some(ref removed_id) = removed {
                                        cleanup_removed_item(&state, removed_id);
                                    }
                                    if let Some(ref cur) = snap.current_id {
                                        apply_series_preferences(&state, cur).await;
                                    }
                                }
                            }
                            Ok(WsClientMessage::SubtitleSet { enabled, source, burn_in }) => {
                                let mut selection = SubtitleSelection {
                                    enabled, source, burn_in, ..Default::default()
                                };
                                selection.ass = is_ass_source(&subtitles, &queue, &selection);
                                match subtitles.validate_selection(&selection, &queue) {
                                    Ok(()) => {
                                        let updated = subtitles.set_selection(selection);
                                        record_subtitle_preference(&state, &updated, false);
                                    }
                                    Err((_, msg)) => {
                                        if !send_ws_error(&mut socket, &msg).await {
                                            break;
                                        }
                                    }
                                }
                            }
                            Ok(WsClientMessage::PlaybackReport {
                                playing,
                                buffering,
                                position_ms,
                                duration_ms,
                                speed,
                                volume,
                                current_id,
                                audio_track,
                            }) => {
                                session_guard.promote_to_player();
                                let report = PlaybackReport {
                                    playing,
                                    buffering,
                                    position_ms,
                                    duration_ms,
                                    speed,
                                    volume,
                                    current_id,
                                    audio_track,
                                };
                                if let Err(msg) = playback.update_from_report(report) {
                                    if !send_ws_error(&mut socket, &msg).await {
                                        break;
                                    }
                                }
                            }
                            Ok(WsClientMessage::PlaybackPause) => {
                                if let Err(msg) = playback.dispatch_command(PlaybackCommand::PlaybackPause) {
                                    if !send_ws_error(&mut socket, &msg).await { break; }
                                }
                            }
                            Ok(WsClientMessage::PlaybackResume) => {
                                if let Err(msg) = playback.dispatch_command(PlaybackCommand::PlaybackResume) {
                                    if !send_ws_error(&mut socket, &msg).await { break; }
                                }
                            }
                            Ok(WsClientMessage::PlaybackToggle) => {
                                if let Err(msg) = playback.dispatch_command(PlaybackCommand::PlaybackToggle) {
                                    if !send_ws_error(&mut socket, &msg).await { break; }
                                }
                            }
                            Ok(WsClientMessage::Seek { position_ms }) => {
                                if let Err(msg) = playback.dispatch_command(PlaybackCommand::Seek { position_ms }) {
                                    if !send_ws_error(&mut socket, &msg).await { break; }
                                }
                            }
                            Ok(WsClientMessage::SeekRelative { delta_ms }) => {
                                if let Err(msg) = playback.dispatch_command(PlaybackCommand::SeekRelative { delta_ms }) {
                                    if !send_ws_error(&mut socket, &msg).await { break; }
                                }
                            }
                            Ok(WsClientMessage::SetSpeed { speed }) => {
                                if let Err(msg) = playback.dispatch_command(PlaybackCommand::SetSpeed { speed }) {
                                    if !send_ws_error(&mut socket, &msg).await {
                                        break;
                                    }
                                }
                            }
                            Ok(WsClientMessage::SetVolume { volume }) => {
                                if let Err(msg) = playback.dispatch_command(PlaybackCommand::SetVolume { volume }) {
                                    if !send_ws_error(&mut socket, &msg).await {
                                        break;
                                    }
                                }
                            }
                            Ok(WsClientMessage::SetAudioTrack { media_id, track_index }) => {
                                if media_id.is_some() && media_id != queue.current_id() {
                                    continue;
                                }
                                record_audio_preference(&state, track_index);
                                // The remote already applied this choice locally.
                                if session_guard.is_player {
                                    continue;
                                }
                                if let Err(msg) =
                                    playback.dispatch_command(PlaybackCommand::SetAudioTrack { track_index })
                                {
                                    if !send_ws_error(&mut socket, &msg).await {
                                        break;
                                    }
                                }
                            }
                            Err(_) => {
                                if !send_ws_error(&mut socket, "invalid message").await {
                                    break;
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
        }
    }
}
