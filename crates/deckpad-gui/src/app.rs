//! Application state and `egui` workspace for the DeckPad desktop client.

mod ui;

use crate::ipc_client::IpcClient;
use crate::plugin_panel::{PluginPanelAction, PluginPanelState};
use crate::recorder_panel::{
    RecorderPanelState, RecorderUiAction, write_fallback_wav,
};
use crate::theme;
use crate::tray::{TrayAction, TrayController, should_hide_to_tray};
use crate::waveform_editor::{WaveformEditorAction, WaveformEditorState};
use deckpad_audio::AudioBackend;
use deckpad_core::config::{AppConfig, RuntimeMode, default_config_path};
use deckpad_core::deck::{
    DeckAction, DeckDeviceKind, DeckKey, DeckPage, DeckProfile, DialBinding, KeyVisual, ObsAction,
};
use deckpad_core::elgato_profile::{
    default_elgato_profiles_dir, export_sd_profile, import_sd_profile,
};
use deckpad_core::ipc::{
    DaemonCommand, DaemonResponse, DaemonStatus, IpcAudioDevice, PhysicalDeckInfo,
};
use deckpad_core::library::SoundLibrary;
use deckpad_core::sound::{CategoryId, PlaybackMode, RoutingTarget, SoundEdit, SoundId};
use deckpad_core::spl::{Category as SplCategory, CategoryType, Hotkey, Sound, SoundList};
use deckpad_core::updater::{
    ApplyOutcome, InstallKind, ReleaseInfo, UpdateCheckResult, check_for_updates,
    download_and_apply_update,
};
use deckpad_streamdeck::{ActionExecutor, ConnectedDeck, DeckEvent, DeckInput, DeckManager};
use eframe::egui::{self, Color32};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const APP_TITLE: &str = "DeckPad";
/// Identifier of the in-app virtual deck inside [`DeckManager`].
pub const VIRTUAL_DECK_ID: &str = "virtual-deck";
pub const MIN_MASTER_DB: f32 = -30.0;
pub const MAX_MASTER_DB: f32 = 6.0;
/// How long a pressed virtual key stays highlighted.
pub const KEY_FLASH: Duration = Duration::from_millis(350);
/// Number of bars in the procedural waveform preview.
pub const WAVEFORM_BARS: usize = 128;
/// How often the GUI polls `deckpad-daemon` for status updates while connected.
pub const DAEMON_STATUS_POLL_INTERVAL: Duration = Duration::from_millis(300);
/// Valid normalization target range in Soundpad dB (59..=109 maps to -53..=-3 LUFS).
pub const NORMALIZE_SOUNDPAD_OFFSET: f32 = 112.0;
pub const NORMALIZE_MIN_LUFS: f32 = -53.0;
pub const NORMALIZE_MAX_LUFS: f32 = -3.0;

const SOUND_COLOR_PALETTE: [&str; 6] = ["2F7D6B", "2E6E9E", "7A5AA6", "A86A2C", "3E8551", "9A5267"];
const KEY_COLOR_PRESETS: [&str; 8] = [
    "B4433F", "C77A2E", "C9A83B", "3E8E5A", "2A8A92", "3D6FB8", "6E4FA8", "465266",
];

/// Built-in fallback demo soundlist used when `tests/fixtures/full-featured.spl` is unavailable.
const BUILTIN_DEMO_SPL: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<Soundlist>
  <Sound hash="demo-1" url="demo/airhorn.wav" artist="DeckPad" title="Airhorn" duration="0:02" addedOn="2026-01-01" color="E07A2F" customTag="intro"/>
  <Sound hash="demo-2" url="demo/ding.wav" artist="DeckPad" title="Ding" duration="0:01" addedOn="2026-01-01" color="3BA776"/>
  <Sound hash="demo-3" url="demo/drumroll.wav" artist="DeckPad" title="Drumroll" duration="0:04" addedOn="2026-01-01" color="4C7FD6"/>
  <Categories>
    <Category name="Demo" icon="stock_icon_cat_dir" color="2F6F8F">
      <Sound id="0"/>
      <Sound id="1"/>
      <Sound id="2"/>
    </Category>
  </Categories>
  <Hotbar/>
</Soundlist>
"#;

/// Top-level views; only the active tab is rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ViewTab {
    #[default]
    Soundboard,
    StreamDeck,
    Settings,
}

impl ViewTab {
    pub const ALL: [Self; 3] = [Self::Soundboard, Self::StreamDeck, Self::Settings];

    pub fn label(self) -> &'static str {
        match self {
            Self::Soundboard => "Soundboard",
            Self::StreamDeck => "Stream Deck",
            Self::Settings => "Settings",
        }
    }
}

/// Display unit for the normalization target setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NormalizeUnit {
    #[default]
    SoundpadDb,
    Lufs,
}

impl NormalizeUnit {
    pub const ALL: [Self; 2] = [Self::SoundpadDb, Self::Lufs];

    pub fn label(self) -> &'static str {
        match self {
            Self::SoundpadDb => "Soundpad dB",
            Self::Lufs => "LUFS",
        }
    }
}

/// Local copy of a physical deck key binding saved from the Key Inspector.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PhysicalKeyBinding {
    pub label: String,
    pub color_hex: String,
    pub sound_index: Option<usize>,
}

/// State of the modal that binds a soundboard sound to a Stream Deck key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindSoundModalState {
    pub sound_index: usize,
    /// `None` targets the in-app virtual deck; `Some(id)` targets a physical deck.
    pub deck_id: Option<String>,
    pub page_index: usize,
    pub key_index: Option<usize>,
    pub label: String,
}

/// Stream Deck hardware models selectable for the virtual grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeckModel {
    Mini,
    #[default]
    Mk2,
    Xl,
    Plus,
    Neo,
}

impl DeckModel {
    pub const ALL: [Self; 5] = [Self::Mini, Self::Mk2, Self::Xl, Self::Plus, Self::Neo];

    pub fn label(self) -> &'static str {
        match self {
            Self::Mini => "Mini 3×2",
            Self::Mk2 => "MK.2 5×3",
            Self::Xl => "XL 8×4",
            Self::Plus => "Plus 4×2",
            Self::Neo => "Neo 4×2",
        }
    }

    pub fn device_kind(self) -> DeckDeviceKind {
        match self {
            Self::Mini => DeckDeviceKind::ElgatoMini,
            Self::Mk2 => DeckDeviceKind::ElgatoMk2,
            Self::Xl => DeckDeviceKind::ElgatoXl,
            Self::Plus => DeckDeviceKind::ElgatoPlus,
            Self::Neo => DeckDeviceKind::ElgatoNeo,
        }
    }

    /// `(rows, cols)` grid dimensions.
    pub fn grid_size(self) -> (u8, u8) {
        self.device_kind().grid_size()
    }

    pub fn key_count(self) -> usize {
        self.device_kind().key_count()
    }

    pub fn has_dials(self) -> bool {
        self.device_kind().has_dials()
    }

    pub fn has_infobar(self) -> bool {
        matches!(self, Self::Neo)
    }
}

pub fn routing_label(target: RoutingTarget) -> &'static str {
    match target {
        RoutingTarget::MicAndSpeakers => "Mic + Speakers",
        RoutingTarget::MicOnly => "Mic Only",
        RoutingTarget::SpeakersOnly => "Speakers Only",
    }
}

pub fn playback_mode_label(mode: PlaybackMode) -> &'static str {
    match mode {
        PlaybackMode::StopPrevious => "Stop Previous",
        PlaybackMode::Overlap => "Overlap",
        PlaybackMode::Loop => "Loop",
        PlaybackMode::Queue => "Queue",
    }
}

pub fn action_summary(action: &DeckAction) -> String {
    match action {
        DeckAction::PlaySound { .. } => "Play Sound".into(),
        DeckAction::StopAll => "Stop All".into(),
        DeckAction::TogglePause => "Toggle Pause".into(),
        DeckAction::ToggleMicMute => "Toggle Mic Mute".into(),
        DeckAction::SetRouting(target) => format!("Route {}", routing_label(*target)),
        DeckAction::SelectCategory(_) => "Select Category".into(),
        DeckAction::AdjustVolume { delta_db } => format!("Volume {delta_db:+.1} dB"),
        DeckAction::SwitchPage { page_index } => format!("Switch Page {}", page_index + 1),
        DeckAction::OpenFolder { .. } => "Open Folder".into(),
        DeckAction::NavigateBack => "Back".into(),
        DeckAction::SendHotkey { chord } => {
            if chord.is_empty() {
                "Hotkey".into()
            } else {
                format!("Hotkey {chord}")
            }
        }
        DeckAction::RunCommand { program, .. } => {
            if program.is_empty() {
                "Open App / Command".into()
            } else {
                format!("Run {program}")
            }
        }
        DeckAction::OpenUrl { url } => {
            if url.is_empty() {
                "Open Website".into()
            } else {
                format!("Open {url}")
            }
        }
        DeckAction::TypeText { .. } => "Type Text".into(),
        DeckAction::Delay { millis } => format!("Delay {millis} ms"),
        DeckAction::MultiActionSwitch { .. } => "Multi-Action Switch".into(),
        DeckAction::RandomAction { actions } => format!("Random ({} actions)", actions.len()),
        DeckAction::SetBrightness { percent } => format!("Brightness {percent}%"),
        DeckAction::SleepDeck => "Sleep Deck".into(),
        DeckAction::MultiAction { actions } => format!("Multi-Action ({})", actions.len()),
        DeckAction::MediaControl(key) => format!("Media {key:?}"),
        DeckAction::Obs(obs) => match obs {
            ObsAction::SwitchScene { scene } if !scene.is_empty() => format!("OBS Scene: {scene}"),
            ObsAction::SwitchScene { .. } => "OBS: Switch Scene".into(),
            ObsAction::ToggleSource { source, .. } if !source.is_empty() => {
                format!("OBS Source: {source}")
            }
            ObsAction::ToggleSource { .. } => "OBS: Toggle Source".into(),
            ObsAction::ToggleMute { input } if !input.is_empty() => format!("OBS Mute: {input}"),
            ObsAction::ToggleMute { .. } => "OBS: Toggle Mute".into(),
            ObsAction::ToggleRecord => "OBS: Toggle Record".into(),
            ObsAction::ToggleStream => "OBS: Toggle Stream".into(),
        },
        DeckAction::PluginAction { name, .. } => format!("Elgato Plugin: {name}"),
    }
}

#[derive(Debug, Clone)]
struct ActiveSound {
    index: usize,
    started_at: Instant,
    duration: Duration,
    looping: bool,
}

/// Decoded clip metadata and peaks cached per audio path.
#[derive(Debug, Clone)]
struct DecodedClip {
    peaks: Vec<f32>,
    lufs: f64,
    duration_ms: u64,
    peak_amplitude: f32,
}

/// Current state of the GitHub Releases update workflow in the GUI.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateUiState {
    #[default]
    Idle,
    Checking,
    UpToDate {
        latest: String,
        release_url: String,
    },
    Available(ReleaseInfo),
    Downloading {
        release: ReleaseInfo,
    },
    Applied(ApplyOutcome),
    Error(String),
}

enum UpdateTaskResult {
    Check(Result<UpdateCheckResult, String>),
    Apply(Result<ApplyOutcome, String>),
}

/// Complete state and UI for the DeckPad desktop client.
pub struct DeckPadApp {
    pub list: SoundList,
    sound_ids: Vec<SoundId>,
    /// Category IDs loaded from `library.json`, kept so snapshots don't regenerate them.
    category_ids: Vec<CategoryId>,
    pub edits: Vec<SoundEdit>,
    pub ipc: IpcClient,
    selected_category: Option<usize>,
    pub search: String,
    new_category_name: String,
    selected_sound: Option<usize>,
    selected_key: Option<usize>,
    pub selected_dial: Option<usize>,
    pub folder_breadcrumbs: Vec<usize>,
    last_pressed: Option<(usize, Instant)>,
    pub deck_model: DeckModel,
    pub deck: DeckManager,
    pub is_paused: bool,
    pub mic_muted: bool,
    pub master_volume_db: f32,
    pub backend_name: String,
    pub daemon_active_sounds: usize,
    pub audio_stream_active: bool,
    pub audio_error: Option<String>,
    library_dirty: bool,
    /// Clip edits included in the last library confirmed by the daemon.
    synced_edits: Vec<SoundEdit>,
    last_status_poll: Option<Instant>,
    clip_cache: RefCell<HashMap<PathBuf, Option<DecodedClip>>>,
    pub routing: RoutingTarget,
    pub playback_mode: PlaybackMode,
    active_sounds: Vec<ActiveSound>,
    queued: VecDeque<usize>,
    paused_at: Option<Instant>,
    meter_l: f32,
    meter_r: f32,
    pub editor_open: bool,
    pub waveform_editor: WaveformEditorState,
    pub recorder: RecorderPanelState,
    tray: Option<TrayController>,
    pub window_visible: bool,
    pub quit_requested: bool,
    inspector_label: String,
    inspector_color: String,
    inspector_sound: Option<usize>,
    inspector_synced: Option<(String, usize)>,
    pub inspector_plugin_settings: String,
    pub inspector_plugin_settings_error: Option<String>,
    pub inspector_page_name: String,
    inspector_page_synced: Option<(String, usize)>,
    pub action_catalog_search: String,
    pub plugin_panel: PluginPanelState,
    pub notice: String,
    pub active_tab: ViewTab,
    pub config: AppConfig,
    pub normalize_unit: NormalizeUnit,
    pub ptt_key_input: String,
    pub settings_status: String,
    pub config_path_override: Option<PathBuf>,
    pub audio_devices: Vec<IpcAudioDevice>,
    pub audio_devices_error: Option<String>,
    pub audio_devices_loaded: bool,
    pub physical_decks: Vec<PhysicalDeckInfo>,
    pub elgato_software_running: bool,
    pub physical_decks_loaded: bool,
    pub selected_physical_deck: Option<String>,
    pub deck_brightness: u8,
    /// Legacy physical key labels kept for backwards-compatible callers.
    pub physical_keys: HashMap<String, BTreeMap<usize, PhysicalKeyBinding>>,
    /// Full multi-page profiles for physical Stream Decks.
    pub physical_profiles: HashMap<String, DeckProfile>,
    /// Active page index per physical Stream Deck.
    pub physical_pages: HashMap<String, usize>,
    /// Lazy PNG icon texture cache for imported Stream Deck keys.
    pub icon_textures: HashMap<PathBuf, Option<egui::TextureHandle>>,
    /// Open modal binding a soundboard sound to a deck key.
    pub bind_sound_modal: Option<BindSoundModalState>,
    /// Set when an update requests DeckPad to close so the installer can run.
    pub pending_exit_for_update: bool,
    settings_loaded: bool,
    pub install_kind: InstallKind,
    pub update_state: UpdateUiState,
    update_rx: Option<Receiver<UpdateTaskResult>>,
    managed_daemon: Option<Child>,
}

impl Drop for DeckPadApp {
    fn drop(&mut self) {
        if self.config.runtime.mode == RuntimeMode::AppManaged
            && let Some(mut child) = self.managed_daemon.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn resolve_cli_binary() -> PathBuf {
    let binary_name = if cfg!(windows) {
        "deckpad-cli.exe"
    } else {
        "deckpad-cli"
    };
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(binary_name);
        if sibling.is_file() {
            return sibling;
        }
    }
    PathBuf::from(binary_name)
}

fn resolve_daemon_binary() -> PathBuf {
    let binary_name = if cfg!(windows) {
        "deckpad-daemon.exe"
    } else {
        "deckpad-daemon"
    };
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let sibling = dir.join(binary_name);
        if sibling.is_file() {
            return sibling;
        }
    }
    PathBuf::from(binary_name)
}

