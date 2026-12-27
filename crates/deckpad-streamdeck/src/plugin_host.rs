//! Elgato Stream Deck `.sdPlugin` discovery, manifest parsing, `.streamDeckPlugin`
//! installation, and live localhost WebSocket plugin host (SDK v2 / v3).

use deckpad_core::ipc::{IpcPluginAction, IpcPluginInfo, IpcPluginKeyState};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::net::{TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use thiserror::Error;
use tungstenite::Message;
use zip::ZipArchive;

/// Magic header prefix used by Elgato Stream Deck 7.x Marketplace encrypted manifests.
pub const ELGATO_ENCRYPTED_MAGIC: &[u8] = b"ELGATO";

#[derive(Debug, Error)]
pub enum PluginError {
    #[error("plugin I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid plugin manifest JSON in {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("plugin directory does not contain manifest.json: {0}")]
    MissingManifest(PathBuf),
    #[error("Elgato Marketplace encrypted manifest (ELGATO header): {0}")]
    EncryptedManifest(PathBuf),
    #[error("invalid plugin bundle: {0}")]
    InvalidBundle(String),
    #[error("unsafe path traversal detected in archive entry: {0}")]
    PathTraversal(String),
    #[error("invalid plugin archive: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("plugin not found: {0}")]
    PluginNotFound(String),
    #[error("plugin '{plugin_id}' cannot be started: {reason}")]
    PluginNotRunnable { plugin_id: String, reason: String },
    #[error("plugin '{0}' is already running")]
    PluginAlreadyRunning(String),
    #[error("plugin host error: {0}")]
    HostError(String),
}

/// Optional `Nodejs` runtime configuration block in SDK v3 `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PluginNodejsConfig {
    #[serde(rename = "Version", default)]
    pub version: Option<String>,
    #[serde(rename = "Debug", default)]
    pub debug: Option<String>,
}

/// Visual state entry inside an action's `States` array in `manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct PluginStateManifest {
    #[serde(rename = "Image", default)]
    pub image: Option<String>,
    #[serde(rename = "MultiActionImage", default)]
    pub multi_action_image: Option<String>,
    #[serde(rename = "Name", default)]
    pub name: Option<String>,
    #[serde(rename = "Title", default)]
    pub title: Option<String>,
    #[serde(rename = "ShowTitle", default)]
    pub show_title: Option<bool>,
    #[serde(rename = "TitleColor", default)]
    pub title_color: Option<String>,
    #[serde(rename = "TitleAlignment", default)]
    pub title_alignment: Option<String>,
    #[serde(rename = "FontSize", default)]
    pub font_size: Option<String>,
}

/// One action definition from a `.sdPlugin` `manifest.json` `Actions[]` array.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginActionManifest {
    #[serde(rename = "UUID")]
    pub uuid: String,
    #[serde(rename = "Name", default)]
    pub name: String,
    #[serde(rename = "Tooltip", default)]
    pub tooltip: Option<String>,
    #[serde(rename = "Icon", default)]
    pub icon: Option<String>,
    #[serde(rename = "Controllers", default)]
    pub controllers: Vec<String>,
    #[serde(rename = "States", default)]
    pub states: Vec<PluginStateManifest>,
    #[serde(rename = "Encoder", default)]
    pub encoder: Option<Value>,
    #[serde(rename = "SupportedInMultiActions", default = "default_true")]
    pub supported_in_multi_actions: bool,
}

fn default_true() -> bool {
    true
}

fn default_sdk_version() -> u32 {
    2
}

/// Parsed Elgato Stream Deck SDK v2 / v3 `manifest.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginManifest {
    #[serde(rename = "UUID", default)]
    pub uuid: String,
    #[serde(rename = "Name", default)]
    pub name: String,
    #[serde(rename = "Author", default)]
    pub author: String,
    #[serde(rename = "Version", default)]
    pub version: String,
    #[serde(rename = "Description", default)]
    pub description: String,
    #[serde(rename = "Category", default)]
    pub category: Option<String>,
    #[serde(rename = "Icon", default)]
    pub icon: Option<String>,
    #[serde(rename = "CodePath", default)]
    pub code_path: Option<String>,
    #[serde(rename = "CodePathWin", default)]
    pub code_path_win: Option<String>,
    #[serde(rename = "CodePathMac", default)]
    pub code_path_mac: Option<String>,
    #[serde(rename = "Nodejs", default)]
    pub nodejs: Option<PluginNodejsConfig>,
    #[serde(rename = "SDKVersion", default = "default_sdk_version")]
    pub sdk_version: u32,
    #[serde(rename = "PropertyInspectorPath", default)]
    pub property_inspector_path: Option<String>,
    #[serde(rename = "Actions", default)]
    pub actions: Vec<PluginActionManifest>,
}

impl PluginManifest {
    /// Resolves the platform-appropriate entry point relative path from `manifest.json`.
    pub fn platform_code_path(&self) -> Option<&str> {
        #[cfg(windows)]
        {
            self.code_path_win
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| self.code_path.as_deref().filter(|s| !s.trim().is_empty()))
        }
        #[cfg(target_os = "macos")]
        {
            self.code_path_mac
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| self.code_path.as_deref().filter(|s| !s.trim().is_empty()))
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            self.code_path
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    self.code_path_mac
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                })
                .or_else(|| {
                    self.code_path_win
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                })
        }
    }
}

/// One `.sdPlugin` bundle discovered on disk.
#[derive(Debug, Clone, PartialEq)]
pub struct DiscoveredPlugin {
    pub id: String,
    pub name: String,
    pub author: String,
    pub version: String,
    pub description: String,
    pub category: Option<String>,
    pub path: PathBuf,
    pub sdk_version: u32,
    pub manifest: Option<PluginManifest>,
    pub encrypted: bool,
    pub error: Option<String>,
}

impl DiscoveredPlugin {
    /// Converts this discovered plugin into the typed IPC summary sent to GUI/CLI clients.
    pub fn to_ipc_info(&self, running: bool) -> IpcPluginInfo {
        let actions = self
            .manifest
            .as_ref()
            .map(|manifest| {
                manifest
                    .actions
                    .iter()
                    .map(|action| IpcPluginAction {
                        uuid: action.uuid.clone(),
                        name: if action.name.trim().is_empty() {
                            action.uuid.clone()
                        } else {
                            action.name.clone()
                        },
                        tooltip: action.tooltip.clone(),
                        icon_path: action
                            .icon
                            .as_deref()
                            .and_then(|rel| resolve_plugin_icon(&self.path, rel)),
                        controllers: action.controllers.clone(),
                        supported_in_multi_actions: action.supported_in_multi_actions,
                    })
                    .collect()
            })
            .unwrap_or_default();

        IpcPluginInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            author: self.author.clone(),
            version: self.version.clone(),
            description: self.description.clone(),
            category: self.category.clone(),
            path: self.path.clone(),
            sdk_version: self.sdk_version,
            running,
            encrypted: self.encrypted,
            error: self.error.clone(),
            actions,
        }
    }
}

/// Device descriptor included in the `-info` launch payload and `deviceDidConnect` events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDeviceInfo {
    pub id: String,
    pub name: String,
    pub device_type: u32,
    pub columns: u32,
    pub rows: u32,
}

/// Non-state side-effect events emitted by a running plugin to the host.
#[derive(Debug, Clone, PartialEq)]
pub enum PluginHostEvent {
    OpenUrl {
        plugin_id: String,
        url: String,
    },
    LogMessage {
        plugin_id: String,
        message: String,
    },
    SwitchToProfile {
        plugin_id: String,
        context: String,
        device: Option<String>,
        profile: Option<String>,
        page: Option<u32>,
    },
    SendToPropertyInspector {
        plugin_id: String,
        action: Option<String>,
        context: String,
        payload: Value,
    },
}

/// Returns DeckPad's own user-writable plugin directory for this platform.
pub fn deckpad_user_plugin_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(|base| PathBuf::from(base).join("deckpad").join("plugins"))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(|home| {
                PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("deckpad")
                    .join("plugins")
            })
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|home| PathBuf::from(home).join(".local").join("share"))
            })
            .map(|base| base.join("deckpad").join("plugins"))
    }
    #[cfg(not(any(windows, unix)))]
    {
        None
    }
}

/// Returns the default search directories for `.sdPlugin` bundles:
/// DeckPad's user plugins folder first (highest precedence), followed by Elgato's standard user
/// plugins folder on Windows and macOS.
pub fn default_plugin_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(deckpad_dir) = deckpad_user_plugin_dir() {
        dirs.push(deckpad_dir);
    }

    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            dirs.push(
                PathBuf::from(appdata)
                    .join("Elgato")
                    .join("StreamDeck")
                    .join("Plugins"),
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            dirs.push(
                PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("com.elgato.StreamDeck")
                    .join("Plugins"),
            );
        }
    }

    dirs
}

