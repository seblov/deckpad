//! Sound library (`.spl` + JSON) and deck-profile persistence.

use crate::deck::DeckProfile;
use crate::sound::{Category, CategoryId, SoundEdit, SoundEntry, SoundId};
use crate::spl::{self, CategoryType, Hotkey, SoundList};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum LibraryError {
    #[error("library I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse .spl soundlist: {0}")]
    Spl(#[from] spl::SplError),
    #[error("library JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// In-memory sound library with `.spl` and JSON persistence.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SoundLibrary {
    pub sounds: Vec<SoundEntry>,
    pub categories: Vec<Category>,
}

impl SoundLibrary {
    /// Convert a parsed Soundpad soundlist into DeckPad's domain model.
    ///
    /// The synthetic "All sounds" category is omitted (it is implicit in the
    /// UI), and each sound is assigned to the first category that references it.
    /// When `base_dir` is provided, relative sound URLs and `rel` prefixes are
    /// resolved against the `.spl` file's directory.
    pub fn from_spl(spl: &SoundList, base_dir: Option<&Path>) -> Self {
        let mut categories = Vec::new();
        let mut category_ids: Vec<Option<CategoryId>> = vec![None; spl.categories.len()];
        for (position, category) in spl.categories.iter().enumerate() {
            if category.kind == CategoryType::AllSounds {
                continue;
            }
            let id = CategoryId::new();
            categories.push(Category {
                id,
                name: category.name.clone(),
                parent_id: None,
            });
            category_ids[position] = Some(id);
        }

        let mut sound_categories: Vec<Option<CategoryId>> = vec![None; spl.sounds.len()];
        for (position, category) in spl.categories.iter().enumerate() {
            let Some(category_id) = category_ids[position] else {
                continue;
            };
            for &sound_index in &category.sounds {
                if let Some(slot) = sound_categories.get_mut(sound_index)
                    && slot.is_none()
                {
                    *slot = Some(category_id);
                }
            }
        }

        let sounds = spl
            .sounds
            .iter()
            .enumerate()
            .map(|(position, sound)| SoundEntry {
                id: SoundId::new(),
                index: (position + 1) as u32,
                title: sound_title(sound),
                path: resolve_sound_path(&sound.url, spl.rel.as_deref(), base_dir),
                duration_ms: parse_duration_ms(sound),
                hotkey: hotkey_to_string(&sound.hotkey),
                category_id: sound_categories[position],
                edit: SoundEdit::default(),
            })
            .collect();

        Self { sounds, categories }
    }

    /// Convert this library into a Soundpad-compatible `.spl` soundlist.
    ///
    /// The implicit "All sounds" category is emitted first; category membership
    /// is derived from each sound's `category_id`. Hotbars are not persisted by
    /// DeckPad and are emitted empty.
    pub fn to_spl(&self) -> SoundList {
        let sounds = self
            .sounds
            .iter()
            .enumerate()
            .map(|(position, entry)| spl::Sound {
                hash: format!("0-0-{}", position + 1),
                url: entry.path.to_string_lossy().into_owned(),
                artist: String::new(),
                title: entry.title.clone(),
                duration: format_duration(entry.duration_ms),
                duration_secs: entry.duration_ms.unwrap_or(0) / 1000,
                added_on: String::new(),
                last_played_on: String::new(),
                play_count: 0,
                hotkey: hotkey_from_string(entry.hotkey.as_deref()),
                color: None,
                custom_tag: String::new(),
            })
            .collect();

        let mut categories = vec![spl::Category {
            kind: CategoryType::AllSounds,
            name: "All sounds".to_string(),
            icon: "stock_icon_cat_list".to_string(),
            hidden: true,
            recordings: false,
            color: None,
            index: String::new(),
            hotkey: Hotkey::default(),
            sounds: Vec::new(),
        }];
        for category in &self.categories {
            let members = self
                .sounds
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.category_id == Some(category.id))
                .map(|(position, _)| position)
                .collect();
            categories.push(spl::Category {
                kind: CategoryType::Normal,
                name: category.name.clone(),
                icon: String::new(),
                hidden: false,
                recordings: false,
                color: None,
                index: String::new(),
                hotkey: Hotkey::default(),
                sounds: members,
            });
        }

        SoundList {
            rel: None,
            url: None,
            saved: false,
            sounds,
            categories,
            hotbar: Vec::new(),
        }
    }

    /// Load a `.spl` file, resolving relative sound paths against its directory.
    pub fn load_spl_file(path: &Path) -> Result<Self, LibraryError> {
        let bytes = std::fs::read(path)?;
        let list = SoundList::parse_spl(&bytes)?;
        Ok(Self::from_spl(&list, path.parent()))
    }

    /// Write this library to `path` as canonical `.spl` XML.
    pub fn save_spl_file(&self, path: &Path) -> Result<(), LibraryError> {
        write_bytes(path, &self.to_spl().write_spl())
    }

    /// Default platform location for `library.json`.
    pub fn default_library_path() -> Option<PathBuf> {
        crate::config::default_config_path().map(|path| path.with_file_name("library.json"))
    }

    pub fn load_json(path: &Path) -> Result<Self, LibraryError> {
        let bytes = std::fs::read(path)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn save_json(&self, path: &Path) -> Result<(), LibraryError> {
        write_bytes(path, &serde_json::to_vec_pretty(self)?)
    }
}

/// Persisted collection of deck profiles.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DeckStore {
    pub profiles: Vec<DeckProfile>,
    /// Persistent mapping from physical deck ID / serial to profile ID.
    #[serde(default)]
    pub bindings: std::collections::BTreeMap<String, uuid::Uuid>,
}