impl DeckPadApp {
    /// Construct the live app: applies theme, loads the demo fixture, and connects to or
    /// launches the DeckPad engine according to the configured [`RuntimeMode`].
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        theme::apply(&cc.egui_ctx);
        let mut app = Self::new_headless();
        let loaded_saved = SoundLibrary::default_library_path()
            .filter(|path| path.is_file())
            .is_some_and(|path| app.load_saved_library(&path));
        if loaded_saved {
            app.reset_deck_profile();
        } else {
            let _ = app.load_demo_fixture();
        }
        app.load_local_config();
        if !app.reconnect_daemon() && app.config.runtime.mode == RuntimeMode::AppManaged {
            app.start_engine();
        }
        if !app.ipc.is_connected() {
            app.refresh_audio_devices();
            app.notice.clear();
        }
        app.editor_open = false;
        app.tray = TrayController::new().ok();
        app
    }

    /// Construct an empty app with a default virtual deck (no IPC attempt or process spawn).
    pub fn new_headless() -> Self {
        Self::with_ipc(IpcClient::with_default_endpoint())
    }

    fn with_ipc(ipc: IpcClient) -> Self {
        let deck_model = DeckModel::default();
        let kind = deck_model.device_kind();
        let mut deck = DeckManager::new();
        deck.register_deck(
            ConnectedDeck {
                id: VIRTUAL_DECK_ID.into(),
                serial: None,
                kind,
                active_page: 0,
            },
            default_profile(kind, &[], &[]),
        );
        Self {
            list: SoundList::default(),
            sound_ids: Vec::new(),
            category_ids: Vec::new(),
            edits: Vec::new(),
            ipc,
            selected_category: None,
            search: String::new(),
            new_category_name: String::new(),
            selected_sound: None,
            selected_key: None,
            selected_dial: None,
            folder_breadcrumbs: vec![0],
            last_pressed: None,
            deck_model,
            deck,
            is_paused: false,
            mic_muted: false,
            master_volume_db: 0.0,
            backend_name: String::new(),
            daemon_active_sounds: 0,
            audio_stream_active: false,
            audio_error: None,
            library_dirty: true,
            synced_edits: Vec::new(),
            last_status_poll: None,
            clip_cache: RefCell::new(HashMap::new()),
            routing: RoutingTarget::MicAndSpeakers,
            playback_mode: PlaybackMode::StopPrevious,
            active_sounds: Vec::new(),
            queued: VecDeque::new(),
            paused_at: None,
            meter_l: 0.0,
            meter_r: 0.0,
            editor_open: false,
            waveform_editor: WaveformEditorState::default(),
            recorder: RecorderPanelState::default(),
            tray: None,
            window_visible: true,
            quit_requested: false,
            inspector_label: String::new(),
            inspector_color: String::new(),
            inspector_sound: None,
            inspector_synced: None,
            inspector_plugin_settings: String::new(),
            inspector_plugin_settings_error: None,
            inspector_page_name: String::new(),
            inspector_page_synced: None,
            action_catalog_search: String::new(),
            plugin_panel: PluginPanelState::new(),
            notice: String::new(),
            active_tab: ViewTab::Soundboard,
            config: AppConfig::default(),
            normalize_unit: NormalizeUnit::SoundpadDb,
            ptt_key_input: String::new(),
            settings_status: String::new(),
            config_path_override: None,
            audio_devices: Vec::new(),
            audio_devices_error: None,
            audio_devices_loaded: false,
            physical_decks: Vec::new(),
            elgato_software_running: false,
            physical_decks_loaded: false,
            selected_physical_deck: None,
            deck_brightness: 100,
            physical_keys: HashMap::new(),
            physical_profiles: HashMap::new(),
            physical_pages: HashMap::new(),
            icon_textures: HashMap::new(),
            bind_sound_modal: None,
            pending_exit_for_update: false,
            settings_loaded: false,
            install_kind: InstallKind::detect(),
            update_state: UpdateUiState::Idle,
            update_rx: None,
            managed_daemon: None,
        }
    }

    /// Start the DeckPad audio/hardware engine (`deckpad-daemon`) and connect to it.
    ///
    /// In [`RuntimeMode::AppManaged`], the GUI owns the spawned process and stops it on exit.
    /// In [`RuntimeMode::HeadlessService`], the spawned process is detached so it keeps running
    /// in the background after closing the GUI.
    pub fn start_engine(&mut self) -> bool {
        if self.reconnect_daemon() {
            return true;
        }
        let daemon_bin = resolve_daemon_binary();
        let mut cmd = Command::new(&daemon_bin);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        match cmd.spawn() {
            Ok(child) => {
                if self.config.runtime.mode == RuntimeMode::AppManaged {
                    self.managed_daemon = Some(child);
                } else {
                    self.managed_daemon = None;
                }
                for _ in 0..20 {
                    std::thread::sleep(Duration::from_millis(75));
                    if self.reconnect_daemon() {
                        self.notice.clear();
                        return true;
                    }
                }
                if self
                    .ipc
                    .last_error()
                    .is_some_and(|err| err.to_ascii_lowercase().contains("access is denied"))
                {
                    self.notice = "Engine IPC access denied — stop the elevated deckpad-daemon process and click Start Engine again.".into();
                } else {
                    self.notice = "Engine started, waiting for IPC connection.".into();
                }
                false
            }
            Err(err) => {
                self.notice = format!(
                    "Could not start DeckPad engine ({}): {err}",
                    daemon_bin.display()
                );
                false
            }
        }
    }

    /// Stop the app-managed engine process (if this GUI instance spawned it).
    pub fn stop_managed_engine(&mut self) {
        if let Some(mut child) = self.managed_daemon.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.backend_name.clear();
        self.daemon_active_sounds = 0;
        self.audio_stream_active = false;
        self.audio_error = None;
        self.last_status_poll = None;
        self.settings_loaded = false;
    }

    /// Returns whether DeckPad's Windows APO mic injection COM class is registered.
    pub fn is_windows_apo_installed(&self) -> bool {
        #[cfg(windows)]
        {
            deckpad_win_apo::is_apo_registered_on_system()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Launch elevated `deckpad-cli apo install` (triggers Windows UAC) to register
    /// `deckpad_win_apo.dll`, attach it to active microphones, and restart Windows Audio.
    pub fn install_windows_apo(&mut self) {
        #[cfg(windows)]
        {
            let cli = resolve_cli_binary();
            let cli_str = cli.to_string_lossy().replace('\'', "''");
            let log_path = std::env::temp_dir().join(format!(
                "deckpad-apo-install-{}.log",
                uuid::Uuid::new_v4()
            ));
            let log_str = log_path.to_string_lossy().replace('"', "\\\"");

            // Pass a single properly-quoted argument string so device names containing
            // spaces or parentheses like "Microphone (NVIDIA Broadcast)" are never split.
            let mut arg_str = format!("apo install --log-file \"{log_str}\"");
            if let Some(dev) = self
                .config
                .audio
                .input_device
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let escaped_dev = dev.replace('"', "\\\"");
                arg_str.push_str(&format!(" --device \"{escaped_dev}\""));
            }
            let ps_arg = arg_str.replace('\'', "''");
            let ps = format!(
                "$p = Start-Process -FilePath '{cli_str}' -ArgumentList '{ps_arg}' -Verb RunAs -Wait -PassThru; exit $p.ExitCode"
            );
            let mut cmd = Command::new("powershell.exe");
            cmd.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps]);
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
            let run_result = cmd.status();
            let log_output = std::fs::read_to_string(&log_path).ok();
            let _ = std::fs::remove_file(&log_path);

            let message = match run_result {
                Ok(status) if status.success() => {
                    if self.is_windows_apo_installed() {
                        self.apply_audio_devices();
                        "Windows Mic Injection (APO) installed! Restart Discord/voice apps if already open."
                            .to_string()
                    } else if let Some(log) = log_output.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        format!("Could not install Mic Injection: {log}")
                    } else {
                        "Could not verify Windows Mic Injection (APO) installation.".to_string()
                    }
                }
                Ok(_) => {
                    if let Some(log) = log_output.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        format!("Could not install Mic Injection: {log}")
                    } else {
                        "Could not install Windows Mic Injection (APO) — UAC prompt was cancelled or failed."
                            .to_string()
                    }
                }
                Err(err) => format!("Could not launch elevated APO installer: {err}"),
            };
            self.settings_status = message.clone();
            self.notice = message;
        }
        #[cfg(not(windows))]
        {
            self.settings_status = "Windows APO mic injection is only used on Windows.".into();
        }
    }

    /// Launch elevated `deckpad-cli apo uninstall` (triggers Windows UAC) to restore
    /// original microphone FX and unregister `deckpad_win_apo.dll`.
    pub fn uninstall_windows_apo(&mut self) {
        #[cfg(windows)]
        {
            let cli = resolve_cli_binary();
            let cli_str = cli.to_string_lossy().replace('\'', "''");
            let log_path = std::env::temp_dir().join(format!(
                "deckpad-apo-uninstall-{}.log",
                uuid::Uuid::new_v4()
            ));
            let log_str = log_path.to_string_lossy().replace('"', "\\\"");
            let arg_str = format!("apo uninstall --log-file \"{log_str}\"");
            let ps_arg = arg_str.replace('\'', "''");
            let ps = format!(
                "$p = Start-Process -FilePath '{cli_str}' -ArgumentList '{ps_arg}' -Verb RunAs -Wait -PassThru; exit $p.ExitCode"
            );
            let mut cmd = Command::new("powershell.exe");
            cmd.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps]);
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
            let run_result = cmd.status();
            let log_output = std::fs::read_to_string(&log_path).ok();
            let _ = std::fs::remove_file(&log_path);

            let message = match run_result {
                Ok(status) if status.success() => {
                    self.apply_audio_devices();
                    "Windows Mic Injection (APO) uninstalled and original audio FX restored."
                        .to_string()
                }
                Ok(_) => {
                    if let Some(log) = log_output.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                        format!("Could not uninstall Mic Injection: {log}")
                    } else {
                        "Could not uninstall Windows Mic Injection (APO) — UAC cancelled or failed."
                            .to_string()
                    }
                }
                Err(err) => format!("Could not launch elevated APO uninstaller: {err}"),
            };
            self.settings_status = message.clone();
            self.notice = message;
        }
        #[cfg(not(windows))]
        {
            self.settings_status = "Windows APO mic injection is only used on Windows.".into();
        }
    }

    /// Switch between running the engine with the GUI (`AppManaged`) or as a persistent
    /// headless background service (`HeadlessService`).
    pub fn set_runtime_mode(&mut self, mode: RuntimeMode) {
        if self.config.runtime.mode == mode {
            return;
        }
        self.config.runtime.mode = mode;
        match mode {
            RuntimeMode::HeadlessService => {
                // Detach any running managed daemon so it survives closing the GUI.
                self.managed_daemon = None;
                self.settings_status =
                    "Headless mode enabled — DeckPad's engine stays active after closing the GUI."
                        .into();
            }
            RuntimeMode::AppManaged => {
                self.settings_status =
                    "App mode enabled — DeckPad manages its engine automatically with the GUI."
                        .into();
                if !self.ipc.is_connected() {
                    self.start_engine();
                }
            }
        }
        self.notice = self.settings_status.clone();
    }

    /// Start an asynchronous check against GitHub Releases for a newer version.
    pub fn check_for_updates_async(&mut self) {
        if matches!(
            self.update_state,
            UpdateUiState::Checking | UpdateUiState::Downloading { .. }
        ) {
            return;
        }
        self.update_state = UpdateUiState::Checking;
        let (tx, rx) = mpsc::channel();
        self.update_rx = Some(rx);
        std::thread::spawn(move || {
            let result = check_for_updates().map_err(|err| err.to_string());
            let _ = tx.send(UpdateTaskResult::Check(result));
        });
    }

    /// Start downloading and applying the matched asset from `release` on a background thread.
    pub fn download_and_install_update_async(&mut self, release: ReleaseInfo) {
        if matches!(
            self.update_state,
            UpdateUiState::Checking | UpdateUiState::Downloading { .. }
        ) {
            return;
        }
        let install_kind = self.install_kind;
        self.update_state = UpdateUiState::Downloading {
            release: release.clone(),
        };
        let (tx, rx) = mpsc::channel();
        self.update_rx = Some(rx);
        std::thread::spawn(move || {
            let result =
                download_and_apply_update(&release, install_kind).map_err(|err| err.to_string());
            let _ = tx.send(UpdateTaskResult::Apply(result));
        });
    }

    /// Poll any in-flight background update check or download.
    pub fn poll_updater(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.update_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(UpdateTaskResult::Check(Ok(UpdateCheckResult::UpToDate {
                latest,
                release_url,
                ..
            }))) => {
                self.update_state = UpdateUiState::UpToDate {
                    latest: latest.to_string(),
                    release_url,
                };
                self.update_rx = None;
            }
            Ok(UpdateTaskResult::Check(Ok(UpdateCheckResult::UpdateAvailable {
                release, ..
            }))) => {
                self.update_state = UpdateUiState::Available(release);
                self.update_rx = None;
            }
            Ok(UpdateTaskResult::Check(Err(err))) => {
                self.update_state = UpdateUiState::Error(err);
                self.update_rx = None;
            }
            Ok(UpdateTaskResult::Apply(Ok(outcome))) => {
                let should_exit = outcome.should_exit_app;
                self.notice = outcome.message.clone();
                self.update_state = UpdateUiState::Applied(outcome);
                self.update_rx = None;
                if should_exit {
                    self.pending_exit_for_update = true;
                    self.stop_managed_engine();
                }
            }
            Ok(UpdateTaskResult::Apply(Err(err))) => {
                self.update_state = UpdateUiState::Error(err);
                self.update_rx = None;
            }
            Err(TryRecvError::Empty) => {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
            Err(TryRecvError::Disconnected) => {
                self.update_state =
                    UpdateUiState::Error("Update worker stopped unexpectedly.".into());
                self.update_rx = None;
            }
        }
    }

    // ---- Tabs, clip editor & Settings configuration -------------------------------------

    /// Switch between the three top-level views, lazily loading the data each one needs.
    pub fn select_tab(&mut self, tab: ViewTab) {
        self.active_tab = tab;
        match tab {
            ViewTab::Soundboard => {}
            ViewTab::StreamDeck => {
                if self.ipc.is_connected() && !self.physical_decks_loaded {
                    self.load_physical_decks();
                }
                if !self.plugin_panel.loaded {
                    self.refresh_plugins(false);
                }
            }
            ViewTab::Settings => {
                if !self.audio_devices_loaded {
                    self.refresh_audio_devices();
                }
                if self.ipc.is_connected() && !self.settings_loaded {
                    self.load_config_from_daemon();
                }
            }
        }
    }

    /// Open the clip editor drawer for one sound (called only from Edit).
    pub fn open_clip_editor(&mut self, index: usize) {
        if index < self.list.sounds.len() {
            self.selected_sound = Some(index);
            let edit = self.edits.get(index).cloned().unwrap_or_default();
            let duration_ms = self.clip_duration_ms(index);
            self.waveform_editor.open(index, edit, duration_ms);
            self.editor_open = true;
        }
    }

    pub fn close_clip_editor(&mut self) {
        self.editor_open = false;
    }

    /// Persist the current sound library (including clip edits) to `library.json`.
    pub fn save_library_to_disk(&mut self) -> bool {
        let library = self.library_snapshot();
        self.sync_library();
        match SoundLibrary::default_library_path() {
            Some(path) => match library.save_json(&path) {
                Ok(()) => {
                    self.notice = format!("Saved library to {}", path.display());
                    true
                }
                Err(err) => {
                    self.notice = format!("Could not save library: {err}");
                    false
                }
            },
            None => {
                self.notice = "No library path available on this platform.".into();
                false
            }
        }
    }

    /// Handle actions emitted by the interactive Waveform Clip Editor.
    pub fn handle_waveform_editor_action(
        &mut self,
        index: usize,
        action: WaveformEditorAction,
    ) {
        match action {
            WaveformEditorAction::Preview(edit) => {
                if index < self.edits.len() {
                    self.edits[index] = edit;
                    self.library_dirty = true;
                }
                self.play_sound(index);
            }
            WaveformEditorAction::Apply(edit) => {
                if index < self.edits.len() {
                    self.edits[index] = edit;
                    self.library_dirty = true;
                    self.sync_library();
                    self.notice = "Applied clip edits.".into();
                }
            }
            WaveformEditorAction::Save(edit) => {
                if index < self.edits.len() {
                    self.edits[index] = edit;
                    self.library_dirty = true;
                }
                self.save_library_to_disk();
            }
            WaveformEditorAction::SetPlaybackMode(mode) => {
                self.playback_mode = mode;
            }
            WaveformEditorAction::Close => {
                self.close_clip_editor();
            }
        }
    }

    /// Handle actions emitted by the built-in Recorder UI panel.
    pub fn handle_recorder_action(&mut self, action: RecorderUiAction, now: Instant) {
        match action {
            RecorderUiAction::Start {
                source,
                output_path,
            } => {
                let via_daemon = if self.ipc.is_connected() {
                    self.ipc
                        .start_recording(source, Some(deckpad_core::ipc::IpcRecordingFormat::Wav))
                        .is_ok()
                } else {
                    false
                };
                self.recorder.begin_recording(now, output_path, via_daemon);
            }
            RecorderUiAction::Stop => {
                let target_path = self.recorder.target_output_path();
                let daemon_path = if self.ipc.is_connected() {
                    self.ipc.stop_recording(Some(target_path)).ok().flatten()
                } else {
                    None
                };
                self.recorder.finish_recording(now, daemon_path);
            }
            RecorderUiAction::SaveToLibrary {
                title,
                path,
                duration,
            } => {
                if !path.is_file()
                    && let Err(err) = write_fallback_wav(&path, duration)
                {
                    self.recorder.status_message = format!("Could not write recording: {err}");
                    self.notice = self.recorder.status_message.clone();
                    return;
                }
                let index = self.add_sound_from_path(&path);
                if let Some(sound) = self.list.sounds.get_mut(index) {
                    sound.title = title.clone();
                    let secs = duration.as_secs().max(1);
                    sound.duration_secs = secs;
                    sound.duration = format!("{}:{:02}", secs / 60, secs % 60);
                }
                self.clip_cache.borrow_mut().remove(&path);
                self.library_dirty = true;
                self.save_library_to_disk();
                self.recorder.mark_saved(&title);
                self.notice = format!("Saved recording '{title}' to sound library.");
            }
            RecorderUiAction::Discard => {
                self.recorder.discard();
            }
            RecorderUiAction::Close => {
                self.recorder.close_panel();
            }
        }
    }

    /// Poll native system tray events and enforce close-to-tray when configured.
    pub fn poll_tray(&mut self, ctx: &egui::Context) {
        let actions = self
            .tray
            .as_ref()
            .map(TrayController::poll_actions)
            .unwrap_or_default();
        for action in actions {
            match action {
                TrayAction::ShowHide => {
                    self.window_visible = !self.window_visible;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(self.window_visible));
                    if self.window_visible {
                        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    }
                }
                TrayAction::StopAll => {
                    self.stop_all();
                }
                TrayAction::Quit => {
                    self.quit_requested = true;
                    self.tray = None;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }

        if ctx.input(|i| i.viewport().close_requested())
            && should_hide_to_tray(
                self.config.runtime.minimize_to_tray,
                self.quit_requested,
                self.pending_exit_for_update,
                self.tray.is_some(),
            )
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            self.window_visible = false;
        }
    }

    pub fn has_tray(&self) -> bool {
        self.tray.is_some()
    }

    pub fn config_path(&self) -> Option<PathBuf> {
        self.config_path_override.clone().or_else(default_config_path)
    }

    pub fn load_local_config(&mut self) -> bool {
        self.settings_loaded = true;
        let Some(path) = self.config_path() else {
            return false;
        };
        match AppConfig::load_or_default(&path) {
            Ok(config) => {
                self.apply_config(config);
                true
            }
            Err(err) => {
                self.notice = format!("Config load failed: {err}");
                false
            }
        }
    }

    pub fn load_config_from_daemon(&mut self) -> bool {
        let Some(config) = self.ipc.get_config() else {
            return false;
        };
        self.apply_config(config);
        self.settings_loaded = true;
        true
    }

    fn apply_config(&mut self, config: AppConfig) {
        self.ptt_key_input = config.hotkeys.ptt_key.clone().unwrap_or_default();
        self.routing = config.audio.default_routing;
        self.playback_mode = config.audio.playback_mode;
        self.master_volume_db = config
            .audio
            .master_volume_db
            .clamp(MIN_MASTER_DB, MAX_MASTER_DB);
        self.config = config;
    }

    fn sync_config_drafts(&mut self) {
        let ptt = self.ptt_key_input.trim().to_string();
        self.config.hotkeys.ptt_key = (!ptt.is_empty()).then_some(ptt);
        self.config.audio.master_volume_db = self.master_volume_db;
    }

    /// Persist all Settings: `UpdateConfig` when connected, else write `config.toml`.
    pub fn save_settings(&mut self) -> bool {
        self.sync_config_drafts();
        self.routing = self.config.audio.default_routing;
        self.playback_mode = self.config.audio.playback_mode;
        let ok = if self.ipc.is_connected() {
            if self.ipc.update_config(&self.config) {
                self.settings_status = "Settings saved to deckpad-daemon.".into();
                true
            } else {
                self.settings_status = format!(
                    "Could not save settings: {}",
                    self.ipc.last_error().unwrap_or("daemon error")
                );
                false
            }
        } else {
            match self.config_path() {
                Some(path) => match self.config.save_to_file(&path) {
                    Ok(()) => {
                        self.settings_status = format!("Saved settings to {}", path.display());
                        true
                    }
                    Err(err) => {
                        self.settings_status = format!("Could not save settings: {err}");
                        false
                    }
                },
                None => {
                    self.settings_status = "No config path available on this platform.".into();
                    false
                }
            }
        };
        self.notice = self.settings_status.clone();
        ok
    }

    pub fn normalize_lufs_value(&self) -> f32 {
        self.config
            .audio
            .auto_normalize_db
            .unwrap_or(-14.0)
            .clamp(NORMALIZE_MIN_LUFS, NORMALIZE_MAX_LUFS)
    }

    pub fn set_normalize_lufs(&mut self, lufs: f32) {
        self.config.audio.auto_normalize_db =
            Some(lufs.clamp(NORMALIZE_MIN_LUFS, NORMALIZE_MAX_LUFS));
    }

    pub fn normalize_soundpad_db_value(&self) -> f32 {
        self.normalize_lufs_value() + NORMALIZE_SOUNDPAD_OFFSET
    }

    pub fn set_normalize_soundpad_db(&mut self, db: f32) {
        self.set_normalize_lufs(db - NORMALIZE_SOUNDPAD_OFFSET);
    }

    pub fn set_normalize_enabled(&mut self, enabled: bool) {
        if enabled {
            if self.config.audio.auto_normalize_db.is_none() {
                self.config.audio.auto_normalize_db = Some(-14.0);
            }
        } else {
            self.config.audio.auto_normalize_db = None;
        }
    }

    /// Combined LUFS / Soundpad dB readout for the configured normalization target.
    pub fn normalization_readout(&self) -> Option<String> {
        let lufs = self.config.audio.auto_normalize_db?;
        Some(format!(
            "{:.1} LUFS · {:.1} dB Soundpad",
            lufs,
            deckpad_audio::lufs_to_soundpad_db(f64::from(lufs))
        ))
    }

    // ---- Audio devices ------------------------------------------------------------------

    pub fn audio_device_source_label(&self) -> &'static str {
        if self.ipc.is_connected() {
            "deckpad-daemon"
        } else if cfg!(windows) {
            "Windows audio (CPAL)"
        } else {
            "local audio (CPAL)"
        }
    }

    pub fn audio_devices_summary(&self) -> String {
        let inputs = self.audio_devices.iter().filter(|d| d.is_input).count();
        let outputs = self.audio_devices.iter().filter(|d| d.is_output).count();
        let input_word = if inputs == 1 { "input" } else { "inputs" };
        let output_word = if outputs == 1 { "output" } else { "outputs" };
        format!(
            "{inputs} {input_word}, {outputs} {output_word} from {}",
            self.audio_device_source_label()
        )
    }

    /// Refresh devices from `ListAudioDevices` when connected, or directly via CPAL standalone.
    pub fn refresh_audio_devices(&mut self) -> bool {
        self.audio_devices_loaded = true;
        self.audio_devices_error = None;
        if self.ipc.is_connected() {
            match self.ipc.request(&DaemonCommand::ListAudioDevices) {
                Some(DaemonResponse::AudioDevices(devices)) => {
                    self.audio_devices = devices;
                    return true;
                }
                Some(DaemonResponse::Error(message)) => {
                    self.audio_devices.clear();
                    self.audio_devices_error = Some(message);
                    return false;
                }
                _ => {
                    self.audio_devices.clear();
                    self.audio_devices_error = Some(
                        self.ipc
                            .last_error()
                            .unwrap_or("daemon did not return audio devices")
                            .to_string(),
                    );
                    return false;
                }
            }
        }
        match deckpad_audio::CpalBackend::new().list_devices() {
            Ok(devices) => {
                let mut mapped: Vec<IpcAudioDevice> = devices
                    .into_iter()
                    .map(|device| IpcAudioDevice {
                        id: device.id,
                        name: device.name,
                        is_input: matches!(
                            device.kind,
                            deckpad_audio::DeviceKind::Input
                                | deckpad_audio::DeviceKind::VirtualMic
                        ),
                        is_output: matches!(device.kind, deckpad_audio::DeviceKind::Output),
                        is_default: false,
                    })
                    .collect();
                mapped.sort_by_key(|device| device.name.to_lowercase());
                self.audio_devices = mapped;
                true
            }
            Err(err) => {
                self.audio_devices.clear();
                self.audio_devices_error = Some(err.to_string());
                false
            }
        }
    }

    /// Send the selected microphone, speaker, and optional virtual mic output devices to the daemon (`SetAudioDevices`).
    pub fn apply_audio_devices(&mut self) -> bool {
        let input = self.config.audio.input_device.clone();
        let output = self.config.audio.output_device.clone();
        let mic_output = self.config.audio.mic_output_device.clone();
        if self.ipc.is_connected() {
            let ok = self.ipc.set_audio_devices(input, output, mic_output);
            if ok {
                self.settings_status = "Audio devices applied to deckpad-daemon.".into();
            } else {
                self.settings_status = format!(
                    "Could not apply audio devices: {}",
                    self.ipc.last_error().unwrap_or("daemon error")
                );
            }
            self.notice = self.settings_status.clone();
            ok
        } else {
            self.settings_status =
                "Engine not running — device selection kept in Settings; start the engine to apply routing."
                    .into();
            self.notice = self.settings_status.clone();
            false
        }
    }

    // ---- Physical Stream Decks ----------------------------------------------------------

    pub fn elgato_conflict_message(&self) -> Option<&'static str> {
        self.elgato_software_running.then_some(
            "Elgato Stream Deck software is running and competing for the USB display. Close it for direct DeckPad control.",
        )
    }

    pub fn apply_physical_decks(&mut self, decks: Vec<PhysicalDeckInfo>, elgato_running: bool) {
        self.physical_decks_loaded = true;
        self.elgato_software_running = elgato_running;
        let valid_ids: HashSet<String> = decks.iter().map(|deck| deck.id.clone()).collect();
        self.physical_keys.retain(|deck_id, _| valid_ids.contains(deck_id));
        self.physical_profiles
            .retain(|deck_id, _| valid_ids.contains(deck_id));
        self.physical_pages
            .retain(|deck_id, _| valid_ids.contains(deck_id));
        self.physical_decks = decks;
        if self
            .selected_physical_deck
            .as_ref()
            .is_some_and(|id| !valid_ids.contains(id))
        {
            self.selected_physical_deck = None;
            self.selected_key = None;
            self.inspector_synced = None;
        }
        let deck_meta: Vec<(String, DeckDeviceKind, String)> = self
            .physical_decks
            .iter()
            .map(|deck| (deck.id.clone(), deck.kind, deck.name.clone()))
            .collect();
        for (deck_id, kind, name) in deck_meta {
            if !self.refresh_physical_profile_from_daemon(&deck_id) {
                self.physical_profiles
                    .entry(deck_id.clone())
                    .or_insert_with(|| empty_deck_profile(kind, &name));
                self.physical_pages.entry(deck_id).or_insert(0);
            }
        }
        let decks = self.physical_decks.clone();
        self.apply_physical_active_pages(&decks);
        if let Some(deck) = self.selected_physical_deck_info() {
            self.deck_brightness = deck.brightness;
        }
    }

    /// Apply daemon/hardware active-page changes without reloading profiles or drafts.
    fn apply_physical_active_pages(&mut self, decks: &[PhysicalDeckInfo]) {
        for deck in decks {
            if !self.physical_pages.contains_key(&deck.id) {
                continue;
            }
            if self.physical_pages.get(&deck.id).copied() != Some(deck.active_page) {
                self.set_physical_active_page(&deck.id, deck.active_page);
            } else if let Some(info) = self.physical_decks.iter_mut().find(|info| info.id == deck.id)
            {
                info.active_page = deck.active_page;
            }
        }
    }

    fn set_physical_active_page(&mut self, deck_id: &str, page_index: usize) {
        let previous = self.physical_pages.insert(deck_id.to_string(), page_index);
        if let Some(info) = self.physical_decks.iter_mut().find(|deck| deck.id == deck_id) {
            info.active_page = page_index;
        }
        if previous != Some(page_index)
            && self.selected_physical_deck.as_deref() == Some(deck_id)
        {
            self.selected_key = None;
            self.inspector_synced = None;
            self.last_pressed = None;
        }
    }

    /// Fetch only a physical deck's active page from the daemon without reloading its profile.
    fn refresh_physical_page_from_daemon(&mut self, deck_id: &str) {
        if !self.ipc.is_connected() {
            return;
        }
        if let Some((_, active_page)) = self.ipc.get_deck_profile(deck_id) {
            self.set_physical_active_page(deck_id, active_page);
        }
    }

    /// Fetch a physical deck's persisted profile and active page from the daemon.
    fn refresh_physical_profile_from_daemon(&mut self, deck_id: &str) -> bool {
        if !self.ipc.is_connected() {
            return false;
        }
        let Some(deck) = self
            .physical_decks
            .iter()
            .find(|deck| deck.id == deck_id)
            .cloned()
        else {
            return false;
        };
        let Some((profile, active_page)) = self.ipc.get_deck_profile(deck_id) else {
            return false;
        };
        let mut profile =
            profile.unwrap_or_else(|| empty_deck_profile(deck.kind, &deck.name));
        if profile.pages.is_empty() {
            profile.pages.push(DeckPage {
                id: Uuid::new_v4(),
                name: "Main".into(),
                keys: BTreeMap::new(), dials: Default::default()
            });
        }
        let active_page = if active_page < profile.pages.len() {
            active_page
        } else {
            0
        };
        self.physical_profiles.insert(deck_id.to_string(), profile);
        self.set_physical_active_page(deck_id, active_page);
        true
    }

    pub fn load_physical_decks(&mut self) -> bool {
        if !self.ipc.is_connected() {
            return false;
        }
        match self.ipc.list_physical_decks() {
            Some((decks, elgato_running)) => {
                self.apply_physical_decks(decks, elgato_running);
                true
            }
            None => {
                self.notice = format!(
                    "Could not list physical Stream Decks: {}",
                    self.ipc.last_error().unwrap_or("daemon error")
                );
                false
            }
        }
    }

    /// Scan USB for connected Stream Decks (`RefreshPhysicalDecks`).
    pub fn refresh_physical_decks(&mut self) -> bool {
        if !self.ipc.is_connected() {
            self.notice =
                "Engine not running — start the DeckPad engine to scan USB Stream Decks.".into();
            return false;
        }
        match self.ipc.refresh_physical_decks() {
            Some((decks, elgato_running)) => {
                self.apply_physical_decks(decks, elgato_running);
                self.notice = format!(
                    "Scanned USB: {} physical Stream Deck(s) found",
                    self.physical_decks.len()
                );
                true
            }
            None => {
                self.notice = format!(
                    "Could not scan USB Stream Decks: {}",
                    self.ipc.last_error().unwrap_or("daemon error")
                );
                false
            }
        }
    }

    pub fn selected_physical_deck_info(&self) -> Option<&PhysicalDeckInfo> {
        let deck_id = self.selected_physical_deck.as_deref()?;
        self.physical_decks.iter().find(|deck| deck.id == deck_id)
    }

    pub fn select_physical_deck(&mut self, deck_id: Option<&str>) {
        self.selected_physical_deck = deck_id
            .map(str::to_string)
            .filter(|id| self.physical_decks.iter().any(|deck| deck.id == *id));
        self.selected_key = None;
        self.selected_dial = None;
        self.folder_breadcrumbs = vec![0];
        self.inspector_synced = None;
        self.inspector_page_synced = None;
        self.inspector_sound = None;
        self.last_pressed = None;
        if let Some(selected_id) = self.selected_physical_deck.clone()
            && !self.refresh_physical_profile_from_daemon(&selected_id)
            && !self.physical_profiles.contains_key(&selected_id)
            && let Some(deck) = self.selected_physical_deck_info().cloned()
        {
            self.physical_profiles
                .insert(selected_id.clone(), empty_deck_profile(deck.kind, &deck.name));
            self.physical_pages.entry(selected_id).or_insert(0);
        }
        self.deck_brightness = self
            .selected_physical_deck_info()
            .map(|deck| deck.brightness)
            .unwrap_or(100);
    }

    /// Grid dimensions of the selected physical deck, or the virtual deck fallback.
    pub fn selected_deck_grid(&self) -> (u8, u8) {
        match self.selected_physical_deck_info() {
            Some(deck) => (deck.rows, deck.cols),
            None => self.deck_model.grid_size(),
        }
    }

    pub fn selected_deck_key_count(&self) -> usize {
        let (rows, cols) = self.selected_deck_grid();
        usize::from(rows) * usize::from(cols)
    }

    pub fn is_virtual_deck_selected(&self) -> bool {
        self.selected_physical_deck.is_none()
    }

    /// Profile for a deck: `None` / `VIRTUAL_DECK_ID` targets the virtual deck, otherwise a physical ID.
    pub fn profile_for_deck(&self, deck_id: Option<&str>) -> Option<&DeckProfile> {
        match deck_id {
            Some(id) if id != VIRTUAL_DECK_ID => self.physical_profiles.get(id),
            _ => self.deck.profile(VIRTUAL_DECK_ID),
        }
    }

    /// Profile of whichever deck is currently selected in the Stream Deck tab.
    pub fn selected_deck_profile(&self) -> Option<&DeckProfile> {
        self.profile_for_deck(self.selected_physical_deck.as_deref())
    }

    /// Grid `(rows, cols)` for a deck ID (`None` / `VIRTUAL_DECK_ID` is the virtual deck).
    pub fn deck_grid_size_for(&self, deck_id: Option<&str>) -> (u8, u8) {
        match deck_id {
            Some(id) if id != VIRTUAL_DECK_ID => self
                .physical_decks
                .iter()
                .find(|deck| deck.id == id)
                .map(|deck| (deck.rows, deck.cols))
                .or_else(|| {
                    self.physical_profiles
                        .get(id)
                        .map(|profile| profile.device_kind.grid_size())
                })
                .unwrap_or((0, 0)),
            _ => self.deck_model.grid_size(),
        }
    }

    pub fn physical_key_binding(&self, key_index: usize) -> Option<&PhysicalKeyBinding> {
        let deck_id = self.selected_physical_deck.as_deref()?;
        self.physical_keys.get(deck_id)?.get(&key_index)
    }

    /// Press a key on the selected deck: local action for virtual, daemon trigger for hardware.
    /// Select a key on the active deck for inspection/editing without firing its action.
    pub fn select_deck_key(&mut self, key_index: usize) {
        self.selected_key = Some(key_index);
        self.selected_dial = None;
        self.inspector_synced = None;
    }

    pub fn press_selected_deck_key(&mut self, key_index: usize) {
        let Some(deck) = self.selected_physical_deck_info().cloned() else {
            self.press_deck_key(key_index);
            return;
        };
        self.selected_key = Some(key_index);
        self.selected_dial = None;
        self.inspector_synced = None;
        self.last_pressed = Some((key_index, Instant::now()));
        if !self.ipc.is_connected() {
            self.notice =
                "Engine not running — start the DeckPad engine to press hardware keys.".into();
            return;
        }
        if self.ipc.trigger_deck_key(&deck.id, key_index) {
            self.refresh_physical_page_from_daemon(&deck.id);
        } else {
            self.notice = format!(
                "Deck key trigger failed: {}",
                self.ipc.last_error().unwrap_or("daemon error")
            );
        }
    }

    pub fn set_deck_brightness(&mut self, percent: u8) {
        let percent = percent.min(100);
        self.deck_brightness = percent;
        let Some(deck) = self.selected_physical_deck_info().cloned() else {
            return;
        };
        if !self.ipc.is_connected() {
            self.notice =
                "Engine not running — start the DeckPad engine to change hardware brightness.".into();
            return;
        }
        if self.ipc.set_deck_brightness(&deck.id, percent) {
            if let Some(info) = self.physical_decks.iter_mut().find(|info| info.id == deck.id) {
                info.brightness = percent;
            }
            self.notice = format!("{} brightness set to {percent}%", deck.name);
        } else {
            self.notice = format!(
                "Could not set brightness: {}",
                self.ipc.last_error().unwrap_or("daemon error")
            );
        }
    }

    pub fn push_selected_deck(&mut self) -> bool {
        let Some(deck) = self.selected_physical_deck_info().cloned() else {
            self.notice = "Select a physical Stream Deck first.".into();
            return false;
        };
        if !self.ipc.is_connected() {
            self.notice =
                "Engine not running — start the DeckPad engine to push keys to hardware.".into();
            return false;
        }
        let ok = if let Some(profile) = self.physical_profiles.get(&deck.id).cloned() {
            self.ipc.sync_deck_profile(&deck.id, &profile)
        } else {
            self.ipc.push_deck_to_hardware(&deck.id)
        };
        if ok {
            self.notice = format!("Pushed all keys to {}", deck.name);
            true
        } else {
            self.notice = format!(
                "Could not push keys to deck: {}",
                self.ipc.last_error().unwrap_or("daemon error")
            );
            false
        }
    }

    pub fn reset_selected_deck(&mut self) -> bool {
        let Some(deck) = self.selected_physical_deck_info().cloned() else {
            self.notice = "Select a physical Stream Deck first.".into();
            return false;
        };
        if !self.ipc.is_connected() {
            self.notice =
                "Engine not running — start the DeckPad engine to reset the hardware deck.".into();
            return false;
        }
        if self.ipc.reset_physical_deck(&deck.id) {
            self.physical_keys.remove(&deck.id);
            self.inspector_synced = None;
            self.refresh_physical_profile_from_daemon(&deck.id);
            self.notice = format!("Reset {}", deck.name);
            true
        } else {
            self.notice = format!(
                "Could not reset deck: {}",
                self.ipc.last_error().unwrap_or("daemon error")
            );
            false
        }
    }

    /// Save the Key Inspector draft to the physical deck via `BindDeckKey` (uploads immediately).
    pub fn save_and_upload_selected_key(&mut self) -> bool {
        let Some(deck) = self.selected_physical_deck_info().cloned() else {
            self.notice = "Select a physical Stream Deck to upload keys.".into();
            return false;
        };
        let Some(key_index) = self.selected_key else {
            self.notice = "Select a deck key first.".into();
            return false;
        };
        let key_count = usize::from(deck.rows) * usize::from(deck.cols);
        if key_index >= key_count {
            self.notice =
                format!("Key {} is outside the selected deck grid.", key_index + 1);
            return false;
        }
        let Ok(key_u8) = u8::try_from(key_index) else {
            self.notice = "Key index is out of range for hardware upload.".into();
            return false;
        };
        if !self.ipc.is_connected() {
            self.notice =
                "Engine not running — start the DeckPad engine to upload keys to hardware.".into();
            return false;
        }
        let page_index = self.current_page_index();
        let mut key = match self.key_at(Some(&deck.id), page_index, key_index) {
            Some(key) => key,
            None => {
                let mut visual = KeyVisual::default();
                let sound = self.inspector_sound.and_then(|idx| self.list.sounds.get(idx));
                let trimmed = self.inspector_label.trim();
                visual.label = if !trimmed.is_empty() {
                    trimmed.to_string()
                } else if let Some(sound) = sound {
                    truncate_label(&sound.title, 14)
                } else {
                    format!("Key {}", key_index + 1)
                };
                visual.background_hex = normalize_hex(&self.inspector_color)
                    .or_else(|| sound.and_then(|sound| sound.color.map(hex_string)))
                    .or_else(|| {
                        Some(
                            default_sound_color_hex(self.inspector_sound.unwrap_or(key_index))
                                .to_string(),
                        )
                    });
                let action = self
                    .inspector_sound
                    .and_then(|sound_index| {
                        self.sound_ids.get(sound_index).map(|&sound_id| {
                            DeckAction::PlaySound {
                                sound_id,
                                routing: None,
                            }
                        })
                    })
                    .unwrap_or(DeckAction::StopAll);
                DeckKey { visual, action }
            }
        };
        if let Some(sound_index) = self.inspector_sound
            && let Some(&sound_id) = self.sound_ids.get(sound_index)
        {
            key.action = DeckAction::PlaySound {
                sound_id,
                routing: None,
            };
            key.visual.label = truncate_label(
                self.list
                    .sounds
                    .get(sound_index)
                    .map(|sound| sound.title.as_str())
                    .unwrap_or(key.visual.label.as_str()),
                14,
            );
            key.visual.background_hex = normalize_hex(&self.inspector_color)
                .or_else(|| {
                    self.list
                        .sounds
                        .get(sound_index)
                        .and_then(|sound| sound.color.map(hex_string))
                })
                .or_else(|| Some(default_sound_color_hex(sound_index).to_string()));
        }
        if let Some(label) = {
            let trimmed = self.inspector_label.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        } {
            key.visual.label = label;
        }
        if let Some(hex) = normalize_hex(&self.inspector_color) {
            key.visual.background_hex = Some(hex);
        }
        if !self.ipc.bind_deck_key(&deck.id, page_index, key_u8, &key) {
            self.notice = format!(
                "Could not upload key: {}",
                self.ipc.last_error().unwrap_or("daemon error")
            );
            return false;
        }
        self.store_physical_key(&deck.id, page_index, key_index, key);
        self.inspector_synced = None;
        self.notice = format!(
            "Uploaded key {} to {} (page {})",
            key_index + 1,
            deck.name,
            page_index + 1
        );
        true
    }

    fn inspector_scope(&self) -> String {
        match &self.selected_physical_deck {
            Some(deck_id) => format!("physical:{deck_id}:{}", self.current_page_index()),
            None => format!("virtual:{}", self.current_page_index()),
        }
    }

    fn sync_inspector_drafts(&mut self, key_index: usize) {
        if let Some(key) = self.selected_key_for_page(key_index) {
            self.inspector_label = key.visual.label.clone();
            self.inspector_color = key.visual.background_hex.clone().unwrap_or_default();
            self.inspector_sound = match &key.action {
                DeckAction::PlaySound { sound_id, .. } => {
                    self.sound_ids.iter().position(|id| id == sound_id)
                }
                _ => None,
            };
            if let DeckAction::PluginAction { settings, .. } = &key.action {
                self.inspector_plugin_settings =
                    serde_json::to_string_pretty(settings).unwrap_or_else(|_| "{}".into());
                self.inspector_plugin_settings_error = None;
            } else {
                self.inspector_plugin_settings.clear();
                self.inspector_plugin_settings_error = None;
            }
        } else {
            self.inspector_label.clear();
            self.inspector_color.clear();
            self.inspector_sound = None;
            self.inspector_plugin_settings.clear();
            self.inspector_plugin_settings_error = None;
        }
        self.inspector_synced = Some((self.inspector_scope(), key_index));
    }

    pub fn is_sound_active(&self, index: usize) -> bool {
        !self.is_paused
            && self
                .active_sounds
                .iter()
                .any(|active| active.index == index)
    }

    pub fn active_sound_title(&self) -> Option<String> {
        let active = self.active_sounds.last()?;
        self.list
            .sounds
            .get(active.index)
            .map(|sound| sound.title.clone())
    }

    // ---- Library / .spl import & export -------------------------------------------------

    /// Snapshot of the GUI library in the daemon's [`SoundLibrary`] shape, keeping the
    /// stable [`SoundId`]s bound to deck keys and the GUI's clip edits.
    fn library_snapshot(&self) -> SoundLibrary {
        let mut library = SoundLibrary::from_spl(&self.list, None);
        for (index, category) in library.categories.iter_mut().enumerate() {
            let Some(&id) = self.category_ids.get(index) else {
                continue;
            };
            let generated = category.id;
            category.id = id;
            for entry in &mut library.sounds {
                if entry.category_id == Some(generated) {
                    entry.category_id = Some(id);
                }
            }
        }
        for (index, entry) in library.sounds.iter_mut().enumerate() {
            if let Some(&id) = self.sound_ids.get(index) {
                entry.id = id;
            }
            if let Some(edit) = self.edits.get(index) {
                entry.edit = edit.clone();
            }
        }
        library
    }

    fn library_needs_sync(&self) -> bool {
        self.library_dirty || self.edits != self.synced_edits
    }

    /// Push the current library (sounds, categories, IDs, and clip edits) to the daemon.
    pub fn sync_library(&mut self) -> bool {
        self.library_dirty = true;
        if !self.ipc.is_connected() {
            return false;
        }
        let library = self.library_snapshot();
        let ok = matches!(
            self.send_ipc(DaemonCommand::SyncLibrary { library }),
            Some(DaemonResponse::Ok)
        );
        if ok {
            self.library_dirty = false;
            self.synced_edits = self.edits.clone();
        }
        ok
    }

    /// Parse `.spl` bytes and replace the current library. Leaves prior state untouched on error.
    pub fn import_spl_bytes(&mut self, bytes: &[u8]) -> Result<(), String> {
        let list = SoundList::parse_spl(bytes).map_err(|err| err.to_string())?;
        self.list = list;
        self.sound_ids = (0..self.list.sounds.len())
            .map(|_| SoundId::new())
            .collect();
        self.category_ids.clear();
        self.edits = vec![SoundEdit::default(); self.list.sounds.len()];
        self.selected_sound = None;
        self.selected_category = None;
        self.search.clear();
        self.active_sounds.clear();
        self.queued.clear();
        self.is_paused = false;
        self.paused_at = None;
        self.meter_l = 0.0;
        self.meter_r = 0.0;
        self.clip_cache.borrow_mut().clear();
        self.notice = format!("Imported {} sounds", self.list.sounds.len());
        self.sync_library();
        Ok(())
    }

    pub fn export_spl_string(&self) -> String {
        self.list.to_spl()
    }

    pub fn export_spl_bytes(&self) -> Vec<u8> {
        self.list.write_spl()
    }

    /// Load a persisted `library.json`, preserving its sound IDs, categories, hotkeys and edits.
    pub fn load_saved_library(&mut self, path: &Path) -> bool {
        let library = match SoundLibrary::load_json(path) {
            Ok(library) => library,
            Err(err) => {
                self.notice = format!("Failed to load saved library: {err}");
                return false;
            }
        };
        self.category_ids = library
            .categories
            .iter()
            .map(|category| category.id)
            .collect();
        self.list = library.to_spl();
        self.sound_ids = library.sounds.iter().map(|sound| sound.id).collect();
        self.edits = library
            .sounds
            .iter()
            .map(|sound| sound.edit.clone())
            .collect();
        self.selected_category = None;
        self.search.clear();
        self.selected_sound = self.filtered_sound_indices().first().copied();
        self.active_sounds.clear();
        self.queued.clear();
        self.is_paused = false;
        self.paused_at = None;
        self.meter_l = 0.0;
        self.meter_r = 0.0;
        self.clip_cache.borrow_mut().clear();
        self.library_dirty = true;
        self.notice = format!("Loaded saved library ({} sounds)", self.list.sounds.len());
        true
    }

    /// Load `tests/fixtures/full-featured.spl` if present on disk, else the built-in demo list.
    pub fn load_demo_fixture(&mut self) -> Result<(), String> {
        let candidates = [
            PathBuf::from("tests/fixtures/full-featured.spl"),
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/full-featured.spl"),
        ];
        let from_disk = candidates.iter().find_map(|path| std::fs::read(path).ok());
        let result = match from_disk {
            Some(bytes) => self.import_spl_bytes(&bytes),
            None => self.import_spl_bytes(BUILTIN_DEMO_SPL.as_bytes()),
        };
        match result {
            Ok(()) => {
                self.reset_deck_profile();
                self.selected_sound = self.filtered_sound_indices().first().copied();
                self.notice = format!("Loaded demo fixture ({} sounds)", self.list.sounds.len());
                Ok(())
            }
            Err(err) => {
                self.notice = format!("Demo fixture failed: {err}");
                Err(err)
            }
        }
    }

    pub fn add_category(&mut self, name: &str) -> bool {
        let name = name.trim();
        if name.is_empty() {
            self.notice = "Category name cannot be empty".into();
            return false;
        }
        if self
            .list
            .categories
            .iter()
            .any(|category| category.name.eq_ignore_ascii_case(name))
        {
            self.notice = format!("Category '{name}' already exists");
            return false;
        }
        self.list.categories.push(SplCategory {
            kind: CategoryType::Normal,
            name: name.to_string(),
            icon: "stock_icon_cat_dir".into(),
            ..Default::default()
        });
        self.notice = format!("Added category '{name}'");
        self.sync_library();
        true
    }

    pub fn add_sound_from_path(&mut self, path: &Path) -> usize {
        let title = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .filter(|stem| !stem.is_empty())
            .unwrap_or_else(|| "Untitled".into());
        let index = self.list.sounds.len();
        self.list.sounds.push(Sound {
            hash: format!("gui-{:06X}", index + 1),
            url: path.to_string_lossy().into_owned(),
            title: title.clone(),
            ..Default::default()
        });
        self.sound_ids.push(SoundId::new());
        self.edits.push(SoundEdit::default());
        self.selected_sound = Some(index);
        self.notice = format!("Added sound '{title}'");
        self.sync_library();
        index
    }

    pub fn select_category(&mut self, category: Option<usize>) {
        self.selected_category = category.filter(|&idx| idx < self.list.categories.len());
    }

    /// Indices into [`Self::list`]`.sounds` matching the active category and search query.
    pub fn filtered_sound_indices(&self) -> Vec<usize> {
        let query = self.search.trim().to_lowercase();
        let category_sounds: Option<&[usize]> = self
            .selected_category
            .and_then(|idx| self.list.categories.get(idx))
            .map(|category| category.sounds.as_slice());
        self.list
            .sounds
            .iter()
            .enumerate()
            .filter(|(index, sound)| {
                let in_category = category_sounds.is_none_or(|ids| ids.contains(index));
                let in_search = query.is_empty()
                    || sound.title.to_lowercase().contains(&query)
                    || sound.artist.to_lowercase().contains(&query)
                    || sound.custom_tag.to_lowercase().contains(&query)
                    || sound.url.to_lowercase().contains(&query)
                    || sound.label().to_lowercase().contains(&query);
                in_category && in_search
            })
            .map(|(index, _)| index)
            .collect()
    }

    // ---- Transport -----------------------------------------------------------------------

    /// Play the selected sound (or the first filtered sound) through the current routing.
    pub fn play_selected(&mut self) {
        let target = self
            .selected_sound
            .filter(|&index| index < self.list.sounds.len())
            .or_else(|| self.filtered_sound_indices().first().copied());
        let Some(index) = target else {
            self.notice = "No sound selected".into();
            return;
        };
        if self.is_paused {
            self.toggle_pause();
        }
        self.play_sound(index);
    }

    pub fn play_sound(&mut self, index: usize) {
        if index >= self.list.sounds.len() {
            return;
        }
        if self.ipc.is_connected() && self.library_needs_sync() {
            self.sync_library();
        }
        if let Some(&sound_id) = self.sound_ids.get(index) {
            let routing = self.routing;
            self.send_ipc(DaemonCommand::PlaySound {
                sound_id,
                routing: Some(routing),
            });
        }
        self.start_playback(index);
    }

    fn start_playback(&mut self, index: usize) {
        let now = Instant::now();
        let duration = Duration::from_millis(self.clip_duration_ms(index));
        match self.playback_mode {
            PlaybackMode::StopPrevious => {
                self.active_sounds.clear();
                self.active_sounds.push(ActiveSound {
                    index,
                    started_at: now,
                    duration,
                    looping: false,
                });
            }
            PlaybackMode::Overlap => {
                self.active_sounds.push(ActiveSound {
                    index,
                    started_at: now,
                    duration,
                    looping: false,
                });
            }
            PlaybackMode::Loop => {
                self.active_sounds.clear();
                self.queued.clear();
                self.active_sounds.push(ActiveSound {
                    index,
                    started_at: now,
                    duration,
                    looping: true,
                });
            }
            PlaybackMode::Queue => {
                if self.active_sounds.is_empty() {
                    self.active_sounds.push(ActiveSound {
                        index,
                        started_at: now,
                        duration,
                        looping: false,
                    });
                } else {
                    self.queued.push_back(index);
                }
            }
        }
    }

    pub fn toggle_pause(&mut self) {
        self.is_paused = !self.is_paused;
        let now = Instant::now();
        if self.is_paused {
            self.paused_at = Some(now);
        } else if let Some(paused_at) = self.paused_at.take() {
            let paused_for = now.saturating_duration_since(paused_at);
            for active in &mut self.active_sounds {
                active.started_at += paused_for;
            }
        }
        self.send_ipc(DaemonCommand::TogglePause);
    }

    pub fn stop_all(&mut self) {
        self.active_sounds.clear();
        self.queued.clear();
        self.is_paused = false;
        self.paused_at = None;
        self.send_ipc(DaemonCommand::StopAll);
    }

    pub fn set_master_volume_db(&mut self, db: f32) {
        let clamped = db.clamp(MIN_MASTER_DB, MAX_MASTER_DB);
        if (clamped - self.master_volume_db).abs() < f32::EPSILON {
            return;
        }
        self.master_volume_db = clamped;
        self.send_ipc(DaemonCommand::SetMasterVolumeDb(clamped));
    }

    /// Linear percentage equivalent of the dB master gain (`0 dB` = `100%`).
    pub fn master_volume_percent(&self) -> f32 {
        10f32.powf(self.master_volume_db / 20.0) * 100.0
    }

    pub fn set_mic_muted(&mut self, muted: bool) {
        if self.mic_muted == muted {
            return;
        }
        self.mic_muted = muted;
        self.send_ipc(DaemonCommand::SetMicMuted(muted));
    }

    pub fn toggle_mic_mute(&mut self) {
        self.set_mic_muted(!self.mic_muted);
    }

    pub fn set_routing(&mut self, routing: RoutingTarget) {
        self.routing = routing;
    }

    /// Attempt to connect to `deckpad-daemon`; stays in offline/local mode on failure.
    pub fn reconnect_daemon(&mut self) -> bool {
        if !self.ipc.reconnect() {
            self.backend_name.clear();
            self.daemon_active_sounds = 0;
            self.audio_stream_active = false;
            self.audio_error = None;
            self.last_status_poll = None;
            self.settings_loaded = false;
            self.notice =
                "Engine not running — click Start Engine to enable audio & hardware.".into();
            return false;
        }
        let status = self.ipc.get_status();
        if let Some(status) = &status {
            self.apply_daemon_status(status);
            self.last_status_poll = Some(Instant::now());
        }
        if self.ipc.is_connected() {
            self.notice.clear();
            self.on_daemon_connected();
            if let Some(status) = &status {
                // Keep live transport state authoritative over the saved config file.
                self.apply_daemon_status(status);
            }
            self.ipc.is_connected()
        } else {
            self.backend_name.clear();
            self.daemon_active_sounds = 0;
            self.audio_stream_active = false;
            self.audio_error = None;
            self.last_status_poll = None;
            self.settings_loaded = false;
            self.notice = "Engine disconnected.".into();
            false
        }
    }

    fn on_daemon_connected(&mut self) {
        self.settings_loaded = false;
        if self.load_config_from_daemon() {
            self.settings_loaded = true;
        }
        // A new or restarted daemon starts without the GUI's sounds; always push them.
        self.sync_library();
        self.refresh_audio_devices();
        if self.active_tab == ViewTab::StreamDeck {
            self.refresh_physical_decks();
        }
    }

    /// Apply one daemon status snapshot to the local transport and top-bar state.
    pub fn apply_daemon_status(&mut self, status: &DaemonStatus) {
        self.backend_name = status.backend_name.clone();
        self.daemon_active_sounds = status.active_sounds;
        self.audio_stream_active = status.audio_stream_active;
        self.audio_error = status.audio_error.clone();
        if status.is_paused && !self.is_paused {
            self.is_paused = true;
            self.paused_at = Some(Instant::now());
        } else if !status.is_paused && self.is_paused {
            self.is_paused = false;
            if let Some(paused_at) = self.paused_at.take() {
                let paused_for = Instant::now().saturating_duration_since(paused_at);
                for active in &mut self.active_sounds {
                    active.started_at += paused_for;
                }
            }
        }
        self.mic_muted = status.mic_muted;
        self.master_volume_db = status.master_volume_db.clamp(MIN_MASTER_DB, MAX_MASTER_DB);
    }

    /// Poll daemon status at most once per [`DAEMON_STATUS_POLL_INTERVAL`] while connected.
    pub fn poll_daemon_status(&mut self, now: Instant) -> bool {
        if !self.ipc.is_connected() {
            if self.managed_daemon.is_some()
                && !self.last_status_poll.is_some_and(|last| {
                    now.saturating_duration_since(last) < DAEMON_STATUS_POLL_INTERVAL
                })
            {
                self.last_status_poll = Some(now);
                if self.reconnect_daemon() {
                    self.notice.clear();
                    return true;
                }
            }
            return false;
        }
        if self
            .last_status_poll
            .is_some_and(|last| now.saturating_duration_since(last) < DAEMON_STATUS_POLL_INTERVAL)
        {
            return false;
        }
        self.last_status_poll = Some(now);
        let Some(status) = self.ipc.get_status() else {
            if !self.ipc.is_connected() {
                self.backend_name.clear();
                self.daemon_active_sounds = 0;
                self.audio_stream_active = false;
                self.audio_error = None;
                self.settings_loaded = false;
                self.notice = "Engine connection lost — click Start Engine to reconnect.".into();
            }
            return false;
        };
        self.apply_daemon_status(&status);
        if !self.physical_decks.is_empty()
            && let Some((decks, _)) = self.ipc.list_physical_decks()
        {
            self.apply_physical_active_pages(&decks);
        }
        true
    }

    fn send_ipc(&mut self, command: DaemonCommand) -> Option<DaemonResponse> {
        let response = self.ipc.request(&command)?;
        if let DaemonResponse::Error(message) = &response {
            self.notice = format!("Daemon error: {message}");
        }
        Some(response)
    }

    // ---- Playback simulation & meters ----------------------------------------------------

    /// Advance playback state and meter smoothing. Call once per frame with the current time.
    pub fn tick(&mut self, now: Instant) {
        self.poll_daemon_status(now);
        if self.library_needs_sync() {
            self.sync_library();
        }
        if self.recorder.is_recording() && self.ipc.is_connected() {
            if let Some(status) = self.ipc.get_recorder_status()
                && status.is_recording
            {
                self.recorder.apply_daemon_status(&status, now);
            } else {
                self.recorder.tick_local_meter(now);
            }
        } else {
            self.recorder.tick_local_meter(now);
        }
        self.advance_playback(now);
        let (left, right) = self.meter_levels(now);
        self.meter_l += (left - self.meter_l) * 0.4;
        self.meter_r += (right - self.meter_r) * 0.4;
        if let Some((_, pressed_at)) = self.last_pressed
            && now.saturating_duration_since(pressed_at) >= KEY_FLASH
        {
            self.last_pressed = None;
        }
    }

    fn advance_playback(&mut self, now: Instant) {
        if self.is_paused {
            return;
        }
        self.active_sounds.retain(|active| {
            active.looping || now.saturating_duration_since(active.started_at) < active.duration
        });
        while self.active_sounds.is_empty() {
            let Some(next) = self.queued.pop_front() else {
                break;
            };
            let duration = Duration::from_millis(self.clip_duration_ms(next));
            self.active_sounds.push(ActiveSound {
                index: next,
                started_at: now,
                duration,
                looping: false,
            });
        }
    }

    fn has_activity(&self) -> bool {
        !self.active_sounds.is_empty()
            || !self.queued.is_empty()
            || self.last_pressed.is_some()
            || self.recorder.is_recording()
    }

    pub fn active_sound_count(&self) -> usize {
        self.active_sounds.len()
    }

    pub fn queued_sound_count(&self) -> usize {
        self.queued.len()
    }

    /// Simulated stereo soundboard output levels in `0.0..=1.0` (scaled by master gain).
    pub fn meter_levels(&self, now: Instant) -> (f32, f32) {
        if self.is_paused || self.active_sounds.is_empty() {
            return (0.0, 0.0);
        }
        let gain = 10f32.powf(self.master_volume_db / 20.0);
        let standalone = !self.ipc.is_connected();
        let mut left: f32 = 0.0;
        let mut right: f32 = 0.0;
        for active in &self.active_sounds {
            let elapsed_ms = now
                .saturating_duration_since(active.started_at)
                .as_secs_f32()
                * 1000.0;
            let total_ms = active.duration.as_secs_f32() * 1000.0;
            let position = if active.looping {
                (elapsed_ms % total_ms.max(1.0)) / total_ms.max(1.0)
            } else {
                (elapsed_ms / total_ms.max(1.0)).min(1.0)
            };
            if standalone
                && let Some(clip) = self.decoded_clip_for(active.index)
                && !clip.peaks.is_empty()
            {
                let bin = ((position * clip.peaks.len() as f32) as usize).min(clip.peaks.len() - 1);
                let level = clip.peaks[bin] * clip.peak_amplitude;
                left = left.max(level);
                right = right.max(level);
                continue;
            }
            let envelope = (std::f32::consts::PI * position).sin().abs().max(0.15);
            let index = active.index as f32;
            let base = 0.55 + 0.35 * (elapsed_ms * 0.013 + index * 1.7).sin().abs();
            let r = base * 0.92 * (0.85 + 0.15 * (elapsed_ms * 0.007 + index).cos().abs());
            left = left.max(base * envelope);
            right = right.max(r * envelope);
        }
        (
            (left * gain).clamp(0.0, 1.0),
            (right * gain).clamp(0.0, 1.0),
        )
    }

    // ---- Stream Deck profiles (physical + virtual unified) --------------------------------

    pub fn current_page_index(&self) -> usize {
        match self.selected_physical_deck.as_deref() {
            Some(deck_id) => {
                let page = self.physical_pages.get(deck_id).copied().unwrap_or(0);
                let page_count = self
                    .physical_profiles
                    .get(deck_id)
                    .map(|profile| profile.pages.len())
                    .unwrap_or(0);
                if page < page_count { page } else { 0 }
            }
            None => self.deck.active_page(VIRTUAL_DECK_ID).unwrap_or(0),
        }
    }

    pub fn page_count(&self) -> usize {
        self.selected_deck_profile()
            .map(|profile| profile.pages.len())
            .unwrap_or(0)
    }

    pub fn page_names(&self) -> Vec<String> {
        self.selected_deck_profile()
            .map(|profile| profile.pages.iter().map(|page| page.name.clone()).collect())
            .unwrap_or_default()
    }

    pub fn selected_key_index(&self) -> Option<usize> {
        self.selected_key
    }

    fn key_at(&self, deck_id: Option<&str>, page_index: usize, key_index: usize) -> Option<DeckKey> {
        self.profile_for_deck(deck_id)?
            .pages
            .get(page_index)?
            .keys
            .get(&key_index)
            .cloned()
    }

    fn selected_key_for_page(&self, key_index: usize) -> Option<DeckKey> {
        self.key_at(
            self.selected_physical_deck.as_deref(),
            self.current_page_index(),
            key_index,
        )
    }

    /// Resolve a folder UUID to its page index in the selected deck's profile.
    pub fn page_index_for_folder(&self, folder_id: Uuid) -> Option<usize> {
        self.selected_deck_profile()?
            .pages
            .iter()
            .position(|page| page.id == folder_id)
    }

    /// Labels of keys on a deck page (`None` for unbound slots), used by the bind modal.
    pub fn key_labels_for_page(
        &self,
        deck_id: Option<&str>,
        page_index: usize,
    ) -> Vec<Option<String>> {
        let (rows, cols) = self.deck_grid_size_for(deck_id);
        let key_count = usize::from(rows) * usize::from(cols);
        let page = self
            .profile_for_deck(deck_id)
            .and_then(|profile| profile.pages.get(page_index));
        (0..key_count)
            .map(|index| {
                page.and_then(|page| page.keys.get(&index)).map(|key| {
                    let label = key.visual.label.trim();
                    if label.is_empty() {
                        action_summary(&key.action)
                    } else {
                        label.to_string()
                    }
                })
            })
            .collect()
    }

    pub fn selected_key_binding(&self) -> Option<(usize, DeckKey)> {
        let key_index = self.selected_key?;
        self.selected_key_for_page(key_index)
            .map(|key| (key_index, key))
    }

    /// Switch the virtual deck hardware model, keeping bindings that still fit the new grid.
    pub fn set_deck_model(&mut self, model: DeckModel) {
        if self.deck_model == model {
            return;
        }
        self.deck_model = model;
        let kind = model.device_kind();
        let key_count = kind.key_count();
        let mut profile = self
            .deck
            .profile(VIRTUAL_DECK_ID)
            .cloned()
            .unwrap_or_else(|| default_profile(kind, &self.list.sounds, &self.sound_ids));
        profile.device_kind = kind;
        for page in &mut profile.pages {
            page.keys.retain(|&index, _| index < key_count);
        }
        if profile.pages.is_empty() {
            profile.pages.push(DeckPage {
                id: Uuid::new_v4(),
                name: "Main".into(),
                keys: BTreeMap::new(), dials: Default::default()
            });
        }
        self.deck.register_deck(
            ConnectedDeck {
                id: VIRTUAL_DECK_ID.into(),
                serial: None,
                kind,
                active_page: 0,
            },
            profile,
        );
        self.selected_key = None;
        self.inspector_synced = None;
        self.last_pressed = None;
    }

    /// Reset the virtual deck to the built-in default profile for the active model and library.
    pub fn reset_deck_profile(&mut self) {
        let kind = self.deck_model.device_kind();
        let profile = default_profile(kind, &self.list.sounds, &self.sound_ids);
        self.deck.register_deck(
            ConnectedDeck {
                id: VIRTUAL_DECK_ID.into(),
                serial: None,
                kind,
                active_page: 0,
            },
            profile,
        );
        self.selected_key = None;
        self.inspector_synced = None;
        self.last_pressed = None;
    }

    pub fn select_deck_page(&mut self, page_index: usize) -> bool {
        if let Some(deck_id) = self.selected_physical_deck.clone() {
            let page_count = self
                .physical_profiles
                .get(&deck_id)
                .map(|profile| profile.pages.len())
                .unwrap_or(0);
            if page_index >= page_count {
                self.notice = format!("Page {} does not exist on this deck.", page_index + 1);
                return false;
            }
            if self.ipc.is_connected() && !self.ipc.set_deck_page(&deck_id, page_index) {
                self.notice = format!(
                    "Could not switch deck page: {}",
                    self.ipc.last_error().unwrap_or("daemon error")
                );
                return false;
            }
            self.physical_pages.insert(deck_id, page_index);
            self.update_breadcrumbs_for_page(page_index);
            self.selected_key = None;
            self.selected_dial = None;
            self.inspector_synced = None;
            self.inspector_page_synced = None;
            self.last_pressed = None;
            self.notice = if self.ipc.is_connected() {
                format!("Switched to page {}", page_index + 1)
            } else {
                format!(
                    "Switched to page {} (engine not running; hardware not updated).",
                    page_index + 1
                )
            };
            true
        } else {
            match self.deck.switch_page(VIRTUAL_DECK_ID, page_index) {
                Ok(()) => {
                    self.update_breadcrumbs_for_page(page_index);
                    self.selected_key = None;
                    self.selected_dial = None;
                    self.inspector_synced = None;
                    self.inspector_page_synced = None;
                    self.last_pressed = None;
                    true
                }
                Err(err) => {
                    self.notice = err.to_string();
                    false
                }
            }
        }
    }

    fn update_breadcrumbs_for_page(&mut self, page_index: usize) {
        if page_index == 0 {
            self.folder_breadcrumbs = vec![0];
            return;
        }
        if let Some(pos) = self
            .folder_breadcrumbs
            .iter()
            .position(|&idx| idx == page_index)
        {
            self.folder_breadcrumbs.truncate(pos + 1);
        } else {
            if self.folder_breadcrumbs.is_empty() {
                self.folder_breadcrumbs.push(0);
            }
            self.folder_breadcrumbs.push(page_index);
        }
    }

    /// Hardware kind of the currently selected deck (physical or virtual).
    pub fn selected_deck_kind(&self) -> DeckDeviceKind {
        match self.selected_physical_deck_info() {
            Some(deck) => deck.kind,
            None => self.deck_model.device_kind(),
        }
    }

    /// True when the active deck (virtual or physical) is a Stream Deck+ with 4 rotary dials.
    pub fn selected_deck_has_dials(&self) -> bool {
        self.selected_deck_kind().has_dials()
    }

    /// True when the active deck (virtual or physical) is a Stream Deck Neo with an infobar.
    pub fn selected_deck_has_infobar(&self) -> bool {
        matches!(self.selected_deck_kind(), DeckDeviceKind::ElgatoNeo)
    }

    /// Sync the inline page-rename draft buffer with the currently active page.
    pub(super) fn sync_page_name_draft(&mut self) {
        let scope = self.inspector_scope();
        let active_page = self.current_page_index();
        if self.inspector_page_synced.as_ref() != Some(&(scope.clone(), active_page)) {
            self.inspector_page_name = self
                .selected_deck_profile()
                .and_then(|p| p.pages.get(active_page))
                .map(|p| p.name.clone())
                .unwrap_or_default();
            self.inspector_page_synced = Some((scope, active_page));
        }
    }

    fn mutate_selected_profile<F, R>(&mut self, f: F) -> Option<R>
    where
        F: FnOnce(&mut DeckProfile) -> R,
    {
        if let Some(deck_id) = self.selected_physical_deck.clone() {
            let result = {
                let profile = self.physical_profiles.get_mut(&deck_id)?;
                f(profile)
            };
            if self.ipc.is_connected()
                && let Some(profile) = self.physical_profiles.get(&deck_id).cloned()
                && !self.ipc.sync_deck_profile(&deck_id, &profile)
            {
                self.notice = format!(
                    "Could not sync deck profile: {}",
                    self.ipc.last_error().unwrap_or("daemon error")
                );
            }
            Some(result)
        } else {
            let active_page = self.deck.active_page(VIRTUAL_DECK_ID).unwrap_or(0);
            let mut profile = self.deck.profile(VIRTUAL_DECK_ID)?.clone();
            let result = f(&mut profile);
            let kind = profile.device_kind;
            let clamped_page = if profile.pages.is_empty() {
                0
            } else {
                active_page.min(profile.pages.len() - 1)
            };
            self.deck.register_deck(
                ConnectedDeck {
                    id: VIRTUAL_DECK_ID.into(),
                    serial: None,
                    kind,
                    active_page: clamped_page,
                },
                profile,
            );
            Some(result)
        }
    }

    /// Append a new blank page to the active deck and switch to it.
    pub fn add_deck_page(&mut self) -> Option<usize> {
        let new_index = self.mutate_selected_profile(|profile| {
            let idx = profile.pages.len();
            profile.pages.push(DeckPage {
                id: Uuid::new_v4(),
                name: format!("Page {}", idx + 1),
                keys: BTreeMap::new(),
                dials: BTreeMap::new(),
            });
            idx
        })?;
        self.select_deck_page(new_index);
        self.notice = format!("Added Page {}", new_index + 1);
        Some(new_index)
    }

    /// Create a child folder page with a `Back` key at slot 0 and bind an `OpenFolder` key
    /// on the currently selected slot or the first empty slot on the active page.
    ///
    /// Returns `(folder_page_index, bound_slot_index)` when created.
    pub fn add_deck_folder(&mut self, name: Option<&str>) -> Option<(usize, usize)> {
        let current_page = self.current_page_index();
        let key_count = self.selected_deck_key_count();
        if key_count == 0 {
            self.notice = "This deck has no keys for a folder button.".into();
            return None;
        }
        let target_slot = self
            .selected_key
            .filter(|&idx| idx < key_count)
            .or_else(|| {
                let page = self.selected_deck_profile()?.pages.get(current_page)?;
                (0..key_count).find(|idx| !page.keys.contains_key(idx))
            })?;
        let folder_id = Uuid::new_v4();
        let existing_count = self.page_count();
        let folder_name = name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("Folder {}", existing_count + 1));

        let folder_page_index = self.mutate_selected_profile(|profile| {
            let mut folder_keys = BTreeMap::new();
            folder_keys.insert(
                0,
                DeckKey {
                    visual: KeyVisual {
                        label: "Back".into(),
                        icon_path: None,
                        background_hex: Some("465266".into()),
                        text_color_hex: None,
                        show_progress: false,
                    },
                    action: DeckAction::NavigateBack,
                },
            );
            let new_idx = profile.pages.len();
            profile.pages.push(DeckPage {
                id: folder_id,
                name: folder_name.clone(),
                keys: folder_keys,
                dials: BTreeMap::new(),
            });
            if let Some(parent) = profile.pages.get_mut(current_page) {
                parent.keys.insert(
                    target_slot,
                    DeckKey {
                        visual: KeyVisual {
                            label: folder_name.clone(),
                            icon_path: None,
                            background_hex: Some("3D6FB8".into()),
                            text_color_hex: None,
                            show_progress: false,
                        },
                        action: DeckAction::OpenFolder { folder_id },
                    },
                );
            }
            new_idx
        })?;

        self.selected_key = Some(target_slot);
        self.selected_dial = None;
        self.inspector_synced = None;
        self.notice = format!(
            "Created folder '{folder_name}' and bound it to Key {}",
            target_slot + 1
        );
        Some((folder_page_index, target_slot))
    }

    /// Rename the active page on the selected deck.
    pub fn rename_current_page(&mut self, name: &str) -> bool {
        let active_page = self.current_page_index();
        let trimmed = name.trim().to_string();
        if trimmed.is_empty() {
            return false;
        }
        let changed = self
            .mutate_selected_profile(|profile| {
                if let Some(page) = profile.pages.get_mut(active_page) {
                    page.name = trimmed.clone();
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
        if changed {
            self.inspector_page_name = trimmed;
            self.inspector_page_synced = Some((self.inspector_scope(), active_page));
        }
        changed
    }

    /// Delete the active page when more than one page exists.
    pub fn delete_current_page(&mut self) -> bool {
        let page_count = self.page_count();
        if page_count <= 1 {
            self.notice = "Cannot delete the last remaining page.".into();
            return false;
        }
        let active_page = self.current_page_index();
        let next_page = active_page.saturating_sub(1);
        let removed_name = self
            .mutate_selected_profile(|profile| {
                if active_page < profile.pages.len() {
                    Some(profile.pages.remove(active_page).name)
                } else {
                    None
                }
            })
            .flatten();
        let Some(removed_name) = removed_name else {
            return false;
        };
        if let Some(deck_id) = self.selected_physical_deck.clone() {
            self.physical_pages.insert(deck_id.clone(), next_page);
            if self.ipc.is_connected() {
                let _ = self.ipc.set_deck_page(&deck_id, next_page);
            }
        } else {
            let _ = self.deck.switch_page(VIRTUAL_DECK_ID, next_page);
        }
        self.folder_breadcrumbs = if next_page == 0 {
            vec![0]
        } else {
            vec![0, next_page]
        };
        self.selected_key = None;
        self.selected_dial = None;
        self.inspector_synced = None;
        self.inspector_page_synced = None;
        self.notice = format!("Deleted page '{removed_name}'");
        true
    }

    /// Navigate to a breadcrumb position in `folder_breadcrumbs`.
    pub fn navigate_to_breadcrumb(&mut self, crumb_pos: usize) -> bool {
        let Some(&target_page) = self.folder_breadcrumbs.get(crumb_pos) else {
            return false;
        };
        self.folder_breadcrumbs.truncate(crumb_pos + 1);
        self.select_deck_page(target_page)
    }

    /// Set or clear a custom icon image path (`PNG`, `JPEG`, or `GIF`) on a key.
    pub fn set_key_icon(&mut self, key_index: usize, icon_path: Option<PathBuf>) -> bool {
        let Some(mut key) = self.selected_key_for_page(key_index) else {
            return false;
        };
        if let Some(path) = &icon_path {
            self.icon_textures.remove(path);
        }
        key.visual.icon_path = icon_path;
        let ok = self.replace_key(key_index, key);
        if ok {
            self.inspector_synced = None;
        }
        ok
    }

    /// Open a native file picker for a custom key icon (PNG, JPEG, GIF).
    pub fn choose_key_icon_dialog(&mut self, key_index: usize) {
        if let Some(path) = rfd::FileDialog::new()
            .set_title("Choose Stream Deck Key Icon")
            .add_filter("Images (PNG, JPEG, GIF)", &["png", "jpg", "jpeg", "gif"])
            .pick_file()
            && self.set_key_icon(key_index, Some(path))
        {
            self.notice = format!("Updated icon for Key {}", key_index + 1);
        }
    }

    /// Add a step to a Multi-Action, Multi-Action Switch (`branch` 0 = State A, 1 = State B),
    /// or Random Action key.
    pub fn multi_action_add_step(
        &mut self,
        key_index: usize,
        branch: usize,
        step: DeckAction,
    ) -> bool {
        let Some(mut key) = self.selected_key_for_page(key_index) else {
            return false;
        };
        match &mut key.action {
            DeckAction::MultiAction { actions } | DeckAction::RandomAction { actions } => {
                actions.push(step);
            }
            DeckAction::MultiActionSwitch { state_a, state_b } => {
                if branch == 1 {
                    state_b.push(step);
                } else {
                    state_a.push(step);
                }
            }
            _ => return false,
        }
        self.replace_key(key_index, key)
    }

    /// Remove a step from a Multi-Action / Switch / Random Action key.
    pub fn multi_action_remove_step(
        &mut self,
        key_index: usize,
        branch: usize,
        step_index: usize,
    ) -> bool {
        let Some(mut key) = self.selected_key_for_page(key_index) else {
            return false;
        };
        let list = match &mut key.action {
            DeckAction::MultiAction { actions } | DeckAction::RandomAction { actions } => actions,
            DeckAction::MultiActionSwitch { state_a, state_b } => {
                if branch == 1 {
                    state_b
                } else {
                    state_a
                }
            }
            _ => return false,
        };
        if step_index >= list.len() {
            return false;
        }
        list.remove(step_index);
        self.replace_key(key_index, key)
    }

    /// Move a step up (`delta = -1`) or down (`delta = 1`) in a Multi-Action / Switch / Random key.
    pub fn multi_action_move_step(
        &mut self,
        key_index: usize,
        branch: usize,
        step_index: usize,
        delta: isize,
    ) -> bool {
        let Some(mut key) = self.selected_key_for_page(key_index) else {
            return false;
        };
        let list = match &mut key.action {
            DeckAction::MultiAction { actions } | DeckAction::RandomAction { actions } => actions,
            DeckAction::MultiActionSwitch { state_a, state_b } => {
                if branch == 1 {
                    state_b
                } else {
                    state_a
                }
            }
            _ => return false,
        };
        let target = step_index as isize + delta;
        if step_index >= list.len() || target < 0 || (target as usize) >= list.len() {
            return false;
        }
        list.swap(step_index, target as usize);
        self.replace_key(key_index, key)
    }

    /// Replace one step inside a Multi-Action / Switch / Random key.
    pub fn multi_action_update_step(
        &mut self,
        key_index: usize,
        branch: usize,
        step_index: usize,
        step: DeckAction,
    ) -> bool {
        let Some(mut key) = self.selected_key_for_page(key_index) else {
            return false;
        };
        let list = match &mut key.action {
            DeckAction::MultiAction { actions } | DeckAction::RandomAction { actions } => actions,
            DeckAction::MultiActionSwitch { state_a, state_b } => {
                if branch == 1 {
                    state_b
                } else {
                    state_a
                }
            }
            _ => return false,
        };
        if step_index >= list.len() {
            return false;
        }
        list[step_index] = step;
        self.replace_key(key_index, key)
    }

    /// Parse and apply JSON settings text for a `DeckAction::PluginAction` key.
    pub fn set_plugin_action_settings_json(
        &mut self,
        key_index: usize,
        raw_json: &str,
    ) -> Result<(), String> {
        self.inspector_plugin_settings = raw_json.to_string();
        let parsed: serde_json::Value = match serde_json::from_str(raw_json) {
            Ok(val) => {
                self.inspector_plugin_settings_error = None;
                val
            }
            Err(err) => {
                let msg = err.to_string();
                self.inspector_plugin_settings_error = Some(msg.clone());
                return Err(msg);
            }
        };
        let Some(mut key) = self.selected_key_for_page(key_index) else {
            return Err("No key selected".into());
        };
        match &mut key.action {
            DeckAction::PluginAction { settings, .. } => {
                *settings = parsed;
            }
            _ => return Err("Selected key is not a plugin action".into()),
        }
        if self.replace_key(key_index, key) {
            Ok(())
        } else {
            Err("Could not save plugin action settings".into())
        }
    }

    /// Send a test `TriggerPluginAction` command to the daemon for the selected key.
    pub fn test_trigger_plugin_action(&mut self, key_index: usize) -> bool {
        let Some(key) = self.selected_key_for_page(key_index) else {
            self.notice = "Select a plugin key first.".into();
            return false;
        };
        let DeckAction::PluginAction {
            uuid,
            name,
            settings,
        } = key.action
        else {
            self.notice = "Selected key is not a plugin action.".into();
            return false;
        };
        if !self.ipc.is_connected() {
            self.notice =
                "Engine not running — start the DeckPad engine to trigger plugin actions.".into();
            return false;
        }
        let deck_id = self
            .selected_physical_deck
            .as_deref()
            .unwrap_or(VIRTUAL_DECK_ID);
        let context = format!(
            "deck:{deck_id}:page:{}:key:{key_index}",
            self.current_page_index()
        );
        match self
            .ipc
            .trigger_plugin_action(&uuid, &context, settings, false)
        {
            Ok(()) => {
                self.notice = format!("Triggered plugin action '{name}' ({uuid})");
                true
            }
            Err(err) => {
                self.notice = format!("Plugin trigger failed: {err}");
                false
            }
        }
    }

    /// Refresh the Plugins & Action Catalog from `deckpad-daemon` (or local scan fallback).
    pub fn refresh_plugins(&mut self, rescan: bool) {
        if self.ipc.is_connected() {
            let list = if rescan {
                self.ipc.rescan_plugins()
            } else {
                self.ipc.list_plugins()
            };
            if let Some(plugins) = list {
                let count = plugins.len();
                self.plugin_panel.set_plugins(plugins);
                if let Some(states) = self.ipc.get_plugin_key_states() {
                    self.plugin_panel.key_states = states;
                }
                self.plugin_panel.status_message = if rescan {
                    Some(format!("Rescanned plugins: {count} bundle(s) found."))
                } else {
                    None
                };
                return;
            }
        }
        self.plugin_panel.scan_local_fallback();
        self.plugin_panel.status_message = if rescan {
            Some(format!(
                "Standalone scan: {} bundle(s) found on disk.",
                self.plugin_panel.plugins.len()
            ))
        } else {
            None
        };
    }

    /// Handle an action emitted by [`PluginPanelState::ui`].
    pub fn handle_plugin_panel_action(&mut self, action: PluginPanelAction) {
        match action {
            PluginPanelAction::Rescan => {
                self.refresh_plugins(true);
            }
            PluginPanelAction::Install(path) => {
                if !self.ipc.is_connected() {
                    self.plugin_panel.status_message = Some(
                        "Start the DeckPad engine to install plugin bundles into the daemon."
                            .into(),
                    );
                    self.notice =
                        "Engine not running — start DeckPad engine to install plugins.".into();
                    return;
                }
                match self.ipc.install_plugin(path) {
                    Ok(info) => {
                        self.notice = format!("Installed plugin '{}'", info.name);
                        self.plugin_panel.status_message =
                            Some(format!("Installed '{}' ({})", info.name, info.id));
                        self.refresh_plugins(false);
                    }
                    Err(err) => {
                        self.notice = format!("Plugin install failed: {err}");
                        self.plugin_panel.status_message = Some(format!("Install failed: {err}"));
                    }
                }
            }
            PluginPanelAction::Start(plugin_id) => {
                if !self.ipc.is_connected() {
                    self.notice = "Start the DeckPad engine to run plugins.".into();
                    return;
                }
                match self.ipc.start_plugin(&plugin_id) {
                    Ok(()) => {
                        self.notice = format!("Started plugin {plugin_id}");
                        self.refresh_plugins(false);
                    }
                    Err(err) => {
                        self.notice = format!("Could not start plugin: {err}");
                        self.plugin_panel.status_message = Some(err);
                    }
                }
            }
            PluginPanelAction::Stop(plugin_id) => {
                if !self.ipc.is_connected() {
                    self.notice = "Start the DeckPad engine to stop plugins.".into();
                    return;
                }
                match self.ipc.stop_plugin(&plugin_id) {
                    Ok(()) => {
                        self.notice = format!("Stopped plugin {plugin_id}");
                        self.refresh_plugins(false);
                    }
                    Err(err) => {
                        self.notice = format!("Could not stop plugin: {err}");
                        self.plugin_panel.status_message = Some(err);
                    }
                }
            }
            PluginPanelAction::BindAction {
                plugin_name,
                action,
            } => {
                let key_count = self.selected_deck_key_count();
                let target_key = self
                    .selected_key
                    .filter(|&idx| idx < key_count)
                    .or_else(|| {
                        let page = self.selected_deck_profile()?.pages.get(self.current_page_index())?;
                        (0..key_count).find(|idx| !page.keys.contains_key(idx))
                    })
                    .or_else(|| (key_count > 0).then_some(0));
                let Some(key_index) = target_key else {
                    self.notice = "This deck has no keys to bind a plugin action.".into();
                    return;
                };
                let key = DeckKey {
                    visual: KeyVisual {
                        label: truncate_label(&action.name, 14),
                        icon_path: action.icon_path.clone(),
                        background_hex: Some("6E4FA8".into()),
                        text_color_hex: None,
                        show_progress: false,
                    },
                    action: DeckAction::PluginAction {
                        uuid: action.uuid.clone(),
                        name: action.name.clone(),
                        settings: serde_json::json!({}),
                    },
                };
                if self.replace_key(key_index, key) {
                    self.selected_key = Some(key_index);
                    self.selected_dial = None;
                    self.inspector_synced = None;
                    self.notice = format!(
                        "Bound '{plugin_name}: {}' to Key {}",
                        action.name,
                        key_index + 1
                    );
                }
            }
        }
    }

    // ---- Stream Deck+ rotary dials -------------------------------------------------------

    /// Select a Stream Deck+ rotary dial (`0..4`) for editing in the inspector.
    pub fn select_dial(&mut self, dial_index: Option<usize>) {
        self.selected_dial = dial_index.filter(|&i| i < 4);
        if self.selected_dial.is_some() {
            self.selected_key = None;
            self.inspector_synced = None;
        }
    }

    /// Read the active page's [`DialBinding`] for `dial_index` (defaults to empty binding).
    pub fn selected_dial_binding(&self, dial_index: usize) -> DialBinding {
        let active_page = self.current_page_index();
        self.selected_deck_profile()
            .and_then(|profile| profile.pages.get(active_page))
            .and_then(|page| page.dials.get(&dial_index))
            .cloned()
            .unwrap_or_default()
    }

    /// Update a Stream Deck+ rotary dial binding on the active page and sync to hardware.
    pub fn set_dial_binding(&mut self, dial_index: usize, binding: DialBinding) -> bool {
        if dial_index >= 4 {
            return false;
        }
        let active_page = self.current_page_index();
        self.mutate_selected_profile(|profile| {
            if let Some(page) = profile.pages.get_mut(active_page) {
                page.dials.insert(dial_index, binding);
                true
            } else {
                false
            }
        })
        .unwrap_or(false)
    }

    /// Trigger a Stream Deck+ dial's CW rotation action.
    pub fn trigger_dial_cw(&mut self, dial_index: usize) {
        self.select_dial(Some(dial_index));
        if let Some(action) = self.selected_dial_binding(dial_index).turn_cw {
            self.execute_action(*action);
        }
    }

    /// Trigger a Stream Deck+ dial's CCW rotation action.
    pub fn trigger_dial_ccw(&mut self, dial_index: usize) {
        self.select_dial(Some(dial_index));
        if let Some(action) = self.selected_dial_binding(dial_index).turn_ccw {
            self.execute_action(*action);
        }
    }

    /// Trigger a Stream Deck+ dial's push/press action.
    pub fn trigger_dial_press(&mut self, dial_index: usize) {
        self.select_dial(Some(dial_index));
        if let Some(action) = self.selected_dial_binding(dial_index).press {
            self.execute_action(*action);
        }
    }

    /// Trigger a Stream Deck+ touchstrip segment's tap action.
    pub fn trigger_dial_touch_tap(&mut self, dial_index: usize) {
        self.select_dial(Some(dial_index));
        if let Some(action) = self.selected_dial_binding(dial_index).touch_tap {
            self.execute_action(*action);
        }
    }

    /// Press a virtual deck key: selects it for inspection and runs its bound action.
    pub fn press_deck_key(&mut self, key_index: usize) {
        self.selected_key = Some(key_index);
        self.selected_dial = None;
        self.inspector_synced = None;
        self.last_pressed = Some((key_index, Instant::now()));
        let events = match ActionExecutor::handle_input(
            &mut self.deck,
            VIRTUAL_DECK_ID,
            DeckInput::KeyPress { key_index },
        ) {
            Ok(events) => events,
            Err(err) => {
                self.notice = format!("Deck error: {err}");
                return;
            }
        };
        self.process_deck_events(events);
    }

    fn process_deck_events(&mut self, events: Vec<DeckEvent>) {
        for event in events {
            match event {
                DeckEvent::KeyPressed { .. }
                | DeckEvent::KeyReleased { .. }
                | DeckEvent::DialRotated { .. }
                | DeckEvent::DialPressed { .. }
                | DeckEvent::DialReleased { .. }
                | DeckEvent::TouchTapped { .. }
                | DeckEvent::TouchSwiped { .. }
                | DeckEvent::TouchPointPressed { .. }
                | DeckEvent::TouchPointReleased { .. } => {}
                DeckEvent::PageChanged { page_index, .. } => {
                    self.selected_key = None;
                    self.inspector_synced = None;
                    self.last_pressed = None;
                    self.notice = format!("Deck page changed to {}", page_index + 1);
                }
                DeckEvent::Action { action, .. } => self.execute_action(action),
            }
        }
    }

    /// Import an Elgato `.sdProfile` folder from disk into the selected deck (physical or virtual).
    pub fn import_elgato_profile_from_path(&mut self, path: &Path) -> Result<usize, String> {
        let profile = import_sd_profile(path).map_err(|err| err.to_string())?;
        let key_count: usize = profile.pages.iter().map(|p| p.keys.len()).sum();
        let page_count = profile.pages.len();
        let profile_name = profile.name.clone();
        if let Some(deck) = self.selected_physical_deck_info().cloned() {
            let deck_id = deck.id.clone();
            self.physical_profiles.insert(deck_id.clone(), profile.clone());
            self.physical_pages.insert(deck_id.clone(), 0);
            self.selected_key = None;
            self.inspector_synced = None;
            self.last_pressed = None;
            let was_connected = self.ipc.is_connected();
            let synced = was_connected && self.ipc.sync_deck_profile(&deck_id, &profile);
            self.notice = if synced {
                format!(
                    "Imported Elgato profile '{profile_name}' ({page_count} page(s), {key_count} key(s)) to {}",
                    deck.name
                )
            } else if was_connected {
                format!(
                    "Imported Elgato profile '{profile_name}' locally, but pushing it to {} failed: {}",
                    deck.name,
                    self.ipc.last_error().unwrap_or("daemon error")
                )
            } else {
                format!(
                    "Imported Elgato profile '{profile_name}' ({page_count} page(s), {key_count} key(s)) to {} (engine not running; not uploaded)",
                    deck.name
                )
            };
            return Ok(key_count);
        }
        self.deck_model = match profile.device_kind {
            DeckDeviceKind::ElgatoMini => DeckModel::Mini,
            DeckDeviceKind::ElgatoXl => DeckModel::Xl,
            DeckDeviceKind::ElgatoPlus => DeckModel::Plus,
            DeckDeviceKind::ElgatoNeo => DeckModel::Neo,
            _ => DeckModel::Mk2,
        };
        let kind = self.deck_model.device_kind();
        let mut deck = DeckManager::new();
        deck.register_deck(
            ConnectedDeck {
                id: VIRTUAL_DECK_ID.into(),
                serial: None,
                kind,
                active_page: 0,
            },
            profile,
        );
        self.deck = deck;
        self.selected_key = None;
        self.inspector_synced = None;
        self.notice = format!(
            "Imported Elgato profile '{profile_name}' ({page_count} page(s), {key_count} key(s))"
        );
        Ok(key_count)
    }

    /// Open a file picker to import an Elgato `.streamDeckProfile` archive (or `.sdProfile`
    /// manifest/directory) into DeckPad's deck grid.
    pub fn import_elgato_profile_dialog(&mut self) {
        let mut dialog = rfd::FileDialog::new()
            .set_title("Import Elgato Stream Deck Profile")
            .add_filter(
                "Elgato Stream Deck Profile",
                &["streamDeckProfile", "zip", "json"],
            );
        if let Some(dir) = default_elgato_profiles_dir().filter(|p| p.is_dir()) {
            dialog = dialog.set_directory(dir);
        }
        if let Some(path) = dialog.pick_file()
            && let Err(err) = self.import_elgato_profile_from_path(&path)
        {
            self.notice = format!("Elgato profile import failed: {err}");
        }
    }

    /// Open a save dialog to export the selected deck's profile as an Elgato `.streamDeckProfile`.
    pub fn export_elgato_profile_dialog(&mut self) {
        let Some(profile) = self.selected_deck_profile().cloned() else {
            self.notice = "No active deck profile to export.".into();
            return;
        };
        let stem: String = profile
            .name
            .trim()
            .chars()
            .map(|c| {
                if c.is_control()
                    || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
                {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        let stem = if stem.is_empty() {
            "deckpad-profile".to_string()
        } else {
            stem
        };
        let mut dialog = rfd::FileDialog::new()
            .set_title("Export Elgato Stream Deck Profile")
            .set_file_name(format!("{stem}.streamDeckProfile"))
            .add_filter("Elgato Stream Deck Profile", &["streamDeckProfile"]);
        if let Some(dir) = default_elgato_profiles_dir().filter(|p| p.is_dir()) {
            dialog = dialog.set_directory(dir);
        }
        let Some(mut dest) = dialog.save_file() else {
            return;
        };
        if dest.extension().is_none() {
            dest.set_extension("streamDeckProfile");
        }
        match export_sd_profile(&profile, &dest) {
            Ok(out) => {
                self.notice = format!("Exported Elgato profile to {}", out.display());
            }
            Err(err) => {
                self.notice = format!("Elgato profile export failed: {err}");
            }
        }
    }

    /// Execute a resolved deck action against local state and (when connected) the daemon.
    pub fn execute_action(&mut self, action: DeckAction) {
        match action {
            DeckAction::PlaySound { sound_id, routing } => {
                if let Some(index) = self.sound_ids.iter().position(|id| *id == sound_id) {
                    if let Some(target) = routing {
                        self.routing = target;
                    }
                    self.play_sound(index);
                } else {
                    self.notice = "Key is bound to a sound that is not loaded".into();
                }
            }
            DeckAction::StopAll => self.stop_all(),
            DeckAction::TogglePause => self.toggle_pause(),
            DeckAction::ToggleMicMute => self.toggle_mic_mute(),
            DeckAction::SetRouting(target) => self.set_routing(target),
            DeckAction::SelectCategory(_) => {
                self.selected_category = None;
                self.notice = "Selected All Sounds".into();
            }
            DeckAction::AdjustVolume { delta_db } => {
                self.set_master_volume_db(self.master_volume_db + delta_db);
            }
            DeckAction::SwitchPage { .. }
            | DeckAction::OpenFolder { .. }
            | DeckAction::NavigateBack => {
                match ActionExecutor::execute_action(&mut self.deck, VIRTUAL_DECK_ID, &action) {
                    Ok(events) => self.process_deck_events(events),
                    Err(err) => self.notice = err.to_string(),
                }
            }
            DeckAction::SetBrightness { percent } => {
                self.set_deck_brightness(percent);
            }
            DeckAction::SleepDeck => {
                self.set_deck_brightness(0);
                self.notice = "Deck sleeping (brightness set to 0%)".into();
            }
            DeckAction::MultiActionSwitch { state_a, .. } => {
                for step in state_a {
                    self.execute_action(step);
                }
            }
            DeckAction::RandomAction { actions } => {
                if let Some(first) = actions.into_iter().next() {
                    self.execute_action(first);
                }
            }
            DeckAction::OpenUrl { url } => {
                if url.trim().is_empty() {
                    self.notice = "Set a URL in the Key Inspector first.".into();
                } else {
                    let _ = webbrowser::open(url.trim());
                    self.notice = format!("Opened {url}");
                }
            }
            DeckAction::RunCommand { program, args } => {
                if program.trim().is_empty() {
                    self.notice = "Set a program path in the Key Inspector first.".into();
                } else {
                    match Command::new(program.trim())
                        .args(&args)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                    {
                        Ok(_) => self.notice = format!("Launched {program}"),
                        Err(err) => self.notice = format!("Could not launch {program}: {err}"),
                    }
                }
            }
            DeckAction::SendHotkey { chord } => {
                self.notice = format!("Hotkey '{chord}' runs on hardware/daemon trigger.");
            }
            DeckAction::TypeText { text, .. } => {
                self.notice = format!("Type Text ('{}') runs on hardware/daemon trigger.", truncate_label(&text, 20));
            }
            DeckAction::Delay { millis } => {
                self.notice = format!("Delay {millis} ms");
            }
            DeckAction::MultiAction { actions } => {
                for step in actions {
                    self.execute_action(step);
                }
            }
            DeckAction::MediaControl(key) => {
                self.notice = format!("Media key ({key:?}) runs on hardware/daemon trigger.");
            }
            DeckAction::Obs(_) => {
                self.notice = "OBS WebSocket action configured.".into();
            }
            DeckAction::PluginAction { name, uuid, .. } => {
                self.notice = format!(
                    "Preserved Elgato plugin key '{name}' ({uuid}) — runs in Elgato Stream Deck software."
                );
            }
        }
    }

    /// Bind a library sound to `key_index` on the selected deck's active page.
    pub fn bind_sound_to_key(&mut self, key_index: usize, sound_index: Option<usize>) -> bool {
        let Some(sound_index) = sound_index else {
            return false;
        };
        let Some(&sound_id) = self.sound_ids.get(sound_index) else {
            return false;
        };
        let Some(sound) = self.list.sounds.get(sound_index) else {
            return false;
        };
        let sound_title = sound.title.clone();
        let sound_color = sound.color;
        let mut key = self
            .selected_key_for_page(key_index)
            .unwrap_or_else(|| DeckKey {
                visual: KeyVisual::default(),
                action: DeckAction::StopAll,
            });
        key.action = DeckAction::PlaySound {
            sound_id,
            routing: None,
        };
        if key.visual.label.trim().is_empty() {
            key.visual.label = truncate_label(&sound_title, 14);
        }
        if key
            .visual
            .background_hex
            .as_deref()
            .is_none_or(|hex| hex.trim().is_empty())
        {
            key.visual.background_hex = Some(
                sound_color
                    .map(hex_string)
                    .unwrap_or_else(|| default_sound_color_hex(sound_index).to_string()),
            );
        }
        if !self.replace_key(key_index, key) {
            return false;
        }
        self.selected_key = Some(key_index);
        self.inspector_synced = None;
        let physical_offline =
            !self.is_virtual_deck_selected() && !self.ipc.is_connected();
        let target = match self.selected_physical_deck_info() {
            Some(deck) => format!("{} key {}", deck.name, key_index + 1),
            None => format!("key {}", key_index + 1),
        };
        self.notice = if physical_offline {
            format!(
                "Bound '{}' locally to {} (engine not running; not uploaded)",
                sound_title, target
            )
        } else {
            format!("Bound '{}' to {}", sound_title, target)
        };
        true
    }

    pub fn bind_selected_sound_to_key(&mut self, key_index: usize) -> bool {
        let Some(sound_index) = self.selected_sound else {
            self.notice = "Select a sound first".into();
            return false;
        };
        self.bind_sound_to_key(key_index, Some(sound_index))
    }

    /// Bind `DeckAction::PlaySound { sound_id }` to an exact `(deck, page, key)` target.
    ///
    /// `deck_id` of `None` or `Some(VIRTUAL_DECK_ID)` targets the virtual deck; any other
    /// ID targets a physical deck and uploads immediately via `BindDeckKey` when connected.
    pub fn bind_sound_to_deck_key(
        &mut self,
        deck_id: Option<&str>,
        page_index: usize,
        key_index: usize,
        sound_index: usize,
        label: Option<&str>,
    ) -> bool {
        let (Some(sound), Some(&sound_id)) = (
            self.list.sounds.get(sound_index),
            self.sound_ids.get(sound_index),
        ) else {
            self.notice = "Select a sound first".into();
            return false;
        };
        let sound_title = sound.title.clone();
        let sound_color = sound.color;
        let is_virtual = matches!(deck_id, None | Some(VIRTUAL_DECK_ID));
        let (rows, cols) = self.deck_grid_size_for(deck_id);
        let key_count = usize::from(rows) * usize::from(cols);
        if key_count == 0 || key_index >= key_count {
            self.notice = format!("Key {} is outside the selected deck grid.", key_index + 1);
            return false;
        }
        let existing = self.key_at(deck_id, page_index, key_index);
        let mut key = existing.unwrap_or_else(|| DeckKey {
            visual: KeyVisual::default(),
            action: DeckAction::StopAll,
        });
        key.action = DeckAction::PlaySound {
            sound_id,
            routing: None,
        };
        let label_text = label
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string)
            .or_else(|| {
                let current = key.visual.label.trim();
                (!current.is_empty()).then(|| current.to_string())
            })
            .unwrap_or_else(|| truncate_label(&sound_title, 14));
        key.visual.label = label_text;
        if key
            .visual
            .background_hex
            .as_deref()
            .is_none_or(|hex| hex.trim().is_empty())
        {
            key.visual.background_hex = Some(
                sound_color
                    .map(hex_string)
                    .unwrap_or_else(|| default_sound_color_hex(sound_index).to_string()),
            );
        }
        if is_virtual {
            let page_ok = self
                .deck
                .profile(VIRTUAL_DECK_ID)
                .is_some_and(|profile| page_index < profile.pages.len());
            if !page_ok {
                self.notice = format!("Page {} does not exist on the virtual deck.", page_index + 1);
                return false;
            }
            return match self
                .deck
                .set_key_binding(VIRTUAL_DECK_ID, page_index, key_index, key)
            {
                Ok(()) => {
                    self.inspector_synced = None;
                    let page_name = self
                        .deck
                        .profile(VIRTUAL_DECK_ID)
                        .and_then(|profile| profile.pages.get(page_index))
                        .map(|page| page.name.clone())
                        .unwrap_or_default();
                    self.notice = format!(
                        "Bound '{}' to Virtual deck · {} key {}",
                        sound_title,
                        page_name,
                        key_index + 1
                    );
                    true
                }
                Err(err) => {
                    self.notice = err.to_string();
                    false
                }
            };
        }
        let physical_id = deck_id.unwrap_or_default();
        let deck_name = self
            .physical_decks
            .iter()
            .find(|deck| deck.id == physical_id)
            .map(|deck| deck.name.clone())
            .unwrap_or_else(|| physical_id.to_string());
        let (page_name, previous) = {
            let Some(profile) = self.physical_profiles.get_mut(physical_id) else {
                self.notice = "Selected physical deck has no loaded profile.".into();
                return false;
            };
            let Some(page) = profile.pages.get_mut(page_index) else {
                self.notice = format!("Page {} does not exist on {deck_name}.", page_index + 1);
                return false;
            };
            let page_name = page.name.clone();
            let previous = page.keys.insert(key_index, key.clone());
            (page_name, previous)
        };
        if self.ipc.is_connected() {
            let uploaded = u8::try_from(key_index)
                .ok()
                .is_some_and(|key_u8| self.ipc.bind_deck_key(physical_id, page_index, key_u8, &key));
            if !uploaded {
                if let Some(profile) = self.physical_profiles.get_mut(physical_id) {
                    match previous {
                        Some(previous) => {
                            profile.pages[page_index].keys.insert(key_index, previous);
                        }
                        None => {
                            profile.pages[page_index].keys.remove(&key_index);
                        }
                    }
                }
                self.notice = format!(
                    "Could not bind key: {}",
                    self.ipc.last_error().unwrap_or("daemon error")
                );
                return false;
            }
        }
        self.inspector_synced = None;
        self.notice = if self.ipc.is_connected() {
            format!(
                "Bound '{}' to {} · {} key {}",
                sound_title,
                deck_name,
                page_name,
                key_index + 1
            )
        } else {
            format!(
                "Bound '{}' locally to {} · {} key {} (engine not running; not uploaded)",
                sound_title,
                deck_name,
                page_name,
                key_index + 1
            )
        };
        true
    }

    /// Open the modal that binds a soundboard sound to a Stream Deck key.
    pub fn open_bind_sound_modal(&mut self, sound_index: usize) {
        let Some(sound_title) = self
            .list
            .sounds
            .get(sound_index)
            .map(|sound| sound.title.clone())
        else {
            return;
        };
        if self.ipc.is_connected() && !self.physical_decks_loaded {
            self.load_physical_decks();
        }
        let deck_id = self.physical_decks.first().map(|deck| deck.id.clone());
        if let Some(id) = deck_id.as_deref()
            && !self.physical_profiles.contains_key(id)
            && let Some(deck) = self.physical_decks.first().cloned()
        {
            self.physical_profiles
                .insert(id.to_string(), empty_deck_profile(deck.kind, &deck.name));
            self.physical_pages.entry(id.to_string()).or_insert(0);
        }
        self.bind_sound_modal = Some(BindSoundModalState {
            sound_index,
            deck_id,
            page_index: 0,
            key_index: None,
            label: sound_title,
        });
    }

    /// Confirm the open bind modal, binding the sound to the chosen deck/page/key.
    pub fn confirm_bind_sound_modal(&mut self) -> bool {
        let Some(state) = self.bind_sound_modal.clone() else {
            return false;
        };
        let Some(key_index) = state.key_index else {
            self.notice = "Choose a key slot first.".into();
            return false;
        };
        let ok = self.bind_sound_to_deck_key(
            state.deck_id.as_deref(),
            state.page_index,
            key_index,
            state.sound_index,
            Some(&state.label),
        );
        if ok {
            self.bind_sound_modal = None;
        }
        ok
    }

    fn store_physical_key(
        &mut self,
        deck_id: &str,
        page_index: usize,
        key_index: usize,
        key: DeckKey,
    ) {
        if let Some(profile) = self.physical_profiles.get_mut(deck_id)
            && let Some(page) = profile.pages.get_mut(page_index)
        {
            page.keys.insert(key_index, key);
        }
    }

    fn replace_key(&mut self, key_index: usize, key: DeckKey) -> bool {
        let page = self.current_page_index();
        if let Some(deck_id) = self.selected_physical_deck.clone() {
            let key_count = self.selected_deck_key_count();
            if key_index >= key_count {
                self.notice = format!("Key {} is outside the selected deck grid.", key_index + 1);
                return false;
            }
            let Some(previous) = self.key_at(Some(&deck_id), page, key_index) else {
                if self.selected_deck_profile().is_none()
                    || self
                        .physical_profiles
                        .get(&deck_id)
                        .is_none_or(|profile| page >= profile.pages.len())
                {
                    self.notice = "Page does not exist on the selected deck.".into();
                    return false;
                }
                self.store_physical_key(&deck_id, page, key_index, key.clone());
                if self.ipc.is_connected() {
                    let uploaded = u8::try_from(key_index).ok().is_some_and(|key_u8| {
                        self.ipc.bind_deck_key(&deck_id, page, key_u8, &key)
                    });
                    if !uploaded {
                        if let Some(profile) = self.physical_profiles.get_mut(&deck_id)
                            && let Some(page_ref) = profile.pages.get_mut(page)
                        {
                            page_ref.keys.remove(&key_index);
                        }
                        self.notice = format!(
                            "Could not upload key: {}",
                            self.ipc.last_error().unwrap_or("daemon error")
                        );
                        return false;
                    }
                } else {
                    self.notice = format!(
                        "Key {} saved locally; start the engine to upload to hardware.",
                        key_index + 1
                    );
                }
                return true;
            };
            self.store_physical_key(&deck_id, page, key_index, key.clone());
            if self.ipc.is_connected() {
                let uploaded = u8::try_from(key_index).ok().is_some_and(|key_u8| {
                    self.ipc.bind_deck_key(&deck_id, page, key_u8, &key)
                });
                if !uploaded {
                    self.store_physical_key(&deck_id, page, key_index, previous);
                    self.notice = format!(
                        "Could not upload key: {}",
                        self.ipc.last_error().unwrap_or("daemon error")
                    );
                    return false;
                }
            } else {
                self.notice = format!(
                    "Key {} saved locally; start the engine to upload to hardware.",
                    key_index + 1
                );
            }
            true
        } else {
            match self
                .deck
                .set_key_binding(VIRTUAL_DECK_ID, page, key_index, key)
            {
                Ok(()) => true,
                Err(err) => {
                    self.notice = err.to_string();
                    false
                }
            }
        }
    }

    pub fn set_key_label(&mut self, key_index: usize, label: &str) -> bool {
        let Some(mut key) = self.selected_key_for_page(key_index) else {
            return false;
        };
        key.visual.label = label.to_string();
        self.replace_key(key_index, key)
    }

    pub fn set_key_color(&mut self, key_index: usize, hex: &str) -> bool {
        let Some(mut key) = self.selected_key_for_page(key_index) else {
            return false;
        };
        key.visual.background_hex = normalize_hex(hex);
        self.replace_key(key_index, key)
    }

    pub fn set_key_action(&mut self, key_index: usize, action: DeckAction) -> bool {
        let mut key = self.selected_key_for_page(key_index).unwrap_or_else(|| DeckKey {
            visual: KeyVisual::default(),
            action: action.clone(),
        });
        key.action = action;
        if key.visual.label.trim().is_empty() {
            key.visual.label = action_summary(&key.action);
        }
        let ok = self.replace_key(key_index, key);
        if ok {
            self.inspector_synced = None;
        }
        ok
    }

    pub fn clear_key(&mut self, key_index: usize) -> bool {
        let page = self.current_page_index();
        if let Some(deck_id) = self.selected_physical_deck.clone() {
            let Ok(key_u8) = u8::try_from(key_index) else {
                self.notice = "Key index is out of range for hardware upload.".into();
                return false;
            };
            let removed = {
                let Some(profile) = self.physical_profiles.get_mut(&deck_id) else {
                    self.notice = "Selected physical deck has no loaded profile.".into();
                    return false;
                };
                let Some(page_ref) = profile.pages.get_mut(page) else {
                    self.notice = format!("Page {} does not exist on this deck.", page + 1);
                    return false;
                };
                page_ref.keys.remove(&key_index)
            };
            if self.ipc.is_connected()
                && let Err(err) = self.ipc.clear_deck_key(&deck_id, page, key_u8)
            {
                if let Some(removed) = removed
                    && let Some(profile) = self.physical_profiles.get_mut(&deck_id)
                    && let Some(page_ref) = profile.pages.get_mut(page)
                {
                    page_ref.keys.insert(key_index, removed);
                }
                self.notice = format!("Could not clear key: {err}");
                return false;
            }
            self.inspector_synced = None;
            true
        } else {
            match self
                .deck
                .clear_key_binding(VIRTUAL_DECK_ID, page, key_index)
            {
                Ok(()) => {
                    self.inspector_synced = None;
                    true
                }
                Err(err) => {
                    self.notice = err.to_string();
                    false
                }
            }
        }
    }

    fn key_is_flashing(&self, key_index: usize, now: Instant) -> bool {
        self.last_pressed.is_some_and(|(index, pressed_at)| {
            index == key_index && now.saturating_duration_since(pressed_at) < KEY_FLASH
        })
    }

    fn key_is_playing(&self, key: &DeckKey, now: Instant) -> bool {
        let DeckAction::PlaySound { sound_id, .. } = &key.action else {
            return false;
        };
        self.active_sounds.iter().any(|active| {
            self.sound_ids.get(active.index) == Some(sound_id)
                && (active.looping
                    || now.saturating_duration_since(active.started_at) < active.duration)
        })
    }

    fn playback_progress(&self, key: &DeckKey, now: Instant) -> f32 {
        let DeckAction::PlaySound { sound_id, .. } = &key.action else {
            return 0.0;
        };
        self.active_sounds
            .iter()
            .find(|active| self.sound_ids.get(active.index) == Some(sound_id))
            .map(|active| {
                let total = active.duration.as_secs_f32().max(0.001);
                let elapsed = now
                    .saturating_duration_since(active.started_at)
                    .as_secs_f32();
                if active.looping {
                    (elapsed % total) / total
                } else {
                    (elapsed / total).clamp(0.0, 1.0)
                }
            })
            .unwrap_or(0.0)
    }

    /// Lazily load and cache a PNG or GIF key icon for rendering in the deck grid.
    pub(super) fn key_icon_texture(
        &mut self,
        ctx: &egui::Context,
        path: &Path,
    ) -> Option<egui::TextureHandle> {
        if let Some(cached) = self.icon_textures.get(path) {
            return cached.clone();
        }
        let loaded = std::fs::read(path).ok().and_then(|bytes| {
            let color_image = if let Ok(data) = eframe::icon_data::from_png_bytes(&bytes)
                && data.width > 0
                && data.height > 0
            {
                Some(egui::ColorImage::from_rgba_unmultiplied(
                    [data.width as usize, data.height as usize],
                    &data.rgba,
                ))
            } else if let Ok(gif) = deckpad_streamdeck::decode_gif_bytes(&bytes)
                && let Some(first) = gif.frames.first()
                && first.image.width > 0
                && first.image.height > 0
            {
                Some(egui::ColorImage::from_rgba_unmultiplied(
                    [first.image.width as usize, first.image.height as usize],
                    &first.image.pixels,
                ))
            } else {
                None
            }?;
            Some(ctx.load_texture(
                format!("deck-key-icon:{}", path.display()),
                color_image,
                egui::TextureOptions::LINEAR,
            ))
        });
        self.icon_textures.insert(path.to_path_buf(), loaded.clone());
        loaded
    }

    // ---- Waveform editor helpers ---------------------------------------------------------

    fn sound_file_path(sound: &Sound) -> Option<PathBuf> {
        let url = sound.url.trim();
        if url.is_empty() {
            return None;
        }
        Some(PathBuf::from(url))
    }

    /// Decode (or reuse cached) peaks, LUFS, and duration for a sound whose file exists on disk.
    fn decoded_clip(&self, sound: &Sound) -> Option<DecodedClip> {
        let path = Self::sound_file_path(sound)?;
        let cached = self.clip_cache.borrow().get(&path).cloned();
        if let Some(cached) = cached {
            return cached;
        }
        if !path.is_file() {
            return None;
        }
        let decoded = deckpad_audio::decode_file(&path, 48_000, 2)
            .ok()
            .map(|decoded| {
                let peaks = deckpad_audio::extract_waveform_peaks(
                    &decoded.samples,
                    decoded.channels,
                    WAVEFORM_BARS,
                );
                let peak_amplitude = decoded
                    .samples
                    .iter()
                    .filter(|sample| sample.is_finite())
                    .fold(0.0f32, |max, &sample| max.max(sample.abs()))
                    .clamp(0.0, 1.0);
                DecodedClip {
                    peaks,
                    lufs: decoded.lufs,
                    duration_ms: decoded.duration_ms,
                    peak_amplitude,
                }
            });
        self.clip_cache.borrow_mut().insert(path, decoded.clone());
        decoded
    }

    fn decoded_clip_for(&self, index: usize) -> Option<DecodedClip> {
        self.decoded_clip(self.list.sounds.get(index)?)
    }

    fn clip_duration_ms(&self, index: usize) -> u64 {
        if let Some(clip) = self.decoded_clip_for(index) {
            return clip.duration_ms.max(1);
        }
        self.list
            .sounds
            .get(index)
            .map(|sound| sound.duration_secs.max(1).saturating_mul(1000))
            .unwrap_or(1000)
    }

    pub fn selected_duration_ms(&self) -> u64 {
        self.selected_sound
            .map(|index| self.clip_duration_ms(index))
            .unwrap_or(0)
    }

    /// Measured `(LUFS, Soundpad dB)` for the selected sound when its file decoded successfully.
    pub fn selected_loudness(&self) -> Option<(f64, f64)> {
        let index = self.selected_sound?;
        let clip = self.decoded_clip_for(index)?;
        Some((clip.lufs, deckpad_audio::lufs_to_soundpad_db(clip.lufs)))
    }

    /// Deterministic procedural waveform peaks in `0.04..=1.0` for a sound.
    pub fn waveform_peaks(index: usize, sound: &Sound, bars: usize) -> Vec<f32> {
        if bars == 0 {
            return Vec::new();
        }
        let mut state: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in sound
            .hash
            .bytes()
            .chain(sound.title.bytes())
            .chain(std::iter::once(index as u8))
        {
            state ^= u64::from(byte);
            state = state.wrapping_mul(0x0000_0100_0000_01b3);
        }
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 11) as f32 / (1u64 << 53) as f32
        };
        (0..bars)
            .map(|bar| {
                let t = (bar as f32 + 0.5) / bars as f32;
                let envelope = (std::f32::consts::PI * t).sin().powf(0.55);
                let grain = 0.3 + 0.7 * next();
                (envelope * grain).clamp(0.04, 1.0)
            })
            .collect()
    }

    pub fn selected_waveform_peaks(&self) -> Vec<f32> {
        self.selected_sound
            .and_then(|index| {
                let sound = self.list.sounds.get(index)?;
                match self.decoded_clip(sound) {
                    Some(clip) => Some(clip.peaks),
                    None => Some(Self::waveform_peaks(index, sound, WAVEFORM_BARS)),
                }
            })
            .unwrap_or_default()
    }

    // ---- UI actions (file pickers) -------------------------------------------------------

    fn pick_import_spl(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Soundpad soundlist", &["spl"])
            .pick_file()
        else {
            return;
        };
        match std::fs::read(&path) {
            Ok(bytes) => {
                if let Err(err) = self.import_spl_bytes(&bytes) {
                    self.notice = format!("Import failed: {err}");
                }
            }
            Err(err) => self.notice = format!("Import failed: {err}"),
        }
    }

    fn pick_export_spl(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Soundpad soundlist", &["spl"])
            .set_file_name("soundlist.spl")
            .save_file()
        else {
            return;
        };
        match std::fs::write(&path, self.export_spl_bytes()) {
            Ok(()) => self.notice = format!("Exported {}", path.display()),
            Err(err) => self.notice = format!("Export failed: {err}"),
        }
    }

    fn pick_add_sounds(&mut self) {
        let Some(paths) = rfd::FileDialog::new()
            .add_filter("Audio files", &["wav", "mp3", "flac", "ogg", "opus", "m4a"])
            .pick_files()
        else {
            return;
        };
        let added = paths.len();
        for path in paths {
            self.add_sound_from_path(&path);
        }
        if added > 0 {
            self.notice = format!("Added {added} sound(s)");
        }
    }
}

impl eframe::App for DeckPadApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.ui_root(ui);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        theme::colors::PAGE.to_normalized_gamma_f32()
    }
}