/// Parses `manifest.json` inside a `.sdPlugin` directory (supporting SDK v2 and v3).
///
/// Detects Elgato Marketplace 7.x encrypted manifests starting with `ELGATO` magic bytes and
/// returns [`PluginError::EncryptedManifest`].
pub fn parse_plugin_manifest(plugin_dir: &Path) -> Result<PluginManifest, PluginError> {
    let manifest_path = plugin_dir.join("manifest.json");
    if !manifest_path.is_file() {
        return Err(PluginError::MissingManifest(plugin_dir.to_path_buf()));
    }

    let raw_bytes = fs::read(&manifest_path)?;
    if raw_bytes.starts_with(ELGATO_ENCRYPTED_MAGIC) {
        return Err(PluginError::EncryptedManifest(manifest_path));
    }

    // Strip optional UTF-8 BOM written by some Windows editors.
    let json_bytes = raw_bytes
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(&raw_bytes);

    let mut manifest: PluginManifest =
        serde_json::from_slice(json_bytes).map_err(|source| PluginError::Json {
            path: manifest_path.clone(),
            source,
        })?;

    let dir_stem = plugin_dir_stem(plugin_dir);
    if manifest.uuid.trim().is_empty() {
        manifest.uuid = dir_stem.clone();
    }
    if manifest.name.trim().is_empty() {
        manifest.name = manifest.uuid.clone();
    }
    if manifest.version.trim().is_empty() {
        manifest.version = "0.0.0".to_string();
    }

    Ok(manifest)
}

/// Scans `dirs` in order for `.sdPlugin` bundles, returning deduplicated [`DiscoveredPlugin`]
/// entries (first directory wins on ID collision).
///
/// Encrypted Marketplace manifests and malformed bundles are reported via `encrypted` / `error`
/// fields without interrupting discovery of other plugins.
pub fn discover_plugins(dirs: &[PathBuf]) -> Vec<DiscoveredPlugin> {
    let mut seen_ids = HashSet::new();
    let mut plugins = Vec::new();

    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        let mut entry_paths: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir() && has_sdplugin_extension(path))
            .collect();
        entry_paths.sort();

        for plugin_path in entry_paths {
            let discovered = inspect_plugin_dir(&plugin_path);
            let dedup_key = discovered.id.to_ascii_lowercase();
            if seen_ids.insert(dedup_key) {
                plugins.push(discovered);
            }
        }
    }

    plugins.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.id.to_ascii_lowercase().cmp(&b.id.to_ascii_lowercase()))
    });
    plugins
}

/// Installs a plugin bundle from either:
/// - an existing `.sdPlugin` directory (copied into `dest_dir`), or
/// - a `.streamDeckPlugin` ZIP archive (safely extracted into `dest_dir` with path-traversal checks).
pub fn install_plugin_bundle(
    source: &Path,
    dest_dir: &Path,
) -> Result<DiscoveredPlugin, PluginError> {
    fs::create_dir_all(dest_dir)?;

    if source.is_dir() {
        install_from_directory(source, dest_dir)
    } else if source.is_file() {
        install_from_archive(source, dest_dir)
    } else {
        Err(PluginError::InvalidBundle(format!(
            "source path does not exist: {}",
            source.display()
        )))
    }
}

fn install_from_directory(
    source: &Path,
    dest_dir: &Path,
) -> Result<DiscoveredPlugin, PluginError> {
    if !source.join("manifest.json").is_file() {
        return Err(PluginError::MissingManifest(source.to_path_buf()));
    }

    let folder_name = if has_sdplugin_extension(source) {
        source
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| PluginError::InvalidBundle("invalid plugin folder name".to_string()))?
            .to_string()
    } else {
        let stem = source
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| PluginError::InvalidBundle("invalid plugin folder name".to_string()))?;
        format!("{stem}.sdPlugin")
    };

    let target_dir = dest_dir.join(&folder_name);
    let same_dir = match (fs::canonicalize(source), fs::canonicalize(&target_dir)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    };

    if !same_dir {
        if target_dir.exists() {
            fs::remove_dir_all(&target_dir)?;
        }
        copy_dir_recursive(source, &target_dir)?;
    }

    Ok(inspect_plugin_dir(&target_dir))
}

fn install_from_archive(source: &Path, dest_dir: &Path) -> Result<DiscoveredPlugin, PluginError> {
    let file = fs::File::open(source)?;
    let mut archive = ZipArchive::new(file)?;

    if archive.is_empty() {
        return Err(PluginError::InvalidBundle(
            "archive contains no entries".to_string(),
        ));
    }

    // Pass 1: validate every archive entry against path traversal and locate the `.sdPlugin` root.
    let mut sdplugin_root: Option<String> = None;
    let mut has_root_manifest = false;
    let mut validated_entries: Vec<(usize, PathBuf, bool)> = Vec::with_capacity(archive.len());

    for idx in 0..archive.len() {
        let entry = archive.by_index(idx)?;
        let raw_name = entry.name().to_string();
        let rel_path = validate_zip_entry_path(&raw_name)?;

        if entry.enclosed_name().is_none() {
            return Err(PluginError::PathTraversal(raw_name));
        }

        let mut comps = rel_path.components();
        if let Some(Component::Normal(first)) = comps.next() {
            let first_str = first.to_string_lossy();
            if first_str.eq_ignore_ascii_case("manifest.json") && comps.next().is_none() {
                has_root_manifest = true;
            } else if first_str.to_ascii_lowercase().ends_with(".sdplugin")
                && let Some(Component::Normal(second)) = comps.next()
                && second.to_string_lossy().eq_ignore_ascii_case("manifest.json")
                && comps.next().is_none()
            {
                sdplugin_root = Some(first_str.into_owned());
            }
        }

        validated_entries.push((idx, rel_path, entry.is_dir()));
    }

    let (extract_base, installed_dir) = if let Some(root_name) = sdplugin_root {
        let target = dest_dir.join(&root_name);
        if target.exists() {
            fs::remove_dir_all(&target)?;
        }
        (dest_dir.to_path_buf(), target)
    } else if has_root_manifest {
        let stem = source
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("plugin");
        let target = dest_dir.join(format!("{stem}.sdPlugin"));
        if target.exists() {
            fs::remove_dir_all(&target)?;
        }
        fs::create_dir_all(&target)?;
        (target.clone(), target)
    } else {
        return Err(PluginError::InvalidBundle(
            "archive does not contain a .sdPlugin directory or manifest.json".to_string(),
        ));
    };

    // Pass 2: extract validated entries safely.
    for (idx, rel_path, is_dir) in validated_entries {
        let mut entry = archive.by_index(idx)?;
        let out_path = extract_base.join(&rel_path);
        if is_dir {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out_file = fs::File::create(&out_path)?;
            std::io::copy(&mut entry, &mut out_file)?;
        }
    }

    Ok(inspect_plugin_dir(&installed_dir))
}

fn validate_zip_entry_path(raw_name: &str) -> Result<PathBuf, PluginError> {
    if raw_name.is_empty()
        || raw_name.contains('\0')
        || raw_name.starts_with('/')
        || raw_name.starts_with('\\')
    {
        return Err(PluginError::PathTraversal(raw_name.to_string()));
    }

    let mut clean = PathBuf::new();
    for segment in raw_name.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." || segment.contains(':') {
            return Err(PluginError::PathTraversal(raw_name.to_string()));
        }
        clean.push(segment);
    }

    for comp in clean.components() {
        match comp {
            Component::Normal(_) => {}
            _ => return Err(PluginError::PathTraversal(raw_name.to_string())),
        }
    }

    Ok(clean)
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), PluginError> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let target = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn inspect_plugin_dir(plugin_dir: &Path) -> DiscoveredPlugin {
    let fallback_id = plugin_dir_stem(plugin_dir);
    match parse_plugin_manifest(plugin_dir) {
        Ok(manifest) => DiscoveredPlugin {
            id: manifest.uuid.clone(),
            name: manifest.name.clone(),
            author: manifest.author.clone(),
            version: manifest.version.clone(),
            description: manifest.description.clone(),
            category: manifest.category.clone(),
            path: plugin_dir.to_path_buf(),
            sdk_version: manifest.sdk_version,
            manifest: Some(manifest),
            encrypted: false,
            error: None,
        },
        Err(PluginError::EncryptedManifest(_)) => DiscoveredPlugin {
            id: fallback_id.clone(),
            name: fallback_id,
            author: String::new(),
            version: String::new(),
            description: String::new(),
            category: None,
            path: plugin_dir.to_path_buf(),
            sdk_version: 2,
            manifest: None,
            encrypted: true,
            error: Some(
                "Elgato Marketplace 7.x encrypted plugin manifest (ELGATO header) cannot be parsed by clean-room hosts".to_string(),
            ),
        },
        Err(err) => DiscoveredPlugin {
            id: fallback_id.clone(),
            name: fallback_id,
            author: String::new(),
            version: String::new(),
            description: String::new(),
            category: None,
            path: plugin_dir.to_path_buf(),
            sdk_version: 2,
            manifest: None,
            encrypted: false,
            error: Some(err.to_string()),
        },
    }
}

fn has_sdplugin_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sdPlugin"))
}