impl DeckStore {
    /// Default platform location for `decks.json`.
    pub fn default_decks_path() -> Option<PathBuf> {
        crate::config::default_config_path().map(|path| path.with_file_name("decks.json"))
    }

    pub fn load_from_file(path: &Path) -> Result<Self, LibraryError> {
        let bytes = std::fs::read(path)?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    pub fn save_to_file(&self, path: &Path) -> Result<(), LibraryError> {
        write_bytes(path, &serde_json::to_vec_pretty(self)?)
    }

    /// Load the store, returning an empty one only when the file is missing.
    pub fn load_or_default(path: &Path) -> Result<Self, LibraryError> {
        match Self::load_from_file(path) {
            Ok(store) => Ok(store),
            Err(LibraryError::Io(err)) if err.kind() == std::io::ErrorKind::NotFound => {
                Ok(Self::default())
            }
            Err(err) => Err(err),
        }
    }
}

fn write_bytes(path: &Path, bytes: &[u8]) -> Result<(), LibraryError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)?;
    Ok(())
}

fn sound_title(sound: &spl::Sound) -> String {
    if sound.custom_tag.is_empty() {
        sound.label()
    } else {
        sound.custom_tag.clone()
    }
}

fn parse_duration_ms(sound: &spl::Sound) -> Option<u64> {
    if sound.duration.trim().is_empty() {
        None
    } else {
        Some(sound.duration_secs * 1000)
    }
}

fn format_duration(duration_ms: Option<u64>) -> String {
    match duration_ms {
        None => String::new(),
        Some(ms) => {
            let total_secs = ms / 1000;
            format!("{}:{:02}", total_secs / 60, total_secs % 60)
        }
    }
}

fn resolve_sound_path(url: &str, rel: Option<&str>, base_dir: Option<&Path>) -> PathBuf {
    let url_path = Path::new(url);
    if url_path.is_absolute() {
        return url_path.to_path_buf();
    }
    let Some(base_dir) = base_dir else {
        return url_path.to_path_buf();
    };
    let Some(rel) = rel.filter(|value| !value.trim().is_empty()) else {
        return base_dir.join(url_path);
    };

    let rel_path = Path::new(rel);
    let rel_dir = if rel_path.is_absolute() {
        rel_path.to_path_buf()
    } else {
        base_dir.join(rel_path)
    };
    let base_candidate = base_dir.join(url_path);
    if rel_dir == base_dir || !base_candidate.exists() {
        return rel_dir.join(url_path);
    }
    base_candidate
}

