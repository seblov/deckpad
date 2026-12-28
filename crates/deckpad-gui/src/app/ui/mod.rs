//! Tabbed workspace rendering for DeckPad: top bar, Soundboard, Stream Deck, Settings.

mod deck;
mod settings;
mod soundboard;

use crate::app::{DAEMON_STATUS_POLL_INTERVAL, DeckPadApp, VIRTUAL_DECK_ID, ViewTab, truncate_label};
use crate::theme::{self, ButtonKind, colors};
use deckpad_core::config::RuntimeMode;
use eframe::egui::{
    self, Align, Align2, CornerRadius, FontId, Layout, Margin, RichText, Sense, Stroke,
    StrokeKind, Vec2,
};
use std::time::{Duration, Instant};

pub(super) fn section_heading(ui: &mut egui::Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .font(theme::bold_font(14.0))
            .color(colors::TEXT),
    );
}

pub(super) fn secondary_text(ui: &mut egui::Ui, text: impl Into<String>) {
    ui.label(
        RichText::new(text.into())
            .small()
            .color(colors::TEXT_SECONDARY),
    );
}

pub(super) fn field_label(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).color(colors::TEXT_SECONDARY));
}

impl DeckPadApp {
    /// Render the full workspace into `ui`: top bar plus only the active tab.
    pub fn ui_root(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let now = Instant::now();
        self.poll_tray(&ctx);
        self.tick(now);
        self.poll_updater(&ctx);
        // Standard desktop shortcuts: Cmd/Ctrl+, opens Settings; Cmd/Ctrl+1..3 switch tabs; Esc closes modals.
        if !ctx.egui_wants_keyboard_input() {
            let (open_settings, tab_1, tab_2, tab_3, esc) = ctx.input(|i| {
                let cmd = i.modifiers.command;
                (
                    cmd && i.key_pressed(egui::Key::Comma),
                    cmd && i.key_pressed(egui::Key::Num1),
                    cmd && i.key_pressed(egui::Key::Num2),
                    cmd && i.key_pressed(egui::Key::Num3),
                    i.key_pressed(egui::Key::Escape),
                )
            });
            if open_settings || tab_3 {
                self.select_tab(ViewTab::Settings);
            } else if tab_1 {
                self.select_tab(ViewTab::Soundboard);
            } else if tab_2 {
                self.select_tab(ViewTab::StreamDeck);
            } else if esc {
                if self.bind_sound_modal.is_some() {
                    self.bind_sound_modal = None;
                } else if self.recorder.open && !self.recorder.is_recording() {
                    self.recorder.close_panel();
                }
            }
        }
        if self.pending_exit_for_update {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if self.has_activity() {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else if self.has_tray() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        if self.ipc.is_connected() {
            let wait = self
                .last_status_poll
                .map(|last| {
                    DAEMON_STATUS_POLL_INTERVAL
                        .saturating_sub(now.saturating_duration_since(last))
                })
                .unwrap_or(DAEMON_STATUS_POLL_INTERVAL);
            ctx.request_repaint_after(wait.max(Duration::from_millis(1)));
        }

        let top = egui::Panel::top("top_bar")
            .exact_size(theme::TOP_BAR_HEIGHT)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(colors::PAGE)
                    .inner_margin(Margin::symmetric(0, 0)),
            )
            .show(ui, |ui| self.ui_top_bar(ui));
        ui.painter().hline(
            top.response.rect.x_range(),
            top.response.rect.bottom() - 0.5,
            Stroke::new(1.0, colors::HAIRLINE),
        );

        match self.active_tab {
            ViewTab::Soundboard => self.ui_soundboard(ui),
            ViewTab::StreamDeck => self.ui_stream_deck(ui),
            ViewTab::Settings => self.ui_settings(ui),
        }
        self.ui_bind_sound_modal(&ctx);
        if let Some(action) = self.recorder.ui(&ctx, now) {
            self.handle_recorder_action(action, now);
        }
    }

    fn ui_bind_sound_modal(&mut self, ctx: &egui::Context) {
        let Some(mut state) = self.bind_sound_modal.clone() else {
            return;
        };
        let Some(sound_title) = self
            .list
            .sounds
            .get(state.sound_index)
            .map(|sound| sound.title.clone())
        else {
            self.bind_sound_modal = None;
            return;
        };
        let physical_decks = self.physical_decks.clone();
        let (virtual_rows, virtual_cols) = self.deck_model.grid_size();
        let virtual_label = format!(
            "Virtual deck · {virtual_rows}×{virtual_cols} · {} keys",
            usize::from(virtual_rows) * usize::from(virtual_cols)
        );
        let mut confirm = false;
        let mut cancel = false;
        egui::Modal::new(egui::Id::unique("bind_sound_modal")).show(ctx, |ui| {
            ui.set_width(460.0);
            ui.label(
                RichText::new("Bind to Stream Deck Key")
                    .font(theme::bold_font(15.0))
                    .color(colors::TEXT),
            );
            ui.add_space(6.0);
            secondary_text(ui, format!("Target sound: {sound_title}"));
            ui.add_space(12.0);

            field_label(ui, "Deck");
            ui.add_space(4.0);
            let deck_label = match state.deck_id.as_deref() {
                Some(id) if id != VIRTUAL_DECK_ID => physical_decks
                    .iter()
                    .find(|deck| deck.id == id)
                    .map(|deck| {
                        format!(
                            "{} · {}×{} · {} keys",
                            deck.name,
                            deck.cols,
                            deck.rows,
                            usize::from(deck.rows) * usize::from(deck.cols)
                        )
                    })
                    .unwrap_or_else(|| id.to_string()),
                _ => virtual_label.clone(),
            };
            egui::ComboBox::from_id_salt("bind_modal_deck")
                .selected_text(deck_label)
                .width(ui.available_width())
                .show_ui(ui, |ui| {
                    let virtual_selected = state.deck_id.is_none()
                        || state.deck_id.as_deref() == Some(VIRTUAL_DECK_ID);
                    if ui
                        .selectable_label(virtual_selected, virtual_label.clone())
                        .clicked()
                        && !virtual_selected
                    {
                        state.deck_id = None;
                        state.page_index = 0;
                        state.key_index = None;
                    }
                    for deck in &physical_decks {
                        let selected = state.deck_id.as_deref() == Some(deck.id.as_str());
                        let label = format!(
                            "{} · {}×{} · {} keys",
                            deck.name,
                            deck.cols,
                            deck.rows,
                            usize::from(deck.rows) * usize::from(deck.cols)
                        );
                        if ui.selectable_label(selected, label).clicked() && !selected {
                            state.deck_id = Some(deck.id.clone());
                            state.page_index = 0;
                            state.key_index = None;
                        }
                    }
                });
            ui.add_space(10.0);

            let pages: Vec<String> = self
                .profile_for_deck(state.deck_id.as_deref())
                .map(|profile| {
                    profile
                        .pages
                        .iter()
                        .map(|page| page.name.clone())
                        .collect()
                })
                .unwrap_or_default();
            field_label(ui, "Page / Folder");
            ui.add_space(4.0);
            if pages.is_empty() {
                secondary_text(ui, "This deck has no pages/folders.");
                state.page_index = 0;
            } else {
                if state.page_index >= pages.len() {
                    state.page_index = 0;
                }
                let selected_page = pages
                    .get(state.page_index)
                    .map(|name| format!("Page {} · {name}", state.page_index + 1))
                    .unwrap_or_else(|| "Page 1".into());
                egui::ComboBox::from_id_salt("bind_modal_page")
                    .selected_text(selected_page)
                    .width(ui.available_width())
                    .show_ui(ui, |ui| {
                        for (index, name) in pages.iter().enumerate() {
                            let selected = state.page_index == index;
                            if ui
                                .selectable_label(
                                    selected,
                                    format!("Page {} · {name}", index + 1),
                                )
                                .clicked()
                                && !selected
                            {
                                state.page_index = index;
                                state.key_index = None;
                            }
                        }
                    });
            }
            ui.add_space(10.0);

            field_label(ui, "Key slot");
            ui.add_space(4.0);
            let (rows, cols) = self.deck_grid_size_for(state.deck_id.as_deref());
            let (rows, cols) = (usize::from(rows), usize::from(cols));
            if rows == 0 || cols == 0 || pages.is_empty() {
                secondary_text(ui, "Choose a deck with keys to pick a slot.");
            } else {
                let labels = self.key_labels_for_page(state.deck_id.as_deref(), state.page_index);
                let spacing = 4.0;
                let available = ui.available_width();
                let cell_w =
                    ((available - spacing * cols.saturating_sub(1) as f32) / cols as f32)
                        .clamp(36.0, 58.0);
                let cell_h = (cell_w * 0.72).max(34.0);
                egui::Grid::new("bind_modal_key_grid")
                    .spacing(Vec2::splat(spacing))
                    .show(ui, |ui| {
                        for row in 0..rows {
                            for col in 0..cols {
                                let key_index = row * cols + col;
                                let selected = state.key_index == Some(key_index);
                                let (rect, response) = ui.allocate_exact_size(
                                    Vec2::new(cell_w, cell_h),
                                    Sense::click(),
                                );
                                let fill = if selected {
                                    colors::ACTIVE
                                } else if response.hovered() {
                                    colors::INTERACTIVE
                                } else {
                                    colors::RAISED
                                };
                                ui.painter().rect_filled(
                                    rect,
                                    CornerRadius::same(theme::RADIUS),
                                    fill,
                                );
                                ui.painter().rect_stroke(
                                    rect,
                                    CornerRadius::same(theme::RADIUS),
                                    Stroke::new(
                                        if selected { 1.5 } else { 1.0 },
                                        if selected {
                                            colors::TEXT
                                        } else {
                                            colors::HAIRLINE
                                        },
                                    ),
                                    StrokeKind::Inside,
                                );
                                let center_text = labels
                                    .get(key_index)
                                    .and_then(|label| label.as_deref())
                                    .map(str::trim)
                                    .filter(|label| !label.is_empty())
                                    .map(|label| {
                                        truncate_label(label, if cell_w < 46.0 { 5 } else { 8 })
                                    });
                                if let Some(label) = center_text {
                                    ui.painter().text(
                                        egui::pos2(rect.left() + 4.0, rect.top() + 3.0),
                                        Align2::LEFT_TOP,
                                        format!("{}", key_index + 1),
                                        FontId::proportional(9.0),
                                        colors::TEXT_SECONDARY,
                                    );
                                    ui.painter().text(
                                        rect.center(),
                                        Align2::CENTER_CENTER,
                                        label,
                                        FontId::proportional(11.0),
                                        colors::TEXT,
                                    );
                                } else {
                                    ui.painter().text(
                                        rect.center(),
                                        Align2::CENTER_CENTER,
                                        format!("{}", key_index + 1),
                                        FontId::proportional(13.0),
                                        colors::TEXT,
                                    );
                                }
                                if response.clicked() {
                                    state.key_index = Some(key_index);
                                }
                            }
                            ui.end_row();
                        }
                    });
            }
            ui.add_space(10.0);

            field_label(ui, "Label (optional)");
            ui.add_space(4.0);
            let width = (ui.available_width() - 2.0).max(120.0);
            theme::text_input(ui, &mut state.label, "Key label", width);
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                if theme::button(
                    ui,
                    "Bind & Upload",
                    ButtonKind::Primary,
                    state.key_index.is_some(),
                )
                .clicked()
                {
                    confirm = true;
                }
                if theme::button(ui, "Cancel", ButtonKind::Ghost, true).clicked() {
                    cancel = true;
                }
            });
        });
        if confirm {
            self.bind_sound_modal = Some(state);
            self.confirm_bind_sound_modal();
        } else if cancel {
            self.bind_sound_modal = None;
        } else {
            self.bind_sound_modal = Some(state);
        }
    }

    fn ui_top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 0.0);
            ui.add_space(8.0);
            ui.label(
                RichText::new("DeckPad")
                    .font(theme::bold_font(15.0))
                    .color(colors::TEXT),
            );
            ui.add_space(4.0);
            for tab in ViewTab::ALL {
                let selected = self.active_tab == tab;
                if theme::tab(ui, tab.label(), selected).clicked() && !selected {
                    self.select_tab(tab);
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
                ui.add_space(8.0);
                let is_headless = self.config.runtime.mode == RuntimeMode::HeadlessService;
                if !self.ipc.is_connected() {
                    let button_label = if is_headless {
                        "Start Service"
                    } else {
                        "Start Engine"
                    };
                    if theme::button(ui, button_label, ButtonKind::Primary, true).clicked() {
                        self.start_engine();
                    }
                }
                let (status, color, tooltip) = if self.ipc.is_connected() {
                    let backend = if self.backend_name.is_empty() {
                        "ready"
                    } else {
                        self.backend_name.as_str()
                    };
                    let mode = if is_headless {
                        "Headless background service"
                    } else {
                        "Managed by DeckPad app"
                    };
                    if let Some(err) = self.audio_error.as_deref() {
                        (
                            format!("Audio Error · {backend}"),
                            colors::ERROR,
                            format!(
                                "{mode} connected ({}), but the audio output stream reported an error: {err}",
                                self.ipc.endpoint()
                            ),
                        )
                    } else if !self.audio_stream_active {
                        (
                            format!("No Audio Output · {backend}"),
                            colors::WARNING,
                            format!(
                                "{mode} connected ({}), but no live speaker output stream is running. Check the audio output device in Settings.",
                                self.ipc.endpoint()
                            ),
                        )
                    } else if is_headless {
                        (
                            format!("Headless Service · {backend}"),
                            colors::CONNECTED,
                            format!(
                                "Headless background service active ({}). Keeps audio, hotkeys, and Stream Decks running after closing this window.",
                                self.ipc.endpoint()
                            ),
                        )
                    } else {
                        (
                            format!("Engine Ready · {backend}"),
                            colors::CONNECTED,
                            format!(
                                "Managed by DeckPad app ({}). Switch to Headless Service in Settings to keep running after closing the window.",
                                self.ipc.endpoint()
                            ),
                        )
                    }
                } else if is_headless {
                    (
                        "Headless Service · Stopped".to_string(),
                        colors::TEXT_SECONDARY,
                        "Headless background service is stopped. Click Start Service to launch it in the background, or switch to App Mode in Settings.".to_string(),
                    )
                } else {
                    let tooltip = match self.ipc.last_error() {
                        Some(err) => format!(
                            "Audio & hardware engine is not running ({err}). Click Start Engine to launch it."
                        ),
                        None => "Audio & hardware engine is not running. Click Start Engine to launch it."
                            .to_string(),
                    };
                    ("Engine Off".to_string(), colors::TEXT_SECONDARY, tooltip)
                };
                theme::status_pill(ui, &status, color, &tooltip);
                if !self.notice.is_empty() {
                    let notice = self.notice.clone();
                    ui.add(
                        egui::Label::new(
                            RichText::new(&notice)
                                .small()
                                .color(colors::TEXT_SECONDARY),
                        )
                        .truncate(),
                    )
                    .on_hover_text(notice);
                }
            });
        });
    }
}