fn default_profile(kind: DeckDeviceKind, sounds: &[Sound], sound_ids: &[SoundId]) -> DeckProfile {
    let key_count = kind.key_count();
    let sounds_page_id = Uuid::new_v4();
    let mut main_keys = BTreeMap::new();
    main_keys.insert(0, deck_key("Stop All", "B4433F", DeckAction::StopAll));
    main_keys.insert(1, deck_key("Pause", "B07A2E", DeckAction::TogglePause));
    main_keys.insert(2, deck_key("Mic Mute", "6E4FA8", DeckAction::ToggleMicMute));
    if key_count > 3 {
        main_keys.insert(
            3,
            deck_key(
                "Mic Only",
                "3D6FB8",
                DeckAction::SetRouting(RoutingTarget::MicOnly),
            ),
        );
    }
    if key_count > 4 {
        main_keys.insert(
            4,
            deck_key(
                "Vol -3",
                "2A8A92",
                DeckAction::AdjustVolume { delta_db: -3.0 },
            ),
        );
    }
    if key_count > 5 {
        main_keys.insert(
            5,
            deck_key(
                "Sounds",
                "465266",
                DeckAction::OpenFolder {
                    folder_id: sounds_page_id,
                },
            ),
        );
    }
    let max_sounds = sounds.len().min(sound_ids.len());
    for sound_index in 0..max_sounds {
        let key_index = 6 + sound_index;
        if key_index >= key_count {
            break;
        }
        main_keys.insert(
            key_index,
            sound_deck_key(sound_index, &sounds[sound_index], sound_ids[sound_index]),
        );
    }

    let mut sound_keys = BTreeMap::new();
    for sound_index in 0..max_sounds {
        if sound_index >= key_count.saturating_sub(1) {
            break;
        }
        sound_keys.insert(
            sound_index,
            sound_deck_key(sound_index, &sounds[sound_index], sound_ids[sound_index]),
        );
    }
    if key_count > 0 {
        sound_keys.insert(
            key_count - 1,
            deck_key("Back", "465266", DeckAction::NavigateBack),
        );
    }

    DeckProfile {
        id: Uuid::new_v4(),
        name: "Virtual Deck".into(),
        device_kind: kind,
        pages: vec![
            DeckPage {
                id: Uuid::new_v4(),
                name: "Main".into(),
                keys: main_keys, dials: Default::default()
            },
            DeckPage {
                id: sounds_page_id,
                name: "Sounds".into(),
                keys: sound_keys, dials: Default::default()
            },
        ],
    }
}