const MODIFIER_NAMES: [(u32, &str); 8] = [
    (0x01, "Alt"),
    (0x02, "Ctrl"),
    (0x04, "Shift"),
    (0x08, "Win"),
    (0x10, "RCtrl"),
    (0x20, "RShift"),
    (0x40, "RWin"),
    (0x80, "RAlt"),
];

fn hotkey_to_string(hotkey: &Hotkey) -> Option<String> {
    if hotkey.num_code != -1 {
        return Some(format!("Num{}", hotkey.num_code));
    }
    if hotkey.key == 0 {
        return None;
    }

    let mut parts = Vec::new();
    let modifiers = hotkey.key_modifiers;
    if modifiers & !0xFF != 0 {
        parts.push(format!("M{modifiers}"));
    } else {
        for (bit, name) in MODIFIER_NAMES {
            if modifiers & bit != 0 {
                parts.push(name.to_string());
            }
        }
    }
    parts.push(key_name(hotkey.key));
    Some(parts.join("+"))
}

fn key_name(key: u32) -> String {
    match key {
        0x30..=0x39 | 0x41..=0x5A => char::from(key as u8).to_string(),
        0x70..=0x87 => format!("F{}", key - 0x70 + 1),
        _ => format!("VK{key}"),
    }
}

fn hotkey_from_string(value: Option<&str>) -> Hotkey {
    let Some(raw) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Hotkey::default();
    };
    if let Some(num) = raw.strip_prefix("Num")
        && let Ok(num_code) = num.parse::<i32>()
        && num_code != -1
    {
        return Hotkey {
            key_modifiers: 0,
            key: 0,
            num_code,
        };
    }

    let mut parts: Vec<&str> = raw.split('+').map(str::trim).collect();
    let Some(key_part) = parts.pop() else {
        return Hotkey::default();
    };
    let Some(key) = parse_key_name(key_part) else {
        return Hotkey::default();
    };
    let mut key_modifiers = 0u32;
    for part in parts {
        if let Some(mask) = part
            .strip_prefix('M')
            .and_then(|digits| digits.parse::<u32>().ok())
        {
            key_modifiers = mask;
            continue;
        }
        let Some(bit) = MODIFIER_NAMES
            .iter()
            .find(|(_, name)| *name == part)
            .map(|(bit, _)| *bit)
        else {
            return Hotkey::default();
        };
        key_modifiers |= bit;
    }

    Hotkey {
        key_modifiers,
        key,
        num_code: -1,
    }
}

