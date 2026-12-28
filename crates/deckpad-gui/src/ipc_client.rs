//! On-demand local IPC client for `deckpad-daemon`.
//!
//! Uses length-prefixed JSON frames over the platform default endpoint
//! (`\\.\pipe\deckpad_ipc` on Windows, `$XDG_RUNTIME_DIR/deckpad.sock` on Unix).
//! When no daemon is reachable the client cleanly reports standalone mode; every
//! request simply returns `None` until [`IpcClient::reconnect`] succeeds.

use deckpad_core::config::AppConfig;
use deckpad_core::deck::{DeckKey, DeckProfile};
use deckpad_core::ipc::{
    CaptureSource, DaemonCommand, DaemonResponse, DaemonStatus, IpcAudioDevice, IpcPluginInfo,
    IpcPluginKeyState, IpcRecordingFormat, PhysicalDeckInfo, RecordingStatus,
    default_ipc_endpoint, encode_frame, read_frame,
};
use deckpad_core::sound::{RoutingTarget, SoundId};
use std::io::{Read, Write};
use std::time::Duration;

/// Read/write timeout applied to Unix sockets so the UI never blocks on a stalled daemon.
pub const IPC_TIMEOUT: Duration = Duration::from_millis(500);

enum IpcStream {
    #[cfg(windows)]
    Pipe(std::fs::File),
    #[cfg(unix)]
    Unix(std::os::unix::net::UnixStream),
    #[cfg(not(any(windows, unix)))]
    Unsupported,
}

impl Read for IpcStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            #[cfg(windows)]
            Self::Pipe(stream) => stream.read(buf),
            #[cfg(unix)]
            Self::Unix(stream) => stream.read(buf),
            #[cfg(not(any(windows, unix)))]
            Self::Unsupported => Err(unsupported_endpoint()),
        }
    }
}

impl Write for IpcStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            #[cfg(windows)]
            Self::Pipe(stream) => stream.write(buf),
            #[cfg(unix)]
            Self::Unix(stream) => stream.write(buf),
            #[cfg(not(any(windows, unix)))]
            Self::Unsupported => Err(unsupported_endpoint()),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            #[cfg(windows)]
            Self::Pipe(stream) => stream.flush(),
            #[cfg(unix)]
            Self::Unix(stream) => stream.flush(),
            #[cfg(not(any(windows, unix)))]
            Self::Unsupported => Err(unsupported_endpoint()),
        }
    }
}

#[cfg(not(any(windows, unix)))]
fn unsupported_endpoint() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "local IPC is not supported on this platform",
    )
}

fn open_stream(endpoint: &str) -> std::io::Result<IpcStream> {
    #[cfg(windows)]
    {
        let pipe = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(endpoint)?;
        Ok(IpcStream::Pipe(pipe))
    }
    #[cfg(unix)]
    {
        let socket = std::os::unix::net::UnixStream::connect(endpoint)?;
        socket.set_read_timeout(Some(IPC_TIMEOUT))?;
        socket.set_write_timeout(Some(IPC_TIMEOUT))?;
        Ok(IpcStream::Unix(socket))
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = endpoint;
        Err(unsupported_endpoint())
    }
}

/// Synchronous, caller-driven IPC client. Never reconnects automatically: callers
/// decide when to retry via [`IpcClient::reconnect`].
pub struct IpcClient {
    endpoint: String,
    stream: Option<IpcStream>,
    last_error: Option<String>,
    #[cfg(test)]
    test_responses: Option<std::collections::VecDeque<DaemonResponse>>,
    #[cfg(test)]
    pub(crate) sent_commands: Vec<DaemonCommand>,
}

