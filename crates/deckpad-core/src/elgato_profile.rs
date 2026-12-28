//! Elgato Stream Deck `.sdProfile` / `ProfilesV2` / `.streamDeckProfile` reader and writer.
//!
//! Elgato's Stream Deck software stores user profiles on disk as `.sdProfile`
//! directories containing a root `manifest.json` and per-page
//! `Profiles/<page-uuid>/manifest.json` files, and exports them as
//! `.streamDeckProfile` ZIP archives wrapping a `.sdProfile` folder (or the
//! manifest at the archive root). Importing these lets DeckPad display and
//! execute a user's existing Stream Deck keys (including macros, hotkeys,
//! app/URL launchers, media keys, folders, and multi-actions) while preserving
//! third-party Elgato plugin actions untouched across export.

use crate::deck::{
    DeckAction, DeckDeviceKind, DeckKey, DeckPage, DeckProfile, DialBinding, KeyVisual, MediaKey,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use thiserror::Error;
use uuid::Uuid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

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
    #[error("invalid Elgato profile archive: {0}")]
    Zip(#[from] zip::result::ZipError),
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

/// Import an Elgato profile into a DeckPad [`DeckProfile`].
///
/// Accepts a `.sdProfile` directory, a `manifest.json` path (imports its parent
/// directory), or a `.streamDeckProfile` / `.zip` archive (or any file starting
/// with the ZIP magic bytes).
pub fn import_sd_profile(path: &Path) -> Result<DeckProfile, ElgatoProfileError> {
    if path.is_dir() {
        return import_sd_profile_dir(path);
    }
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("manifest.json"))
    {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        return import_sd_profile_dir(parent);
    }
    let is_archive = path.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
        ext.eq_ignore_ascii_case("streamDeckProfile") || ext.eq_ignore_ascii_case("zip")
    }) || has_zip_magic(path);
    if is_archive {
        return import_sd_profile_zip(path);
    }
    Err(ElgatoProfileError::MissingManifest(path.to_path_buf()))
}

fn has_zip_magic(path: &Path) -> bool {
    let Ok(mut file) = fs::File::open(path) else {
        return false;
    };
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic).is_ok() && magic == *b"PK\x03\x04"
}

fn import_sd_profile_zip(archive_path: &Path) -> Result<DeckProfile, ElgatoProfileError> {
    let temp_root = std::env::temp_dir().join(format!("deckpad-elgato-{}", Uuid::new_v4()));
    fs::create_dir_all(&temp_root)?;
    let result = (|| {
        extract_zip(archive_path, &temp_root)?;
        let root = find_sd_profile_root(&temp_root)
            .ok_or_else(|| ElgatoProfileError::MissingManifest(temp_root.clone()))?;
        let mut profile = import_sd_profile_dir(&root)?;
        persist_extracted_icons(&mut profile, &temp_root)?;
        Ok(profile)
    })();
    let _ = fs::remove_dir_all(&temp_root);
    result
}

fn extract_zip(archive_path: &Path, dest: &Path) -> Result<(), ElgatoProfileError> {
    let mut archive = ZipArchive::new(fs::File::open(archive_path)?)?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        // Skip entries with absolute paths or `..` components to prevent zip-slip.
        let Some(relative) = entry.enclosed_name() else {
            continue;
        };
        let out_path = dest.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(&out_path)?;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = fs::File::create(&out_path)?;
            std::io::copy(&mut entry, &mut out)?;
        }
    }
    Ok(())
}

fn find_sd_profile_root(extracted: &Path) -> Option<PathBuf> {
    const MAX_DEPTH: usize = 6;
    let mut queue = std::collections::VecDeque::new();
    queue.push_back((0usize, extracted.to_path_buf()));
    let mut candidates: Vec<(usize, PathBuf)> = Vec::new();

    while let Some((depth, dir)) = queue.pop_front() {
        if dir.join("manifest.json").is_file() {
            candidates.push((depth, dir.clone()));
        }
        if depth >= MAX_DEPTH {
            continue;
        }
        if let Ok(entries) = fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    queue.push_back((depth + 1, path));
                }
            }
        }
    }

    candidates.sort_by_key(|(depth, path)| {
        let is_sd_profile = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("sdProfile"));
        let has_profiles_dir = path.join("Profiles").is_dir();
        (!is_sd_profile, !has_profiles_dir, *depth, path.clone())
    });
    candidates.into_iter().next().map(|(_, path)| path)
}

