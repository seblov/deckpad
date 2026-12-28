//! Runtime state owned by `deckpad-daemon`: configuration, sound library, playback, and decks.

use crate::deck_hw::is_elgato_streamdeck_running;
use crate::global_hotkeys::GlobalHotkeyManager;
use crate::hotkeys::{HotkeyAction, HotkeyBinding, HotkeyDispatcher, HotkeyTarget};
use crate::plugin_bridge::{EmptyPluginRuntime, PluginRuntime};
use crate::ptt::{MockPttDriver, PttController, PttDriver, PttMode};
use deckpad_audio::{
    AudioRecorder, CpalBackend, Envelope, FadeCurve, MicControlState, MicInjectionMode,
    MicInjectionSink, PlaybackConfig, PlaybackEngine, RecordedClip, RecorderConfig, RecorderError,
    RecordingFormat, SoundClip, apply_gain, create_windows_apo_sink_or_fallback, db_to_linear,
    decode_file, linear_to_db, routes_mic,
};
use deckpad_core::config::AppConfig;
use deckpad_core::deck::{DeckAction, DeckKey, DeckProfile, DialBinding, KeyVisual};
use deckpad_core::ipc::{
    DaemonStatus, IpcRecordingSource, PhysicalDeckInfo, RecordingStatus,
};
use deckpad_core::library::{DeckStore, SoundLibrary};
use deckpad_core::sound::{Category, CategoryId, RoutingTarget, SoundEdit, SoundEntry, SoundId};
use deckpad_streamdeck::{
    ActionExecutor, DeckEvent, DeckInput, DeckManager, DeviceDescriptor,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

/// Numeric category ID of the built-in, synthetic all-sounds category.
pub const ALL_SOUNDS_CATEGORY_INDEX: i32 = 1;

/// Brightness percent reported for a deck before any `SetDeckBrightness` call.
const DEFAULT_DECK_BRIGHTNESS: u8 = 80;

/// Playback state reported by the Soundpad Remote Control API.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayStatus {
    Stopped,
    Playing,
    Paused,
    Seeking,
}

impl PlayStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stopped => "STOPPED",
            Self::Playing => "PLAYING",
            Self::Paused => "PAUSED",
            Self::Seeking => "SEEKING",
        }
    }
}

/// Snapshot of active playback.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackState {
    pub status: PlayStatus,
    /// 1-based Soundpad-compatible index of the active sound.
    pub active_sound_index: Option<u32>,
    pub active_sound_id: Option<SoundId>,
    pub position_ms: u64,
    pub duration_ms: u64,
}

impl Default for PlaybackState {
    fn default() -> Self {
        Self {
            status: PlayStatus::Stopped,
            active_sound_index: None,
            active_sound_id: None,
            position_ms: 0,
            duration_ms: 0,
        }
    }
}

/// Active recording source, if any.
pub use deckpad_audio::RecordingSource;

/// Result returned when stopping an active recording.
#[derive(Debug, Clone)]
pub struct StopRecordingOutcome {
    pub clip: RecordedClip,
    pub saved_path: Option<PathBuf>,
    pub sound_id: Option<SoundId>,
}

