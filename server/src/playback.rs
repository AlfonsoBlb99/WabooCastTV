use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

const BROADCAST_CAPACITY: usize = 64;

pub const MAX_PLAYBACK_BODY_BYTES: usize = 4 * 1024;
pub const MIN_PLAYBACK_SPEED: f32 = 0.25;
pub const MAX_PLAYBACK_SPEED: f32 = 4.0;
pub const MAX_VOLUME: u8 = 100;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlaybackState {
    pub playing: bool,
    pub buffering: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub speed: f32,
    pub volume: u8,
    pub current_id: Option<String>,
    pub updated_at_ms: u64,
    #[serde(default)]
    pub player_connected: bool,
    #[serde(default)]
    pub audio_track: usize,
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            playing: false,
            buffering: false,
            position_ms: 0,
            duration_ms: 0,
            speed: 1.0,
            volume: MAX_VOLUME,
            current_id: None,
            updated_at_ms: 0,
            player_connected: false,
            audio_track: 0,
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct PlaybackReport {
    pub playing: bool,
    pub buffering: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    pub speed: f32,
    pub volume: u8,
    #[serde(default)]
    pub current_id: Option<String>,
    #[serde(default)]
    pub audio_track: usize,
}

impl PlaybackReport {
    pub fn validate(&self) -> Result<(), String> {
        validate_speed(self.speed)?;
        validate_volume(self.volume)?;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PlaybackCommand {
    PlaybackPause,
    PlaybackResume,
    PlaybackToggle,
    Seek { position_ms: u64 },
    SeekRelative { delta_ms: i64 },
    SetSpeed { speed: f32 },
    SetVolume { volume: u8 },
    SetAudioTrack { track_index: usize },
}

impl PlaybackCommand {
    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::SetSpeed { speed } => validate_speed(*speed),
            Self::SetVolume { volume } => validate_volume(*volume),
            Self::SetAudioTrack { track_index } => {
                if *track_index > 64 {
                    Err("audio track_index out of range".to_string())
                } else {
                    Ok(())
                }
            }
            Self::PlaybackPause
            | Self::PlaybackResume
            | Self::PlaybackToggle
            | Self::Seek { .. }
            | Self::SeekRelative { .. } => Ok(()),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PlaybackStateEvent {
    PlaybackState { playback: PlaybackState },
}

#[derive(Clone)]
pub struct PlaybackStateStore {
    inner: Arc<PlaybackInner>,
}

#[derive(Clone, Debug)]
pub enum ControlFrame {
    Command(PlaybackCommand, Option<String>),
    Ack(String),
}

struct PlaybackInner {
    state: RwLock<PlaybackState>,
    connected_players: AtomicUsize,
    state_tx: broadcast::Sender<PlaybackState>,
    cmd_tx: broadcast::Sender<ControlFrame>,
}

impl PlaybackStateStore {
    pub fn new() -> Self {
        let (state_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let (cmd_tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            inner: Arc::new(PlaybackInner {
                state: RwLock::new(PlaybackState::default()),
                connected_players: AtomicUsize::new(0),
                state_tx,
                cmd_tx,
            }),
        }
    }

    pub fn register_player(&self, broadcast_state: bool) -> usize {
        let mut state = self.inner.state.write().unwrap_or_else(|e| e.into_inner());
        let count = self.inner.connected_players.fetch_add(1, Ordering::SeqCst) + 1;
        state.player_connected = true;
        if broadcast_state {
            let _ = self.inner.state_tx.send(state.clone());
        }
        count
    }

    pub fn unregister_player(&self) -> usize {
        let mut state = self.inner.state.write().unwrap_or_else(|e| e.into_inner());
        let count = self.inner.connected_players.load(Ordering::SeqCst).saturating_sub(1);
        self.inner.connected_players.store(count, Ordering::SeqCst);
        if count == 0 {
            state.player_connected = false;
            state.playing = false;
            state.buffering = false;
            let _ = self.inner.state_tx.send(state.clone());
        }
        count
    }

    pub fn snapshot(&self) -> PlaybackState {
        self.inner
            .state
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn subscribe_state(&self) -> broadcast::Receiver<PlaybackState> {
        self.inner.state_tx.subscribe()
    }

    pub fn subscribe_commands(&self) -> broadcast::Receiver<ControlFrame> {
        self.inner.cmd_tx.subscribe()
    }

    pub fn update_from_report(&self, report: PlaybackReport) -> Result<PlaybackState, String> {
        report.validate()?;
        let mut guard = self.inner.state.write().unwrap_or_else(|e| e.into_inner());
        let player_connected = guard.player_connected;
        let next = PlaybackState {
            playing: report.playing,
            buffering: report.buffering,
            position_ms: report.position_ms,
            duration_ms: report.duration_ms,
            speed: report.speed,
            volume: report.volume,
            current_id: report.current_id,
            updated_at_ms: now_unix_ms(),
            player_connected,
            audio_track: report.audio_track,
        };
        *guard = next.clone();
        let _ = self.inner.state_tx.send(next.clone());
        Ok(next)
    }

    pub fn set_local_audio(&self, index: usize) {
        let mut state = self.inner.state.write().unwrap_or_else(|e| e.into_inner());
        if !state.player_connected && state.audio_track != index {
            state.audio_track = index;
            let _ = self.inner.state_tx.send(state.clone());
        }
    }

    pub fn dispatch_command(&self, cmd: PlaybackCommand) -> Result<(), String> {
        self.dispatch_tracked(cmd, None)
    }

    pub fn acknowledge(&self, id: String) {
        let _ = self.inner.cmd_tx.send(ControlFrame::Ack(id));
    }

    pub fn dispatch_tracked(&self, cmd: PlaybackCommand, id: Option<String>) -> Result<(), String> {
        cmd.validate()?;
        if self.inner.connected_players.load(Ordering::SeqCst) == 0 {
            if let PlaybackCommand::SetAudioTrack { track_index } = cmd {
                self.set_local_audio(track_index);
                if let Some(id) = id {
                    self.acknowledge(id);
                }
                return Ok(());
            }
            return Err("Android TV desconectado. Orden no enviada.".into());
        }
        let _ = self.inner.cmd_tx.send(ControlFrame::Command(cmd, id));
        Ok(())
    }
}

fn validate_speed(speed: f32) -> Result<(), String> {
    if !speed.is_finite() || !(MIN_PLAYBACK_SPEED..=MAX_PLAYBACK_SPEED).contains(&speed) {
        return Err(format!(
            "speed must be between {MIN_PLAYBACK_SPEED} and {MAX_PLAYBACK_SPEED}"
        ));
    }
    Ok(())
}

fn validate_volume(volume: u8) -> Result<(), String> {
    if volume > MAX_VOLUME {
        return Err(format!("volume must be between 0 and {MAX_VOLUME}"));
    }
    Ok(())
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_audio_broadcasts_changes_including_zero_without_a_player() {
        let store = PlaybackStateStore::new();
        let mut updates = store.subscribe_state();
        for track_index in [2, 0] {
            store.dispatch_command(PlaybackCommand::SetAudioTrack { track_index }).unwrap();
            assert_eq!(updates.try_recv().unwrap().audio_track, track_index);
            assert_eq!(store.snapshot().audio_track, track_index);
        }
        assert!(store.dispatch_command(PlaybackCommand::PlaybackPause).is_err());
    }

    #[test]
    fn command_validation_accepts_valid_and_rejects_invalid_values() {
        for valid in [
            PlaybackCommand::PlaybackPause,
            PlaybackCommand::PlaybackResume,
            PlaybackCommand::PlaybackToggle,
            PlaybackCommand::Seek { position_ms: 0 },
            PlaybackCommand::Seek { position_ms: 90_000 },
            PlaybackCommand::SeekRelative { delta_ms: 3000 },
            PlaybackCommand::SeekRelative { delta_ms: -3000 },
            PlaybackCommand::SetSpeed { speed: 0.25 },
            PlaybackCommand::SetSpeed { speed: 1.0 },
            PlaybackCommand::SetSpeed { speed: 2.0 },
            PlaybackCommand::SetSpeed { speed: 4.0 },
            PlaybackCommand::SetVolume { volume: 0 },
            PlaybackCommand::SetVolume { volume: 50 },
            PlaybackCommand::SetVolume { volume: 100 },
        ] {
            assert!(valid.validate().is_ok(), "expected valid: {valid:?}");
        }

        for invalid in [
            PlaybackCommand::SetSpeed { speed: 0.0 },
            PlaybackCommand::SetSpeed { speed: 0.24 },
            PlaybackCommand::SetSpeed { speed: 4.01 },
            PlaybackCommand::SetSpeed { speed: -1.0 },
            PlaybackCommand::SetSpeed { speed: f32::NAN },
            PlaybackCommand::SetSpeed {
                speed: f32::INFINITY,
            },
            PlaybackCommand::SetVolume { volume: 101 },
            PlaybackCommand::SetVolume { volume: 255 },
        ] {
            assert!(invalid.validate().is_err(), "expected invalid: {invalid:?}");
        }
    }

    #[test]
    fn report_updates_state_and_broadcasts_with_timestamp() {
        let store = PlaybackStateStore::new();
        let mut rx = store.subscribe_state();

        let state = store
            .update_from_report(PlaybackReport {
                playing: true,
                buffering: false,
                position_ms: 12_345,
                duration_ms: 120_000,
                speed: 2.0,
                volume: 65,
                current_id: Some("item-1".to_string()),
                audio_track: 1,
            })
            .expect("valid report");

        assert!(state.playing);
        assert_eq!(state.position_ms, 12_345);
        assert_eq!(state.speed, 2.0);
        assert_eq!(state.volume, 65);
        assert_eq!(state.audio_track, 1);
        assert!(state.updated_at_ms > 0);
        assert_eq!(store.snapshot(), state);
        assert_eq!(rx.try_recv().expect("broadcast received"), state);

        assert!(store
            .update_from_report(PlaybackReport {
                playing: false,
                buffering: false,
                position_ms: 0,
                duration_ms: 0,
                speed: 5.0,
                volume: 50,
                current_id: None,
                audio_track: 0,
            })
            .is_err());
    }

    #[test]
    fn overlapping_sessions_only_disconnect_on_last_drop() {
        let store = PlaybackStateStore::new();
        let mut events = store.subscribe_state();
        assert_eq!(store.register_player(true), 1);
        assert_eq!(store.register_player(false), 2);
        assert_eq!(store.unregister_player(), 1);
        assert!(store.snapshot().player_connected);
        assert_eq!(store.unregister_player(), 0);
        assert!(events.try_recv().unwrap().player_connected);
        assert!(!events.try_recv().unwrap().player_connected);
        assert!(!store.snapshot().player_connected);
    }
}