fn empty_deck_profile(kind: DeckDeviceKind, name: &str) -> DeckProfile {
    DeckProfile {
        id: Uuid::new_v4(),
        name: name.to_string(),
        device_kind: kind,
        pages: vec![DeckPage {
            id: Uuid::new_v4(),
            name: "Main".into(),
            keys: BTreeMap::new(), dials: Default::default()
        }],
    }
}

fn deck_key(label: &str, background_hex: &str, action: DeckAction) -> DeckKey {
    DeckKey {
        visual: KeyVisual {
            label: label.to_string(),
            background_hex: Some(background_hex.to_string()),
            ..Default::default()
        },
        action,
    }
}

fn sound_deck_key(sound_index: usize, sound: &Sound, sound_id: SoundId) -> DeckKey {
    let background_hex = sound
        .color
        .map(hex_string)
        .unwrap_or_else(|| default_sound_color_hex(sound_index).to_string());
    deck_key(
        &truncate_label(&sound.title, 14),
        &background_hex,
        DeckAction::PlaySound {
            sound_id,
            routing: None,
        },
    )
}

fn key_color(key: &DeckKey) -> Color32 {
    if let Some(color) = key
        .visual
        .background_hex
        .as_deref()
        .and_then(parse_hex_color)
    {
        return color;
    }
    match &key.action {
        DeckAction::PlaySound { .. } => Color32::from_rgb(40, 116, 92),
        DeckAction::StopAll => Color32::from_rgb(168, 58, 56),
        DeckAction::TogglePause => Color32::from_rgb(172, 120, 44),
        DeckAction::ToggleMicMute => Color32::from_rgb(108, 78, 162),
        DeckAction::SetRouting(_) => Color32::from_rgb(48, 100, 168),
        DeckAction::AdjustVolume { .. } => Color32::from_rgb(38, 128, 138),
        DeckAction::SwitchPage { .. }
        | DeckAction::OpenFolder { .. }
        | DeckAction::NavigateBack => Color32::from_rgb(66, 76, 94),
        _ => Color32::from_rgb(76, 84, 98),
    }
}