/// Resolution of a numeric Remote Control category index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedCategory {
    AllSounds,
    Normal {
        index: i32,
        id: CategoryId,
        name: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayError {
    CategoryNotFound,
    OutOfRange,
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddCategoryError {
    AllSounds,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemoveCategoryError {
    NotFound,
    AllSounds,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddSoundError {
    CategoryNotFound,
}

/// Complete mutable state of the daemon.
pub struct DaemonState {
    pub config: AppConfig,
    pub backend_name: String,
    pub sounds: Vec<SoundEntry>,
    pub categories: Vec<Category>,
    pub playback: PlaybackState,
    /// Live audio engine rendered by the CPAL output callback.
    pub playback_engine: Arc<Mutex<PlaybackEngine>>,
    /// Persisted deck profiles loaded from `decks.json` (when present).
    pub deck_store: DeckStore,
    /// Decoded clips at engine format keyed by source path.
    decoded_clips: HashMap<PathBuf, SoundClip>,
    /// Master output volume as a percentage in `0..=100`.
    pub master_volume: u8,
    /// Master output volume in decibels (kept in sync with `master_volume`).
    pub master_volume_db: f32,
    pub mic_muted: bool,
    pub routing: RoutingTarget,
    /// 0-based index into `sounds` selected by the UI/Remote Control API.
    pub selected_sound_index: Option<usize>,
    /// Numeric category ID currently selected (`1` is all sounds).
    pub selected_category: i32,
    pub search_query: String,
    pub recording: Option<RecordingSource>,
    /// Live audio recorder managing microphone and system-loopback PCM capture.
    pub recorder: AudioRecorder,
    /// When `true`, `start_recording` opens real OS audio streams via CPAL; when `false`
    /// (default in unit tests), it uses hardware-free synthetic capture sessions.
    pub recorder_use_hardware: bool,
    /// Optional directory where stopped recordings are auto-saved when no explicit path is given.
    pub recordings_dir: Option<PathBuf>,
    /// Most recently saved recording path, if any.
    pub last_recorded_path: Option<PathBuf>,
    pub is_trial: bool,
    pub decks: DeckManager,
    pub action_executor: ActionExecutor,
    /// Automatic Push-to-Talk key controller (defaults to an inert mock driver).
    pub ptt: PttController,
    /// Sound hotkey bindings and dispatch state.
    pub hotkeys: HotkeyDispatcher,
    /// Optional OS-level global hotkey registration manager.
    global_hotkeys: Option<GlobalHotkeyManager>,
    /// Where `config` is persisted; `None` keeps config in memory only (tests).
    pub config_path: Option<PathBuf>,
    /// Where `library.json` is persisted on library sync; `None` keeps libraries in
    /// memory only (tests).
    pub library_path: Option<PathBuf>,
    /// Where `decks.json` is persisted when deck profiles change; `None` keeps decks in
    /// memory only (tests).
    pub decks_path: Option<PathBuf>,
    /// Bindings from deck ID to the `DeckProfile.id` stored in `deck_store`.
    deck_profile_bindings: HashMap<String, String>,
    /// Whether a live speaker output stream is currently running.
    pub audio_stream_active: bool,
    /// Last error opening or switching the speaker output stream, if any.
    pub audio_error: Option<String>,
    /// Live speaker output backend, attached by the daemon process for hot-switching.
    pub cpal_backend: Option<Arc<Mutex<CpalBackend>>>,
    /// Optional live microphone injection sink (Windows APO shared memory or fallback).
    pub mic_sink: Option<Arc<dyn MicInjectionSink>>,
    /// Last brightness percent set per deck.
    deck_brightness: HashMap<String, u8>,
    /// Pre-sleep brightness for decks currently blanked by `DeckAction::SleepDeck`.
    sleeping_decks: HashMap<String, u8>,
    /// Per-`(deck_id, page_index, key_index)` toggle state for `DeckAction::MultiActionSwitch`.
    multi_action_switch_states: HashMap<(String, usize, usize), bool>,
    /// Attached Stream Deck `.sdPlugin` runtime host (defaults to an empty runtime).
    pub plugin_runtime: Box<dyn PluginRuntime>,
    previously_played: Option<u32>,
    rng_state: u64,
}

impl Default for DaemonState {
    fn default() -> Self {
        Self::new(AppConfig::default())
    }
}

impl DaemonState {
    pub fn new(config: AppConfig) -> Self {
        let master_volume_db = config.audio.master_volume_db;
        let master_volume = db_to_volume_percent(master_volume_db);
        let routing = config.audio.default_routing;
        let engine_config = PlaybackConfig {
            monitor_volume: f32::from(master_volume) / 100.0,
            block_voice: config.audio.mute_mic_during_playback,
            ..PlaybackConfig::default()
        };
        let playback_engine = Arc::new(Mutex::new(PlaybackEngine::new(engine_config)));
        let mut ptt = PttController::new(Box::new(MockPttDriver::new()));
        if let Some(binding) = config
            .hotkeys
            .ptt_key
            .as_deref()
            .and_then(HotkeyBinding::parse)
        {
            ptt.configure(Some(binding.vk_code), PttMode::PressAndHold);
        }
        let mut state = Self {
            config,
            backend_name: String::new(),
            sounds: Vec::new(),
            categories: Vec::new(),
            playback: PlaybackState::default(),
            playback_engine,
            deck_store: DeckStore::default(),
            decoded_clips: HashMap::new(),
            master_volume,
            master_volume_db,
            mic_muted: false,
            routing,
            selected_sound_index: None,
            selected_category: ALL_SOUNDS_CATEGORY_INDEX,
            search_query: String::new(),
            recording: None,
            recorder: AudioRecorder::new(),
            recorder_use_hardware: false,
            recordings_dir: None,
            last_recorded_path: None,
            is_trial: false,
            decks: DeckManager::new(),
            action_executor: ActionExecutor,
            ptt,
            hotkeys: HotkeyDispatcher::new(),
            global_hotkeys: None,
            config_path: None,
            library_path: None,
            decks_path: None,
            deck_profile_bindings: HashMap::new(),
            audio_stream_active: false,
            audio_error: None,
            cpal_backend: None,
            mic_sink: None,
            deck_brightness: HashMap::new(),
            sleeping_decks: HashMap::new(),
            multi_action_switch_states: HashMap::new(),
            plugin_runtime: Box::new(EmptyPluginRuntime),
            previously_played: None,
            rng_state: seed_rng(),
        };
        state.rebuild_hotkey_bindings();
        state
    }

    /// Build state pre-populated with a library (sorted by 1-based index).
    pub fn with_library(
        config: AppConfig,
        mut sounds: Vec<SoundEntry>,
        categories: Vec<Category>,
    ) -> Self {
        let mut state = Self::new(config);
        sounds.sort_by_key(|sound| sound.index);
        state.sounds = sounds;
        state.categories = categories;
        state.rebuild_hotkey_bindings();
        state
    }

    /// Attach a microphone injection sink to the daemon state and live CPAL backend (if any).
    pub fn attach_mic_sink(&mut self, sink: Arc<dyn MicInjectionSink>) {
        if let Some(prev) = self.mic_sink.as_ref() {
            prev.deactivate();
        }
        if let Some(backend) = self.cpal_backend.as_ref() {
            backend
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .set_mic_sink(Some(Arc::clone(&sink)));
        }
        self.mic_sink = Some(sink);
    }

    /// Configure the microphone injection sink from the current audio configuration:
    /// 1. If `mic_output_device` is configured, open a live CPAL secondary playback stream
    ///    (e.g. Elgato Wave Link channel or VB-Cable Input) in parallel with speakers.
    /// 2. Otherwise use Windows APO shared memory when registered, or CPAL fallback.
    pub fn configure_mic_sink(&mut self) -> Result<MicInjectionMode, String> {
        let (sample_rate, channels) = {
            let engine = self.engine();
            let cfg = engine.config();
            (cfg.sample_rate.max(1), cfg.channels.max(1))
        };
        let sink: Arc<dyn MicInjectionSink> = if let Some(mic_out) = self
            .config
            .audio
            .mic_output_device
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            Arc::new(
                deckpad_audio::CpalVirtualOutputSink::open(mic_out, sample_rate, channels)
                    .map_err(|err| err.to_string())?,
            )
        } else {
            create_windows_apo_sink_or_fallback(
                self.config.audio.input_device.as_deref(),
                sample_rate,
                channels,
                self.config.audio.windows_allow_virtual_fallback,
            )
            .map_err(|err| err.to_string())?
        };
        let mode = sink.mode();
        self.attach_mic_sink(sink);
        Ok(mode)
    }

    /// Active microphone injection transport mode.
    pub fn mic_injection_mode(&self) -> MicInjectionMode {
        match self.mic_sink.as_ref() {
            Some(sink) => sink.mode(),
            None => MicInjectionMode::Disabled,
        }
    }

    fn sync_mic_sink_control(&self) {
        let Some(sink) = self.mic_sink.as_ref() else {
            return;
        };
        let active = self.playback.status == PlayStatus::Playing && routes_mic(self.routing);
        if active {
            let (block_voice, mic_amp_db) = {
                let engine = self.engine();
                let cfg = engine.config();
                (cfg.block_voice, cfg.mic_amp_db)
            };
            sink.update_control(MicControlState {
                active: true,
                block_voice,
                mic_amp_db,
                sound_gain: 1.0,
            });
        } else {
            sink.deactivate();
        }
    }

    /// Install the PTT driver used for synthetic key injection (e.g. `SendInput` on Windows).
    pub fn set_ptt_driver(&mut self, driver: Box<dyn PttDriver>) {
        self.ptt.set_driver(driver);
    }

    /// Attach a Stream Deck `.sdPlugin` runtime host (e.g. `PluginHost` or `MockPluginRuntime`).
    pub fn set_plugin_runtime(&mut self, runtime: Box<dyn PluginRuntime>) {
        self.plugin_runtime = runtime;
    }

    /// Returns whether `deck_id` is currently blanked in sleep mode.
    pub fn is_deck_sleeping(&self, deck_id: &str) -> bool {
        self.sleeping_decks.contains_key(deck_id)
    }

    /// Replace configuration and resync live state (master volume, PTT, hotkeys, voice blocking).
    pub fn apply_config(&mut self, config: AppConfig) {
        let master_volume_db = config.audio.master_volume_db;
        let block_voice = self.mic_muted || config.audio.mute_mic_during_playback;
        let ptt_key = config
            .hotkeys
            .ptt_key
            .as_deref()
            .and_then(HotkeyBinding::parse)
            .map(|binding| binding.vk_code);
        self.config = config;
        self.set_master_volume_db(master_volume_db);
        self.ptt.configure(ptt_key, PttMode::PressAndHold);
        self.sync_ptt();
        self.rebuild_hotkey_bindings();
        self.engine().config_mut().block_voice = block_voice;
        self.sync_mic_sink_control();
    }

    /// Persist `config` to `config_path` when one is configured, logging failures.
    pub fn save_config(&self) {
        let Some(path) = self.config_path.as_deref() else {
            return;
        };
        if let Err(err) = self.config.save_to_file(path) {
            tracing::warn!(path = %path.display(), error = %err, "failed to save config");
        }
    }

    /// Replace the in-memory sound library and persist `library.json` when configured.
    pub fn sync_library(&mut self, mut library: SoundLibrary) {
        library.sounds.sort_by_key(|sound| sound.index);
        if self.sounds == library.sounds && self.categories == library.categories {
            return;
        }
        self.sounds = library.sounds;
        self.categories = library.categories;
        self.decoded_clips.clear();
        self.rebuild_hotkey_bindings();
        if let Some(active_id) = self.playback.active_sound_id {
            if let Some(position) = self.sounds.iter().position(|sound| sound.id == active_id) {
                self.playback.active_sound_index = Some(self.sounds[position].index);
            } else {
                self.stop_playback();
            }
        }
        if self
            .selected_sound_index
            .is_some_and(|position| position >= self.sounds.len())
        {
            self.selected_sound_index = None;
        }
        if self.resolve_category(self.selected_category).is_none() {
            self.selected_category = ALL_SOUNDS_CATEGORY_INDEX;
        }
        if let Some(path) = self.library_path.clone() {
            let library = SoundLibrary {
                sounds: self.sounds.clone(),
                categories: self.categories.clone(),
            };
            if let Err(err) = library.save_json(&path) {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to save sound library"
                );
            }
        }
    }

    /// Record the outcome of starting or switching the speaker output stream.
    pub fn record_audio_stream_result(&mut self, result: Result<(), String>) {
        match result {
            Ok(()) => {
                self.audio_stream_active = true;
                self.audio_error = None;
            }
            Err(err) => {
                self.audio_stream_active = false;
                self.audio_error = Some(err);
            }
        }
    }

    /// Record a failed speaker stream operation while preserving the backend's actual stream state.
    pub fn record_audio_stream_failure(&mut self, err: String, stream_active: bool) {
        self.audio_stream_active = stream_active;
        self.audio_error = Some(err);
    }

    /// Rebuild hotkey bindings from each sound's `hotkey` string and `stop_all_hotkey`,
    /// then sync registrations to any attached OS global hotkey manager.
    pub fn rebuild_hotkey_bindings(&mut self) {
        self.hotkeys.clear();
        for sound in &self.sounds {
            if let Some(binding) = sound.hotkey.as_deref().and_then(HotkeyBinding::parse) {
                self.hotkeys.bind(binding, HotkeyTarget::SoundId(sound.id));
            }
        }
        if let Some(stop_all) = self
            .config
            .hotkeys
            .stop_all_hotkey
            .as_deref()
            .and_then(HotkeyBinding::parse)
        {
            self.hotkeys.bind(stop_all, HotkeyTarget::StopAll);
        }
        self.sync_global_hotkeys();
    }

    /// Attach an OS-level [`GlobalHotkeyManager`] and immediately sync active bindings.
    pub fn attach_global_hotkey_manager(&mut self, manager: GlobalHotkeyManager) {
        self.global_hotkeys = Some(manager);
        self.sync_global_hotkeys();
    }

    /// Detach and return the OS-level [`GlobalHotkeyManager`], if attached.
    pub fn detach_global_hotkey_manager(&mut self) -> Option<GlobalHotkeyManager> {
        self.global_hotkeys.take()
    }

    /// Sync current hotkey bindings to the attached OS global hotkey manager (if any).
    pub fn sync_global_hotkeys(&mut self) {
        let desired = if self.config.hotkeys.global_hotkeys_enabled {
            self.hotkeys.active_bindings()
        } else {
            Vec::new()
        };
        if let Some(manager) = self.global_hotkeys.as_mut() {
            manager.sync_bindings(&desired);
        }
    }

    pub fn status(&self) -> DaemonStatus {
        DaemonStatus {
            backend_name: self.backend_name.clone(),
            active_sounds: usize::from(self.playback.status != PlayStatus::Stopped),
            is_paused: self.playback.status == PlayStatus::Paused,
            mic_muted: self.mic_muted,
            master_volume_db: self.master_volume_db,
            connected_decks: self
                .decks
                .list_decks()
                .into_iter()
                .map(|deck| deck.id.clone())
                .collect(),
            audio_stream_active: self.audio_stream_active,
            audio_error: self.audio_error.clone(),
        }
    }

    pub fn set_master_volume_percent(&mut self, percent: i32) {
        let clamped = percent.clamp(0, 100) as u8;
        self.master_volume = clamped;
        self.master_volume_db = if clamped == 0 {
            linear_to_db(0.0)
        } else {
            linear_to_db(f32::from(clamped) / 100.0)
        };
        self.sync_engine_volume();
    }

    pub fn set_master_volume_db(&mut self, db: f32) {
        self.master_volume_db = db;
        self.master_volume = db_to_volume_percent(db);
        self.sync_engine_volume();
    }

    pub fn set_mic_muted(&mut self, muted: bool) {
        self.mic_muted = muted;
        let block_voice = muted || self.config.audio.mute_mic_during_playback;
        {
            let mut engine = self.engine();
            engine.config_mut().block_voice = block_voice;
        }
        self.sync_mic_sink_control();
    }

    fn sync_engine_volume(&mut self) {
        let monitor_volume = f32::from(self.master_volume) / 100.0;
        self.engine().config_mut().monitor_volume = monitor_volume;
    }

    fn engine(&self) -> std::sync::MutexGuard<'_, PlaybackEngine> {
        self.playback_engine
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    // --- Library and category helpers -------------------------------------------------

    /// Resolve a numeric Remote Control category index. `1` is all sounds; normal
    /// categories are numbered `2..=categories.len() + 1` in stored order.
    pub fn resolve_category(&self, index: i32) -> Option<ResolvedCategory> {
        if index == ALL_SOUNDS_CATEGORY_INDEX {
            return Some(ResolvedCategory::AllSounds);
        }
        let category = self.category_at_index(index)?;
        Some(ResolvedCategory::Normal {
            index,
            id: category.id,
            name: category.name.clone(),
        })
    }

    /// Normal category at numeric index `>= 2`.
    pub fn category_at_index(&self, index: i32) -> Option<&Category> {
        if index < 2 {
            return None;
        }
        self.categories.get((index - 2) as usize)
    }

    /// 0-based positions into `sounds` belonging to category `index`.
    pub fn sounds_in_category(&self, index: i32) -> Option<Vec<usize>> {
        if index == ALL_SOUNDS_CATEGORY_INDEX {
            return Some((0..self.sounds.len()).collect());
        }
        let category = self.category_at_index(index)?;
        Some(
            self.sounds
                .iter()
                .enumerate()
                .filter(|(_, sound)| sound.category_id == Some(category.id))
                .map(|(position, _)| position)
                .collect(),
        )
    }

    /// Numeric indices of categories nested directly below `parent_id`.
    pub fn child_category_indices(&self, parent_id: CategoryId) -> Vec<i32> {
        self.categories
            .iter()
            .enumerate()
            .filter(|(_, category)| category.parent_id == Some(parent_id))
            .map(|(position, _)| position as i32 + 2)
            .collect()
    }

    /// Numeric indices of top-level normal categories (all-sounds is implicit first).
    pub fn top_level_category_indices(&self) -> Vec<i32> {
        self.categories
            .iter()
            .enumerate()
            .filter(|(_, category)| category.parent_id.is_none())
            .map(|(position, _)| position as i32 + 2)
            .collect()
    }

    pub fn add_category(
        &mut self,
        name: String,
        parent_index: i32,
    ) -> Result<i32, AddCategoryError> {
        if parent_index == ALL_SOUNDS_CATEGORY_INDEX {
            return Err(AddCategoryError::AllSounds);
        }
        let parent_id = match self.resolve_category(parent_index) {
            Some(ResolvedCategory::Normal { id, .. }) => Some(id),
            Some(ResolvedCategory::AllSounds) => return Err(AddCategoryError::AllSounds),
            // Soundpad's observed path queues the add and returns R-200 for an
            // unknown parent; we create it at the top level.
            None => None,
        };
        let id = CategoryId::new();
        self.categories.push(Category {
            id,
            name,
            parent_id,
        });
        Ok(self.categories.len() as i32 + 1)
    }

    pub fn remove_category(&mut self, index: i32) -> Result<(), RemoveCategoryError> {
        if index == ALL_SOUNDS_CATEGORY_INDEX {
            return Err(RemoveCategoryError::AllSounds);
        }
        let Some(category) = self.category_at_index(index) else {
            return Err(RemoveCategoryError::NotFound);
        };
        let id = category.id;
        self.categories.retain(|candidate| candidate.id != id);
        for sound in &mut self.sounds {
            if sound.category_id == Some(id) {
                sound.category_id = None;
            }
        }
        for category in &mut self.categories {
            if category.parent_id == Some(id) {
                category.parent_id = None;
            }
        }
        if self.selected_category == index {
            self.selected_category = ALL_SOUNDS_CATEGORY_INDEX;
        } else if self.selected_category > index {
            self.selected_category -= 1;
        }
        Ok(())
    }

    /// Insert a sound into `category_index` at a 1-based position
    /// (`None` appends). All sound indices are renumbered contiguously.
    pub fn insert_sound(
        &mut self,
        path: PathBuf,
        category_index: i32,
        position: Option<i32>,
    ) -> Result<SoundId, AddSoundError> {
        let category_id = match self.resolve_category(category_index) {
            Some(ResolvedCategory::AllSounds) => None,
            Some(ResolvedCategory::Normal { id, .. }) => Some(id),
            None => return Err(AddSoundError::CategoryNotFound),
        };
        let title = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .filter(|stem| !stem.is_empty())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        let id = SoundId::new();
        let entry = SoundEntry {
            id,
            index: 0,
            title,
            path,
            duration_ms: None,
            hotkey: None,
            category_id,
            edit: SoundEdit::default(),
        };

        let target_positions: Vec<usize> = if category_index == ALL_SOUNDS_CATEGORY_INDEX {
            (0..self.sounds.len()).collect()
        } else {
            self.sounds
                .iter()
                .enumerate()
                .filter(|(_, sound)| sound.category_id == category_id)
                .map(|(position, _)| position)
                .collect()
        };
        let local_position = match position {
            None => target_positions.len(),
            Some(raw) => {
                let converted = if raw > 0 { raw - 1 } else { raw };
                if converted < 0 {
                    0
                } else {
                    converted as usize
                }
            }
        };
        let global_position = if local_position >= target_positions.len() {
            target_positions
                .last()
                .map_or(self.sounds.len(), |&last| last + 1)
        } else {
            target_positions[local_position]
        };
        let insert_at = global_position.min(self.sounds.len());
        self.sounds.insert(insert_at, entry);
        self.renumber_sounds();
        self.rebuild_hotkey_bindings();
        Ok(id)
    }

    pub fn remove_selected_sound(&mut self) -> Option<SoundId> {
        let position = self.selected_sound_index?;
        if position >= self.sounds.len() {
            self.selected_sound_index = None;
            return None;
        }
        let removed = self.sounds.remove(position);
        if self.playback.active_sound_id == Some(removed.id) {
            self.stop_playback();
        }
        self.renumber_sounds();
        self.rebuild_hotkey_bindings();
        self.selected_sound_index = if self.sounds.is_empty() {
            None
        } else {
            Some(position.min(self.sounds.len() - 1))
        };
        Some(removed.id)
    }

    fn renumber_sounds(&mut self) {
        for (position, sound) in self.sounds.iter_mut().enumerate() {
            sound.index = (position + 1) as u32;
        }
        if let Some(active_id) = self.playback.active_sound_id
            && let Some(position) = self.sounds.iter().position(|sound| sound.id == active_id)
        {
            self.playback.active_sound_index = Some((position + 1) as u32);
        }
    }

    // --- Playback ---------------------------------------------------------------------

    pub fn start_playback_at(&mut self, sound_position: usize, routing: Option<RoutingTarget>) {
        self.start_playback_internal(sound_position, routing, false);
    }

    fn start_playback_internal(
        &mut self,
        sound_position: usize,
        routing: Option<RoutingTarget>,
        hotkey: bool,
    ) {
        let Some(sound) = self.sounds.get(sound_position).cloned() else {
            return;
        };
        if let Some(previous) = self.playback.active_sound_index {
            self.previously_played = Some(previous);
        }
        self.playback.status = PlayStatus::Playing;
        self.playback.active_sound_index = Some(sound.index);
        self.playback.active_sound_id = Some(sound.id);
        self.playback.position_ms = 0;
        self.playback.duration_ms = sound.duration_ms.unwrap_or(0);
        if let Some(target) = routing {
            self.routing = target;
        }
        let routing = routing.unwrap_or(self.routing);
        // PTT key-down precedes audio start per docs/re/dsp-normalization.md §8.3.
        self.sync_ptt();
        self.play_in_engine(&sound, routing, hotkey);
    }

    /// Dispatch a hotkey press against the sound bindings. Returns `true` when the hotkey
    /// matched a binding and stopped or started playback.
    pub fn trigger_hotkey(&mut self, binding: HotkeyBinding) -> bool {
        if !self.config.hotkeys.global_hotkeys_enabled {
            return false;
        }
        let active = self.playback.active_sound_id.map(HotkeyTarget::SoundId);
        match self.hotkeys.dispatch(binding, active) {
            HotkeyAction::Unbound => false,
            HotkeyAction::Stop => {
                self.stop_playback();
                true
            }
            HotkeyAction::Play { target } => {
                let position = match target {
                    HotkeyTarget::SoundId(id) => {
                        self.sounds.iter().position(|sound| sound.id == id)
                    }
                    HotkeyTarget::Index(index) => {
                        self.sounds.iter().position(|sound| sound.index == index)
                    }
                    HotkeyTarget::StopAll => {
                        self.stop_playback();
                        return true;
                    }
                };
                let Some(position) = position else {
                    return false;
                };
                self.start_playback_internal(position, None, true);
                true
            }
        }
    }

    fn sync_ptt(&mut self) {
        let mic_active = self.playback.status != PlayStatus::Stopped && routes_mic(self.routing);
        self.ptt.set_mic_active(mic_active);
    }

    fn play_in_engine(&mut self, sound: &SoundEntry, routing: RoutingTarget, hotkey: bool) {
        let Some(cached) = self.decoded_clip(&sound.path) else {
            // Missing or undecodable files keep the legacy state-only behavior and silence any
            // live voice so daemon state and audible output stay consistent.
            self.engine().stop();
            return;
        };
        let mut clip = cached;
        apply_sound_edit(&mut clip, &sound.edit);
        let mode = self.config.audio.playback_mode;
        let played = {
            let mut engine = self.engine();
            match engine.play(clip, mode, routing, hotkey) {
                Ok(()) => Some((engine.duration_ms(), engine.position_ms())),
                Err(err) => {
                    tracing::warn!(
                        sound = %sound.title,
                        path = %sound.path.display(),
                        error = %err,
                        "playback engine rejected decoded clip"
                    );
                    None
                }
            }
        };
        if let Some((duration_ms, position_ms)) = played {
            self.playback.duration_ms = duration_ms;
            self.playback.position_ms = position_ms;
        }
    }

    fn decoded_clip(&mut self, path: &Path) -> Option<SoundClip> {
        if !path.is_file() {
            return None;
        }
        if let Some(clip) = self.decoded_clips.get(path) {
            return Some(clip.clone());
        }
        let (sample_rate, channels) = {
            let engine = self.engine();
            let config = engine.config();
            (config.sample_rate.max(1), config.channels.max(1))
        };
        match decode_file(path, sample_rate, channels) {
            Ok(decoded) => {
                let clip = SoundClip::new(decoded.samples, channels, sample_rate);
                // shortcut: one decoded clip per path with no eviction/reload check; add LRU and
                // file-stamp invalidation when large libraries or on-disk edits matter.
                self.decoded_clips.insert(path.to_path_buf(), clip.clone());
                Some(clip)
            }
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    error = %err,
                    "failed to decode sound clip"
                );
                None
            }
        }
    }

    pub fn stop_playback(&mut self) {
        self.playback = PlaybackState::default();
        self.engine().stop();
        if let Some(sink) = self.mic_sink.as_ref() {
            sink.deactivate();
        }
        self.sync_ptt();
    }

    /// Returns `true` if the status changed.
    pub fn toggle_pause(&mut self) -> bool {
        let changed = match self.playback.status {
            PlayStatus::Paused => {
                self.playback.status = PlayStatus::Playing;
                true
            }
            PlayStatus::Playing | PlayStatus::Seeking => {
                self.playback.status = PlayStatus::Paused;
                true
            }
            // Soundpad dispatches UI event 2 when stopped; no playback change.
            PlayStatus::Stopped => false,
        };
        if changed {
            self.engine().toggle_pause();
            self.sync_mic_sink_control();
        }
        changed
    }

    pub fn seek_to_ms(&mut self, ms: i32) {
        let mut target = ms.max(0) as u64;
        if self.playback.duration_ms > 0 {
            target = target.min(self.playback.duration_ms);
        }
        self.playback.position_ms = target;
        self.engine().seek_ms(target);
    }

    pub fn jump_by_ms(&mut self, delta: i32) {
        let target = self.playback.position_ms as i64 + i64::from(delta);
        let mut clamped = target.max(0) as u64;
        if self.playback.duration_ms > 0 {
            clamped = clamped.min(self.playback.duration_ms);
        }
        self.playback.position_ms = clamped;
        self.engine().seek_ms(clamped);
    }

    pub fn play_sound_index(&mut self, index: i32, routing: Option<RoutingTarget>) -> bool {
        if index < 1 || index as usize > self.sounds.len() {
            return false;
        }
        self.start_playback_at(index as usize - 1, routing);
        true
    }

    pub fn play_from_category(
        &mut self,
        category_index: i32,
        sound_index: i32,
        routing: Option<RoutingTarget>,
    ) -> Result<(), PlayError> {
        let resolved_index = if category_index == -1 {
            self.selected_category
        } else {
            category_index
        };
        let Some(indices) = self.sounds_in_category(resolved_index) else {
            return Err(PlayError::CategoryNotFound);
        };
        if sound_index < 1 || sound_index as usize > indices.len() {
            return Err(PlayError::OutOfRange);
        }
        let position = indices[sound_index as usize - 1];
        self.start_playback_at(position, routing);
        Ok(())
    }

    pub fn play_random(
        &mut self,
        category_index: Option<i32>,
        routing: Option<RoutingTarget>,
    ) -> Result<(), PlayError> {
        let resolved_index = match category_index {
            None => ALL_SOUNDS_CATEGORY_INDEX,
            Some(-1) => self.selected_category,
            Some(index) => index,
        };
        let Some(indices) = self.sounds_in_category(resolved_index) else {
            return Err(PlayError::CategoryNotFound);
        };
        if indices.is_empty() {
            return Err(PlayError::Empty);
        }
        let pick = (self.next_random() % indices.len() as u64) as usize;
        self.start_playback_at(indices[pick], routing);
        Ok(())
    }

    pub fn play_relative(&mut self, step: isize) {
        if self.sounds.is_empty() {
            return;
        }
        let current = self
            .playback
            .active_sound_index
            .and_then(|index| self.sounds.iter().position(|sound| sound.index == index))
            .or(self.selected_sound_index)
            .unwrap_or(0);
        let next = (current as isize + step).clamp(0, self.sounds.len() as isize - 1) as usize;
        self.selected_sound_index = Some(next);
        self.start_playback_at(next, None);
    }

    pub fn play_selected(&mut self) {
        if let Some(position) = self.selected_sound_index
            && position < self.sounds.len()
        {
            self.start_playback_at(position, None);
        }
    }

    pub fn play_current_again(&mut self) {
        let position = self
            .playback
            .active_sound_index
            .and_then(|index| self.sounds.iter().position(|sound| sound.index == index))
            .or(self.selected_sound_index);
        if let Some(position) = position
            && position < self.sounds.len()
        {
            self.start_playback_at(position, None);
        }
    }

    pub fn play_previously_played(&mut self) {
        let position = self.previously_played.and_then(|index| {
            self.sounds.iter().position(|sound| sound.index == index)
        });
        if let Some(position) = position {
            self.start_playback_at(position, None);
        }
    }

    pub fn select_sound_index(&mut self, zero_based: i32) -> bool {
        if zero_based < 0 || zero_based as usize >= self.sounds.len() {
            return false;
        }
        self.selected_sound_index = Some(zero_based as usize);
        true
    }

    pub fn select_category(&mut self, index: i32) -> bool {
        if self.resolve_category(index).is_none() {
            return false;
        }
        self.selected_category = index;
        true
    }

    pub fn select_relative_hit(&mut self, step: isize) {
        if self.sounds.is_empty() {
            return;
        }
        let current = self.selected_sound_index.unwrap_or(0) as isize;
        let next = (current + step).clamp(0, self.sounds.len() as isize - 1) as usize;
        self.selected_sound_index = Some(next);
    }

    pub fn select_relative_category(&mut self, step: isize) {
        let mut ids = vec![ALL_SOUNDS_CATEGORY_INDEX];
        ids.extend(2..=self.categories.len() as i32 + 1);
        let current = ids
            .iter()
            .position(|&id| id == self.selected_category)
            .unwrap_or(0) as isize;
        let next = (current + step).clamp(0, ids.len() as isize - 1) as usize;
        self.selected_category = ids[next];
    }

    // --- Physical decks ---------------------------------------------------------------

    /// Connected decks with their display metadata, plus whether Elgato's software is running.
    pub fn list_physical_decks(&self) -> (Vec<PhysicalDeckInfo>, bool) {
        let decks = self
            .decks
            .list_decks()
            .into_iter()
            .map(|deck| {
                let (rows, cols) = deck.kind.grid_size();
                let name = DeviceDescriptor::for_kind(deck.kind)
                    .map(|descriptor| descriptor.name.to_string())
                    .or_else(|| {
                        self.decks
                            .profile(&deck.id)
                            .map(|profile| profile.name.clone())
                    })
                    .unwrap_or_else(|| deck.id.clone());
                PhysicalDeckInfo {
                    id: deck.id.clone(),
                    name,
                    kind: deck.kind,
                    serial: deck.serial.clone(),
                    rows,
                    cols,
                    brightness: self
                        .deck_brightness
                        .get(&deck.id)
                        .copied()
                        .unwrap_or(DEFAULT_DECK_BRIGHTNESS),
                    active_page: deck.active_page,
                }
            })
            .collect();
        (decks, is_elgato_streamdeck_running())
    }

    /// Rediscover physical Stream Decks and return newly attached deck IDs.
    pub fn refresh_physical_decks(&mut self) -> Result<Vec<String>, String> {
        let connected = self
            .decks
            .connect_discovered_devices()
            .map_err(|err| err.to_string())?;
        for deck_id in &connected {
            self.apply_stored_profile_for_deck(deck_id);
            self.upload_configured_keys_if_present(deck_id);
        }
        Ok(connected)
    }

    fn upload_configured_keys_if_present(&mut self, deck_id: &str) {
        let active_page = self.decks.active_page(deck_id).unwrap_or(0);
        let has_configured_keys = self
            .decks
            .profile(deck_id)
            .and_then(|profile| profile.pages.get(active_page))
            .is_some_and(|page| !page.keys.is_empty());
        if has_configured_keys && let Err(err) = self.push_deck_to_hardware(deck_id) {
            tracing::warn!(
                deck_id = %deck_id,
                error = %err,
                "failed to upload configured Stream Deck keys on attach"
            );
        }
    }

    fn apply_stored_profile_for_deck(&mut self, deck_id: &str) {
        let Some(kind) = self.decks.deck(deck_id).map(|deck| deck.kind) else {
            return;
        };
        let bound_key = self.deck_profile_bindings.get(deck_id).cloned();
        let profile = bound_key
            .as_deref()
            .and_then(|key| {
                self.deck_store
                    .profiles
                    .iter()
                    .find(|profile| profile.id.to_string() == key)
            })
            .or_else(|| {
                // Prefer an unbound profile for legacy stores without per-deck bindings.
                self.deck_store.profiles.iter().find(|profile| {
                    profile.device_kind == kind
                        && !self
                            .deck_profile_bindings
                            .values()
                            .any(|key| *key == profile.id.to_string())
                })
            })
            .or_else(|| {
                self.deck_store
                    .profiles
                    .iter()
                    .find(|profile| profile.device_kind == kind)
            })
            .cloned();
        let Some(profile) = profile else {
            return;
        };
        let profile_key = profile.id.to_string();
        let bound_to_other = self
            .deck_profile_bindings
            .iter()
            .any(|(id, key)| id != deck_id && *key == profile_key);
        if let Err(err) = self.decks.assign_profile(deck_id, profile) {
            tracing::warn!(
                deck_id = %deck_id,
                error = %err,
                "failed to assign stored Stream Deck profile"
            );
            return;
        }
        if !bound_to_other {
            self.deck_profile_bindings
                .insert(deck_id.to_string(), profile_key);
        }
    }

    /// Replace the loaded deck store and seed per-deck bindings from its persisted mappings.
    pub fn install_deck_store(&mut self, deck_store: DeckStore) {
        self.deck_profile_bindings = deck_store
            .bindings
            .iter()
            .map(|(deck_id, profile_id)| (deck_id.clone(), profile_id.to_string()))
            .collect();
        self.deck_store = deck_store;
    }

    /// Persist `deck_store` to `decks_path` when configured, logging failures.
    fn save_deck_store(&self) {
        let Some(path) = self.decks_path.as_deref() else {
            return;
        };
        if let Err(err) = self.deck_store.save_to_file(path) {
            tracing::warn!(path = %path.display(), error = %err, "failed to save deck store");
        }
    }

    /// Mirror in-memory per-deck profile bindings into `deck_store.bindings` for persistence.
    fn sync_deck_bindings(&mut self) {
        let bindings = self
            .deck_profile_bindings
            .iter()
            .filter_map(|(deck_id, profile_key)| {
                self.deck_store
                    .profiles
                    .iter()
                    .find(|profile| profile.id.to_string() == *profile_key)
                    .map(|profile| (deck_id.clone(), profile.id))
            })
            .collect();
        self.deck_store.bindings = bindings;
    }

    /// Store (or replace) the profile bound to `deck_id` in `deck_store`.
    fn store_deck_profile(&mut self, deck_id: &str, profile: DeckProfile) {
        let profile_key = profile.id.to_string();
        let bound_key = self.deck_profile_bindings.get(deck_id).cloned();
        let index = bound_key
            .as_deref()
            .and_then(|key| {
                self.deck_store
                    .profiles
                    .iter()
                    .position(|stored| stored.id.to_string() == key)
            })
            .or_else(|| {
                self.deck_store
                    .profiles
                    .iter()
                    .position(|stored| stored.id == profile.id)
            })
            .or_else(|| {
                self.deck_store.profiles.iter().position(|stored| {
                    stored.device_kind == profile.device_kind
                        && !self
                            .deck_profile_bindings
                            .values()
                            .any(|key| *key == stored.id.to_string())
                })
            });
        match index {
            Some(index) => self.deck_store.profiles[index] = profile,
            None => self.deck_store.profiles.push(profile),
        }
        self.deck_profile_bindings
            .insert(deck_id.to_string(), profile_key);
        self.sync_deck_bindings();
    }

    /// Copy the deck's live profile into `deck_store` and save `decks.json`.
    fn persist_deck_profile(&mut self, deck_id: &str) {
        let Some(profile) = self.decks.profile(deck_id).cloned() else {
            return;
        };
        self.store_deck_profile(deck_id, profile);
        self.save_deck_store();
    }

    /// Playback state in the shape consumed by Stream Deck key rendering for one key.
    /// Only a key bound to the currently playing sound reports active playback and progress.
    fn deck_playback_state_for_key(
        &self,
        key: Option<&DeckKey>,
    ) -> deckpad_streamdeck::PlaybackState {
        let active = self.playback.status != PlayStatus::Stopped
            && matches!(
                key.map(|key| &key.action),
                Some(DeckAction::PlaySound { sound_id, .. })
                    if Some(*sound_id) == self.playback.active_sound_id
            );
        let progress = if active {
            let (engine_position, engine_duration) = {
                let engine = self.engine();
                (engine.position_ms(), engine.duration_ms())
            };
            let position_ms = engine_position.max(self.playback.position_ms);
            let duration_ms = self.playback.duration_ms.max(engine_duration);
            if duration_ms > 0 {
                (position_ms as f32 / duration_ms as f32).clamp(0.0, 1.0)
            } else {
                0.0
            }
        } else {
            0.0
        };
        deckpad_streamdeck::PlaybackState {
            active,
            muted: self.mic_muted,
            progress,
        }
    }

    /// Dispatch a key press on a deck (or virtual grid) through the action executor.
    pub fn trigger_deck_key(&mut self, deck_id: &str, key_index: usize) -> Result<(), String> {
        self.handle_deck_input(deck_id, DeckInput::KeyPress { key_index })
            .map(|_| ())
    }

    /// Dispatch any hardware or virtual [`DeckInput`] (keys, Plus dials/touch, Neo touch points)
    /// through the action executor and apply resulting events to daemon state.
    pub fn handle_deck_input(
        &mut self,
        deck_id: &str,
        input: DeckInput,
    ) -> Result<Vec<DeckEvent>, String> {
        let is_wake_input = matches!(
            input,
            DeckInput::KeyPress { .. }
                | DeckInput::DialRotate { .. }
                | DeckInput::DialPress { .. }
                | DeckInput::TouchTap { .. }
                | DeckInput::TouchSwipe { .. }
                | DeckInput::TouchPointPress { .. }
        );
        if is_wake_input && let Some(saved_brightness) = self.sleeping_decks.remove(deck_id) {
            self.set_deck_brightness(deck_id, saved_brightness)?;
            return Ok(Vec::new());
        }
        let events = ActionExecutor::handle_input(&mut self.decks, deck_id, input)
            .map_err(|err| err.to_string())?;
        self.apply_deck_events(events.clone());
        Ok(events)
    }

    pub fn set_deck_brightness(&mut self, deck_id: &str, percent: u8) -> Result<(), String> {
        let clamped = percent.min(100);
        self.decks
            .set_brightness(deck_id, clamped)
            .map_err(|err| err.to_string())?;
        self.deck_brightness.insert(deck_id.to_string(), clamped);
        if clamped > 0 {
            self.sleeping_decks.remove(deck_id);
        }
        Ok(())
    }

    pub fn bind_and_upload_deck_key(
        &mut self,
        deck_id: &str,
        key_index: u8,
        label: &str,
        color_hex: &str,
        sound_index: Option<u32>,
    ) -> Result<(), String> {
        let page = self
            .decks
            .active_page(deck_id)
            .ok_or_else(|| format!("deck not found: {deck_id}"))?;
        let sound_id = sound_index.and_then(|index| {
            self.sounds
                .iter()
                .find(|sound| sound.index == index)
                .map(|sound| sound.id)
        });
        let action = match sound_id {
            Some(sound_id) => DeckAction::PlaySound {
                sound_id,
                routing: None,
            },
            // shortcut: core DeckAction has no Noop variant; an empty SendHotkey is ignored on dispatch.
            None => DeckAction::SendHotkey { chord: String::new() },
        };
        let key = DeckKey {
            visual: KeyVisual {
                label: label.to_string(),
                background_hex: Some(color_hex.to_string()),
                ..KeyVisual::default()
            },
            action,
        };
        self.decks
            .set_key_binding(deck_id, page, usize::from(key_index), key)
            .map_err(|err| err.to_string())?;
        self.persist_deck_profile(deck_id);
        let playback = self
            .deck_playback_state_for_key(self.decks.resolve_key(deck_id, usize::from(key_index)));
        self.decks
            .render_and_upload_key(deck_id, key_index, &playback)
            .map_err(|err| err.to_string())
    }

    /// Replace a physical deck's full profile, persist `decks.json`, and push the active page.
    pub fn sync_deck_profile(&mut self, deck_id: &str, profile: DeckProfile) -> Result<(), String> {
        self.decks
            .assign_profile(deck_id, profile.clone())
            .map_err(|err| err.to_string())?;
        self.store_deck_profile(deck_id, profile);
        self.save_deck_store();
        self.push_deck_to_hardware(deck_id)
    }

    /// Return the deck's live profile and active page (`active_page` is 0 for unknown decks).
    pub fn get_deck_profile(&self, deck_id: &str) -> (Option<DeckProfile>, usize) {
        let profile = self.decks.profile(deck_id).cloned();
        let active_page = self.decks.active_page(deck_id).unwrap_or(0);
        (profile, active_page)
    }

    /// Switch the physical deck's active page and upload every key of that page.
    pub fn set_deck_page(&mut self, deck_id: &str, page_index: usize) -> Result<(), String> {
        self.decks
            .switch_page(deck_id, page_index)
            .map_err(|err| err.to_string())?;
        self.push_deck_to_hardware(deck_id)
    }

    /// Update one key on a specific page, persist `decks.json`, and upload it when active.
    pub fn bind_deck_key(
        &mut self,
        deck_id: &str,
        page_index: usize,
        key_index: u8,
        key: DeckKey,
    ) -> Result<(), String> {
        self.decks
            .set_key_binding(deck_id, page_index, usize::from(key_index), key)
            .map_err(|err| err.to_string())?;
        self.persist_deck_profile(deck_id);
        if self.decks.active_page(deck_id) == Some(page_index) {
            let playback = self
                .deck_playback_state_for_key(self.decks.resolve_key(deck_id, usize::from(key_index)));
            self.decks
                .render_and_upload_key(deck_id, key_index, &playback)
                .map_err(|err| err.to_string())?;
        }
        Ok(())
    }

    /// Clear one key on a specific page, persist `decks.json`, and blank hardware when active.
    pub fn clear_deck_key(
        &mut self,
        deck_id: &str,
        page_index: usize,
        key_index: u8,
    ) -> Result<(), String> {
        self.decks
            .clear_key_binding(deck_id, page_index, usize::from(key_index))
            .map_err(|err| err.to_string())?;
        self.persist_deck_profile(deck_id);
        if self.decks.active_page(deck_id) == Some(page_index) {
            let playback = self.deck_playback_state_for_key(None);
            self.decks
                .render_and_upload_key(deck_id, key_index, &playback)
                .map_err(|err| err.to_string())?;
        }
        Ok(())
    }

    /// Render and upload every key on the deck's active page; unbound keys render blank
    /// so icons from a previously active page do not linger on hardware.
    pub fn push_deck_to_hardware(&mut self, deck_id: &str) -> Result<(), String> {
        let key_count = self
            .decks
            .deck(deck_id)
            .map(|deck| deck.kind.key_count())
            .ok_or_else(|| format!("deck not found: {deck_id}"))?;
        for key_index in 0..key_count {
            let playback =
                self.deck_playback_state_for_key(self.decks.resolve_key(deck_id, key_index));
            self.decks
                .render_and_upload_key(deck_id, key_index as u8, &playback)
                .map_err(|err| err.to_string())?;
        }
        Ok(())
    }

    pub fn reset_physical_deck(&mut self, deck_id: &str) -> Result<(), String> {
        self.decks.reset_deck(deck_id).map_err(|err| err.to_string())?;
        self.sync_deck_bindings();
        self.persist_deck_profile(deck_id);
        Ok(())
    }

    fn resolve_dial_binding(&self, deck_id: &str, dial_index: usize) -> Option<DialBinding> {
        let page_index = self.decks.active_page(deck_id)?;
        self.decks
            .profile(deck_id)?
            .pages
            .get(page_index)?
            .dials
            .get(&dial_index)
            .cloned()
    }

    /// Apply actions and page changes emitted by [`ActionExecutor`] to daemon state.
    pub fn apply_deck_events(&mut self, events: Vec<DeckEvent>) {
        let mut last_key: Option<(String, usize)> = None;
        for event in events {
            match event {
                DeckEvent::KeyPressed { deck_id, key_index } => {
                    last_key = Some((deck_id, key_index));
                }
                DeckEvent::Action { deck_id, action } => {
                    let page_index = self.decks.active_page(&deck_id).unwrap_or(0);
                    let key_index = last_key
                        .as_ref()
                        .filter(|(id, _)| id == &deck_id)
                        .map(|(_, idx)| *idx)
                        .unwrap_or(0);
                    self.execute_deck_action_with_ctx(action, Some((&deck_id, page_index, key_index)));
                }
                DeckEvent::PageChanged { deck_id, .. } => {
                    if let Err(err) = self.push_deck_to_hardware(&deck_id) {
                        tracing::warn!(
                            deck_id = %deck_id,
                            error = %err,
                            "failed to upload Stream Deck keys after page change"
                        );
                    }
                }
                DeckEvent::DialRotated {
                    deck_id,
                    dial_index,
                    delta,
                } => {
                    if delta != 0
                        && let Some(binding) = self.resolve_dial_binding(&deck_id, dial_index)
                    {
                        let action = if delta > 0 {
                            binding.turn_cw
                        } else {
                            binding.turn_ccw
                        };
                        if let Some(action) = action {
                            let page_index = self.decks.active_page(&deck_id).unwrap_or(0);
                            let steps = delta.unsigned_abs().min(32);
                            for _ in 0..steps {
                                self.execute_deck_action_with_ctx(
                                    (*action).clone(),
                                    Some((&deck_id, page_index, 10_000 + dial_index)),
                                );
                            }
                        }
                    }
                }
                DeckEvent::DialPressed {
                    deck_id,
                    dial_index,
                } => {
                    if let Some(binding) = self.resolve_dial_binding(&deck_id, dial_index)
                        && let Some(action) = binding.press
                    {
                        let page_index = self.decks.active_page(&deck_id).unwrap_or(0);
                        self.execute_deck_action_with_ctx(
                            *action,
                            Some((&deck_id, page_index, 10_000 + dial_index)),
                        );
                    }
                }
                DeckEvent::TouchTapped { deck_id, x, .. } => {
                    let dial_index = (usize::from(x) / 200).min(3);
                    if let Some(binding) = self.resolve_dial_binding(&deck_id, dial_index)
                        && let Some(action) = binding.touch_tap
                    {
                        let page_index = self.decks.active_page(&deck_id).unwrap_or(0);
                        self.execute_deck_action_with_ctx(
                            *action,
                            Some((&deck_id, page_index, 10_000 + dial_index)),
                        );
                    }
                }
                _ => {}
            }
        }
    }

    fn execute_deck_action_with_ctx(
        &mut self,
        action: deckpad_core::deck::DeckAction,
        ctx: Option<(&str, usize, usize)>,
    ) {
        use deckpad_core::deck::DeckAction;
        match action {
            DeckAction::PlaySound { sound_id, routing } => {
                if let Some(position) = self.sounds.iter().position(|sound| sound.id == sound_id) {
                    self.start_playback_at(position, routing);
                }
            }
            DeckAction::StopAll => self.stop_playback(),
            DeckAction::TogglePause => {
                self.toggle_pause();
            }
            DeckAction::ToggleMicMute => {
                let muted = !self.mic_muted;
                self.set_mic_muted(muted);
            }
            DeckAction::SetRouting(target) => {
                self.routing = target;
                self.sync_ptt();
            }
            DeckAction::SelectCategory(category_id) => {
                if let Some(position) = self
                    .categories
                    .iter()
                    .position(|category| category.id == category_id)
                {
                    self.selected_category = position as i32 + 2;
                }
            }
            DeckAction::AdjustVolume { delta_db } => {
                self.set_master_volume_db(self.master_volume_db + delta_db);
            }
            DeckAction::SwitchPage { .. }
            | DeckAction::OpenFolder { .. }
            | DeckAction::NavigateBack => {
                if let Some((deck_id, _, _)) = ctx
                    && let Ok(events) =
                        ActionExecutor::execute_action(&mut self.decks, deck_id, &action)
                {
                    self.apply_deck_events(events);
                }
            }
            DeckAction::SendHotkey { chord } => {
                if let Err(err) = crate::actions_exec::send_hotkey(&chord) {
                    tracing::warn!(chord = %chord, error = %err, "hotkey action failed");
                }
            }
            DeckAction::RunCommand { program, args } => {
                if let Err(err) = crate::actions_exec::run_command(&program, &args) {
                    tracing::warn!(program = %program, error = %err, "run command action failed");
                }
            }
            DeckAction::OpenUrl { url } => {
                if let Err(err) = crate::actions_exec::open_url(&url) {
                    tracing::warn!(url = %url, error = %err, "open URL action failed");
                }
            }
            DeckAction::TypeText { text, press_enter } => {
                if let Err(err) = crate::actions_exec::type_text(&text, press_enter) {
                    tracing::warn!(error = %err, "type text action failed");
                }
            }
            DeckAction::MediaControl(key) => {
                if let Err(err) = crate::actions_exec::send_media_key(key) {
                    tracing::warn!(key = ?key, error = %err, "media key action failed");
                }
            }
            DeckAction::Obs(obs_action) => {
                if let Err(err) =
                    crate::actions_exec::execute_obs_action(&self.config.obs, &obs_action)
                {
                    tracing::warn!(action = ?obs_action, error = %err, "OBS WebSocket action failed");
                }
            }
            DeckAction::Delay { millis } => {
                std::thread::sleep(std::time::Duration::from_millis(millis.min(10_000)));
            }
            DeckAction::MultiAction { actions } => {
                for step in actions {
                    self.execute_deck_action_with_ctx(step, ctx);
                }
            }
            DeckAction::MultiActionSwitch { state_a, state_b } => {
                let slot = ctx
                    .map(|(deck_id, page, key)| (deck_id.to_string(), page, key))
                    .unwrap_or_else(|| (String::new(), 0, 0));
                let entry = self.multi_action_switch_states.entry(slot).or_insert(false);
                let run_b = *entry;
                *entry = !*entry;
                let steps = if run_b { state_b } else { state_a };
                for step in steps {
                    self.execute_deck_action_with_ctx(step, ctx);
                }
            }
            DeckAction::RandomAction { actions } => {
                if !actions.is_empty() {
                    let pick = (self.next_random() % actions.len() as u64) as usize;
                    if let Some(chosen) = actions.into_iter().nth(pick) {
                        self.execute_deck_action_with_ctx(chosen, ctx);
                    }
                }
            }
            DeckAction::SetBrightness { percent } => {
                if let Some((deck_id, _, _)) = ctx
                    && let Err(err) = self.set_deck_brightness(deck_id, percent)
                {
                    tracing::warn!(
                        deck_id = %deck_id,
                        percent,
                        error = %err,
                        "set brightness action failed"
                    );
                }
            }
            DeckAction::SleepDeck => {
                if let Some((deck_id, _, _)) = ctx {
                    let saved = self
                        .deck_brightness
                        .get(deck_id)
                        .copied()
                        .filter(|&b| b > 0)
                        .unwrap_or(DEFAULT_DECK_BRIGHTNESS);
                    self.sleeping_decks.insert(deck_id.to_string(), saved);
                    if let Err(err) = self.set_deck_brightness(deck_id, 0) {
                        tracing::warn!(
                            deck_id = %deck_id,
                            error = %err,
                            "sleep deck action failed"
                        );
                    }
                }
            }
            DeckAction::PluginAction {
                uuid,
                name,
                settings,
            } => {
                // Execute imported BarRaider Soundpad Play Sound actions natively against
                // DeckPad's own sound library so migrated Elgato profiles work out of the box.
                if uuid == "com.barraider.soundpadplay" {
                    let sound_index = settings.get("soundIndex").and_then(|v| {
                        v.as_i64()
                            .and_then(|n| i32::try_from(n).ok())
                            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i32>().ok()))
                    });
                    if let Some(idx) = sound_index
                        && idx > 0
                        && self.play_sound_index(idx, None)
                    {
                        return;
                    }
                    if let Some(title) = settings
                        .get("soundTitle")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        && let Some(pos) = self
                            .sounds
                            .iter()
                            .position(|s| s.title.eq_ignore_ascii_case(title))
                        && let Ok(idx) = i32::try_from(pos + 1)
                    {
                        let _ = self.play_sound_index(idx, None);
                        return;
                    }
                }
                let context = match ctx {
                    Some((deck_id, page_index, key_index)) => {
                        format!("{deck_id}:{page_index}:{key_index}")
                    }
                    None => uuid.clone(),
                };
                if let Err(err) = self
                    .plugin_runtime
                    .trigger_action(&uuid, &context, settings, false)
                {
                    tracing::warn!(
                        uuid = %uuid,
                        name = %name,
                        context = %context,
                        error = %err,
                        "plugin action dispatch failed"
                    );
                }
            }
        }
    }

    // --- Recording --------------------------------------------------------------------

    /// Start audio recording from `source` using either live CPAL capture (`recorder_use_hardware`)
    /// or a hardware-free synthetic capture session.
    pub fn start_recording(
        &mut self,
        source: RecordingSource,
        format: Option<RecordingFormat>,
    ) -> Result<(), RecorderError> {
        let (sample_rate, channels) = {
            let engine = self.engine();
            let cfg = engine.config();
            (cfg.sample_rate.max(1), cfg.channels.max(1))
        };
        let config = RecorderConfig {
            sample_rate,
            channels,
            format: format.unwrap_or_default(),
            input_device: self.config.audio.input_device.clone(),
            output_device: self.config.audio.output_device.clone(),
        };
        if self.recorder_use_hardware {
            self.recorder.start_hardware(source, config)?;
        } else {
            self.recorder.start_synthetic(source, config)?;
        }
        self.recording = Some(source);
        Ok(())
    }

    /// Stop the active recording, optionally saving to disk and importing into the library.
    pub fn stop_recording(
        &mut self,
        output_path: Option<PathBuf>,
        format: Option<RecordingFormat>,
        import_to_library: bool,
        title: Option<String>,
    ) -> Result<StopRecordingOutcome, RecorderError> {
        let session_format = self
            .recorder
            .active_config()
            .map(|cfg| cfg.format)
            .unwrap_or_default();
        let clip = self.recorder.stop()?;
        self.recording = None;

        let target_format = format
            .or_else(|| output_path.as_deref().map(RecordingFormat::from_path))
            .unwrap_or(session_format);

        let destination = output_path.or_else(|| {
            self.recordings_dir
                .as_ref()
                .filter(|_| clip.frame_count() > 0 || import_to_library)
                .map(|dir| {
                    let millis = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map(|d| d.as_millis())
                        .unwrap_or(0);
                    dir.join(format!("recording-{millis}.{}", target_format.extension()))
                })
        });

        let saved_path = if let Some(path) = destination {
            clip.save(&path, target_format)?;
            Some(path)
        } else {
            None
        };

        if saved_path.is_some() {
            self.last_recorded_path = saved_path.clone();
        }

        let sound_id = if import_to_library {
            if let Some(path) = saved_path.clone() {
                match self.insert_sound(path, self.selected_category, None) {
                    Ok(id) => {
                        if let Some(entry) = self.sounds.iter_mut().find(|s| s.id == id) {
                            entry.duration_ms = Some(clip.duration_ms);
                            if let Some(custom_title) = title.filter(|t| !t.trim().is_empty()) {
                                entry.title = custom_title;
                            }
                        }
                        if let Some(lib_path) = self.library_path.clone() {
                            let library = SoundLibrary {
                                sounds: self.sounds.clone(),
                                categories: self.categories.clone(),
                            };
                            if let Err(err) = library.save_json(&lib_path) {
                                tracing::warn!(
                                    path = %lib_path.display(),
                                    error = %err,
                                    "failed to save sound library after recording import"
                                );
                            }
                        }
                        Some(id)
                    }
                    Err(_) => None,
                }
            } else {
                None
            }
        } else {
            None
        };

        Ok(StopRecordingOutcome {
            clip,
            saved_path,
            sound_id,
        })
    }

    /// Snapshot of live recording status, peak level, and elapsed duration.
    pub fn recording_status(&self) -> RecordingStatus {
        RecordingStatus {
            is_recording: self.recorder.is_recording(),
            source: self.recorder.active_source().map(to_ipc_recording_source),
            peak_linear: self.recorder.peak_linear(),
            peak_db: self.recorder.peak_db(),
            position_ms: self.recorder.position_ms(),
            last_recorded_path: self.last_recorded_path.clone(),
        }
    }

    /// Live recording peak scaled for Soundpad's `GetRecordingPeak` command.
    pub fn recording_peak_soundpad(&self) -> i32 {
        self.recorder.soundpad_peak()
    }

    /// Live elapsed recording position in milliseconds.
    pub fn recording_position_ms(&self) -> u64 {
        self.recorder.position_ms()
    }

    fn next_random(&mut self) -> u64 {
        let mut x = self.rng_state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng_state = if x == 0 { 0x9E37_79B9_7F4A_7C15 } else { x };
        x
    }
}

