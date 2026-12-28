use crate::sound::{PlaybackMode, RoutingTarget};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to parse TOML configuration: {0}")]
    TomlParse(#[from] toml::de::Error),
    #[error("failed to serialize TOML configuration: {0}")]
    TomlSerialize(#[from] toml::ser::Error),
    #[error("configuration file I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Platform default location for `config.toml`:
/// `%APPDATA%\DeckPad\config.toml` on Windows,
/// `$XDG_CONFIG_HOME/deckpad/config.toml` or `~/.config/deckpad/config.toml` on Linux,
/// `~/Library/Application Support/DeckPad/config.toml` on macOS.
pub fn default_config_path() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .map(|base| PathBuf::from(base).join("DeckPad").join("config.toml"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("DeckPad")
                .join("config.toml")
        })
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
        Some(base.join("deckpad").join("config.toml"))
    }
    #[cfg(not(any(windows, unix)))]
    {
        None
    }
}

/// How DeckPad runs its audio & Stream Deck engine (`deckpad-daemon`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeMode {
    /// Start the audio/hardware engine automatically with the DeckPad GUI and stop it on exit.
    #[default]
    AppManaged,
    /// Run the audio/hardware engine as an independent headless background service that stays
    /// active even after closing the DeckPad GUI window.
    HeadlessService,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RuntimeConfig {
    #[serde(default)]
    pub mode: RuntimeMode,
    /// Hide the desktop window to the native system tray when closing/minimizing instead of quitting.
    #[serde(default)]
    pub minimize_to_tray: bool,
}

/// Persistent user configuration (`config.toml`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub runtime: RuntimeConfig,
    pub audio: AudioConfig,
    pub hotkeys: HotkeyConfig,
    pub obs: ObsConfig,
    pub compatibility: CompatibilityConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioConfig {
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    /// Optional secondary playback device (e.g. Elgato Wave Link channel or VB-Cable Input)
    /// that receives mic-routed soundboard audio in parallel with `output_device`.
    #[serde(default)]
    pub mic_output_device: Option<String>,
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
            runtime: RuntimeConfig::default(),
            audio: AudioConfig {
                input_device: None,
                output_device: None,
                mic_output_device: None,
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

    pub fn load_from_file(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let input = std::fs::read_to_string(path)?;
        Self::from_toml(&input)
    }

    /// Writes the config as TOML, creating missing parent directories.
    pub fn save_to_file(&self, path: impl AsRef<Path>) -> Result<(), ConfigError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, self.to_toml()?)?;
        Ok(())
    }

    /// Loads the config file, returning defaults only when the file does not exist.
    pub fn load_or_default(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(input) => Self::from_toml(&input),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("deckpad-core-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn default_config_round_trips_toml() {
        let cfg = AppConfig::default();
        let encoded = cfg.to_toml().expect("serialize default config");
        let decoded = AppConfig::from_toml(&encoded).expect("parse default config");
        assert_eq!(cfg, decoded);
    }

    #[test]
    fn save_and_load_from_file_round_trips() {
        let dir = temp_dir("config-roundtrip");
        let path = dir.join("nested").join("DeckPad").join("config.toml");
        let mut cfg = AppConfig::default();
        cfg.obs.port = 4460;
        cfg.hotkeys.ptt_key = Some("F13".to_string());

        cfg.save_to_file(&path).expect("save config");
        assert!(path.is_file());
        assert_eq!(AppConfig::load_from_file(&path).expect("load config"), cfg);

        std::fs::remove_dir_all(&dir).expect("clean temp dir");
    }

    #[test]
    fn load_or_default_returns_default_when_missing() {
        let dir = temp_dir("config-missing");
        let path = dir.join("config.toml");

        assert_eq!(
            AppConfig::load_or_default(&path).expect("default config"),
            AppConfig::default()
        );
        assert!(!path.exists());

        std::fs::remove_dir_all(&dir).expect("clean temp dir");
    }

    #[test]
    fn load_or_default_loads_existing_and_rejects_corrupt() {
        let dir = temp_dir("config-existing");
        let path = dir.join("config.toml");
        let mut cfg = AppConfig::default();
        cfg.audio.master_volume_db = -3.5;
        cfg.save_to_file(&path).expect("save config");

        assert_eq!(AppConfig::load_or_default(&path).expect("load config"), cfg);

        std::fs::write(&path, "not = [valid").expect("write corrupt config");
        assert!(matches!(
            AppConfig::load_or_default(&path),
            Err(ConfigError::TomlParse(_))
        ));

        std::fs::remove_dir_all(&dir).expect("clean temp dir");
    }

    #[test]
    fn default_config_path_matches_platform() {
        let Some(path) = default_config_path() else {
            return;
        };
        let path = path.to_string_lossy();
        #[cfg(windows)]
        assert!(path.ends_with(r"DeckPad\config.toml"), "got {path}");
        #[cfg(target_os = "macos")]
        assert!(
            path.ends_with("Library/Application Support/DeckPad/config.toml"),
            "got {path}"
        );
        #[cfg(all(unix, not(target_os = "macos")))]
        assert!(path.ends_with("deckpad/config.toml"), "got {path}");
    }
}