fn plugin_dir_stem(plugin_dir: &Path) -> String {
    plugin_dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(|name| {
            if name.to_ascii_lowercase().ends_with(".sdplugin") && name.len() > ".sdPlugin".len() {
                name[..name.len() - ".sdPlugin".len()].to_string()
            } else {
                name.to_string()
            }
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown.plugin".to_string())
}

fn resolve_plugin_icon(plugin_dir: &Path, rel: &str) -> Option<PathBuf> {
    let trimmed = rel.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = plugin_dir.join(trimmed);
    if candidate.is_file() {
        return Some(candidate);
    }
    for ext in ["png", "svg", "jpg", "jpeg", "gif"] {
        let with_ext = plugin_dir.join(format!("{trimmed}.{ext}"));
        if with_ext.is_file() {
            return Some(with_ext);
        }
        let with_2x = plugin_dir.join(format!("{trimmed}@2x.{ext}"));
        if with_2x.is_file() {
            return Some(with_2x);
        }
    }
    Some(candidate)
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedPluginSettings {
    #[serde(default)]
    context_settings: BTreeMap<String, Value>,
    #[serde(default)]
    global_settings: BTreeMap<String, Value>,
}

struct ConnectedPlugin {
    tx: mpsc::Sender<String>,
    stop: Arc<AtomicBool>,
}

struct HostState {
    plugin_dirs: Vec<PathBuf>,
    install_dir: PathBuf,
    settings_path: Option<PathBuf>,
    discovered: Vec<DiscoveredPlugin>,
    devices: Vec<PluginDeviceInfo>,
    processes: HashMap<String, Child>,
    connections: HashMap<String, ConnectedPlugin>,
    key_states: BTreeMap<String, IpcPluginKeyState>,
    key_images: HashMap<String, String>,
    context_settings: BTreeMap<String, Value>,
    global_settings: BTreeMap<String, Value>,
    context_owners: HashMap<String, String>,
    feedback_states: HashMap<String, Value>,
    feedback_layouts: HashMap<String, String>,
    events: Vec<PluginHostEvent>,
}

impl HostState {
    fn persist_settings(&self) {
        let Some(path) = self.settings_path.as_ref() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let persisted = PersistedPluginSettings {
            context_settings: self.context_settings.clone(),
            global_settings: self.global_settings.clone(),
        };
        if let Ok(json) = serde_json::to_string_pretty(&persisted) {
            let _ = fs::write(path, json);
        }
    }

    fn reap_exited_processes(&mut self) {
        self.processes
            .retain(|_, child| matches!(child.try_wait(), Ok(None)));
    }

    fn resolve_plugin_for_action(&self, action_uuid: &str, context: &str) -> Option<String> {
        // 1. Exact action UUID match in discovered plugin manifests.
        for plugin in &self.discovered {
            if let Some(manifest) = &plugin.manifest
                && manifest.actions.iter().any(|a| a.uuid == action_uuid)
            {
                return Some(plugin.id.clone());
            }
        }

        // 2. Context owner recorded from prior plugin messages.
        if let Some(owner) = self.context_owners.get(context)
            && self.connections.contains_key(owner)
        {
            return Some(owner.clone());
        }

        // 3. Connected plugin whose UUID is an exact match or dot-prefix of `action_uuid`.
        let mut best: Option<&String> = None;
        for plugin_id in self.connections.keys() {
            let matches = action_uuid == plugin_id
                || action_uuid
                    .strip_prefix(plugin_id.as_str())
                    .is_some_and(|rest| rest.starts_with('.'));
            if matches && best.is_none_or(|current| plugin_id.len() > current.len()) {
                best = Some(plugin_id);
            }
        }
        best.cloned()
    }
}

/// Live localhost WebSocket host implementing the Elgato Stream Deck SDK v2/v3 protocol.
pub struct PluginHost {
    port: u16,
    shutdown: Arc<AtomicBool>,
    state: Arc<Mutex<HostState>>,
    listener_thread: Option<JoinHandle<()>>,
}

impl PluginHost {
    /// Starts a new [`PluginHost`] scanning [`default_plugin_dirs()`].
    pub fn new() -> Result<Self, PluginError> {
        let plugin_dirs = default_plugin_dirs();
        let install_dir = deckpad_user_plugin_dir()
            .unwrap_or_else(|| std::env::temp_dir().join("deckpad-plugins"));
        let settings_dir = install_dir.parent().map(Path::to_path_buf);
        Self::with_dirs(plugin_dirs, install_dir, settings_dir)
    }

    /// Starts a new [`PluginHost`] with explicit plugin search directories, install target
    /// directory, and optional settings persistence directory.
    pub fn with_dirs(
        plugin_dirs: Vec<PathBuf>,
        install_dir: PathBuf,
        settings_dir: Option<PathBuf>,
    ) -> Result<Self, PluginError> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(false)?;

        let settings_path = settings_dir.map(|dir| dir.join("plugin_settings.json"));
        let persisted = settings_path
            .as_ref()
            .and_then(|path| fs::read_to_string(path).ok())
            .and_then(|raw| serde_json::from_str::<PersistedPluginSettings>(&raw).ok())
            .unwrap_or_default();

        let discovered = discover_plugins(&plugin_dirs);
        let state = Arc::new(Mutex::new(HostState {
            plugin_dirs,
            install_dir,
            settings_path,
            discovered,
            devices: Vec::new(),
            processes: HashMap::new(),
            connections: HashMap::new(),
            key_states: BTreeMap::new(),
            key_images: HashMap::new(),
            context_settings: persisted.context_settings,
            global_settings: persisted.global_settings,
            context_owners: HashMap::new(),
            feedback_states: HashMap::new(),
            feedback_layouts: HashMap::new(),
            events: Vec::new(),
        }));

        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_shutdown = Arc::clone(&shutdown);
        let thread_state = Arc::clone(&state);

        let listener_thread = thread::Builder::new()
            .name(format!("deckpad-plugin-host-{port}"))
            .spawn(move || {
                run_accept_loop(listener, thread_shutdown, thread_state);
            })?;

        Ok(Self {
            port,
            shutdown,
            state,
            listener_thread: Some(listener_thread),
        })
    }

    /// Returns the ephemeral localhost TCP port bound by the WebSocket server.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Returns the localhost WebSocket URL (`ws://127.0.0.1:<port>`).
    pub fn ws_url(&self) -> String {
        format!("ws://127.0.0.1:{}", self.port)
    }

    /// Updates the list of hardware/virtual Stream Deck devices advertised in `-info`.
    pub fn set_devices(&self, devices: Vec<PluginDeviceInfo>) {
        if let Ok(mut guard) = self.state.lock() {
            guard.devices = devices;
        }
    }

    /// Rescans all configured plugin directories and returns the updated IPC plugin list.
    pub fn rescan_plugins(&self) -> Vec<IpcPluginInfo> {
        let Ok(mut guard) = self.state.lock() else {
            return Vec::new();
        };
        guard.reap_exited_processes();
        guard.discovered = discover_plugins(&guard.plugin_dirs);
        guard
            .discovered
            .iter()
            .map(|plugin| {
                let running = guard.processes.contains_key(&plugin.id)
                    || guard.connections.contains_key(&plugin.id);
                plugin.to_ipc_info(running)
            })
            .collect()
    }

    /// Lists all currently discovered plugins and their live running state.
    pub fn list_plugins(&self) -> Vec<IpcPluginInfo> {
        let Ok(mut guard) = self.state.lock() else {
            return Vec::new();
        };
        guard.reap_exited_processes();
        guard
            .discovered
            .iter()
            .map(|plugin| {
                let running = guard.processes.contains_key(&plugin.id)
                    || guard.connections.contains_key(&plugin.id);
                plugin.to_ipc_info(running)
            })
            .collect()
    }

    /// Installs a `.sdPlugin` directory or `.streamDeckPlugin` archive into DeckPad's plugin
    /// directory and rescans.
    pub fn install_plugin(&self, source: &Path) -> Result<IpcPluginInfo, PluginError> {
        let install_dir = {
            let guard = self
                .state
                .lock()
                .map_err(|_| PluginError::HostError("host mutex poisoned".to_string()))?;
            guard.install_dir.clone()
        };

        let installed = install_plugin_bundle(source, &install_dir)?;

        let mut guard = self
            .state
            .lock()
            .map_err(|_| PluginError::HostError("host mutex poisoned".to_string()))?;
        if !guard.plugin_dirs.iter().any(|d| d == &install_dir) {
            guard.plugin_dirs.insert(0, install_dir);
        }
        guard.discovered = discover_plugins(&guard.plugin_dirs);
        let running = guard.processes.contains_key(&installed.id)
            || guard.connections.contains_key(&installed.id);
        Ok(installed.to_ipc_info(running))
    }

    /// Spawns a discovered `.sdPlugin` executable or Node.js entrypoint using the Elgato SDK v2/v3
    /// CLI launch contract.
    pub fn start_plugin(&self, plugin_id: &str) -> Result<(), PluginError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| PluginError::HostError("host mutex poisoned".to_string()))?;
        guard.reap_exited_processes();

        if guard.processes.contains_key(plugin_id) {
            return Err(PluginError::PluginAlreadyRunning(plugin_id.to_string()));
        }

        let plugin = guard
            .discovered
            .iter()
            .find(|p| p.id == plugin_id)
            .cloned()
            .ok_or_else(|| PluginError::PluginNotFound(plugin_id.to_string()))?;

        if plugin.encrypted {
            return Err(PluginError::PluginNotRunnable {
                plugin_id: plugin.id,
                reason: "plugin manifest is Marketplace-encrypted (ELGATO header)".to_string(),
            });
        }

        let manifest = plugin
            .manifest
            .as_ref()
            .ok_or_else(|| PluginError::PluginNotRunnable {
                plugin_id: plugin.id.clone(),
                reason: plugin
                    .error
                    .clone()
                    .unwrap_or_else(|| "missing or invalid manifest.json".to_string()),
            })?;

        let code_path =
            manifest
                .platform_code_path()
                .ok_or_else(|| PluginError::PluginNotRunnable {
                    plugin_id: plugin.id.clone(),
                    reason: "manifest does not declare a CodePath for this platform".to_string(),
                })?;

        let resolved_path = plugin.path.join(code_path);
        if !resolved_path.exists() {
            return Err(PluginError::PluginNotRunnable {
                plugin_id: plugin.id.clone(),
                reason: format!("entry point not found: {}", resolved_path.display()),
            });
        }

        let info_json = build_launch_info_json(&plugin.id, &manifest.version, &guard.devices);
        let is_js_entry = resolved_path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ext.eq_ignore_ascii_case("js")
                    || ext.eq_ignore_ascii_case("mjs")
                    || ext.eq_ignore_ascii_case("cjs")
            });

        let mut cmd = if is_js_entry {
            let mut node_cmd = Command::new("node");
            node_cmd.arg(&resolved_path);
            node_cmd
        } else {
            Command::new(&resolved_path)
        };

        cmd.current_dir(&plugin.path)
            .args([
                "-port",
                &self.port.to_string(),
                "-pluginUUID",
                &plugin.id,
                "-registerEvent",
                "registerPlugin",
                "-info",
                &info_json,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let child = cmd.spawn().map_err(|err| PluginError::PluginNotRunnable {
            plugin_id: plugin.id.clone(),
            reason: format!("failed to spawn process: {err}"),
        })?;

        guard.processes.insert(plugin.id, child);
        Ok(())
    }

    /// Stops a running plugin process and closes its active WebSocket connection if any.
    pub fn stop_plugin(&self, plugin_id: &str) -> Result<(), PluginError> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| PluginError::HostError("host mutex poisoned".to_string()))?;

        let had_process = if let Some(mut child) = guard.processes.remove(plugin_id) {
            let _ = child.kill();
            let _ = child.wait();
            true
        } else {
            false
        };

        let had_connection = if let Some(conn) = guard.connections.remove(plugin_id) {
            conn.stop.store(true, Ordering::Relaxed);
            true
        } else {
            false
        };

        let is_known = guard.discovered.iter().any(|p| p.id == plugin_id);
        if !had_process && !had_connection && !is_known {
            return Err(PluginError::PluginNotFound(plugin_id.to_string()));
        }

        Ok(())
    }

    /// Returns whether a plugin currently has an active process or WebSocket registration.
    pub fn is_plugin_running(&self, plugin_id: &str) -> bool {
        let Ok(mut guard) = self.state.lock() else {
            return false;
        };
        guard.reap_exited_processes();
        guard.processes.contains_key(plugin_id) || guard.connections.contains_key(plugin_id)
    }

    /// Returns whether a plugin has completed `registerPlugin` over WebSocket.
    pub fn is_plugin_connected(&self, plugin_id: &str) -> bool {
        self.state
            .lock()
            .map(|guard| guard.connections.contains_key(plugin_id))
            .unwrap_or(false)
    }

    /// Returns the current live per-context visual states pushed by running plugins.
    pub fn plugin_key_states(&self) -> Vec<IpcPluginKeyState> {
        self.state
            .lock()
            .map(|guard| guard.key_states.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Returns the most recent base64/data-URI image pushed via `setImage` for `context`.
    pub fn plugin_key_image(&self, context: &str) -> Option<String> {
        self.state
            .lock()
            .ok()
            .and_then(|guard| guard.key_images.get(context).cloned())
    }

    /// Returns stored per-context settings persisted via `setSettings`.
    pub fn context_settings(&self, context: &str) -> Option<Value> {
        self.state
            .lock()
            .ok()
            .and_then(|guard| guard.context_settings.get(context).cloned())
    }

    /// Returns stored global settings persisted via `setGlobalSettings`.
    pub fn global_settings(&self, plugin_id: &str) -> Option<Value> {
        self.state
            .lock()
            .ok()
            .and_then(|guard| guard.global_settings.get(plugin_id).cloned())
    }

    /// Returns the latest encoder feedback payload pushed via `setFeedback`.
    pub fn feedback_state(&self, context: &str) -> Option<Value> {
        self.state
            .lock()
            .ok()
            .and_then(|guard| guard.feedback_states.get(context).cloned())
    }

    /// Returns the latest encoder feedback layout pushed via `setFeedbackLayout`.
    pub fn feedback_layout(&self, context: &str) -> Option<String> {
        self.state
            .lock()
            .ok()
            .and_then(|guard| guard.feedback_layouts.get(context).cloned())
    }

    /// Drains all recorded host side-effect events (`openUrl`, `logMessage`, `switchToProfile`,
    /// `sendToPropertyInspector`).
    pub fn drain_events(&self) -> Vec<PluginHostEvent> {
        self.state
            .lock()
            .map(|mut guard| std::mem::take(&mut guard.events))
            .unwrap_or_default()
    }

    /// Sends a `willAppear` event to the plugin owning `action_uuid`.
    #[allow(clippy::too_many_arguments)]
    pub fn send_will_appear(
        &self,
        action_uuid: &str,
        context: &str,
        device: &str,
        column: u32,
        row: u32,
        settings: Value,
        state: u32,
        controller: &str,
    ) -> Result<(), PluginError> {
        let msg = json!({
            "action": action_uuid,
            "event": "willAppear",
            "context": context,
            "device": device,
            "payload": {
                "settings": settings,
                "coordinates": { "column": column, "row": row },
                "state": state,
                "isInMultiAction": false,
                "controller": controller,
            }
        });
        self.send_action_event(action_uuid, context, &msg)
    }

    /// Sends a `willDisappear` event to the plugin owning `action_uuid`.
    #[allow(clippy::too_many_arguments)]
    pub fn send_will_disappear(
        &self,
        action_uuid: &str,
        context: &str,
        device: &str,
        column: u32,
        row: u32,
        settings: Value,
        state: u32,
        controller: &str,
    ) -> Result<(), PluginError> {
        let msg = json!({
            "action": action_uuid,
            "event": "willDisappear",
            "context": context,
            "device": device,
            "payload": {
                "settings": settings,
                "coordinates": { "column": column, "row": row },
                "state": state,
                "isInMultiAction": false,
                "controller": controller,
            }
        });
        self.send_action_event(action_uuid, context, &msg)
    }

    /// Sends a `keyDown` event to the plugin owning `action_uuid`.
    #[allow(clippy::too_many_arguments)]
    pub fn send_key_down(
        &self,
        action_uuid: &str,
        context: &str,
        device: &str,
        column: u32,
        row: u32,
        settings: Value,
        state: u32,
    ) -> Result<(), PluginError> {
        let msg = json!({
            "action": action_uuid,
            "event": "keyDown",
            "context": context,
            "device": device,
            "payload": {
                "settings": settings,
                "coordinates": { "column": column, "row": row },
                "state": state,
                "userDesiredState": state,
                "isInMultiAction": false,
            }
        });
        self.send_action_event(action_uuid, context, &msg)
    }

    /// Sends a `keyUp` event to the plugin owning `action_uuid`.
    #[allow(clippy::too_many_arguments)]
    pub fn send_key_up(
        &self,
        action_uuid: &str,
        context: &str,
        device: &str,
        column: u32,
        row: u32,
        settings: Value,
        state: u32,
    ) -> Result<(), PluginError> {
        let msg = json!({
            "action": action_uuid,
            "event": "keyUp",
            "context": context,
            "device": device,
            "payload": {
                "settings": settings,
                "coordinates": { "column": column, "row": row },
                "state": state,
                "userDesiredState": state,
                "isInMultiAction": false,
            }
        });
        self.send_action_event(action_uuid, context, &msg)
    }

    /// Sends a `dialDown` event to the plugin owning `action_uuid`.
    pub fn send_dial_down(
        &self,
        action_uuid: &str,
        context: &str,
        device: &str,
        column: u32,
        row: u32,
        settings: Value,
    ) -> Result<(), PluginError> {
        let msg = json!({
            "action": action_uuid,
            "event": "dialDown",
            "context": context,
            "device": device,
            "payload": {
                "controller": "Encoder",
                "settings": settings,
                "coordinates": { "column": column, "row": row },
            }
        });
        self.send_action_event(action_uuid, context, &msg)
    }

    /// Sends a `dialUp` event to the plugin owning `action_uuid`.
    pub fn send_dial_up(
        &self,
        action_uuid: &str,
        context: &str,
        device: &str,
        column: u32,
        row: u32,
        settings: Value,
    ) -> Result<(), PluginError> {
        let msg = json!({
            "action": action_uuid,
            "event": "dialUp",
            "context": context,
            "device": device,
            "payload": {
                "controller": "Encoder",
                "settings": settings,
                "coordinates": { "column": column, "row": row },
            }
        });
        self.send_action_event(action_uuid, context, &msg)
    }

    /// Sends a `dialRotate` event to the plugin owning `action_uuid`.
    #[allow(clippy::too_many_arguments)]
    pub fn send_dial_rotate(
        &self,
        action_uuid: &str,
        context: &str,
        device: &str,
        column: u32,
        row: u32,
        settings: Value,
        ticks: i32,
        pressed: bool,
    ) -> Result<(), PluginError> {
        let msg = json!({
            "action": action_uuid,
            "event": "dialRotate",
            "context": context,
            "device": device,
            "payload": {
                "controller": "Encoder",
                "settings": settings,
                "coordinates": { "column": column, "row": row },
                "ticks": ticks,
                "pressed": pressed,
            }
        });
        self.send_action_event(action_uuid, context, &msg)
    }

    /// Sends a `touchTap` event to the plugin owning `action_uuid`.
    #[allow(clippy::too_many_arguments)]
    pub fn send_touch_tap(
        &self,
        action_uuid: &str,
        context: &str,
        device: &str,
        column: u32,
        row: u32,
        settings: Value,
        tap_pos: [u32; 2],
        hold: bool,
    ) -> Result<(), PluginError> {
        let msg = json!({
            "action": action_uuid,
            "event": "touchTap",
            "context": context,
            "device": device,
            "payload": {
                "controller": "Encoder",
                "settings": settings,
                "coordinates": { "column": column, "row": row },
                "tapPos": tap_pos,
                "hold": hold,
            }
        });
        self.send_action_event(action_uuid, context, &msg)
    }

    /// Sends a `didReceiveSettings` event to the plugin owning `action_uuid`.
    pub fn send_did_receive_settings(
        &self,
        action_uuid: &str,
        context: &str,
        device: &str,
        column: u32,
        row: u32,
        settings: Value,
    ) -> Result<(), PluginError> {
        let msg = json!({
            "action": action_uuid,
            "event": "didReceiveSettings",
            "context": context,
            "device": device,
            "payload": {
                "settings": settings,
                "coordinates": { "column": column, "row": row },
                "isInMultiAction": false,
            }
        });
        self.send_action_event(action_uuid, context, &msg)
    }

    /// Broadcasts a `deviceDidConnect` event to all currently connected plugins.
    pub fn send_device_did_connect(&self, device: &PluginDeviceInfo) -> Result<(), PluginError> {
        let msg = json!({
            "event": "deviceDidConnect",
            "device": device.id,
            "deviceInfo": {
                "name": device.name,
                "type": device.device_type,
                "size": {
                    "columns": device.columns,
                    "rows": device.rows,
                }
            }
        });
        let raw = serde_json::to_string(&msg)
            .map_err(|err| PluginError::HostError(format!("serialize event: {err}")))?;

        let guard = self
            .state
            .lock()
            .map_err(|_| PluginError::HostError("host mutex poisoned".to_string()))?;
        for conn in guard.connections.values() {
            let _ = conn.tx.send(raw.clone());
        }
        Ok(())
    }

    fn send_action_event(
        &self,
        action_uuid: &str,
        context: &str,
        msg: &Value,
    ) -> Result<(), PluginError> {
        let raw = serde_json::to_string(msg)
            .map_err(|err| PluginError::HostError(format!("serialize event: {err}")))?;

        let guard = self
            .state
            .lock()
            .map_err(|_| PluginError::HostError("host mutex poisoned".to_string()))?;

        let plugin_id = guard
            .resolve_plugin_for_action(action_uuid, context)
            .ok_or_else(|| {
                PluginError::PluginNotFound(format!("no running plugin for action '{action_uuid}'"))
            })?;

        let conn = guard.connections.get(&plugin_id).ok_or_else(|| {
            PluginError::HostError(format!(
                "plugin '{plugin_id}' is not connected over WebSocket"
            ))
        })?;

        conn.tx.send(raw).map_err(|_| {
            PluginError::HostError(format!("plugin '{plugin_id}' WebSocket channel closed"))
        })
    }
}

impl Drop for PluginHost {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);

        if let Ok(mut guard) = self.state.lock() {
            for (_, mut child) in guard.processes.drain() {
                let _ = child.kill();
                let _ = child.wait();
            }
            for (_, conn) in guard.connections.drain() {
                conn.stop.store(true, Ordering::SeqCst);
            }
        }

        // Wake the blocking `TcpListener::accept()` call cleanly.
        let _ = TcpStream::connect(("127.0.0.1", self.port));

        if let Some(handle) = self.listener_thread.take() {
            let _ = handle.join();
        }
    }
}