fn lighten(color: Color32, amount: f32) -> Color32 {
    let blend = |channel: u8| -> u8 {
        (f32::from(channel) + (255.0 - f32::from(channel)) * amount.clamp(0.0, 1.0)).round() as u8
    };
    Color32::from_rgb(blend(color.r()), blend(color.g()), blend(color.b()))
}

fn parse_hex_color(raw: &str) -> Option<Color32> {
    let hex = normalize_hex(raw)?;
    let value = u32::from_str_radix(&hex, 16).ok()?;
    Some(Color32::from_rgb(
        ((value >> 16) & 0xFF) as u8,
        ((value >> 8) & 0xFF) as u8,
        (value & 0xFF) as u8,
    ))
}

fn normalize_hex(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('#');
    if trimmed.len() != 6 || !trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(trimmed.to_ascii_uppercase())
}

fn hex_string(value: u32) -> String {
    format!("{:06X}", value & 0xFF_FFFF)
}

fn default_sound_color_hex(index: usize) -> &'static str {
    SOUND_COLOR_PALETTE[index % SOUND_COLOR_PALETTE.len()]
}

fn format_hotkey(hotkey: &Hotkey) -> String {
    if hotkey.num_code >= 0 {
        return format!("Num {}", hotkey.num_code);
    }
    if hotkey.key == 0 {
        return "—".into();
    }
    if hotkey.key_modifiers == 0 {
        format!("Key {}", hotkey.key)
    } else {
        format!("Mod{} + {}", hotkey.key_modifiers, hotkey.key)
    }
}

