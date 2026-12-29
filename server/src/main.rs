mod auth;
mod capabilities;
mod mdns;
mod media;
mod playback;
mod queue;
mod series;
mod subtitles;
mod thumbnails;
mod transcode;
mod websocket;

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::process::ExitCode;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRef, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use clap::Parser;
use serde::{Deserialize, Serialize};
use tokio::net::{TcpListener, UdpSocket};

use crate::auth::AuthState;
use crate::capabilities::VideoCaps;
use crate::playback::{
    PlaybackCommand, PlaybackState, PlaybackStateStore,
    MAX_PLAYBACK_BODY_BYTES,
};
use crate::queue::{QueueSnapshot, QueueState};
use crate::subtitles::{
    SubtitleSelection, SubtitleSource, SubtitleState, TempSubtitleGuard,
};
use crate::thumbnails::{ThumbnailCache, ThumbnailLookup, HEADER_THUMBNAIL_CACHE};
use crate::transcode::{BurnInSubtitle, HwEncoder, StreamStrategy};

pub const MAX_SUBTITLE_UPLOAD_BYTES: usize = 5 * 1024 * 1024;
pub const MAX_QUEUE_BODY_BYTES: usize = 64 * 1024;

const WEB_INDEX_HTML: &str = include_str!("../web/index.html");
const WEB_STYLES_CSS: &str = include_str!("../web/styles.css");
const WEB_APP_JS: &str = include_str!("../web/app.js");
const WEB_CSP: &str = "default-src 'self'; img-src 'self' blob: data:; frame-ancestors 'none'; object-src 'none'; base-uri 'none'; connect-src 'self'; media-src 'self' blob:; style-src 'self'; script-src 'self'";

#[derive(Parser, Debug, PartialEq, Eq)]
#[command(name = "waboocast", version, about = "WabooCast LAN media server")]
struct Cli {
    /// IP address to bind the HTTP server to (e.g. 127.0.0.1, 192.168.1.10, or 0.0.0.0)
    #[arg(short = 'b', long, default_value = if cfg!(windows) { "0.0.0.0" } else { "127.0.0.1" })]
    bind: IpAddr,

    /// TCP port to listen on
    #[arg(short = 'p', long, default_value_t = 8080)]
    port: u16,

    /// Pairing PIN (4 to 6 ASCII digits; randomly generated if omitted)
    #[arg(long, value_parser = auth::validate_pin)]
    pin: Option<String>,

    /// Suppress automatic launch of the local control panel on Windows
    #[arg(long)]
    no_browser: bool,

    /// Initial media files to load at startup
    files: Vec<PathBuf>,
}

#[derive(Clone)]
struct AppState {
    queue: QueueState,
    playback: PlaybackStateStore,
    subtitles: SubtitleState,
    series_prefs: series::SeriesPrefsStore,
    thumbnails: ThumbnailCache,
    auth: AuthState,
    hw_encoder: tokio::sync::watch::Receiver<Option<HwEncoder>>,
    http_port: u16,
}

#[derive(Serialize)]
struct ConnectInfoResponse {
    lan_ip: String,
    port: u16,
    url: String,
    qr_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tailscale_ip: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tailscale_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tailscale_qr_url: Option<String>,
    mdns_service: &'static str,
    mdns_host: &'static str,
    pin: String,
}

#[derive(Serialize)]
struct ScanSubtitlesResponse {
    added: usize,
    subtitles: Vec<subtitles::ExternalSubtitle>,
}

impl FromRef<AppState> for AuthState {
    fn from_ref(state: &AppState) -> Self {
        state.auth.clone()
    }
}

#[derive(Serialize)]
struct HealthResponse {
    status: &'static str,
    version: &'static str,
    files_loaded: usize,
    hw_encoder: &'static str,
}

#[derive(Serialize)]
struct VerifyResponse {
    authenticated: bool,
}

#[derive(Serialize)]
struct DeleteSubtitleResponse {
    deleted: bool,
    subtitle: SubtitleSelection,
}

#[derive(Serialize)]
struct OkResponse {
    ok: bool,
}

#[derive(Serialize)]
struct PickFilesResponse {
    cancelled: bool,
    added: usize,
    queue: QueueSnapshot,
}

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

#[derive(Deserialize)]
struct AddQueueRequest {
    paths: Vec<PathBuf>,
}

#[derive(Deserialize)]
struct ReorderQueueRequest {
    ids: Vec<String>,
}

fn error_response(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        Json(ErrorBody {
            error: message.into(),
        }),
    )
        .into_response()
}