fn build_launch_info_json(
    plugin_uuid: &str,
    plugin_version: &str,
    devices: &[PluginDeviceInfo],
) -> String {
    let platform = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "mac"
    } else {
        "linux"
    };

    let devices_json: Vec<Value> = devices
        .iter()
        .map(|dev| {
            json!({
                "id": dev.id,
                "name": dev.name,
                "size": {
                    "columns": dev.columns,
                    "rows": dev.rows,
                },
                "type": dev.device_type,
            })
        })
        .collect();

    json!({
        "application": {
            "font": "Segoe UI",
            "language": "en",
            "platform": platform,
            "platformVersion": "10",
            "version": "7.1.0",
        },
        "plugin": {
            "uuid": plugin_uuid,
            "version": plugin_version,
        },
        "devicePixelRatio": 1,
        "colors": {
            "buttonPressedBackgroundColor": "#303030",
            "buttonPressedBorderColor": "#646464",
            "buttonPressedTextColor": "#969696",
            "disabledColor": "#F7821B59",
            "highlightColor": "#0078FF",
            "mouseDownColor": "#2E66FF",
        },
        "devices": devices_json,
    })
    .to_string()
}

fn run_accept_loop(
    listener: TcpListener,
    shutdown: Arc<AtomicBool>,
    state: Arc<Mutex<HostState>>,
) {
    let mut connection_threads: Vec<JoinHandle<()>> = Vec::new();

    for incoming in listener.incoming() {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = incoming else {
            continue;
        };
        if shutdown.load(Ordering::SeqCst) {
            break;
        }

        let conn_shutdown = Arc::clone(&shutdown);
        let conn_state = Arc::clone(&state);
        if let Ok(handle) = thread::Builder::new()
            .name("deckpad-plugin-ws-conn".to_string())
            .spawn(move || {
                handle_websocket_connection(stream, conn_shutdown, conn_state);
            })
        {
            connection_threads.push(handle);
        }
    }

    for handle in connection_threads {
        let _ = handle.join();
    }
}

