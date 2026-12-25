use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use uuid::Uuid;

/// Unique identifier for a sound entry in the library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SoundId(pub Uuid);

impl SoundId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for SoundId {
    fn default() -> Self {
        Self::new()
    }
}

/// Unique identifier for a category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CategoryId(pub Uuid);

impl CategoryId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for CategoryId {
    fn default() -> Self {
        Self::new()
    }
}

/// Where soundboard playback is routed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RoutingTarget {
    #[default]
    MicAndSpeakers,
    MicOnly,
    SpeakersOnly,
}

/// How new playback interacts with currently playing sounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PlaybackMode {
    #[default]
    StopPrevious,
    Overlap,
    Loop,
    Queue,
}

/// Non-destructive per-sound DSP & trim settings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SoundEdit {
    /// Custom gain adjustment in decibels.
    pub gain_db: f32,
    /// Optional auto-normalization target (dB / LUFS, refined during RE Phase 1).
    pub normalize_target_db: Option<f32>,
    /// Trim start offset in milliseconds.
    pub trim_start_ms: Option<u64>,
    /// Trim end offset in milliseconds.
    pub trim_end_ms: Option<u64>,
    /// Fade-in duration in milliseconds.
    pub fade_in_ms: u32,
    /// Fade-out duration in milliseconds.
    pub fade_out_ms: u32,
}

impl Default for SoundEdit {
    fn default() -> Self {
        Self {
            gain_db: 0.0,
            normalize_target_db: None,
            trim_start_ms: None,
            trim_end_ms: None,
            fade_in_ms: 0,
            fade_out_ms: 0,
        }
    }
}

/// A single sound clip in the DeckPad library.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SoundEntry {
    pub id: SoundId,
    /// 1-based Soundpad-compatible index for Remote Control API & `.spl` interop.
    pub index: u32,
    pub title: String,
    pub path: PathBuf,
    pub duration_ms: Option<u64>,
    pub hotkey: Option<String>,
    pub category_id: Option<CategoryId>,
    pub edit: SoundEdit,
}

/// A logical folder/category of sounds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    pub id: CategoryId,
    pub name: String,
    pub parent_id: Option<CategoryId>,
}
