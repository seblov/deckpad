//! Elgato Stream Deck `.sdProfile` / `ProfilesV2` reader and writer.
//!
//! Elgato's Stream Deck software stores user profiles on disk as `.sdProfile`
//! directories containing a root `manifest.json` and per-page
//! `Profiles/<page-uuid>/manifest.json` files. Importing these lets DeckPad
//! display and execute a user's existing Stream Deck keys (including macros,
//! hotkeys, app/URL launchers, media keys, folders, and multi-actions) while
//! preserving third-party Elgato plugin actions untouched across export.

use crate::deck::{DeckAction, DeckDeviceKind, DeckKey, DeckPage, DeckProfile, KeyVisual, MediaKey};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum ElgatoProfileError {
    #[error("I/O error reading/writing Elgato profile: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid Elgato profile JSON in {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("profile directory does not contain manifest.json: {0}")]
    MissingManifest(PathBuf),
}

/// Summary of one `.sdProfile` directory discovered on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElgatoProfileSummary {
    pub name: String,
    pub path: PathBuf,
    pub device_kind: DeckDeviceKind,
    pub page_count: usize,
}

/// Default location where Elgato Stream Deck stores `ProfilesV2` on this OS.
pub fn default_elgato_profiles_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").map(|base| {
            PathBuf::from(base)
                .join("Elgato")
                .join("StreamDeck")
                .join("ProfilesV2")
        })
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var_os("HOME").map(|home| {
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("com.elgato.StreamDeck")
                .join("ProfilesV2")
        })
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        None
    }
}

/// Discover all `.sdProfile` directories inside `profiles_root` (e.g. `ProfilesV2`).
pub fn discover_elgato_profiles(profiles_root: &Path) -> Vec<ElgatoProfileSummary> {
    let Ok(entries) = fs::read_dir(profiles_root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let is_sd_profile = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("sdProfile"));
        if !is_sd_profile {
            continue;
        }
        if let Ok(manifest) = read_root_manifest(&path) {
            let name = manifest
                .name
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| {
                    path.file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Elgato Profile")
                        .to_string()
                });
            let device_kind = manifest
                .device
                .as_ref()
                .and_then(|d| d.model.as_deref())
                .map(device_kind_from_elgato_model)
                .unwrap_or(DeckDeviceKind::ElgatoMk2);
            let page_count = manifest
                .pages
                .as_ref()
                .map(|p| p.pages.len())
                .unwrap_or(0)
                .max(1);
            found.push(ElgatoProfileSummary {
                name,
                path,
                device_kind,
                page_count,
            });
        }
    }
    found.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    found
}