/// Copy icons extracted from an archive into a persistent cache so imported
/// key visuals do not point into the temporary extraction directory.
fn persist_extracted_icons(
    profile: &mut DeckProfile,
    extracted_root: &Path,
) -> Result<(), ElgatoProfileError> {
    let cache_root = icon_cache_root().join(profile.id.to_string());
    let canon_root = fs::canonicalize(extracted_root)?;
    for page in &mut profile.pages {
        for key in page.keys.values_mut() {
            let Some(icon_path) = key.visual.icon_path.as_ref() else {
                continue;
            };
            let Ok(src) = fs::canonicalize(icon_path) else {
                continue;
            };
            if !src.starts_with(&canon_root) || !src.is_file() {
                continue;
            }
            let Ok(relative) = src.strip_prefix(&canon_root) else {
                continue;
            };
            let Some(tail) = relative
                .components()
                .map(|component| match component {
                    Component::Normal(part) => Some(part.to_os_string()),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()
            else {
                continue;
            };
            if tail.is_empty() {
                continue;
            }
            let dest = tail
                .iter()
                .fold(cache_root.clone(), |path, part| path.join(part));
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&src, &dest)?;
            key.visual.icon_path = Some(dest);
        }
    }
    Ok(())
}

fn icon_cache_root() -> PathBuf {
    crate::config::default_config_path()
        .and_then(|path| path.parent().map(|dir| dir.join("elgato-icons")))
        .unwrap_or_else(|| std::env::temp_dir().join("deckpad-elgato-icons"))
}

fn import_sd_profile_dir(profile_dir: &Path) -> Result<DeckProfile, ElgatoProfileError> {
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
    // Manifests reference page UUIDs in lowercase while `Profiles/` folders are often uppercase,
    // so index folders case-insensitively.
    let mut profile_dirs: BTreeMap<String, PathBuf> = BTreeMap::new();
    if profiles_subdir.is_dir() {
        for entry in fs::read_dir(&profiles_subdir)?.flatten() {
            let path = entry.path();
            if !path.is_dir() || !path.join("manifest.json").is_file() {
                continue;
            }
            if let Some(folder_name) = path.file_name().and_then(|n| n.to_str()) {
                profile_dirs.insert(folder_name.to_ascii_lowercase(), path);
            }
        }
    }
    let find_page_dir = |page_id: &str| -> Option<(String, PathBuf)> {
        if !is_single_normal_component(page_id) {
            return None;
        }
        let key = page_id.to_ascii_lowercase();
        let dir = profile_dirs.get(&key)?;
        Some((key, dir.clone()))
    };

    // Prefer `Pages.Pages`; `Pages.Default` is often an empty template page.
    let mut primary_ids: Vec<String> = Vec::new();
    if let Some(pages) = &root_manifest.pages {
        for page_id in &pages.pages {
            if !primary_ids.iter().any(|id| id.eq_ignore_ascii_case(page_id)) {
                primary_ids.push(page_id.clone());
            }
        }
        if !primary_ids.iter().any(|id| find_page_dir(id).is_some()) {
            primary_ids.clear();
            for fallback in [pages.default_page.as_deref(), pages.current_page.as_deref()]
                .into_iter()
                .flatten()
            {
                if !primary_ids.iter().any(|id| id.eq_ignore_ascii_case(fallback)) {
                    primary_ids.push(fallback.to_string());
                }
            }
        }
    }
    let mut primary_dirs: Vec<(String, PathBuf)> = Vec::new();
    for page_id in &primary_ids {
        if let Some(found) = find_page_dir(page_id)
            && !primary_dirs.iter().any(|(key, _)| key == &found.0)
        {
            primary_dirs.push(found);
        }
    }
    // Fallback: if no manifest page reference resolved, scan `Profiles/` subdirectories.
    if primary_dirs.is_empty() {
        primary_dirs = profile_dirs
            .iter()
            .map(|(key, dir)| (key.clone(), dir.clone()))
            .collect();
    }

    let mut work: Vec<ElgatoPendingPage> = Vec::new();
    let mut index_by_key: HashMap<String, usize> = HashMap::new();
    for (idx, (key, dir)) in primary_dirs.into_iter().enumerate() {
        let id = Uuid::parse_str(&key).unwrap_or_else(|_| Uuid::new_v4());
        index_by_key.insert(key.clone(), idx);
        work.push(ElgatoPendingPage {
            dir,
            name: format!("Page {}", idx + 1),
            parent: None,
            id,
        });
    }

    let mut pages = Vec::with_capacity(work.len());
    let mut folder_count = 0usize;
    let mut cursor = 0usize;
    while cursor < work.len() {
        let page_dir = work[cursor].dir.clone();
        let parent_idx = work[cursor].parent;
        let page_id = work[cursor].id;
        let page_name = work[cursor].name.clone();

        let page_manifest_path = page_dir.join("manifest.json");
        let raw = fs::read_to_string(&page_manifest_path)?;
        let parsed: ElgatoPageManifest =
            serde_json::from_str(&raw).map_err(|source| ElgatoProfileError::Json {
                path: page_manifest_path.clone(),
                source,
            })?;

        let mut keys = BTreeMap::new();
        let mut dials = BTreeMap::new();
        for controller in parsed.controllers.unwrap_or_default() {
            match controller.kind.as_deref() {
                Some("Encoder") => {
                    for (coord, action_obj) in controller.actions.unwrap_or_default() {
                        let Some(dial_index) = parse_elgato_dial_index(&coord) else {
                            continue;
                        };
                        dials.insert(dial_index, convert_elgato_dial(&action_obj));
                    }
                    continue;
                }
                Some(kind) if kind != "Keypad" => continue,
                _ => {}
            }
            for (coord, action_obj) in controller.actions.unwrap_or_default() {
                let Some(key_index) = parse_elgato_coord(&coord, cols) else {
                    continue;
                };
                let mut child_page: Option<(usize, String)> = None;
                if action_obj.uuid == OPEN_CHILD_UUID {
                    let target = action_obj
                        .settings
                        .get("ProfileUUID")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if let Some((child_key, child_dir)) = find_page_dir(target) {
                        let child_idx = match index_by_key.get(&child_key) {
                            Some(&existing) => existing,
                            None => {
                                folder_count += 1;
                                let idx = work.len();
                                let button_title = action_obj
                                    .states
                                    .first()
                                    .map(|s| s.title.trim())
                                    .filter(|t| !t.is_empty());
                                let folder_name = button_title
                                    .map(str::to_string)
                                    .unwrap_or_else(|| format!("Folder {folder_count}"));
                                let child_id = Uuid::parse_str(&child_key)
                                    .unwrap_or_else(|_| Uuid::new_v4());
                                index_by_key.insert(child_key.clone(), idx);
                                work.push(ElgatoPendingPage {
                                    dir: child_dir,
                                    name: folder_name,
                                    parent: Some(cursor),
                                    id: child_id,
                                });
                                idx
                            }
                        };
                        child_page = Some((child_idx, work[child_idx].name.clone()));
                    }
                }
                let ctx = ElgatoActionContext {
                    parent_page: parent_idx,
                    child_page,
                };
                let key = convert_elgato_action(&action_obj, &page_dir, &ctx);
                keys.insert(key_index, key);
            }
        }

        pages.push(DeckPage {
            id: page_id,
            name: page_name,
            keys,
            dials,
        });
        cursor += 1;
    }

    if pages.is_empty() {
        pages.push(DeckPage {
            id: Uuid::new_v4(),
            name: "Page 1".into(),
            keys: BTreeMap::new(),
            dials: BTreeMap::new(),
        });
    }

    Ok(DeckProfile {
        id: Uuid::new_v4(),
        name,
        device_kind,
        pages,
    })
}

struct ElgatoPendingPage {
    dir: PathBuf,
    name: String,
    parent: Option<usize>,
    id: Uuid,
}

/// Export a DeckPad [`DeckProfile`] as an Elgato `.sdProfile` directory or
/// `.streamDeckProfile` ZIP archive.
///
/// If `dest_path` ends in `.streamDeckProfile` or `.zip`, a ZIP archive
/// containing `<profile-name>.sdProfile/...` is written at `dest_path`.
/// Otherwise, if `dest_path` does not end in `.sdProfile`, a
/// `<profile-id>.sdProfile` folder is created inside `dest_path`.
/// Returns the created `.sdProfile` directory or archive path.
pub fn export_sd_profile(
    profile: &DeckProfile,
    dest_path: &Path,
) -> Result<PathBuf, ElgatoProfileError> {
    let ext = dest_path.extension().and_then(|e| e.to_str());
    if ext.is_some_and(|ext| {
        ext.eq_ignore_ascii_case("streamDeckProfile") || ext.eq_ignore_ascii_case("zip")
    }) {
        return export_sd_profile_zip(profile, dest_path);
    }
    let profile_dir = if ext.is_some_and(|ext| ext.eq_ignore_ascii_case("sdProfile")) {
        dest_path.to_path_buf()
    } else {
        dest_path.join(format!("{}.sdProfile", profile.id))
    };
    export_sd_profile_dir(profile, &profile_dir)?;
    Ok(profile_dir)
}

fn profile_folder_name(profile: &DeckProfile) -> String {
    let cleaned: String = profile
        .name
        .trim()
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    if cleaned.is_empty() {
        format!("{}.sdProfile", profile.id)
    } else {
        format!("{cleaned}.sdProfile")
    }
}

fn export_sd_profile_zip(
    profile: &DeckProfile,
    dest_zip: &Path,
) -> Result<PathBuf, ElgatoProfileError> {
    if let Some(parent) = dest_zip.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let temp_root = std::env::temp_dir().join(format!("deckpad-elgato-export-{}", Uuid::new_v4()));
    let folder_name = profile_folder_name(profile);
    let result = (|| {
        let profile_dir = temp_root.join(&folder_name);
        export_sd_profile_dir(profile, &profile_dir)?;
        let mut writer = ZipWriter::new(fs::File::create(dest_zip)?);
        let options =
            SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        add_dir_to_zip(&mut writer, &profile_dir, &folder_name, options)?;
        writer.finish()?;
        Ok(dest_zip.to_path_buf())
    })();
    let _ = fs::remove_dir_all(&temp_root);
    result
}

fn add_dir_to_zip(
    writer: &mut ZipWriter<fs::File>,
    dir: &Path,
    zip_prefix: &str,
    options: SimpleFileOptions,
) -> Result<(), ElgatoProfileError> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let name = format!("{zip_prefix}/{}", entry.file_name().to_string_lossy());
        if path.is_dir() {
            add_dir_to_zip(writer, &path, &name, options)?;
        } else {
            writer.start_file(name, options)?;
            let mut file = fs::File::open(&path)?;
            std::io::copy(&mut file, writer)?;
        }
    }
    Ok(())
}

