//! Typed IPC protocol between `deckpad-daemon` and clients (`deckpad-gui`, `deckpad-cli`).

use crate::sound::{RoutingTarget, SoundId};
use serde::{Deserialize, Serialize};

/// Commands sent by clients to `deckpad-daemon`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DaemonCommand {
    Ping,
    GetStatus,
    PlaySound {
        sound_id: SoundId,
        routing: Option<RoutingTarget>,
    },
    PlayIndex {
        index: u32,
        routing: Option<RoutingTarget>,
    },
    StopAll,
    TogglePause,
    SetMasterVolumeDb(f32),
    SetMicMuted(bool),
    TriggerDeckKey {
        deck_id: String,
        key_index: usize,
    },
}

/// Synchronous responses from `deckpad-daemon`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DaemonResponse {
    Pong,
    Ok,
    Status(DaemonStatus),
    Error(String),
}

/// Snapshot of daemon runtime state.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub backend_name: String,
    pub active_sounds: usize,
    pub is_paused: bool,
    pub mic_muted: bool,
    pub master_volume_db: f32,
    pub connected_decks: Vec<String>,
}

/// Live events pushed from `deckpad-daemon` to subscribed clients (GUI meters, progress, deck updates).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DaemonEvent {
    Levels {
        mic_rms: f32,
        mic_peak: f32,
        soundboard_rms: f32,
        soundboard_peak: f32,
    },
    PlaybackProgress {
        sound_id: SoundId,
        position_ms: u64,
        duration_ms: u64,
    },
    PlaybackStopped {
        sound_id: SoundId,
    },
    DeckConnected {
        deck_id: String,
    },
    DeckDisconnected {
        deck_id: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_command_serializes_json() {
        let cmd = DaemonCommand::PlayIndex {
            index: 1,
            routing: Some(RoutingTarget::MicAndSpeakers),
        };
        let raw = serde_json::to_string(&cmd).unwrap();
        let parsed: DaemonCommand = serde_json::from_str(&raw).unwrap();
        assert_eq!(cmd, parsed);
    }
}
