//! Plugins & Action Catalog panel for Elgato `.sdPlugin` bundles in the Stream Deck tab.

use crate::theme::{self, ButtonKind, colors};
use deckpad_core::ipc::{IpcPluginAction, IpcPluginInfo, IpcPluginKeyState};
use eframe::egui::{self, CornerRadius, Margin, RichText, ScrollArea, Stroke, Vec2};
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Binary header prefix used by Stream Deck 7.x Marketplace-encrypted `manifest.json` files.
const ELGATO_ENCRYPTED_HEADER: &[u8] = b"ELGATO";

/// Actions emitted by the Plugins & Action Catalog panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginPanelAction {
    Rescan,
    Install(PathBuf),
    Start(String),
    Stop(String),
    BindAction {
        plugin_name: String,
        action: IpcPluginAction,
    },
}

/// State of the Plugins & Action Catalog panel in the Stream Deck tab.
#[derive(Debug, Clone, Default)]
pub struct PluginPanelState {
    pub plugins: Vec<IpcPluginInfo>,
    pub search: String,
    pub loaded: bool,
    pub open: bool,
    pub expanded_plugins: HashSet<String>,
    pub key_states: Vec<IpcPluginKeyState>,
    pub status_message: Option<String>,
}

impl PluginPanelState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the discovered plugin list (preserving expanded state for existing plugins).
    pub fn set_plugins(&mut self, plugins: Vec<IpcPluginInfo>) {
        self.plugins = plugins;
        self.loaded = true;
    }

    /// Populate from local `.sdPlugin` directories when the daemon is not connected.
    pub fn scan_local_fallback(&mut self) {
        self.plugins = scan_local_plugins();
        self.loaded = true;
    }

    /// Look up a plugin matching a given action UUID.
    pub fn plugin_for_action_uuid(&self, action_uuid: &str) -> Option<&IpcPluginInfo> {
        self.plugins.iter().find(|plugin| {
            plugin
                .actions
                .iter()
                .any(|action| action.uuid == action_uuid)
        })
    }

    /// Filter plugins by the current search query (matches plugin metadata or any action).
    pub fn filtered_plugins(&self) -> Vec<&IpcPluginInfo> {
        let needle = self.search.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return self.plugins.iter().collect();
        }
        self.plugins
            .iter()
            .filter(|plugin| plugin_matches(plugin, &needle))
            .collect()
    }

    /// Render the Plugins & Action Catalog UI and return any user action to execute.
    pub fn ui(
        &mut self,
        ui: &mut egui::Ui,
        daemon_connected: bool,
        selected_key: Option<usize>,
    ) -> Option<PluginPanelAction> {
        let mut emitted: Option<PluginPanelAction> = None;

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
            ui.label(
                RichText::new("Plugins & Action Catalog")
                    .font(theme::bold_font(13.5))
                    .color(colors::TEXT),
            );
            ui.label(
                RichText::new(format!("{} plugin(s)", self.plugins.len()))
                    .small()
                    .color(colors::TEXT_SECONDARY),
            );
            if !daemon_connected {
                ui.label(
                    RichText::new("Standalone scan")
                        .small()
                        .color(colors::WARNING),
                );
            }
            ui.add_space(4.0);
            theme::text_input(ui, &mut self.search, "Filter plugins or actions…", 190.0);
            if theme::button(ui, "Rescan", ButtonKind::Secondary, true).clicked() {
                emitted = Some(PluginPanelAction::Rescan);
            }
            if theme::button(
                ui,
                "Install .sdPlugin / .streamDeckPlugin",
                ButtonKind::Secondary,
                true,
            )
            .clicked()
                && let Some(path) = pick_plugin_path()
            {
                emitted = Some(PluginPanelAction::Install(path));
            }
        });

        if let Some(msg) = &self.status_message {
            ui.add_space(4.0);
            ui.label(RichText::new(msg).small().color(colors::TEXT_SECONDARY));
        }

        ui.add_space(6.0);

        let needle = self.search.trim().to_ascii_lowercase();
        let matching_indices: Vec<usize> = self
            .plugins
            .iter()
            .enumerate()
            .filter(|(_, plugin)| needle.is_empty() || plugin_matches(plugin, &needle))
            .map(|(index, _)| index)
            .collect();

        if matching_indices.is_empty() {
            let empty_msg = if self.plugins.is_empty() {
                "No .sdPlugin bundles found in DeckPad or Elgato plugin directories. Click Install or Rescan."
            } else {
                "No plugins or actions match the current search filter."
            };
            ui.label(RichText::new(empty_msg).small().color(colors::TEXT_SECONDARY));
            return emitted;
        }

        let bind_label = match selected_key {
            Some(idx) => format!("Bind to Key {}", idx + 1),
            None => "Bind to Key".into(),
        };

        ScrollArea::vertical()
            .id_salt("plugin_catalog_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                for plugin_idx in matching_indices {
                    let plugin = self.plugins[plugin_idx].clone();
                    let is_expanded =
                        !needle.is_empty() || self.expanded_plugins.contains(&plugin.id);

                    egui::Frame::new()
                        .fill(colors::RAISED)
                        .stroke(Stroke::new(1.0, colors::HAIRLINE))
                        .corner_radius(CornerRadius::same(theme::RADIUS))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
                                let toggle_text = if is_expanded { "▾" } else { "▸" };
                                if theme::button(ui, toggle_text, ButtonKind::Ghost, true).clicked()
                                {
                                    if self.expanded_plugins.contains(&plugin.id) {
                                        self.expanded_plugins.remove(&plugin.id);
                                    } else {
                                        self.expanded_plugins.insert(plugin.id.clone());
                                    }
                                }
                                ui.label(
                                    RichText::new(&plugin.name)
                                        .font(theme::bold_font(13.0))
                                        .color(colors::TEXT),
                                );
                                if !plugin.version.is_empty() {
                                    ui.label(
                                        RichText::new(format!("v{}", plugin.version))
                                            .small()
                                            .color(colors::TEXT_SECONDARY),
                                    );
                                }
                                if !plugin.author.is_empty() {
                                    ui.label(
                                        RichText::new(format!("by {}", plugin.author))
                                            .small()
                                            .color(colors::TEXT_SECONDARY),
                                    );
                                }

                                let (badge_text, badge_color) = status_badge(&plugin);
                                ui.label(RichText::new(badge_text).small().color(badge_color));

                                if !plugin.encrypted {
                                    let toggle_label = if plugin.running { "Stop" } else { "Start" };
                                    if theme::button(
                                        ui,
                                        toggle_label,
                                        ButtonKind::Secondary,
                                        daemon_connected,
                                    )
                                    .on_hover_text(if daemon_connected {
                                        "Start or stop this plugin process in deckpad-daemon"
                                    } else {
                                        "Start the DeckPad engine to run plugins"
                                    })
                                    .clicked()
                                    {
                                        emitted = Some(if plugin.running {
                                            PluginPanelAction::Stop(plugin.id.clone())
                                        } else {
                                            PluginPanelAction::Start(plugin.id.clone())
                                        });
                                    }
                                }
                            });

                            if let Some(err) = &plugin.error {
                                ui.label(RichText::new(err).small().color(colors::WARNING));
                            } else if !plugin.description.is_empty() {
                                ui.label(
                                    RichText::new(&plugin.description)
                                        .small()
                                        .color(colors::TEXT_SECONDARY),
                                );
                            }

                            if is_expanded && !plugin.actions.is_empty() {
                                ui.add_space(4.0);
                                for action in &plugin.actions {
                                    if !needle.is_empty()
                                        && !plugin_header_matches(&plugin, &needle)
                                        && !action_matches(action, &needle)
                                    {
                                        continue;
                                    }
                                    ui.horizontal_wrapped(|ui| {
                                        ui.spacing_mut().item_spacing = Vec2::new(8.0, 2.0);
                                        ui.add_space(16.0);
                                        ui.label(RichText::new(&action.name).color(colors::TEXT));
                                        ui.label(
                                            RichText::new(&action.uuid)
                                                .monospace()
                                                .small()
                                                .color(colors::TEXT_SECONDARY),
                                        );
                                        if theme::button(
                                            ui,
                                            &bind_label,
                                            ButtonKind::Primary,
                                            true,
                                        )
                                        .clicked()
                                        {
                                            emitted = Some(PluginPanelAction::BindAction {
                                                plugin_name: plugin.name.clone(),
                                                action: action.clone(),
                                            });
                                        }
                                    });
                                }
                            }
                        });
                }
            });

        emitted
    }
}