fn apply_sound_edit(clip: &mut SoundClip, edit: &SoundEdit) {
    if let Some(target_db) = edit.normalize_target_db
        && target_db.is_finite()
    {
        let peak = clip
            .samples
            .iter()
            .fold(0.0_f32, |max, &sample| max.max(sample.abs()));
        if peak.is_finite() && peak > 0.0 {
            // normalize_target_db is the clip editor's target peak level in dBFS.
            let gain = db_to_linear(target_db) / peak;
            let gains = vec![gain; usize::from(clip.channels.max(1))];
            apply_gain(&mut clip.samples, clip.channels, &gains);
        }
    }
    let envelope = Envelope::from_edit(
        edit,
        clip.frames(),
        clip.sample_rate,
        FadeCurve::Linear,
    );
    envelope.process(&mut clip.samples, clip.channels, 0);
    if edit.gain_db != 0.0 && edit.gain_db.is_finite() {
        let gain = db_to_linear(edit.gain_db);
        let gains = vec![gain; usize::from(clip.channels.max(1))];
        apply_gain(&mut clip.samples, clip.channels, &gains);
    }
}

fn to_ipc_recording_source(source: RecordingSource) -> IpcRecordingSource {
    match source {
        RecordingSource::Microphone => IpcRecordingSource::Microphone,
        RecordingSource::Speakers => IpcRecordingSource::Speakers,
        RecordingSource::Both => IpcRecordingSource::Both,
    }
}

