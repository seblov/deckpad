use crate::sound::{PlaybackMode, RoutingTarget};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to parse TOML configuration: {0}")]
    TomlParse(#[from] toml::de::Error),
    #[error("failed to serialize TOML configuration: {0}")]
    TomlSerialize(#[from] toml::ser::Error),
}

/// Persistent user configuration (`config.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppConfig {
    pub audio: AudioConfig,
    pub hotkeys: HotkeyConfig,
    pub obs: ObsConfig,
    pub compatibility: CompatibilityConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioConfig {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub default_routing: RoutingTarget,
    pub playback_mode: PlaybackMode,
    pub mute_mic_during_playback: bool,
    pub master_volume_db: f32,
    pub auto_normalize_db: Option<f32>,
    /// On Windows, prefer the native APO; if unavailable, fall back to virtual-device/WASAPI.
    pub windows_allow_virtual_fallback: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HotkeyConfig {
    pub global_hotkeys_enabled: bool,
    pub stop_all_hotkey: Option<String>,
    /// Optional Push-to-Talk key automatically held while a sound is routed to the mic.
    pub ptt_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObsConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub password: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompatibilityConfig {
    /// Expose Soundpad-compatible Remote Control pipe (`\\.\pipe\sp_remote_control` on Windows).
    pub soundpad_remote_control_enabled: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            audio: AudioConfig {
                input_device: None,
                output_device: None,
                default_routing: RoutingTarget::MicAndSpeakers,
                playback_mode: PlaybackMode::StopPrevious,
                mute_mic_during_playback: false,
                master_volume_db: 0.0,
                auto_normalize_db: Some(-14.0),
                windows_allow_virtual_fallback: true,
            },
            hotkeys: HotkeyConfig {
                global_hotkeys_enabled: true,
                stop_all_hotkey: None,
                ptt_key: None,
            },
            obs: ObsConfig {
                enabled: false,
                host: "127.0.0.1".to_string(),
                port: 4455,
                password: None,
            },
            compatibility: CompatibilityConfig {
                soundpad_remote_control_enabled: true,
            },
        }
    }
}

impl AppConfig {
    pub fn from_toml(input: &str) -> Result<Self, ConfigError> {
        Ok(toml::from_str(input)?)
    }

    pub fn to_toml(&self) -> Result<String, ConfigError> {
        Ok(toml::to_string_pretty(self)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_round_trips_toml() {
        let cfg = AppConfig::default();
        let encoded = cfg.to_toml().expect("serialize default config");
        let decoded = AppConfig::from_toml(&encoded).expect("parse default config");
        assert_eq!(cfg, decoded);
    }
}
