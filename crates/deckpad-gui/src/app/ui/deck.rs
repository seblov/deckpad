//! Stream Deck tab: physical deck selector, page/folder bar, key grid, Plus touchstrip/dials,
//! Neo infobar, Plugins & Action Catalog panel, and Key/Dial Inspector.

use super::{field_label, secondary_text, section_heading};
use crate::app::{
    DeckModel, DeckPadApp, KEY_COLOR_PRESETS, action_summary, default_sound_color_hex, key_color,
    lighten, normalize_hex, parse_hex_color, truncate_label, wrap_label,
};
use crate::plugin_panel::status_badge;
use crate::theme::{self, ButtonKind, colors};
use deckpad_core::deck::{DeckAction, DialBinding, MediaKey, ObsAction};
use deckpad_core::ipc::PhysicalDeckInfo;
use deckpad_core::sound::RoutingTarget;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Margin, Rect, RichText, ScrollArea, Sense, Stroke,
    StrokeKind, Vec2,
};
use std::time::Instant;

fn format_action_inspector_header(action: &DeckAction) -> String {
    match action {
        DeckAction::PlaySound { .. } => "Soundboard: Play Sound".into(),
        DeckAction::StopAll => "Soundboard: Stop All".into(),
        DeckAction::TogglePause => "Soundboard: Pause / Resume".into(),
        DeckAction::ToggleMicMute => "Soundboard: Toggle Mic Mute".into(),
        DeckAction::SetRouting(_) => "Soundboard: Set Routing".into(),
        DeckAction::SelectCategory(_) => "Soundboard: Select Category".into(),
        DeckAction::AdjustVolume { delta_db } => {
            if *delta_db >= 0.0 {
                format!("Soundboard: Volume +{delta_db:.0} dB")
            } else {
                format!("Soundboard: Volume {delta_db:.0} dB")
            }
        }
        DeckAction::MultiAction { .. } => "Multi Action".into(),
        DeckAction::MultiActionSwitch { .. } => "Multi Action: Switch".into(),
        DeckAction::RandomAction { .. } => "Multi Action: Random".into(),
        DeckAction::Delay { .. } => "Multi Action: Delay".into(),
        DeckAction::SwitchPage { .. } => "Navigation: Switch Page".into(),
        DeckAction::OpenFolder { .. } => "Navigation: Folder".into(),
        DeckAction::NavigateBack => "Navigation: Back".into(),
        DeckAction::SetBrightness { .. } => "Stream Deck: Brightness".into(),
        DeckAction::SleepDeck => "Stream Deck: Sleep".into(),
        DeckAction::RunCommand { .. } => "System: Open App / File".into(),
        DeckAction::OpenUrl { .. } => "System: Website".into(),
        DeckAction::SendHotkey { .. } => "System: Hotkey".into(),
        DeckAction::TypeText { .. } => "System: Type Text".into(),
        DeckAction::MediaControl(_) => "System: Media Control".into(),
        DeckAction::Obs(action) => match action {
            ObsAction::SwitchScene { .. } => "OBS Studio: Switch Scene".into(),
            ObsAction::ToggleSource { .. } => "OBS Studio: Toggle Source".into(),
            ObsAction::ToggleMute { .. } => "OBS Studio: Toggle Mute".into(),
            ObsAction::ToggleRecord => "OBS Studio: Toggle Record".into(),
            ObsAction::ToggleStream => "OBS Studio: Toggle Stream".into(),
        },
        DeckAction::PluginAction { name, .. } => format!("Plugin: {name}"),
    }
}

fn physical_deck_option_label(deck: &PhysicalDeckInfo) -> String {
    let keys = usize::from(deck.rows) * usize::from(deck.cols);
    match deck
        .serial
        .as_deref()
        .map(str::trim)
        .filter(|serial| !serial.is_empty())
    {
        Some(serial) => format!("{} · S/N {} · {} keys", deck.name, serial, keys),
        None => format!("{} · {} keys", deck.name, keys),
    }
}

fn contrast_text(background: Color32) -> Color32 {
    let luminance = (0.2126 * f32::from(background.r())
        + 0.7152 * f32::from(background.g())
        + 0.0722 * f32::from(background.b()))
        / 255.0;
    if luminance > 0.62 {
        colors::TEXT_ON_ACCENT
    } else {
        colors::TEXT
    }
}

impl DeckPadApp {
    pub(super) fn ui_stream_deck(&mut self, ui: &mut egui::Ui) {
        let catalog = egui::Panel::right("action_catalog_sidebar")
            .default_size(270.0)
            .size_range(220.0..=420.0)
            .resizable(true)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(colors::RAISED)
                    .inner_margin(Margin::symmetric(12, 12)),
            )
            .show(ui, |ui| self.ui_action_catalog_sidebar(ui));
        ui.painter().vline(
            catalog.response.rect.left() + 0.5,
            catalog.response.rect.y_range(),
            Stroke::new(1.0, colors::HAIRLINE),
        );

