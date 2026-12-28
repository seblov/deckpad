//! Typed IPC protocol between `deckpad-daemon` and clients (`deckpad-gui`, `deckpad-cli`).

use crate::config::AppConfig;
use crate::deck::{DeckDeviceKind, DeckKey, DeckProfile};
use crate::library::SoundLibrary;
use crate::sound::{RoutingTarget, SoundId};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::PathBuf;
use thiserror::Error;

/// Maximum accepted JSON payload size for one IPC frame (64 MiB).
pub const MAX_FRAME_SIZE: usize = 64 * 1024 * 1024;

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("IPC JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("IPC frame of {actual} bytes exceeds maximum of {max} bytes")]
    FrameTooLarge { actual: usize, max: usize },
    #[error("truncated IPC frame")]
    TruncatedFrame,
    #[error("IPC frame has {extra} trailing bytes")]
    TrailingBytes { extra: usize },
}

/// Local IPC endpoint shared by daemon and clients:
/// `\\.\pipe\deckpad_ipc` on Windows, `$XDG_RUNTIME_DIR/deckpad.sock` or `/tmp/deckpad.sock` on Unix.
pub fn default_ipc_endpoint() -> String {
    #[cfg(windows)]
    {
        r"\\.\pipe\deckpad_ipc".to_string()
    }
    #[cfg(unix)]
    {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|value| !value.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::path::PathBuf::from("/tmp"));
        dir.join("deckpad.sock").to_string_lossy().into_owned()
    }
    #[cfg(not(any(windows, unix)))]
    {
        "/tmp/deckpad.sock".to_string()
    }
}

/// Encodes a value as a length-prefixed (u32 little-endian) JSON frame.
pub fn encode_frame<T: Serialize>(value: &T) -> Result<Vec<u8>, IpcError> {
    let payload = serde_json::to_vec(value)?;
    if payload.len() > MAX_FRAME_SIZE {
        return Err(IpcError::FrameTooLarge {
            actual: payload.len(),
            max: MAX_FRAME_SIZE,
        });
    }
    let mut frame = Vec::with_capacity(4 + payload.len());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(&payload);
    Ok(frame)
}

/// Decodes exactly one length-prefixed JSON frame from `bytes`.
pub fn decode_frame<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, IpcError> {
    if bytes.len() < 4 {
        return Err(IpcError::TruncatedFrame);
    }
    let len = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if len > MAX_FRAME_SIZE {
        return Err(IpcError::FrameTooLarge {
            actual: len,
            max: MAX_FRAME_SIZE,
        });
    }
    let frame_len = 4 + len;
    if bytes.len() < frame_len {
        return Err(IpcError::TruncatedFrame);
    }
    if bytes.len() > frame_len {
        return Err(IpcError::TrailingBytes {
            extra: bytes.len() - frame_len,
        });
    }
    Ok(serde_json::from_slice(&bytes[4..])?)
}

/// Writes a value as one length-prefixed JSON frame.
pub fn write_frame<W: Write, T: Serialize>(writer: &mut W, value: &T) -> Result<(), IpcError> {
    let frame = encode_frame(value)?;
    writer.write_all(&frame)?;
    Ok(())
}