fn export_sd_profile_dir(
    profile: &DeckProfile,
    profile_dir: &Path,
) -> Result<(), ElgatoProfileError> {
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

        let mut controllers = vec![json!({
            "Actions": Value::Object(actions_map),
            "Type": "Keypad"
        })];
        if !page.dials.is_empty() {
            let mut dial_actions = serde_json::Map::new();
            for (&dial_index, dial_binding) in &page.dials {
                if dial_index < 4 {
                    dial_actions.insert(format!("{dial_index},0"), export_dial_binding(dial_binding));
                }
            }
            if !dial_actions.is_empty() {
                controllers.push(json!({
                    "Actions": Value::Object(dial_actions),
                    "Type": "Encoder"
                }));
            }
        }

        let page_manifest = json!({
            "Controllers": controllers,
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

    Ok(())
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
    #[serde(rename = "Current", default)]
    current_page: Option<String>,
    #[serde(rename = "Default", default)]
    default_page: Option<String>,
    #[serde(
        rename = "Pages",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    pages: Vec<String>,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Deserialize)]
struct ElgatoPageManifest {
    #[serde(rename = "Controllers", default)]
    controllers: Option<Vec<ElgatoController>>,
}

#[derive(Debug, Deserialize)]
struct ElgatoController {
    #[serde(rename = "Type", default)]
    kind: Option<String>,
    #[serde(rename = "Actions", default)]
    actions: Option<BTreeMap<String, ElgatoActionEntry>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct ElgatoActionEntry {
    #[serde(
        rename = "UUID",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    uuid: String,
    #[serde(
        rename = "Name",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    name: String,
    #[serde(
        rename = "Settings",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    settings: Value,
    #[serde(
        rename = "States",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    states: Vec<ElgatoActionState>,
    #[serde(
        rename = "Actions",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    sub_actions: Vec<ElgatoSubActionGroup>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
struct ElgatoActionState {
    #[serde(
        rename = "Title",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    title: String,
    #[serde(
        rename = "Image",
        default,
        deserialize_with = "deserialize_null_default"
    )]
    image: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
struct ElgatoSubActionGroup {
    #[serde(
        rename = "Actions",
        default,
        deserialize_with = "deserialize_null_default"
    )]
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

/// Reject absolute paths and parent traversal in manifest `Image` entries.
fn is_safe_manifest_image_path(value: &str) -> bool {
    !value.is_empty()
        && !Path::new(value).components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
}

/// Elgato page IDs are directory names under `Profiles/`: require one normal component.
fn is_single_normal_component(value: &str) -> bool {
    let mut components = Path::new(value).components();
    matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
}

const OPEN_CHILD_UUID: &str = "com.elgato.streamdeck.profile.openchild";
const BACK_TO_PARENT_UUID: &str = "com.elgato.streamdeck.profile.backtoparent";
const SOUNDPAD_PLAY_UUID: &str = "com.barraider.soundpadplay";
const SOUNDPAD_STOP_UUID: &str = "com.barraider.soundpadstop";
const DECKPAD_DIAL_UUID: &str = "dev.seblov.deckpad.dial";

fn parse_elgato_dial_index(coord: &str) -> Option<usize> {
    let idx = parse_elgato_coord(coord, 4).or_else(|| coord.trim().parse::<usize>().ok())?;
    (idx < 4).then_some(idx)
}

fn extract_elgato_brightness(settings: &Value) -> u8 {
    for key in ["value", "brightness", "percent"] {
        let Some(val) = settings.get(key) else {
            continue;
        };
        let parsed = match val {
            Value::Number(n) => n.as_u64(),
            Value::String(s) => s.trim().parse::<u64>().ok(),
            _ => None,
        };
        if let Some(num) = parsed {
            return num.min(100) as u8;
        }
    }
    80
}

fn convert_elgato_dial(entry: &ElgatoActionEntry) -> DialBinding {
    let label = entry
        .states
        .first()
        .map(|s| s.title.trim())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let name = entry.name.trim();
            (!name.is_empty()).then(|| name.to_string())
        })
        .unwrap_or_default();

    if entry.uuid == DECKPAD_DIAL_UUID {
        let turn_cw = entry
            .settings
            .get("turn_cw")
            .and_then(|v| serde_json::from_value::<DeckAction>(v.clone()).ok())
            .map(Box::new);
        let turn_ccw = entry
            .settings
            .get("turn_ccw")
            .and_then(|v| serde_json::from_value::<DeckAction>(v.clone()).ok())
            .map(Box::new);
        let press = entry
            .settings
            .get("press")
            .and_then(|v| serde_json::from_value::<DeckAction>(v.clone()).ok())
            .map(Box::new);
        let touch_tap = entry
            .settings
            .get("touch_tap")
            .and_then(|v| serde_json::from_value::<DeckAction>(v.clone()).ok())
            .map(Box::new);
        return DialBinding {
            label,
            turn_cw,
            turn_ccw,
            press,
            touch_tap,
        };
    }

    match entry.uuid.as_str() {
        "com.elgato.streamdeck.system.multimedia" => DialBinding {
            label: if label.is_empty() {
                "Volume".into()
            } else {
                label
            },
            turn_cw: Some(Box::new(DeckAction::MediaControl(MediaKey::VolumeUp))),
            turn_ccw: Some(Box::new(DeckAction::MediaControl(MediaKey::VolumeDown))),
            press: Some(Box::new(DeckAction::MediaControl(MediaKey::Mute))),
            touch_tap: Some(Box::new(DeckAction::MediaControl(MediaKey::PlayPause))),
        },
        "com.elgato.streamdeck.system.keybrightness" => {
            let percent = extract_elgato_brightness(&entry.settings);
            DialBinding {
                label: if label.is_empty() {
                    "Brightness".into()
                } else {
                    label
                },
                turn_cw: Some(Box::new(DeckAction::SetBrightness {
                    percent: percent.clamp(10, 100),
                })),
                turn_ccw: Some(Box::new(DeckAction::SetBrightness {
                    percent: percent.saturating_sub(25),
                })),
                press: Some(Box::new(DeckAction::SleepDeck)),
                touch_tap: None,
            }
        }
        _ => {
            let action = translate_elgato_action(entry, &ElgatoActionContext::default());
            let resolved_label = if label.is_empty() {
                default_label_for_action(&action)
            } else {
                label
            };
            DialBinding {
                label: resolved_label,
                turn_cw: None,
                turn_ccw: None,
                press: Some(Box::new(action)),
                touch_tap: None,
            }
        }
    }
}