        let header = egui::Panel::top("stream_deck_header")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(colors::PAGE)
                    .inner_margin(Margin::symmetric(16, 12)),
            )
            .show(ui, |ui| self.ui_deck_header(ui));
        ui.painter().hline(
            header.response.rect.x_range(),
            header.response.rect.bottom() - 0.5,
            Stroke::new(1.0, colors::HAIRLINE),
        );

        let inspector = egui::Panel::bottom("property_inspector_panel")
            .default_size(256.0)
            .size_range(190.0..=440.0)
            .resizable(true)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(colors::RAISED)
                    .inner_margin(Margin::symmetric(16, 12)),
            )
            .show(ui, |ui| {
                if self.plugin_panel.open {
                    let connected = self.ipc.is_connected();
                    let selected_key = self.selected_key;
                    if let Some(action) = self.plugin_panel.ui(ui, connected, selected_key) {
                        self.handle_plugin_panel_action(action);
                    }
                } else if let Some(dial_index) = self.selected_dial
                    && self.selected_deck_has_dials()
                {
                    self.ui_dial_inspector(ui, dial_index);
                } else {
                    self.ui_key_inspector(ui);
                }
            });
        ui.painter().hline(
            inspector.response.rect.x_range(),
            inspector.response.rect.top() + 0.5,
            Stroke::new(1.0, colors::HAIRLINE),
        );

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(colors::PAGE)
                    .inner_margin(Margin::symmetric(16, 12)),
            )
            .show(ui, |ui| self.ui_deck_grid(ui));
    }

    fn ui_deck_header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
            field_label(ui, "Deck");
            let is_virtual = self.is_virtual_deck_selected();
            let (rows, cols) = self.selected_deck_grid();
            let selected_text = match self.selected_physical_deck_info() {
                Some(deck) => physical_deck_option_label(deck),
                None => format!(
                    "Virtual deck · {rows}×{cols} · {} keys",
                    usize::from(rows) * usize::from(cols)
                ),
            };
            let decks = self.physical_decks.clone();
            let selected_physical = self.selected_physical_deck.clone();
            egui::ComboBox::from_id_salt("deck_selector")
                .selected_text(selected_text)
                .width(380.0)
                .show_ui(ui, |ui| {
                    let virtual_rows = self.deck_model.grid_size().0;
                    let virtual_cols = self.deck_model.grid_size().1;
                    let virtual_label = format!(
                        "Virtual deck · {virtual_rows}×{virtual_cols} · {} keys",
                        self.deck_model.key_count()
                    );
                    if ui.selectable_label(is_virtual, virtual_label).clicked() {
                        self.select_physical_deck(None);
                    }
                    for deck in &decks {
                        let selected = selected_physical.as_deref() == Some(deck.id.as_str());
                        if ui
                            .selectable_label(selected, physical_deck_option_label(deck))
                            .clicked()
                        {
                            self.select_physical_deck(Some(&deck.id));
                        }
                    }
                });
            if theme::button(ui, "Scan USB", ButtonKind::Secondary, true).clicked() {
                self.refresh_physical_decks();
            }
            if theme::button(ui, "Import Profile…", ButtonKind::Secondary, true).clicked() {
                self.import_elgato_profile_dialog();
            }
            if theme::button(ui, "Export .sdProfile…", ButtonKind::Ghost, true).clicked() {
                self.export_elgato_profile_dialog();
            }
            let plugins_label = format!(
                "Plugins ({}){}",
                self.plugin_panel.plugins.len(),
                if self.plugin_panel.open { " ▾" } else { " ▸" }
            );
            let plugins_kind = if self.plugin_panel.open {
                ButtonKind::Primary
            } else {
                ButtonKind::Secondary
            };
            if theme::button(ui, &plugins_label, plugins_kind, true).clicked() {
                self.plugin_panel.open = !self.plugin_panel.open;
                if self.plugin_panel.open && !self.plugin_panel.loaded {
                    self.refresh_plugins(false);
                }
            }
        });

        ui.add_space(8.0);
        let has_physical = !self.is_virtual_deck_selected();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
            if !has_physical {
                field_label(ui, "Virtual size");
                let current_model = self.deck_model;
                egui::ComboBox::from_id_salt("virtual_deck_model")
                    .selected_text(current_model.label())
                    .width(120.0)
                    .show_ui(ui, |ui| {
                        for model in DeckModel::ALL {
                            if ui
                                .selectable_label(self.deck_model == model, model.label())
                                .clicked()
                            {
                                self.set_deck_model(model);
                            }
                        }
                    });
                ui.add_space(8.0);
            }
            field_label(ui, "Brightness");
            let mut brightness = f32::from(self.deck_brightness);
            let slider = ui
                .add_enabled_ui(has_physical, |ui| {
                    theme::slider(ui, &mut brightness, 0.0..=100.0, 120.0)
                })
                .inner;
            if slider.changed() {
                self.set_deck_brightness(brightness.round() as u8);
            }
            ui.label(
                RichText::new(format!("{}%", self.deck_brightness))
                    .monospace()
                    .small()
                    .color(colors::TEXT_SECONDARY),
            );
            if theme::button(ui, "Push All to Deck", ButtonKind::Secondary, has_physical).clicked()
            {
                self.push_selected_deck();
            }
            if theme::button(ui, "Reset", ButtonKind::Ghost, has_physical).clicked() {
                self.reset_selected_deck();
            }
        });

        if self.physical_decks.is_empty() {
            ui.add_space(6.0);
            let message = if self.ipc.is_connected() {
                "No physical Stream Decks detected. Connect a deck over USB and select Scan USB."
            } else {
                "Start the DeckPad engine to detect physical Stream Decks over USB."
            };
            secondary_text(ui, message);
        }

        if let Some(message) = self.elgato_conflict_message() {
            ui.add_space(8.0);
            egui::Frame::new()
                .fill(colors::RAISED)
                .stroke(Stroke::new(1.0, colors::HAIRLINE))
                .corner_radius(CornerRadius::same(theme::RADIUS))
                .inner_margin(Margin::symmetric(12, 10))
                .show(ui, |ui| {
                    ui.label(RichText::new(message).color(colors::WARNING));
                });
        }
    }

    fn ui_deck_grid(&mut self, ui: &mut egui::Ui) {
        let (rows, cols) = self.selected_deck_grid();
        let (rows, cols) = (usize::from(rows), usize::from(cols));
        self.sync_page_name_draft();
        let pages = self.page_names();
        let active_page = self.current_page_index();
        let mut goto_page: Option<usize> = None;
        let mut goto_crumb: Option<usize> = None;
        let mut add_page = false;
        let mut add_folder = false;
        let mut delete_page = false;
        let mut rename_to: Option<String> = None;

        // Page & Folder Management Bar
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
            section_heading(ui, "Deck keys");
            ui.label(
                RichText::new(format!("{rows}×{cols} · {} keys", rows * cols))
                    .small()
                    .color(colors::TEXT_SECONDARY),
            );
            if !pages.is_empty() {
                ui.add_space(4.0);
                let selected_text = pages
                    .get(active_page)
                    .map(|name| format!("Page {} · {name}", active_page + 1))
                    .unwrap_or_else(|| "Page 1".into());
                egui::ComboBox::from_id_salt("deck_page_selector")
                    .selected_text(selected_text)
                    .width(160.0)
                    .show_ui(ui, |ui| {
                        for (index, name) in pages.iter().enumerate() {
                            if ui
                                .selectable_label(
                                    index == active_page,
                                    format!("Page {} · {name}", index + 1),
                                )
                                .clicked()
                                && index != active_page
                            {
                                goto_page = Some(index);
                            }
                        }
                    });
                if theme::button(ui, "+ Page", ButtonKind::Secondary, true).clicked() {
                    add_page = true;
                }
                if theme::button(ui, "+ Folder", ButtonKind::Secondary, true).clicked() {
                    add_folder = true;
                }
                if theme::text_input(ui, &mut self.inspector_page_name, "Rename page", 110.0)
                    .changed()
                {
                    rename_to = Some(self.inspector_page_name.clone());
                }
                if theme::button(ui, "Delete Page", ButtonKind::Destructive, pages.len() > 1).clicked() {
                    delete_page = true;
                }
            }
        });

        // Clickable folder breadcrumbs when inside a sub-page or folder
        let breadcrumbs = self.folder_breadcrumbs.clone();
        if breadcrumbs.len() > 1 || active_page > 0 {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(4.0, 2.0);
                if theme::button(ui, "← Back", ButtonKind::Ghost, true).clicked() {
                    if breadcrumbs.len() > 1 {
                        goto_crumb = Some(breadcrumbs.len() - 2);
                    } else {
                        goto_page = Some(0);
                    }
                }
                let trail: Vec<usize> = if breadcrumbs.len() > 1 {
                    breadcrumbs
                } else {
                    vec![0, active_page]
                };
                for (pos, &page_idx) in trail.iter().enumerate() {
                    if pos > 0 {
                        ui.label(RichText::new("›").small().color(colors::TEXT_SECONDARY));
                    }
                    let crumb_name = pages
                        .get(page_idx)
                        .map(|n| truncate_label(n, 22))
                        .unwrap_or_else(|| format!("Page {}", page_idx + 1));
                    let is_last = pos + 1 == trail.len();
                    if is_last {
                        ui.label(
                            RichText::new(crumb_name)
                                .font(theme::bold_font(12.0))
                                .color(colors::TEXT),
                        );
                    } else if theme::button(ui, &crumb_name, ButtonKind::Ghost, true).clicked() {
                        if pos < self.folder_breadcrumbs.len() {
                            goto_crumb = Some(pos);
                        } else {
                            goto_page = Some(page_idx);
                        }
                    }
                }
            });
        }

        if let Some(name) = rename_to {
            self.rename_current_page(&name);
        }
        if add_page {
            self.add_deck_page();
        } else if add_folder {
            self.add_deck_folder(None);
        } else if delete_page {
            self.delete_current_page();
        } else if let Some(crumb_pos) = goto_crumb {
            self.navigate_to_breadcrumb(crumb_pos);
        } else if let Some(page_index) = goto_page {
            self.select_deck_page(page_index);
        }

        ui.add_space(12.0);
        if rows == 0 || cols == 0 {
            secondary_text(ui, "This deck reports no keys.");
            return;
        }

        let spacing = 8.0;
        let available = ui.available_width();
        let cell_w = ((available - spacing * cols.saturating_sub(1) as f32) / cols as f32)
            .clamp(44.0, 96.0);
        let cell_h = (cell_w * 0.9).max(44.0);
        let now = Instant::now();
        let mut clicked: Option<usize> = None;
        let mut double_clicked_page: Option<usize> = None;
        let grid_id = self
            .selected_physical_deck
            .clone()
            .unwrap_or_else(|| "virtual".into());
        let has_dials = self.selected_deck_has_dials();
        let has_infobar = self.selected_deck_has_infobar();

        ScrollArea::vertical()
            .id_salt("deck_grid_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new(("deck_grid", grid_id))
                    .spacing(Vec2::splat(spacing))
                    .show(ui, |ui| {
                        for row in 0..rows {
                            for col in 0..cols {
                                let key_index = row * cols + col;
                                let key = self.selected_key_for_page(key_index);
                                let label = key
                                    .as_ref()
                                    .map(|binding| binding.visual.label.clone())
                                    .unwrap_or_default();
                                let base_color = key
                                    .as_ref()
                                    .map(key_color)
                                    .unwrap_or(colors::INTERACTIVE);
                                let unbound = key.is_none();
                                let selected = self.selected_key == Some(key_index);
                                let flashing = self.key_is_flashing(key_index, now);
                                let playing = key
                                    .as_ref()
                                    .is_some_and(|binding| self.key_is_playing(binding, now));
                                let progress = if playing {
                                    key.as_ref()
                                        .map(|binding| self.playback_progress(binding, now))
                                        .unwrap_or(0.0)
                                } else {
                                    0.0
                                };
                                let icon_path = key
                                    .as_ref()
                                    .and_then(|binding| binding.visual.icon_path.clone());
                                let nav_target =
                                    key.as_ref().and_then(|binding| match &binding.action {
                                        DeckAction::SwitchPage { page_index } => Some(*page_index),
                                        DeckAction::OpenFolder { folder_id } => {
                                            self.page_index_for_folder(*folder_id)
                                        }
                                        _ => None,
                                    });
                                let tooltip = match &key {
                                    Some(binding) => format!(
                                        "Key {}: {} ({})",
                                        key_index + 1,
                                        if binding.visual.label.is_empty() {
                                            "Unnamed"
                                        } else {
                                            binding.visual.label.as_str()
                                        },
                                        action_summary(&binding.action)
                                    ),
                                    None => format!("Key {}: unbound", key_index + 1),
                                };

                                let (rect, response) = ui.allocate_exact_size(
                                    Vec2::new(cell_w, cell_h),
                                    Sense::click(),
                                );
                                let fill = if flashing {
                                    lighten(base_color, 0.35)
                                } else if response.hovered() && !unbound {
                                    lighten(base_color, 0.15)
                                } else if response.hovered() {
                                    colors::ACTIVE
                                } else {
                                    base_color
                                };
                                {
                                    let painter = ui.painter();
                                    painter.rect_filled(
                                        rect,
                                        CornerRadius::same(theme::RADIUS),
                                        fill,
                                    );
                                    if selected {
                                        painter.rect_stroke(
                                            rect,
                                            CornerRadius::same(theme::RADIUS),
                                            Stroke::new(1.5, colors::TEXT),
                                            StrokeKind::Inside,
                                        );
                                    } else if flashing {
                                        painter.rect_stroke(
                                            rect,
                                            CornerRadius::same(theme::RADIUS),
                                            Stroke::new(2.0, colors::TEXT),
                                            StrokeKind::Inside,
                                        );
                                    } else {
                                        painter.rect_stroke(
                                            rect,
                                            CornerRadius::same(theme::RADIUS),
                                            Stroke::new(1.0, colors::HAIRLINE),
                                            StrokeKind::Inside,
                                        );
                                    }
                                }

                                let icon_texture = icon_path
                                    .as_deref()
                                    .and_then(|path| self.key_icon_texture(ui.ctx(), path));
                                let painter = ui.painter();
                                if let Some(texture) = icon_texture {
                                    let inner = rect.shrink(4.0);
                                    let uv = Rect::from_min_max(
                                        egui::pos2(0.0, 0.0),
                                        egui::pos2(1.0, 1.0),
                                    );
                                    painter.with_clip_rect(inner).image(
                                        texture.id(),
                                        inner,
                                        uv,
                                        Color32::WHITE,
                                    );
                                    if !label.is_empty() {
                                        let strip_h = (rect.height() * 0.32).clamp(16.0, 26.0);
                                        let strip = Rect::from_min_max(
                                            egui::pos2(rect.left(), rect.bottom() - strip_h),
                                            rect.max,
                                        );
                                        painter.rect_filled(
                                            strip,
                                            CornerRadius::same(theme::RADIUS),
                                            Color32::from_black_alpha(170),
                                        );
                                        let font_size = (cell_w * 0.16).clamp(9.0, 12.0);
                                        let max_chars = if cell_w < 52.0 {
                                            6
                                        } else if cell_w < 76.0 {
                                            9
                                        } else {
                                            11
                                        };
                                        painter.text(
                                            egui::pos2(
                                                rect.center().x,
                                                rect.bottom() - strip_h * 0.5,
                                            ),
                                            Align2::CENTER_CENTER,
                                            truncate_label(&label, max_chars),
                                            FontId::proportional(font_size),
                                            Color32::WHITE,
                                        );
                                    }
                                } else if label.is_empty() {
                                    painter.text(
                                        rect.center(),
                                        Align2::CENTER_CENTER,
                                        format!("{}", key_index + 1),
                                        FontId::proportional((cell_w * 0.22).clamp(11.0, 16.0)),
                                        colors::TEXT_SECONDARY,
                                    );
                                } else {
                                    let font_size = (cell_w * 0.19).clamp(10.0, 13.5);
                                    let max_chars = if cell_w < 52.0 {
                                        6
                                    } else if cell_w < 76.0 {
                                        9
                                    } else {
                                        11
                                    };
                                    let lines = wrap_label(&label, max_chars);
                                    let line_height = font_size + 2.0;
                                    let total_height = lines.len() as f32 * line_height;
                                    let start_y =
                                        rect.center().y - total_height / 2.0 + line_height / 2.0;
                                    let text_color = contrast_text(fill);
                                    for (line_index, line) in lines.iter().enumerate() {
                                        painter.text(
                                            egui::pos2(
                                                rect.center().x,
                                                start_y + line_index as f32 * line_height,
                                            ),
                                            Align2::CENTER_CENTER,
                                            line,
                                            FontId::proportional(font_size),
                                            text_color,
                                        );
                                    }
                                }
                                if playing {
                                    let bar_width =
                                        (rect.width() - 8.0) * progress.clamp(0.0, 1.0);
                                    let bar_rect = Rect::from_min_size(
                                        egui::pos2(rect.left() + 4.0, rect.bottom() - 6.0),
                                        Vec2::new(bar_width.max(2.0), 3.0),
                                    );
                                    painter.rect_filled(
                                        bar_rect,
                                        CornerRadius::same(2),
                                        colors::ACCENT,
                                    );
                                }

                                let response = response.on_hover_text(tooltip);
                                if response.double_clicked() && nav_target.is_some() {
                                    double_clicked_page = nav_target;
                                } else if response.clicked() {
                                    clicked = Some(key_index);
                                }
                            }
                            ui.end_row();
                        }
                    });

                if has_dials {
                    ui.add_space(16.0);
                    self.ui_plus_touchstrip_and_dials(ui);
                } else if has_infobar {
                    ui.add_space(16.0);
                    self.ui_neo_infobar(ui);
                }
            });

        if let Some(page_index) = double_clicked_page {
            self.select_deck_page(page_index);
        } else if let Some(key_index) = clicked {
            self.select_deck_key(key_index);
        }
    }

    fn ui_plus_touchstrip_and_dials(&mut self, ui: &mut egui::Ui) {
        section_heading(ui, "Touchstrip & 4 Rotary Dials");
        ui.add_space(6.0);

        let mut dial_event: Option<(usize, DialUiEvent)> = None;

        // Touchstrip (4 interactive LCD segments)
        egui::Frame::new()
            .fill(colors::RAISED)
            .stroke(Stroke::new(1.0, colors::HAIRLINE))
            .corner_radius(CornerRadius::same(theme::RADIUS))
            .inner_margin(Margin::symmetric(8, 6))
            .show(ui, |ui| {
                let seg_w = ((ui.available_width() - 24.0) / 4.0).clamp(80.0, 170.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                    for dial_idx in 0..4 {
                        let binding = self.selected_dial_binding(dial_idx);
                        let is_selected = self.selected_dial == Some(dial_idx);
                        let label = if binding.label.trim().is_empty() {
                            format!("Dial {}", dial_idx + 1)
                        } else {
                            truncate_label(&binding.label, 14)
                        };
                        let tap_hint = binding
                            .touch_tap
                            .as_deref()
                            .map(action_summary)
                            .unwrap_or_else(|| "Tap to select".into());
                        let (rect, response) =
                            ui.allocate_exact_size(Vec2::new(seg_w, 38.0), Sense::click());
                        let fill = if is_selected {
                            colors::ACTIVE
                        } else if response.hovered() {
                            colors::INTERACTIVE
                        } else {
                            colors::PAGE
                        };
                        ui.painter()
                            .rect_filled(rect, CornerRadius::same(4), fill);
                        ui.painter().rect_stroke(
                            rect,
                            CornerRadius::same(4),
                            Stroke::new(
                                if is_selected { 1.5 } else { 1.0 },
                                if is_selected {
                                    colors::ACCENT
                                } else {
                                    colors::HAIRLINE
                                },
                            ),
                            StrokeKind::Inside,
                        );
                        ui.painter().text(
                            egui::pos2(rect.center().x, rect.top() + 12.0),
                            Align2::CENTER_CENTER,
                            label,
                            FontId::proportional(11.5),
                            colors::TEXT,
                        );
                        ui.painter().text(
                            egui::pos2(rect.center().x, rect.bottom() - 10.0),
                            Align2::CENTER_CENTER,
                            truncate_label(&tap_hint, 16),
                            FontId::proportional(9.5),
                            colors::TEXT_SECONDARY,
                        );
                        if response.clicked() {
                            dial_event = Some((dial_idx, DialUiEvent::TouchTap));
                        }
                    }
                });
            });

        ui.add_space(8.0);

        // 4 Rotary Encoder controls
        let card_w = ((ui.available_width() - 24.0) / 4.0).clamp(110.0, 180.0);
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 8.0);
            for dial_idx in 0..4 {
                let binding = self.selected_dial_binding(dial_idx);
                let is_selected = self.selected_dial == Some(dial_idx);
                let title = if binding.label.trim().is_empty() {
                    format!("Dial {}", dial_idx + 1)
                } else {
                    truncate_label(&binding.label, 14)
                };
                egui::Frame::new()
                    .fill(if is_selected {
                        colors::ACTIVE
                    } else {
                        colors::RAISED
                    })
                    .stroke(Stroke::new(
                        if is_selected { 1.5 } else { 1.0 },
                        if is_selected {
                            colors::ACCENT
                        } else {
                            colors::HAIRLINE
                        },
                    ))
                    .corner_radius(CornerRadius::same(theme::RADIUS))
                    .inner_margin(Margin::symmetric(8, 8))
                    .show(ui, |ui| {
                        ui.set_width(card_w - 16.0);
                        ui.vertical_centered(|ui| {
                            if theme::button(ui, &title, ButtonKind::Ghost, true).clicked() {
                                dial_event = Some((dial_idx, DialUiEvent::Select));
                            }
                            ui.add_space(4.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
                                if theme::button(ui, "-", ButtonKind::Secondary, true)
                                    .on_hover_text("Turn CCW")
                                    .clicked()
                                {
                                    dial_event = Some((dial_idx, DialUiEvent::Ccw));
                                }
                                if theme::button(ui, "Press", ButtonKind::Secondary, true)
                                    .on_hover_text("Press Dial")
                                    .clicked()
                                {
                                    dial_event = Some((dial_idx, DialUiEvent::Press));
                                }
                                if theme::button(ui, "+", ButtonKind::Secondary, true)
                                    .on_hover_text("Turn CW")
                                    .clicked()
                                {
                                    dial_event = Some((dial_idx, DialUiEvent::Cw));
                                }
                            });
                        });
                    });
            }
        });

        if let Some((dial_idx, ev)) = dial_event {
            match ev {
                DialUiEvent::Select => self.select_dial(Some(dial_idx)),
                DialUiEvent::Ccw => self.trigger_dial_ccw(dial_idx),
                DialUiEvent::Press => self.trigger_dial_press(dial_idx),
                DialUiEvent::Cw => self.trigger_dial_cw(dial_idx),
                DialUiEvent::TouchTap => self.trigger_dial_touch_tap(dial_idx),
            }
        }
    }

    fn ui_neo_infobar(&mut self, ui: &mut egui::Ui) {
        let pages = self.page_names();
        let active_page = self.current_page_index();
        let page_title = pages
            .get(active_page)
            .cloned()
            .unwrap_or_else(|| "Main".into());
        section_heading(ui, "Stream Deck Neo Infobar");
        ui.add_space(6.0);
        egui::Frame::new()
            .fill(colors::RAISED)
            .stroke(Stroke::new(1.0, colors::HAIRLINE))
            .corner_radius(CornerRadius::same(theme::RADIUS))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(12.0, 0.0);
                    if theme::button(ui, "◀", ButtonKind::Secondary, active_page > 0).clicked() {
                        self.select_deck_page(active_page.saturating_sub(1));
                    }
                    ui.label(
                        RichText::new(format!(
                            "Page {} / {} · {}",
                            active_page + 1,
                            pages.len().max(1),
                            page_title
                        ))
                        .font(theme::bold_font(12.5))
                        .color(colors::TEXT),
                    );
                    if theme::button(
                        ui,
                        "▶",
                        ButtonKind::Secondary,
                        active_page + 1 < pages.len(),
                    )
                    .clicked()
                    {
                        self.select_deck_page(active_page + 1);
                    }
                });
            });
    }

    fn ui_dial_inspector(&mut self, ui: &mut egui::Ui, dial_index: usize) {
        ScrollArea::vertical()
            .id_salt("dial_inspector_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    section_heading(ui, "Dial inspector");
                    if theme::button(ui, "Keys", ButtonKind::Ghost, true).clicked() {
                        self.select_dial(None);
                    }
                });
                ui.add_space(8.0);
                ui.label(
                    RichText::new(format!("Rotary Dial {}", dial_index + 1))
                        .font(theme::bold_font(13.0))
                        .color(colors::TEXT),
                );
                ui.add_space(10.0);

                let mut binding = self.selected_dial_binding(dial_index);
                let mut changed = false;
                let active_page = self.current_page_index();
                let pages = self.page_names();

                field_label(ui, "Dial label");
                ui.add_space(4.0);
                let width = (ui.available_width() - 2.0).max(100.0);
                if theme::text_input(
                    ui,
                    &mut binding.label,
                    &format!("Dial {}", dial_index + 1),
                    width,
                )
                .changed()
                {
                    changed = true;
                }
                ui.add_space(12.0);

                type DialSlotAccessor = fn(&mut DialBinding) -> &mut Option<Box<DeckAction>>;
                let slots: [(&str, &str, DialSlotAccessor); 4] = [
                    ("Turn CW (+)", "dial_cw_action", |b| &mut b.turn_cw),
                    ("Turn CCW (-)", "dial_ccw_action", |b| &mut b.turn_ccw),
                    ("Dial Press", "dial_press_action", |b| &mut b.press),
                    ("Touchstrip Tap", "dial_tap_action", |b| &mut b.touch_tap),
                ];

                for (title, salt, accessor) in slots {
                    field_label(ui, title);
                    ui.add_space(4.0);
                    let current = accessor(&mut binding).as_deref().cloned();
                    if let Some(new_action) = action_dropdown_with_id(
                        ui,
                        salt,
                        active_page,
                        current.as_ref(),
                        &pages,
                    ) {
                        *accessor(&mut binding) = Some(Box::new(new_action));
                        changed = true;
                    }
                    if accessor(&mut binding).is_some() {
                        ui.add_space(4.0);
                        if theme::button(ui, &format!("Clear {title}"), ButtonKind::Ghost, true)
                            .clicked()
                        {
                            *accessor(&mut binding) = None;
                            changed = true;
                        }
                    }
                    ui.add_space(10.0);
                }

                if changed {
                    self.set_dial_binding(dial_index, binding);
                }
            });
    }

    fn ui_action_catalog_sidebar(&mut self, ui: &mut egui::Ui) {
        let width = (ui.available_width() - 2.0).max(160.0);
        ui.horizontal(|ui| {
            section_heading(ui, "Actions");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(key_idx) = self.selected_key {
                    ui.label(
                        RichText::new(format!("Key {}", key_idx + 1))
                            .small()
                            .color(colors::TEXT_SECONDARY),
                    );
                }
            });
        });
        ui.add_space(6.0);
        theme::text_input(
            ui,
            &mut self.action_catalog_search,
            "Search actions…",
            width,
        );
        ui.add_space(8.0);

        let query = self.action_catalog_search.trim().to_ascii_lowercase();
        let active_page = self.current_page_index();
        let page_count = self.page_names().len();
        let first_sound_id = self.sound_ids.first().copied();
        let selected_key = self.selected_key;

        enum CatalogPick {
            Action(DeckAction),
            CreateFolder,
            PlaySound,
            PluginAction {
                action_uuid: String,
                title: String,
            },
        }
        let mut picked: Option<CatalogPick> = None;

        let categories: Vec<(&str, Vec<(&str, &str, CatalogPick)>)> = vec![
            (
                "Multi Action",
                vec![
                    (
                        "»",
                        "Multi Action",
                        CatalogPick::Action(DeckAction::MultiAction {
                            actions: Vec::new(),
                        }),
                    ),
                    (
                        "⇄",
                        "Multi Action Switch",
                        CatalogPick::Action(DeckAction::MultiActionSwitch {
                            state_a: Vec::new(),
                            state_b: Vec::new(),
                        }),
                    ),
                    (
                        "⚄",
                        "Random Action",
                        CatalogPick::Action(DeckAction::RandomAction {
                            actions: Vec::new(),
                        }),
                    ),
                    (
                        "⏱",
                        "Delay",
                        CatalogPick::Action(DeckAction::Delay { millis: 250 }),
                    ),
                ],
            ),
            (
                "Navigation",
                vec![
                    ("📁", "Create Folder", CatalogPick::CreateFolder),
                    (
                        "↗",
                        "Switch Page",
                        CatalogPick::Action(DeckAction::SwitchPage {
                            page_index: if active_page + 1 < page_count {
                                active_page + 1
                            } else {
                                0
                            },
                        }),
                    ),
                    (
                        "◀",
                        "Previous Page",
                        CatalogPick::Action(DeckAction::SwitchPage {
                            page_index: active_page.saturating_sub(1),
                        }),
                    ),
                    (
                        "▶",
                        "Next Page",
                        CatalogPick::Action(DeckAction::SwitchPage {
                            page_index: (active_page + 1).min(page_count.saturating_sub(1)),
                        }),
                    ),
                    (
                        "↩",
                        "Navigate Back",
                        CatalogPick::Action(DeckAction::NavigateBack),
                    ),
                ],
            ),
            (
                "Soundboard",
                vec![
                    ("▶", "Play Sound", CatalogPick::PlaySound),
                    ("■", "Stop All", CatalogPick::Action(DeckAction::StopAll)),
                    (
                        "⏯",
                        "Pause / Resume",
                        CatalogPick::Action(DeckAction::TogglePause),
                    ),
                    (
                        "🎙",
                        "Toggle Mic Mute",
                        CatalogPick::Action(DeckAction::ToggleMicMute),
                    ),
                    (
                        "🔀",
                        "Mic + Speakers",
                        CatalogPick::Action(DeckAction::SetRouting(RoutingTarget::MicAndSpeakers)),
                    ),
                    (
                        "🔊",
                        "Volume +3 dB",
                        CatalogPick::Action(DeckAction::AdjustVolume { delta_db: 3.0 }),
                    ),
                    (
                        "🔉",
                        "Volume -3 dB",
                        CatalogPick::Action(DeckAction::AdjustVolume { delta_db: -3.0 }),
                    ),
                ],
            ),
            (
                "Stream Deck",
                vec![
                    (
                        "☀",
                        "Brightness",
                        CatalogPick::Action(DeckAction::SetBrightness { percent: 80 }),
                    ),
                    ("☾", "Sleep", CatalogPick::Action(DeckAction::SleepDeck)),
                ],
            ),
            (
                "System",
                vec![
                    (
                        "🚀",
                        "Open App / File",
                        CatalogPick::Action(DeckAction::RunCommand {
                            program: String::new(),
                            args: Vec::new(),
                        }),
                    ),
                    (
                        "🌐",
                        "Website",
                        CatalogPick::Action(DeckAction::OpenUrl {
                            url: "https://".into(),
                        }),
                    ),
                    (
                        "⌨",
                        "Hotkey",
                        CatalogPick::Action(DeckAction::SendHotkey {
                            chord: String::new(),
                        }),
                    ),
                    (
                        "✎",
                        "Type Text",
                        CatalogPick::Action(DeckAction::TypeText {
                            text: String::new(),
                            press_enter: false,
                        }),
                    ),
                    (
                        "♫",
                        "Media Control",
                        CatalogPick::Action(DeckAction::MediaControl(MediaKey::PlayPause)),
                    ),
                ],
            ),
            (
                "OBS Studio",
                vec![
                    (
                        "🎬",
                        "Switch Scene",
                        CatalogPick::Action(DeckAction::Obs(ObsAction::SwitchScene {
                            scene: String::new(),
                        })),
                    ),
                    (
                        "👁",
                        "Toggle Source",
                        CatalogPick::Action(DeckAction::Obs(ObsAction::ToggleSource {
                            scene: String::new(),
                            source: String::new(),
                        })),
                    ),
                    (
                        "🔇",
                        "Toggle Mute",
                        CatalogPick::Action(DeckAction::Obs(ObsAction::ToggleMute {
                            input: String::new(),
                        })),
                    ),
                    (
                        "⏺",
                        "Toggle Record",
                        CatalogPick::Action(DeckAction::Obs(ObsAction::ToggleRecord)),
                    ),
                    (
                        "📡",
                        "Toggle Stream",
                        CatalogPick::Action(DeckAction::Obs(ObsAction::ToggleStream)),
                    ),
                ],
            ),
        ];

        ScrollArea::vertical()
            .id_salt("action_catalog_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (cat_idx, (category, items)) in categories.into_iter().enumerate() {
                    let matching: Vec<(&str, &str, CatalogPick)> = items
                        .into_iter()
                        .filter(|(_, name, _)| {
                            query.is_empty()
                                || name.to_ascii_lowercase().contains(&query)
                                || category.to_ascii_lowercase().contains(&query)
                        })
                        .collect();
                    if matching.is_empty() {
                        continue;
                    }
                    let default_open = cat_idx < 4 || !query.is_empty();
                    egui::CollapsingHeader::new(
                        RichText::new(category)
                            .font(theme::bold_font(12.5))
                            .color(colors::TEXT),
                    )
                    .id_salt(("catalog_cat", category))
                    .default_open(default_open)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for (glyph, name, pick) in matching {
                            let row = ui.add_sized(
                                [ui.available_width(), 26.0],
                                egui::Button::new(
                                    RichText::new(format!("  {glyph}   {name}"))
                                        .size(12.5)
                                        .color(colors::TEXT),
                                )
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::NONE)
                                .corner_radius(CornerRadius::same(theme::RADIUS)),
                            );
                            if row.hovered() {
                                ui.painter().rect_filled(
                                    row.rect,
                                    CornerRadius::same(theme::RADIUS),
                                    colors::INTERACTIVE,
                                );
                                ui.painter().text(
                                    egui::pos2(row.rect.left() + 8.0, row.rect.center().y),
                                    Align2::LEFT_CENTER,
                                    format!("{glyph}   {name}"),
                                    FontId::proportional(12.5),
                                    colors::TEXT,
                                );
                            }
                            if row.clicked() {
                                picked = Some(pick);
                            }
                        }
                    });
                }

                // Installed .sdPlugin actions
                if !self.plugin_panel.plugins.is_empty() {
                    let plugins_snapshot = self.plugin_panel.plugins.clone();
                    for plugin in &plugins_snapshot {
                        let matching_actions: Vec<_> = plugin
                            .actions
                            .iter()
                            .filter(|act| {
                                query.is_empty()
                                    || act.name.to_ascii_lowercase().contains(&query)
                                    || plugin.name.to_ascii_lowercase().contains(&query)
                            })
                            .collect();
                        if matching_actions.is_empty() {
                            continue;
                        }
                        egui::CollapsingHeader::new(
                            RichText::new(&plugin.name)
                                .font(theme::bold_font(12.5))
                                .color(colors::TEXT),
                        )
                        .id_salt(("catalog_plugin", &plugin.id))
                        .default_open(!query.is_empty())
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            for act in matching_actions {
                                let row = ui.add_sized(
                                    [ui.available_width(), 26.0],
                                    egui::Button::new(
                                        RichText::new(format!("  🧩   {}", act.name))
                                            .size(12.5)
                                            .color(colors::TEXT),
                                    )
                                    .fill(Color32::TRANSPARENT)
                                    .stroke(Stroke::NONE)
                                    .corner_radius(CornerRadius::same(theme::RADIUS)),
                                );
                                if row.clicked() {
                                    picked = Some(CatalogPick::PluginAction {
                                        action_uuid: act.uuid.clone(),
                                        title: act.name.clone(),
                                    });
                                }
                            }
                        });
                    }
                }
            });

        if let Some(pick) = picked {
            let Some(key_index) = selected_key else {
                self.notice = "Select a key on the deck grid first to assign an action.".into();
                return;
            };
            match pick {
                CatalogPick::CreateFolder => {
                    self.add_deck_folder(None);
                }
                CatalogPick::PlaySound => {
                    if let Some(sound_idx) =
                        self.inspector_sound.or_else(|| first_sound_id.map(|_| 0))
                    {
                        self.bind_sound_to_key(key_index, Some(sound_idx));
                    } else {
                        self.notice =
                            "Add a sound to your library first, then assign Play Sound.".into();
                    }
                }
                CatalogPick::Action(action) => {
                    self.set_key_action(key_index, action);
                }
                CatalogPick::PluginAction { action_uuid, title } => {
                    self.set_key_action(
                        key_index,
                        DeckAction::PluginAction {
                            uuid: action_uuid,
                            name: title.clone(),
                            settings: serde_json::json!({}),
                        },
                    );
                    self.set_key_label(key_index, &title);
                }
            }
        }
    }

    fn ui_key_inspector(&mut self, ui: &mut egui::Ui) {
        let Some(key_index) = self.selected_key else {
            ui.centered_and_justified(|ui| {
                secondary_text(
                    ui,
                    "Select a key on the deck grid to edit its title, icon, and action — or pick an action from the sidebar on the right.",
                );
            });
            return;
        };

        let scope = self.inspector_scope();
        if self.inspector_synced.as_ref() != Some(&(scope, key_index)) {
            self.sync_inspector_drafts(key_index);
        }
        let physical = !self.is_virtual_deck_selected();
        let active_page = self.current_page_index();
        let pages = self.page_names();
        let sounds: Vec<(usize, String)> = self
            .list
            .sounds
            .iter()
            .enumerate()
            .map(|(index, sound)| (index, sound.title.clone()))
            .collect();
        let current_key = self.selected_key_for_page(key_index);

        // Top header bar (Stream Deck Property Inspector style)
        let header_title = match &current_key {
            Some(binding) => format_action_inspector_header(&binding.action),
            None => format!("Key {} · Unassigned", key_index + 1),
        };
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(&header_title)
                    .font(theme::bold_font(13.0))
                    .color(colors::TEXT),
            );
            ui.label(
                RichText::new(format!("· Key {}", key_index + 1))
                    .small()
                    .color(colors::TEXT_SECONDARY),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if current_key.is_some()
                    && theme::button(ui, "Clear Key", ButtonKind::Destructive, true).clicked()
                {
                    let _ = self.clear_key(key_index);
                }
                if physical
                    && theme::button(ui, "Save & Upload", ButtonKind::Primary, true).clicked()
                {
                    self.save_and_upload_selected_key();
                }
            });
        });
        ui.add_space(6.0);
        ui.painter().hline(
            ui.available_rect_before_wrap().x_range(),
            ui.cursor().top(),
            Stroke::new(1.0, colors::HAIRLINE),
        );
        ui.add_space(10.0);

        if current_key.is_none() {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                secondary_text(
                    ui,
                    "This key is unassigned. Pick an action from the Actions sidebar on the right, or bind a sound:",
                );
                if let Some(sound_index) =
                    sound_dropdown(ui, &sounds, self.inspector_sound, "inspector_sound")
                {
                    self.bind_sound_to_key(key_index, Some(sound_index));
                }
                if theme::button(ui, "Bind Selected Sound", ButtonKind::Secondary, true).clicked() {
                    let _ = self.bind_selected_sound_to_key(key_index);
                }
            });
            return;
        }

        let binding = current_key.unwrap();
        let action_for_run = binding.action.clone();
        let current_icon = binding.visual.icon_path.clone();
        let preview_color = parse_hex_color(&self.inspector_color).unwrap_or_else(|| {
            parse_hex_color(default_sound_color_hex(key_index)).unwrap_or(colors::INTERACTIVE)
        });
        let run_label = match &action_for_run {
            DeckAction::PlaySound { .. } => "▶  Play Sound",
            DeckAction::OpenFolder { .. } | DeckAction::SwitchPage { .. } => "📁  Open Folder",
            DeckAction::NavigateBack => "↩  Go Back",
            _ => "▶  Run Action",
        };
        let mut trigger_run = false;

        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 20.0;

            // Left column: Key Preview tile + Icon buttons + Run Action / Play Sound button
            ui.vertical(|ui| {
                ui.set_width(124.0);
                let preview_size = Vec2::splat(88.0);
                let (rect, _) = ui.allocate_exact_size(preview_size, Sense::hover());
                let icon_tex = current_icon
                    .as_deref()
                    .and_then(|path| self.key_icon_texture(ui.ctx(), path));
                {
                    let painter = ui.painter();
                    painter.rect_filled(rect, CornerRadius::same(10), preview_color);
                    painter.rect_stroke(
                        rect,
                        CornerRadius::same(10),
                        Stroke::new(1.5, colors::HAIRLINE),
                        StrokeKind::Inside,
                    );
                    if let Some(tex) = icon_tex {
                        let inner = rect.shrink(4.0);
                        painter.with_clip_rect(inner).image(
                            tex.id(),
                            inner,
                            Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                        if !self.inspector_label.is_empty() {
                            let strip = Rect::from_min_max(
                                egui::pos2(rect.left(), rect.bottom() - 22.0),
                                rect.max,
                            );
                            painter.rect_filled(
                                strip,
                                CornerRadius::same(8),
                                Color32::from_black_alpha(180),
                            );
                            painter.text(
                                strip.center(),
                                Align2::CENTER_CENTER,
                                truncate_label(&self.inspector_label, 11),
                                FontId::proportional(11.0),
                                Color32::WHITE,
                            );
                        }
                    } else if !self.inspector_label.is_empty() {
                        let lines = wrap_label(&self.inspector_label, 10);
                        let line_h = 14.0;
                        let start_y =
                            rect.center().y - (lines.len() as f32 * line_h) / 2.0 + line_h / 2.0;
                        let fg = contrast_text(preview_color);
                        for (i, line) in lines.iter().enumerate() {
                            painter.text(
                                egui::pos2(rect.center().x, start_y + i as f32 * line_h),
                                Align2::CENTER_CENTER,
                                line,
                                FontId::proportional(12.0),
                                fg,
                            );
                        }
                    } else {
                        painter.text(
                            rect.center(),
                            Align2::CENTER_CENTER,
                            format!("{}", key_index + 1),
                            FontId::proportional(16.0),
                            colors::TEXT_SECONDARY,
                        );
                    }
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    if theme::button(ui, "Icon…", ButtonKind::Secondary, true).clicked() {
                        self.choose_key_icon_dialog(key_index);
                    }
                    if current_icon.is_some()
                        && theme::button(ui, "×", ButtonKind::Ghost, true)
                            .on_hover_text("Clear icon")
                            .clicked()
                    {
                        self.set_key_icon(key_index, None);
                    }
                });
                ui.add_space(8.0);
                if theme::button(ui, run_label, ButtonKind::Primary, true).clicked() {
                    trigger_run = true;
                }
            });

            // Right column: Scrollable Property Inspector form
            ScrollArea::vertical()
                .id_salt("key_inspector_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let field_width = (ui.available_width() - 120.0).clamp(180.0, 460.0);

                    egui::Grid::new("property_inspector_grid")
                        .num_columns(2)
                        .spacing([14.0, 8.0])
                        .show(ui, |ui| {
                            field_label(ui, "Title");
                            if theme::text_input(
                                ui,
                                &mut self.inspector_label,
                                "Key title",
                                field_width,
                            )
                            .changed()
                            {
                                let label = self.inspector_label.clone();
                                self.set_key_label(key_index, &label);
                            }
                            ui.end_row();

                            field_label(ui, "Background");
                            let mut color_changed = false;
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                                let (swatch_rect, _) =
                                    ui.allocate_exact_size(Vec2::new(22.0, 22.0), Sense::hover());
                                ui.painter().rect_filled(
                                    swatch_rect,
                                    CornerRadius::same(4),
                                    preview_color,
                                );
                                ui.painter().rect_stroke(
                                    swatch_rect,
                                    CornerRadius::same(4),
                                    Stroke::new(1.0, colors::HAIRLINE),
                                    StrokeKind::Inside,
                                );
                                if theme::text_input(
                                    ui,
                                    &mut self.inspector_color,
                                    "000000",
                                    76.0,
                                )
                                .changed()
                                {
                                    color_changed = true;
                                }
                                for hex in KEY_COLOR_PRESETS {
                                    let c = parse_hex_color(hex).unwrap_or(colors::INTERACTIVE);
                                    let (r, resp) = ui.allocate_exact_size(
                                        Vec2::new(18.0, 18.0),
                                        Sense::click(),
                                    );
                                    ui.painter().rect_filled(r, CornerRadius::same(3), c);
                                    let sel = normalize_hex(&self.inspector_color).as_deref()
                                        == Some(hex);
                                    ui.painter().rect_stroke(
                                        r,
                                        CornerRadius::same(3),
                                        Stroke::new(
                                            if sel { 1.5 } else { 1.0 },
                                            if sel { colors::TEXT } else { colors::HAIRLINE },
                                        ),
                                        StrokeKind::Inside,
                                    );
                                    if resp.clicked() {
                                        self.inspector_color = hex.to_string();
                                        color_changed = true;
                                    }
                                }
                            });
                            if color_changed {
                                let color = self.inspector_color.clone();
                                self.set_key_color(key_index, &color);
                            }
                            ui.end_row();

                            if let DeckAction::PlaySound { sound_id, .. } = &action_for_run {
                                field_label(ui, "Sound");
                                let selected_sound =
                                    self.sound_ids.iter().position(|id| id == sound_id);
                                if let Some(sound_index) = sound_dropdown(
                                    ui,
                                    &sounds,
                                    selected_sound,
                                    "inspector_sound",
                                ) {
                                    self.bind_sound_to_key(key_index, Some(sound_index));
                                    self.inspector_sound = Some(sound_index);
                                }
                                ui.end_row();
                            }

                            field_label(ui, "Action");
                            if let Some(new_action) = action_dropdown(
                                ui,
                                active_page,
                                Some(&action_for_run),
                                &pages,
                            ) {
                                self.set_key_action(key_index, new_action);
                            }
                            ui.end_row();
                        });

                    if let Some(action) = self.selected_key_for_page(key_index).map(|k| k.action) {
                        ui.add_space(8.0);
                        self.ui_action_inline_editor(ui, key_index, action, field_width);
                    }
                });
        });

        if trigger_run {
            let folder_target = match &action_for_run {
                DeckAction::SwitchPage { page_index } => Some(*page_index),
                DeckAction::OpenFolder { folder_id } => self.page_index_for_folder(*folder_id),
                _ => None,
            };
            if let Some(target) = folder_target {
                self.select_deck_page(target);
            } else {
                self.press_selected_deck_key(key_index);
            }
        }
    }

    fn ui_action_inline_editor(
        &mut self,
        ui: &mut egui::Ui,
        key_index: usize,
        action: DeckAction,
        field_width: f32,
    ) {
        match action {
            DeckAction::SendHotkey { mut chord } => {
                field_label(ui, "Hotkey chord (e.g. Ctrl+Shift+M)");
                ui.add_space(4.0);
                if theme::text_input(ui, &mut chord, "Ctrl+Shift+M", field_width).changed() {
                    self.set_key_action(key_index, DeckAction::SendHotkey { chord });
                }
            }
            DeckAction::OpenUrl { mut url } => {
                field_label(ui, "Website URL");
                ui.add_space(4.0);
                if theme::text_input(ui, &mut url, "https://...", field_width).changed() {
                    self.set_key_action(key_index, DeckAction::OpenUrl { url });
                }
            }
            DeckAction::RunCommand { mut program, args } => {
                field_label(ui, "App or command path");
                ui.add_space(4.0);
                if theme::text_input(
                    ui,
                    &mut program,
                    "notepad.exe or /usr/bin/app",
                    field_width,
                )
                .changed()
                {
                    self.set_key_action(key_index, DeckAction::RunCommand { program, args });
                }
            }
            DeckAction::TypeText {
                mut text,
                mut press_enter,
            } => {
                field_label(ui, "Text to type");
                ui.add_space(4.0);
                let text_changed =
                    theme::text_input(ui, &mut text, "Hello world", field_width).changed();
                ui.add_space(4.0);
                let enter_changed =
                    theme::checkbox(ui, &mut press_enter, "Press Enter after typing").changed();
                if text_changed || enter_changed {
                    self.set_key_action(key_index, DeckAction::TypeText { text, press_enter });
                }
            }
            DeckAction::Delay { millis } => {
                field_label(ui, "Delay (milliseconds)");
                ui.add_space(4.0);
                let mut draft = millis.to_string();
                if theme::text_input(ui, &mut draft, "500", 100.0).changed()
                    && let Ok(parsed) = draft.trim().parse::<u64>()
                {
                    self.set_key_action(key_index, DeckAction::Delay { millis: parsed });
                }
            }
            DeckAction::SetBrightness { percent } => {
                field_label(ui, "Hardware LCD brightness");
                ui.add_space(4.0);
                let mut value = f32::from(percent.min(100));
                ui.horizontal(|ui| {
                    if theme::slider(ui, &mut value, 0.0..=100.0, (field_width - 48.0).max(80.0))
                        .changed()
                    {
                        self.set_key_action(
                            key_index,
                            DeckAction::SetBrightness {
                                percent: value.round() as u8,
                            },
                        );
                    }
                    ui.label(
                        RichText::new(format!("{}%", value.round() as u8))
                            .monospace()
                            .small()
                            .color(colors::TEXT_SECONDARY),
                    );
                });
            }
            DeckAction::SleepDeck => {
                secondary_text(
                    ui,
                    "Blanks hardware LCDs until the next physical key press.",
                );
            }
            DeckAction::Obs(obs) => {
                self.ui_obs_action_editor(ui, key_index, obs, field_width);
            }
            DeckAction::MultiAction { actions } => {
                self.ui_multi_action_steps_editor(
                    ui,
                    key_index,
                    0,
                    "Sequence steps",
                    &actions,
                    field_width,
                );
            }
            DeckAction::RandomAction { actions } => {
                self.ui_multi_action_steps_editor(
                    ui,
                    key_index,
                    0,
                    "Random pool (picks 1)",
                    &actions,
                    field_width,
                );
            }
            DeckAction::MultiActionSwitch { state_a, state_b } => {
                self.ui_multi_action_steps_editor(
                    ui,
                    key_index,
                    0,
                    "State A steps",
                    &state_a,
                    field_width,
                );
                ui.add_space(8.0);
                self.ui_multi_action_steps_editor(
                    ui,
                    key_index,
                    1,
                    "State B steps",
                    &state_b,
                    field_width,
                );
            }
            DeckAction::PluginAction { uuid, name, .. } => {
                self.ui_plugin_action_editor(ui, key_index, &uuid, &name, field_width);
            }
            _ => {}
        }
    }

    fn ui_obs_action_editor(
        &mut self,
        ui: &mut egui::Ui,
        key_index: usize,
        obs: ObsAction,
        field_width: f32,
    ) {
        field_label(ui, "OBS Studio action");
        ui.add_space(4.0);
        let obs_label = match &obs {
            ObsAction::SwitchScene { .. } => "Switch Scene",
            ObsAction::ToggleSource { .. } => "Toggle Source",
            ObsAction::ToggleMute { .. } => "Toggle Mute",
            ObsAction::ToggleRecord => "Toggle Record",
            ObsAction::ToggleStream => "Toggle Stream",
        };
        let mut next_obs: Option<ObsAction> = None;
        egui::ComboBox::from_id_salt("obs_action_kind")
            .selected_text(obs_label)
            .width(field_width)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(matches!(obs, ObsAction::SwitchScene { .. }), "Switch Scene")
                    .clicked()
                {
                    next_obs = Some(ObsAction::SwitchScene {
                        scene: String::new(),
                    });
                }
                if ui
                    .selectable_label(
                        matches!(obs, ObsAction::ToggleSource { .. }),
                        "Toggle Source",
                    )
                    .clicked()
                {
                    next_obs = Some(ObsAction::ToggleSource {
                        scene: String::new(),
                        source: String::new(),
                    });
                }
                if ui
                    .selectable_label(matches!(obs, ObsAction::ToggleMute { .. }), "Toggle Mute")
                    .clicked()
                {
                    next_obs = Some(ObsAction::ToggleMute {
                        input: String::new(),
                    });
                }
                if ui
                    .selectable_label(matches!(obs, ObsAction::ToggleRecord), "Toggle Record")
                    .clicked()
                {
                    next_obs = Some(ObsAction::ToggleRecord);
                }
                if ui
                    .selectable_label(matches!(obs, ObsAction::ToggleStream), "Toggle Stream")
                    .clicked()
                {
                    next_obs = Some(ObsAction::ToggleStream);
                }
            });
        if let Some(updated) = next_obs {
            self.set_key_action(key_index, DeckAction::Obs(updated));
            return;
        }

        ui.add_space(6.0);
        match obs {
            ObsAction::SwitchScene { mut scene } => {
                field_label(ui, "Scene name");
                ui.add_space(4.0);
                if theme::text_input(ui, &mut scene, "Main Scene", field_width).changed() {
                    self.set_key_action(key_index, DeckAction::Obs(ObsAction::SwitchScene { scene }));
                }
            }
            ObsAction::ToggleSource {
                mut scene,
                mut source,
            } => {
                field_label(ui, "Scene name");
                ui.add_space(4.0);
                let s1 = theme::text_input(ui, &mut scene, "Main Scene", field_width).changed();
                ui.add_space(6.0);
                field_label(ui, "Source name");
                ui.add_space(4.0);
                let s2 = theme::text_input(ui, &mut source, "Webcam", field_width).changed();
                if s1 || s2 {
                    self.set_key_action(
                        key_index,
                        DeckAction::Obs(ObsAction::ToggleSource { scene, source }),
                    );
                }
            }
            ObsAction::ToggleMute { mut input } => {
                field_label(ui, "Audio input name");
                ui.add_space(4.0);
                if theme::text_input(ui, &mut input, "Mic/Aux", field_width).changed() {
                    self.set_key_action(key_index, DeckAction::Obs(ObsAction::ToggleMute { input }));
                }
            }
            ObsAction::ToggleRecord => {
                secondary_text(ui, "Starts or stops OBS recording via OBS WebSocket.");
            }
            ObsAction::ToggleStream => {
                secondary_text(ui, "Starts or stops OBS streaming via OBS WebSocket.");
            }
        }
    }

    fn ui_multi_action_steps_editor(
        &mut self,
        ui: &mut egui::Ui,
        key_index: usize,
        branch: usize,
        heading: &str,
        steps: &[DeckAction],
        field_width: f32,
    ) {
        field_label(ui, &format!("{heading} ({})", steps.len()));
        ui.add_space(4.0);

        let mut remove_idx: Option<usize> = None;
        let mut move_req: Option<(usize, isize)> = None;
        let mut update_req: Option<(usize, DeckAction)> = None;

        for (idx, step) in steps.iter().enumerate() {
            egui::Frame::new()
                .fill(colors::RAISED)
                .stroke(Stroke::new(1.0, colors::HAIRLINE))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(Margin::symmetric(6, 4))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
                        ui.label(
                            RichText::new(format!("{}.", idx + 1))
                                .small()
                                .color(colors::TEXT_SECONDARY),
                        );
                        ui.label(
                            RichText::new(truncate_label(&action_summary(step), 18))
                                .small()
                                .color(colors::TEXT),
                        );
                        if theme::button(ui, "↑", ButtonKind::Ghost, idx > 0).clicked() {
                            move_req = Some((idx, -1));
                        }
                        if theme::button(ui, "↓", ButtonKind::Ghost, idx + 1 < steps.len())
                            .clicked()
                        {
                            move_req = Some((idx, 1));
                        }
                        if theme::button(ui, "×", ButtonKind::Ghost, true).clicked() {
                            remove_idx = Some(idx);
                        }
                    });
                    match step {
                        DeckAction::Delay { millis } => {
                            let mut ms = millis.to_string();
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("ms:").small().color(colors::TEXT_SECONDARY));
                                if theme::text_input(ui, &mut ms, "500", 72.0).changed()
                                    && let Ok(parsed) = ms.trim().parse::<u64>()
                                {
                                    update_req = Some((idx, DeckAction::Delay { millis: parsed }));
                                }
                            });
                        }
                        DeckAction::SendHotkey { chord } => {
                            let mut draft = chord.clone();
                            if theme::text_input(
                                ui,
                                &mut draft,
                                "Ctrl+Shift+M",
                                (field_width - 24.0).max(80.0),
                            )
                            .changed()
                            {
                                update_req = Some((idx, DeckAction::SendHotkey { chord: draft }));
                            }
                        }
                        DeckAction::OpenUrl { url } => {
                            let mut draft = url.clone();
                            if theme::text_input(
                                ui,
                                &mut draft,
                                "https://...",
                                (field_width - 24.0).max(80.0),
                            )
                            .changed()
                            {
                                update_req = Some((idx, DeckAction::OpenUrl { url: draft }));
                            }
                        }
                        DeckAction::TypeText { text, press_enter } => {
                            let mut draft = text.clone();
                            if theme::text_input(
                                ui,
                                &mut draft,
                                "Text...",
                                (field_width - 24.0).max(80.0),
                            )
                            .changed()
                            {
                                update_req = Some((
                                    idx,
                                    DeckAction::TypeText {
                                        text: draft,
                                        press_enter: *press_enter,
                                    },
                                ));
                            }
                        }
                        DeckAction::Obs(ObsAction::SwitchScene { scene }) => {
                            let mut draft = scene.clone();
                            if theme::text_input(
                                ui,
                                &mut draft,
                                "OBS Scene",
                                (field_width - 24.0).max(80.0),
                            )
                            .changed()
                            {
                                update_req = Some((
                                    idx,
                                    DeckAction::Obs(ObsAction::SwitchScene { scene: draft }),
                                ));
                            }
                        }
                        _ => {}
                    }
                });
            ui.add_space(4.0);
        }

        let default_sound_id = self
            .selected_sound
            .and_then(|idx| self.sound_ids.get(idx).copied())
            .or_else(|| self.sound_ids.first().copied());
        let mut add_step: Option<DeckAction> = None;
        egui::ComboBox::from_id_salt(("multi_add_step", key_index, branch))
            .selected_text("+ Add Step…")
            .width(field_width)
            .show_ui(ui, |ui| {
                if let Some(sound_id) = default_sound_id
                    && ui.selectable_label(false, "Play Sound").clicked()
                {
                    add_step = Some(DeckAction::PlaySound {
                        sound_id,
                        routing: None,
                    });
                }
                if ui.selectable_label(false, "Delay (500 ms)").clicked() {
                    add_step = Some(DeckAction::Delay { millis: 500 });
                }
                if ui.selectable_label(false, "Send Hotkey").clicked() {
                    add_step = Some(DeckAction::SendHotkey {
                        chord: "Ctrl+Shift+M".into(),
                    });
                }
                if ui.selectable_label(false, "Open URL").clicked() {
                    add_step = Some(DeckAction::OpenUrl {
                        url: "https://".into(),
                    });
                }
                if ui.selectable_label(false, "Type Text").clicked() {
                    add_step = Some(DeckAction::TypeText {
                        text: String::new(),
                        press_enter: false,
                    });
                }
                if ui.selectable_label(false, "Stop All").clicked() {
                    add_step = Some(DeckAction::StopAll);
                }
                if ui.selectable_label(false, "Toggle Mic Mute").clicked() {
                    add_step = Some(DeckAction::ToggleMicMute);
                }
                if ui.selectable_label(false, "OBS: Switch Scene").clicked() {
                    add_step = Some(DeckAction::Obs(ObsAction::SwitchScene {
                        scene: String::new(),
                    }));
                }
            });

        if let Some(step) = add_step {
            self.multi_action_add_step(key_index, branch, step);
        } else if let Some(idx) = remove_idx {
            self.multi_action_remove_step(key_index, branch, idx);
        } else if let Some((idx, delta)) = move_req {
            self.multi_action_move_step(key_index, branch, idx, delta);
        } else if let Some((idx, step)) = update_req {
            self.multi_action_update_step(key_index, branch, idx, step);
        }
    }

    fn ui_plugin_action_editor(
        &mut self,
        ui: &mut egui::Ui,
        key_index: usize,
        uuid: &str,
        name: &str,
        field_width: f32,
    ) {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(name)
                    .font(theme::bold_font(12.5))
                    .color(colors::TEXT),
            );
            let (badge_text, badge_color) =
                match self.plugin_panel.plugin_for_action_uuid(uuid) {
                    Some(plugin) => status_badge(plugin),
                    None => ("Not Installed", colors::TEXT_SECONDARY),
                };
            ui.label(RichText::new(badge_text).small().color(badge_color));
        });
        ui.label(
            RichText::new(uuid)
                .monospace()
                .small()
                .color(colors::TEXT_SECONDARY),
        );
        ui.add_space(6.0);

        field_label(ui, "Action Settings (JSON)");
        ui.add_space(4.0);
        let edit_resp = egui::Frame::new()
            .fill(colors::INTERACTIVE)
            .stroke(Stroke::new(
                1.0,
                if self.inspector_plugin_settings_error.is_some() {
                    colors::ERROR
                } else {
                    colors::HAIRLINE
                },
            ))
            .corner_radius(CornerRadius::same(theme::RADIUS))
            .inner_margin(Margin::symmetric(6, 4))
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut self.inspector_plugin_settings)
                        .code_editor()
                        .desired_rows(4)
                        .desired_width(field_width - 14.0)
                        .frame(egui::Frame::NONE),
                )
            })
            .inner;
        if edit_resp.changed() {
            let raw = self.inspector_plugin_settings.clone();
            let _ = self.set_plugin_action_settings_json(key_index, &raw);
        }
        ui.add_space(4.0);
        if let Some(err) = &self.inspector_plugin_settings_error {
            ui.label(
                RichText::new(format!("Invalid JSON: {err}"))
                    .small()
                    .color(colors::ERROR),
            );
        } else {
            ui.label(RichText::new("Valid JSON").small().color(colors::CONNECTED));
        }

        ui.add_space(8.0);
        if theme::button(
            ui,
            "Test Trigger",
            ButtonKind::Secondary,
            self.ipc.is_connected(),
        )
        .on_hover_text(if self.ipc.is_connected() {
            "Send TriggerPluginAction to deckpad-daemon"
        } else {
            "Start the DeckPad engine to test plugin triggers"
        })
        .clicked()
        {
            self.test_trigger_plugin_action(key_index);
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum DialUiEvent {
    Select,
    Ccw,
    Press,
    Cw,
    TouchTap,
}

fn sound_dropdown(
    ui: &mut egui::Ui,
    sounds: &[(usize, String)],
    selected: Option<usize>,
    id_salt: &str,
) -> Option<usize> {
    let selected_text = selected
        .and_then(|index| sounds.iter().find(|(idx, _)| *idx == index))
        .map(|(_, title)| title.clone())
        .unwrap_or_else(|| "Select sound".into());
    let width = (ui.available_width() - 2.0).max(120.0);
    let mut chosen = None;
    egui::ComboBox::from_id_salt(id_salt)
        .selected_text(selected_text)
        .width(width)
        .show_ui(ui, |ui| {
            for (index, title) in sounds {
                if ui
                    .selectable_label(selected == Some(*index), title)
                    .clicked()
                {
                    chosen = Some(*index);
                }
            }
        });
    chosen
}

fn action_dropdown(
    ui: &mut egui::Ui,
    active_page: usize,
    current: Option<&DeckAction>,
    pages: &[String],
) -> Option<DeckAction> {
    action_dropdown_with_id(ui, "inspector_action", active_page, current, pages)
}

fn action_dropdown_with_id(
    ui: &mut egui::Ui,
    id_salt: &str,
    active_page: usize,
    current: Option<&DeckAction>,
    pages: &[String],
) -> Option<DeckAction> {
    let selected_text = current
        .map(action_summary)
        .unwrap_or_else(|| "Select action".into());
    let width = (ui.available_width() - 2.0).max(120.0);
    let mut presets: Vec<(String, DeckAction)> = vec![
        ("Stop All".into(), DeckAction::StopAll),
        ("Toggle Pause".into(), DeckAction::TogglePause),
        ("Toggle Mic Mute".into(), DeckAction::ToggleMicMute),
        (
            "Route: Mic + Speakers".into(),
            DeckAction::SetRouting(RoutingTarget::MicAndSpeakers),
        ),
        (
            "Route: Mic Only".into(),
            DeckAction::SetRouting(RoutingTarget::MicOnly),
        ),
        (
            "Route: Speakers Only".into(),
            DeckAction::SetRouting(RoutingTarget::SpeakersOnly),
        ),
        (
            "Volume -3 dB".into(),
            DeckAction::AdjustVolume { delta_db: -3.0 },
        ),
        (
            "Volume +3 dB".into(),
            DeckAction::AdjustVolume { delta_db: 3.0 },
        ),
        (
            "System: Hotkey / Macro".into(),
            DeckAction::SendHotkey {
                chord: "Ctrl+Shift+M".into(),
            },
        ),
        (
            "System: Open Website".into(),
            DeckAction::OpenUrl {
                url: "https://github.com/seblov/deckpad".into(),
            },
        ),
        (
            "System: Open App / Command".into(),
            DeckAction::RunCommand {
                program: String::new(),
                args: Vec::new(),
            },
        ),
        (
            "System: Type Text".into(),
            DeckAction::TypeText {
                text: String::new(),
                press_enter: false,
            },
        ),
        ("System: Delay".into(), DeckAction::Delay { millis: 500 }),
        (
            "Media: Play / Pause".into(),
            DeckAction::MediaControl(MediaKey::PlayPause),
        ),
        (
            "Media: Next Track".into(),
            DeckAction::MediaControl(MediaKey::NextTrack),
        ),
        (
            "Media: Previous Track".into(),
            DeckAction::MediaControl(MediaKey::PrevTrack),
        ),
        (
            "Media: Volume Up".into(),
            DeckAction::MediaControl(MediaKey::VolumeUp),
        ),
        (
            "Media: Volume Down".into(),
            DeckAction::MediaControl(MediaKey::VolumeDown),
        ),
        (
            "Media: Mute".into(),
            DeckAction::MediaControl(MediaKey::Mute),
        ),
        (
            "Hardware: Set Brightness".into(),
            DeckAction::SetBrightness { percent: 80 },
        ),
        ("Hardware: Sleep Deck".into(), DeckAction::SleepDeck),
        (
            "OBS: Switch Scene".into(),
            DeckAction::Obs(ObsAction::SwitchScene {
                scene: String::new(),
            }),
        ),
        (
            "OBS: Toggle Source".into(),
            DeckAction::Obs(ObsAction::ToggleSource {
                scene: String::new(),
                source: String::new(),
            }),
        ),
        (
            "OBS: Toggle Mute".into(),
            DeckAction::Obs(ObsAction::ToggleMute {
                input: String::new(),
            }),
        ),
        (
            "OBS: Toggle Record".into(),
            DeckAction::Obs(ObsAction::ToggleRecord),
        ),
        (
            "OBS: Toggle Stream".into(),
            DeckAction::Obs(ObsAction::ToggleStream),
        ),
        (
            "Multi-Action (Sequence)".into(),
            DeckAction::MultiAction {
                actions: Vec::new(),
            },
        ),
        (
            "Multi-Action Switch (A / B)".into(),
            DeckAction::MultiActionSwitch {
                state_a: Vec::new(),
                state_b: Vec::new(),
            },
        ),
        (
            "Random Action".into(),
            DeckAction::RandomAction {
                actions: Vec::new(),
            },
        ),
        ("Back".into(), DeckAction::NavigateBack),
        (
            "Next Page".into(),
            DeckAction::SwitchPage {
                page_index: active_page + 1,
            },
        ),
    ];
    for (page_index, name) in pages.iter().enumerate() {
        presets.push((
            format!("Switch Page / Folder: Page {} · {name}", page_index + 1),
            DeckAction::SwitchPage { page_index },
        ));
    }
    let mut chosen = None;
    egui::ComboBox::from_id_salt(id_salt)
        .selected_text(selected_text)
        .width(width)
        .show_ui(ui, |ui| {
            for (label, preset) in &presets {
                if ui
                    .selectable_label(current == Some(preset), label)
                    .clicked()
                {
                    chosen = Some(preset.clone());
                }
            }
        });
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::DeckPadApp;
    use crate::theme;
    use deckpad_core::deck::DeckDeviceKind;
    use eframe::egui::{Event, Modifiers, PointerButton, RawInput};

    fn render(ctx: &egui::Context, input: RawInput, app: &mut DeckPadApp) {
        let mut output = ctx.run_ui(input, |ui| app.ui_deck_grid(ui));
        output.textures_delta.clear();
    }

    fn xl_app() -> DeckPadApp {
        let mut app = DeckPadApp::new_headless();
        app.apply_physical_decks(
            vec![PhysicalDeckInfo {
                id: "deck-xl".into(),
                name: "Stream Deck XL".into(),
                kind: DeckDeviceKind::ElgatoXl,
                serial: Some("XL123".into()),
                rows: 4,
                cols: 8,
                brightness: 100,
                active_page: 0,
            }],
            false,
        );
        app.select_physical_deck(Some("deck-xl"));
        assert_eq!(app.selected_deck_grid(), (4, 8));
        app
    }

    #[test]
    fn xl_deck_grid_allocates_clickable_keys_below_header() {
        let mut app = xl_app();
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(1200.0, 800.0));
        let input = RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        render(&ctx, input.clone(), &mut app);
        render(&ctx, input.clone(), &mut app);

        let rects: Vec<Rect> = ctx
            .interactive_rects_last_pass()
            .into_iter()
            .filter(|rect| rect.width() >= 44.0 && rect.height() >= 44.0)
            .collect();
        assert_eq!(
            rects.len(),
            32,
            "expected 32 clickable key tiles, got {}: {rects:?}",
            rects.len()
        );
        for rect in &rects {
            assert!(rect.top() > 30.0, "key tile overlaps header: {rect:?}");
        }
        let mut xs: Vec<i32> = rects.iter().map(|r| r.center().x.round() as i32).collect();
        xs.sort_unstable();
        xs.dedup();
        assert_eq!(xs.len(), 8, "expected 8 key columns");
        let mut ys: Vec<i32> = rects.iter().map(|r| r.center().y.round() as i32).collect();
        ys.sort_unstable();
        ys.dedup();
        assert_eq!(ys.len(), 4, "expected 4 key rows");

        let mut ordered = rects.clone();
        ordered.sort_by(|a, b| {
            a.top()
                .total_cmp(&b.top())
                .then_with(|| a.left().total_cmp(&b.left()))
        });
        let pos = ordered[0].center();
        let press = RawInput {
            screen_rect: Some(screen),
            events: vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Modifiers::default(),
                },
            ],
            ..Default::default()
        };
        render(&ctx, press, &mut app);
        let release = RawInput {
            screen_rect: Some(screen),
            events: vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: false,
                    modifiers: Modifiers::default(),
                },
            ],
            ..Default::default()
        };
        render(&ctx, release, &mut app);
        assert_eq!(app.selected_key, Some(0), "clicking the first key selects it");
    }

    #[test]
    fn plus_deck_renders_8_keys_and_4_touchstrip_segments() {
        let mut app = DeckPadApp::new_headless();
        app.set_deck_model(DeckModel::Plus);
        assert_eq!(app.selected_deck_grid(), (2, 4));
        assert!(app.selected_deck_has_dials());

        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, Vec2::new(1000.0, 800.0));
        let input = RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        render(&ctx, input.clone(), &mut app);
        render(&ctx, input, &mut app);

        let key_rects: Vec<Rect> = ctx
            .interactive_rects_last_pass()
            .into_iter()
            .filter(|rect| rect.width() >= 44.0 && rect.height() >= 44.0)
            .collect();
        assert_eq!(key_rects.len(), 8, "Stream Deck+ has 8 keys (2x4)");

        // Touchstrip segments are 38px tall and >= 80px wide
        let touch_segments: Vec<Rect> = ctx
            .interactive_rects_last_pass()
            .into_iter()
            .filter(|rect| rect.width() >= 80.0 && (rect.height() - 38.0).abs() < 1.0)
            .collect();
        assert_eq!(
            touch_segments.len(),
            4,
            "Stream Deck+ renders 4 touchstrip segments"
        );
    }
}