fn build_router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/api/auth/ticket/{resource}", post(auth::issue_ticket))
        .route("/api/auth/verify", get(auth_verify))
        .route("/api/connect-info", get(get_connect_info))
        .route("/api/shutdown", post(auth::shutdown_handler))
        .route("/api/logout", post(auth::logout_handler))
        .route("/api/files/pick", post(pick_local_files))
        .route(
            "/api/queue",
            get(get_queue)
                .post(add_to_queue)
                .delete(clear_queue)
                .layer(DefaultBodyLimit::max(MAX_QUEUE_BODY_BYTES)),
        )
        .route(
            "/api/queue/reorder",
            put(reorder_queue).layer(DefaultBodyLimit::max(MAX_QUEUE_BODY_BYTES)),
        )
        .route("/api/queue/{id}", delete(remove_from_queue))
        .route("/api/queue/select/{id}", post(select_queue_item))
        .route("/api/queue/next", post(next_queue_item))
        .route("/api/queue/prev", post(prev_queue_item))
        .route("/api/playback", get(get_playback_state))
        .route(
            "/api/playback/command",
            post(post_playback_command).layer(DefaultBodyLimit::max(MAX_PLAYBACK_BODY_BYTES)),
        )
        .route("/api/media/{id}", get(serve_media))
        .route("/api/media/{id}/thumbnail", get(serve_media_thumbnail))
        .route(
            "/api/media/{id}/subtitles/scan",
            post(scan_media_subtitles),
        )
        .route(
            "/api/media/{id}/subtitles/{track_index}",
            get(extract_media_subtitle),
        )
        .route(
            "/api/subtitles",
            get(list_subtitles)
                .post(upload_subtitle)
                .layer(DefaultBodyLimit::max(MAX_SUBTITLE_UPLOAD_BYTES)),
        )
        .route(
            "/api/subtitles/state",
            get(get_subtitle_state)
                .put(set_subtitle_state)
                .layer(DefaultBodyLimit::max(MAX_QUEUE_BODY_BYTES)),
        )
        .route("/api/subtitles/{id}/offset", axum::routing::put(adjust_srt))
        .route("/api/subtitles/{id}", get(get_subtitle).delete(delete_subtitle))
        .route("/ws", get(websocket::ws_handler))
        .route_layer(middleware::from_fn_with_state(
            state.auth.clone(),
            auth::require_auth,
        ));

    Router::new()
        .route("/", get(serve_web_index))
        .route("/brand/{name}", get(serve_brand))
        .route("/app.css", get(serve_web_css))
        .route("/app.js", get(serve_web_js))
        .route("/health", get(health))
        .route(
            "/api/pair",
            post(auth::pair_handler).layer(DefaultBodyLimit::max(auth::MAX_PAIR_BODY_BYTES)),
        )
        .route("/api/tv/challenge", post(auth::tv::challenge))
        .route("/api/tv/resume", post(auth::tv::resume).layer(DefaultBodyLimit::max(2048)))
        .route("/api/pair/local", post(auth::pair_local_handler))
        .merge(protected)
        .with_state(state)
}

async fn serve_web_index() -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CONTENT_SECURITY_POLICY, WEB_CSP),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        WEB_INDEX_HTML,
    )
}

async fn serve_brand(Path(name): Path<String>) -> Response {
    let svg = match name.as_str() {
        "symbol-inverted.svg" => Some(include_str!("../../assets/brand/symbol-inverted.svg")),
        "symbol.svg" => Some(include_str!("../../assets/brand/symbol.svg")),
        "horizontal.svg" => Some(include_str!("../../assets/brand/horizontal.svg")),
        _ => None,
    };
    if let Some(svg) = svg {
        return ([(header::CONTENT_TYPE, "image/svg+xml"), (header::X_CONTENT_TYPE_OPTIONS, "nosniff")], svg).into_response();
    }
    let png: &'static [u8] = match name.as_str() {
        "wordmark.png" => include_bytes!("../web/wordmark.png"),
        "mascot.png" => include_bytes!("../web/mascot.png"),
        "touch.png" => include_bytes!("../web/touch.png"),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    ([(header::CONTENT_TYPE, "image/png"), (header::CACHE_CONTROL, "public, max-age=86400")], png).into_response()
}

async fn serve_web_css() -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        WEB_STYLES_CSS,
    )
}

async fn serve_web_js() -> impl IntoResponse {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/javascript; charset=utf-8"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        WEB_APP_JS,
    )
}

async fn health(State(state): State<AppState>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        files_loaded: state.queue.len(),
        hw_encoder: state.hw_encoder.borrow().map(HwEncoder::as_str).unwrap_or("detecting"),
    })
}

async fn auth_verify() -> Json<VerifyResponse> {
    Json(VerifyResponse {
        authenticated: true,
    })
}

async fn get_connect_info(State(state): State<AppState>) -> Json<ConnectInfoResponse> {
    let lan_ip = mdns::detect_lan_ipv4().to_string();
    let port = state.http_port;
    let url = format!("http://{lan_ip}:{port}");
    let pin = state.auth.pin().to_string();
    let qr_url = format!("{url}/#pin={pin}");
    let tailscale_ip = mdns::detect_tailscale_ipv4().map(|ip| ip.to_string());
    let tailscale_url = tailscale_ip.as_ref().map(|ip| format!("http://{ip}:{port}"));
    let tailscale_qr_url = tailscale_url
        .as_ref()
        .map(|ts_url| format!("{ts_url}/#pin={pin}"));
    Json(ConnectInfoResponse {
        lan_ip,
        port,
        url,
        qr_url,
        tailscale_ip,
        tailscale_url,
        tailscale_qr_url,
        mdns_service: mdns::MDNS_SERVICE_TYPE,
        mdns_host: mdns::MDNS_HOST_NAME.trim_end_matches('.'),
        pin,
    })
}