/// Returns `(label, color)` for a plugin's status badge.
pub fn status_badge(plugin: &IpcPluginInfo) -> (&'static str, egui::Color32) {
    if plugin.encrypted {
        ("Marketplace-Encrypted", colors::WARNING)
    } else if plugin.running {
        ("Running", colors::CONNECTED)
    } else {
        ("Stopped", colors::TEXT_SECONDARY)
    }
}

fn plugin_header_matches(plugin: &IpcPluginInfo, needle: &str) -> bool {
    plugin.name.to_ascii_lowercase().contains(needle)
        || plugin.id.to_ascii_lowercase().contains(needle)
        || plugin.author.to_ascii_lowercase().contains(needle)
        || plugin.description.to_ascii_lowercase().contains(needle)
        || plugin
            .category
            .as_deref()
            .is_some_and(|cat| cat.to_ascii_lowercase().contains(needle))
}

fn action_matches(action: &IpcPluginAction, needle: &str) -> bool {
    action.name.to_ascii_lowercase().contains(needle)
        || action.uuid.to_ascii_lowercase().contains(needle)
        || action
            .tooltip
            .as_deref()
            .is_some_and(|tip| tip.to_ascii_lowercase().contains(needle))
}

fn plugin_matches(plugin: &IpcPluginInfo, needle: &str) -> bool {
    plugin_header_matches(plugin, needle)
        || plugin
            .actions
            .iter()
            .any(|action| action_matches(action, needle))
}

