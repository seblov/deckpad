//! Stream Deck tab: physical deck selector, Elgato conflict notice, key grid, inspector.

use super::{field_label, secondary_text, section_heading};
use crate::app::{
    DeckModel, DeckPadApp, KEY_COLOR_PRESETS, VIRTUAL_DECK_ID, action_summary,
    default_sound_color_hex, hex_string, key_color, lighten, normalize_hex, parse_hex_color,
    truncate_label, wrap_label,
};
use crate::theme::{self, ButtonKind, colors};
use deckpad_core::deck::{DeckAction, MediaKey};
use deckpad_core::ipc::PhysicalDeckInfo;
use deckpad_core::sound::RoutingTarget;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontId, Margin, Rect, RichText, ScrollArea, Sense, Stroke,
    StrokeKind, Vec2,
};
use std::time::Instant;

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

        let inspector = egui::Panel::right("key_inspector")
            .exact_size(theme::INSPECTOR_WIDTH)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(colors::PAGE)
                    .inner_margin(Margin::symmetric(16, 12)),
            )
            .show(ui, |ui| self.ui_key_inspector(ui));
        ui.painter().vline(
            inspector.response.rect.left() + 0.5,
            inspector.response.rect.y_range(),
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
                .width(420.0)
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
            if theme::button(ui, "Import Elgato Profile", ButtonKind::Secondary, true).clicked() {
                self.import_elgato_profile_dialog();
            }
            if theme::button(ui, "Export .sdProfile", ButtonKind::Ghost, true).clicked() {
                self.export_elgato_profile_dialog();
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
        let is_virtual = self.is_virtual_deck_selected();
        let (rows, cols) = self.selected_deck_grid();
        let (rows, cols) = (usize::from(rows), usize::from(cols));
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
            section_heading(ui, "Deck keys");
            ui.label(
                RichText::new(format!("{rows}×{cols} · {} keys", rows * cols))
                    .small()
                    .color(colors::TEXT_SECONDARY),
            );
            if is_virtual {
                ui.add_space(8.0);
                let pages = self.page_names();
                let active_page = self.current_page_index();
                for (index, name) in pages.iter().enumerate() {
                    if theme::choice_button(ui, name, active_page == index).clicked()
                        && active_page != index
                    {
                        self.select_deck_page(index);
                    }
                }
            }
        });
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
        let grid_id = self
            .selected_physical_deck
            .clone()
            .unwrap_or_else(|| "virtual".into());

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
                                let virtual_key = if is_virtual {
                                    self.deck.resolve_key(VIRTUAL_DECK_ID, key_index).cloned()
                                } else {
                                    None
                                };
                                let physical_binding = if is_virtual {
                                    None
                                } else {
                                    self.physical_key_binding(key_index).cloned()
                                };

                                let label = if let Some(binding) = &physical_binding {
                                    if !binding.label.trim().is_empty() {
                                        binding.label.clone()
                                    } else if let Some(sound) = binding
                                        .sound_index
                                        .and_then(|index| self.list.sounds.get(index))
                                    {
                                        sound.title.clone()
                                    } else {
                                        String::new()
                                    }
                                } else {
                                    virtual_key
                                        .as_ref()
                                        .map(|key| key.visual.label.clone())
                                        .unwrap_or_default()
                                };

                                let base_color = if let Some(binding) = &physical_binding {
                                    parse_hex_color(&binding.color_hex)
                                        .unwrap_or_else(|| {
                                            parse_hex_color(default_sound_color_hex(
                                                binding
                                                    .sound_index
                                                    .unwrap_or(key_index),
                                            ))
                                            .unwrap_or(colors::INTERACTIVE)
                                        })
                                } else if let Some(key) = &virtual_key {
                                    key_color(key)
                                } else {
                                    colors::INTERACTIVE
                                };
                                let unbound = if is_virtual {
                                    virtual_key.is_none()
                                } else {
                                    physical_binding.is_none()
                                };
                                let selected = self.selected_key == Some(key_index);
                                let flashing = self.key_is_flashing(key_index, now);
                                let playing = virtual_key
                                    .as_ref()
                                    .is_some_and(|binding| self.key_is_playing(binding, now));
                                let progress = if playing {
                                    virtual_key
                                        .as_ref()
                                        .map(|binding| self.playback_progress(binding, now))
                                        .unwrap_or(0.0)
                                } else {
                                    0.0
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
                                let painter = ui.painter();
                                painter.rect_filled(rect, CornerRadius::same(theme::RADIUS), fill);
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

                                if label.is_empty() {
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
                                }

                                let tooltip = if is_virtual {
                                    match &virtual_key {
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
                                    }
                                } else if let Some(binding) = &physical_binding {
                                    let sound_name = binding
                                        .sound_index
                                        .and_then(|index| self.list.sounds.get(index))
                                        .map(|sound| sound.title.as_str())
                                        .unwrap_or("no sound");
                                    format!(
                                        "Key {}: {} ({})",
                                        key_index + 1,
                                        if binding.label.trim().is_empty() {
                                            "Unnamed"
                                        } else {
                                            binding.label.as_str()
                                        },
                                        sound_name
                                    )
                                } else {
                                    format!(
                                        "Key {}: no binding saved — select it and use Save & Upload to Deck",
                                        key_index + 1
                                    )
                                };
                                if response.on_hover_text(tooltip).clicked() {
                                    clicked = Some(key_index);
                                }
                            }
                            ui.end_row();
                        }
                    });
            });

        if let Some(key_index) = clicked {
            self.press_selected_deck_key(key_index);
        }
    }

    fn ui_key_inspector(&mut self, ui: &mut egui::Ui) {
        ScrollArea::vertical()
            .id_salt("key_inspector_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                section_heading(ui, "Key inspector");
                ui.add_space(8.0);
                let Some(key_index) = self.selected_key else {
                    secondary_text(
                        ui,
                        "Select a key on the deck grid to edit its label, color, and sound binding.",
                    );
                    return;
                };

                let scope = self.inspector_scope();
                if self.inspector_synced.as_ref() != Some(&(scope, key_index)) {
                    self.sync_inspector_drafts(key_index);
                }
                let physical = !self.is_virtual_deck_selected();
                let sounds: Vec<(usize, String)> = self
                    .list
                    .sounds
                    .iter()
                    .enumerate()
                    .map(|(index, sound)| (index, sound.title.clone()))
                    .collect();

                ui.label(
                    RichText::new(format!("Key {}", key_index + 1))
                        .font(theme::bold_font(13.0))
                        .color(colors::TEXT),
                );
                if physical && !self.ipc.is_connected() {
                    ui.add_space(4.0);
                    secondary_text(
                        ui,
                        "Start the DeckPad engine to upload keys to the hardware deck.",
                    );
                }
                ui.add_space(12.0);

                if !physical && self.selected_key_for_page(key_index).is_none() {
                    secondary_text(
                        ui,
                        "This key is unbound. Choose a sound or action to bind it.",
                    );
                    ui.add_space(12.0);
                    field_label(ui, "Sound");
                    ui.add_space(4.0);
                    if let Some(sound_index) =
                        sound_dropdown(ui, &sounds, self.inspector_sound, "inspector_sound")
                    {
                        self.bind_sound_to_key(key_index, Some(sound_index));
                    }
                    ui.add_space(12.0);
                    field_label(ui, "Action");
                    ui.add_space(4.0);
                    if let Some(action) = action_dropdown(ui, key_index, None) {
                        self.set_key_action(key_index, action);
                    }
                    ui.add_space(12.0);
                    if theme::button(ui, "Bind Selected Sound", ButtonKind::Secondary, true)
                        .clicked()
                    {
                        let _ = self.bind_selected_sound_to_key(key_index);
                    }
                    return;
                }

                field_label(ui, "Label");
                ui.add_space(4.0);
                let label_width = (ui.available_width() - 2.0).max(100.0);
                let label_changed =
                    theme::text_input(ui, &mut self.inspector_label, "Key label", label_width)
                        .changed();
                if label_changed && !physical {
                    let label = self.inspector_label.clone();
                    self.set_key_label(key_index, &label);
                }
                ui.add_space(12.0);

                field_label(ui, "Color");
                ui.add_space(4.0);
                let preview = parse_hex_color(&self.inspector_color)
                    .unwrap_or_else(|| parse_hex_color(default_sound_color_hex(key_index)).unwrap_or(colors::INTERACTIVE));
                let mut color_changed = false;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let (swatch_rect, _) =
                        ui.allocate_exact_size(Vec2::new(24.0, 24.0), Sense::hover());
                    ui.painter()
                        .rect_filled(swatch_rect, CornerRadius::same(4), preview);
                    ui.painter().rect_stroke(
                        swatch_rect,
                        CornerRadius::same(4),
                        Stroke::new(1.0, colors::HAIRLINE),
                        StrokeKind::Inside,
                    );
                    if theme::text_input(ui, &mut self.inspector_color, "RRGGBB", 88.0).changed() {
                        color_changed = true;
                    }
                });
                ui.add_space(6.0);
                let mut palette_choice: Option<&'static str> = None;
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                    for hex in KEY_COLOR_PRESETS {
                        let color = parse_hex_color(hex).unwrap_or(colors::INTERACTIVE);
                        let (rect, response) =
                            ui.allocate_exact_size(Vec2::new(20.0, 20.0), Sense::click());
                        ui.painter()
                            .rect_filled(rect, CornerRadius::same(4), color);
                        let is_selected = normalize_hex(&self.inspector_color).as_deref()
                            == Some(hex);
                        ui.painter().rect_stroke(
                            rect,
                            CornerRadius::same(4),
                            Stroke::new(
                                if is_selected { 1.5 } else { 1.0 },
                                if is_selected {
                                    colors::TEXT
                                } else {
                                    colors::HAIRLINE
                                },
                            ),
                            StrokeKind::Inside,
                        );
                        if response.clicked() {
                            palette_choice = Some(hex);
                        }
                    }
                });
                if let Some(hex) = palette_choice {
                    self.inspector_color = hex.to_string();
                    color_changed = true;
                }
                if color_changed && !physical {
                    let color = self.inspector_color.clone();
                    self.set_key_color(key_index, &color);
                }
                ui.add_space(12.0);

                field_label(ui, "Sound binding");
                ui.add_space(4.0);
                let selected_sound = if physical {
                    self.inspector_sound
                } else {
                    match self.selected_key_for_page(key_index).map(|key| key.action) {
                        Some(DeckAction::PlaySound { sound_id, .. }) => {
                            self.sound_ids.iter().position(|id| *id == sound_id)
                        }
                        _ => None,
                    }
                };
                if let Some(sound_index) =
                    sound_dropdown(ui, &sounds, selected_sound, "inspector_sound")
                {
                    if physical {
                        self.inspector_sound = Some(sound_index);
                        if let Some(sound) = self.list.sounds.get(sound_index) {
                            if self.inspector_label.trim().is_empty() {
                                self.inspector_label = truncate_label(&sound.title, 14);
                            }
                            if normalize_hex(&self.inspector_color).is_none() {
                                self.inspector_color = sound
                                    .color
                                    .map(hex_string)
                                    .unwrap_or_else(|| default_sound_color_hex(sound_index).to_string());
                            }
                        }
                    } else {
                        self.bind_sound_to_key(key_index, Some(sound_index));
                        self.inspector_sound = Some(sound_index);
                    }
                }

                if physical {
                    ui.add_space(16.0);
                    if theme::button(ui, "Save & Upload to Deck", ButtonKind::Primary, true)
                        .clicked()
                    {
                        self.save_and_upload_selected_key();
                    }
                } else {
                    ui.add_space(12.0);
                    field_label(ui, "Action");
                    ui.add_space(4.0);
                    let current_action = self.selected_key_for_page(key_index).map(|key| key.action);
                    if let Some(action) = action_dropdown(ui, key_index, current_action.as_ref()) {
                        self.set_key_action(key_index, action);
                    }
                    if let Some(action) = self.selected_key_for_page(key_index).map(|key| key.action) {
                        ui.add_space(8.0);
                        let field_width = (ui.available_width() - 2.0).max(100.0);
                        match action {
                            DeckAction::SendHotkey { mut chord } => {
                                field_label(ui, "Hotkey chord (e.g. Ctrl+Shift+M)");
                                ui.add_space(4.0);
                                if theme::text_input(ui, &mut chord, "Ctrl+Shift+M", field_width)
                                    .changed()
                                {
                                    self.set_key_action(key_index, DeckAction::SendHotkey { chord });
                                }
                            }
                            DeckAction::OpenUrl { mut url } => {
                                field_label(ui, "Website URL");
                                ui.add_space(4.0);
                                if theme::text_input(ui, &mut url, "https://...", field_width)
                                    .changed()
                                {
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
                                    self.set_key_action(
                                        key_index,
                                        DeckAction::RunCommand { program, args },
                                    );
                                }
                            }
                            DeckAction::TypeText {
                                mut text,
                                mut press_enter,
                            } => {
                                field_label(ui, "Text to type");
                                ui.add_space(4.0);
                                let text_changed =
                                    theme::text_input(ui, &mut text, "Hello world", field_width)
                                        .changed();
                                ui.add_space(4.0);
                                let enter_changed =
                                    theme::checkbox(ui, &mut press_enter, "Press Enter after typing")
                                        .changed();
                                if text_changed || enter_changed {
                                    self.set_key_action(
                                        key_index,
                                        DeckAction::TypeText { text, press_enter },
                                    );
                                }
                            }
                            DeckAction::PluginAction { uuid, name, .. } => {
                                secondary_text(
                                    ui,
                                    format!(
                                        "Preserved Elgato plugin: {name} ({uuid}). Safe across .sdProfile export."
                                    ),
                                );
                            }
                            _ => {}
                        }
                    }
                    ui.add_space(12.0);
                    if theme::button(ui, "Bind Selected Sound", ButtonKind::Secondary, true)
                        .clicked()
                    {
                        let _ = self.bind_selected_sound_to_key(key_index);
                    }
                    ui.add_space(6.0);
                    if theme::button(ui, "Clear Key", ButtonKind::Ghost, true).clicked() {
                        let _ = self.clear_key(key_index);
                    }
                }
            });
    }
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
) -> Option<DeckAction> {
    let selected_text = current
        .map(action_summary)
        .unwrap_or_else(|| "Select action".into());
    let width = (ui.available_width() - 2.0).max(120.0);
    let presets: [(&str, DeckAction); 18] = [
        ("Stop All", DeckAction::StopAll),
        ("Toggle Pause", DeckAction::TogglePause),
        ("Toggle Mic Mute", DeckAction::ToggleMicMute),
        (
            "Route: Mic + Speakers",
            DeckAction::SetRouting(RoutingTarget::MicAndSpeakers),
        ),
        (
            "Route: Mic Only",
            DeckAction::SetRouting(RoutingTarget::MicOnly),
        ),
        (
            "Route: Speakers Only",
            DeckAction::SetRouting(RoutingTarget::SpeakersOnly),
        ),
        ("Volume -3 dB", DeckAction::AdjustVolume { delta_db: -3.0 }),
        ("Volume +3 dB", DeckAction::AdjustVolume { delta_db: 3.0 }),
        (
            "System: Hotkey / Macro",
            DeckAction::SendHotkey {
                chord: "Ctrl+Shift+M".into(),
            },
        ),
        (
            "System: Open Website",
            DeckAction::OpenUrl {
                url: "https://github.com/seblov/deckpad".into(),
            },
        ),
        (
            "System: Open App / Command",
            DeckAction::RunCommand {
                program: String::new(),
                args: Vec::new(),
            },
        ),
        (
            "System: Type Text",
            DeckAction::TypeText {
                text: String::new(),
                press_enter: false,
            },
        ),
        (
            "Media: Play / Pause",
            DeckAction::MediaControl(MediaKey::PlayPause),
        ),
        (
            "Media: Next Track",
            DeckAction::MediaControl(MediaKey::NextTrack),
        ),
        (
            "Media: Previous Track",
            DeckAction::MediaControl(MediaKey::PrevTrack),
        ),
        ("Media: Mute", DeckAction::MediaControl(MediaKey::Mute)),
        ("Back", DeckAction::NavigateBack),
        (
            "Next Page",
            DeckAction::SwitchPage {
                page_index: active_page + 1,
            },
        ),
    ];
    let mut chosen = None;
    egui::ComboBox::from_id_salt("inspector_action")
        .selected_text(selected_text)
        .width(width)
        .show_ui(ui, |ui| {
            for (label, preset) in presets {
                if ui
                    .selectable_label(current == Some(&preset), label)
                    .clicked()
                {
                    chosen = Some(preset);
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
            assert!(
                rect.top() > 30.0,
                "key tile overlaps header: {rect:?}"
            );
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
}