fn spawn_background_probe_and_scan(
    state: AppState,
    mut pending_probes: Vec<(String, PathBuf, queue::ProbeCacheKey)>,
    added_pairs: Vec<(String, PathBuf)>,
) {
    if pending_probes.is_empty() && added_pairs.is_empty() {
        return;
    }
    tokio::spawn(async move {
        // Prioritize probing the active queue item first so playback metadata appears immediately.
        let current_id = state.queue.current_id();
        if let Some(ref cur) = current_id {
            if let Some(pos) = pending_probes.iter().position(|(id, _, _)| id == cur) {
                let first = pending_probes.remove(pos);
                pending_probes.insert(0, first);
            }
        }

        // Scan sidecar subtitles in the background (fast directory reads).
        let sub_state = state.subtitles.clone();
        let pairs_for_scan = added_pairs.clone();
        let scan_task = tokio::task::spawn_blocking(move || {
            sub_state.scan_batch(&pairs_for_scan);
        });

        let mut join_set = tokio::task::JoinSet::new();
        let permits = state.queue.probe_permits();
        for (id, path, key) in pending_probes {
            let p = std::sync::Arc::clone(&permits);
            join_set.spawn(async move {
                let _permit = p.acquire_owned().await.ok();
                let info = media::probe_file(&path).await;
                (id, key, info)
            });
        }

        let mut completed = 0usize;
        let mut current_ready = false;
        while let Some(joined) = join_set.join_next().await {
            if let Ok((id, key, info)) = joined {
                completed += 1;
                let broadcast_now = completed % 4 == 0;
                if state.queue.update_probed_item(&id, key, info, broadcast_now) {
                    current_ready = true;
                    state.playback.set_local_audio(preferred_audio(&state, &id));
                }
            }
        }

        let _ = scan_task.await;
        state.queue.broadcast_snapshot();

        if let Some(active_id) = state.queue.current_id() {
            if current_ready || added_pairs.iter().any(|(id, _)| id == &active_id) {
                apply_series_preferences(&state, &active_id).await;
            }
        }
    });
}

fn preferred_audio(state: &AppState, id: &str) -> usize {
    let Some(pref) = state.queue.series_key_for(id).and_then(|key| state.series_prefs.get(&key)) else {
        return 0;
    };
    match state.queue.resolve_item(id) {
        Some((_, Some(info))) => series::match_audio_track(&pref, &info.audio_tracks).unwrap_or(0),
        // A selection made before probing has only an index until metadata arrives.
        Some((_, None)) => pref.audio_index.unwrap_or(0),
        None => 0,
    }
}

fn record_audio_preference(state: &AppState, track_index: usize) {
    if (PlaybackCommand::SetAudioTrack { track_index }).validate().is_err() {
        return;
    }
    let Some(current_id) = state.queue.current_id() else {
        return;
    };
    let Some(series_key) = state.queue.series_key_for(&current_id) else {
        return;
    };
    let track = state
        .queue
        .resolve_item(&current_id)
        .and_then(|(_, info)| info)
        .and_then(|info| info.audio_tracks.get(track_index).cloned());
    state
        .series_prefs
        .record_audio(&series_key, track_index, track.as_ref());
}

fn record_subtitle_preference(state: &AppState, selection: &SubtitleSelection, auto: bool) {
    let burn_in = (!auto).then_some(selection.burn_in);
    let Some(current_id) = state.queue.current_id() else {
        return;
    };
    let Some(series_key) = state.queue.series_key_for(&current_id) else {
        return;
    };
    if !selection.enabled {
        state.series_prefs.record_subtitle(
            &series_key,
            series::SubtitlePrefUpdate {
                enabled: false,
                kind: None,
                lang: None,
                title: None,
                format: None,
                track_order: None,
                burn_in: None,
            },
        );
        return;
    }
    let update = match &selection.source {
        Some(SubtitleSource::Embedded {
            media_id,
            track_index,
        }) => {
            let info = state.queue.resolve_item(media_id).and_then(|(_, m)| m);
            let pos = info
                .as_ref()
                .and_then(|m| m.subtitle_tracks.iter().position(|t| t.index == *track_index));
            let track = pos.and_then(|i| info.as_ref().and_then(|m| m.subtitle_tracks.get(i)));
            let fmt = track.and_then(|t| match subtitles::SubtitleFormat::from_codec_name(&t.codec) {
                Some(subtitles::SubtitleFormat::Ass) => Some("ass".to_owned()),
                Some(subtitles::SubtitleFormat::Srt) => Some("srt".to_owned()),
                None => None,
            });
            series::SubtitlePrefUpdate {
                enabled: true,
                kind: Some("embedded".to_owned()),
                lang: track.and_then(|t| t.language.clone()),
                title: track.and_then(|t| t.title.clone()),
                format: fmt,
                track_order: pos,
                burn_in,
            }
        }
        Some(SubtitleSource::External { id }) => {
            let ext = state.subtitles.get_external(id);
            let fmt = ext.as_ref().map(|s| match s.format {
                subtitles::SubtitleFormat::Ass => "ass".to_owned(),
                subtitles::SubtitleFormat::Srt => "srt".to_owned(),
            });
            series::SubtitlePrefUpdate {
                enabled: true,
                kind: Some("external".to_owned()),
                lang: ext.as_ref().and_then(|s| s.language.clone()),
                title: ext.as_ref().map(|s| s.label.clone()),
                format: fmt,
                track_order: None,
                burn_in,
            }
        }
        None => return,
    };
    state.series_prefs.record_subtitle(&series_key, update);
}