/// Reads one length-prefixed JSON frame, rejecting oversized frames before allocating.
pub fn read_frame<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<T, IpcError> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header)?;
    let len = u32::from_le_bytes(header) as usize;
    if len > MAX_FRAME_SIZE {
        return Err(IpcError::FrameTooLarge {
            actual: len,
            max: MAX_FRAME_SIZE,
        });
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload)?;
    Ok(serde_json::from_slice(&payload)?)
}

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
    ListAudioDevices,
    SetAudioDevices {
        input_device: Option<String>,
        output_device: Option<String>,
        #[serde(default)]
        mic_output_device: Option<String>,
    },
    GetConfig,
    UpdateConfig(AppConfig),
    /// Replace the daemon's sound library (and persist `library.json`).
    SyncLibrary {
        library: SoundLibrary,
    },
    ListPhysicalDecks,
    RefreshPhysicalDecks,
    SetDeckBrightness {
        deck_id: String,
        percent: u8,
    },
    BindAndUploadDeckKey {
        deck_id: String,
        key_index: u8,
        label: String,
        color_hex: String,
        sound_index: Option<u32>,
    },
    PushDeckToHardware {
        deck_id: String,
    },
    ResetPhysicalDeck {
        deck_id: String,
    },
    /// Replace a physical deck's full multi-page profile and persist `decks.json`.
    SyncDeckProfile {
        deck_id: String,
        profile: DeckProfile,
    },
    GetDeckProfile {
        deck_id: String,
    },
    /// Switch the physical deck's active page and upload its keys to hardware.
    SetDeckPage {
        deck_id: String,
        page_index: usize,
    },
    /// Bind one key on a specific page, persist `decks.json`, and upload if active.
    BindDeckKey {
        deck_id: String,
        page_index: usize,
        key_index: u8,
        key: DeckKey,
    },
    /// Clear one key on a specific page, persist `decks.json`, and blank hardware slot if active.
    ClearDeckKey {
        deck_id: String,
        page_index: usize,
        key_index: u8,
    },
    /// Start audio recording from microphone, speakers loopback, or both.
    StartRecording {
        source: IpcRecordingSource,
        #[serde(default)]
        format: Option<IpcRecordingFormat>,
    },
    /// Stop the active audio recording, optionally saving to disk and importing into the library.
    StopRecording {
        #[serde(default)]
        output_path: Option<PathBuf>,
        #[serde(default)]
        format: Option<IpcRecordingFormat>,
        #[serde(default)]
        import_to_library: bool,
        #[serde(default)]
        title: Option<String>,
    },
    /// Query live recording state, peak meter, and elapsed duration in milliseconds.
    GetRecordingStatus,
    /// List all discovered Elgato `.sdPlugin` bundles and their runtime status.
    ListPlugins,
    /// Rescan plugin directories on disk for newly added/removed `.sdPlugin` bundles.
    RescanPlugins,
    /// Install a `.sdPlugin` directory or `.streamDeckPlugin` archive into DeckPad's plugins folder.
    InstallPlugin {
        source_path: PathBuf,
    },
    /// Start an installed `.sdPlugin` process under the localhost WebSocket plugin host.
    StartPlugin {
        plugin_id: String,
    },
    /// Stop a running `.sdPlugin` process.
    StopPlugin {
        plugin_id: String,
    },
    /// Dispatch a keyDown/keyUp event to a running plugin action.
    TriggerPluginAction {
        action_uuid: String,
        context: String,
        #[serde(default)]
        settings: serde_json::Value,
        #[serde(default)]
        is_key_up: bool,
    },
    /// Query dynamic key visual overrides (title, state, alert/ok) pushed by running plugins.
    GetPluginKeyStates,
}

/// Action metadata exposed by an installed `.sdPlugin` manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcPluginAction {
    pub uuid: String,
    pub name: String,
    #[serde(default)]
    pub tooltip: Option<String>,
    #[serde(default)]
    pub icon_path: Option<PathBuf>,
    #[serde(default)]
    pub controllers: Vec<String>,
    #[serde(default = "default_true")]
    pub supported_in_multi_actions: bool,
}

fn default_true() -> bool {
    true
}

/// Summary of an installed `.sdPlugin` bundle exposed over IPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcPluginInfo {
    pub id: String,
    pub name: String,
    pub author: String,
    pub version: String,
    pub description: String,
    #[serde(default)]
    pub category: Option<String>,
    pub path: PathBuf,
    pub sdk_version: u32,
    pub running: bool,
    #[serde(default)]
    pub encrypted: bool,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub actions: Vec<IpcPluginAction>,
}