fn handle_websocket_connection(
    stream: TcpStream,
    shutdown: Arc<AtomicBool>,
    state: Arc<Mutex<HostState>>,
) {
    let Ok(mut ws) = tungstenite::accept(stream) else {
        return;
    };

    let _ = ws
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(15)));

    let (tx, rx) = mpsc::channel::<String>();
    let conn_stop = Arc::new(AtomicBool::new(false));
    let mut registered_plugin_id: Option<String> = None;

    loop {
        if shutdown.load(Ordering::Relaxed) || conn_stop.load(Ordering::Relaxed) {
            let _ = ws.close(None);
            break;
        }

        let mut sent_any = false;
        while let Ok(outgoing) = rx.try_recv() {
            if ws.send(Message::Text(outgoing.into())).is_err() {
                conn_stop.store(true, Ordering::Relaxed);
                break;
            }
            sent_any = true;
        }
        if sent_any {
            let _ = ws.flush();
        }
        if conn_stop.load(Ordering::Relaxed) {
            break;
        }

        match ws.read() {
            Ok(Message::Text(text)) => {
                handle_plugin_message(
                    text.as_str(),
                    &mut registered_plugin_id,
                    &tx,
                    &conn_stop,
                    &state,
                );
            }
            Ok(Message::Ping(payload)) => {
                let _ = ws.send(Message::Pong(payload));
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(tungstenite::Error::Io(err))
                if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }

    if let Some(plugin_id) = registered_plugin_id
        && let Ok(mut guard) = state.lock()
        && guard
            .connections
            .get(&plugin_id)
            .is_some_and(|conn| Arc::ptr_eq(&conn.stop, &conn_stop))
    {
        guard.connections.remove(&plugin_id);
    }
}

fn handle_plugin_message(
    raw_text: &str,
    registered_plugin_id: &mut Option<String>,
    tx: &mpsc::Sender<String>,
    conn_stop: &Arc<AtomicBool>,
    state: &Arc<Mutex<HostState>>,
) {
    let Ok(msg) = serde_json::from_str::<Value>(raw_text) else {
        return;
    };
    let Some(event) = msg.get("event").and_then(Value::as_str) else {
        return;
    };

    let Ok(mut guard) = state.lock() else {
        return;
    };

    match event {
        "registerPlugin" => {
            if let Some(uuid) = msg.get("uuid").and_then(Value::as_str) {
                let plugin_id = uuid.to_string();
                *registered_plugin_id = Some(plugin_id.clone());
                if let Some(old) = guard.connections.insert(
                    plugin_id,
                    ConnectedPlugin {
                        tx: tx.clone(),
                        stop: Arc::clone(conn_stop),
                    },
                ) {
                    old.stop.store(true, Ordering::Relaxed);
                }
            }
        }
        "setTitle" => {
            if let Some(context) = msg.get("context").and_then(Value::as_str) {
                let title = msg
                    .get("payload")
                    .and_then(|p| p.get("title"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                if let Some(pid) = registered_plugin_id.as_ref() {
                    guard
                        .context_owners
                        .insert(context.to_string(), pid.clone());
                }
                let entry = guard
                    .key_states
                    .entry(context.to_string())
                    .or_insert_with(|| IpcPluginKeyState {
                        context: context.to_string(),
                        ..Default::default()
                    });
                entry.title = title;
            }
        }
        "setImage" => {
            if let Some(context) = msg.get("context").and_then(Value::as_str) {
                if let Some(pid) = registered_plugin_id.as_ref() {
                    guard
                        .context_owners
                        .insert(context.to_string(), pid.clone());
                }
                if let Some(image) = msg
                    .get("payload")
                    .and_then(|p| p.get("image"))
                    .and_then(Value::as_str)
                {
                    guard
                        .key_images
                        .insert(context.to_string(), image.to_string());
                } else {
                    guard.key_images.remove(context);
                }
            }
        }
        "setState" => {
            if let Some(context) = msg.get("context").and_then(Value::as_str) {
                let state_val = msg
                    .get("payload")
                    .and_then(|p| p.get("state"))
                    .and_then(Value::as_u64)
                    .map(|v| v as u32);
                if let Some(pid) = registered_plugin_id.as_ref() {
                    guard
                        .context_owners
                        .insert(context.to_string(), pid.clone());
                }
                let entry = guard
                    .key_states
                    .entry(context.to_string())
                    .or_insert_with(|| IpcPluginKeyState {
                        context: context.to_string(),
                        ..Default::default()
                    });
                entry.state = state_val;
            }
        }
        "setSettings" => {
            if let Some(context) = msg.get("context").and_then(Value::as_str) {
                let payload = msg.get("payload").cloned().unwrap_or_else(|| json!({}));
                if let Some(pid) = registered_plugin_id.as_ref() {
                    guard
                        .context_owners
                        .insert(context.to_string(), pid.clone());
                }
                guard.context_settings.insert(context.to_string(), payload);
                guard.persist_settings();
            }
        }
        "getSettings" => {
            if let Some(context) = msg.get("context").and_then(Value::as_str) {
                let stored = guard
                    .context_settings
                    .get(context)
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let reply = json!({
                    "event": "didReceiveSettings",
                    "context": context,
                    "payload": {
                        "settings": stored,
                        "isInMultiAction": false,
                    }
                });
                if let Ok(raw) = serde_json::to_string(&reply) {
                    let _ = tx.send(raw);
                }
            }
        }
        "setGlobalSettings" => {
            let plugin_key = registered_plugin_id
                .clone()
                .or_else(|| {
                    msg.get("context")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                })
                .unwrap_or_default();
            if !plugin_key.is_empty() {
                let payload = msg.get("payload").cloned().unwrap_or_else(|| json!({}));
                guard.global_settings.insert(plugin_key, payload);
                guard.persist_settings();
            }
        }
        "getGlobalSettings" => {
            let plugin_key = registered_plugin_id
                .clone()
                .or_else(|| {
                    msg.get("context")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                })
                .unwrap_or_default();
            let stored = guard
                .global_settings
                .get(&plugin_key)
                .cloned()
                .unwrap_or_else(|| json!({}));
            let reply = json!({
                "event": "didReceiveGlobalSettings",
                "payload": {
                    "settings": stored,
                }
            });
            if let Ok(raw) = serde_json::to_string(&reply) {
                let _ = tx.send(raw);
            }
        }
        "showAlert" => {
            if let Some(context) = msg.get("context").and_then(Value::as_str) {
                if let Some(pid) = registered_plugin_id.as_ref() {
                    guard
                        .context_owners
                        .insert(context.to_string(), pid.clone());
                }
                let entry = guard
                    .key_states
                    .entry(context.to_string())
                    .or_insert_with(|| IpcPluginKeyState {
                        context: context.to_string(),
                        ..Default::default()
                    });
                entry.alert = true;
                entry.ok = false;
            }
        }
        "showOk" => {
            if let Some(context) = msg.get("context").and_then(Value::as_str) {
                if let Some(pid) = registered_plugin_id.as_ref() {
                    guard
                        .context_owners
                        .insert(context.to_string(), pid.clone());
                }
                let entry = guard
                    .key_states
                    .entry(context.to_string())
                    .or_insert_with(|| IpcPluginKeyState {
                        context: context.to_string(),
                        ..Default::default()
                    });
                entry.ok = true;
                entry.alert = false;
            }
        }
        "openUrl" => {
            if let Some(url) = msg
                .get("payload")
                .and_then(|p| p.get("url"))
                .and_then(Value::as_str)
            {
                guard.events.push(PluginHostEvent::OpenUrl {
                    plugin_id: registered_plugin_id.clone().unwrap_or_default(),
                    url: url.to_string(),
                });
            }
        }
        "logMessage" => {
            if let Some(message) = msg
                .get("payload")
                .and_then(|p| p.get("message"))
                .and_then(Value::as_str)
            {
                let plugin_id = registered_plugin_id.clone().unwrap_or_default();
                tracing::info!(plugin = %plugin_id, "{message}");
                guard.events.push(PluginHostEvent::LogMessage {
                    plugin_id,
                    message: message.to_string(),
                });
            }
        }
        "switchToProfile" => {
            let context = msg
                .get("context")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let device = msg
                .get("device")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let payload = msg.get("payload");
            let profile = payload
                .and_then(|p| p.get("profile"))
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let page = payload
                .and_then(|p| p.get("page"))
                .and_then(Value::as_u64)
                .map(|v| v as u32);
            guard.events.push(PluginHostEvent::SwitchToProfile {
                plugin_id: registered_plugin_id.clone().unwrap_or_default(),
                context,
                device,
                profile,
                page,
            });
        }
        "setFeedback" => {
            if let Some(context) = msg.get("context").and_then(Value::as_str) {
                let payload = msg.get("payload").cloned().unwrap_or_else(|| json!({}));
                guard.feedback_states.insert(context.to_string(), payload);
            }
        }
        "setFeedbackLayout" => {
            if let Some(context) = msg.get("context").and_then(Value::as_str)
                && let Some(layout) = msg
                    .get("payload")
                    .and_then(|p| p.get("layout"))
                    .and_then(Value::as_str)
            {
                guard
                    .feedback_layouts
                    .insert(context.to_string(), layout.to_string());
            }
        }
        "sendToPropertyInspector" => {
            let action = msg
                .get("action")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let context = msg
                .get("context")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let payload = msg.get("payload").cloned().unwrap_or_else(|| json!({}));
            guard.events.push(PluginHostEvent::SendToPropertyInspector {
                plugin_id: registered_plugin_id.clone().unwrap_or_default(),
                action,
                context,
                payload,
            });
        }
        _ => {
            tracing::debug!(event, "ignoring unknown Stream Deck plugin event");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::Instant;
    use uuid::Uuid;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    fn make_temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("deckpad-plugin-test-{label}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = fs::File::create(path).expect("create zip");
        let mut writer = ZipWriter::new(file);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (name, data) in entries {
            writer.start_file(*name, options).expect("start zip entry");
            writer.write_all(data).expect("write zip entry");
        }
        writer.finish().expect("finish zip");
    }

    #[test]
    fn parses_sdk_v2_manifest_with_dir_stem_fallback() {
        let root = make_temp_dir("sdk-v2");
        let plugin_dir = root.join("com.example.counter.sdPlugin");
        fs::create_dir_all(&plugin_dir).unwrap();
        let manifest_json = r#"{
            "Name": "Counter Plugin",
            "Author": "Example Co",
            "Version": "1.2.3",
            "Description": "Counts button presses",
            "Category": "Utilities",
            "Icon": "imgs/plugin",
            "CodePath": "bin/counter",
            "CodePathWin": "bin/counter.exe",
            "CodePathMac": "bin/counter-mac",
            "SDKVersion": 2,
            "PropertyInspectorPath": "pi/index.html",
            "Actions": [
                {
                    "UUID": "com.example.counter.increment",
                    "Name": "Increment",
                    "Tooltip": "Adds 1 to counter",
                    "Icon": "imgs/inc",
                    "Controllers": ["Keypad"],
                    "States": [
                        { "Image": "imgs/state0", "Title": "0" },
                        { "Image": "imgs/state1", "Title": "1" }
                    ],
                    "SupportedInMultiActions": true
                }
            ]
        }"#;
        fs::write(plugin_dir.join("manifest.json"), manifest_json).unwrap();

        let parsed = parse_plugin_manifest(&plugin_dir).expect("parse SDK v2 manifest");
        assert_eq!(parsed.uuid, "com.example.counter");
        assert_eq!(parsed.name, "Counter Plugin");
        assert_eq!(parsed.author, "Example Co");
        assert_eq!(parsed.version, "1.2.3");
        assert_eq!(parsed.sdk_version, 2);
        assert_eq!(parsed.category.as_deref(), Some("Utilities"));
        assert_eq!(parsed.code_path_win.as_deref(), Some("bin/counter.exe"));
        assert_eq!(parsed.code_path_mac.as_deref(), Some("bin/counter-mac"));
        assert_eq!(
            parsed.property_inspector_path.as_deref(),
            Some("pi/index.html")
        );
        assert_eq!(parsed.actions.len(), 1);
        assert_eq!(parsed.actions[0].uuid, "com.example.counter.increment");
        assert_eq!(parsed.actions[0].states.len(), 2);
        assert!(parsed.actions[0].supported_in_multi_actions);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_sdk_v3_nodejs_manifest_with_encoder() {
        let root = make_temp_dir("sdk-v3");
        let plugin_dir = root.join("com.example.mixer.sdPlugin");
        fs::create_dir_all(&plugin_dir).unwrap();
        let manifest_json = r##"{
            "UUID": "com.example.mixer",
            "Name": "Audio Mixer",
            "Author": "DeckPad",
            "Version": "3.0.0",
            "Description": "SDK v3 Node plugin",
            "CodePath": "bin/plugin.js",
            "Nodejs": { "Version": "20", "Debug": "enabled" },
            "SDKVersion": 3,
            "Actions": [
                {
                    "UUID": "com.example.mixer.volume",
                    "Name": "Volume Dial",
                    "Controllers": ["Encoder", "Keypad"],
                    "Encoder": {
                        "layout": "$B1",
                        "StackColor": "#0078FF"
                    },
                    "SupportedInMultiActions": false
                }
            ]
        }"##;
        fs::write(plugin_dir.join("manifest.json"), manifest_json).unwrap();

        let parsed = parse_plugin_manifest(&plugin_dir).expect("parse SDK v3 manifest");
        assert_eq!(parsed.uuid, "com.example.mixer");
        assert_eq!(parsed.sdk_version, 3);
        assert_eq!(
            parsed.nodejs.as_ref().and_then(|n| n.version.as_deref()),
            Some("20")
        );
        assert_eq!(parsed.actions.len(), 1);
        assert_eq!(parsed.actions[0].controllers, vec!["Encoder", "Keypad"]);
        assert!(parsed.actions[0].encoder.is_some());
        assert!(!parsed.actions[0].supported_in_multi_actions);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_marketplace_encrypted_manifest_without_breaking_discovery() {
        let root = make_temp_dir("encrypted");

        // Encrypted plugin
        let enc_dir = root.join("com.elgato.marketplace.sdPlugin");
        fs::create_dir_all(&enc_dir).unwrap();
        fs::write(
            enc_dir.join("manifest.json"),
            b"ELGATO\x00\x01encrypted-payload",
        )
        .unwrap();

        // Normal open plugin
        let open_dir = root.join("com.open.demo.sdPlugin");
        fs::create_dir_all(&open_dir).unwrap();
        fs::write(
            open_dir.join("manifest.json"),
            r#"{"UUID":"com.open.demo","Name":"Open Demo","Version":"1.0.0","Actions":[]}"#,
        )
        .unwrap();

        assert!(matches!(
            parse_plugin_manifest(&enc_dir),
            Err(PluginError::EncryptedManifest(_))
        ));

        let discovered = discover_plugins(std::slice::from_ref(&root));
        assert_eq!(discovered.len(), 2);

        let enc = discovered
            .iter()
            .find(|p| p.id == "com.elgato.marketplace")
            .expect("encrypted plugin discovered");
        assert!(enc.encrypted);
        assert!(enc.manifest.is_none());
        assert!(enc.error.as_deref().is_some_and(|e| e.contains("ELGATO")));

        let open = discovered
            .iter()
            .find(|p| p.id == "com.open.demo")
            .expect("open plugin discovered");
        assert!(!open.encrypted);
        assert!(open.error.is_none());
        assert!(open.manifest.is_some());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn discover_plugins_deduplicates_across_directories() {
        let dir_primary = make_temp_dir("dedup-primary");
        let dir_secondary = make_temp_dir("dedup-secondary");

        let p1 = dir_primary.join("com.shared.plugin.sdPlugin");
        fs::create_dir_all(&p1).unwrap();
        fs::write(
            p1.join("manifest.json"),
            r#"{"UUID":"com.shared.plugin","Name":"Primary Copy","Version":"2.0.0"}"#,
        )
        .unwrap();

        let p2 = dir_secondary.join("com.shared.plugin.sdPlugin");
        fs::create_dir_all(&p2).unwrap();
        fs::write(
            p2.join("manifest.json"),
            r#"{"UUID":"com.shared.plugin","Name":"Secondary Copy","Version":"1.0.0"}"#,
        )
        .unwrap();

        let discovered = discover_plugins(&[dir_primary.clone(), dir_secondary.clone()]);
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].name, "Primary Copy");
        assert_eq!(discovered[0].version, "2.0.0");

        let _ = fs::remove_dir_all(&dir_primary);
        let _ = fs::remove_dir_all(&dir_secondary);
    }

    #[test]
    fn install_plugin_bundle_supports_zip_dir_and_rejects_path_traversal() {
        let root = make_temp_dir("install");
        let dest = root.join("installed");

        // 1. Valid .streamDeckPlugin ZIP archive
        let zip_path = root.join("demo.streamDeckPlugin");
        write_zip(
            &zip_path,
            &[
                (
                    "com.zip.demo.sdPlugin/manifest.json",
                    br#"{"UUID":"com.zip.demo","Name":"Zip Demo","Version":"1.1.0","Actions":[{"UUID":"com.zip.demo.run","Name":"Run"}]}"#,
                ),
                ("com.zip.demo.sdPlugin/bin/plugin.js", b"console.log('hi');"),
            ],
        );

        let installed = install_plugin_bundle(&zip_path, &dest).expect("install from zip");
        assert_eq!(installed.id, "com.zip.demo");
        assert_eq!(installed.name, "Zip Demo");
        assert!(dest.join("com.zip.demo.sdPlugin/bin/plugin.js").is_file());

        // 2. Existing .sdPlugin directory copy
        let src_dir = root.join("com.dir.demo.sdPlugin");
        fs::create_dir_all(&src_dir).unwrap();
        fs::write(
            src_dir.join("manifest.json"),
            r#"{"UUID":"com.dir.demo","Name":"Dir Demo","Version":"1.0.0"}"#,
        )
        .unwrap();
        let installed_dir = install_plugin_bundle(&src_dir, &dest).expect("install from dir");
        assert_eq!(installed_dir.id, "com.dir.demo");
        assert!(dest.join("com.dir.demo.sdPlugin/manifest.json").is_file());

        // 3. Path traversal rejection
        let evil_zip = root.join("evil.streamDeckPlugin");
        write_zip(
            &evil_zip,
            &[
                (
                    "com.evil.sdPlugin/manifest.json",
                    br#"{"UUID":"com.evil","Name":"Evil"}"#,
                ),
                ("com.evil.sdPlugin/../../escape.txt", b"pwned"),
            ],
        );
        let err = install_plugin_bundle(&evil_zip, &dest).expect_err("must reject traversal");
        assert!(matches!(err, PluginError::PathTraversal(_)));
        assert!(!root.join("escape.txt").exists());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn loopback_websocket_plugin_host_roundtrip() {
        let root = make_temp_dir("ws-host");
        let plugins_dir = root.join("plugins");
        let settings_dir = root.join("settings");
        fs::create_dir_all(&plugins_dir).unwrap();

        let plugin_dir = plugins_dir.join("com.test.live.sdPlugin");
        fs::create_dir_all(&plugin_dir).unwrap();
        fs::write(
            plugin_dir.join("manifest.json"),
            r#"{
                "UUID": "com.test.live",
                "Name": "Live Test Plugin",
                "Version": "1.0.0",
                "CodePath": "plugin.js",
                "SDKVersion": 3,
                "Actions": [
                    { "UUID": "com.test.live.button", "Name": "Button" },
                    { "UUID": "com.test.live.dial", "Name": "Dial", "Controllers": ["Encoder"] }
                ]
            }"#,
        )
        .unwrap();

        let host = PluginHost::with_dirs(
            vec![plugins_dir.clone()],
            plugins_dir.clone(),
            Some(settings_dir.clone()),
        )
        .expect("start PluginHost");

        let (mut client, _) = tungstenite::connect(host.ws_url()).expect("connect ws client");
        client
            .send(Message::Text(
                json!({
                    "event": "registerPlugin",
                    "uuid": "com.test.live"
                })
                .to_string()
                .into(),
            ))
            .expect("send registerPlugin");

        // Wait until host registers the plugin connection.
        let deadline = Instant::now() + Duration::from_secs(3);
        while !host.is_plugin_connected("com.test.live") && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(host.is_plugin_connected("com.test.live"));

        // Host -> Plugin: keyDown, keyUp, dialRotate
        host.send_key_down(
            "com.test.live.button",
            "ctx-key-1",
            "dev-1",
            2,
            1,
            json!({ "count": 0 }),
            0,
        )
        .expect("send keyDown");
        host.send_key_up(
            "com.test.live.button",
            "ctx-key-1",
            "dev-1",
            2,
            1,
            json!({ "count": 1 }),
            0,
        )
        .expect("send keyUp");
        host.send_dial_rotate(
            "com.test.live.dial",
            "ctx-dial-1",
            "dev-1",
            0,
            0,
            json!({}),
            3,
            false,
        )
        .expect("send dialRotate");

        let recv_json = |ws: &mut tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>| -> Value {
            match ws.read().expect("read ws message") {
                Message::Text(text) => serde_json::from_str(text.as_str()).expect("valid json"),
                other => panic!("unexpected ws message: {other:?}"),
            }
        };

        let ev_down = recv_json(&mut client);
        assert_eq!(ev_down["event"], "keyDown");
        assert_eq!(ev_down["action"], "com.test.live.button");
        assert_eq!(ev_down["context"], "ctx-key-1");
        assert_eq!(ev_down["payload"]["coordinates"]["column"], 2);

        let ev_up = recv_json(&mut client);
        assert_eq!(ev_up["event"], "keyUp");
        assert_eq!(ev_up["context"], "ctx-key-1");

        let ev_dial = recv_json(&mut client);
        assert_eq!(ev_dial["event"], "dialRotate");
        assert_eq!(ev_dial["payload"]["ticks"], 3);
        assert_eq!(ev_dial["payload"]["pressed"], false);

        // Plugin -> Host: setTitle, setState, setSettings, showOk, showAlert, getSettings
        for outbound in [
            json!({
                "event": "setTitle",
                "context": "ctx-key-1",
                "payload": { "title": "Pressed 1x" }
            }),
            json!({
                "event": "setState",
                "context": "ctx-key-1",
                "payload": { "state": 1 }
            }),
            json!({
                "event": "setSettings",
                "context": "ctx-key-1",
                "payload": { "count": 1, "label": "hello" }
            }),
            json!({
                "event": "showOk",
                "context": "ctx-key-1"
            }),
            json!({
                "event": "showAlert",
                "context": "ctx-dial-1"
            }),
            json!({
                "event": "getSettings",
                "context": "ctx-key-1"
            }),
        ] {
            client
                .send(Message::Text(outbound.to_string().into()))
                .expect("send plugin command");
        }

        // Plugin receives didReceiveSettings reply for getSettings
        let ev_settings = recv_json(&mut client);
        assert_eq!(ev_settings["event"], "didReceiveSettings");
        assert_eq!(ev_settings["context"], "ctx-key-1");
        assert_eq!(ev_settings["payload"]["settings"]["count"], 1);
        assert_eq!(ev_settings["payload"]["settings"]["label"], "hello");

        // Verify live key states in host
        let states = host.plugin_key_states();
        let key1 = states
            .iter()
            .find(|s| s.context == "ctx-key-1")
            .expect("ctx-key-1 state");
        assert_eq!(key1.title.as_deref(), Some("Pressed 1x"));
        assert_eq!(key1.state, Some(1));
        assert!(key1.ok);
        assert!(!key1.alert);

        let dial1 = states
            .iter()
            .find(|s| s.context == "ctx-dial-1")
            .expect("ctx-dial-1 state");
        assert!(dial1.alert);
        assert!(!dial1.ok);

        // Verify settings persistence in memory and on disk
        assert_eq!(
            host.context_settings("ctx-key-1"),
            Some(json!({ "count": 1, "label": "hello" }))
        );
        let persisted_raw =
            fs::read_to_string(settings_dir.join("plugin_settings.json")).expect("read persisted");
        assert!(persisted_raw.contains("\"label\": \"hello\""));

        drop(client);
        drop(host);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn host_handles_global_settings_feedback_images_and_side_effect_events() {
        let root = make_temp_dir("ws-events");
        let plugins_dir = root.join("plugins");
        let settings_dir = root.join("settings");
        fs::create_dir_all(&plugins_dir).unwrap();

        let host = PluginHost::with_dirs(
            vec![plugins_dir.clone()],
            plugins_dir.clone(),
            Some(settings_dir.clone()),
        )
        .expect("start PluginHost");

        let (mut client, _) = tungstenite::connect(host.ws_url()).expect("connect ws client");
        client
            .send(Message::Text(
                json!({ "event": "registerPlugin", "uuid": "com.test.extra" })
                    .to_string()
                    .into(),
            ))
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        while !host.is_plugin_connected("com.test.extra") && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(host.is_plugin_connected("com.test.extra"));

        // Exercise remaining host -> plugin events
        let dev = PluginDeviceInfo {
            id: "dev-plus".to_string(),
            name: "Stream Deck+".to_string(),
            device_type: 7,
            columns: 4,
            rows: 2,
        };
        host.send_device_did_connect(&dev).unwrap();
        host.send_will_appear(
            "com.test.extra.dial",
            "ctx-e1",
            "dev-plus",
            1,
            0,
            json!({ "gain": 5 }),
            0,
            "Encoder",
        )
        .unwrap();
        host.send_dial_down("com.test.extra.dial", "ctx-e1", "dev-plus", 1, 0, json!({}))
            .unwrap();
        host.send_dial_up("com.test.extra.dial", "ctx-e1", "dev-plus", 1, 0, json!({}))
            .unwrap();
        host.send_touch_tap(
            "com.test.extra.dial",
            "ctx-e1",
            "dev-plus",
            1,
            0,
            json!({}),
            [120, 40],
            true,
        )
        .unwrap();
        host.send_did_receive_settings(
            "com.test.extra.dial",
            "ctx-e1",
            "dev-plus",
            1,
            0,
            json!({ "gain": 8 }),
        )
        .unwrap();
        host.send_will_disappear(
            "com.test.extra.dial",
            "ctx-e1",
            "dev-plus",
            1,
            0,
            json!({}),
            0,
            "Encoder",
        )
        .unwrap();

        let mut received_events = Vec::new();
        for _ in 0..7 {
            if let Message::Text(txt) = client.read().expect("read event") {
                let val: Value = serde_json::from_str(txt.as_str()).unwrap();
                received_events.push(val["event"].as_str().unwrap().to_string());
            }
        }
        assert_eq!(
            received_events,
            vec![
                "deviceDidConnect",
                "willAppear",
                "dialDown",
                "dialUp",
                "touchTap",
                "didReceiveSettings",
                "willDisappear",
            ]
        );

        // Plugin -> Host: setImage, setGlobalSettings, getGlobalSettings, setFeedback,
        // setFeedbackLayout, openUrl, logMessage, switchToProfile, sendToPropertyInspector
        for msg in [
            json!({
                "event": "setImage",
                "context": "ctx-e1",
                "payload": { "image": "data:image/png;base64,AAAA" }
            }),
            json!({
                "event": "setGlobalSettings",
                "context": "com.test.extra",
                "payload": { "apiKey": "secret-token" }
            }),
            json!({
                "event": "setFeedback",
                "context": "ctx-e1",
                "payload": { "title": "Master", "value": "75%" }
            }),
            json!({
                "event": "setFeedbackLayout",
                "context": "ctx-e1",
                "payload": { "layout": "$B1" }
            }),
            json!({
                "event": "openUrl",
                "payload": { "url": "https://example.com" }
            }),
            json!({
                "event": "logMessage",
                "payload": { "message": "plugin ready" }
            }),
            json!({
                "event": "switchToProfile",
                "context": "ctx-e1",
                "device": "dev-plus",
                "payload": { "profile": "Streaming", "page": 1 }
            }),
            json!({
                "event": "sendToPropertyInspector",
                "action": "com.test.extra.dial",
                "context": "ctx-e1",
                "payload": { "channels": ["mic", "music"] }
            }),
            json!({
                "event": "getGlobalSettings",
                "context": "com.test.extra"
            }),
        ] {
            client.send(Message::Text(msg.to_string().into())).unwrap();
        }

        // Wait for didReceiveGlobalSettings reply (acts as barrier for all preceding messages)
        if let Message::Text(txt) = client.read().expect("read global settings reply") {
            let val: Value = serde_json::from_str(txt.as_str()).unwrap();
            assert_eq!(val["event"], "didReceiveGlobalSettings");
            assert_eq!(val["payload"]["settings"]["apiKey"], "secret-token");
        } else {
            panic!("expected text message");
        }

        assert_eq!(
            host.plugin_key_image("ctx-e1").as_deref(),
            Some("data:image/png;base64,AAAA")
        );
        assert_eq!(
            host.global_settings("com.test.extra"),
            Some(json!({ "apiKey": "secret-token" }))
        );
        assert_eq!(
            host.feedback_state("ctx-e1"),
            Some(json!({ "title": "Master", "value": "75%" }))
        );
        assert_eq!(host.feedback_layout("ctx-e1").as_deref(), Some("$B1"));

        let events = host.drain_events();
        assert_eq!(events.len(), 4);
        assert!(matches!(
            &events[0],
            PluginHostEvent::OpenUrl { url, .. } if url == "https://example.com"
        ));
        assert!(matches!(
            &events[1],
            PluginHostEvent::LogMessage { message, .. } if message == "plugin ready"
        ));
        assert!(matches!(
            &events[2],
            PluginHostEvent::SwitchToProfile { profile: Some(p), page: Some(1), .. } if p == "Streaming"
        ));
        assert!(matches!(
            &events[3],
            PluginHostEvent::SendToPropertyInspector { context, .. } if context == "ctx-e1"
        ));

        // Verify stop_plugin disconnects and cleans up
        host.stop_plugin("com.test.extra").unwrap();
        assert!(!host.is_plugin_connected("com.test.extra"));

        drop(client);
        drop(host);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn start_plugin_rejects_encrypted_and_missing_entrypoints() {
        let root = make_temp_dir("start-guards");
        let plugins_dir = root.join("plugins");
        fs::create_dir_all(&plugins_dir).unwrap();

        let enc_dir = plugins_dir.join("com.enc.only.sdPlugin");
        fs::create_dir_all(&enc_dir).unwrap();
        fs::write(enc_dir.join("manifest.json"), b"ELGATOencrypted").unwrap();

        let missing_bin_dir = plugins_dir.join("com.missing.bin.sdPlugin");
        fs::create_dir_all(&missing_bin_dir).unwrap();
        fs::write(
            missing_bin_dir.join("manifest.json"),
            r#"{"UUID":"com.missing.bin","Name":"Missing Bin","CodePath":"bin/does-not-exist.exe"}"#,
        )
        .unwrap();

        let host = PluginHost::with_dirs(vec![plugins_dir.clone()], plugins_dir.clone(), None)
            .expect("start host");

        let listed = host.list_plugins();
        assert_eq!(listed.len(), 2);

        assert!(matches!(
            host.start_plugin("com.enc.only"),
            Err(PluginError::PluginNotRunnable { .. })
        ));
        assert!(matches!(
            host.start_plugin("com.missing.bin"),
            Err(PluginError::PluginNotRunnable { .. })
        ));
        assert!(matches!(
            host.start_plugin("com.nonexistent"),
            Err(PluginError::PluginNotFound(_))
        ));

        drop(host);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn default_plugin_dirs_returns_expected_paths() {
        let dirs = default_plugin_dirs();
        assert!(!dirs.is_empty());
        assert!(
            dirs[0]
                .to_string_lossy()
                .to_ascii_lowercase()
                .contains("deckpad")
        );
    }
}