async fn apply_series_preferences(state: &AppState, media_id: &str) {
    if state.queue.current_id().as_deref() != Some(media_id) {
        return;
    }
    state.playback.set_local_audio(preferred_audio(state, media_id));
    let initial_selection = state.subtitles.selection();
    let Some(series_key) = state.queue.series_key_for(media_id) else {
        return;
    };
    let Some(pref) = state.series_prefs.get(&series_key) else {
        return;
    };
    let Some((_, media_info)) = state.queue.resolve_item(media_id) else {
        return;
    };

    match pref.sub_enabled {
        Some(false) => {
            if initial_selection.enabled {
                state.subtitles.apply_preference(&initial_selection, SubtitleSelection::default());
            }
        }
        Some(true) => {
            let embedded = media_info
                .as_ref()
                .map(|m| m.subtitle_tracks.as_slice())
                .unwrap_or(&[]);
            let external = state.subtitles.list_external(Some(media_id));
            if let Some(matched) = series::match_subtitle(&pref, media_id, embedded, &external) {
                let mut burn_in = matched.burn_in;
                if matched.auto_ass {
                    if let SubtitleSource::Embedded {
                        media_id: ref mid,
                        track_index,
                    } = matched.source
                    {
                        let scan = embedded_bytes(state, mid, track_index);
                        burn_in = match tokio::time::timeout(
                            std::time::Duration::from_secs(7),
                            scan,
                        )
                        .await
                        {
                            Ok(Ok((bytes, _))) => {
                                std::str::from_utf8(&bytes).map_or(true, subtitles::is_complex_ass)
                            }
                            _ => true,
                        };
                        if state.queue.current_id().as_deref() != Some(media_id) {
                            return;
                        }
                    }
                }
                let next = SubtitleSelection {
                    enabled: true,
                    source: Some(matched.source),
                    burn_in,
                    ass: matched.ass,
                    auto: false,
                };
                state.subtitles.apply_preference(&initial_selection, next);
            }
        }
        None => {}
    }
}

async fn auto_scan_subtitles_for_items(state: &AppState) {
    let pairs = state.queue.paths_for_scan();
    if pairs.is_empty() {
        return;
    }
    let subtitles = state.subtitles.clone();
    let _ = tokio::task::spawn_blocking(move || {
        subtitles.scan_batch(&pairs);
    })
    .await;
}

async fn scan_media_subtitles(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let Some((path, _)) = state.queue.resolve_item(&id) else {
        return error_response(StatusCode::NOT_FOUND, "media item not found");
    };
    let subtitles = state.subtitles.clone();
    let media_id = id.clone();
    let added = match tokio::task::spawn_blocking(move || {
        subtitles.scan_local_subtitles_for_media(&media_id, &path)
    })
    .await
    {
        Ok(list) => list.len(),
        Err(err) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("subtitle scan failed: {err}"),
            );
        }
    };
    let all = state.subtitles.list_external(Some(&id));
    (
        StatusCode::OK,
        Json(ScanSubtitlesResponse {
            added,
            subtitles: all,
        }),
    )
        .into_response()
}

async fn get_queue(State(state): State<AppState>) -> Json<QueueSnapshot> {
    Json(state.queue.snapshot())
}

async fn add_to_queue(
    State(state): State<AppState>,
    Json(payload): Json<AddQueueRequest>,
) -> Response {
    match state.queue.enqueue_files_fast(&payload.paths).await {
        Ok((snapshot, pending_probes, added_pairs)) => {
            spawn_background_probe_and_scan(state, pending_probes, added_pairs);
            (StatusCode::OK, Json(snapshot)).into_response()
        }
        Err(err) => error_response(StatusCode::BAD_REQUEST, err),
    }
}