/// Import an Elgato `.sdProfile` directory into a DeckPad [`DeckProfile`].
pub fn import_sd_profile(profile_dir: &Path) -> Result<DeckProfile, ElgatoProfileError> {
    let root_manifest = read_root_manifest(profile_dir)?;
    let name = root_manifest
        .name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| {
            profile_dir
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Imported Elgato Profile")
                .to_string()
        });
    let device_kind = root_manifest
        .device
        .as_ref()
        .and_then(|d| d.model.as_deref())
        .map(device_kind_from_elgato_model)
        .unwrap_or(DeckDeviceKind::ElgatoMk2);
    let (_rows, cols) = device_kind.grid_size();

    let profiles_subdir = profile_dir.join("Profiles");
    let mut page_dirs: Vec<(String, PathBuf)> = Vec::new();

    if let Some(pages) = &root_manifest.pages {
        for page_id in &pages.pages {
            let candidate = profiles_subdir.join(page_id);
            if candidate.is_dir() {
                page_dirs.push((page_id.clone(), candidate));
            }
        }
    }

    // Fallback: if Pages.Pages was empty or missing, scan `Profiles/` subdirectories.
    if page_dirs.is_empty() && profiles_subdir.is_dir() {
        let mut discovered: Vec<(String, PathBuf)> = fs::read_dir(&profiles_subdir)?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.join("manifest.json").is_file())
            .map(|p| {
                let id = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("page")
                    .to_string();
                (id, p)
            })
            .collect();
        discovered.sort_by(|a, b| a.0.cmp(&b.0));
        page_dirs = discovered;
    }

    let mut pages = Vec::new();
    for (idx, (page_folder_id, page_dir)) in page_dirs.iter().enumerate() {
        let page_manifest_path = page_dir.join("manifest.json");
        if !page_manifest_path.is_file() {
            continue;
        }
        let raw = fs::read_to_string(&page_manifest_path)?;
        let parsed: ElgatoPageManifest =
            serde_json::from_str(&raw).map_err(|source| ElgatoProfileError::Json {
                path: page_manifest_path.clone(),
                source,
            })?;

        let mut keys = BTreeMap::new();
        for controller in parsed.controllers {
            if controller.kind.as_deref().is_some_and(|k| k != "Keypad") {
                continue;
            }
            for (coord, action_obj) in controller.actions {
                if let Some(key_index) = parse_elgato_coord(&coord, cols) {
                    let key = convert_elgato_action(&action_obj, page_dir);
                    keys.insert(key_index, key);
                }
            }
        }

        let page_id = Uuid::parse_str(page_folder_id).unwrap_or_else(|_| Uuid::new_v4());
        pages.push(DeckPage {
            id: page_id,
            name: format!("Page {}", idx + 1),
            keys,
        });
    }

    if pages.is_empty() {
        pages.push(DeckPage {
            id: Uuid::new_v4(),
            name: "Page 1".into(),
            keys: BTreeMap::new(),
        });
    }

    Ok(DeckProfile {
        id: Uuid::new_v4(),
        name,
        device_kind,
        pages,
    })
}

/// Export a DeckPad [`DeckProfile`] into a valid Elgato `.sdProfile` directory.
///
/// If `dest_dir` does not end in `.sdProfile`, a `<profile-id>.sdProfile` folder is
/// created inside `dest_dir`. Returns the created `.sdProfile` directory path.
pub fn export_sd_profile(
    profile: &DeckProfile,
    dest_dir: &Path,
) -> Result<PathBuf, ElgatoProfileError> {
    let profile_dir = if dest_dir
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sdProfile"))
    {
        dest_dir.to_path_buf()
    } else {
        dest_dir.join(format!("{}.sdProfile", profile.id))
    };

    let profiles_subdir = profile_dir.join("Profiles");
    fs::create_dir_all(&profiles_subdir)?;

    let (_rows, cols) = profile.device_kind.grid_size();
    let mut page_ids = Vec::with_capacity(profile.pages.len());

    for page in &profile.pages {
        let page_id_str = page.id.to_string().to_uppercase();
        let page_dir = profiles_subdir.join(&page_id_str);
        fs::create_dir_all(&page_dir)?;

        let mut actions_map = serde_json::Map::new();
        for (&key_index, deck_key) in &page.keys {
            let coord = format_elgato_coord(key_index, cols);
            actions_map.insert(coord, export_deck_key(deck_key));
        }

        let page_manifest = json!({
            "Controllers": [
                {
                    "Actions": Value::Object(actions_map),
                    "Type": "Keypad"
                }
            ],
            "Icon": "",
            "Name": page.name
        });
        let page_json = serde_json::to_string_pretty(&page_manifest).map_err(|source| {
            ElgatoProfileError::Json {
                path: page_dir.join("manifest.json"),
                source,
            }
        })?;
        fs::write(page_dir.join("manifest.json"), page_json)?;
        page_ids.push(page_id_str);
    }

    let current_page = page_ids.first().cloned().unwrap_or_default();
    let root_manifest = json!({
        "Device": {
            "Model": elgato_model_from_device_kind(profile.device_kind),
            "UUID": ""
        },
        "Name": profile.name,
        "Pages": {
            "Current": current_page,
            "Default": current_page,
            "Pages": page_ids
        },
        "Version": "2.0"
    });
    let root_json = serde_json::to_string_pretty(&root_manifest).map_err(|source| {
        ElgatoProfileError::Json {
            path: profile_dir.join("manifest.json"),
            source,
        }
    })?;
    fs::write(profile_dir.join("manifest.json"), root_json)?;

    Ok(profile_dir)
}