fn pick_plugin_path() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Install Elgato Stream Deck Plugin (.streamDeckPlugin or .sdPlugin)")
        .add_filter("Stream Deck Plugin", &["streamDeckPlugin", "zip"])
        .pick_file()
}

/// Default local directories scanned for `.sdPlugin` bundles when standalone.
pub fn default_local_plugin_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    #[cfg(windows)]
    {
        if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
            let base = PathBuf::from(appdata);
            dirs.push(base.join("deckpad").join("plugins"));
            dirs.push(base.join("Elgato").join("StreamDeck").join("Plugins"));
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            let base = PathBuf::from(home).join("Library").join("Application Support");
            dirs.push(base.join("deckpad").join("plugins"));
            dirs.push(base.join("com.elgato.StreamDeck").join("Plugins"));
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            dirs.push(PathBuf::from(xdg).join("deckpad").join("plugins"));
        } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            dirs.push(
                PathBuf::from(home)
                    .join(".local")
                    .join("share")
                    .join("deckpad")
                    .join("plugins"),
            );
        }
    }
    dirs
}

/// Scan default DeckPad and Elgato `.sdPlugin` directories on disk.
pub fn scan_local_plugins() -> Vec<IpcPluginInfo> {
    scan_plugin_dirs(&default_local_plugin_dirs())
}

/// Scan a list of directories for `*.sdPlugin` bundles, deduplicating by plugin ID.
pub fn scan_plugin_dirs(dirs: &[PathBuf]) -> Vec<IpcPluginInfo> {
    let mut seen = HashSet::new();
    let mut plugins = Vec::new();

    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let is_sd_plugin = path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("sdPlugin"));
            if !is_sd_plugin {
                continue;
            }
            if let Some(info) = parse_sd_plugin_dir(&path)
                && seen.insert(info.id.clone())
            {
                plugins.push(info);
            }
        }
    }

    plugins.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    plugins
}

/// Parse a single `.sdPlugin` directory's `manifest.json` (or detect Marketplace encryption).
pub fn parse_sd_plugin_dir(plugin_dir: &Path) -> Option<IpcPluginInfo> {
    let manifest_path = plugin_dir.join("manifest.json");
    let raw = std::fs::read(&manifest_path).ok()?;
    let fallback_id = plugin_dir
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("unknown.plugin")
        .to_string();

    if raw.starts_with(ELGATO_ENCRYPTED_HEADER) {
        return Some(IpcPluginInfo {
            id: fallback_id.clone(),
            name: fallback_id,
            author: String::new(),
            version: String::new(),
            description: String::new(),
            category: None,
            path: plugin_dir.to_path_buf(),
            sdk_version: 2,
            running: false,
            encrypted: true,
            error: Some("Marketplace-encrypted Elgato plugin bundle (manifest is encrypted).".into()),
            actions: Vec::new(),
        });
    }

    let text = std::str::from_utf8(&raw)
        .ok()
        .map(|s| s.trim_start_matches('\u{feff}'))?;
    let json: Value = match serde_json::from_str(text) {
        Ok(val) => val,
        Err(err) => {
            return Some(IpcPluginInfo {
                id: fallback_id.clone(),
                name: fallback_id,
                author: String::new(),
                version: String::new(),
                description: String::new(),
                category: None,
                path: plugin_dir.to_path_buf(),
                sdk_version: 2,
                running: false,
                encrypted: false,
                error: Some(format!("Invalid manifest.json: {err}")),
                actions: Vec::new(),
            });
        }
    };

    let id = json
        .get("UUID")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| fallback_id.clone());
    let name = json
        .get("Name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| id.clone());
    let author = json
        .get("Author")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let version = json
        .get("Version")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let description = json
        .get("Description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let category = json
        .get("Category")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let sdk_version = json
        .get("SDKVersion")
        .and_then(Value::as_u64)
        .unwrap_or(2) as u32;

    let actions = json
        .get("Actions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|item| parse_manifest_action(plugin_dir, item))
                .collect()
        })
        .unwrap_or_default();

    Some(IpcPluginInfo {
        id,
        name,
        author,
        version,
        description,
        category,
        path: plugin_dir.to_path_buf(),
        sdk_version,
        running: false,
        encrypted: false,
        error: None,
        actions,
    })
}