#[cfg(windows)]
fn open_native_file_dialog() -> Result<Vec<PathBuf>, String> {
    const PS_SCRIPT: &str = concat!(
        "[Console]::OutputEncoding = [System.Text.Encoding]::UTF8; ",
        "Add-Type -AssemblyName System.Windows.Forms; ",
        "$owner = New-Object System.Windows.Forms.Form; ",
        "$owner.TopMost = $true; ",
        "$dlg = New-Object System.Windows.Forms.OpenFileDialog; ",
        "$dlg.Title = 'Seleccionar archivos multimedia - WabooCast'; ",
        "$dlg.Multiselect = $true; ",
        "$dlg.Filter = 'Multimedia (*.mp4;*.mkv;*.avi;*.mp3;*.mov;*.webm;*.flac;*.wav;*.m4v;*.m4a;*.ts;*.mts;*.m2ts;*.mpg;*.mpeg;*.vob;*.wmv;*.asf;*.flv;*.ogv;*.3gp;*.3g2;*.ogg)|*.mp4;*.mkv;*.avi;*.mp3;*.mov;*.webm;*.flac;*.wav;*.m4v;*.m4a;*.ts;*.mts;*.m2ts;*.mpg;*.mpeg;*.vob;*.wmv;*.asf;*.flv;*.ogv;*.3gp;*.3g2;*.ogg|Todos los archivos (*.*)|*.*'; ",
        "if ($dlg.ShowDialog($owner) -eq [System.Windows.Forms.DialogResult]::OK) { ",
        "  foreach ($f in $dlg.FileNames) { [Console]::Out.WriteLine($f) } ",
        "}; ",
        "$owner.Dispose()"
    );

    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-STA", "-Command", PS_SCRIPT])
        .output()
        .map_err(|err| format!("failed to launch file explorer: {err}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("file explorer failed: {}", stderr.trim()));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let paths = stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect();
    Ok(paths)
}

#[cfg(not(windows))]
fn open_native_file_dialog() -> Result<Vec<PathBuf>, String> {
    Err("native file explorer is only supported on Windows".to_string())
}

async fn pick_local_files(
    State(state): State<AppState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    static PICKER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    if !auth::is_loopback_ip(peer.ip()) && !headers.get("x-waboo-picker").is_some_and(|v| v == "confirmed") {
        return error_response(StatusCode::PRECONDITION_REQUIRED, "Confirma la apertura en el PC desde el mando actualizado.");
    }
    let Ok(guard) = PICKER.try_lock() else {
        return error_response(StatusCode::CONFLICT, "Ya hay un selector abierto en el PC. Selecciona los archivos o pulsa Cancelar.");
    };
    println!("Selector de archivos solicitado por {}", peer.ip());
    let picked = match tokio::task::spawn_blocking(move || {
        let _guard = guard;
        open_native_file_dialog()
    }).await {
        Ok(Ok(paths)) => paths,
        Ok(Err(msg)) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, msg),
        Err(err) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("file explorer task failed: {err}"),
            );
        }
    };

    if picked.is_empty() {
        return (
            StatusCode::OK,
            Json(PickFilesResponse {
                cancelled: true,
                added: 0,
                queue: state.queue.snapshot(),
            }),
        )
            .into_response();
    }

    let added = picked.len();
    match state.queue.enqueue_files_fast(&picked).await {
        Ok((snapshot, pending_probes, added_pairs)) => {
            spawn_background_probe_and_scan(state, pending_probes, added_pairs);
            (
                StatusCode::OK,
                Json(PickFilesResponse {
                    cancelled: false,
                    added,
                    queue: snapshot,
                }),
            )
                .into_response()
        }
        Err(err) => error_response(StatusCode::BAD_REQUEST, err),
    }
}

async fn reorder_queue(
    State(state): State<AppState>,
    Json(payload): Json<ReorderQueueRequest>,
) -> Response {
    match state.queue.reorder_by_ids(&payload.ids) {
        Ok(snapshot) => (StatusCode::OK, Json(snapshot)).into_response(),
        Err(err) => error_response(StatusCode::BAD_REQUEST, err),
    }
}

async fn clear_queue(State(state): State<AppState>) -> Json<QueueSnapshot> {
    let (snapshot, removed) = state.queue.clear();
    for id in removed {
        state.thumbnails.remove(&id);
        state.subtitles.evict_media_cache(&id);
    }
    Json(snapshot)
}

async fn remove_from_queue(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let was_current = state.queue.current_id().as_deref() == Some(&id);
    match state.queue.remove(&id) {
        Some(snapshot) => {
            if was_current {
                if let Some(cur) = snapshot.current_id.as_deref() {
                    state.playback.set_local_audio(preferred_audio(&state, cur));
                }
            }
            state.thumbnails.remove(&id);
            state.subtitles.evict_media_cache(&id);
            (StatusCode::OK, Json(snapshot)).into_response()
        }
        None => error_response(StatusCode::NOT_FOUND, "item not found"),
    }
}

fn is_watched_95(state: &AppState, id: &str) -> bool {
    let pb = state.playback.snapshot();
    if pb.current_id.as_deref() != Some(id) {
        return false;
    }
    let duration_ms = if pb.duration_ms > 0 {
        pb.duration_ms
    } else {
        state
            .queue
            .resolve_item(id)
            .and_then(|(_, m)| m)
            .and_then(|m| m.duration_ms)
            .unwrap_or(0)
    };
    duration_ms > 0 && u128::from(pb.position_ms) * 100 >= u128::from(duration_ms) * 95
}

fn cleanup_removed_item(state: &AppState, id: &str) {
    state.thumbnails.remove(id);
    state.subtitles.evict_media_cache(id);
}

async fn select_queue_item(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let remove_prev = state
        .queue
        .current_id()
        .filter(|prev| prev != &id && is_watched_95(&state, prev));
    match state.queue.select_removing_prev(&id, remove_prev.as_deref()) {
        Some((snapshot, removed)) => {
            if let Some(ref removed_id) = removed {
                cleanup_removed_item(&state, removed_id);
            }
            if let Some(ref cur) = snapshot.current_id {
                apply_series_preferences(&state, cur).await;
            }
            (StatusCode::OK, Json(snapshot)).into_response()
        }
        None => error_response(StatusCode::NOT_FOUND, "item not found"),
    }
}

async fn next_queue_item(State(state): State<AppState>) -> Json<QueueSnapshot> {
    let remove_cur = state
        .queue
        .current_id()
        .filter(|cur| is_watched_95(&state, cur));
    let (snapshot, removed) = state.queue.advance_removing_if(remove_cur.as_deref());
    if let Some(ref removed_id) = removed {
        cleanup_removed_item(&state, removed_id);
    }
    if let Some(ref cur) = snapshot.current_id {
        apply_series_preferences(&state, cur).await;
    }
    Json(snapshot)
}

async fn prev_queue_item(State(state): State<AppState>) -> Json<QueueSnapshot> {
    let snapshot = state.queue.previous();
    if let Some(ref cur) = snapshot.current_id {
        apply_series_preferences(&state, cur).await;
    }
    Json(snapshot)
}