impl IpcClient {
    pub fn new(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into(),
            stream: None,
            last_error: None,
            #[cfg(test)]
            test_responses: None,
            #[cfg(test)]
            sent_commands: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn connected_mock(responses: Vec<DaemonResponse>) -> Self {
        Self {
            endpoint: String::new(),
            stream: None,
            last_error: None,
            test_responses: Some(responses.into()),
            sent_commands: Vec::new(),
        }
    }

    pub fn with_default_endpoint() -> Self {
        Self::new(default_ipc_endpoint())
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn is_connected(&self) -> bool {
        if self.stream.is_some() {
            return true;
        }
        #[cfg(test)]
        {
            self.test_responses.is_some()
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    pub fn last_error(&self) -> Option<&str> {
        self.last_error.as_deref()
    }

    /// Drop any existing connection and attempt a fresh connection to the endpoint.
    pub fn reconnect(&mut self) -> bool {
        self.stream = None;
        match open_stream(&self.endpoint) {
            Ok(stream) => {
                self.stream = Some(stream);
                self.last_error = None;
                true
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
                false
            }
        }
    }

    pub fn disconnect(&mut self) {
        self.stream = None;
    }

    /// Send one command and read one response. Returns `None` when standalone or
    /// when the transport fails (in which case the client falls back to standalone).
    pub fn request(&mut self, command: &DaemonCommand) -> Option<DaemonResponse> {
        #[cfg(test)]
        if let Some(responses) = self.test_responses.as_mut() {
            self.sent_commands.push(command.clone());
            let response = responses.pop_front().unwrap_or(DaemonResponse::Ok);
            if let DaemonResponse::Error(message) = &response {
                self.last_error = Some(message.clone());
            }
            return Some(response);
        }
        let frame = match encode_frame(command) {
            Ok(frame) => frame,
            Err(err) => {
                self.last_error = Some(err.to_string());
                return None;
            }
        };
        let stream = self.stream.as_mut()?;
        let result: Result<DaemonResponse, deckpad_core::ipc::IpcError> = stream
            .write_all(&frame)
            .map_err(deckpad_core::ipc::IpcError::Io)
            .and_then(|()| read_frame(stream));
        match result {
            Ok(response) => {
                if let DaemonResponse::Error(message) = &response {
                    self.last_error = Some(message.clone());
                }
                Some(response)
            }
            Err(err) => {
                self.last_error = Some(err.to_string());
                self.stream = None;
                None
            }
        }
    }

    fn ok(&mut self, command: DaemonCommand) -> bool {
        matches!(
            self.request(&command),
            Some(DaemonResponse::Ok | DaemonResponse::Pong | DaemonResponse::Status(_))
        )
    }

    pub fn ping(&mut self) -> bool {
        matches!(
            self.request(&DaemonCommand::Ping),
            Some(DaemonResponse::Pong)
        )
    }

    pub fn get_status(&mut self) -> Option<DaemonStatus> {
        match self.request(&DaemonCommand::GetStatus) {
            Some(DaemonResponse::Status(status)) => Some(status),
            _ => None,
        }
    }

    pub fn play_index(&mut self, index: u32, routing: Option<RoutingTarget>) -> bool {
        self.ok(DaemonCommand::PlayIndex { index, routing })
    }

    pub fn play_sound(&mut self, sound_id: SoundId, routing: Option<RoutingTarget>) -> bool {
        self.ok(DaemonCommand::PlaySound { sound_id, routing })
    }

    pub fn stop_all(&mut self) -> bool {
        self.ok(DaemonCommand::StopAll)
    }

    pub fn toggle_pause(&mut self) -> bool {
        self.ok(DaemonCommand::TogglePause)
    }

    pub fn set_master_volume_db(&mut self, db: f32) -> bool {
        self.ok(DaemonCommand::SetMasterVolumeDb(db))
    }

    pub fn set_mic_muted(&mut self, muted: bool) -> bool {
        self.ok(DaemonCommand::SetMicMuted(muted))
    }

    pub fn trigger_deck_key(&mut self, deck_id: &str, key_index: usize) -> bool {
        self.ok(DaemonCommand::TriggerDeckKey {
            deck_id: deck_id.to_string(),
            key_index,
        })
    }

    pub fn list_audio_devices(&mut self) -> Option<Vec<IpcAudioDevice>> {
        match self.request(&DaemonCommand::ListAudioDevices) {
            Some(DaemonResponse::AudioDevices(devices)) => Some(devices),
            _ => None,
        }
    }

    pub fn set_audio_devices(
        &mut self,
        input_device: Option<String>,
        output_device: Option<String>,
        mic_output_device: Option<String>,
    ) -> bool {
        self.ok(DaemonCommand::SetAudioDevices {
            input_device,
            output_device,
            mic_output_device,
        })
    }

    pub fn get_config(&mut self) -> Option<AppConfig> {
        match self.request(&DaemonCommand::GetConfig) {
            Some(DaemonResponse::Config(config)) => Some(config),
            _ => None,
        }
    }

    pub fn update_config(&mut self, config: &AppConfig) -> bool {
        self.ok(DaemonCommand::UpdateConfig(config.clone()))
    }

    pub fn list_physical_decks(&mut self) -> Option<(Vec<PhysicalDeckInfo>, bool)> {
        match self.request(&DaemonCommand::ListPhysicalDecks) {
            Some(DaemonResponse::PhysicalDecks {
                decks,
                elgato_software_running,
            }) => Some((decks, elgato_software_running)),
            _ => None,
        }
    }

    pub fn refresh_physical_decks(&mut self) -> Option<(Vec<PhysicalDeckInfo>, bool)> {
        match self.request(&DaemonCommand::RefreshPhysicalDecks) {
            Some(DaemonResponse::PhysicalDecks {
                decks,
                elgato_software_running,
            }) => Some((decks, elgato_software_running)),
            Some(DaemonResponse::Ok) => self.list_physical_decks(),
            _ => None,
        }
    }

    pub fn set_deck_brightness(&mut self, deck_id: &str, percent: u8) -> bool {
        self.ok(DaemonCommand::SetDeckBrightness {
            deck_id: deck_id.to_string(),
            percent,
        })
    }

    pub fn bind_and_upload_deck_key(
        &mut self,
        deck_id: &str,
        key_index: u8,
        label: &str,
        color_hex: &str,
        sound_index: Option<u32>,
    ) -> bool {
        self.ok(DaemonCommand::BindAndUploadDeckKey {
            deck_id: deck_id.to_string(),
            key_index,
            label: label.to_string(),
            color_hex: color_hex.to_string(),
            sound_index,
        })
    }

    pub fn push_deck_to_hardware(&mut self, deck_id: &str) -> bool {
        self.ok(DaemonCommand::PushDeckToHardware {
            deck_id: deck_id.to_string(),
        })
    }

    pub fn reset_physical_deck(&mut self, deck_id: &str) -> bool {
        self.ok(DaemonCommand::ResetPhysicalDeck {
            deck_id: deck_id.to_string(),
        })
    }

    pub fn sync_deck_profile(&mut self, deck_id: &str, profile: &DeckProfile) -> bool {
        self.ok(DaemonCommand::SyncDeckProfile {
            deck_id: deck_id.to_string(),
            profile: profile.clone(),
        })
    }

    pub fn get_deck_profile(&mut self, deck_id: &str) -> Option<(Option<DeckProfile>, usize)> {
        match self.request(&DaemonCommand::GetDeckProfile {
            deck_id: deck_id.to_string(),
        }) {
            Some(DaemonResponse::DeckProfile {
                profile,
                active_page,
            }) => Some((profile, active_page)),
            _ => None,
        }
    }

    pub fn set_deck_page(&mut self, deck_id: &str, page_index: usize) -> bool {
        self.ok(DaemonCommand::SetDeckPage {
            deck_id: deck_id.to_string(),
            page_index,
        })
    }

    pub fn bind_deck_key(
        &mut self,
        deck_id: &str,
        page_index: usize,
        key_index: u8,
        key: &DeckKey,
    ) -> bool {
        self.ok(DaemonCommand::BindDeckKey {
            deck_id: deck_id.to_string(),
            page_index,
            key_index,
            key: key.clone(),
        })
    }

    pub fn clear_deck_key(
        &mut self,
        deck_id: &str,
        page_index: usize,
        key_index: u8,
    ) -> Result<(), String> {
        match self.request(&DaemonCommand::ClearDeckKey {
            deck_id: deck_id.to_string(),
            page_index,
            key_index,
        }) {
            Some(DaemonResponse::Ok) => Ok(()),
            Some(DaemonResponse::Error(message)) => Err(message),
            Some(_) => Err("unexpected daemon response".into()),
            None => Err(self
                .last_error
                .clone()
                .unwrap_or_else(|| "daemon not connected".into())),
        }
    }

    pub fn start_recording(
        &mut self,
        source: CaptureSource,
        format: Option<IpcRecordingFormat>,
    ) -> Result<(), String> {
        match self.request(&DaemonCommand::StartRecording { source, format }) {
            Some(DaemonResponse::Ok) => Ok(()),
            Some(DaemonResponse::Error(message)) => Err(message),
            Some(_) => Err("unexpected daemon response".into()),
            None => Err(self
                .last_error
                .clone()
                .unwrap_or_else(|| "daemon not connected".into())),
        }
    }

    pub fn stop_recording(
        &mut self,
        output_path: Option<std::path::PathBuf>,
    ) -> Result<Option<std::path::PathBuf>, String> {
        match self.request(&DaemonCommand::StopRecording {
            output_path,
            format: Some(IpcRecordingFormat::Wav),
            import_to_library: false,
            title: None,
        }) {
            Some(DaemonResponse::RecordingStopped { path, .. }) => Ok(path),
            Some(DaemonResponse::Ok) => Ok(None),
            Some(DaemonResponse::Error(message)) => Err(message),
            Some(_) => Err("unexpected daemon response".into()),
            None => Err(self
                .last_error
                .clone()
                .unwrap_or_else(|| "daemon not connected".into())),
        }
    }

    pub fn get_recorder_status(&mut self) -> Option<RecordingStatus> {
        match self.request(&DaemonCommand::GetRecordingStatus) {
            Some(DaemonResponse::RecordingStatus(status)) => Some(status),
            _ => None,
        }
    }

    pub fn list_plugins(&mut self) -> Option<Vec<IpcPluginInfo>> {
        match self.request(&DaemonCommand::ListPlugins) {
            Some(DaemonResponse::Plugins(plugins)) => Some(plugins),
            _ => None,
        }
    }

    pub fn rescan_plugins(&mut self) -> Option<Vec<IpcPluginInfo>> {
        match self.request(&DaemonCommand::RescanPlugins) {
            Some(DaemonResponse::Plugins(plugins)) => Some(plugins),
            _ => None,
        }
    }

    pub fn install_plugin(
        &mut self,
        source_path: std::path::PathBuf,
    ) -> Result<IpcPluginInfo, String> {
        match self.request(&DaemonCommand::InstallPlugin { source_path }) {
            Some(DaemonResponse::PluginInstalled(info)) => Ok(info),
            Some(DaemonResponse::Error(message)) => Err(message),
            Some(_) => Err("unexpected daemon response".into()),
            None => Err(self
                .last_error
                .clone()
                .unwrap_or_else(|| "daemon not connected".into())),
        }
    }

    pub fn start_plugin(&mut self, plugin_id: &str) -> Result<(), String> {
        match self.request(&DaemonCommand::StartPlugin {
            plugin_id: plugin_id.to_string(),
        }) {
            Some(DaemonResponse::Ok) => Ok(()),
            Some(DaemonResponse::Error(message)) => Err(message),
            Some(_) => Err("unexpected daemon response".into()),
            None => Err(self
                .last_error
                .clone()
                .unwrap_or_else(|| "daemon not connected".into())),
        }
    }

    pub fn stop_plugin(&mut self, plugin_id: &str) -> Result<(), String> {
        match self.request(&DaemonCommand::StopPlugin {
            plugin_id: plugin_id.to_string(),
        }) {
            Some(DaemonResponse::Ok) => Ok(()),
            Some(DaemonResponse::Error(message)) => Err(message),
            Some(_) => Err("unexpected daemon response".into()),
            None => Err(self
                .last_error
                .clone()
                .unwrap_or_else(|| "daemon not connected".into())),
        }
    }

    pub fn trigger_plugin_action(
        &mut self,
        action_uuid: &str,
        context: &str,
        settings: serde_json::Value,
        is_key_up: bool,
    ) -> Result<(), String> {
        match self.request(&DaemonCommand::TriggerPluginAction {
            action_uuid: action_uuid.to_string(),
            context: context.to_string(),
            settings,
            is_key_up,
        }) {
            Some(DaemonResponse::Ok) => Ok(()),
            Some(DaemonResponse::Error(message)) => Err(message),
            Some(_) => Err("unexpected daemon response".into()),
            None => Err(self
                .last_error
                .clone()
                .unwrap_or_else(|| "daemon not connected".into())),
        }
    }

    pub fn get_plugin_key_states(&mut self) -> Option<Vec<IpcPluginKeyState>> {
        match self.request(&DaemonCommand::GetPluginKeyStates) {
            Some(DaemonResponse::PluginKeyStates(states)) => Some(states),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn missing_endpoint() -> String {
        #[cfg(windows)]
        {
            format!(r"\\.\pipe\deckpad_gui_missing_{}", Uuid::new_v4())
        }
        #[cfg(unix)]
        {
            std::env::temp_dir()
                .join(format!("deckpad-gui-missing-{}.sock", Uuid::new_v4()))
                .to_string_lossy()
                .into_owned()
        }
        #[cfg(not(any(windows, unix)))]
        {
            String::from("unsupported")
        }
    }

    #[test]
    fn falls_back_to_standalone_without_daemon() {
        let mut client = IpcClient::new(missing_endpoint());
        assert!(!client.is_connected());
        assert!(!client.reconnect());
        assert!(!client.is_connected());
        assert!(client.last_error().is_some());
        assert!(!client.ping());
        assert!(client.get_status().is_none());
        assert!(!client.stop_all());
        assert!(!client.reconnect());
        assert!(!client.is_connected());
    }

    #[test]
    fn new_audio_and_deck_methods_fall_back_cleanly_without_daemon() {
        let mut client = IpcClient::new(missing_endpoint());
        assert!(!client.reconnect());
        assert!(client.list_audio_devices().is_none());
        assert!(!client.set_audio_devices(Some("Mic".into()), Some("Speakers".into()), None));
        assert!(client.get_config().is_none());
        assert!(!client.update_config(&AppConfig::default()));
        assert!(client.list_physical_decks().is_none());
        assert!(client.refresh_physical_decks().is_none());
        assert!(!client.set_deck_brightness("deck-1", 80));
        assert!(!client.bind_and_upload_deck_key(
            "deck-1",
            0,
            "Airhorn",
            "#ff8800",
            Some(1)
        ));
        assert!(!client.push_deck_to_hardware("deck-1"));
        assert!(!client.reset_physical_deck("deck-1"));
        assert!(client.clear_deck_key("deck-1", 0, 0).is_err());
        assert!(client
            .start_recording(CaptureSource::Microphone, None)
            .is_err());
        assert!(client.stop_recording(None).is_err());
        assert!(client.get_recorder_status().is_none());
        assert!(client.list_plugins().is_none());
        assert!(client.rescan_plugins().is_none());
        assert!(client.install_plugin(std::path::PathBuf::from("test.streamDeckPlugin")).is_err());
        assert!(client.start_plugin("com.example.test").is_err());
        assert!(client.stop_plugin("com.example.test").is_err());
        assert!(
            client
                .trigger_plugin_action("com.example.test.act", "ctx", serde_json::json!({}), false)
                .is_err()
        );
        assert!(client.get_plugin_key_states().is_none());
        assert!(!client.is_connected());
    }

    #[cfg(unix)]
    #[test]
    fn exchanges_framed_commands_with_unix_socket_daemon() {
        use std::os::unix::net::UnixListener;
        use std::sync::mpsc;

        let path = std::env::temp_dir().join(format!("deckpad-gui-test-{}.sock", Uuid::new_v4()));
        let listener = UnixListener::bind(&path).expect("bind test socket");
        let (tx, rx) = mpsc::channel::<DaemonCommand>();

        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            for _ in 0..5 {
                let command: DaemonCommand = read_frame(&mut stream).expect("read command");
                tx.send(command.clone()).expect("report command");
                let response = match command {
                    DaemonCommand::Ping => DaemonResponse::Pong,
                    DaemonCommand::GetStatus => DaemonResponse::Status(DaemonStatus {
                        backend_name: "test".into(),
                        active_sounds: 1,
                        is_paused: false,
                        mic_muted: true,
                        master_volume_db: -6.0,
                        connected_decks: vec![],
                        audio_stream_active: true,
                        audio_error: None,
                    }),
                    DaemonCommand::PlayIndex { index: 9, .. } => {
                        DaemonResponse::Error("no such sound".into())
                    }
                    _ => DaemonResponse::Ok,
                };
                write_frame(&mut stream, &response).expect("write response");
            }
        });

        let mut client = IpcClient::new(path.to_string_lossy().into_owned());
        assert!(client.reconnect());
        assert!(client.is_connected());
        assert!(client.ping());

        let status = client.get_status().expect("status response");
        assert_eq!(status.backend_name, "test");
        assert!(status.mic_muted);

        // Daemon-level error is reported but the stream stays connected.
        assert!(!client.play_index(9, Some(RoutingTarget::MicOnly)));
        assert_eq!(client.last_error(), Some("no such sound"));
        assert!(client.is_connected());

        assert!(client.set_master_volume_db(-6.0));
        assert!(client.set_mic_muted(true));

        let received: Vec<DaemonCommand> = (0..5).map(|_| rx.recv().expect("command")).collect();
        assert_eq!(received[0], DaemonCommand::Ping);
        assert_eq!(received[1], DaemonCommand::GetStatus);
        assert_eq!(
            received[2],
            DaemonCommand::PlayIndex {
                index: 9,
                routing: Some(RoutingTarget::MicOnly)
            }
        );
        assert_eq!(received[3], DaemonCommand::SetMasterVolumeDb(-6.0));
        assert_eq!(received[4], DaemonCommand::SetMicMuted(true));

        server.join().expect("server thread");
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(unix)]
    #[test]
    fn daemon_disconnect_drops_back_to_standalone() {
        use std::os::unix::net::UnixListener;

        let path = std::env::temp_dir().join(format!("deckpad-gui-drop-{}.sock", Uuid::new_v4()));
        let listener = UnixListener::bind(&path).expect("bind test socket");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept client");
            let _: DaemonCommand = read_frame(&mut stream).expect("read command");
            write_frame(&mut stream, &DaemonResponse::Pong).expect("write pong");
        });

        let mut client = IpcClient::new(path.to_string_lossy().into_owned());
        assert!(client.reconnect());
        assert!(client.ping());
        server.join().expect("server thread");

        // Server closed the socket; the next request fails and falls back cleanly.
        assert!(!client.stop_all());
        assert!(!client.is_connected());
        assert!(client.last_error().is_some());
        let _ = std::fs::remove_file(&path);
    }
}