fn export_dial_binding(binding: &DialBinding) -> Value {
    let mut settings = serde_json::Map::new();
    if let Some(action) = &binding.turn_cw
        && let Ok(val) = serde_json::to_value(action)
    {
        settings.insert("turn_cw".to_string(), val);
    }
    if let Some(action) = &binding.turn_ccw
        && let Ok(val) = serde_json::to_value(action)
    {
        settings.insert("turn_ccw".to_string(), val);
    }
    if let Some(action) = &binding.press
        && let Ok(val) = serde_json::to_value(action)
    {
        settings.insert("press".to_string(), val);
    }
    if let Some(action) = &binding.touch_tap
        && let Ok(val) = serde_json::to_value(action)
    {
        settings.insert("touch_tap".to_string(), val);
    }
    json!({
        "Name": if binding.label.is_empty() { "Dial" } else { binding.label.as_str() },
        "Settings": Value::Object(settings),
        "State": 0,
        "States": [
            {
                "Image": "",
                "Title": binding.label
            }
        ],
        "UUID": DECKPAD_DIAL_UUID
    })
}

#[derive(Default)]
struct ElgatoActionContext {
    parent_page: Option<usize>,
    /// Resolved child page index plus the child folder page's name.
    child_page: Option<(usize, String)>,
}