async fn get_playback_state(State(state): State<AppState>) -> Json<PlaybackState> {
    Json(state.playback.snapshot())
}

async fn post_playback_command(
    State(state): State<AppState>,
    Json(cmd): Json<PlaybackCommand>,
) -> Response {
    if let Err(msg) = cmd.validate() {
        return error_response(StatusCode::BAD_REQUEST, msg);
    }
    if let PlaybackCommand::SetAudioTrack { track_index } = cmd {
        record_audio_preference(&state, track_index);
    }
    match state.playback.dispatch_command(cmd) {
        Ok(()) => (StatusCode::OK, Json(OkResponse { ok: true })).into_response(),
        Err(msg) => error_response(StatusCode::SERVICE_UNAVAILABLE, msg),
    }
}

async fn serve_media(
    State(state): State<AppState>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let mut query = match transcode::parse_stream_query(uri.query()) {
        Ok(q) => q,
        Err(msg) => return error_response(StatusCode::BAD_REQUEST, msg),
    };

    let Some((path, media_info)) = state.queue.resolve_item(&id) else {
        return error_response(StatusCode::NOT_FOUND, "media not found");
    };

    // A range continues a direct stream that the player already decodes.
    if !headers.contains_key(header::RANGE) {
        if let Some(caps) = VideoCaps::from_headers(&headers) {
            query = caps.negotiate(media_info.as_deref(), query);
        }
    }

    let mut temp_sub: Option<TempSubtitleGuard> = None;
    let burn_in = if query.wants_burn_in() {
        if let Some(track_index) = query.sub_track {
            let ordinal = media_info.as_ref().and_then(|info| {
                info.subtitle_tracks
                    .iter()
                    .position(|t| t.index == track_index)
            });
            let Some(subtitle_index) = ordinal else {
                return error_response(StatusCode::NOT_FOUND, "subtitle track not found");
            };
            Some(BurnInSubtitle::Embedded {
                media_path: path.clone(),
                subtitle_index,
            })
        } else if let Some(ref sub_id) = query.sub_id {
            let Some(sub) = state.subtitles.get_external(sub_id) else {
                return error_response(StatusCode::NOT_FOUND, "external subtitle not found");
            };
            if method == Method::HEAD {
                Some(BurnInSubtitle::External {
                    path: PathBuf::new(),
                    format: sub.format,
                })
            } else {
                let guard = match TempSubtitleGuard::create(&sub.id, sub.format, &sub.timed_content()) {
                    Ok(g) => g,
                    Err(_) => {
                        return error_response(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            "failed to prepare external subtitle for burn-in",
                        );
                    }
                };
                let burn = BurnInSubtitle::External {
                    path: guard.path().to_path_buf(),
                    format: sub.format,
                };
                temp_sub = Some(guard);
                Some(burn)
            }
        } else {
            None
        }
    } else {
        None
    };

    let mut strategy = transcode::decide_strategy(media_info.as_deref(), &query);
    if uri.query().is_some_and(|q| q.split('&').any(|pair| pair == "audio_codec=aac")) {
        if let StreamStrategy::Remux { copy_audio } | StreamStrategy::Transcode { copy_audio, .. } =
            &mut strategy
        {
            *copy_audio = false;
        }
    }
    match strategy {
        StreamStrategy::Direct => match media::serve_file_range(&path, &method, &headers).await {
            Ok(mut resp) => {
                resp.headers_mut().insert(
                    transcode::HEADER_STREAM_MODE,
                    HeaderValue::from_static("direct"),
                );
                resp
            }
            Err(StatusCode::NOT_FOUND) => error_response(StatusCode::NOT_FOUND, "media not found"),
            Err(status) => error_response(status, "failed to stream media"),
        },
        StreamStrategy::Remux { .. } | StreamStrategy::Transcode { .. } => {
            // Direct play and remux never depend on the video encoder.
            let encoder = if matches!(strategy, StreamStrategy::Transcode { .. }) {
                let mut rx = state.hw_encoder.clone();
                let ready = rx.wait_for(Option::is_some).await;
                ready.ok().and_then(|v| *v).unwrap_or(HwEncoder::Libx264)
            } else {
                HwEncoder::Libx264
            };
            match transcode::stream_ffmpeg_pipe(
                &path,
                &method,
                strategy,
                encoder,
                media_info.as_deref(),
                query.start_ms,
                burn_in.as_ref(),
                temp_sub,
                query.audio_track,
                query.session.as_deref().zip(query.stream_gen),
            ).await {
                Ok(resp) => resp,
                Err(status) => error_response(status, "failed to transcode media"),
            }
        }
    }
}

async fn serve_media_thumbnail(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Response {
    let Some((path, media_info)) = state.queue.resolve_item(&id) else {
        return error_response(StatusCode::NOT_FOUND, "media not found");
    };

    match state
        .thumbnails
        .get_or_extract(&id, &path, media_info.as_deref(), || {
            state.queue.resolve_item(&id).is_some()
        })
        .await
    {
        ThumbnailLookup::Hit(cached) => thumbnail_response(&cached, "hit"),
        ThumbnailLookup::Miss(thumb) => thumbnail_response(&thumb, "miss"),
        ThumbnailLookup::NotFound => error_response(StatusCode::NOT_FOUND, "thumbnail not available"),
    }
}

fn thumbnail_response(thumb: &thumbnails::CachedThumbnail, cache_status: &'static str) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, thumb.content_type),
            (header::CACHE_CONTROL, "private, max-age=3600"),
            (
                header::HeaderName::from_static(HEADER_THUMBNAIL_CACHE),
                cache_status,
            ),
        ],
        thumb.bytes.clone(),
    )
        .into_response()
}