#[derive(Debug, Deserialize)]
struct ElgatoRootManifest {
    #[serde(rename = "Name", default)]
    name: Option<String>,
    #[serde(rename = "Device", default)]
    device: Option<ElgatoDeviceMeta>,
    #[serde(rename = "Pages", default)]
    pages: Option<ElgatoPagesMeta>,
}

#[derive(Debug, Deserialize)]
struct ElgatoDeviceMeta {
    #[serde(rename = "Model", default)]
    model: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ElgatoPagesMeta {
    #[serde(rename = "Pages", default)]
    pages: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ElgatoPageManifest {
    #[serde(rename = "Controllers", default)]
    controllers: Vec<ElgatoController>,
}

#[derive(Debug, Deserialize)]
struct ElgatoController {
    #[serde(rename = "Type", default)]
    kind: Option<String>,
    #[serde(rename = "Actions", default)]
    actions: BTreeMap<String, ElgatoActionEntry>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct ElgatoActionEntry {
    #[serde(rename = "UUID", default)]
    uuid: String,
    #[serde(rename = "Name", default)]
    name: String,
    #[serde(rename = "Settings", default)]
    settings: Value,
    #[serde(rename = "States", default)]
    states: Vec<ElgatoActionState>,
    #[serde(rename = "Actions", default)]
    sub_actions: Vec<ElgatoSubActionGroup>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
struct ElgatoActionState {
    #[serde(rename = "Title", default)]
    title: String,
    #[serde(rename = "Image", default)]
    image: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
struct ElgatoSubActionGroup {
    #[serde(rename = "Actions", default)]
    actions: Vec<ElgatoActionEntry>,
}

fn read_root_manifest(profile_dir: &Path) -> Result<ElgatoRootManifest, ElgatoProfileError> {
    let manifest_path = profile_dir.join("manifest.json");
    if !manifest_path.is_file() {
        return Err(ElgatoProfileError::MissingManifest(profile_dir.to_path_buf()));
    }
    let raw = fs::read_to_string(&manifest_path)?;
    serde_json::from_str(&raw).map_err(|source| ElgatoProfileError::Json {
        path: manifest_path,
        source,
    })
}

/// Map Elgato model code (from `manifest.json`'s `Device.Model`) to [`DeckDeviceKind`].
pub fn device_kind_from_elgato_model(model: &str) -> DeckDeviceKind {
    match model.trim() {
        "20GAT9901" | "20GAT9902" => DeckDeviceKind::ElgatoXl,
        "20GAI9901" | "20GAI9902" => DeckDeviceKind::ElgatoMini,
        "20GAA9901" | "20GAA9902" => DeckDeviceKind::ElgatoOriginal,
        "20GBA9901" => DeckDeviceKind::ElgatoMk2,
        "20GBD9901" => DeckDeviceKind::ElgatoPlus,
        "20GBJ9901" => DeckDeviceKind::ElgatoNeo,
        "20GBF9901" => DeckDeviceKind::ElgatoPedal,
        _ => DeckDeviceKind::ElgatoMk2,
    }
}

/// Map [`DeckDeviceKind`] back to Elgato's `Device.Model` string.
pub fn elgato_model_from_device_kind(kind: DeckDeviceKind) -> &'static str {
    match kind {
        DeckDeviceKind::ElgatoXl => "20GAT9901",
        DeckDeviceKind::ElgatoMini => "20GAI9901",
        DeckDeviceKind::ElgatoOriginal => "20GAA9901",
        DeckDeviceKind::ElgatoMk2 => "20GBA9901",
        DeckDeviceKind::ElgatoPlus => "20GBD9901",
        DeckDeviceKind::ElgatoNeo => "20GBJ9901",
        DeckDeviceKind::ElgatoPedal => "20GBF9901",
        DeckDeviceKind::Virtual { .. } => "20GBA9901",
    }
}

/// Convert Elgato `"col,row"` coordinate string into a 0-based row-major key index.
pub fn parse_elgato_coord(coord: &str, cols: u8) -> Option<usize> {
    let (col_str, row_str) = coord.split_once(',')?;
    let col: usize = col_str.trim().parse().ok()?;
    let row: usize = row_str.trim().parse().ok()?;
    let cols = usize::from(cols.max(1));
    if col >= cols {
        return None;
    }
    Some(row * cols + col)
}

/// Format a 0-based row-major key index into Elgato `"col,row"` notation.
pub fn format_elgato_coord(key_index: usize, cols: u8) -> String {
    let cols = usize::from(cols.max(1));
    let row = key_index / cols;
    let col = key_index % cols;
    format!("{col},{row}")
}

fn convert_elgato_action(entry: &ElgatoActionEntry, page_dir: &Path) -> DeckKey {
    let first_state = entry.states.first();
    let title = first_state
        .map(|s| s.title.trim())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| entry.name.trim())
        .to_string();

    let icon_path = first_state
        .map(|s| s.image.trim())
        .filter(|img| !img.is_empty())
        .map(|img| {
            let candidate = page_dir.join(img);
            if candidate.is_file() {
                candidate
            } else {
                PathBuf::from(img)
            }
        });

    let action = translate_elgato_action(entry);
    DeckKey {
        visual: KeyVisual {
            label: if title.is_empty() {
                default_label_for_action(&action)
            } else {
                title
            },
            icon_path,
            background_hex: None,
            text_color_hex: None,
            show_progress: matches!(action, DeckAction::PlaySound { .. }),
        },
        action,
    }
}

fn translate_elgato_action(entry: &ElgatoActionEntry) -> DeckAction {
    let uuid = entry.uuid.as_str();
    match uuid {
        "com.elgato.streamdeck.system.hotkey" => {
            let chord = extract_elgato_hotkey(&entry.settings);
            DeckAction::SendHotkey { chord }
        }
        "com.elgato.streamdeck.system.open" => {
            let path = entry
                .settings
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim_matches('"')
                .to_string();
            DeckAction::RunCommand {
                program: path,
                args: Vec::new(),
            }
        }
        "com.elgato.streamdeck.system.website" => {
            let url = entry
                .settings
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            DeckAction::OpenUrl { url }
        }
        "com.elgato.streamdeck.system.text" => {
            let text = entry
                .settings
                .get("pastedText")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let press_enter = entry
                .settings
                .get("isSendingEnter")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            DeckAction::TypeText { text, press_enter }
        }
        "com.elgato.streamdeck.system.multimedia" => {
            let code = entry
                .settings
                .get("actionIdx")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let media_key = match code {
                0 => MediaKey::PlayPause,
                2 => MediaKey::NextTrack,
                3 => MediaKey::PrevTrack,
                4 => MediaKey::VolumeDown,
                5 => MediaKey::VolumeUp,
                6 => MediaKey::Mute,
                _ => MediaKey::PlayPause,
            };
            DeckAction::MediaControl(media_key)
        }
        "com.elgato.streamdeck.multiactions.delay" => {
            let millis = entry
                .settings
                .get("delay")
                .and_then(Value::as_u64)
                .unwrap_or(100);
            DeckAction::Delay { millis }
        }
        "com.elgato.streamdeck.multiactions.routine" => {
            let actions = entry
                .sub_actions
                .iter()
                .flat_map(|group| group.actions.iter())
                .map(translate_elgato_action)
                .collect();
            DeckAction::MultiAction { actions }
        }
        "com.elgato.streamdeck.profile.backtoparent" => DeckAction::NavigateBack,
        "com.elgato.streamdeck.page.next" => DeckAction::SwitchPage { page_index: 1 },
        "com.elgato.streamdeck.page.previous" => DeckAction::SwitchPage { page_index: 0 },
        "dev.seblov.deckpad.stop-all" => DeckAction::StopAll,
        "dev.seblov.deckpad.toggle-pause" => DeckAction::TogglePause,
        "dev.seblov.deckpad.toggle-mic-mute" => DeckAction::ToggleMicMute,
        _ => DeckAction::PluginAction {
            uuid: entry.uuid.clone(),
            name: if entry.name.is_empty() {
                entry.uuid.clone()
            } else {
                entry.name.clone()
            },
            settings: entry.settings.clone(),
        },
    }
}

fn extract_elgato_hotkey(settings: &Value) -> String {
    if let Some(chord) = settings.get("chord").and_then(Value::as_str)
        && !chord.trim().is_empty()
    {
        return chord.trim().to_string();
    }
    let Some(hotkeys) = settings.get("Hotkeys").and_then(Value::as_array) else {
        return String::new();
    };
    let Some(first) = hotkeys.first() else {
        return String::new();
    };
    let mut parts: Vec<String> = Vec::new();
    if first.get("KeyCtrl").and_then(Value::as_bool).unwrap_or(false) {
        parts.push("Ctrl".into());
    }
    if first.get("KeyOption").and_then(Value::as_bool).unwrap_or(false) {
        parts.push("Alt".into());
    }
    if first.get("KeyShift").and_then(Value::as_bool).unwrap_or(false) {
        parts.push("Shift".into());
    }
    if first.get("KeyCmd").and_then(Value::as_bool).unwrap_or(false) {
        parts.push("Super".into());
    }
    if let Some(vk) = first.get("NativeCode").and_then(Value::as_u64) {
        parts.push(vk_to_key_name(vk as u32));
    }
    parts.join("+")
}

fn vk_to_key_name(vk: u32) -> String {
    match vk {
        0x30..=0x39 => char::from_u32(vk).map(|c| c.to_string()).unwrap_or_default(),
        0x41..=0x5A => char::from_u32(vk).map(|c| c.to_string()).unwrap_or_default(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x20 => "Space".into(),
        0x0D => "Enter".into(),
        0x09 => "Tab".into(),
        0x1B => "Esc".into(),
        0x08 => "Backspace".into(),
        0x2E => "Delete".into(),
        0x25 => "Left".into(),
        0x26 => "Up".into(),
        0x27 => "Right".into(),
        0x28 => "Down".into(),
        other => format!("VK_{other:02X}"),
    }
}

fn export_deck_key(key: &DeckKey) -> Value {
    let title = key.visual.label.clone();
    let image = key
        .visual
        .icon_path
        .as_ref()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();

    let (uuid, name, settings, sub_actions) = match &key.action {
        DeckAction::SendHotkey { chord } => (
            "com.elgato.streamdeck.system.hotkey".to_string(),
            "Hotkey".to_string(),
            json!({ "chord": chord }),
            Vec::new(),
        ),
        DeckAction::RunCommand { program, args } => (
            "com.elgato.streamdeck.system.open".to_string(),
            "Open".to_string(),
            json!({ "path": program, "args": args }),
            Vec::new(),
        ),
        DeckAction::OpenUrl { url } => (
            "com.elgato.streamdeck.system.website".to_string(),
            "Website".to_string(),
            json!({ "path": url }),
            Vec::new(),
        ),
        DeckAction::TypeText { text, press_enter } => (
            "com.elgato.streamdeck.system.text".to_string(),
            "Text".to_string(),
            json!({ "pastedText": text, "isSendingEnter": press_enter }),
            Vec::new(),
        ),
        DeckAction::MediaControl(media) => {
            let idx = match media {
                MediaKey::PlayPause => 0,
                MediaKey::NextTrack => 2,
                MediaKey::PrevTrack => 3,
                MediaKey::VolumeDown => 4,
                MediaKey::VolumeUp => 5,
                MediaKey::Mute => 6,
            };
            (
                "com.elgato.streamdeck.system.multimedia".to_string(),
                "Multimedia".to_string(),
                json!({ "actionIdx": idx }),
                Vec::new(),
            )
        }
        DeckAction::Delay { millis } => (
            "com.elgato.streamdeck.multiactions.delay".to_string(),
            "Delay".to_string(),
            json!({ "delay": millis }),
            Vec::new(),
        ),
        DeckAction::MultiAction { actions } => {
            let nested: Vec<Value> = actions
                .iter()
                .map(|act| {
                    export_deck_key(&DeckKey {
                        visual: KeyVisual::default(),
                        action: act.clone(),
                    })
                })
                .collect();
            (
                "com.elgato.streamdeck.multiactions.routine".to_string(),
                "Multi Action".to_string(),
                json!({}),
                vec![json!({ "Actions": nested })],
            )
        }
        DeckAction::StopAll => (
            "dev.seblov.deckpad.stop-all".to_string(),
            "Stop All Sounds".to_string(),
            json!({}),
            Vec::new(),
        ),
        DeckAction::TogglePause => (
            "dev.seblov.deckpad.toggle-pause".to_string(),
            "Toggle Pause".to_string(),
            json!({}),
            Vec::new(),
        ),
        DeckAction::ToggleMicMute => (
            "dev.seblov.deckpad.toggle-mic-mute".to_string(),
            "Toggle Mic Mute".to_string(),
            json!({}),
            Vec::new(),
        ),
        DeckAction::PlaySound { sound_id, routing } => (
            "dev.seblov.deckpad.play-sound".to_string(),
            "Play Sound".to_string(),
            json!({ "soundId": sound_id, "routing": routing }),
            Vec::new(),
        ),
        DeckAction::PluginAction {
            uuid,
            name,
            settings,
        } => (uuid.clone(), name.clone(), settings.clone(), Vec::new()),
        other => (
            "dev.seblov.deckpad.action".to_string(),
            default_label_for_action(other),
            serde_json::to_value(other).unwrap_or_else(|_| json!({})),
            Vec::new(),
        ),
    };

    let mut obj = json!({
        "Name": name,
        "Settings": settings,
        "State": 0,
        "States": [
            {
                "Image": image,
                "Title": title
            }
        ],
        "UUID": uuid
    });
    if !sub_actions.is_empty() {
        obj["Actions"] = Value::Array(sub_actions);
    }
    obj
}

fn default_label_for_action(action: &DeckAction) -> String {
    match action {
        DeckAction::SendHotkey { chord } if !chord.is_empty() => chord.clone(),
        DeckAction::SendHotkey { .. } => "Hotkey".into(),
        DeckAction::RunCommand { program, .. } if !program.is_empty() => Path::new(program)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Run")
            .to_string(),
        DeckAction::RunCommand { .. } => "Open App".into(),
        DeckAction::OpenUrl { .. } => "Website".into(),
        DeckAction::TypeText { .. } => "Text".into(),
        DeckAction::Delay { millis } => format!("Delay {millis}ms"),
        DeckAction::MultiAction { .. } => "Multi Action".into(),
        DeckAction::MediaControl(k) => format!("{k:?}"),
        DeckAction::PluginAction { name, .. } => name.clone(),
        DeckAction::StopAll => "Stop All".into(),
        DeckAction::TogglePause => "Pause".into(),
        DeckAction::ToggleMicMute => "Mic Mute".into(),
        _ => "Action".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_elgato_xl_profile_and_preserves_macros_and_plugins() {
        let dir = std::env::temp_dir().join(format!("deckpad-elgato-test-{}", Uuid::new_v4()));
        let profile_dir = dir.join("MyXL.sdProfile");
        let page_id = "11111111-1111-1111-1111-111111111111";
        let page_dir = profile_dir.join("Profiles").join(page_id);
        fs::create_dir_all(&page_dir).unwrap();

        fs::write(
            profile_dir.join("manifest.json"),
            r#"{
                "Device": { "Model": "20GAT9901", "UUID": "XL-1" },
                "Name": "Streaming XL",
                "Pages": { "Current": "11111111-1111-1111-1111-111111111111", "Pages": ["11111111-1111-1111-1111-111111111111"] },
                "Version": "2.0"
            }"#,
        )
        .unwrap();

        fs::write(
            page_dir.join("manifest.json"),
            r#"{
                "Controllers": [{
                    "Type": "Keypad",
                    "Actions": {
                        "0,0": {
                            "UUID": "com.elgato.streamdeck.system.hotkey",
                            "Name": "Hotkey",
                            "Settings": { "Hotkeys": [{ "KeyCtrl": true, "KeyShift": true, "NativeCode": 77 }] },
                            "States": [{ "Title": "Mute Macro" }]
                        },
                        "1,0": {
                            "UUID": "com.elgato.streamdeck.system.website",
                            "Name": "Website",
                            "Settings": { "path": "https://github.com/seblov/deckpad" },
                            "States": [{ "Title": "DeckPad" }]
                        },
                        "0,1": {
                            "UUID": "com.elgato.wavelink.mute",
                            "Name": "Wave Link Mute",
                            "Settings": { "channel": "Game" },
                            "States": [{ "Title": "Game Mute" }]
                        }
                    }
                }]
            }"#,
        )
        .unwrap();

        let discovered = discover_elgato_profiles(&dir);
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].name, "Streaming XL");
        assert_eq!(discovered[0].device_kind, DeckDeviceKind::ElgatoXl);

        let profile = import_sd_profile(&profile_dir).unwrap();
        assert_eq!(profile.device_kind, DeckDeviceKind::ElgatoXl);
        assert_eq!(profile.pages.len(), 1);
        let page = &profile.pages[0];

        // Top-left key (0,0) -> index 0
        let k0 = page.keys.get(&0).unwrap();
        assert_eq!(k0.visual.label, "Mute Macro");
        assert_eq!(
            k0.action,
            DeckAction::SendHotkey {
                chord: "Ctrl+Shift+M".into()
            }
        );

        // (1,0) -> index 1
        let k1 = page.keys.get(&1).unwrap();
        assert_eq!(
            k1.action,
            DeckAction::OpenUrl {
                url: "https://github.com/seblov/deckpad".into()
            }
        );

        // (0,1) on 8-column XL -> index 8 (preserved third-party plugin!)
        let k8 = page.keys.get(&8).unwrap();
        assert_eq!(k8.visual.label, "Game Mute");
        assert!(matches!(
            &k8.action,
            DeckAction::PluginAction { uuid, .. } if uuid == "com.elgato.wavelink.mute"
        ));

        // Round-trip export -> import preserves all keys including the third-party plugin!
        let export_root = dir.join("exported");
        let exported_dir = export_sd_profile(&profile, &export_root).unwrap();
        let reimported = import_sd_profile(&exported_dir).unwrap();
        assert_eq!(reimported.device_kind, DeckDeviceKind::ElgatoXl);
        assert_eq!(reimported.pages[0].keys.len(), 3);
        assert_eq!(reimported.pages[0].keys[&0].action, k0.action);
        assert_eq!(reimported.pages[0].keys[&8].action, k8.action);

        let _ = fs::remove_dir_all(&dir);
    }
}