fn convert_elgato_action(
    entry: &ElgatoActionEntry,
    page_dir: &Path,
    ctx: &ElgatoActionContext,
) -> DeckKey {
    let first_state = entry.states.first();
    let action = translate_elgato_action(entry, ctx);
    let specific_label = match entry.uuid.as_str() {
        OPEN_CHILD_UUID => ctx.child_page.as_ref().map(|(_, name)| name.clone()),
        BACK_TO_PARENT_UUID => Some("Back".to_string()),
        SOUNDPAD_STOP_UUID => Some("Stop".to_string()),
        SOUNDPAD_PLAY_UUID => soundpad_sound_name(&entry.settings),
        _ => None,
    };
    let title = first_state
        .map(|s| s.title.trim())
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .or(specific_label)
        .or_else(|| {
            let name = entry.name.trim();
            (!name.is_empty()).then(|| name.to_string())
        })
        .unwrap_or_default();

    let icon_path = first_state
        .map(|s| s.image.trim())
        .filter(|img| is_safe_manifest_image_path(img))
        .map(|img| {
            let candidate = page_dir.join(img);
            if candidate.is_file() {
                candidate
            } else {
                PathBuf::from(img)
            }
        });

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

fn soundpad_sound_name(settings: &Value) -> Option<String> {
    let index = match settings.get("soundIndex")? {
        Value::String(s) => s.trim().parse::<i64>().ok()?,
        Value::Number(n) => n.as_i64()?,
        _ => return None,
    };
    let sounds = settings.get("sounds")?.as_array()?;
    sounds.iter().find_map(|sound| {
        let sound_index = match sound.get("soundIndex")? {
            Value::String(s) => s.trim().parse::<i64>().ok()?,
            Value::Number(n) => n.as_i64()?,
            _ => return None,
        };
        if sound_index != index {
            return None;
        }
        sound
            .get("soundName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
    })
}

fn plugin_action(entry: &ElgatoActionEntry) -> DeckAction {
    DeckAction::PluginAction {
        uuid: entry.uuid.clone(),
        name: if entry.name.is_empty() {
            entry.uuid.clone()
        } else {
            entry.name.clone()
        },
        settings: entry.settings.clone(),
    }
}

fn translate_elgato_action(entry: &ElgatoActionEntry, ctx: &ElgatoActionContext) -> DeckAction {
    let uuid = entry.uuid.as_str();
    match uuid {
        OPEN_CHILD_UUID => match &ctx.child_page {
            Some((page_index, _)) => DeckAction::SwitchPage {
                page_index: *page_index,
            },
            None => plugin_action(entry),
        },
        SOUNDPAD_PLAY_UUID => {
            // BarRaider's Soundpad plugin caches the entire soundboard list (`sounds`,
            // `categories`) inside every key's Settings object (~18 KB per key). Strip
            // those redundant dropdown caches while preserving `soundIndex`, `soundTitle`,
            // `pushToPlay`, etc., so large profiles stay compact and fast over IPC.
            let mut settings = entry.settings.clone();
            if let Some(obj) = settings.as_object_mut() {
                if !obj.contains_key("soundTitle")
                    && let Some(resolved) = soundpad_sound_name(&entry.settings)
                {
                    obj.insert("soundTitle".to_string(), Value::String(resolved));
                }
                obj.remove("sounds");
                obj.remove("categories");
            }
            DeckAction::PluginAction {
                uuid: entry.uuid.clone(),
                name: entry.name.clone(),
                settings,
            }
        }
        SOUNDPAD_STOP_UUID => DeckAction::StopAll,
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
                .map(|sub| translate_elgato_action(sub, &ElgatoActionContext::default()))
                .collect();
            DeckAction::MultiAction { actions }
        }
        "com.elgato.streamdeck.multiactions.routine2" => {
            let state_a = entry
                .sub_actions
                .first()
                .map(|group| {
                    group
                        .actions
                        .iter()
                        .map(|sub| translate_elgato_action(sub, &ElgatoActionContext::default()))
                        .collect()
                })
                .unwrap_or_default();
            let state_b = entry
                .sub_actions
                .get(1)
                .map(|group| {
                    group
                        .actions
                        .iter()
                        .map(|sub| translate_elgato_action(sub, &ElgatoActionContext::default()))
                        .collect()
                })
                .unwrap_or_default();
            DeckAction::MultiActionSwitch { state_a, state_b }
        }
        "com.elgato.streamdeck.multiactions.random" => {
            let actions = entry
                .sub_actions
                .iter()
                .flat_map(|group| group.actions.iter())
                .map(|sub| translate_elgato_action(sub, &ElgatoActionContext::default()))
                .collect();
            DeckAction::RandomAction { actions }
        }
        "com.elgato.streamdeck.system.keybrightness" => {
            let percent = extract_elgato_brightness(&entry.settings);
            DeckAction::SetBrightness { percent }
        }
        "com.elgato.streamdeck.system.sleep" => DeckAction::SleepDeck,
        BACK_TO_PARENT_UUID => match ctx.parent_page {
            Some(page_index) => DeckAction::SwitchPage { page_index },
            None => DeckAction::NavigateBack,
        },
        "com.elgato.streamdeck.page.next" => DeckAction::SwitchPage { page_index: 1 },
        "com.elgato.streamdeck.page.previous" => DeckAction::SwitchPage { page_index: 0 },
        "dev.seblov.deckpad.stop-all" => DeckAction::StopAll,
        "dev.seblov.deckpad.toggle-pause" => DeckAction::TogglePause,
        "dev.seblov.deckpad.toggle-mic-mute" => DeckAction::ToggleMicMute,
        _ => plugin_action(entry),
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
        DeckAction::MultiActionSwitch { state_a, state_b } => {
            let nested_a: Vec<Value> = state_a
                .iter()
                .map(|act| {
                    export_deck_key(&DeckKey {
                        visual: KeyVisual::default(),
                        action: act.clone(),
                    })
                })
                .collect();
            let nested_b: Vec<Value> = state_b
                .iter()
                .map(|act| {
                    export_deck_key(&DeckKey {
                        visual: KeyVisual::default(),
                        action: act.clone(),
                    })
                })
                .collect();
            (
                "com.elgato.streamdeck.multiactions.routine2".to_string(),
                "Multi Action Switch".to_string(),
                json!({}),
                vec![json!({ "Actions": nested_a }), json!({ "Actions": nested_b })],
            )
        }
        DeckAction::RandomAction { actions } => {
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
                "com.elgato.streamdeck.multiactions.random".to_string(),
                "Random Action".to_string(),
                json!({}),
                vec![json!({ "Actions": nested })],
            )
        }
        DeckAction::SetBrightness { percent } => (
            "com.elgato.streamdeck.system.keybrightness".to_string(),
            "Brightness".to_string(),
            json!({ "value": (*percent).min(100) }),
            Vec::new(),
        ),
        DeckAction::SleepDeck => (
            "com.elgato.streamdeck.system.sleep".to_string(),
            "Sleep".to_string(),
            json!({}),
            Vec::new(),
        ),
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
        DeckAction::MultiActionSwitch { .. } => "Multi Switch".into(),
        DeckAction::RandomAction { .. } => "Random".into(),
        DeckAction::SetBrightness { percent } => format!("Brightness {percent}%"),
        DeckAction::SleepDeck => "Sleep".into(),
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

    #[test]
    fn imports_and_round_trips_streamdeckprofile_zip_archives() {
        use std::io::Write;

        let dir = std::env::temp_dir().join(format!("deckpad-elgato-zip-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let profile_uuid = "22222222-2222-2222-2222-222222222222";
        let page_id = "11111111-1111-1111-1111-111111111111";
        let root_manifest = r#"{
            "Device": { "Model": "20GAT9901", "UUID": "XL-1" },
            "Name": "Streaming XL",
            "Pages": { "Current": "11111111-1111-1111-1111-111111111111", "Pages": ["11111111-1111-1111-1111-111111111111"] },
            "Version": "2.0"
        }"#;
        let page_manifest = r#"{
            "Controllers": [{
                "Type": "Keypad",
                "Actions": {
                    "0,0": {
                        "UUID": "com.elgato.streamdeck.system.hotkey",
                        "Name": "Hotkey",
                        "Settings": { "chord": "Ctrl+Shift+M" },
                        "States": [{ "Title": "Mute Macro", "Image": "icon.png" }]
                    },
                    "0,1": {
                        "UUID": "com.elgato.wavelink.mute",
                        "Name": "Wave Link Mute",
                        "Settings": { "channel": "Game" },
                        "States": [{ "Title": "Game Mute" }]
                    }
                }
            }]
        }"#;
        let options =
            SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        // Elgato-style archive: `<UUID>.sdProfile/` root directory.
        let archive_path = dir.join("Streaming XL.streamDeckProfile");
        {
            let mut zip = ZipWriter::new(fs::File::create(&archive_path).unwrap());
            let root = format!("{profile_uuid}.sdProfile");
            zip.start_file(format!("{root}/manifest.json"), options).unwrap();
            zip.write_all(root_manifest.as_bytes()).unwrap();
            zip.start_file(format!("{root}/Profiles/{page_id}/manifest.json"), options)
                .unwrap();
            zip.write_all(page_manifest.as_bytes()).unwrap();
            zip.start_file(format!("{root}/Profiles/{page_id}/icon.png"), options)
                .unwrap();
            zip.write_all(b"\x89PNG\r\n\x1a\nicon").unwrap();
            zip.finish().unwrap();
        }

        let imported = import_sd_profile(&archive_path).unwrap();
        assert_eq!(imported.name, "Streaming XL");
        assert_eq!(imported.device_kind, DeckDeviceKind::ElgatoXl);
        assert_eq!(imported.pages.len(), 1);
        let page = &imported.pages[0];
        assert_eq!(page.keys.len(), 2);

        let k0 = page.keys.get(&0).unwrap();
        assert_eq!(k0.visual.label, "Mute Macro");
        assert_eq!(
            k0.action,
            DeckAction::SendHotkey {
                chord: "Ctrl+Shift+M".into()
            }
        );
        let icon = k0.visual.icon_path.as_ref().unwrap();
        assert!(icon.is_file(), "extracted icon should be persisted: {icon:?}");
        assert!(icon.starts_with(icon_cache_root().join(imported.id.to_string())));

        let k8 = page.keys.get(&8).unwrap();
        assert_eq!(k8.visual.label, "Game Mute");
        assert!(matches!(
            &k8.action,
            DeckAction::PluginAction { uuid, .. } if uuid == "com.elgato.wavelink.mute"
        ));

        // Archive variant with manifest.json directly at the ZIP root.
        let root_archive_path = dir.join("root-manifest.zip");
        {
            let mut zip = ZipWriter::new(fs::File::create(&root_archive_path).unwrap());
            zip.start_file("manifest.json", options).unwrap();
            zip.write_all(root_manifest.as_bytes()).unwrap();
            zip.start_file(format!("Profiles/{page_id}/manifest.json"), options)
                .unwrap();
            zip.write_all(page_manifest.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        let root_imported = import_sd_profile(&root_archive_path).unwrap();
        assert_eq!(root_imported.name, "Streaming XL");
        assert_eq!(root_imported.device_kind, DeckDeviceKind::ElgatoXl);
        assert_eq!(root_imported.pages[0].keys.len(), 2);

        // Round-trip export -> import through a `.streamDeckProfile` archive.
        let exported_path = dir.join("roundtrip.streamDeckProfile");
        let exported = export_sd_profile(&imported, &exported_path).unwrap();
        assert_eq!(exported, exported_path);
        assert!(exported.is_file());
        {
            let mut names_archive = ZipArchive::new(fs::File::open(&exported).unwrap()).unwrap();
            let names: Vec<String> = (0..names_archive.len())
                .map(|i| names_archive.by_index(i).unwrap().name().to_string())
                .collect();
            assert!(
                names
                    .iter()
                    .any(|name| name == "Streaming XL.sdProfile/manifest.json"),
                "unexpected archive entries: {names:?}"
            );
        }

        let reimported = import_sd_profile(&exported).unwrap();
        assert_eq!(reimported.name, "Streaming XL");
        assert_eq!(reimported.device_kind, DeckDeviceKind::ElgatoXl);
        assert_eq!(reimported.pages.len(), 1);
        assert_eq!(reimported.pages[0].keys.len(), 2);
        assert_eq!(reimported.pages[0].keys[&0].action, k0.action);
        assert_eq!(reimported.pages[0].keys[&8].action, k8.action);

        let _ = fs::remove_dir_all(icon_cache_root().join(imported.id.to_string()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_manifest_path_traversal_in_images_and_page_ids() {
        use std::io::Write;

        let dir =
            std::env::temp_dir().join(format!("deckpad-elgato-traversal-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let profile_uuid = "33333333-3333-3333-3333-333333333333";
        let page_id = "11111111-1111-1111-1111-111111111111";
        let outside_name = format!("deckpad-elgato-outside-{}.png", Uuid::new_v4());
        let outside_file = std::env::temp_dir().join(&outside_name);
        fs::write(&outside_file, b"\x89PNG\r\n\x1a\nescape").unwrap();

        let root_manifest = r#"{
            "Device": { "Model": "20GAT9901", "UUID": "XL-1" },
            "Name": "Traversal",
            "Pages": {
                "Current": "11111111-1111-1111-1111-111111111111",
                "Pages": ["11111111-1111-1111-1111-111111111111", "../evil"]
            },
            "Version": "2.0"
        }"#;
        // `../../../../` from `<root>/Profiles/<page>/` resolves to the system temp directory.
        let escaped_image = format!("../../../../{outside_name}");
        let page_manifest = format!(
            r#"{{
                "Controllers": [{{
                    "Type": "Keypad",
                    "Actions": {{
                        "0,0": {{
                            "UUID": "com.elgato.streamdeck.system.hotkey",
                            "Name": "Hotkey",
                            "Settings": {{ "chord": "Ctrl+A" }},
                            "States": [{{ "Title": "Literal Traversal", "Image": "../../../../../outside.png" }}]
                        }},
                        "1,0": {{
                            "UUID": "com.elgato.streamdeck.system.hotkey",
                            "Name": "Hotkey",
                            "Settings": {{ "chord": "Ctrl+B" }},
                            "States": [{{ "Title": "Existing Outside", "Image": "{escaped_image}" }}]
                        }}
                    }}
                }}]
            }}"#
        );
        let evil_page_manifest = r#"{
            "Controllers": [{
                "Type": "Keypad",
                "Actions": {
                    "2,0": {
                        "UUID": "com.elgato.streamdeck.system.hotkey",
                        "Name": "Hotkey",
                        "Settings": { "chord": "Ctrl+C" },
                        "States": [{ "Title": "Escaped Page" }]
                    }
                }
            }]
        }"#;
        let options =
            SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let archive_path = dir.join("traversal.streamDeckProfile");
        {
            let mut zip = ZipWriter::new(fs::File::create(&archive_path).unwrap());
            let root = format!("{profile_uuid}.sdProfile");
            zip.start_file(format!("{root}/manifest.json"), options).unwrap();
            zip.write_all(root_manifest.as_bytes()).unwrap();
            zip.start_file(format!("{root}/Profiles/{page_id}/manifest.json"), options)
                .unwrap();
            zip.write_all(page_manifest.as_bytes()).unwrap();
            zip.start_file(format!("{root}/evil/manifest.json"), options)
                .unwrap();
            zip.write_all(evil_page_manifest.as_bytes()).unwrap();
            zip.finish().unwrap();
        }

        let imported = import_sd_profile(&archive_path).unwrap();

        // The `../evil` page ID is rejected; only the normal page is imported.
        assert_eq!(imported.pages.len(), 1);
        let page = &imported.pages[0];
        assert_eq!(page.keys.len(), 2);
        for key_index in [0, 1] {
            let key = page.keys.get(&key_index).unwrap();
            assert!(
                key.visual.icon_path.is_none(),
                "traversal image path must be rejected: {:?}",
                key.visual.icon_path
            );
        }
        // Nothing is copied to the shared icon cache outside this profile's cache root.
        assert!(
            !icon_cache_root().join(&outside_name).exists(),
            "traversal target must not be copied outside the profile icon cache"
        );
        assert!(
            !icon_cache_root().join(imported.id.to_string()).exists(),
            "rejected icons must not be cached"
        );

        let _ = fs::remove_file(&outside_file);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn imports_stream_deck_7_nested_profile_with_pages_priority_and_case_insensitive_folders() {
        use std::io::Write;
        let dir = std::env::temp_dir().join(format!("deckpad-sd7-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();

        let profile_uuid = "A1B2C3D4-E5F6-7890-ABCD-EF1234567890";
        let main_page_id = "11111111-2222-3333-4444-555555555555";
        let empty_page_id = "66666666-7777-8888-9999-aaaaaaaaaaaa";
        let template_page_id = "77777777-8888-9999-aaaa-bbbbbbbbbbbb";
        let root_manifest = format!(
            r#"{{
                "Device": {{ "Model": "20GAT9901", "UUID": "" }},
                "Name": "XL Stream Deck 7",
                "Pages": {{
                    "Current": "00000000-0000-0000-0000-000000000000",
                    "Default": "{template_page_id}",
                    "Pages": ["{main_page_id}", "{empty_page_id}"]
                }},
                "Version": "3.0"
            }}"#
        );
        let main_page_manifest = r#"{
            "Controllers": [{
                "Type": "Keypad",
                "Actions": {
                    "0,0": {
                        "UUID": "com.elgato.streamdeck.system.hotkey",
                        "Name": "Hotkey",
                        "Settings": { "chord": "Ctrl+Shift+M" },
                        "States": [{ "Title": "Mute" }]
                    }
                }
            }]
        }"#;
        let empty_page_manifest = r#"{
            "Controllers": [{
                "Type": "Keypad",
                "Actions": null
            }]
        }"#;
        let template_page_manifest = r#"{
            "Controllers": [{
                "Type": "Keypad",
                "Actions": {
                    "0,0": {
                        "UUID": "com.elgato.streamdeck.system.hotkey",
                        "Name": "Hotkey",
                        "Settings": { "chord": "Ctrl+T" },
                        "States": [{ "Title": "Template Only" }]
                    }
                }
            }]
        }"#;

        let options =
            SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        let archive_path = dir.join("xl-7.streamDeckProfile");
        {
            let mut zip = ZipWriter::new(fs::File::create(&archive_path).unwrap());
            zip.start_file("package.json", options).unwrap();
            zip.write_all(br#"{"AppVersion":"7.1.0.22321","FormatVersion":1}"#)
                .unwrap();
            let nested = format!("Profiles/{profile_uuid}.sdProfile");
            zip.start_file(format!("{nested}/manifest.json"), options)
                .unwrap();
            zip.write_all(root_manifest.as_bytes()).unwrap();
            // Manifest page IDs are lowercase; folders on disk are uppercase.
            for (page_id, manifest) in [
                (main_page_id, main_page_manifest),
                (empty_page_id, empty_page_manifest),
                (template_page_id, template_page_manifest),
            ] {
                zip.start_file(
                    format!("{nested}/Profiles/{}/manifest.json", page_id.to_uppercase()),
                    options,
                )
                .unwrap();
                zip.write_all(manifest.as_bytes()).unwrap();
            }
            zip.finish().unwrap();
        }

        let imported = import_sd_profile(&archive_path).unwrap();
        assert_eq!(imported.name, "XL Stream Deck 7");
        assert_eq!(imported.device_kind, DeckDeviceKind::ElgatoXl);
        assert_eq!(imported.pages.len(), 2);
        assert_eq!(imported.pages[0].keys[&0].visual.label, "Mute");
        assert!(imported.pages[1].keys.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn imports_folder_pages_and_barraider_soundpad_actions() {
        let dir = std::env::temp_dir().join(format!("deckpad-sd7-folders-{}", Uuid::new_v4()));
        let profile_dir = dir.join("SoundPad.sdProfile");
        let profiles = profile_dir.join("Profiles");
        let empty_page = "5e2ad336-d642-425d-bf49-682613c6b7f5";
        let main_page = "dec69a6e-9223-4eee-9e6d-ef684a708bed";
        let child_page = "3cf43d8e-3fed-4ed1-8901-ad6447a0ac8b";
        let untitled_page = "d22c198c-5388-421f-9be8-52ebc973f95a";
        for id in [empty_page, main_page, child_page, untitled_page] {
            fs::create_dir_all(profiles.join(id.to_uppercase())).unwrap();
        }

        fs::write(
            profile_dir.join("manifest.json"),
            format!(
                r#"{{
                    "Device": {{ "Model": "20GAT9901", "UUID": "b5fc37eb-617b-48cc-a72d-23ff06c8873b" }},
                    "Name": "SoundPad",
                    "Pages": {{
                        "Current": "00000000-0000-0000-0000-000000000000",
                        "Default": "{empty_page}",
                        "Pages": ["{main_page}"]
                    }},
                    "Version": "3.0"
                }}"#
            ),
        )
        .unwrap();
        fs::write(
            profiles.join(empty_page.to_uppercase()).join("manifest.json"),
            r#"{"Controllers":[{"Actions":null,"Type":"Keypad"}],"Icon":"","Name":""}"#,
        )
        .unwrap();
        fs::write(
            profiles.join(main_page.to_uppercase()).join("manifest.json"),
            format!(
                r#"{{
                    "Controllers": [{{
                        "Type": "Keypad",
                        "Actions": {{
                            "0,0": {{
                                "UUID": "com.elgato.streamdeck.profile.openchild",
                                "Name": "Create Folder",
                                "Settings": {{ "ProfileUUID": "{child_page}" }},
                                "States": [{{ "Title": "MeMe" }}]
                            }},
                            "1,0": {{
                                "UUID": "com.elgato.streamdeck.profile.openchild",
                                "Name": "Create Folder",
                                "Settings": {{ "ProfileUUID": "{untitled_page}" }},
                                "States": [{{ "Title": " \n " }}]
                            }},
                            "2,0": {{
                                "UUID": "com.elgato.streamdeck.profile.openchild",
                                "Name": "Create Folder",
                                "Settings": {{ "ProfileUUID": "../evil" }},
                                "States": [{{ "Title": "Escapes" }}]
                            }},
                            "3,0": {{
                                "UUID": "com.elgato.streamdeck.profile.openchild",
                                "Name": "Create Folder",
                                "Settings": {{ "ProfileUUID": "99999999-9999-9999-9999-999999999999" }},
                                "States": [{{ "Title": "Missing" }}]
                            }},
                            "4,0": {{
                                "UUID": "com.barraider.soundpadstop",
                                "Name": "Stop",
                                "Settings": null,
                                "States": null,
                                "Actions": null
                            }},
                            "5,0": {{
                                "UUID": null,
                                "Name": "Null UUID",
                                "Settings": null,
                                "States": null
                            }}
                        }}
                    }}]
                }}"#
            ),
        )
        .unwrap();
        fs::write(
            profiles.join(child_page.to_uppercase()).join("manifest.json"),
            format!(
                r#"{{
                    "Controllers": [{{
                        "Type": "Keypad",
                        "Actions": {{
                            "0,0": {{
                                "UUID": "com.elgato.streamdeck.profile.backtoparent",
                                "Name": "Open Folder",
                                "Settings": null,
                                "States": [{{ "Title": null }}]
                            }},
                            "1,0": {{
                                "UUID": "com.barraider.soundpadplay",
                                "Name": "Play Sound",
                                "Settings": {{
                                    "soundIndex": "130",
                                    "sounds": [
                                        {{ "soundIndex": 77, "soundName": "Other" }},
                                        {{ "soundIndex": 130, "soundName": "Savage Killers" }}
                                    ]
                                }},
                                "States": [{{ "Title": null }}]
                            }},
                            "2,0": {{
                                "UUID": "com.barraider.soundpadplay",
                                "Name": "Play Sound",
                                "Settings": {{
                                    "soundIndex": 77,
                                    "sounds": [{{ "soundIndex": 77, "soundName": "Other" }}]
                                }},
                                "States": [{{ "Title": "Custom Title" }}]
                            }},
                            "3,0": {{
                                "UUID": "com.barraider.soundpadplay",
                                "Name": "Play Sound",
                                "Settings": {{
                                    "soundIndex": "404",
                                    "sounds": [{{ "soundIndex": 130, "soundName": "Savage Killers" }}]
                                }},
                                "States": [{{ "Title": "  " }}]
                            }},
                            "4,0": {{
                                "UUID": "com.elgato.streamdeck.profile.openchild",
                                "Name": "Create Folder",
                                "Settings": {{ "ProfileUUID": "{main_upper}" }},
                                "States": [{{ "Title": "Back to Main" }}]
                            }}
                        }}
                    }}]
                }}"#,
                main_upper = main_page.to_uppercase()
            ),
        )
        .unwrap();
        fs::write(
            profiles.join(untitled_page.to_uppercase()).join("manifest.json"),
            r#"{
                "Controllers": [{
                    "Type": "Keypad",
                    "Actions": {
                        "0,0": {
                            "UUID": "com.elgato.streamdeck.profile.backtoparent",
                            "States": [{ "Title": "" }]
                        }
                    }
                }]
            }"#,
        )
        .unwrap();

        let imported = import_sd_profile(&profile_dir).unwrap();
        assert_eq!(imported.name, "SoundPad");
        assert_eq!(imported.device_kind, DeckDeviceKind::ElgatoXl);
        assert_eq!(imported.pages.len(), 3);
        assert_eq!(imported.pages[0].name, "Page 1");
        assert_eq!(imported.pages[1].name, "MeMe");
        assert_eq!(imported.pages[2].name, "Folder 2");

        let main = &imported.pages[0];
        assert_eq!(main.keys[&0].visual.label, "MeMe");
        assert_eq!(
            main.keys[&0].action,
            DeckAction::SwitchPage { page_index: 1 }
        );
        assert_eq!(main.keys[&1].visual.label, "Folder 2");
        assert_eq!(
            main.keys[&1].action,
            DeckAction::SwitchPage { page_index: 2 }
        );
        assert_eq!(main.keys[&2].visual.label, "Escapes");
        assert!(matches!(
            &main.keys[&2].action,
            DeckAction::PluginAction { uuid, .. } if uuid == OPEN_CHILD_UUID
        ));
        assert!(matches!(
            &main.keys[&3].action,
            DeckAction::PluginAction { uuid, .. } if uuid == OPEN_CHILD_UUID
        ));
        assert_eq!(main.keys[&4].action, DeckAction::StopAll);
        assert_eq!(main.keys[&4].visual.label, "Stop");
        assert!(matches!(
            &main.keys[&5].action,
            DeckAction::PluginAction { uuid, .. } if uuid.is_empty()
        ));

        let child = &imported.pages[1];
        assert_eq!(
            child.keys[&0].action,
            DeckAction::SwitchPage { page_index: 0 }
        );
        assert_eq!(child.keys[&0].visual.label, "Back");
        assert_eq!(child.keys[&1].visual.label, "Savage Killers");
        assert!(matches!(
            &child.keys[&1].action,
            DeckAction::PluginAction { uuid, .. } if uuid == SOUNDPAD_PLAY_UUID
        ));
        assert_eq!(child.keys[&2].visual.label, "Custom Title");
        assert_eq!(child.keys[&3].visual.label, "Play Sound");
        assert_eq!(child.keys[&4].visual.label, "Back to Main");
        assert_eq!(
            child.keys[&4].action,
            DeckAction::SwitchPage { page_index: 0 }
        );

        let untitled = &imported.pages[2];
        assert_eq!(
            untitled.keys[&0].action,
            DeckAction::SwitchPage { page_index: 0 }
        );
        assert_eq!(untitled.keys[&0].visual.label, "Back");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn imports_and_exports_switch_random_brightness_sleep_and_encoder_dials() {
        let dir =
            std::env::temp_dir().join(format!("deckpad-elgato-parity-test-{}", Uuid::new_v4()));
        let profile_dir = dir.join("PlusParity.sdProfile");
        let page_id = "44444444-4444-4444-4444-444444444444";
        let page_dir = profile_dir.join("Profiles").join(page_id);
        fs::create_dir_all(&page_dir).unwrap();

        fs::write(
            profile_dir.join("manifest.json"),
            r#"{
                "Device": { "Model": "20GBD9901", "UUID": "PLUS-1" },
                "Name": "Stream Deck Plus Parity",
                "Pages": {
                    "Current": "44444444-4444-4444-4444-444444444444",
                    "Pages": ["44444444-4444-4444-4444-444444444444"]
                },
                "Version": "2.0"
            }"#,
        )
        .unwrap();

        fs::write(
            page_dir.join("manifest.json"),
            r#"{
                "Controllers": [
                    {
                        "Type": "Keypad",
                        "Actions": {
                            "0,0": {
                                "UUID": "com.elgato.streamdeck.multiactions.routine2",
                                "Name": "Multi Switch",
                                "Settings": {},
                                "States": [{ "Title": "Toggle Scene" }],
                                "Actions": [
                                    {
                                        "Actions": [
                                            {
                                                "UUID": "dev.seblov.deckpad.toggle-mic-mute",
                                                "Name": "Toggle Mic Mute",
                                                "Settings": {},
                                                "States": []
                                            }
                                        ]
                                    },
                                    {
                                        "Actions": [
                                            {
                                                "UUID": "dev.seblov.deckpad.stop-all",
                                                "Name": "Stop All",
                                                "Settings": {},
                                                "States": []
                                            }
                                        ]
                                    }
                                ]
                            },
                            "1,0": {
                                "UUID": "com.elgato.streamdeck.multiactions.random",
                                "Name": "Random",
                                "Settings": {},
                                "States": [{ "Title": "Random Clip" }],
                                "Actions": [
                                    {
                                        "Actions": [
                                            {
                                                "UUID": "com.elgato.streamdeck.system.hotkey",
                                                "Name": "Hotkey",
                                                "Settings": { "chord": "Ctrl+1" },
                                                "States": []
                                            },
                                            {
                                                "UUID": "com.elgato.streamdeck.system.hotkey",
                                                "Name": "Hotkey",
                                                "Settings": { "chord": "Ctrl+2" },
                                                "States": []
                                            }
                                        ]
                                    }
                                ]
                            },
                            "2,0": {
                                "UUID": "com.elgato.streamdeck.system.keybrightness",
                                "Name": "Brightness",
                                "Settings": { "value": 45 },
                                "States": [{ "Title": "Dim 45%" }]
                            },
                            "3,0": {
                                "UUID": "com.elgato.streamdeck.system.sleep",
                                "Name": "Sleep",
                                "Settings": {},
                                "States": [{ "Title": "Sleep Deck" }]
                            }
                        }
                    },
                    {
                        "Type": "Encoder",
                        "Actions": {
                            "0,0": {
                                "UUID": "com.elgato.streamdeck.system.multimedia",
                                "Name": "Volume",
                                "Settings": {},
                                "States": [{ "Title": "Master Vol" }]
                            },
                            "2,0": {
                                "UUID": "dev.seblov.deckpad.toggle-mic-mute",
                                "Name": "Mic Dial",
                                "Settings": {},
                                "States": [{ "Title": "Mic Mute" }]
                            },
                            "4,0": {
                                "UUID": "com.elgato.streamdeck.system.multimedia",
                                "Name": "OutOfRange",
                                "Settings": {},
                                "States": [{ "Title": "Ignored" }]
                            }
                        }
                    }
                ]
            }"#,
        )
        .unwrap();

        let imported = import_sd_profile(&profile_dir).unwrap();
        assert_eq!(imported.device_kind, DeckDeviceKind::ElgatoPlus);
        assert_eq!(imported.pages.len(), 1);
        let page = &imported.pages[0];

        assert_eq!(
            page.keys[&0].action,
            DeckAction::MultiActionSwitch {
                state_a: vec![DeckAction::ToggleMicMute],
                state_b: vec![DeckAction::StopAll],
            }
        );
        assert_eq!(
            page.keys[&1].action,
            DeckAction::RandomAction {
                actions: vec![
                    DeckAction::SendHotkey {
                        chord: "Ctrl+1".into()
                    },
                    DeckAction::SendHotkey {
                        chord: "Ctrl+2".into()
                    },
                ],
            }
        );
        assert_eq!(page.keys[&2].action, DeckAction::SetBrightness { percent: 45 });
        assert_eq!(page.keys[&3].action, DeckAction::SleepDeck);

        assert_eq!(page.dials.len(), 2);
        let dial0 = &page.dials[&0];
        assert_eq!(dial0.label, "Master Vol");
        assert_eq!(
            dial0.turn_cw,
            Some(Box::new(DeckAction::MediaControl(MediaKey::VolumeUp)))
        );
        assert_eq!(
            dial0.turn_ccw,
            Some(Box::new(DeckAction::MediaControl(MediaKey::VolumeDown)))
        );
        assert_eq!(
            dial0.press,
            Some(Box::new(DeckAction::MediaControl(MediaKey::Mute)))
        );
        assert_eq!(
            dial0.touch_tap,
            Some(Box::new(DeckAction::MediaControl(MediaKey::PlayPause)))
        );

        let dial2 = &page.dials[&2];
        assert_eq!(dial2.label, "Mic Mute");
        assert_eq!(dial2.press, Some(Box::new(DeckAction::ToggleMicMute)));

        // Round-trip export -> re-import preserves all new actions and dials!
        let export_root = dir.join("exported");
        let exported_dir = export_sd_profile(&imported, &export_root).unwrap();
        let reimported = import_sd_profile(&exported_dir).unwrap();
        let repage = &reimported.pages[0];

        assert_eq!(repage.keys[&0].action, page.keys[&0].action);
        assert_eq!(repage.keys[&1].action, page.keys[&1].action);
        assert_eq!(repage.keys[&2].action, page.keys[&2].action);
        assert_eq!(repage.keys[&3].action, page.keys[&3].action);
        assert_eq!(repage.dials, page.dials);

        let _ = fs::remove_dir_all(&dir);
    }
}