async fn upload_subtitle(
    State(state): State<AppState>,
    uri: Uri,
    body: Bytes,
) -> Response {
    let query = subtitles::parse_upload_query(uri.query());
    match state.subtitles.add_external(query, &body) {
        Ok(sub) => (StatusCode::OK, Json(sub)).into_response(),
        Err(msg) => error_response(StatusCode::BAD_REQUEST, msg),
    }
}

async fn list_subtitles(State(state): State<AppState>, uri: Uri) -> Response {
    let media_id = subtitles::parse_media_id_query(uri.query());
    (
        StatusCode::OK,
        Json(state.subtitles.list_external(media_id.as_deref())),
    )
        .into_response()
}

async fn adjust_srt(State(state): State<AppState>, Path(id): Path<String>, Json(offset): Json<i64>) -> Response {
    match state.subtitles.adjust_srt(&id, offset) {
        Ok(track) => Json(track).into_response(),
        Err(msg) => error_response(StatusCode::BAD_REQUEST, msg),
    }
}

async fn get_subtitle(State(state): State<AppState>, Path(id): Path<String>, uri: Uri) -> Response {
    let start_ms = match transcode::parse_stream_query(uri.query()) {
        Ok(query) => query.start_ms.unwrap_or(0),
        Err(msg) => return error_response(StatusCode::BAD_REQUEST, msg),
    };
    let Some(sub) = state.subtitles.get_external(&id) else {
        return error_response(StatusCode::NOT_FOUND, "subtitle not found");
    };
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, sub.format.content_type())],
        subtitles::segment_content(sub.format, &sub.timed_content(), start_ms),
    )
        .into_response()
}

async fn delete_subtitle(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.subtitles.remove_external(&id) {
        Some(subtitle) => (
            StatusCode::OK,
            Json(DeleteSubtitleResponse {
                deleted: true,
                subtitle,
            }),
        )
            .into_response(),
        None => error_response(StatusCode::NOT_FOUND, "subtitle not found"),
    }
}

async fn get_subtitle_state(State(state): State<AppState>) -> Json<SubtitleSelection> {
    Json(state.subtitles.selection())
}

async fn set_subtitle_state(
    State(state): State<AppState>,
    Json(mut selection): Json<SubtitleSelection>,
) -> Response {
    if let Err((status, msg)) = state.subtitles.validate_selection(&selection, &state.queue) {
        return error_response(status, msg);
    }
    selection.ass = is_ass_source(&state.subtitles, &state.queue, &selection);
    if selection.auto && selection.enabled && selection.ass {
        selection.burn_in = match &selection.source {
            Some(SubtitleSource::External { id }) => state.subtitles.get_external(id).is_none_or(|s| s.complex_ass),
            Some(SubtitleSource::Embedded { media_id, track_index }) => {
                // Inspect only the selected track. A slow or unreadable track falls back to libass.
                let scan = embedded_bytes(&state, media_id, *track_index);
                match tokio::time::timeout(std::time::Duration::from_secs(7), scan).await {
                    Ok(Ok((bytes, _))) => std::str::from_utf8(&bytes).map_or(true, subtitles::is_complex_ass),
                    _ => true,
                }
            }
            None => false,
        };
        if let Some(SubtitleSource::Embedded { media_id, .. }) = &selection.source {
            if state.queue.current_id().as_ref() != Some(media_id) {
                return error_response(StatusCode::CONFLICT, "El vídeo ha cambiado.");
            }
        }
    }
    let auto = std::mem::take(&mut selection.auto);
    let updated = state.subtitles.set_selection(selection);
    record_subtitle_preference(&state, &updated, auto);
    (StatusCode::OK, Json(updated)).into_response()
}

async fn extract_media_subtitle(
    State(state): State<AppState>,
    Path((id, track_index)): Path<(String, usize)>,
    uri: Uri,
) -> Response {
    let start_ms = match transcode::parse_stream_query(uri.query()) {
        Ok(query) => query.start_ms.unwrap_or(0),
        Err(msg) => return error_response(StatusCode::BAD_REQUEST, msg),
    };
    match embedded_bytes(&state, &id, track_index).await {
        Ok((bytes, mime)) if start_ms > 0 => {
            let format = if mime == subtitles::SubtitleFormat::Ass.content_type() {
                subtitles::SubtitleFormat::Ass
            } else {
                subtitles::SubtitleFormat::Srt
            };
            let content = subtitles::segment_content(format, &String::from_utf8_lossy(&bytes), start_ms);
            ([(header::CONTENT_TYPE, mime)], content).into_response()
        }
        Ok((bytes, mime)) => ([(header::CONTENT_TYPE, mime)], bytes).into_response(),
        Err((status, msg)) => error_response(status, msg),
    }
}

fn is_ass_source(subs: &SubtitleState, queue: &QueueState, selection: &SubtitleSelection) -> bool {
    match &selection.source {
        Some(SubtitleSource::External { id }) => subs.get_external(id).is_some_and(|s| s.format == subtitles::SubtitleFormat::Ass),
        Some(SubtitleSource::Embedded { media_id, track_index }) => queue.resolve_item(media_id)
            .and_then(|(_, info)| info)
            .is_some_and(|info| info.subtitle_tracks.iter().any(|t| t.index == *track_index &&
                subtitles::SubtitleFormat::from_codec_name(&t.codec) == Some(subtitles::SubtitleFormat::Ass))),
        None => false,
    }
}

