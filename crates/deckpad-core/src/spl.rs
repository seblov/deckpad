//! Clean-room Soundpad `.spl` soundlist and companion `stats.spl` codec.
//!
//! The XML schema is documented in `docs/re/spl-format.md`.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SplError {
    #[error("unsupported or invalid .spl format: {0}")]
    InvalidFormat(String),
}

fn invalid(message: impl Into<String>) -> SplError {
    SplError::InvalidFormat(message.into())
}

/// In-memory representation of a Soundpad `.spl` soundlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SoundList {
    /// Root `rel` directory prefix; absent when empty or whitespace-only.
    pub rel: Option<String>,
    /// Root `url` metadata; absent when empty.
    pub url: Option<String>,
    /// Root `saved` metadata flag; only meaningful when `url` is set.
    pub saved: bool,
    pub sounds: Vec<Sound>,
    pub categories: Vec<Category>,
    /// Hotbar pages in document order.
    pub hotbar: Vec<HotbarPage>,
}

/// A top-level `<Sound>` entry, also loaded from the legacy `<SoundFile>` alias.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Sound {
    pub hash: String,
    pub url: String,
    pub artist: String,
    pub title: String,
    pub duration: String,
    /// Parsed duration in seconds (`M:SS`); 0 when missing or malformed.
    pub duration_secs: u64,
    pub added_on: String,
    /// Legacy `<Sound lastPlayedOn>` value; not emitted by the soundlist writer.
    pub last_played_on: String,
    /// Legacy `<Sound playCount>` value; not emitted by the soundlist writer.
    pub play_count: i64,
    pub hotkey: Hotkey,
    pub color: Option<u32>,
    pub custom_tag: String,
}

impl Sound {
    /// Generated display label from `artist` and `title`.
    pub fn label(&self) -> String {
        generated_label(&self.artist, &self.title)
    }
}

/// Hotkey fields shared by sounds and categories.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hotkey {
    pub key_modifiers: u32,
    pub key: u32,
    /// Numeric hotkey code; -1 means unset.
    pub num_code: i32,
}