fn truncate_label(label: &str, max_chars: usize) -> String {
    let label = label.trim();
    if label.chars().count() <= max_chars {
        return label.to_string();
    }
    let mut out: String = label.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn wrap_label(label: &str, max_chars: usize) -> Vec<String> {
    let max_chars = max_chars.max(1);
    let mut tokens: Vec<String> = Vec::new();
    for word in label.split_whitespace() {
        let chars: Vec<char> = word.chars().collect();
        if chars.len() <= max_chars {
            tokens.push(word.to_string());
        } else {
            for chunk in chars.chunks(max_chars) {
                tokens.push(chunk.iter().collect());
            }
        }
    }
    let mut lines: Vec<String> = Vec::new();
    for token in tokens {
        match lines.last_mut() {
            Some(line) if line.chars().count() + 1 + token.chars().count() <= max_chars => {
                line.push(' ');
                line.push_str(&token);
            }
            _ => lines.push(token),
        }
    }
    if lines.len() > 2 {
        lines.truncate(2);
        if let Some(second) = lines.last_mut() {
            let mut chars: Vec<char> = second.chars().collect();
            if chars.len() >= max_chars {
                chars.pop();
            }
            chars.push('…');
            *second = chars.into_iter().collect();
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL_FEATURED: &[u8] = include_bytes!("../../../tests/fixtures/full-featured.spl");

    fn loaded_app() -> DeckPadApp {
        let mut app = DeckPadApp::new_headless();
        app.import_spl_bytes(FULL_FEATURED).expect("fixture parses");
        app.reset_deck_profile();
        app.selected_sound = Some(0);
        app
    }

    fn missing_endpoint() -> String {
        #[cfg(windows)]
        {
            format!(r"\\.\pipe\deckpad_gui_app_missing_{}", Uuid::new_v4())
        }
        #[cfg(unix)]
        {
            std::env::temp_dir()
                .join(format!("deckpad-gui-app-missing-{}.sock", Uuid::new_v4()))
                .to_string_lossy()
                .into_owned()
        }
        #[cfg(not(any(windows, unix)))]
        {
            String::from("unsupported")
        }
    }

    #[test]
    fn imports_full_featured_fixture_and_roundtrips_spl() {
        let mut app = DeckPadApp::new_headless();
        app.import_spl_bytes(FULL_FEATURED).unwrap();
        assert_eq!(app.list.sounds.len(), 3);
        assert_eq!(
            app.list
                .categories
                .iter()
                .filter(|category| category.kind == CategoryType::Normal)
                .count(),
            2
        );
        assert_eq!(app.filtered_sound_indices(), vec![0, 1, 2]);
        let expected = include_str!("../../../tests/fixtures/full-featured.spl").replace("\r\n", "\n");
        assert_eq!(app.export_spl_string(), expected);
        assert_eq!(app.export_spl_bytes(), expected.as_bytes());

        let err = app.import_spl_bytes(b"<Stats/>").unwrap_err();
        assert!(err.contains("Soundlist"));
        assert_eq!(
            app.list.sounds.len(),
            3,
            "failed import must not clobber state"
        );
    }

    #[test]
    fn load_demo_fixture_populates_sounds_and_default_deck() {
        let mut app = DeckPadApp::new_headless();
        app.load_demo_fixture().expect("demo fixture loads");
        assert_eq!(app.list.sounds.len(), 3);
        assert_eq!(app.selected_sound, Some(0));
        assert_eq!(app.page_count(), 2);
        assert_eq!(app.current_page_index(), 0);
        assert_eq!(app.deck_model, DeckModel::Mk2);
        assert_eq!(app.deck_model.key_count(), 15);
        assert!(!app.editor_open, "loading the demo keeps the drawer closed");
        assert_eq!(app.active_tab, ViewTab::Soundboard);
        // Key 6 on Main is bound to the first sound.
        assert!(matches!(
            app.deck.resolve_key_action(VIRTUAL_DECK_ID, 6),
            Some(DeckAction::PlaySound { .. })
        ));
    }

    #[test]
    fn load_saved_library_preserves_ids_categories_hotkeys_and_edits() {
        use deckpad_core::sound::{Category, CategoryId, SoundEntry};

        let dir =
            std::env::temp_dir().join(format!("deckpad-gui-saved-library-{}", Uuid::new_v4()));
        let path = dir.join("library.json");
        let intros_id = CategoryId::new();
        let fx_id = CategoryId::new();
        let first_id = SoundId::new();
        let second_id = SoundId::new();
        let edit = SoundEdit {
            gain_db: -4.5,
            normalize_target_db: Some(-14.0),
            trim_start_ms: Some(120),
            trim_end_ms: Some(900),
            fade_in_ms: 25,
            fade_out_ms: 40,
        };
        let saved = SoundLibrary {
            categories: vec![
                Category {
                    id: intros_id,
                    name: "Intros".into(),
                    parent_id: None,
                },
                Category {
                    id: fx_id,
                    name: "FX".into(),
                    parent_id: None,
                },
            ],
            sounds: vec![
                SoundEntry {
                    id: first_id,
                    index: 1,
                    title: "Air Horn".into(),
                    path: PathBuf::from(r"C:\clips\airhorn.wav"),
                    duration_ms: Some(2_000),
                    hotkey: Some("Ctrl+A".into()),
                    category_id: Some(intros_id),
                    edit: edit.clone(),
                },
                SoundEntry {
                    id: second_id,
                    index: 2,
                    title: "Ding".into(),
                    path: PathBuf::from(r"C:\clips\ding.wav"),
                    duration_ms: Some(1_000),
                    hotkey: Some("Num5".into()),
                    category_id: Some(fx_id),
                    edit: SoundEdit::default(),
                },
            ],
        };
        saved.save_json(&path).expect("save library json");

        let mut app = DeckPadApp::new_headless();
        assert!(app.load_saved_library(&path));

        assert_eq!(app.sound_ids, vec![first_id, second_id]);
        assert_eq!(app.edits, vec![edit, SoundEdit::default()]);
        assert_eq!(app.selected_sound, Some(0));
        assert_eq!(app.list.sounds.len(), 2);
        assert_eq!(app.list.sounds[0].title, "Air Horn");
        assert_eq!(app.list.sounds[1].title, "Ding");
        let normal_categories: Vec<(&str, Vec<usize>)> = app
            .list
            .categories
            .iter()
            .filter(|category| category.kind == CategoryType::Normal)
            .map(|category| (category.name.as_str(), category.sounds.clone()))
            .collect();
        assert_eq!(
            normal_categories,
            vec![("Intros", vec![0]), ("FX", vec![1])]
        );
        assert_eq!(
            app.library_snapshot(),
            saved,
            "snapshot must keep saved IDs, categories, hotkeys and edits"
        );
        assert!(!app.load_saved_library(&dir.join("missing.json")));
        assert_eq!(app.sound_ids, vec![first_id, second_id]);

        std::fs::remove_dir_all(&dir).expect("clean temp dir");
    }

    #[test]
    fn search_and_category_filter_sounds() {
        let mut app = loaded_app();
        app.search = "beta".into();
        assert_eq!(app.filtered_sound_indices(), vec![1]);

        app.search = "DECKPAD".into();
        assert_eq!(
            app.filtered_sound_indices(),
            vec![0, 1, 2],
            "matches artist as well as fixture URL"
        );

        app.search = "alpha".into();
        assert_eq!(app.filtered_sound_indices(), vec![0]);

        app.search = "intro".into();
        assert_eq!(app.filtered_sound_indices(), vec![0], "matches custom tag");

        app.search.clear();
        let effects = app
            .list
            .categories
            .iter()
            .position(|category| category.name == "Effects")
            .expect("Effects category");
        app.select_category(Some(effects));
        assert_eq!(app.filtered_sound_indices(), vec![1]);

        app.search = "alpha".into();
        assert!(app.filtered_sound_indices().is_empty());

        app.search.clear();
        app.select_category(None);
        assert_eq!(app.filtered_sound_indices(), vec![0, 1, 2]);
        app.select_category(Some(999));
        assert_eq!(
            app.selected_category, None,
            "out-of-range category falls back to all"
        );
    }

    #[test]
    fn add_category_and_add_sound_update_library() {
        let mut app = loaded_app();
        assert!(app.add_category("  Memes  "));
        assert!(!app.add_category("Memes"));
        assert!(!app.add_category("   "));
        let memes = app
            .list
            .categories
            .iter()
            .position(|category| category.name == "Memes")
            .expect("new category");
        app.select_category(Some(memes));
        assert!(app.filtered_sound_indices().is_empty());

        let index = app.add_sound_from_path(Path::new(r"C:\clips\airhorn.wav"));
        assert_eq!(index, 3);
        assert_eq!(app.list.sounds[index].title, "airhorn");
        assert_eq!(app.selected_sound, Some(index));
        assert_eq!(app.sound_ids.len(), 4);
        assert_eq!(app.edits.len(), 4);

        let reparsed = SoundList::parse_spl(app.export_spl_bytes().as_slice()).unwrap();
        assert_eq!(reparsed.sounds.len(), 4);
        assert_eq!(reparsed.sounds[3].title, "airhorn");
        assert!(
            reparsed
                .categories
                .iter()
                .any(|category| category.name == "Memes")
        );
    }

    #[test]
    fn library_snapshot_keeps_gui_sound_ids_edits_and_categories() {
        let mut app = loaded_app();
        app.edits[1].gain_db = -6.0;
        app.edits[1].trim_start_ms = Some(250);
        let library = app.library_snapshot();
        let ids: Vec<SoundId> = library.sounds.iter().map(|entry| entry.id).collect();
        assert_eq!(ids, app.sound_ids);
        assert_eq!(library.sounds[0].index, 1);
        assert_eq!(library.sounds[0].duration_ms, Some(5_000));
        assert_eq!(library.sounds[0].hotkey.as_deref(), Some("Ctrl+A"));
        assert_eq!(library.sounds[1].hotkey.as_deref(), Some("Num12"));
        assert_eq!(library.sounds[1].edit, app.edits[1]);
        assert_eq!(library.categories.len(), 2);
        let my_sounds = library
            .categories
            .iter()
            .find(|category| category.name == "My Sounds")
            .expect("My Sounds category");
        let effects = library
            .categories
            .iter()
            .find(|category| category.name == "Effects")
            .expect("Effects category");
        assert_eq!(library.sounds[0].category_id, Some(my_sounds.id));
        assert_eq!(library.sounds[1].category_id, Some(effects.id));
        assert_eq!(library.sounds[2].category_id, Some(my_sounds.id));
    }

    #[test]
    fn virtual_deck_keys_trigger_bound_actions() {
        let mut app = loaded_app();
        assert_eq!(app.deck_model.key_count(), 15);

        // Key 6 plays the first sound in the fixture.
        app.press_deck_key(6);
        assert_eq!(app.active_sound_count(), 1);
        assert_eq!(app.last_pressed.map(|(index, _)| index), Some(6));
        assert_eq!(app.selected_key_index(), Some(6));

        // Key 1 toggles pause on and off.
        app.press_deck_key(1);
        assert!(app.is_paused);
        app.press_deck_key(1);
        assert!(!app.is_paused);

        // Key 2 toggles mic mute.
        app.press_deck_key(2);
        assert!(app.mic_muted);

        // Key 3 switches routing to mic only.
        app.press_deck_key(3);
        assert_eq!(app.routing, RoutingTarget::MicOnly);

        // Key 4 lowers master volume by 3 dB.
        app.press_deck_key(4);
        assert!((app.master_volume_db + 3.0).abs() < f32::EPSILON);

        // Key 0 stops all playback.
        app.press_deck_key(0);
        assert_eq!(app.active_sound_count(), 0);

        // Key 5 opens the Sounds page; the last key navigates back to Main.
        app.press_deck_key(5);
        assert_eq!(app.current_page_index(), 1);
        assert_eq!(app.selected_key_index(), None);
        app.press_deck_key(app.deck_model.key_count() - 1);
        assert_eq!(app.current_page_index(), 0);

        // Unbound key press is a no-op that still selects the key.
        app.press_deck_key(14);
        assert_eq!(app.selected_key_index(), Some(14));
        assert_eq!(app.active_sound_count(), 0);
    }

    #[test]
    fn transport_and_routing_state_updates() {
        let mut app = loaded_app();
        assert_eq!(app.routing, RoutingTarget::MicAndSpeakers);
        app.set_routing(RoutingTarget::SpeakersOnly);
        assert_eq!(app.routing, RoutingTarget::SpeakersOnly);

        app.set_master_volume_db(12.0);
        assert_eq!(app.master_volume_db, MAX_MASTER_DB);
        app.set_master_volume_db(-99.0);
        assert_eq!(app.master_volume_db, MIN_MASTER_DB);
        app.set_master_volume_db(-6.0);
        assert!((app.master_volume_percent() - 50.118_72).abs() < 0.01);
        app.set_master_volume_db(0.0);
        assert!((app.master_volume_percent() - 100.0).abs() < 0.001);

        app.set_mic_muted(true);
        assert!(app.mic_muted);
        app.toggle_mic_mute();
        assert!(!app.mic_muted);

        app.play_selected();
        assert_eq!(app.active_sound_count(), 1);
        let now = Instant::now();
        let (left, right) = app.meter_levels(now + Duration::from_millis(120));
        assert!(left > 0.0 && right > 0.0);
        assert!((0.0..=1.0).contains(&left) && (0.0..=1.0).contains(&right));

        app.toggle_pause();
        assert!(app.is_paused);
        assert_eq!(app.meter_levels(now), (0.0, 0.0));
        app.toggle_pause();
        assert!(!app.is_paused);

        app.stop_all();
        assert_eq!(app.active_sound_count(), 0);
        assert_eq!(app.meter_levels(now), (0.0, 0.0));
        assert!(!app.is_paused);
    }

    #[test]
    fn playback_modes_control_polyphony_and_queue() {
        let mut app = loaded_app();

        app.playback_mode = PlaybackMode::Overlap;
        app.play_sound(0);
        app.play_sound(1);
        assert_eq!(app.active_sound_count(), 2);
        app.stop_all();

        app.playback_mode = PlaybackMode::StopPrevious;
        app.play_sound(0);
        app.play_sound(2);
        assert_eq!(app.active_sound_count(), 1);

        app.stop_all();
        app.playback_mode = PlaybackMode::Loop;
        app.play_sound(1);
        assert_eq!(app.active_sound_count(), 1);
        app.tick(Instant::now() + Duration::from_secs(600));
        assert_eq!(app.active_sound_count(), 1, "looping sound never finishes");
        app.stop_all();

        app.playback_mode = PlaybackMode::Queue;
        app.play_sound(0);
        app.play_sound(1);
        assert_eq!(app.active_sound_count(), 1);
        assert_eq!(app.queued_sound_count(), 1);
        app.tick(Instant::now() + Duration::from_secs(6));
        assert_eq!(app.active_sound_count(), 1);
        assert_eq!(app.queued_sound_count(), 0);
        app.stop_all();
        assert_eq!(app.active_sound_count(), 0);
        assert_eq!(app.queued_sound_count(), 0);
    }

    #[test]
    fn deck_model_switching_preserves_and_validates_bindings() {
        let mut app = loaded_app();
        assert_eq!(app.deck_model.grid_size(), (3, 5));
        assert_eq!(app.deck_model.key_count(), 15);

        app.set_deck_model(DeckModel::Mini);
        assert_eq!(app.deck_model.grid_size(), (2, 3));
        assert_eq!(app.deck_model.key_count(), 6);
        assert_eq!(app.current_page_index(), 0);

        assert!(app.bind_sound_to_key(5, Some(1)));
        assert_eq!(app.selected_key_index(), Some(5));
        assert!(!app.bind_sound_to_key(6, Some(1)), "Mini has only 6 keys");
        app.press_deck_key(5);
        assert_eq!(app.active_sound_count(), 1);

        app.set_deck_model(DeckModel::Xl);
        assert_eq!(app.deck_model.key_count(), 32);
        assert!(app.selected_key_for_page(5).is_some());

        app.set_deck_model(DeckModel::Plus);
        assert_eq!(app.deck_model.grid_size(), (2, 4));
        assert_eq!(app.deck_model.key_count(), 8);
        app.set_deck_model(DeckModel::Neo);
        assert_eq!(app.deck_model.grid_size(), (2, 4));
        assert_eq!(app.deck_model.key_count(), 8);
    }

    #[test]
    fn key_inspector_edits_label_color_and_action() {
        let mut app = loaded_app();
        app.press_deck_key(0);
        assert_eq!(app.selected_key_index(), Some(0));

        assert!(app.set_key_label(0, "Halt"));
        assert!(app.set_key_color(0, "#ff00aa"));
        let binding = app.selected_key_binding().expect("selected key").1;
        assert_eq!(binding.visual.label, "Halt");
        assert_eq!(binding.visual.background_hex.as_deref(), Some("FF00AA"));

        assert!(app.set_key_action(0, DeckAction::ToggleMicMute));
        assert_eq!(
            app.selected_key_binding().unwrap().1.action,
            DeckAction::ToggleMicMute
        );

        assert!(app.bind_sound_to_key(0, Some(2)));
        match &app.selected_key_binding().unwrap().1.action {
            DeckAction::PlaySound { sound_id, .. } => {
                assert_eq!(*sound_id, app.sound_ids[2]);
            }
            other => panic!("expected PlaySound, got {other:?}"),
        }

        assert!(app.clear_key(0));
        assert!(app.selected_key_binding().is_none());
    }

    #[test]
    fn waveform_peaks_are_deterministic() {
        let app = loaded_app();
        let first = DeckPadApp::waveform_peaks(0, &app.list.sounds[0], WAVEFORM_BARS);
        let again = DeckPadApp::waveform_peaks(0, &app.list.sounds[0], WAVEFORM_BARS);
        assert_eq!(first, again);
        assert_eq!(first.len(), WAVEFORM_BARS);
        assert!(first.iter().all(|peak| (0.04..=1.0).contains(peak)));
        let other = DeckPadApp::waveform_peaks(1, &app.list.sounds[1], WAVEFORM_BARS);
        assert_ne!(first, other);
        assert!(DeckPadApp::waveform_peaks(0, &app.list.sounds[0], 0).is_empty());
        assert_eq!(app.selected_waveform_peaks().len(), WAVEFORM_BARS);
    }

    fn temp_wav(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("deckpad-gui-{}-{name}.wav", std::process::id()))
    }

    fn write_pcm16_wav(path: &Path, samples: &[f32], sample_rate: u32, channels: u16) {
        let data_len = (samples.len() * 2) as u32;
        let mut bytes = Vec::with_capacity(44 + data_len as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * u32::from(channels) * 2).to_le_bytes());
        bytes.extend_from_slice(&(channels * 2).to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for &sample in samples {
            let value = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        std::fs::write(path, bytes).unwrap();
    }

    fn sine_wave(freq_hz: f64, amplitude: f64, sample_rate: u32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| {
                (amplitude
                    * (2.0 * std::f64::consts::PI * freq_hz * i as f64 / f64::from(sample_rate))
                        .sin()) as f32
            })
            .collect()
    }

    #[test]
    fn decodes_real_wav_waveform_lufs_duration_and_caches() {
        let path = temp_wav("clip");
        write_pcm16_wav(&path, &sine_wave(1000.0, 0.5, 48_000, 48_000), 48_000, 1);

        let mut app = loaded_app();
        let index = app.add_sound_from_path(&path);
        app.selected_sound = Some(index);
        assert_eq!(app.selected_duration_ms(), 1000);

        let peaks = app.selected_waveform_peaks();
        assert_eq!(peaks.len(), WAVEFORM_BARS);
        let procedural = DeckPadApp::waveform_peaks(index, &app.list.sounds[index], WAVEFORM_BARS);
        assert_ne!(peaks, procedural);
        assert!(
            peaks.iter().all(|&peak| peak > 0.9),
            "steady sine peaks: {peaks:?}"
        );

        let (lufs, soundpad_db) = app.selected_loudness().expect("real clip loudness");
        assert!((lufs - (-9.03)).abs() < 0.3, "lufs = {lufs}");
        assert!((soundpad_db - (lufs + 112.0)).abs() < 1e-9);
        assert!(
            (soundpad_db - 102.97).abs() < 0.3,
            "soundpad_db = {soundpad_db}"
        );
        assert_eq!(app.clip_cache.borrow().len(), 1);

        // Cache hit: decoded data stays available after the source file disappears.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(app.selected_waveform_peaks(), peaks);
        let (cached_lufs, cached_db) = app.selected_loudness().expect("cached loudness");
        assert_eq!(cached_lufs, lufs);
        assert_eq!(cached_db, soundpad_db);
        assert_eq!(app.selected_duration_ms(), 1000);
        assert_eq!(app.clip_cache.borrow().len(), 1);
    }

    #[test]
    fn standalone_meter_uses_decoded_waveform_amplitude() {
        let path = temp_wav("meter");
        let mut samples = vec![0.0f32; 24_000];
        samples.extend(sine_wave(1000.0, 0.5, 48_000, 24_000));
        write_pcm16_wav(&path, &samples, 48_000, 1);

        let mut app = loaded_app();
        let index = app.add_sound_from_path(&path);
        app.set_master_volume_db(0.0);
        let before = Instant::now();
        app.play_sound(index);

        let (left, right) = app.meter_levels(before + Duration::from_millis(100));
        assert!(
            left < 0.02 && right < 0.02,
            "silent intro meter = ({left}, {right})"
        );
        let (left, right) = app.meter_levels(before + Duration::from_millis(900));
        assert!((left - 0.5).abs() < 0.05, "tone meter left = {left}");
        assert!((right - 0.5).abs() < 0.05, "tone meter right = {right}");

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn daemon_status_sync_updates_top_bar_state() {
        let mut app = loaded_app();
        assert!(
            !app.poll_daemon_status(Instant::now()),
            "standalone never polls"
        );

        let status = DaemonStatus {
            backend_name: "cpal-wasapi".into(),
            active_sounds: 3,
            is_paused: true,
            mic_muted: true,
            master_volume_db: -7.5,
            connected_decks: vec!["virtual-deck".into()],
            audio_stream_active: true,
            audio_error: None,
        };
        app.apply_daemon_status(&status);
        assert_eq!(app.backend_name, "cpal-wasapi");
        assert_eq!(app.daemon_active_sounds, 3);
        assert!(app.is_paused);
        assert!(app.paused_at.is_some());
        assert!(app.mic_muted);
        assert!((app.master_volume_db + 7.5).abs() < f32::EPSILON);
        assert!(app.audio_stream_active);
        assert_eq!(app.audio_error, None);

        app.apply_daemon_status(&DaemonStatus {
            backend_name: "stub".into(),
            active_sounds: 0,
            is_paused: false,
            mic_muted: false,
            master_volume_db: 99.0,
            connected_decks: vec![],
            audio_stream_active: false,
            audio_error: Some("output device unavailable".into()),
        });
        assert_eq!(app.backend_name, "stub");
        assert_eq!(app.daemon_active_sounds, 0);
        assert!(!app.is_paused);
        assert!(app.paused_at.is_none());
        assert!(!app.mic_muted);
        assert_eq!(app.master_volume_db, MAX_MASTER_DB);
        assert!(!app.audio_stream_active);
        assert_eq!(
            app.audio_error.as_deref(),
            Some("output device unavailable")
        );
    }

    #[test]
    fn standalone_fallback_keeps_local_state_working() {
        let mut app = DeckPadApp::with_ipc(IpcClient::new(missing_endpoint()));
        assert!(!app.ipc.is_connected());
        assert!(!app.reconnect_daemon());
        assert!(!app.ipc.is_connected());
        assert!(app.notice.contains("Engine not running"));

        app.import_spl_bytes(FULL_FEATURED).unwrap();
        app.reset_deck_profile();
        app.play_sound(0);
        assert_eq!(app.active_sound_count(), 1);
        app.stop_all();
        assert_eq!(app.active_sound_count(), 0);
    }

    #[test]
    fn clip_editor_drawer_is_closed_by_default_and_opens_only_on_edit() {
        let fresh = DeckPadApp::new_headless();
        assert!(!fresh.editor_open, "drawer starts closed");

        let mut app = loaded_app();
        assert!(!app.editor_open, "loading the library keeps the drawer closed");
        app.play_sound(0);
        assert!(!app.editor_open, "playing a sound must not open the editor");
        app.selected_sound = Some(1);
        assert!(!app.editor_open, "selecting a row must not open the editor");

        app.open_clip_editor(1);
        assert!(app.editor_open, "Edit opens the drawer");
        assert_eq!(app.selected_sound, Some(1));

        app.close_clip_editor();
        assert!(!app.editor_open, "Close hides the drawer");

        app.open_clip_editor(999);
        assert!(!app.editor_open, "out-of-range edit is ignored");
    }

    #[test]
    fn tabs_default_to_soundboard_and_switch_exclusively() {
        let mut app = DeckPadApp::new_headless();
        assert_eq!(app.active_tab, ViewTab::Soundboard);
        app.select_tab(ViewTab::StreamDeck);
        assert_eq!(app.active_tab, ViewTab::StreamDeck);
        app.select_tab(ViewTab::Settings);
        assert_eq!(app.active_tab, ViewTab::Settings);
        assert!(app.audio_devices_loaded, "Settings lazily loads audio devices");
        app.select_tab(ViewTab::Soundboard);
        assert_eq!(app.active_tab, ViewTab::Soundboard);
    }

    #[test]
    fn standalone_settings_lists_real_audio_devices_from_cpal() {
        let mut app = DeckPadApp::new_headless();
        assert!(!app.ipc.is_connected());
        let expected = deckpad_audio::CpalBackend::new().list_devices();
        let refreshed = app.refresh_audio_devices();
        assert!(app.audio_devices_loaded);
        match expected {
            Ok(local_devices) => {
                assert!(refreshed);
                assert_eq!(app.audio_devices_error, None);
                assert_eq!(app.audio_devices.len(), local_devices.len());
                for local in &local_devices {
                    let is_input = matches!(
                        local.kind,
                        deckpad_audio::DeviceKind::Input | deckpad_audio::DeviceKind::VirtualMic
                    );
                    let is_output = matches!(local.kind, deckpad_audio::DeviceKind::Output);
                    let found = app
                        .audio_devices
                        .iter()
                        .find(|device| device.id == local.id)
                        .unwrap_or_else(|| panic!("missing CPAL device {}", local.id));
                    assert_eq!(found.name, local.name);
                    assert_eq!(found.is_input, is_input);
                    assert_eq!(found.is_output, is_output);
                }
                assert!(app.audio_devices_summary().contains("CPAL"), "{}", app.audio_devices_summary());
            }
            Err(err) => {
                assert!(!refreshed);
                assert_eq!(app.audio_devices_error.as_deref(), Some(err.to_string().as_str()));
                assert!(app.audio_devices.is_empty());
            }
        }
    }

    #[test]
    fn settings_device_apply_is_truthful_in_standalone() {
        let mut app = DeckPadApp::new_headless();
        app.config.audio.input_device = Some("mic-1".into());
        app.config.audio.output_device = Some("spk-1".into());
        assert!(!app.apply_audio_devices());
        assert!(app.settings_status.contains("Engine not running"));
        assert!(app.notice.contains("Engine not running"));
    }

    #[test]
    fn settings_normalization_target_maps_soundpad_db_and_lufs() {
        let mut app = DeckPadApp::new_headless();
        assert_eq!(app.config.audio.auto_normalize_db, Some(-14.0));
        assert!((app.normalize_soundpad_db_value() - 98.0).abs() < 1e-4);
        assert!(app.normalization_readout().unwrap().contains("LUFS"));
        assert!(app.normalization_readout().unwrap().contains("Soundpad"));

        app.set_normalize_soundpad_db(83.0);
        assert!((app.normalize_lufs_value() - (-29.0)).abs() < 1e-4);
        assert_eq!(app.config.audio.auto_normalize_db, Some(-29.0));

        app.set_normalize_lufs(-23.0);
        assert!((app.normalize_soundpad_db_value() - 89.0).abs() < 1e-4);

        app.set_normalize_soundpad_db(999.0);
        assert_eq!(app.normalize_soundpad_db_value(), 109.0);
        app.set_normalize_soundpad_db(-999.0);
        assert_eq!(app.normalize_soundpad_db_value(), 59.0);

        app.set_normalize_enabled(false);
        assert!(app.config.audio.auto_normalize_db.is_none());
        assert!(app.normalization_readout().is_none());
        app.set_normalize_enabled(true);
        assert_eq!(app.config.audio.auto_normalize_db, Some(-14.0));
    }

    #[test]
    fn settings_save_writes_config_file_in_standalone() {
        let dir = std::env::temp_dir().join(format!("deckpad-gui-config-{}", Uuid::new_v4()));
        let path = dir.join("config.toml");
        let mut app = DeckPadApp::new_headless();
        app.config_path_override = Some(path.clone());
        app.ptt_key_input = " F13 ".into();
        app.config.hotkeys.global_hotkeys_enabled = false;
        app.config.compatibility.soundpad_remote_control_enabled = false;
        app.config.audio.input_device = Some("mic-1".into());
        app.config.audio.output_device = Some("spk-1".into());
        app.set_normalize_soundpad_db(83.0);

        assert!(app.save_settings());
        assert!(path.is_file());
        assert!(app.settings_status.contains("Saved settings"));

        let saved = AppConfig::load_from_file(&path).expect("saved config parses");
        assert_eq!(saved.hotkeys.ptt_key.as_deref(), Some("F13"));
        assert!(!saved.hotkeys.global_hotkeys_enabled);
        assert!(!saved.compatibility.soundpad_remote_control_enabled);
        assert_eq!(saved.audio.input_device.as_deref(), Some("mic-1"));
        assert_eq!(saved.audio.output_device.as_deref(), Some("spk-1"));
        assert_eq!(saved.audio.auto_normalize_db, Some(-29.0));

        let mut reloaded = DeckPadApp::new_headless();
        reloaded.config_path_override = Some(path.clone());
        assert!(reloaded.load_local_config());
        assert_eq!(reloaded.ptt_key_input, "F13");
        assert_eq!(reloaded.config.audio.input_device.as_deref(), Some("mic-1"));
        assert_eq!(reloaded.config.audio.auto_normalize_db, Some(-29.0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    fn sample_xl_deck() -> PhysicalDeckInfo {
        PhysicalDeckInfo {
            id: "deck-xl".into(),
            name: "Stream Deck XL".into(),
            kind: DeckDeviceKind::ElgatoXl,
            serial: Some("XL123".into()),
            rows: 4,
            cols: 8,
            brightness: 65,
            active_page: 0,
        }
    }

    #[test]
    fn physical_decks_state_and_elgato_conflict_banner() {
        let mut app = loaded_app();
        assert!(app.is_virtual_deck_selected());
        assert_eq!(app.selected_deck_grid(), (3, 5));
        assert!(app.elgato_conflict_message().is_none());

        app.apply_physical_decks(vec![sample_xl_deck()], true);
        assert_eq!(app.physical_decks.len(), 1);
        assert!(app.physical_decks_loaded);
        assert!(app.elgato_software_running);
        let message = app.elgato_conflict_message().expect("conflict banner message");
        assert!(message.contains("Elgato Stream Deck software"));
        assert!(message.contains("competing for the USB display"));
        assert!(app.is_virtual_deck_selected(), "virtual fallback stays selected");

        app.select_physical_deck(Some("deck-xl"));
        assert!(!app.is_virtual_deck_selected());
        assert_eq!(app.selected_deck_grid(), (4, 8));
        assert_eq!(app.selected_deck_key_count(), 32);
        assert_eq!(app.deck_brightness, 65);

        app.press_selected_deck_key(5);
        assert_eq!(app.selected_key_index(), Some(5));
        assert!(app.notice.contains("Engine not running"), "{}", app.notice);

        app.inspector_sound = Some(0);
        assert!(!app.save_and_upload_selected_key());
        assert!(app.notice.contains("Engine not running"), "{}", app.notice);
        assert!(app.physical_key_binding(5).is_none());

        app.apply_physical_decks(Vec::new(), false);
        assert!(app.elgato_conflict_message().is_none());
        assert!(app.is_virtual_deck_selected(), "missing deck falls back to virtual");
        assert_eq!(app.selected_deck_grid(), (3, 5));
    }

    #[test]
    fn apply_physical_decks_syncs_active_page_and_clears_stale_selection() {
        let mut app = loaded_app();
        app.apply_physical_decks(vec![sample_xl_deck()], false);
        app.select_physical_deck(Some("deck-xl"));
        app.physical_profiles
            .get_mut("deck-xl")
            .unwrap()
            .pages
            .push(DeckPage {
                id: Uuid::new_v4(),
                name: "Folder A".into(),
                keys: BTreeMap::new(), dials: Default::default()
            });
        assert_eq!(app.current_page_index(), 0);
        app.selected_key = Some(3);
        app.inspector_synced = Some(("physical:deck-xl:0".into(), 3));

        let mut shifted = sample_xl_deck();
        shifted.active_page = 1;
        app.apply_physical_decks(vec![shifted], false);

        assert_eq!(app.physical_pages.get("deck-xl"), Some(&1));
        assert_eq!(app.current_page_index(), 1);
        assert_eq!(app.selected_key, None);
        assert_eq!(app.inspector_synced, None);
    }

    #[test]
    fn poll_daemon_status_syncs_hardware_page_and_preserves_unsaved_drafts() {
        let status = || DaemonStatus {
            backend_name: "test".into(),
            active_sounds: 0,
            is_paused: false,
            mic_muted: false,
            master_volume_db: 0.0,
            connected_decks: vec!["deck-xl".into()],
            audio_stream_active: false,
            audio_error: None,
        };
        let decks_response = |active_page: usize| {
            let mut deck = sample_xl_deck();
            deck.active_page = active_page;
            DaemonResponse::PhysicalDecks {
                decks: vec![deck],
                elgato_software_running: false,
            }
        };
        let mut app = loaded_app();
        app.ipc = IpcClient::connected_mock(vec![
            DaemonResponse::DeckProfile {
                profile: None,
                active_page: 0,
            },
            DaemonResponse::Status(status()),
            decks_response(0),
            DaemonResponse::Status(status()),
            decks_response(1),
        ]);
        app.apply_physical_decks(vec![sample_xl_deck()], false);
        app.selected_physical_deck = Some("deck-xl".into());
        let profile = app.physical_profiles.get_mut("deck-xl").unwrap();
        profile.pages.push(DeckPage {
            id: Uuid::new_v4(),
            name: "Folder A".into(),
            keys: BTreeMap::new(), dials: Default::default()
        });
        profile.pages[0].keys.insert(
            2,
            deck_key("Local Draft", "336699", DeckAction::ToggleMicMute),
        );
        app.selected_key = Some(2);
        app.inspector_label = "unsaved draft".into();
        app.inspector_synced = Some((app.inspector_scope(), 2));

        let now = Instant::now();
        assert!(app.poll_daemon_status(now));
        assert_eq!(app.current_page_index(), 0);
        assert_eq!(app.selected_key, Some(2));
        assert_eq!(app.inspector_label, "unsaved draft");
        assert!(app.inspector_synced.is_some());
        assert!(app.physical_profiles["deck-xl"].pages[0].keys.contains_key(&2));

        let later = now + DAEMON_STATUS_POLL_INTERVAL + Duration::from_millis(1);
        assert!(app.poll_daemon_status(later));
        assert_eq!(app.physical_pages.get("deck-xl"), Some(&1));
        assert_eq!(app.current_page_index(), 1);
        assert_eq!(app.selected_key, None);
        assert_eq!(app.inspector_synced, None);
        assert!(
            app.physical_profiles["deck-xl"].pages[0].keys.contains_key(&2),
            "page change must not reload the local profile"
        );
    }

    #[test]
    fn physical_deck_press_and_clear_key_keep_daemon_page() {
        let mut app = loaded_app();
        app.ipc = IpcClient::connected_mock(vec![
            DaemonResponse::DeckProfile {
                profile: None,
                active_page: 0,
            },
            DaemonResponse::Ok,
            DaemonResponse::DeckProfile {
                profile: None,
                active_page: 1,
            },
            DaemonResponse::Ok,
        ]);
        app.apply_physical_decks(vec![sample_xl_deck()], false);
        app.selected_physical_deck = Some("deck-xl".into());
        let profile = app.physical_profiles.get_mut("deck-xl").unwrap();
        profile.pages.push(DeckPage {
            id: Uuid::new_v4(),
            name: "Folder A".into(),
            keys: BTreeMap::new(), dials: Default::default()
        });
        profile.pages[0]
            .keys
            .insert(4, deck_key("Halt", "B4433F", DeckAction::StopAll));
        profile.pages[1]
            .keys
            .insert(4, deck_key("Mute", "6E4FA8", DeckAction::ToggleMicMute));
        assert_eq!(app.current_page_index(), 0);

        app.press_selected_deck_key(0);
        assert_eq!(app.current_page_index(), 1);
        assert_eq!(app.selected_key, None);

        assert!(app.clear_key(4));
        assert_eq!(app.current_page_index(), 1);
        assert_eq!(app.physical_pages.get("deck-xl"), Some(&1));
        let profile = &app.physical_profiles["deck-xl"];
        assert!(!profile.pages[1].keys.contains_key(&4));
        assert!(profile.pages[0].keys.contains_key(&4), "page 0 key untouched");

        let commands = &app.ipc.sent_commands;
        assert!(commands.iter().any(|command| matches!(
            command,
            DaemonCommand::TriggerDeckKey { deck_id, key_index: 0 } if deck_id == "deck-xl"
        )));
        assert_eq!(
            commands.last(),
            Some(&DaemonCommand::ClearDeckKey {
                deck_id: "deck-xl".into(),
                page_index: 1,
                key_index: 4,
            })
        );
        assert!(
            !commands
                .iter()
                .any(|command| matches!(command, DaemonCommand::SyncDeckProfile { .. })),
            "clearing a key must not resync the whole deck profile"
        );
    }

    #[test]
    fn ui_renders_all_three_tabs_and_clip_editor_headlessly() {
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1360.0, 860.0),
            )),
            ..Default::default()
        };

        fn render_frame(
            ctx: &egui::Context,
            input: &egui::RawInput,
            app: &mut DeckPadApp,
        ) -> usize {
            let mut output = ctx.run_ui(input.clone(), |ui| app.ui_root(ui));
            let shapes = output.shapes.len();
            output.textures_delta.clear();
            shapes
        }

        // Soundboard tab: playing row, closed drawer, then drawer opened via Edit.
        let mut app = loaded_app();
        app.select_tab(ViewTab::Soundboard);
        app.play_sound(0);
        assert_eq!(app.active_sound_count(), 1);
        let closed_shapes = render_frame(&ctx, &input, &mut app);
        assert!(closed_shapes > 0, "soundboard renders");
        assert!(!app.editor_open);
        app.open_clip_editor(0);
        let open_shapes = render_frame(&ctx, &input, &mut app);
        assert!(
            open_shapes > closed_shapes,
            "clip editor drawer adds shapes: closed {closed_shapes}, open {open_shapes}"
        );

        // Real WAV waveform inside the drawer.
        let wav_path = temp_wav("drawer");
        write_pcm16_wav(
            &wav_path,
            &sine_wave(440.0, 0.4, 48_000, 24_000),
            48_000,
            1,
        );
        let wav_index = app.add_sound_from_path(&wav_path);
        app.open_clip_editor(wav_index);
        assert!(app.selected_loudness().is_some());
        assert!(render_frame(&ctx, &input, &mut app) > 0);
        let _ = std::fs::remove_file(&wav_path);
        app.close_clip_editor();

        // Stream Deck tab: virtual fallback and a physical XL deck with conflict banner.
        app.select_tab(ViewTab::StreamDeck);
        assert!(render_frame(&ctx, &input, &mut app) > 0);
        app.apply_physical_decks(vec![sample_xl_deck()], true);
        app.select_physical_deck(Some("deck-xl"));
        app.physical_keys.entry("deck-xl".into()).or_default().insert(
            9,
            PhysicalKeyBinding {
                label: "Airhorn".into(),
                color_hex: "E89B2D".into(),
                sound_index: Some(0),
            },
        );
        app.selected_key = Some(9);
        assert!(render_frame(&ctx, &input, &mut app) > 0);
        let no_banner_shapes = {
            app.elgato_software_running = false;
            render_frame(&ctx, &input, &mut app)
        };
        app.elgato_software_running = true;
        let banner_shapes = render_frame(&ctx, &input, &mut app);
        assert!(
            banner_shapes > no_banner_shapes,
            "Elgato conflict banner renders: without {no_banner_shapes}, with {banner_shapes}"
        );

        // Settings tab with synthetic IPC-like devices and real CPAL refresh.
        app.select_tab(ViewTab::Settings);
        app.audio_devices = vec![
            IpcAudioDevice {
                id: "mic-1".into(),
                name: "Microphone (USB Audio)".into(),
                is_input: true,
                is_output: false,
                is_default: true,
            },
            IpcAudioDevice {
                id: "spk-1".into(),
                name: "Speakers (USB Audio)".into(),
                is_input: false,
                is_output: true,
                is_default: true,
            },
        ];
        app.audio_devices_loaded = true;
        app.audio_devices_error = None;
        app.config.audio.input_device = Some("Microphone (USB Audio)".into());
        app.config.audio.output_device = Some("Speakers (USB Audio)".into());
        app.settings_status = "Settings saved to deckpad-daemon.".into();
        assert!(render_frame(&ctx, &input, &mut app) > 0);
        app.refresh_audio_devices();
        assert!(render_frame(&ctx, &input, &mut app) > 0);

        // Empty library, empty search result, and every virtual deck model on its tab.
        let mut empty = DeckPadApp::new_headless();
        empty.select_tab(ViewTab::Soundboard);
        assert!(render_frame(&ctx, &input, &mut empty) > 0);
        empty.import_spl_bytes(FULL_FEATURED).unwrap();
        empty.search = "no-such-sound".into();
        assert!(render_frame(&ctx, &input, &mut empty) > 0);

        let mut deck_app = loaded_app();
        deck_app.select_tab(ViewTab::StreamDeck);
        for model in DeckModel::ALL {
            deck_app.set_deck_model(model);
            deck_app.selected_key = Some(model.key_count() - 1);
            deck_app.selected_sound = Some(1);
            assert!(
                render_frame(&ctx, &input, &mut deck_app) > 0,
                "{} renders",
                model.label()
            );
        }
    }

    #[test]
    fn key_colors_parse_hex_or_fall_back_to_action_palette() {
        let bad_hex = deck_key("Stop", "not-a-color", DeckAction::ToggleMicMute);
        let play = DeckKey {
            visual: KeyVisual::default(),
            action: DeckAction::StopAll,
        };
        assert_eq!(key_color(&play), Color32::from_rgb(168, 58, 56));
        assert_eq!(
            key_color(&bad_hex),
            Color32::from_rgb(108, 78, 162),
            "invalid hex falls back to the action palette"
        );
        let custom = deck_key("Custom", "#112233", DeckAction::StopAll);
        assert_eq!(key_color(&custom), Color32::from_rgb(0x11, 0x22, 0x33));
        assert_eq!(normalize_hex(" abcdef "), Some("ABCDEF".to_string()));
        assert_eq!(normalize_hex("#12345"), None);
    }

    #[test]
    fn import_elgato_profile_targets_selected_physical_deck_and_preserves_pages() {
        let mut app = loaded_app();
        let virtual_before = app.deck.profile(VIRTUAL_DECK_ID).cloned();
        let Some(virtual_before) = virtual_before else {
            panic!("virtual deck profile exists");
        };

        let mut main_keys = BTreeMap::new();
        main_keys.insert(
            0,
            deck_key(
                "Folder A",
                "3D6FB8",
                DeckAction::SwitchPage { page_index: 1 },
            ),
        );
        main_keys.insert(1, deck_key("Halt", "B4433F", DeckAction::StopAll));
        let mut folder_keys = BTreeMap::new();
        folder_keys.insert(
            0,
            deck_key(
                "Back",
                "465266",
                DeckAction::SwitchPage { page_index: 0 },
            ),
        );
        folder_keys.insert(1, deck_key("Mute", "6E4FA8", DeckAction::ToggleMicMute));
        let folder_profile = DeckProfile {
            id: Uuid::new_v4(),
            name: "Multi Folder".into(),
            device_kind: DeckDeviceKind::ElgatoXl,
            pages: vec![
                DeckPage {
                    id: Uuid::new_v4(),
                    name: "Main".into(),
                    keys: main_keys, dials: Default::default()
                },
                DeckPage {
                    id: Uuid::new_v4(),
                    name: "Folder A".into(),
                    keys: folder_keys, dials: Default::default()
                },
            ],
        };
        let dir = std::env::temp_dir().join(format!("deckpad-gui-import-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let archive = dir.join("multi.streamDeckProfile");
        export_sd_profile(&folder_profile, &archive).expect("export fixture profile");
        let expected_import = import_sd_profile(&archive).expect("parse fixture profile");

        app.apply_physical_decks(vec![sample_xl_deck()], false);
        app.select_physical_deck(Some("deck-xl"));
        app.physical_pages.insert("deck-xl".into(), 1);

        let imported_keys = app
            .import_elgato_profile_from_path(&archive)
            .expect("import Elgato profile");

        assert_eq!(imported_keys, 4);
        assert_eq!(
            app.selected_physical_deck.as_deref(),
            Some("deck-xl"),
            "physical deck stays selected"
        );
        assert_eq!(app.physical_pages.get("deck-xl"), Some(&0));
        let physical = app
            .physical_profiles
            .get("deck-xl")
            .expect("physical profile stored");
        assert_eq!(physical.name, "Multi Folder");
        assert_eq!(physical.pages.len(), 2, "all pages/folders preserved");
        assert_eq!(physical.device_kind, expected_import.device_kind);
        assert_eq!(
            physical.pages, expected_import.pages,
            "physical deck stores every imported page and key"
        );
        let folder_page_name = physical.pages[1].name.clone();
        assert_ne!(folder_page_name, "Main");
        assert_eq!(
            physical.pages[0].keys.get(&1).map(|key| &key.action),
            Some(&DeckAction::StopAll)
        );
        assert_eq!(
            physical.pages[1].keys.get(&1).map(|key| &key.action),
            Some(&DeckAction::ToggleMicMute)
        );
        assert_eq!(
            app.deck.profile(VIRTUAL_DECK_ID),
            Some(&virtual_before),
            "virtual deck is untouched when a physical deck is selected"
        );
        assert_eq!(app.selected_deck_profile().map(|p| p.name.as_str()), Some("Multi Folder"));

        let first_page_name = physical.pages[0].name.clone();
        assert!(app.select_deck_page(1));
        assert_eq!(app.current_page_index(), 1);
        assert_eq!(
            app.page_names(),
            vec![first_page_name, folder_page_name]
        );
        assert!(app.select_deck_page(0));
        assert_eq!(app.current_page_index(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bind_sound_modal_binds_play_sound_at_exact_deck_page_key() {
        let mut app = loaded_app();
        app.apply_physical_decks(vec![sample_xl_deck()], false);
        app.physical_profiles.get_mut("deck-xl").unwrap().pages.push(DeckPage {
            id: Uuid::new_v4(),
            name: "Folder A".into(),
            keys: BTreeMap::new(), dials: Default::default()
        });

        app.open_bind_sound_modal(1);
        let state = app.bind_sound_modal.as_mut().expect("bind modal opens");
        assert_eq!(
            state.deck_id.as_deref(),
            Some("deck-xl"),
            "defaults to the first connected physical deck"
        );
        assert_eq!(state.label, app.list.sounds[1].title);
        {
            let ctx = egui::Context::default();
            theme::apply(&ctx);
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1100.0, 760.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| app.ui_root(ui));
            output.textures_delta.clear();
            assert!(!output.shapes.is_empty(), "bind modal renders");
        }
        let state = app.bind_sound_modal.as_mut().expect("bind modal stays open");
        state.page_index = 1;
        state.key_index = Some(9);
        state.label = "Ding on XL".into();
        assert!(app.confirm_bind_sound_modal());
        assert!(app.bind_sound_modal.is_none(), "modal closes after binding");

        let physical_key = app
            .physical_profiles
            .get("deck-xl")
            .and_then(|profile| profile.pages.get(1))
            .and_then(|page| page.keys.get(&9))
            .cloned()
            .expect("physical key bound on page 1 slot 9");
        assert_eq!(
            physical_key.action,
            DeckAction::PlaySound {
                sound_id: app.sound_ids[1],
                routing: None,
            }
        );
        assert_eq!(physical_key.visual.label, "Ding on XL");
        assert!(!app
            .physical_profiles
            .get("deck-xl")
            .unwrap()
            .pages[0]
            .keys
            .contains_key(&9));

        app.open_bind_sound_modal(2);
        let virtual_state = app.bind_sound_modal.as_mut().unwrap();
        virtual_state.deck_id = None;
        virtual_state.page_index = 1;
        virtual_state.key_index = Some(4);
        virtual_state.label = "Virtual Ding".into();
        assert!(app.confirm_bind_sound_modal());
        let virtual_key = app
            .deck
            .profile(VIRTUAL_DECK_ID)
            .and_then(|profile| profile.pages.get(1))
            .and_then(|page| page.keys.get(&4))
            .cloned()
            .expect("virtual key bound on page 1 slot 4");
        assert_eq!(
            virtual_key.action,
            DeckAction::PlaySound {
                sound_id: app.sound_ids[2],
                routing: None,
            }
        );
        assert_eq!(virtual_key.visual.label, "Virtual Ding");
    }

    #[test]
    fn physical_key_inspector_edits_full_deck_profile() {
        let mut app = loaded_app();
        app.apply_physical_decks(vec![sample_xl_deck()], false);
        app.select_physical_deck(Some("deck-xl"));
        app.selected_key = Some(2);
        assert!(app.set_key_action(
            2,
            DeckAction::SwitchPage { page_index: 1 }
        ));
        assert!(app.set_key_label(2, "Folder A"));
        assert!(app.set_key_color(2, "#3D6FB8"));
        let key = app.selected_key_binding().expect("physical selected key").1;
        assert_eq!(key.visual.label, "Folder A");
        assert_eq!(key.visual.background_hex.as_deref(), Some("3D6FB8"));
        assert_eq!(key.action, DeckAction::SwitchPage { page_index: 1 });
        assert!(app.page_index_for_folder(Uuid::new_v4()).is_none());
        assert_eq!(app.page_index_for_folder(app.physical_profiles["deck-xl"].pages[0].id), Some(0));
    }

    #[test]
    fn key_icon_texture_loads_png_and_caches_results() {
        use eframe::icon_data::IconDataExt;

        let data = egui::IconData {
            rgba: vec![255, 64, 32, 255],
            width: 1,
            height: 1,
        };
        let png = data.to_png_bytes().expect("encode test PNG");
        let dir = std::env::temp_dir().join(format!("deckpad-gui-icon-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let icon_path = dir.join("icon.png");
        std::fs::write(&icon_path, png).unwrap();
        let missing_path = dir.join("missing.png");

        let ctx = egui::Context::default();
        let mut app = DeckPadApp::new_headless();
        assert!(app.key_icon_texture(&ctx, &icon_path).is_some());
        assert!(matches!(app.icon_textures.get(&icon_path), Some(Some(_))));
        assert!(app.key_icon_texture(&ctx, &icon_path).is_some());
        assert!(app.key_icon_texture(&ctx, &missing_path).is_none());
        assert!(matches!(app.icon_textures.get(&missing_path), Some(None)));

        let mut key = app
            .deck
            .resolve_key(VIRTUAL_DECK_ID, 0)
            .cloned()
            .expect("default key 0");
        key.visual.icon_path = Some(icon_path.clone());
        app.deck
            .set_key_binding(VIRTUAL_DECK_ID, 0, 0, key)
            .expect("bind icon key");
        app.icon_textures.clear();
        app.active_tab = ViewTab::StreamDeck;
        let render_ctx = egui::Context::default();
        theme::apply(&render_ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 800.0),
            )),
            ..Default::default()
        };
        let mut output = render_ctx.run_ui(input, |ui| app.ui_root(ui));
        output.textures_delta.clear();
        assert!(
            matches!(app.icon_textures.get(&icon_path), Some(Some(_))),
            "deck grid renders and caches imported key icons"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn silent_update_apply_requests_viewport_close() {
        let mut app = DeckPadApp::new_headless();
        let (tx, rx) = mpsc::channel();
        tx.send(UpdateTaskResult::Apply(Ok(ApplyOutcome {
            downloaded_path: PathBuf::from("DeckPad-setup.exe"),
            checksum_verified: true,
            message: "Update ready".into(),
            should_exit_app: true,
        })))
        .unwrap();
        app.update_rx = Some(rx);
        app.poll_updater(&egui::Context::default());
        assert!(app.pending_exit_for_update);
        assert_eq!(app.notice, "Update ready");

        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(800.0, 600.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(input, |ui| app.ui_root(ui));
        let close_sent = output.viewport_output.values().any(|viewport| {
            viewport
                .commands
                .iter()
                .any(|command| matches!(command, egui::ViewportCommand::Close))
        });
        output.textures_delta.clear();
        assert!(close_sent, "viewport Close command emitted for silent update");
    }

    #[test]
    fn page_and_folder_management_add_rename_delete_and_breadcrumbs() {
        let mut app = DeckPadApp::new_headless();
        let initial_pages = app.page_count();
        assert!(initial_pages >= 1);
        assert_eq!(app.current_page_index(), 0);

        // + Page appends a new page and switches to it.
        let added_page = app.add_deck_page().expect("add page");
        assert_eq!(added_page, initial_pages);
        assert_eq!(app.page_count(), initial_pages + 1);
        assert_eq!(app.current_page_index(), added_page);
        assert!(app.rename_current_page("Stream Controls"));
        assert_eq!(app.page_names()[added_page], "Stream Controls");

        // Switch back to page 0 and create a + Folder bound on selected key 2.
        assert!(app.select_deck_page(0));
        app.selected_key = Some(2);
        let (folder_idx, bound_slot) = app
            .add_deck_folder(Some("Sound FX"))
            .expect("create folder");
        assert_eq!(bound_slot, 2);
        assert_eq!(folder_idx, initial_pages + 1);
        assert_eq!(app.page_names()[folder_idx], "Sound FX");

        // Key 2 on Page 0 opens the new folder; Key 0 inside the folder is Back.
        let opener = app
            .selected_key_for_page(2)
            .expect("folder opener bound on slot 2");
        let folder_id = match opener.action {
            DeckAction::OpenFolder { folder_id } => folder_id,
            other => panic!("expected OpenFolder, got {other:?}"),
        };
        assert_eq!(app.page_index_for_folder(folder_id), Some(folder_idx));

        // Navigate into folder and verify breadcrumbs + Back key at index 0.
        assert!(app.select_deck_page(folder_idx));
        assert_eq!(app.folder_breadcrumbs, vec![0, folder_idx]);
        let back_key = app
            .selected_key_for_page(0)
            .expect("Back key at index 0 in folder");
        assert_eq!(back_key.action, DeckAction::NavigateBack);
        assert_eq!(back_key.visual.label, "Back");

        // Clicking root breadcrumb returns to page 0.
        assert!(app.navigate_to_breadcrumb(0));
        assert_eq!(app.current_page_index(), 0);
        assert_eq!(app.folder_breadcrumbs, vec![0]);

        // Delete pages until only 1 remains, and confirm the last page cannot be deleted.
        assert!(app.select_deck_page(folder_idx));
        assert!(app.delete_current_page());
        assert_eq!(app.page_count(), initial_pages + 1);
        while app.page_count() > 1 {
            assert!(app.delete_current_page());
        }
        assert_eq!(app.page_count(), 1);
        assert!(!app.delete_current_page());
    }

    #[test]
    fn custom_key_icon_set_and_clear_updates_key_visual() {
        let mut app = DeckPadApp::new_headless();
        assert!(app.set_key_action(0, DeckAction::StopAll));
        let icon = PathBuf::from("icons/airhorn.gif");
        assert!(app.set_key_icon(0, Some(icon.clone())));
        assert_eq!(
            app.selected_key_for_page(0)
                .unwrap()
                .visual
                .icon_path
                .as_ref(),
            Some(&icon)
        );
        assert!(app.set_key_icon(0, None));
        assert!(app.selected_key_for_page(0).unwrap().visual.icon_path.is_none());
    }

    #[test]
    fn multi_action_steps_add_update_reorder_and_remove() {
        let mut app = DeckPadApp::new_headless();
        assert!(app.set_key_action(
            1,
            DeckAction::MultiAction {
                actions: Vec::new(),
            },
        ));
        assert!(app.multi_action_add_step(1, 0, DeckAction::ToggleMicMute));
        assert!(app.multi_action_add_step(1, 0, DeckAction::Delay { millis: 250 }));
        assert!(app.multi_action_add_step(1, 0, DeckAction::StopAll));

        // Update delay step millis.
        assert!(app.multi_action_update_step(1, 0, 1, DeckAction::Delay { millis: 750 }));

        // Move step 2 ("StopAll") up to index 1.
        assert!(app.multi_action_move_step(1, 0, 2, -1));

        // Remove step 0 ("ToggleMicMute").
        assert!(app.multi_action_remove_step(1, 0, 0));

        let key = app.selected_key_for_page(1).unwrap();
        assert_eq!(
            key.action,
            DeckAction::MultiAction {
                actions: vec![DeckAction::StopAll, DeckAction::Delay { millis: 750 }],
            }
        );

        // Also verify MultiActionSwitch branch 0 (State A) and branch 1 (State B).
        assert!(app.set_key_action(
            2,
            DeckAction::MultiActionSwitch {
                state_a: Vec::new(),
                state_b: Vec::new(),
            },
        ));
        assert!(app.multi_action_add_step(2, 0, DeckAction::StopAll));
        assert!(app.multi_action_add_step(2, 1, DeckAction::ToggleMicMute));
        assert_eq!(
            app.selected_key_for_page(2).unwrap().action,
            DeckAction::MultiActionSwitch {
                state_a: vec![DeckAction::StopAll],
                state_b: vec![DeckAction::ToggleMicMute],
            }
        );
    }

    #[test]
    fn obs_actions_and_brightness_sleep_actions_edit_cleanly() {
        let mut app = DeckPadApp::new_headless();
        assert!(app.set_key_action(
            0,
            DeckAction::Obs(ObsAction::SwitchScene {
                scene: "Gaming".into(),
            }),
        ));
        assert_eq!(
            action_summary(&app.selected_key_for_page(0).unwrap().action),
            "OBS Scene: Gaming"
        );

        assert!(app.set_key_action(
            1,
            DeckAction::Obs(ObsAction::ToggleSource {
                scene: "Gaming".into(),
                source: "Webcam".into(),
            }),
        ));
        assert_eq!(
            action_summary(&app.selected_key_for_page(1).unwrap().action),
            "OBS Source: Webcam"
        );

        assert!(app.set_key_action(
            2,
            DeckAction::Obs(ObsAction::ToggleMute {
                input: "Mic/Aux".into(),
            }),
        ));
        assert_eq!(
            action_summary(&app.selected_key_for_page(2).unwrap().action),
            "OBS Mute: Mic/Aux"
        );

        assert!(app.set_key_action(3, DeckAction::SetBrightness { percent: 45 }));
        app.execute_action(DeckAction::SetBrightness { percent: 45 });
        assert_eq!(app.deck_brightness, 45);

        assert!(app.set_key_action(4, DeckAction::SleepDeck));
        app.execute_action(DeckAction::SleepDeck);
        assert_eq!(app.deck_brightness, 0);
    }

    #[test]
    fn plugin_json_settings_validates_and_test_trigger_dispatches_ipc() {
        let mut app = DeckPadApp::with_ipc(IpcClient::connected_mock(vec![DaemonResponse::Ok]));
        app.selected_key = Some(0);
        app.handle_plugin_panel_action(PluginPanelAction::BindAction {
            plugin_name: "Counter".into(),
            action: deckpad_core::ipc::IpcPluginAction {
                uuid: "com.example.counter.inc".into(),
                name: "Increment".into(),
                tooltip: None,
                icon_path: None,
                controllers: vec!["Keypad".into()],
                supported_in_multi_actions: true,
            },
        });

        // Invalid JSON is rejected and sets validation error without clobbering settings.
        let err = app
            .set_plugin_action_settings_json(0, "{ invalid json")
            .unwrap_err();
        assert!(!err.is_empty());
        assert!(app.inspector_plugin_settings_error.is_some());

        // Valid JSON updates DeckAction::PluginAction.settings and clears error.
        app.set_plugin_action_settings_json(0, r#"{"step": 5, "label": "Clicks"}"#)
            .expect("valid JSON settings");
        assert!(app.inspector_plugin_settings_error.is_none());
        match app.selected_key_for_page(0).unwrap().action {
            DeckAction::PluginAction { uuid, settings, .. } => {
                assert_eq!(uuid, "com.example.counter.inc");
                assert_eq!(settings["step"], 5);
                assert_eq!(settings["label"], "Clicks");
            }
            other => panic!("expected PluginAction, got {other:?}"),
        }

        // Test Trigger sends TriggerPluginAction to daemon.
        assert!(app.test_trigger_plugin_action(0));
        assert!(app.ipc.sent_commands.iter().any(|cmd| matches!(
            cmd,
            DaemonCommand::TriggerPluginAction { action_uuid, is_key_up: false, .. }
                if action_uuid == "com.example.counter.inc"
        )));
    }

    #[test]
    fn plus_dial_binding_and_triggers_execute_actions() {
        let mut app = DeckPadApp::new_headless();
        app.set_deck_model(DeckModel::Plus);
        assert!(app.selected_deck_has_dials());
        assert!(!app.selected_deck_has_infobar());

        let binding = DialBinding {
            label: "Master Vol".into(),
            turn_cw: Some(Box::new(DeckAction::AdjustVolume { delta_db: 2.0 })),
            turn_ccw: Some(Box::new(DeckAction::AdjustVolume { delta_db: -2.0 })),
            press: Some(Box::new(DeckAction::ToggleMicMute)),
            touch_tap: Some(Box::new(DeckAction::StopAll)),
        };
        assert!(app.set_dial_binding(0, binding));
        assert_eq!(app.selected_dial_binding(0).label, "Master Vol");

        let start_db = app.master_volume_db;
        app.trigger_dial_cw(0);
        assert_eq!(app.selected_dial, Some(0));
        assert!((app.master_volume_db - (start_db + 2.0)).abs() < 0.01);

        app.trigger_dial_ccw(0);
        assert!((app.master_volume_db - start_db).abs() < 0.01);

        assert!(!app.mic_muted);
        app.trigger_dial_press(0);
        assert!(app.mic_muted);

        app.trigger_dial_touch_tap(0);
        assert_eq!(app.selected_dial, Some(0));
    }

    #[test]
    fn neo_deck_model_reports_2x4_and_infobar() {
        let mut app = DeckPadApp::new_headless();
        app.set_deck_model(DeckModel::Neo);
        assert_eq!(app.selected_deck_grid(), (2, 4));
        assert!(!app.selected_deck_has_dials());
        assert!(app.selected_deck_has_infobar());
    }
}