async fn embedded_bytes(state: &AppState, id: &str, track_index: usize)
    -> Result<(Bytes, &'static str), (StatusCode, String)> {
    let (path, info) = state.queue.resolve_item(id)
        .ok_or_else(|| (StatusCode::NOT_FOUND, "media not found".to_owned()))?;
    let track = info.as_ref().and_then(|m| m.subtitle_tracks.iter().find(|t| t.index == track_index))
        .ok_or_else(|| (StatusCode::NOT_FOUND, "subtitle track not found".to_owned()))?;
    state
        .subtitles
        .get_or_extract_embedded(id, &path, track, || state.queue.resolve_item(id).is_some())
        .await
}

const DISCOVERY_UDP_PORT: u16 = 45880;
const DISCOVERY_REQUEST: &str = "WABOOCAST_DISCOVER";
const DISCOVERY_RESPONSE_PREFIX: &str = "WABOOCAST_SERVER:";

async fn run_discovery_responder(socket: UdpSocket, http_port: u16) {
    let response = format!("{DISCOVERY_RESPONSE_PREFIX}{http_port}");
    let mut buf = [0u8; 128];
    while let Ok((len, peer)) = socket.recv_from(&mut buf).await {
        let payload = std::str::from_utf8(&buf[..len]).map(str::trim);
        if payload == Ok(DISCOVERY_REQUEST) {
            let _ = socket.send_to(response.as_bytes(), peer).await;
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    let (encoder_tx, hw_encoder) = tokio::sync::watch::channel(None);
    tokio::spawn(async move {
        let detected = transcode::detect_hw_encoder().await;
        println!("Hardware encoder: {}", detected.as_str());
        encoder_tx.send_replace(Some(detected));
    });

    let queue = match QueueState::from_paths(&cli.files).await {
        Ok(queue) => queue,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let pin = match cli.pin {
        Some(pin) => pin,
        None => match auth::generate_pin() {
            Ok(pin) => pin,
            Err(err) => {
                eprintln!("error: failed to generate pairing PIN: {err}");
                return ExitCode::FAILURE;
            }
        },
    };

    let addr = SocketAddr::new(cli.bind, cli.port);
    let listener = match TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(err) => {
            eprintln!("error: failed to bind {addr}: {err}");
            return ExitCode::FAILURE;
        }
    };

    let local_addr = listener.local_addr().unwrap_or(addr);
    let files_loaded = queue.len();
    let auth = AuthState::new(pin);
    println!("waboocast listening on http://{local_addr} ({files_loaded} file(s) loaded)");
    if let Some(ts_ip) = mdns::detect_tailscale_ipv4() {
        println!("Tailscale: http://{ts_ip}:{}", local_addr.port());
    }
    println!("pairing PIN: {}", auth.pin());

    let discovery_addr = SocketAddr::new(cli.bind, DISCOVERY_UDP_PORT);
    match UdpSocket::bind(discovery_addr).await {
        Ok(socket) => {
            println!("LAN discovery listening on udp://{discovery_addr}");
            tokio::spawn(run_discovery_responder(socket, local_addr.port()));
        }
        Err(err) => {
            eprintln!("warning: LAN discovery unavailable on udp://{discovery_addr}: {err}");
        }
    }

    let _mdns_handle = mdns::spawn_mdns_responder(local_addr.port()).await;

    let state = AppState {
        queue,
        playback: PlaybackStateStore::new(),
        subtitles: SubtitleState::new(),
        series_prefs: series::SeriesPrefsStore::load_default(),
        thumbnails: ThumbnailCache::with_default_budget(),
        auth,
        hw_encoder,
        http_port: local_addr.port(),
    };
    auto_scan_subtitles_for_items(&state).await;
    if let Some(ref cur) = state.queue.current_id() {
        apply_series_preferences(&state, cur).await;
    }

    #[cfg(windows)]
    if !cli.no_browser && (local_addr.ip().is_loopback() || local_addr.ip().is_unspecified()) {
        let host = if local_addr.is_ipv4() { "127.0.0.1" } else { "[::1]" };
        let url = format!("http://{host}:{}/", local_addr.port());
        println!("Panel local: {url}");
        if let Err(err) = std::process::Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", &url])
            .spawn()
        {
            eprintln!("No se pudo abrir el navegador ({err}). Abre {url}");
        }
    }

    let mut stop = state.auth.shutdown_listener();
    let mut drain = stop.clone();
    let server = axum::serve(
        listener,
        build_router(state).into_make_service_with_connect_info::<SocketAddr>(),
    ).with_graceful_shutdown(async move {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => (),
            _ = stop.wait_for(|requested| *requested) => (),
        }
    });
    tokio::select! {
        result = std::future::IntoFuture::into_future(server) => {
            if let Err(err) = result {
                eprintln!("error: server failed: {err}");
                return ExitCode::FAILURE;
            }
        }
        // A paused client can hold an HTTP range or FFmpeg stream indefinitely.
        _ = async {
            let _ = drain.wait_for(|requested| *requested).await;
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        } => (),
    }

    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests;