fn db_to_volume_percent(db: f32) -> u8 {
    ((db_to_linear(db) * 100.0).round() as i32).clamp(0, 100) as u8
}

fn seed_rng() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15);
    nanos ^ (u64::from(std::process::id()) << 32) | 1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ptt::PttEvent;
    use deckpad_core::config::AppConfig;

    fn sound_with_hotkey(index: u32, title: &str, hotkey: Option<&str>) -> SoundEntry {
        SoundEntry {
            hotkey: hotkey.map(str::to_string),
            ..sound(index, title, None)
        }
    }

    fn sound(index: u32, title: &str, category: Option<CategoryId>) -> SoundEntry {
        SoundEntry {
            id: SoundId::new(),
            index,
            title: title.to_string(),
            path: PathBuf::from(format!(r"C:\Sounds\{title}.wav")),
            duration_ms: Some(65_000),
            hotkey: None,
            category_id: category,
            edit: SoundEdit::default(),
        }
    }

    #[test]
    fn master_volume_converts_between_percent_and_db() {
        let mut state = DaemonState::default();
        assert_eq!(state.master_volume, 100);
        assert!((state.master_volume_db).abs() < 1e-6);

        state.set_master_volume_percent(50);
        assert_eq!(state.master_volume, 50);
        assert!((state.master_volume_db + 6.0206).abs() < 1e-3);

        state.set_master_volume_percent(0);
        assert_eq!(state.master_volume, 0);
        assert_eq!(state.master_volume_db, -120.0);

        state.set_master_volume_db(0.0);
        assert_eq!(state.master_volume, 100);
        state.set_master_volume_db(-120.0);
        assert_eq!(state.master_volume, 0);
    }

    #[test]
    fn playback_lifecycle_transitions() {
        let mut state = DaemonState::with_library(
            AppConfig::default(),
            vec![sound(1, "a", None), sound(2, "b", None)],
            Vec::new(),
        );

        assert_eq!(state.playback.status, PlayStatus::Stopped);
        assert!(!state.toggle_pause());
        assert_eq!(state.playback.status, PlayStatus::Stopped);

        assert!(state.play_sound_index(2, Some(RoutingTarget::MicOnly)));
        assert_eq!(state.playback.status, PlayStatus::Playing);
        assert_eq!(state.playback.active_sound_index, Some(2));
        assert_eq!(state.playback.duration_ms, 65_000);
        assert_eq!(state.routing, RoutingTarget::MicOnly);

        state.seek_to_ms(5_000);
        assert_eq!(state.playback.position_ms, 5_000);
        state.jump_by_ms(-2_000);
        assert_eq!(state.playback.position_ms, 3_000);
        state.seek_to_ms(100_000);
        assert_eq!(state.playback.position_ms, 65_000);
        state.seek_to_ms(-10);
        assert_eq!(state.playback.position_ms, 0);

        assert!(state.toggle_pause());
        assert_eq!(state.playback.status, PlayStatus::Paused);
        assert!(state.toggle_pause());
        assert_eq!(state.playback.status, PlayStatus::Playing);

        state.playback.status = PlayStatus::Seeking;
        assert!(state.toggle_pause());
        assert_eq!(state.playback.status, PlayStatus::Paused);

        state.stop_playback();
        assert_eq!(state.playback.status, PlayStatus::Stopped);
        assert_eq!(state.playback.active_sound_index, None);
        assert_eq!(state.playback.position_ms, 0);
    }

    #[test]
    fn category_library_add_remove_and_sound_insert() {
        let mut state = DaemonState::default();
        let cat_id = CategoryId::new();
        state.categories.push(Category {
            id: cat_id,
            name: "Cat".into(),
            parent_id: None,
        });

        assert_eq!(
            state.resolve_category(1),
            Some(ResolvedCategory::AllSounds)
        );
        assert!(matches!(
            state.resolve_category(2),
            Some(ResolvedCategory::Normal { index: 2, .. })
        ));
        assert_eq!(
            state.add_category("x".into(), 1),
            Err(AddCategoryError::AllSounds)
        );
        let child_index = state.add_category("Child".into(), 2).unwrap();
        assert_eq!(child_index, 3);
        assert!(matches!(
            state.resolve_category(3),
            Some(ResolvedCategory::Normal { .. })
        ));

        let mut state = DaemonState::default();
        let id = CategoryId::new();
        state.categories.push(Category {
            id,
            name: "Cat".into(),
            parent_id: None,
        });
        state
            .insert_sound(PathBuf::from("one.wav"), 1, None)
            .unwrap();
        state
            .insert_sound(PathBuf::from("two.wav"), 2, None)
            .unwrap();
        state
            .insert_sound(PathBuf::from("three.wav"), 2, Some(1))
            .unwrap();

        let indices: Vec<u32> = state.sounds.iter().map(|s| s.index).collect();
        assert_eq!(indices, vec![1, 2, 3]);
        assert_eq!(state.sounds[0].title, "one");
        assert_eq!(state.sounds[1].title, "three");
        assert_eq!(state.sounds[1].category_id, Some(id));
        assert_eq!(state.sounds[2].title, "two");

        state.select_sound_index(1);
        assert_eq!(state.selected_sound_index, Some(1));
        assert!(state.remove_selected_sound().is_some());
        assert_eq!(state.sounds.len(), 2);

        assert_eq!(state.remove_category(1), Err(RemoveCategoryError::AllSounds));
        assert_eq!(
            state.remove_category(99),
            Err(RemoveCategoryError::NotFound)
        );
        state.remove_category(2).unwrap();
        assert!(state.categories.is_empty());
        assert_eq!(state.sounds[0].category_id, None);
        assert_eq!(state.selected_category, 1);
    }

    #[test]
    fn random_and_relative_playback_work() {
        let mut state = DaemonState::with_library(
            AppConfig::default(),
            vec![sound(1, "a", None), sound(2, "b", None), sound(3, "c", None)],
            Vec::new(),
        );
        assert_eq!(state.play_random(None, None), Ok(()));
        assert_eq!(state.playback.status, PlayStatus::Playing);
        assert!(state.playback.active_sound_index.is_some());

        state.play_sound_index(1, None);
        state.play_relative(1);
        assert_eq!(state.playback.active_sound_index, Some(2));
        state.play_relative(-1);
        assert_eq!(state.playback.active_sound_index, Some(1));
        state.play_previously_played();
        assert_eq!(state.playback.active_sound_index, Some(2));

        assert_eq!(
            state.play_random(Some(99), None),
            Err(PlayError::CategoryNotFound)
        );
        assert_eq!(
            state.play_from_category(2, 1, None),
            Err(PlayError::CategoryNotFound)
        );
        assert_eq!(
            state.play_from_category(1, 9, None),
            Err(PlayError::OutOfRange)
        );
    }

    #[test]
    fn empty_library_random_returns_empty_error() {
        let mut state = DaemonState::default();
        assert_eq!(state.play_random(None, None), Err(PlayError::Empty));
        assert!(!state.play_sound_index(1, None));
    }

    #[test]
    fn ptt_key_from_config_is_parsed() {
        let mut config = AppConfig::default();
        assert_eq!(DaemonState::new(config.clone()).ptt.key(), None);
        config.hotkeys.ptt_key = Some("F13".to_string());
        let state = DaemonState::new(config);
        assert_eq!(state.ptt.key(), Some(0x7C));
        assert_eq!(state.ptt.mode(), PttMode::PressAndHold);
        assert!(!state.ptt.is_held());
    }

    #[test]
    fn ptt_engagement_follows_mic_routed_playback() {
        let mut state = DaemonState::with_library(
            AppConfig::default(),
            vec![sound(1, "a", None), sound(2, "b", None)],
            Vec::new(),
        );
        let driver = MockPttDriver::new();
        let log = driver.clone();
        state.ptt = PttController::with_key(Box::new(driver), 0x76, PttMode::PressAndHold);

        // Speakers-only playback never engages PTT.
        assert!(state.play_sound_index(1, Some(RoutingTarget::SpeakersOnly)));
        assert!(log.events().is_empty());
        assert!(!state.ptt.is_held());

        // Mic-routed playback presses PTT once and keeps it held across mic replays.
        assert!(state.play_sound_index(1, Some(RoutingTarget::MicOnly)));
        assert!(state.ptt.is_held());
        assert!(state.play_sound_index(2, Some(RoutingTarget::MicAndSpeakers)));
        assert_eq!(log.events(), vec![PttEvent::KeyDown(0x76)]);

        // Switching to speakers-only releases PTT.
        assert!(state.play_sound_index(2, Some(RoutingTarget::SpeakersOnly)));
        assert!(!state.ptt.is_held());
        assert_eq!(
            log.events(),
            vec![PttEvent::KeyDown(0x76), PttEvent::KeyUp(0x76)]
        );

        // Stopping releases an engaged PTT key.
        assert!(state.play_sound_index(1, Some(RoutingTarget::MicAndSpeakers)));
        state.stop_playback();
        assert!(!state.ptt.is_held());
        assert_eq!(
            log.events(),
            vec![
                PttEvent::KeyDown(0x76),
                PttEvent::KeyUp(0x76),
                PttEvent::KeyDown(0x76),
                PttEvent::KeyUp(0x76),
            ]
        );

        // Dropping the daemon while PTT is held releases the key.
        assert!(state.play_sound_index(1, Some(RoutingTarget::MicOnly)));
        drop(state);
        let events = log.events();
        assert_eq!(events.last(), Some(&PttEvent::KeyUp(0x76)));
    }

    #[test]
    fn stored_profile_keys_are_uploaded_when_deck_attaches() {
        use deckpad_core::deck::{DeckDeviceKind, DeckPage, DeckProfile};
        use deckpad_streamdeck::MemoryTransport;
        use deckpad_streamdeck::manager::ConnectedDeck;

        let mut state = DaemonState::with_library(
            AppConfig::default(),
            vec![sound(1, "One", None)],
            Vec::new(),
        );
        let sound_id = state.sounds[0].id;
        let mut keys = std::collections::BTreeMap::new();
        keys.insert(
            0,
            DeckKey {
                visual: KeyVisual {
                    label: "One".into(),
                    ..KeyVisual::default()
                },
                action: DeckAction::PlaySound {
                    sound_id,
                    routing: None,
                },
            },
        );
        state.deck_store.profiles.push(DeckProfile {
            id: uuid::Uuid::new_v4(),
            name: "Stored".into(),
            device_kind: DeckDeviceKind::ElgatoMk2,
            pages: vec![DeckPage {
                id: uuid::Uuid::new_v4(),
                name: "Main".into(),
                keys,
                dials: Default::default(),
            }],
        });
        let transport = MemoryTransport::new();
        let probe = transport.clone();
        state
            .decks
            .connect_deck(
                ConnectedDeck {
                    id: "mk2-1".into(),
                    serial: None,
                    kind: DeckDeviceKind::ElgatoMk2,
                    active_page: 0,
                },
                Box::new(transport),
                DeckProfile {
                    id: uuid::Uuid::new_v4(),
                    name: "Empty".into(),
                    device_kind: DeckDeviceKind::ElgatoMk2,
                    pages: vec![DeckPage {
                        id: uuid::Uuid::new_v4(),
                        name: "Main".into(),
                        keys: Default::default(), dials: Default::default()
                    }],
                },
            )
            .unwrap();

        state.apply_stored_profile_for_deck("mk2-1");
        state.upload_configured_keys_if_present("mk2-1");
        let reports = probe.take_written_reports();
        assert!(!reports.is_empty());
        assert!(
            reports
                .iter()
                .any(|report| report.len() == 1024 && report[2] == 0),
            "expected key 0 image reports, got {} reports",
            reports.len()
        );
    }

    #[test]
    fn deck_playback_state_only_marks_key_bound_to_active_sound() {
        let mut state = DaemonState::with_library(
            AppConfig::default(),
            vec![sound(1, "One", None), sound(2, "Two", None)],
            Vec::new(),
        );
        let first_id = state.sounds[0].id;
        let second_id = state.sounds[1].id;
        let key_for = |sound_id| DeckKey {
            visual: KeyVisual::default(),
            action: DeckAction::PlaySound {
                sound_id,
                routing: None,
            },
        };
        let first_key = key_for(first_id);
        let second_key = key_for(second_id);

        let idle = state.deck_playback_state_for_key(Some(&first_key));
        assert!(!idle.active);
        assert!(!idle.muted);
        assert_eq!(idle.progress, 0.0);

        assert!(state.play_sound_index(1, Some(RoutingTarget::SpeakersOnly)));
        state.playback.position_ms = 250;
        state.playback.duration_ms = 1_000;
        state.mic_muted = true;

        let active = state.deck_playback_state_for_key(Some(&first_key));
        assert!(active.active);
        assert!(active.muted);
        assert!((active.progress - 0.25).abs() < 1e-6);

        for inactive in [
            state.deck_playback_state_for_key(Some(&second_key)),
            state.deck_playback_state_for_key(None),
            state.deck_playback_state_for_key(Some(&DeckKey {
                visual: KeyVisual::default(),
                action: DeckAction::StopAll,
            })),
        ] {
            assert!(!inactive.active);
            assert!(inactive.muted);
            assert_eq!(inactive.progress, 0.0);
        }
    }

    #[test]
    fn hotkey_trigger_dispatches_and_toggles_active_sound() {
        let mut state = DaemonState::with_library(
            AppConfig::default(),
            vec![
                sound_with_hotkey(1, "a", Some("Ctrl+Shift+F1")),
                sound_with_hotkey(2, "b", Some("F2")),
                sound(3, "c", None),
            ],
            Vec::new(),
        );
        let driver = MockPttDriver::new();
        let log = driver.clone();
        state.ptt = PttController::with_key(Box::new(driver), 0x76, PttMode::PressAndHold);

        let f1 = HotkeyBinding::parse("Ctrl+Shift+F1").unwrap();
        let f2 = HotkeyBinding::parse("F2").unwrap();
        let unbound = HotkeyBinding::parse("F4").unwrap();

        assert!(!state.trigger_hotkey(unbound));
        assert_eq!(state.playback.status, PlayStatus::Stopped);

        // Triggering a hotkey starts its sound (default routing hits the mic) and engages PTT.
        assert!(state.trigger_hotkey(f1));
        assert_eq!(state.playback.status, PlayStatus::Playing);
        assert_eq!(state.playback.active_sound_index, Some(1));
        assert_eq!(log.events(), vec![PttEvent::KeyDown(0x76)]);

        // Pressing the active sound's hotkey again stops playback and releases PTT.
        assert!(state.trigger_hotkey(f1));
        assert_eq!(state.playback.status, PlayStatus::Stopped);
        assert_eq!(
            log.events(),
            vec![PttEvent::KeyDown(0x76), PttEvent::KeyUp(0x76)]
        );

        // Another bound hotkey replaces the active sound.
        assert!(state.trigger_hotkey(f1));
        assert!(state.trigger_hotkey(f2));
        assert_eq!(state.playback.status, PlayStatus::Playing);
        assert_eq!(state.playback.active_sound_index, Some(2));

        // With auto_stop_by_hotkey off, pressing the active hotkey replays instead of stopping.
        state.hotkeys.set_auto_stop_by_hotkey(false);
        assert!(state.trigger_hotkey(f2));
        assert_eq!(state.playback.status, PlayStatus::Playing);
        assert_eq!(state.playback.active_sound_index, Some(2));
        state.hotkeys.set_auto_stop_by_hotkey(true);

        // Disabled global hotkeys are ignored.
        state.config.hotkeys.global_hotkeys_enabled = false;
        assert!(!state.trigger_hotkey(f2));
        assert_eq!(state.playback.status, PlayStatus::Playing);
        state.config.hotkeys.global_hotkeys_enabled = true;

        // Removing a sound drops its binding; remaining bindings keep working.
        state.select_sound_index(0);
        assert!(state.remove_selected_sound().is_some());
        assert!(!state.trigger_hotkey(f1));
        assert!(state.trigger_hotkey(f2));
        assert_eq!(state.playback.status, PlayStatus::Stopped);
    }

    fn connect_mock_deck(state: &mut DaemonState, deck_id: &str) {
        use deckpad_core::deck::{DeckDeviceKind, DeckPage, DeckProfile};
        use deckpad_streamdeck::MemoryTransport;
        use deckpad_streamdeck::manager::ConnectedDeck;

        let profile = DeckProfile {
            id: uuid::Uuid::new_v4(),
            name: "Connected".into(),
            device_kind: DeckDeviceKind::ElgatoMk2,
            pages: vec![DeckPage {
                id: uuid::Uuid::new_v4(),
                name: "Main".into(),
                keys: Default::default(), dials: Default::default()
            }],
        };
        state
            .decks
            .connect_deck(
                ConnectedDeck {
                    id: deck_id.into(),
                    serial: None,
                    kind: DeckDeviceKind::ElgatoMk2,
                    active_page: 0,
                },
                Box::new(MemoryTransport::new()),
                profile,
            )
            .unwrap();
    }

    fn mk2_profile(name: &str, label: &str) -> DeckProfile {
        use deckpad_core::deck::{DeckDeviceKind, DeckPage};

        let mut keys = std::collections::BTreeMap::new();
        keys.insert(
            0,
            DeckKey {
                visual: KeyVisual {
                    label: label.into(),
                    ..KeyVisual::default()
                },
                action: DeckAction::StopAll,
            },
        );
        DeckProfile {
            id: uuid::Uuid::new_v4(),
            name: name.into(),
            device_kind: DeckDeviceKind::ElgatoMk2,
            pages: vec![DeckPage {
                id: uuid::Uuid::new_v4(),
                name: "Main".into(),
                keys,
                dials: Default::default(),
            }],
        }
    }

    #[test]
    fn two_same_model_decks_persist_and_restore_their_own_bound_profiles() {
        let dir = std::env::temp_dir().join(format!(
            "deckpad-daemon-bindings-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let decks_path = dir.join("decks.json");

        let mut state = DaemonState::with_library(
            AppConfig::default(),
            vec![sound(1, "One", None)],
            Vec::new(),
        );
        state.decks_path = Some(decks_path.clone());
        connect_mock_deck(&mut state, "mk2-a");
        connect_mock_deck(&mut state, "mk2-b");

        let profile_a = mk2_profile("Profile A", "Alpha");
        let profile_b = mk2_profile("Profile B", "Beta");
        state.sync_deck_profile("mk2-a", profile_a.clone()).unwrap();
        state.sync_deck_profile("mk2-b", profile_b.clone()).unwrap();

        let saved = DeckStore::load_from_file(&decks_path).unwrap();
        assert_eq!(saved.profiles.len(), 2);
        assert_eq!(saved.bindings.get("mk2-a"), Some(&profile_a.id));
        assert_eq!(saved.bindings.get("mk2-b"), Some(&profile_b.id));

        // Simulate a daemon restart: reload decks.json, reconnect both decks in reverse
        // order, and verify each deck restores its own bound profile.
        let mut restarted =
            DaemonState::with_library(AppConfig::default(), Vec::new(), Vec::new());
        restarted.decks_path = Some(decks_path.clone());
        restarted.install_deck_store(DeckStore::load_from_file(&decks_path).unwrap());
        connect_mock_deck(&mut restarted, "mk2-b");
        connect_mock_deck(&mut restarted, "mk2-a");
        restarted.apply_stored_profile_for_deck("mk2-b");
        restarted.apply_stored_profile_for_deck("mk2-a");

        assert_eq!(
            restarted.decks.profile("mk2-a").unwrap().pages[0].keys[&0]
                .visual
                .label,
            "Alpha"
        );
        assert_eq!(
            restarted.decks.profile("mk2-b").unwrap().pages[0].keys[&0]
                .visual
                .label,
            "Beta"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_action_switch_alternates_states_per_key_slot() {
        use deckpad_core::deck::{DeckDeviceKind, DeckPage};

        let mut state = DaemonState::with_library(
            AppConfig::default(),
            vec![sound(1, "Alpha", None), sound(2, "Beta", None)],
            Vec::new(),
        );
        let id_a = state.sounds[0].id;
        let id_b = state.sounds[1].id;

        connect_mock_deck(&mut state, "mk2-sw");
        let mut keys = std::collections::BTreeMap::new();
        keys.insert(
            0,
            DeckKey {
                visual: KeyVisual::default(),
                action: DeckAction::MultiActionSwitch {
                    state_a: vec![
                        DeckAction::PlaySound {
                            sound_id: id_a,
                            routing: None,
                        },
                        DeckAction::ToggleMicMute,
                    ],
                    state_b: vec![
                        DeckAction::PlaySound {
                            sound_id: id_b,
                            routing: None,
                        },
                        DeckAction::ToggleMicMute,
                    ],
                },
            },
        );
        keys.insert(
            1,
            DeckKey {
                visual: KeyVisual::default(),
                action: DeckAction::MultiActionSwitch {
                    state_a: vec![DeckAction::SetRouting(RoutingTarget::MicOnly)],
                    state_b: vec![DeckAction::SetRouting(RoutingTarget::SpeakersOnly)],
                },
            },
        );
        state
            .sync_deck_profile(
                "mk2-sw",
                DeckProfile {
                    id: uuid::Uuid::new_v4(),
                    name: "Switch".into(),
                    device_kind: DeckDeviceKind::ElgatoMk2,
                    pages: vec![DeckPage {
                        id: uuid::Uuid::new_v4(),
                        name: "Main".into(),
                        keys,
                        dials: Default::default(),
                    }],
                },
            )
            .unwrap();

        // Press 1 on key 0 -> state_a (plays sound 1, mutes mic)
        state.trigger_deck_key("mk2-sw", 0).unwrap();
        assert_eq!(state.playback.active_sound_id, Some(id_a));
        assert!(state.mic_muted);

        // Press 1 on key 1 -> independent toggle state (state_a -> MicOnly)
        state.trigger_deck_key("mk2-sw", 1).unwrap();
        assert_eq!(state.routing, RoutingTarget::MicOnly);

        // Press 2 on key 0 -> state_b (plays sound 2, unmutes mic)
        state.trigger_deck_key("mk2-sw", 0).unwrap();
        assert_eq!(state.playback.active_sound_id, Some(id_b));
        assert!(!state.mic_muted);

        // Press 3 on key 0 -> back to state_a
        state.trigger_deck_key("mk2-sw", 0).unwrap();
        assert_eq!(state.playback.active_sound_id, Some(id_a));
        assert!(state.mic_muted);

        // Press 2 on key 1 -> state_b (SpeakersOnly)
        state.trigger_deck_key("mk2-sw", 1).unwrap();
        assert_eq!(state.routing, RoutingTarget::SpeakersOnly);
    }

    #[test]
    fn random_action_executes_a_valid_sub_action() {
        use deckpad_core::deck::{DeckDeviceKind, DeckPage};

        let mut state = DaemonState::with_library(
            AppConfig::default(),
            vec![
                sound(1, "One", None),
                sound(2, "Two", None),
                sound(3, "Three", None),
            ],
            Vec::new(),
        );
        let ids: Vec<SoundId> = state.sounds.iter().map(|s| s.id).collect();
        connect_mock_deck(&mut state, "mk2-rand");

        let mut keys = std::collections::BTreeMap::new();
        keys.insert(
            0,
            DeckKey {
                visual: KeyVisual::default(),
                action: DeckAction::RandomAction {
                    actions: ids
                        .iter()
                        .map(|&sound_id| DeckAction::PlaySound {
                            sound_id,
                            routing: None,
                        })
                        .collect(),
                },
            },
        );
        keys.insert(
            1,
            DeckKey {
                visual: KeyVisual::default(),
                action: DeckAction::RandomAction {
                    actions: Vec::new(),
                },
            },
        );
        state
            .sync_deck_profile(
                "mk2-rand",
                DeckProfile {
                    id: uuid::Uuid::new_v4(),
                    name: "Random".into(),
                    device_kind: DeckDeviceKind::ElgatoMk2,
                    pages: vec![DeckPage {
                        id: uuid::Uuid::new_v4(),
                        name: "Main".into(),
                        keys,
                        dials: Default::default(),
                    }],
                },
            )
            .unwrap();

        // Empty random action is a safe no-op.
        state.trigger_deck_key("mk2-rand", 1).unwrap();
        assert_eq!(state.playback.status, PlayStatus::Stopped);

        // Non-empty random action picks one of the configured sounds.
        for _ in 0..10 {
            state.trigger_deck_key("mk2-rand", 0).unwrap();
            assert_eq!(state.playback.status, PlayStatus::Playing);
            let active = state.playback.active_sound_id.unwrap();
            assert!(ids.contains(&active), "unexpected sound id: {active:?}");
        }
    }

    #[test]
    fn set_brightness_and_sleep_deck_blank_and_wake_on_next_press() {
        use deckpad_core::deck::{DeckDeviceKind, DeckPage};
        use deckpad_streamdeck::MemoryTransport;
        use deckpad_streamdeck::manager::ConnectedDeck;

        let mut state = DaemonState::default();
        let transport = MemoryTransport::new();
        let probe = transport.clone();

        let mut keys = std::collections::BTreeMap::new();
        keys.insert(
            0,
            DeckKey {
                visual: KeyVisual::default(),
                action: DeckAction::SetBrightness { percent: 65 },
            },
        );
        keys.insert(
            1,
            DeckKey {
                visual: KeyVisual::default(),
                action: DeckAction::SleepDeck,
            },
        );
        keys.insert(
            2,
            DeckKey {
                visual: KeyVisual::default(),
                action: DeckAction::ToggleMicMute,
            },
        );
        state
            .decks
            .connect_deck(
                ConnectedDeck {
                    id: "mk2-sleep".into(),
                    serial: None,
                    kind: DeckDeviceKind::ElgatoMk2,
                    active_page: 0,
                },
                Box::new(transport),
                DeckProfile {
                    id: uuid::Uuid::new_v4(),
                    name: "Sleep".into(),
                    device_kind: DeckDeviceKind::ElgatoMk2,
                    pages: vec![DeckPage {
                        id: uuid::Uuid::new_v4(),
                        name: "Main".into(),
                        keys,
                        dials: Default::default(),
                    }],
                },
            )
            .unwrap();

        // Key 0 sets brightness to 65%.
        state.trigger_deck_key("mk2-sleep", 0).unwrap();
        assert_eq!(state.deck_brightness.get("mk2-sleep"), Some(&65));
        assert!(!state.is_deck_sleeping("mk2-sleep"));
        let features = probe.take_written_feature_reports();
        assert!(features.iter().any(|r| r.len() >= 3 && r[0] == 0x03 && r[1] == 0x08 && r[2] == 65));

        // Key 1 puts the deck to sleep (brightness 0) and remembers 65%.
        state.trigger_deck_key("mk2-sleep", 1).unwrap();
        assert!(state.is_deck_sleeping("mk2-sleep"));
        assert_eq!(state.deck_brightness.get("mk2-sleep"), Some(&0));
        let features = probe.take_written_feature_reports();
        assert!(features.iter().any(|r| r.len() >= 3 && r[0] == 0x03 && r[1] == 0x08 && r[2] == 0));

        // KeyRelease of the sleep key must NOT wake the deck.
        state
            .handle_deck_input("mk2-sleep", DeckInput::KeyRelease { key_index: 1 })
            .unwrap();
        assert!(state.is_deck_sleeping("mk2-sleep"));

        // Next KeyPress wakes the deck back to 65% and swallows key 2's ToggleMicMute action.
        assert!(!state.mic_muted);
        let wake_events = state
            .handle_deck_input("mk2-sleep", DeckInput::KeyPress { key_index: 2 })
            .unwrap();
        assert!(wake_events.is_empty());
        assert!(!state.is_deck_sleeping("mk2-sleep"));
        assert_eq!(state.deck_brightness.get("mk2-sleep"), Some(&65));
        assert!(!state.mic_muted, "wake press must not fire key action");
        let features = probe.take_written_feature_reports();
        assert!(features.iter().any(|r| r.len() >= 3 && r[0] == 0x03 && r[1] == 0x08 && r[2] == 65));

        // Subsequent press on key 2 executes normally.
        state.trigger_deck_key("mk2-sleep", 2).unwrap();
        assert!(state.mic_muted);
    }

    #[test]
    fn stream_deck_plus_dials_and_touch_tap_execute_active_page_bindings() {
        use deckpad_core::deck::{DeckDeviceKind, DeckPage};
        use deckpad_streamdeck::MemoryTransport;
        use deckpad_streamdeck::manager::ConnectedDeck;

        let mut state = DaemonState::with_library(
            AppConfig::default(),
            vec![sound(1, "Airhorn", None)],
            Vec::new(),
        );
        let sound_id = state.sounds[0].id;
        state.set_master_volume_db(-10.0);

        let mut dials = std::collections::BTreeMap::new();
        dials.insert(
            0,
            DialBinding {
                label: "Volume".into(),
                turn_cw: Some(Box::new(DeckAction::AdjustVolume { delta_db: 2.0 })),
                turn_ccw: Some(Box::new(DeckAction::AdjustVolume { delta_db: -2.0 })),
                press: Some(Box::new(DeckAction::ToggleMicMute)),
                touch_tap: Some(Box::new(DeckAction::PlaySound {
                    sound_id,
                    routing: None,
                })),
            },
        );
        dials.insert(
            3,
            DialBinding {
                label: "Stop".into(),
                turn_cw: None,
                turn_ccw: None,
                press: None,
                touch_tap: Some(Box::new(DeckAction::StopAll)),
            },
        );

        state
            .decks
            .connect_deck(
                ConnectedDeck {
                    id: "plus-1".into(),
                    serial: None,
                    kind: DeckDeviceKind::ElgatoPlus,
                    active_page: 0,
                },
                Box::new(MemoryTransport::new()),
                DeckProfile {
                    id: uuid::Uuid::new_v4(),
                    name: "Plus".into(),
                    device_kind: DeckDeviceKind::ElgatoPlus,
                    pages: vec![DeckPage {
                        id: uuid::Uuid::new_v4(),
                        name: "Main".into(),
                        keys: Default::default(),
                        dials,
                    }],
                },
            )
            .unwrap();

        // Rotate dial 0 CW by +2 detents -> +4.0 dB
        state
            .handle_deck_input(
                "plus-1",
                DeckInput::DialRotate {
                    dial_index: 0,
                    delta: 2,
                },
            )
            .unwrap();
        assert!((state.master_volume_db - (-6.0)).abs() < 1e-4);

        // Rotate dial 0 CCW by -1 detent -> -2.0 dB
        state
            .handle_deck_input(
                "plus-1",
                DeckInput::DialRotate {
                    dial_index: 0,
                    delta: -1,
                },
            )
            .unwrap();
        assert!((state.master_volume_db - (-8.0)).abs() < 1e-4);

        // Press dial 0 -> ToggleMicMute
        assert!(!state.mic_muted);
        state
            .handle_deck_input("plus-1", DeckInput::DialPress { dial_index: 0 })
            .unwrap();
        assert!(state.mic_muted);

        // Touch tap in dial 0 zone (x=100 in 0..200) -> PlaySound
        state
            .handle_deck_input(
                "plus-1",
                DeckInput::TouchTap {
                    x: 100,
                    y: 50,
                    long: false,
                },
            )
            .unwrap();
        assert_eq!(state.playback.status, PlayStatus::Playing);
        assert_eq!(state.playback.active_sound_id, Some(sound_id));

        // Touch tap in dial 3 zone (x=720 in 600..800) -> StopAll
        state
            .handle_deck_input(
                "plus-1",
                DeckInput::TouchTap {
                    x: 720,
                    y: 50,
                    long: false,
                },
            )
            .unwrap();
        assert_eq!(state.playback.status, PlayStatus::Stopped);
    }

    #[test]
    fn plugin_action_key_forwards_trigger_to_attached_plugin_runtime() {
        use crate::plugin_bridge::MockPluginRuntime;
        use deckpad_core::deck::{DeckDeviceKind, DeckPage};

        let mut state = DaemonState::default();
        let mock = MockPluginRuntime::new();
        state.set_plugin_runtime(Box::new(mock.clone()));
        connect_mock_deck(&mut state, "mk2-plug");

        let mut keys = std::collections::BTreeMap::new();
        keys.insert(
            3,
            DeckKey {
                visual: KeyVisual::default(),
                action: DeckAction::PluginAction {
                    uuid: "com.elgato.wavelink.mute".into(),
                    name: "Wave Link Mute".into(),
                    settings: serde_json::json!({ "channel": "Game" }),
                },
            },
        );
        state
            .sync_deck_profile(
                "mk2-plug",
                DeckProfile {
                    id: uuid::Uuid::new_v4(),
                    name: "Plugins".into(),
                    device_kind: DeckDeviceKind::ElgatoMk2,
                    pages: vec![DeckPage {
                        id: uuid::Uuid::new_v4(),
                        name: "Main".into(),
                        keys,
                        dials: Default::default(),
                    }],
                },
            )
            .unwrap();

        state.trigger_deck_key("mk2-plug", 3).unwrap();
        let triggered = mock.triggered_actions();
        assert_eq!(triggered.len(), 1);
        assert_eq!(triggered[0].action_uuid, "com.elgato.wavelink.mute");
        assert_eq!(triggered[0].context, "mk2-plug:0:3");
        assert_eq!(triggered[0].settings, serde_json::json!({ "channel": "Game" }));
        assert!(!triggered[0].is_key_up);
    }
}