fn parse_key_name(name: &str) -> Option<u32> {
    if name.len() == 1 {
        let byte = name.as_bytes()[0];
        if byte.is_ascii_alphanumeric() {
            return Some(u32::from(byte.to_ascii_uppercase()));
        }
        return None;
    }
    if let Some(code) = name.strip_prefix("VK") {
        return code.parse::<u32>().ok().filter(|&value| value != 0);
    }
    if let Some(rest) = name.strip_prefix('F')
        && let Ok(number) = rest.parse::<u32>()
        && (1..=24).contains(&number)
    {
        return Some(0x70 + number - 1);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deck::{DeckDeviceKind, DeckPage};
    use uuid::Uuid;

    const FULL_FEATURED: &str = include_str!("../../../tests/fixtures/full-featured.spl");
    const RELATIVE: &str = include_str!("../../../tests/fixtures/relative.spl");

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("deckpad-core-{name}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn from_spl_converts_full_featured_fixture() {
        let list = SoundList::parse_spl(FULL_FEATURED.as_bytes()).unwrap();
        let lib = SoundLibrary::from_spl(&list, None);

        assert_eq!(lib.categories.len(), 2);
        assert_eq!(lib.categories[0].name, "My Sounds");
        assert_eq!(lib.categories[1].name, "Effects");
        assert_eq!(lib.sounds.len(), 3);

        let alpha = &lib.sounds[0];
        assert_eq!(alpha.index, 1);
        assert_eq!(alpha.title, "intro");
        assert_eq!(alpha.path, PathBuf::from(r"C:\DeckpadFixtures\alpha.wav"));
        assert_eq!(alpha.duration_ms, Some(5_000));
        assert_eq!(alpha.hotkey.as_deref(), Some("Ctrl+A"));
        assert_eq!(alpha.category_id, Some(lib.categories[0].id));

        let beta = &lib.sounds[1];
        assert_eq!(beta.index, 2);
        assert_eq!(beta.title, "outro");
        assert_eq!(beta.path, PathBuf::from(r"C:\DeckpadFixtures\beta.wav"));
        assert_eq!(beta.duration_ms, Some(65_000));
        assert_eq!(beta.hotkey.as_deref(), Some("Num12"));
        assert_eq!(beta.category_id, Some(lib.categories[1].id));

        let gamma = &lib.sounds[2];
        assert_eq!(gamma.index, 3);
        assert_eq!(gamma.title, "Deckpad - Gamma");
        assert_eq!(gamma.path, PathBuf::from(r"C:\DeckpadFixtures\gamma.wav"));
        assert_eq!(gamma.duration_ms, Some(2_000));
        assert_eq!(gamma.hotkey, None);
        assert_eq!(gamma.category_id, Some(lib.categories[0].id));
    }

    #[test]
    fn to_spl_round_trips_domain_library() {
        let list = SoundList::parse_spl(FULL_FEATURED.as_bytes()).unwrap();
        let lib = SoundLibrary::from_spl(&list, None);
        let exported = lib.to_spl();

        assert_eq!(exported.rel, None);
        assert_eq!(exported.sounds.len(), 3);
        assert_eq!(exported.sounds[0].title, "intro");
        assert_eq!(exported.sounds[0].duration, "0:05");
        assert_eq!(
            exported.sounds[0].hotkey,
            Hotkey {
                key_modifiers: 2,
                key: 65,
                num_code: -1,
            }
        );
        assert_eq!(
            exported.sounds[1].hotkey,
            Hotkey {
                key_modifiers: 0,
                key: 0,
                num_code: 12,
            }
        );
        assert_eq!(exported.sounds[2].hotkey, Hotkey::default());

        assert_eq!(exported.categories.len(), 3);
        assert_eq!(exported.categories[0].kind, CategoryType::AllSounds);
        assert!(exported.categories[0].hidden);
        assert_eq!(exported.categories[1].name, "My Sounds");
        assert_eq!(exported.categories[1].sounds, vec![0, 2]);
        assert_eq!(exported.categories[2].name, "Effects");
        assert_eq!(exported.categories[2].sounds, vec![1]);

        let reparsed = SoundList::parse_spl(&exported.write_spl()).unwrap();
        assert_eq!(reparsed, exported);
        let reimported = SoundLibrary::from_spl(&reparsed, None);
        assert_eq!(reimported.to_spl(), exported);
    }

    #[test]
    fn resolves_relative_paths_when_base_dir_is_provided() {
        let list = SoundList::parse_spl(RELATIVE.as_bytes()).unwrap();
        #[cfg(windows)]
        {
            let base = Path::new(r"C:\DeckpadFixtures");
            let lib = SoundLibrary::from_spl(&list, Some(base));
            assert_eq!(
                lib.sounds[0].path,
                PathBuf::from(r"C:\DeckpadFixtures\Sounds\beep.wav")
            );
            assert_eq!(
                lib.sounds[1].path,
                PathBuf::from(r"C:\DeckpadFixtures\Sounds\boop.wav")
            );
        }
        let _ = list;

        let dir = temp_dir("relative-paths");
        let mut synthetic = SoundList {
            rel: Some("Sounds/".to_string()),
            ..SoundList::default()
        };
        synthetic.sounds.push(spl::Sound {
            url: "beep.wav".to_string(),
            title: "Beep".to_string(),
            duration: "0:01".to_string(),
            duration_secs: 1,
            ..spl::Sound::default()
        });

        let resolved = SoundLibrary::from_spl(&synthetic, Some(&dir));
        assert_eq!(resolved.sounds[0].path, dir.join("Sounds").join("beep.wav"));

        let unresolved = SoundLibrary::from_spl(&synthetic, None);
        assert_eq!(unresolved.sounds[0].path, PathBuf::from("beep.wav"));
        std::fs::remove_dir_all(&dir).expect("clean temp dir");
    }

    #[test]
    fn spl_file_save_and_load_round_trips() {
        let dir = temp_dir("spl-file");
        let path = dir.join("nested").join("list.spl");
        let lib = SoundLibrary::from_spl(
            &SoundList::parse_spl(FULL_FEATURED.as_bytes()).unwrap(),
            None,
        );

        lib.save_spl_file(&path).expect("save spl");
        assert!(path.is_file());
        let loaded = SoundLibrary::load_spl_file(&path).expect("load spl");
        assert_eq!(loaded.to_spl(), lib.to_spl());

        let relative_path = dir.join("relative").join("list.spl");
        let relative_list = SoundList {
            rel: Some("Sounds/".to_string()),
            sounds: vec![spl::Sound {
                url: "beep.wav".to_string(),
                title: "Beep".to_string(),
                duration: "0:01".to_string(),
                duration_secs: 1,
                ..spl::Sound::default()
            }],
            ..SoundList::default()
        };
        write_bytes(&relative_path, &relative_list.write_spl()).expect("write relative spl");
        let loaded_relative = SoundLibrary::load_spl_file(&relative_path).expect("load relative");
        assert_eq!(
            loaded_relative.sounds[0].path,
            relative_path
                .parent()
                .unwrap()
                .join("Sounds")
                .join("beep.wav")
        );

        std::fs::remove_dir_all(&dir).expect("clean temp dir");
    }

    #[test]
    fn library_json_round_trips() {
        let dir = temp_dir("library-json");
        let path = dir.join("nested").join("library.json");
        let lib = SoundLibrary::from_spl(
            &SoundList::parse_spl(FULL_FEATURED.as_bytes()).unwrap(),
            None,
        );

        lib.save_json(&path).expect("save library json");
        assert_eq!(
            SoundLibrary::load_json(&path).expect("load library json"),
            lib
        );

        std::fs::write(&path, "{not json").unwrap();
        assert!(matches!(
            SoundLibrary::load_json(&path),
            Err(LibraryError::Json(_))
        ));
        std::fs::remove_dir_all(&dir).expect("clean temp dir");
    }

    #[test]
    fn deck_store_json_persistence_and_default_fallback() {
        let dir = temp_dir("deck-store");
        let path = dir.join("nested").join("decks.json");
        let store = DeckStore {
            profiles: vec![DeckProfile {
                id: Uuid::new_v4(),
                name: "Streaming".to_string(),
                device_kind: DeckDeviceKind::ElgatoMk2,
                pages: vec![DeckPage {
                    id: Uuid::new_v4(),
                    name: "Main".to_string(),
                    keys: Default::default(), dials: Default::default()
                }],
            }],
            bindings: Default::default(),
        };

        store.save_to_file(&path).expect("save deck store");
        assert_eq!(
            DeckStore::load_from_file(&path).expect("load deck store"),
            store
        );

        let missing = dir.join("missing.json");
        assert_eq!(
            DeckStore::load_or_default(&missing).expect("default deck store"),
            DeckStore::default()
        );
        assert!(matches!(
            DeckStore::load_from_file(&missing),
            Err(LibraryError::Io(_))
        ));

        std::fs::write(&path, "not json").unwrap();
        assert!(matches!(
            DeckStore::load_or_default(&path),
            Err(LibraryError::Json(_))
        ));
        std::fs::remove_dir_all(&dir).expect("clean temp dir");
    }

    #[test]
    fn default_persistence_paths_live_next_to_config() {
        let library = SoundLibrary::default_library_path();
        let decks = DeckStore::default_decks_path();
        if let Some(path) = &library {
            assert!(path.ends_with("library.json"));
        }
        if let Some(path) = &decks {
            assert!(path.ends_with("decks.json"));
        }
        if let (Some(config), Some(library), Some(decks)) =
            (crate::config::default_config_path(), library, decks)
        {
            assert_eq!(library.parent(), config.parent());
            assert_eq!(decks.parent(), config.parent());
        }
    }
}