/// Dynamic visual state pushed by a running plugin for a specific key context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct IpcPluginKeyState {
    pub context: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub state: Option<u32>,
    #[serde(default)]
    pub alert: bool,
    #[serde(default)]
    pub ok: bool,
}

/// Recording capture source exposed over IPC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IpcRecordingSource {
    #[default]
    Microphone,
    Speakers,
    Both,
}

/// Alias for [`IpcRecordingSource`] used by the GUI recorder panel.
pub type CaptureSource = IpcRecordingSource;

/// Output encoding format for saved recordings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IpcRecordingFormat {
    #[default]
    Wav,
    Flac,
}

/// Live recording state and metering snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordingStatus {
    pub is_recording: bool,
    pub source: Option<IpcRecordingSource>,
    /// Live peak amplitude in `0.0..=1.0`.
    pub peak_linear: f32,
    /// Live peak amplitude in dBFS.
    pub peak_db: f32,
    /// Elapsed recorded duration in milliseconds.
    pub position_ms: u64,
    /// Path to the most recently saved recording, if any.
    #[serde(default)]
    pub last_recorded_path: Option<PathBuf>,
}

/// One audio endpoint exposed for input/output device selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcAudioDevice {
    pub id: String,
    pub name: String,
    pub is_input: bool,
    pub is_output: bool,
    pub is_default: bool,
}

/// One physical Stream Deck known to the daemon's hardware manager.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PhysicalDeckInfo {
    pub id: String,
    pub name: String,
    pub kind: DeckDeviceKind,
    pub serial: Option<String>,
    pub rows: u8,
    pub cols: u8,
    pub brightness: u8,
    #[serde(default)]
    pub active_page: usize,
}