fn parse_manifest_action(plugin_dir: &Path, item: &Value) -> Option<IpcPluginAction> {
    let uuid = item.get("UUID").and_then(Value::as_str)?.trim().to_string();
    if uuid.is_empty() {
        return None;
    }
    let name = item
        .get("Name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| uuid.clone());
    let tooltip = item
        .get("Tooltip")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let icon_path = item
        .get("Icon")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .and_then(|rel| resolve_plugin_icon(plugin_dir, rel));
    let controllers = item
        .get("Controllers")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let supported_in_multi_actions = item
        .get("SupportedInMultiActions")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    Some(IpcPluginAction {
        uuid,
        name,
        tooltip,
        icon_path,
        controllers,
        supported_in_multi_actions,
    })
}

fn resolve_plugin_icon(plugin_dir: &Path, rel: &str) -> Option<PathBuf> {
    let candidate = plugin_dir.join(rel);
    if candidate.is_file() {
        return Some(candidate);
    }
    for ext in ["png", "svg"] {
        let with_ext = plugin_dir.join(format!("{rel}.{ext}"));
        if with_ext.is_file() {
            return Some(with_ext);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn temp_plugin_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("deckpad-plugin-panel-{tag}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("create temp plugin dir");
        dir
    }

    #[test]
    fn scans_open_and_encrypted_sdplugin_bundles_and_filters() {
        let root = temp_plugin_root("scan");
        let open_dir = root.join("com.example.counter.sdPlugin");
        std::fs::create_dir_all(&open_dir).unwrap();
        std::fs::write(
            open_dir.join("manifest.json"),
            r#"{
                "UUID": "com.example.counter",
                "Name": "Counter Plugin",
                "Author": "DeckPad",
                "Version": "1.2.0",
                "Description": "Counts key presses",
                "Category": "Utilities",
                "SDKVersion": 3,
                "Actions": [
                    {
                        "UUID": "com.example.counter.increment",
                        "Name": "Increment Counter",
                        "Tooltip": "Adds one",
                        "Controllers": ["Keypad"],
                        "SupportedInMultiActions": true
                    }
                ]
            }"#,
        )
        .unwrap();

        let enc_dir = root.join("com.elgato.marketplace.sdPlugin");
        std::fs::create_dir_all(&enc_dir).unwrap();
        std::fs::write(enc_dir.join("manifest.json"), b"ELGATO\x00\x01\x02encrypted").unwrap();

        let plugins = scan_plugin_dirs(std::slice::from_ref(&root));
        assert_eq!(plugins.len(), 2);

        let encrypted = plugins
            .iter()
            .find(|p| p.id == "com.elgato.marketplace")
            .expect("encrypted plugin found");
        assert!(encrypted.encrypted);
        assert_eq!(status_badge(encrypted).0, "Marketplace-Encrypted");

        let open = plugins
            .iter()
            .find(|p| p.id == "com.example.counter")
            .expect("open plugin found");
        assert!(!open.encrypted);
        assert_eq!(open.name, "Counter Plugin");
        assert_eq!(open.sdk_version, 3);
        assert_eq!(open.actions.len(), 1);
        assert_eq!(open.actions[0].uuid, "com.example.counter.increment");
        assert_eq!(status_badge(open).0, "Stopped");

        let mut panel = PluginPanelState::new();
        panel.set_plugins(plugins);
        panel.search = "increment".into();
        let filtered = panel.filtered_plugins();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].id, "com.example.counter");

        panel.search = "marketplace".into();
        let filtered_enc = panel.filtered_plugins();
        assert_eq!(filtered_enc.len(), 1);
        assert_eq!(filtered_enc[0].id, "com.elgato.marketplace");

        panel.search = "nonexistent".into();
        assert!(panel.filtered_plugins().is_empty());

        let _ = std::fs::remove_dir_all(&root);
    }
}
