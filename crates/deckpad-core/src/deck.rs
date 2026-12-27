use crate::sound::{CategoryId, RoutingTarget, SoundId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use uuid::Uuid;

/// Supported physical Elgato Stream Deck models plus virtual in-app decks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeckDeviceKind {
    ElgatoMini,
    ElgatoOriginal,
    ElgatoMk2,
    ElgatoXl,
    ElgatoPlus,
    ElgatoNeo,
    ElgatoPedal,
    Virtual { rows: u8, cols: u8 },
}

impl DeckDeviceKind {
    /// Grid dimensions `(rows, cols)` for LCD/physical keys.
    pub fn grid_size(self) -> (u8, u8) {
        match self {
            Self::ElgatoMini => (2, 3),
            Self::ElgatoOriginal | Self::ElgatoMk2 => (3, 5),
            Self::ElgatoXl => (4, 8),
            Self::ElgatoPlus | Self::ElgatoNeo => (2, 4),
            Self::ElgatoPedal => (1, 3),
            Self::Virtual { rows, cols } => (rows, cols),
        }
    }

    pub fn key_count(self) -> usize {
        let (r, c) = self.grid_size();
        usize::from(r) * usize::from(c)
    }

    pub fn has_dials(self) -> bool {
        matches!(self, Self::ElgatoPlus)
    }
}

/// Visual representation rendered to a Stream Deck LCD key or in-app button.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct KeyVisual {
    pub label: String,
    pub icon_path: Option<PathBuf>,
    pub background_hex: Option<String>,
    pub text_color_hex: Option<String>,
    pub show_progress: bool,
}

/// Action executed when a Stream Deck or virtual grid key is pressed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum DeckAction {
    // Soundboard actions
    PlaySound {
        sound_id: SoundId,
        routing: Option<RoutingTarget>,
    },
    StopAll,
    TogglePause,
    ToggleMicMute,
    SetRouting(RoutingTarget),
    SelectCategory(CategoryId),
    AdjustVolume {
        delta_db: f32,
    },

    // Deck navigation
    SwitchPage {
        page_index: usize,
    },
    OpenFolder {
        folder_id: Uuid,
    },
    NavigateBack,

    // General Stream Deck actions
    SendHotkey {
        chord: String,
    },
    RunCommand {
        program: String,
        args: Vec<String>,
    },
    OpenUrl {
        url: String,
    },
    TypeText {
        text: String,
        #[serde(default)]
        press_enter: bool,
    },
    Delay {
        millis: u64,
    },
    MultiAction {
        actions: Vec<DeckAction>,
    },
    /// Toggle between two action sequences on alternating presses (`routine2`).
    MultiActionSwitch {
        state_a: Vec<DeckAction>,
        state_b: Vec<DeckAction>,
    },
    /// Execute one randomly chosen sub-action (`multiactions.random`).
    RandomAction {
        actions: Vec<DeckAction>,
    },
    /// Set hardware Stream Deck LCD brightness (`0..=100`).
    SetBrightness {
        percent: u8,
    },
    /// Blank Stream Deck LCDs until the next physical key press (`system.sleep`).
    SleepDeck,
    MediaControl(MediaKey),
    Obs(ObsAction),
    /// Preserves any third-party Elgato Stream Deck plugin action across profile import/export.
    PluginAction {
        uuid: String,
        name: String,
        #[serde(default)]
        settings: serde_json::Value,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaKey {
    PlayPause,
    NextTrack,
    PrevTrack,
    VolumeUp,
    VolumeDown,
    Mute,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ObsAction {
    SwitchScene { scene: String },
    ToggleSource { scene: String, source: String },
    ToggleMute { input: String },
    ToggleRecord,
    ToggleStream,
}

/// Single key binding on a deck page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeckKey {
    pub visual: KeyVisual,
    pub action: DeckAction,
}

/// Rotary dial + touchstrip binding for Stream Deck+ encoders (indices 0..4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DialBinding {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub turn_cw: Option<Box<DeckAction>>,
    #[serde(default)]
    pub turn_ccw: Option<Box<DeckAction>>,
    #[serde(default)]
    pub press: Option<Box<DeckAction>>,
    #[serde(default)]
    pub touch_tap: Option<Box<DeckAction>>,
}

/// A single page of keys within a profile.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DeckPage {
    pub id: Uuid,
    pub name: String,
    /// Map of 0-based key index -> key configuration.
    pub keys: BTreeMap<usize, DeckKey>,
    /// Map of 0-based rotary dial index -> encoder configuration (Stream Deck+).
    #[serde(default)]
    pub dials: BTreeMap<usize, DialBinding>,
}

/// A named deck profile shared between physical Stream Decks and virtual in-app grids.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeckProfile {
    pub id: Uuid,
    pub name: String,
    pub device_kind: DeckDeviceKind,
    pub pages: Vec<DeckPage>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hardware_grid_dimensions_match_elgato_specs() {
        assert_eq!(DeckDeviceKind::ElgatoMini.key_count(), 6);
        assert_eq!(DeckDeviceKind::ElgatoMk2.key_count(), 15);
        assert_eq!(DeckDeviceKind::ElgatoXl.key_count(), 32);
        assert_eq!(DeckDeviceKind::ElgatoPlus.key_count(), 8);
        assert!(DeckDeviceKind::ElgatoPlus.has_dials());
        assert!(!DeckDeviceKind::ElgatoMk2.has_dials());
        assert_eq!(
            DeckDeviceKind::Virtual { rows: 4, cols: 6 }.key_count(),
            24
        );
    }
}