/// Synchronous responses from `deckpad-daemon`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DaemonResponse {
    Pong,
    Ok,
    Status(DaemonStatus),
    AudioDevices(Vec<IpcAudioDevice>),
    Config(AppConfig),
    PhysicalDecks {
        decks: Vec<PhysicalDeckInfo>,
        elgato_software_running: bool,
    },
    DeckProfile {
        profile: Option<DeckProfile>,
        active_page: usize,
    },
    RecordingStatus(RecordingStatus),
    RecordingStopped {
        path: Option<PathBuf>,
        duration_ms: u64,
        sound_id: Option<SoundId>,
    },
    Plugins(Vec<IpcPluginInfo>),
    PluginInstalled(IpcPluginInfo),
    PluginKeyStates(Vec<IpcPluginKeyState>),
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
    /// Whether a live speaker output stream is currently running.
    #[serde(default)]
    pub audio_stream_active: bool,
    /// Last error opening or switching the speaker output stream, if any.
    #[serde(default)]
    pub audio_error: Option<String>,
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

    #[test]
    fn frame_round_trips_command() {
        let cmd = DaemonCommand::PlayIndex {
            index: 7,
            routing: Some(RoutingTarget::MicOnly),
        };
        let frame = encode_frame(&cmd).expect("encode frame");
        let decoded: DaemonCommand = decode_frame(&frame).expect("decode frame");
        assert_eq!(decoded, cmd);
    }

    #[test]
    fn write_and_read_multiple_frames() {
        let first = DaemonResponse::Pong;
        let second = DaemonResponse::Status(DaemonStatus {
            backend_name: "test".to_string(),
            active_sounds: 2,
            is_paused: false,
            mic_muted: true,
            master_volume_db: -6.0,
            connected_decks: vec!["deck-1".to_string()],
            audio_stream_active: false,
            audio_error: None,
        });
        let mut stream = Vec::new();
        write_frame(&mut stream, &first).expect("write first frame");
        write_frame(&mut stream, &second).expect("write second frame");

        let mut reader = std::io::Cursor::new(stream);
        let got_first: DaemonResponse = read_frame(&mut reader).expect("read first frame");
        let got_second: DaemonResponse = read_frame(&mut reader).expect("read second frame");
        assert_eq!(got_first, first);
        assert_eq!(got_second, second);
    }

    #[test]
    fn oversized_frame_is_rejected() {
        let header = ((MAX_FRAME_SIZE + 1) as u32).to_le_bytes();
        assert!(matches!(
            decode_frame::<DaemonCommand>(&header),
            Err(IpcError::FrameTooLarge { .. })
        ));
        assert!(matches!(
            read_frame::<_, DaemonCommand>(&mut std::io::Cursor::new(header)),
            Err(IpcError::FrameTooLarge { .. })
        ));
    }

    #[test]
    fn malformed_frames_are_rejected() {
        assert!(matches!(
            decode_frame::<DaemonCommand>(&[0, 0]),
            Err(IpcError::TruncatedFrame)
        ));

        let mut short = 10u32.to_le_bytes().to_vec();
        short.extend_from_slice(b"{}");
        assert!(matches!(
            decode_frame::<DaemonCommand>(&short),
            Err(IpcError::TruncatedFrame)
        ));

        let frame = encode_frame(&DaemonCommand::Ping).expect("encode frame");
        let mut with_trailing = frame.clone();
        with_trailing.push(0);
        assert!(matches!(
            decode_frame::<DaemonCommand>(&with_trailing),
            Err(IpcError::TrailingBytes { extra: 1 })
        ));
    }

    #[test]
    fn default_ipc_endpoint_matches_platform() {
        let endpoint = default_ipc_endpoint();
        #[cfg(windows)]
        assert_eq!(endpoint, r"\\.\pipe\deckpad_ipc");
        #[cfg(unix)]
        assert!(endpoint.ends_with("deckpad.sock"), "got {endpoint}");
    }

    fn sample_audio_device() -> IpcAudioDevice {
        IpcAudioDevice {
            id: "device-1".to_string(),
            name: "Speakers (USB Audio)".to_string(),
            is_input: false,
            is_output: true,
            is_default: true,
        }
    }

    fn sample_physical_deck() -> PhysicalDeckInfo {
        PhysicalDeckInfo {
            id: "deck-1".to_string(),
            name: "Stream Deck MK.2".to_string(),
            kind: DeckDeviceKind::ElgatoMk2,
            serial: Some("ABC123".to_string()),
            rows: 3,
            cols: 5,
            brightness: 80,
            active_page: 0,
        }
    }

    #[test]
    fn new_commands_round_trip_json_frames() {
        let mut config = AppConfig::default();
        config.audio.input_device = Some("device-1".to_string());
        let commands = vec![
            DaemonCommand::ListAudioDevices,
            DaemonCommand::SetAudioDevices {
                input_device: Some("mic-1".to_string()),
                output_device: Some("spk-1".to_string()),
                mic_output_device: Some("SFX (Elgato Virtual Audio)".to_string()),
            },
            DaemonCommand::SetAudioDevices {
                input_device: None,
                output_device: None,
                mic_output_device: None,
            },
            DaemonCommand::GetConfig,
            DaemonCommand::UpdateConfig(config),
            DaemonCommand::SyncLibrary {
                library: SoundLibrary::default(),
            },
            DaemonCommand::ListPhysicalDecks,
            DaemonCommand::RefreshPhysicalDecks,
            DaemonCommand::SetDeckBrightness {
                deck_id: "deck-1".to_string(),
                percent: 60,
            },
            DaemonCommand::BindAndUploadDeckKey {
                deck_id: "deck-1".to_string(),
                key_index: 4,
                label: "Airhorn".to_string(),
                color_hex: "#ff8800".to_string(),
                sound_index: Some(12),
            },
            DaemonCommand::PushDeckToHardware {
                deck_id: "deck-1".to_string(),
            },
            DaemonCommand::ResetPhysicalDeck {
                deck_id: "deck-1".to_string(),
            },
            DaemonCommand::SyncDeckProfile {
                deck_id: "deck-1".to_string(),
                profile: DeckProfile {
                    id: uuid::Uuid::new_v4(),
                    name: "Sync Test".to_string(),
                    device_kind: DeckDeviceKind::ElgatoMk2,
                    pages: vec![crate::deck::DeckPage {
                        id: uuid::Uuid::new_v4(),
                        name: "Main".to_string(),
                        keys: std::collections::BTreeMap::new(), dials: Default::default()
                    }],
                },
            },
            DaemonCommand::GetDeckProfile {
                deck_id: "deck-1".to_string(),
            },
            DaemonCommand::SetDeckPage {
                deck_id: "deck-1".to_string(),
                page_index: 1,
            },
            DaemonCommand::BindDeckKey {
                deck_id: "deck-1".to_string(),
                page_index: 0,
                key_index: 2,
                key: DeckKey {
                    visual: crate::deck::KeyVisual::default(),
                    action: crate::deck::DeckAction::StopAll,
                },
            },
            DaemonCommand::StartRecording {
                source: IpcRecordingSource::Both,
                format: Some(IpcRecordingFormat::Flac),
            },
            DaemonCommand::StopRecording {
                output_path: Some(PathBuf::from("/tmp/clip.wav")),
                format: Some(IpcRecordingFormat::Wav),
                import_to_library: true,
                title: Some("My Clip".to_string()),
            },
            DaemonCommand::GetRecordingStatus,
        ];

        for cmd in commands {
            let json = serde_json::to_string(&cmd).expect("serialize command json");
            let from_json: DaemonCommand = serde_json::from_str(&json).expect("parse command json");
            assert_eq!(from_json, cmd);

            let frame = encode_frame(&cmd).expect("encode command frame");
            let from_frame: DaemonCommand = decode_frame(&frame).expect("decode command frame");
            assert_eq!(from_frame, cmd);
        }
    }

    #[test]
    fn daemon_status_deserializes_without_audio_health_fields() {
        let json = r#"{
            "backend_name": "cpal-wasapi",
            "active_sounds": 0,
            "is_paused": false,
            "mic_muted": false,
            "master_volume_db": 0.0,
            "connected_decks": []
        }"#;
        let status: DaemonStatus = serde_json::from_str(json).expect("parse legacy status json");
        assert!(!status.audio_stream_active);
        assert_eq!(status.audio_error, None);
    }

    #[test]
    fn new_responses_round_trip_json_frames() {
        let responses = vec![
            DaemonResponse::AudioDevices(vec![
                sample_audio_device(),
                IpcAudioDevice {
                    id: "device-2".to_string(),
                    name: "Microphone (USB Audio)".to_string(),
                    is_input: true,
                    is_output: false,
                    is_default: false,
                },
            ]),
            DaemonResponse::Config(AppConfig::default()),
            DaemonResponse::PhysicalDecks {
                decks: vec![sample_physical_deck()],
                elgato_software_running: true,
            },
            DaemonResponse::PhysicalDecks {
                decks: Vec::new(),
                elgato_software_running: false,
            },
            DaemonResponse::DeckProfile {
                profile: None,
                active_page: 0,
            },
            DaemonResponse::RecordingStatus(RecordingStatus {
                is_recording: true,
                source: Some(IpcRecordingSource::Microphone),
                peak_linear: 0.625,
                peak_db: -4.08,
                position_ms: 1250,
                last_recorded_path: Some(PathBuf::from("/tmp/prev.wav")),
            }),
            DaemonResponse::RecordingStopped {
                path: Some(PathBuf::from("/tmp/clip.flac")),
                duration_ms: 2500,
                sound_id: Some(SoundId::new()),
            },
        ];

        for response in responses {
            let json = serde_json::to_string(&response).expect("serialize response json");
            let from_json: DaemonResponse =
                serde_json::from_str(&json).expect("parse response json");
            assert_eq!(from_json, response);

            let frame = encode_frame(&response).expect("encode response frame");
            let from_frame: DaemonResponse = decode_frame(&frame).expect("decode response frame");
            assert_eq!(from_frame, response);
        }
    }
}