impl Default for Hotkey {
    fn default() -> Self {
        Self {
            key_modifiers: 0,
            key: 0,
            num_code: -1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CategoryType {
    #[default]
    Normal,
    AllSounds,
    MySounds,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Category {
    pub kind: CategoryType,
    pub name: String,
    pub icon: String,
    pub hidden: bool,
    pub recordings: bool,
    pub color: Option<u32>,
    pub index: String,
    pub hotkey: Hotkey,
    /// Zero-based indices into the top-level sound list, in document order.
    pub sounds: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct HotbarPage {
    pub items: Vec<HotbarItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct HotbarItem {
    pub id: u64,
    pub sound_id: usize,
}

/// Companion `stats.spl` document (`<Stats>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Stats {
    pub sounds: Vec<StatEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct StatEntry {
    pub hash: String,
    pub play_count: i64,
    pub last_played_on: String,
}

impl SoundList {
    /// Parse a `.spl` soundlist XML document.
    pub fn parse_spl(bytes: &[u8]) -> Result<Self, SplError> {
        let root = parse_document(bytes)?;
        if root.name != "Soundlist" {
            return Err(invalid(format!(
                "root element must be <Soundlist>, found <{}>",
                root.name
            )));
        }

        let mut list = Self::default();

        if let Some(rel) = root.attr("rel")
            && !rel.trim().is_empty()
        {
            list.rel = Some(rel.to_string());
        }
        if let Some(url) = root.attr("url")
            && !url.is_empty()
        {
            list.url = Some(url.to_string());
            if let Some(saved) = root.attr("saved").and_then(|s| s.parse::<i64>().ok()) {
                list.saved = saved != 0;
            }
        }

        // Top-level sounds are indexed in document order; skipped entries do not count.
        for child in &root.children {
            if matches!(child.name.as_str(), "Sound" | "SoundFile")
                && let Some(sound) = parse_sound(child)
            {
                list.sounds.push(sound);
            }
        }

        // Sound references are validated after all top-level sounds are collected, so
        // root child order does not matter. References are deduplicated across categories.
        let mut referenced = HashSet::new();
        for child in &root.children {
            if child.name != "Categories" {
                continue;
            }
            for category_node in &child.children {
                if category_node.name == "Category" {
                    list.categories.push(parse_category(
                        category_node,
                        list.sounds.len(),
                        &mut referenced,
                    ));
                }
            }
        }

        for child in &root.children {
            if child.name == "Hotbar" {
                parse_hotbar(child, list.sounds.len(), &mut list.hotbar);
            }
        }

        Ok(list)
    }

    /// Serialize this soundlist to canonical UTF-8 `.spl` XML (LF, two-space indent).
    pub fn to_spl(&self) -> String {
        let mut out = String::from(XML_DECLARATION);
        out.push_str("<Soundlist");
        if let Some(rel) = self.rel.as_deref()
            && !rel.trim().is_empty()
        {
            write_attr(&mut out, "rel", rel);
        }
        if let Some(url) = self.url.as_deref()
            && !url.is_empty()
        {
            write_attr(&mut out, "url", url);
            write_attr(&mut out, "saved", if self.saved { "1" } else { "0" });
        }
        out.push_str(">\n");

        for sound in &self.sounds {
            write_sound(&mut out, sound, 1);
        }

        if self.categories.is_empty() {
            out.push_str("  <Categories/>\n");
        } else {
            out.push_str("  <Categories>\n");
            for category in &self.categories {
                write_category(&mut out, category, 2);
            }
            out.push_str("  </Categories>\n");
        }

        if self.hotbar.is_empty() {
            out.push_str("  <Hotbar/>\n");
        } else {
            out.push_str("  <Hotbar>\n");
            for page in &self.hotbar {
                write_hotbar_page(&mut out, page, 2);
            }
            out.push_str("  </Hotbar>\n");
        }

        out.push_str("</Soundlist>\n");
        out
    }

    /// Serialize this soundlist to canonical `.spl` UTF-8 bytes.
    pub fn write_spl(&self) -> Vec<u8> {
        self.to_spl().into_bytes()
    }
}

impl Stats {
    /// Parse a companion `stats.spl` document.
    pub fn parse_spl(bytes: &[u8]) -> Result<Self, SplError> {
        let root = parse_document(bytes)?;
        if root.name != "Stats" {
            return Err(invalid(format!(
                "root element must be <Stats>, found <{}>",
                root.name
            )));
        }

        let mut stats = Self::default();
        for child in &root.children {
            if child.name != "Sound" {
                continue;
            }
            let Some(hash) = child.attr("hash") else {
                continue;
            };
            if hash.is_empty() {
                continue;
            }
            let play_count = child
                .attr("playCount")
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(0);
            let last_played_on = child
                .attr("lastPlayedOn")
                .and_then(parse_date)
                .unwrap_or_default();
            stats.sounds.push(StatEntry {
                hash: hash.to_string(),
                play_count,
                last_played_on,
            });
        }
        Ok(stats)
    }

    /// Serialize to canonical `stats.spl` XML, omitting entries with `playCount <= 0`.
    pub fn to_spl(&self) -> String {
        let mut out = String::from(XML_DECLARATION);
        let entries: Vec<&StatEntry> = self
            .sounds
            .iter()
            .filter(|entry| entry.play_count > 0)
            .collect();
        if entries.is_empty() {
            out.push_str("<Stats/>\n");
            return out;
        }
        out.push_str("<Stats>\n");
        for entry in entries {
            out.push_str("  <Sound");
            write_attr(&mut out, "hash", &entry.hash);
            write_attr(&mut out, "playCount", &entry.play_count.to_string());
            write_attr(&mut out, "lastPlayedOn", &entry.last_played_on);
            out.push_str("/>\n");
        }
        out.push_str("</Stats>\n");
        out
    }

    /// Serialize to canonical `stats.spl` UTF-8 bytes.
    pub fn write_spl(&self) -> Vec<u8> {
        self.to_spl().into_bytes()
    }
}

const XML_DECLARATION: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n";

fn parse_sound(node: &Element) -> Option<Sound> {
    let url = node.attr("url")?;
    if url.is_empty() {
        return None;
    }

    let hash = node.attr("hash").unwrap_or("");
    let artist = node.attr("artist").unwrap_or("").trim().to_string();
    let title = node.attr("title").unwrap_or("").trim().to_string();
    let duration = node.attr("duration").unwrap_or("").to_string();
    let duration_secs = parse_duration(&duration);
    let added_on = node
        .attr("addedOn")
        .and_then(parse_date)
        .unwrap_or_default();
    let last_played_on = node
        .attr("lastPlayedOn")
        .and_then(parse_date)
        .unwrap_or_default();
    let play_count = node
        .attr("playCount")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|&count| count != 0)
        .unwrap_or(0);
    let label = generated_label(&artist, &title);
    let custom_tag = node.attr("customTag").unwrap_or("").trim();
    let custom_tag = if custom_tag.is_empty() || custom_tag == label {
        String::new()
    } else {
        custom_tag.to_string()
    };

    Some(Sound {
        hash: hash.to_string(),
        url: url.to_string(),
        artist,
        title,
        duration,
        duration_secs,
        added_on,
        last_played_on,
        play_count,
        hotkey: parse_hotkey(node, true),
        color: node.attr("color").and_then(parse_color),
        custom_tag,
    })
}

fn parse_category(node: &Element, sound_count: usize, referenced: &mut HashSet<usize>) -> Category {
    let kind = match node.attr("type").and_then(|s| s.parse::<i64>().ok()) {
        Some(1) => CategoryType::AllSounds,
        Some(2) => CategoryType::MySounds,
        _ => CategoryType::Normal,
    };

    let name = match kind {
        CategoryType::AllSounds => "All sounds".to_string(),
        CategoryType::MySounds => "My Sounds".to_string(),
        CategoryType::Normal => {
            let name = node.attr("name").unwrap_or("");
            if name.is_empty() {
                "New Category".to_string()
            } else {
                name.to_string()
            }
        }
    };
    let default_icon = match kind {
        CategoryType::AllSounds => "stock_icon_cat_list",
        CategoryType::MySounds => "stock_icon_cat_home",
        CategoryType::Normal => "",
    };
    let icon = node
        .attr("icon")
        .map(str::to_string)
        .unwrap_or_else(|| default_icon.to_string());
    let hidden = kind == CategoryType::AllSounds && node.attr("hidden") == Some("true");
    let recordings = node.attr("recordings") == Some("true");
    let color = node.attr("color").and_then(parse_color);
    let index = if kind == CategoryType::AllSounds {
        String::new()
    } else {
        match node.attr("index") {
            Some(value) if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => {
                value[..value.len().min(2)].to_string()
            }
            _ => String::new(),
        }
    };

    let mut sounds = Vec::new();
    if kind != CategoryType::AllSounds {
        for child in &node.children {
            if child.name == "Sound"
                && let Some(id) = parse_sound_reference(child, sound_count)
                && referenced.insert(id)
            {
                sounds.push(id);
            }
        }
    }

    Category {
        kind,
        name,
        icon,
        hidden,
        recordings,
        color,
        index,
        hotkey: parse_hotkey(node, false),
        sounds,
    }
}

fn parse_sound_reference(node: &Element, sound_count: usize) -> Option<usize> {
    let id = node.attr("id")?.parse::<i64>().ok()?;
    let id = usize::try_from(id).ok()?;
    (id < sound_count).then_some(id)
}

fn parse_hotbar(node: &Element, sound_count: usize, pages: &mut Vec<HotbarPage>) {
    let mut direct_items = Vec::new();
    for child in &node.children {
        match child.name.as_str() {
            "HotbarPage" => {
                let mut items = Vec::new();
                for item_node in &child.children {
                    if item_node.name == "HotbarItem"
                        && let Some(item) = parse_hotbar_item(item_node, sound_count)
                    {
                        items.push(item);
                    }
                }
                pages.push(HotbarPage { items });
            }
            "HotbarItem" => {
                if let Some(item) = parse_hotbar_item(child, sound_count) {
                    direct_items.push(item);
                }
            }
            _ => {}
        }
    }
    if !direct_items.is_empty() {
        pages.push(HotbarPage {
            items: direct_items,
        });
    }
}

fn parse_hotbar_item(node: &Element, sound_count: usize) -> Option<HotbarItem> {
    let id = u64::try_from(node.attr("id")?.parse::<i64>().ok()?).ok()?;
    let sound_id = usize::try_from(node.attr("soundId")?.parse::<i64>().ok()?).ok()?;
    if sound_id >= sound_count {
        return None;
    }
    Some(HotbarItem { id, sound_id })
}

fn parse_hotkey(node: &Element, alt_code_alias: bool) -> Hotkey {
    let mut hotkey = Hotkey::default();
    if let Some(value) = node
        .attr("keyModifiers")
        .and_then(|s| s.parse::<u32>().ok())
    {
        hotkey.key_modifiers = value;
    }
    if let Some(value) = node.attr("key").and_then(|s| s.parse::<u32>().ok()) {
        hotkey.key = value;
        if value != 0 {
            hotkey.num_code = -1;
        }
    }
    let alt_code = if alt_code_alias {
        node.attr("altCode").and_then(|s| s.parse::<i32>().ok())
    } else {
        None
    };
    if let Some(value) = alt_code {
        set_num_code(&mut hotkey, value);
    }
    let num_code = node.attr("numCode").and_then(|s| s.parse::<i32>().ok());
    if hotkey.num_code < 0
        && let Some(value) = num_code
    {
        set_num_code(&mut hotkey, value);
    }
    hotkey
}

fn set_num_code(hotkey: &mut Hotkey, value: i32) {
    if value >= 0 {
        hotkey.num_code = value;
        hotkey.key = 0;
    }
}

fn generated_label(artist: &str, title: &str) -> String {
    match (artist.is_empty(), title.is_empty()) {
        (false, false) => format!("{artist} - {title}"),
        (false, true) => artist.to_string(),
        (true, false) => title.to_string(),
        (true, true) => String::new(),
    }
}

fn parse_duration(value: &str) -> u64 {
    let Some((minutes, seconds)) = value.split_once(':') else {
        return 0;
    };
    let (Ok(minutes), Ok(seconds)) = (minutes.parse::<u64>(), seconds.parse::<u64>()) else {
        return 0;
    };
    minutes
        .checked_mul(60)
        .and_then(|total| total.checked_add(seconds))
        .unwrap_or(0)
}

fn parse_color(value: &str) -> Option<u32> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let color = u32::from_str_radix(value, 16).ok()?;
    (color <= 0xFF_FFFF).then_some(color)
}

fn parse_date(value: &str) -> Option<String> {
    let mut parts = value.split('-');
    let year = parts.next()?;
    let month = parts.next()?;
    let day = parts.next()?;
    if parts.next().is_some()
        || year.is_empty()
        || month.is_empty()
        || day.is_empty()
        || !year.bytes().all(|b| b.is_ascii_digit())
        || !month.bytes().all(|b| b.is_ascii_digit())
        || !day.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let year = year.parse::<u32>().ok()?;
    let month = month.parse::<u32>().ok()?;
    let day = day.parse::<u32>().ok()?;
    if !(1..=9999).contains(&year) || !(1..=12).contains(&month) {
        return None;
    }
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => return None,
    };
    if !(1..=max_day).contains(&day) {
        return None;
    }
    Some(format!("{year:04}-{month:02}-{day:02}"))
}

fn is_leap_year(year: u32) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn write_sound(out: &mut String, sound: &Sound, indent: usize) {
    push_indent(out, indent);
    out.push_str("<Sound");
    write_attr(out, "hash", &sound.hash);
    write_attr(out, "url", &sound.url);
    write_attr(out, "artist", &sound.artist);
    write_attr(out, "title", &sound.title);
    write_attr(out, "duration", &sound.duration);
    write_attr(out, "addedOn", &sound.added_on);
    write_hotkey_attrs(out, &sound.hotkey);
    if let Some(color) = sound.color {
        write_attr(out, "color", &format!("{color:06X}"));
    }
    let custom_tag = sound.custom_tag.trim();
    if !custom_tag.is_empty() && custom_tag != sound.label() {
        write_attr(out, "customTag", custom_tag);
    }
    out.push_str("/>\n");
}

fn write_category(out: &mut String, category: &Category, indent: usize) {
    push_indent(out, indent);
    out.push_str("<Category");
    if category.kind == CategoryType::AllSounds {
        write_attr(out, "type", "1");
    } else {
        write_attr(out, "name", &category.name);
    }
    write_attr(out, "icon", &category.icon);
    if category.hidden {
        write_attr(out, "hidden", "true");
    }
    if category.recordings {
        write_attr(out, "recordings", "true");
    }
    if let Some(color) = category.color {
        write_attr(out, "color", &format!("{color:06X}"));
    }
    if category.kind != CategoryType::AllSounds && !category.index.is_empty() {
        write_attr(out, "index", &category.index);
    }
    write_hotkey_attrs(out, &category.hotkey);

    let refs: &[usize] = if category.kind == CategoryType::AllSounds {
        &[]
    } else {
        &category.sounds
    };
    if refs.is_empty() {
        out.push_str("/>\n");
        return;
    }
    out.push_str(">\n");
    for &id in refs {
        push_indent(out, indent + 1);
        out.push_str("<Sound id=\"");
        out.push_str(&id.to_string());
        out.push_str("\"/>\n");
    }
    push_indent(out, indent);
    out.push_str("</Category>\n");
}

fn write_hotbar_page(out: &mut String, page: &HotbarPage, indent: usize) {
    push_indent(out, indent);
    if page.items.is_empty() {
        out.push_str("<HotbarPage/>\n");
        return;
    }
    out.push_str("<HotbarPage>\n");
    for item in &page.items {
        push_indent(out, indent + 1);
        out.push_str("<HotbarItem");
        write_attr(out, "id", &item.id.to_string());
        write_attr(out, "soundId", &item.sound_id.to_string());
        out.push_str("/>\n");
    }
    push_indent(out, indent);
    out.push_str("</HotbarPage>\n");
}

fn write_hotkey_attrs(out: &mut String, hotkey: &Hotkey) {
    if hotkey.num_code != -1 {
        write_attr(out, "numCode", &hotkey.num_code.to_string());
    } else if hotkey.key != 0 {
        write_attr(out, "keyModifiers", &hotkey.key_modifiers.to_string());
        write_attr(out, "key", &hotkey.key.to_string());
    }
}

fn write_attr(out: &mut String, name: &str, value: &str) {
    out.push(' ');
    out.push_str(name);
    out.push_str("=\"");
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out.push('"');
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push_str("  ");
    }
}

#[derive(Debug)]
struct Element {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<Element>,
}

impl Element {
    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

fn parse_document(input: &[u8]) -> Result<Element, SplError> {
    let text =
        std::str::from_utf8(input).map_err(|err| invalid(format!("invalid UTF-8: {err}")))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let bytes = text.as_bytes();
    let mut pos = 0usize;

    skip_prolog(text, &mut pos)?;
    if pos >= bytes.len() {
        return Err(invalid("missing root element"));
    }
    if bytes[pos] != b'<' {
        return Err(invalid(format!(
            "unexpected content before root element at byte {pos}"
        )));
    }
    let root = parse_element(text, &mut pos)?;

    loop {
        skip_ws(text, &mut pos);
        if pos >= bytes.len() {
            break;
        }
        let rest = &text[pos..];
        if rest.starts_with("<!--") {
            skip_comment(text, &mut pos)?;
        } else if rest.starts_with("<?") {
            skip_pi(text, &mut pos)?;
        } else {
            return Err(invalid("unexpected content after root element"));
        }
    }
    Ok(root)
}

fn skip_prolog(text: &str, pos: &mut usize) -> Result<(), SplError> {
    loop {
        skip_ws(text, pos);
        let rest = &text[*pos..];
        if rest.starts_with("<!--") {
            skip_comment(text, pos)?;
        } else if rest.starts_with("<?") {
            skip_pi(text, pos)?;
        } else if rest.starts_with("<!") {
            skip_declaration(text, pos)?;
        } else {
            return Ok(());
        }
    }
}

fn parse_element(text: &str, pos: &mut usize) -> Result<Element, SplError> {
    let bytes = text.as_bytes();
    if bytes.get(*pos) != Some(&b'<') {
        return Err(invalid("expected '<'"));
    }
    *pos += 1;
    let name = parse_name(text, pos)?;
    let mut attrs: Vec<(String, String)> = Vec::new();

    loop {
        skip_ws(text, pos);
        match bytes.get(*pos) {
            None => return Err(invalid(format!("unexpected end of input in <{name}>"))),
            Some(b'/') if bytes.get(*pos + 1) == Some(&b'>') => {
                *pos += 2;
                return Ok(Element {
                    name,
                    attrs,
                    children: Vec::new(),
                });
            }
            Some(b'>') => {
                *pos += 1;
                break;
            }
            Some(_) => {}
        }

        let attr_name = parse_name(text, pos)?;
        if attrs.iter().any(|(existing, _)| existing == &attr_name) {
            return Err(invalid(format!(
                "duplicate attribute `{attr_name}` on <{name}>"
            )));
        }
        skip_ws(text, pos);
        if bytes.get(*pos) != Some(&b'=') {
            return Err(invalid(format!(
                "expected '=' after attribute `{attr_name}` on <{name}>"
            )));
        }
        *pos += 1;
        skip_ws(text, pos);
        let quote = match bytes.get(*pos) {
            Some(b'"') => b'"',
            Some(b'\'') => b'\'',
            _ => {
                return Err(invalid(format!(
                    "expected quoted value for attribute `{attr_name}` on <{name}>"
                )));
            }
        };
        *pos += 1;
        let value_start = *pos;
        while *pos < bytes.len() && bytes[*pos] != quote {
            if bytes[*pos] == b'<' {
                return Err(invalid(format!(
                    "'<' is not allowed in attribute `{attr_name}` on <{name}>"
                )));
            }
            *pos += 1;
        }
        if *pos >= bytes.len() {
            return Err(invalid(format!(
                "unterminated value for attribute `{attr_name}` on <{name}>"
            )));
        }
        let raw_value = &text[value_start..*pos];
        *pos += 1;
        attrs.push((attr_name, decode_entities(raw_value)?));
    }

    let mut children = Vec::new();
    loop {
        while *pos < bytes.len() && bytes[*pos] != b'<' {
            *pos += 1;
        }
        if *pos >= bytes.len() {
            return Err(invalid(format!("missing closing tag </{name}>")));
        }
        let rest = &text[*pos..];
        if rest.starts_with("</") {
            *pos += 2;
            let close_name = parse_name(text, pos)?;
            skip_ws(text, pos);
            if bytes.get(*pos) != Some(&b'>') {
                return Err(invalid(format!("malformed closing tag </{close_name}>")));
            }
            *pos += 1;
            if close_name != name {
                return Err(invalid(format!(
                    "mismatched closing tag </{close_name}> for <{name}>"
                )));
            }
            return Ok(Element {
                name,
                attrs,
                children,
            });
        }
        if rest.starts_with("<!--") {
            skip_comment(text, pos)?;
        } else if rest.starts_with("<?") {
            skip_pi(text, pos)?;
        } else if rest.starts_with("<![CDATA[") {
            skip_cdata(text, pos)?;
        } else if rest.starts_with("<!") {
            return Err(invalid(format!("unsupported markup inside <{name}>")));
        } else {
            children.push(parse_element(text, pos)?);
        }
    }
}

fn parse_name(text: &str, pos: &mut usize) -> Result<String, SplError> {
    let bytes = text.as_bytes();
    let start = *pos;
    while *pos < bytes.len() {
        let byte = bytes[*pos];
        if byte.is_ascii_whitespace() || matches!(byte, b'/' | b'>' | b'=' | b'<' | b'"' | b'\'') {
            break;
        }
        *pos += 1;
    }
    if *pos == start {
        return Err(invalid(format!("expected XML name at byte {start}")));
    }
    Ok(text[start..*pos].to_string())
}

fn skip_ws(text: &str, pos: &mut usize) {
    let bytes = text.as_bytes();
    while *pos < bytes.len() && matches!(bytes[*pos], b' ' | b'\t' | b'\r' | b'\n') {
        *pos += 1;
    }
}

fn skip_comment(text: &str, pos: &mut usize) -> Result<(), SplError> {
    let body = text[*pos..]
        .strip_prefix("<!--")
        .ok_or_else(|| invalid("expected XML comment"))?;
    let end = body
        .find("-->")
        .ok_or_else(|| invalid("unterminated XML comment"))?;
    *pos += "<!--".len() + end + "-->".len();
    Ok(())
}

fn skip_pi(text: &str, pos: &mut usize) -> Result<(), SplError> {
    let body = text[*pos..]
        .strip_prefix("<?")
        .ok_or_else(|| invalid("expected XML processing instruction"))?;
    let end = body
        .find("?>")
        .ok_or_else(|| invalid("unterminated XML processing instruction"))?;
    *pos += "<?".len() + end + "?>".len();
    Ok(())
}

fn skip_cdata(text: &str, pos: &mut usize) -> Result<(), SplError> {
    let body = text[*pos..]
        .strip_prefix("<![CDATA[")
        .ok_or_else(|| invalid("expected CDATA section"))?;
    let end = body
        .find("]]>")
        .ok_or_else(|| invalid("unterminated CDATA section"))?;
    *pos += "<![CDATA[".len() + end + "]]>".len();
    Ok(())
}

fn skip_declaration(text: &str, pos: &mut usize) -> Result<(), SplError> {
    let bytes = text.as_bytes();
    *pos += "<!".len();
    let mut bracket_depth = 0usize;
    let mut quote: Option<u8> = None;
    while *pos < bytes.len() {
        let byte = bytes[*pos];
        if let Some(active_quote) = quote {
            if byte == active_quote {
                quote = None;
            }
        } else {
            match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'[' => bracket_depth += 1,
                b']' => bracket_depth = bracket_depth.saturating_sub(1),
                b'>' if bracket_depth == 0 => {
                    *pos += 1;
                    return Ok(());
                }
                _ => {}
            }
        }
        *pos += 1;
    }
    Err(invalid("unterminated XML declaration"))
}

fn decode_entities(raw: &str) -> Result<String, SplError> {
    if !raw.contains('&') {
        return Ok(raw.to_string());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(semi) = after.find(';') else {
            return Err(invalid("unterminated XML entity in attribute value"));
        };
        let entity = &after[..semi];
        match entity {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ => {
                let code = if let Some(hex) = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                {
                    u32::from_str_radix(hex, 16).ok()
                } else if let Some(dec) = entity.strip_prefix('#') {
                    dec.parse::<u32>().ok()
                } else {
                    None
                };
                let Some(ch) = code.and_then(char::from_u32).filter(|&c| c != '\0') else {
                    return Err(invalid(format!("invalid XML entity &{entity};")));
                };
                out.push(ch);
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINIMAL: &str = include_str!("../../../tests/fixtures/minimal.spl");
    const FULL_FEATURED: &str = include_str!("../../../tests/fixtures/full-featured.spl");
    const RELATIVE: &str = include_str!("../../../tests/fixtures/relative.spl");
    const ROOT_METADATA: &str = include_str!("../../../tests/fixtures/root-metadata.spl");
    const LEGACY_COMPAT: &str = include_str!("../../../tests/fixtures/legacy-compat.spl");
    const STATS: &str = include_str!("../../../tests/fixtures/stats.spl");

    #[test]
    fn minimal_parse_and_roundtrip() {
        let list = SoundList::parse_spl(MINIMAL.as_bytes()).unwrap();
        assert_eq!(list.rel, None);
        assert_eq!(list.url, None);
        assert!(!list.saved);
        assert_eq!(list.sounds.len(), 1);
        let sound = &list.sounds[0];
        assert_eq!(sound.hash, "305419896-65536-42");
        assert_eq!(sound.url, r"C:\DeckpadFixtures\beep.wav");
        assert_eq!(sound.artist, "");
        assert_eq!(sound.title, "Beep");
        assert_eq!(sound.duration, "0:01");
        assert_eq!(sound.duration_secs, 1);
        assert_eq!(sound.added_on, "2026-01-15");
        assert_eq!(sound.hotkey, Hotkey::default());
        assert_eq!(sound.color, None);
        assert_eq!(sound.custom_tag, "");

        assert_eq!(list.categories.len(), 2);
        let all = &list.categories[0];
        assert_eq!(all.kind, CategoryType::AllSounds);
        assert_eq!(all.name, "All sounds");
        assert_eq!(all.icon, "stock_icon_cat_list");
        assert!(all.hidden);
        assert!(all.sounds.is_empty());
        let mine = &list.categories[1];
        assert_eq!(mine.kind, CategoryType::Normal);
        assert_eq!(mine.name, "My Sounds");
        assert_eq!(mine.icon, "stock_icon_cat_home");
        assert_eq!(mine.sounds, vec![0]);

        assert_eq!(list.hotbar.len(), 1);
        assert!(list.hotbar[0].items.is_empty());
        assert_eq!(list.to_spl(), MINIMAL);
    }

    #[test]
    fn full_featured_parse_and_roundtrip() {
        let list = SoundList::parse_spl(FULL_FEATURED.as_bytes()).unwrap();
        assert_eq!(list.sounds.len(), 3);

        let alpha = &list.sounds[0];
        assert_eq!(alpha.title, "Alpha");
        assert_eq!(alpha.duration_secs, 5);
        assert_eq!(alpha.added_on, "2026-02-01");
        assert_eq!(
            alpha.hotkey,
            Hotkey {
                key_modifiers: 2,
                key: 65,
                num_code: -1,
            }
        );
        assert_eq!(alpha.color, Some(0xFF8800));
        assert_eq!(alpha.custom_tag, "intro");

        let beta = &list.sounds[1];
        assert_eq!(beta.artist, "");
        assert_eq!(beta.title, "Beta");
        assert_eq!(beta.duration_secs, 65);
        assert_eq!(
            beta.hotkey,
            Hotkey {
                key_modifiers: 0,
                key: 0,
                num_code: 12,
            }
        );
        assert_eq!(beta.color, Some(0x00AACC));
        assert_eq!(beta.custom_tag, "outro");

        let gamma = &list.sounds[2];
        assert_eq!(gamma.duration_secs, 2);
        assert_eq!(gamma.hotkey, Hotkey::default());
        assert_eq!(gamma.color, None);
        assert_eq!(gamma.custom_tag, "");

        assert_eq!(list.categories.len(), 3);
        let mine = &list.categories[1];
        assert_eq!(mine.kind, CategoryType::Normal);
        assert_eq!(mine.name, "My Sounds");
        assert!(mine.recordings);
        assert!(!mine.hidden);
        assert_eq!(mine.color, Some(0x336699));
        assert_eq!(mine.index, "5");
        assert_eq!(
            mine.hotkey,
            Hotkey {
                key_modifiers: 4,
                key: 66,
                num_code: -1,
            }
        );
        assert_eq!(mine.sounds, vec![0, 2]);

        let effects = &list.categories[2];
        assert_eq!(effects.name, "Effects");
        assert_eq!(effects.color, Some(0x0A0B0C));
        assert_eq!(effects.index, "07");
        assert_eq!(
            effects.hotkey,
            Hotkey {
                key_modifiers: 0,
                key: 0,
                num_code: 3,
            }
        );
        assert_eq!(effects.sounds, vec![1]);

        assert_eq!(list.hotbar.len(), 3);
        assert_eq!(
            list.hotbar[0].items,
            vec![
                HotbarItem { id: 0, sound_id: 0 },
                HotbarItem { id: 1, sound_id: 2 },
            ]
        );
        assert_eq!(
            list.hotbar[1].items,
            vec![HotbarItem { id: 0, sound_id: 1 }]
        );
        assert!(list.hotbar[2].items.is_empty());
        assert_eq!(list.to_spl(), FULL_FEATURED);
    }

    #[test]
    fn relative_parse_and_roundtrip() {
        let list = SoundList::parse_spl(RELATIVE.as_bytes()).unwrap();
        assert_eq!(list.rel.as_deref(), Some(r"C:\DeckpadFixtures\Sounds\"));
        assert_eq!(list.sounds.len(), 2);
        assert_eq!(list.sounds[0].url, "beep.wav");
        assert_eq!(list.sounds[1].url, "boop.wav");
        assert_eq!(
            list.sounds[1].hotkey,
            Hotkey {
                key_modifiers: 2,
                key: 66,
                num_code: -1,
            }
        );
        assert_eq!(list.categories[1].sounds, vec![0, 1]);
        assert_eq!(
            list.hotbar[0].items,
            vec![HotbarItem { id: 0, sound_id: 1 }]
        );
        assert_eq!(list.to_spl(), RELATIVE);
    }

    #[test]
    fn root_metadata_parse_and_roundtrip() {
        let list = SoundList::parse_spl(ROOT_METADATA.as_bytes()).unwrap();
        assert_eq!(list.rel, None);
        assert_eq!(
            list.url.as_deref(),
            Some(r"C:\DeckpadFixtures\downloaded.spl")
        );
        assert!(list.saved);
        assert_eq!(list.sounds.len(), 1);
        assert_eq!(list.sounds[0].duration_secs, 3);
        assert_eq!(list.to_spl(), ROOT_METADATA);
    }

    #[test]
    fn legacy_compat_parse_and_canonicalize() {
        let list = SoundList::parse_spl(LEGACY_COMPAT.as_bytes()).unwrap();
        assert_eq!(list.sounds.len(), 2);
        let one = &list.sounds[0];
        assert_eq!(one.title, "Legacy One");
        assert_eq!(one.last_played_on, "2026-02-09");
        assert_eq!(one.play_count, 4);
        assert_eq!(
            one.hotkey,
            Hotkey {
                key_modifiers: 0,
                key: 0,
                num_code: 12,
            }
        );
        let two = &list.sounds[1];
        assert_eq!(two.title, "Legacy Two");
        assert_eq!(two.last_played_on, "2026-02-10");
        assert_eq!(two.play_count, 2);
        assert_eq!(
            two.hotkey,
            Hotkey {
                key_modifiers: 2,
                key: 68,
                num_code: -1,
            }
        );
        assert_eq!(two.color, Some(0x123456));
        assert_eq!(list.categories[1].name, "Archive");
        assert_eq!(list.categories[1].sounds, vec![0, 1]);
        assert_eq!(list.hotbar.len(), 1);
        assert_eq!(
            list.hotbar[0].items,
            vec![
                HotbarItem { id: 0, sound_id: 0 },
                HotbarItem { id: 1, sound_id: 1 },
            ]
        );

        let expected = r#"<?xml version="1.0" encoding="UTF-8"?>
<Soundlist>
  <Sound hash="305419896-65536-401" url="C:\DeckpadFixtures\legacy.wav" artist="" title="Legacy One" duration="0:03" addedOn="2026-01-21" numCode="12"/>
  <Sound hash="305419896-65536-402" url="C:\DeckpadFixtures\legacy-two.wav" artist="Deckpad" title="Legacy Two" duration="0:04" addedOn="2026-01-22" keyModifiers="2" key="68" color="123456"/>
  <Categories>
    <Category type="1" icon="stock_icon_cat_list" hidden="true"/>
    <Category name="Archive" icon="stock_icon_cat_home">
      <Sound id="0"/>
      <Sound id="1"/>
    </Category>
  </Categories>
  <Hotbar>
    <HotbarPage>
      <HotbarItem id="0" soundId="0"/>
      <HotbarItem id="1" soundId="1"/>
    </HotbarPage>
  </Hotbar>
</Soundlist>
"#;
        assert_eq!(list.to_spl(), expected);
    }

    #[test]
    fn stats_parse_and_roundtrip() {
        let stats = Stats::parse_spl(STATS.as_bytes()).unwrap();
        assert_eq!(
            stats.sounds,
            vec![
                StatEntry {
                    hash: "305419896-65536-101".into(),
                    play_count: 7,
                    last_played_on: "2026-02-10".into(),
                },
                StatEntry {
                    hash: "305419896-65536-102".into(),
                    play_count: 1,
                    last_played_on: "2026-02-11".into(),
                },
                StatEntry {
                    hash: "305419896-65536-201".into(),
                    play_count: 2,
                    last_played_on: "2026-03-03".into(),
                },
            ]
        );
        assert_eq!(stats.to_spl(), STATS);

        let filtered = Stats {
            sounds: vec![
                StatEntry {
                    hash: "zero".into(),
                    play_count: 0,
                    last_played_on: "2026-01-01".into(),
                },
                StatEntry {
                    hash: "kept".into(),
                    play_count: 2,
                    last_played_on: String::new(),
                },
            ],
        };
        assert_eq!(
            filtered.to_spl(),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Stats>\n  <Sound hash=\"kept\" playCount=\"2\" lastPlayedOn=\"\"/>\n</Stats>\n"
        );
    }

    #[test]
    fn edge_cases_and_xml_escaping() {
        let input = r#"<?xml version="1.0" encoding="UTF-8"?>
<!-- ignored -->
<Soundlist rel="   ">
  <Unknown foo="bar"/>
  <Sound url="" title="skipped"/>
  <Sound hash="h1" url="a&amp;b.wav" artist=" A " title=" T &quot;x&quot; &lt;y&gt; " duration="2:03" addedOn="2026-2-3" color="ff00aa" customTag=" A - T &quot;x&quot; &lt;y&gt; "/>
  <Sound hash="h2" url="num.wav" numCode="5" altCode="7" keyModifiers="2" key="65" color="1000000" addedOn="2026-02-30"/>
  <Categories>
    <Category name="One" icon="i">
      <Sound id="0"/>
      <Sound id="1"/>
      <Sound id="99"/>
      <Sound id="-1"/>
      <Sound id="x"/>
    </Category>
    <Category name="Two" icon="i">
      <Sound id="0"/>
    </Category>
  </Categories>
  <Hotbar>
    <HotbarItem id="-1" soundId="0"/>
    <HotbarItem id="3" soundId="9"/>
    <HotbarItem id="4" soundId="1"/>
  </Hotbar>
</Soundlist>
"#;
        let list = SoundList::parse_spl(input.as_bytes()).unwrap();
        assert_eq!(list.rel, None);
        assert_eq!(list.sounds.len(), 2);

        let first = &list.sounds[0];
        assert_eq!(first.url, "a&b.wav");
        assert_eq!(first.artist, "A");
        assert_eq!(first.title, "T \"x\" <y>");
        assert_eq!(first.duration_secs, 123);
        assert_eq!(first.added_on, "2026-02-03");
        assert_eq!(first.color, Some(0xFF00AA));
        assert_eq!(first.custom_tag, "");

        let second = &list.sounds[1];
        assert_eq!(second.duration_secs, 0);
        assert_eq!(second.added_on, "");
        assert_eq!(second.color, None);
        assert_eq!(
            second.hotkey,
            Hotkey {
                key_modifiers: 2,
                key: 0,
                num_code: 7,
            }
        );

        assert_eq!(list.categories[0].sounds, vec![0, 1]);
        assert!(list.categories[1].sounds.is_empty());
        assert_eq!(list.hotbar.len(), 1);
        assert_eq!(
            list.hotbar[0].items,
            vec![HotbarItem { id: 4, sound_id: 1 }]
        );

        let xml = list.to_spl();
        assert!(xml.contains("url=\"a&amp;b.wav\""));
        assert!(xml.contains("title=\"T &quot;x&quot; &lt;y&gt;\""));
        assert!(xml.contains("numCode=\"7\""));
        assert!(xml.contains("color=\"FF00AA\""));
        assert!(xml.contains(
            "<HotbarPage>\n      <HotbarItem id=\"4\" soundId=\"1\"/>\n    </HotbarPage>"
        ));
    }

    #[test]
    fn rejects_invalid_documents() {
        assert!(matches!(
            SoundList::parse_spl(b"<Stats/>"),
            Err(SplError::InvalidFormat(_))
        ));
        assert!(matches!(
            SoundList::parse_spl(b"<soundlist/>"),
            Err(SplError::InvalidFormat(_))
        ));
        assert!(matches!(
            SoundList::parse_spl(b"not xml"),
            Err(SplError::InvalidFormat(_))
        ));
        assert!(matches!(
            SoundList::parse_spl(&[0xff, 0xfe]),
            Err(SplError::InvalidFormat(_))
        ));
        assert!(matches!(
            Stats::parse_spl(b"<Soundlist/>"),
            Err(SplError::InvalidFormat(_))
        ));
    }
}
