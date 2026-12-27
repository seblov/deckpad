//! Soundboard tab: Soundpad-style table, category rail, clip editor drawer, and transport bar.

use super::{field_label, secondary_text, section_heading};
use crate::app::{
    DeckPadApp, MAX_MASTER_DB, MIN_MASTER_DB, WAVEFORM_BARS, format_hotkey, playback_mode_label,
    routing_label, truncate_label,
};
use crate::theme::{self, ButtonKind, colors};
use deckpad_core::sound::{PlaybackMode, RoutingTarget, SoundEdit};
use deckpad_core::spl::{CategoryType, Sound};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Rect, RichText, ScrollArea,
    Sense, Stroke, Vec2,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RowAction {
    Select,
    Play,
    Edit,
    BindToDeck,
}

struct SoundColumns {
    number: Rect,
    name: Rect,
    duration: Rect,
    hotkey: Rect,
    gain: Rect,
    play: Rect,
    edit: Rect,
}

fn sound_columns(rect: Rect) -> SoundColumns {
    let inner = rect.shrink2(Vec2::new(8.0, 0.0));
    let edit_w = 46.0;
    let play_w = 54.0;
    let gain_w = 66.0;
    let hotkey_w = 108.0;
    let duration_w = 68.0;
    let number_w = 28.0;
    let gap = 8.0;

    let edit = Rect::from_center_size(
        egui::pos2(inner.right() - edit_w / 2.0, rect.center().y),
        Vec2::new(edit_w, 26.0),
    );
    let play = Rect::from_center_size(
        egui::pos2(edit.left() - gap - play_w / 2.0, rect.center().y),
        Vec2::new(play_w, 26.0),
    );
    let gain_right = play.left() - 12.0;
    let gain = Rect::from_min_max(
        egui::pos2(gain_right - gain_w, rect.top()),
        egui::pos2(gain_right, rect.bottom()),
    );
    let hotkey_right = gain.left() - gap;
    let hotkey = Rect::from_min_max(
        egui::pos2(hotkey_right - hotkey_w, rect.top()),
        egui::pos2(hotkey_right, rect.bottom()),
    );
    let duration_right = hotkey.left() - gap;
    let duration = Rect::from_min_max(
        egui::pos2(duration_right - duration_w, rect.top()),
        egui::pos2(duration_right, rect.bottom()),
    );
    let number = Rect::from_min_max(
        egui::pos2(inner.left(), rect.top()),
        egui::pos2(inner.left() + number_w, rect.bottom()),
    );
    let name_left = number.right() + 8.0;
    let name_right = (duration.left() - 12.0).max(name_left + 60.0);
    let name = Rect::from_min_max(
        egui::pos2(name_left, rect.top()),
        egui::pos2(name_right, rect.bottom()),
    );
    SoundColumns {
        number,
        name,
        duration,
        hotkey,
        gain,
        play,
        edit,
    }
}

fn display_duration(sound: &Sound) -> String {
    if !sound.duration.trim().is_empty() {
        sound.duration.trim().to_string()
    } else if sound.duration_secs > 0 {
        let secs = sound.duration_secs;
        format!("{}:{:02}", secs / 60, secs % 60)
    } else {
        "—".into()
    }
}

impl DeckPadApp {
    pub(super) fn ui_soundboard(&mut self, ui: &mut egui::Ui) {
        let transport = egui::Panel::bottom("transport_bar")
            .exact_size(theme::TRANSPORT_BAR_HEIGHT)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(colors::RAISED)
                    .inner_margin(Margin::symmetric(16, 0)),
            )
            .show(ui, |ui| self.ui_transport_bar(ui));
        ui.painter().hline(
            transport.response.rect.x_range(),
            transport.response.rect.top(),
            Stroke::new(1.0, colors::HAIRLINE),
        );

        if self.editor_open {
            let editor = egui::Panel::bottom("clip_editor_drawer")
                .exact_size(theme::CLIP_EDITOR_HEIGHT)
                .resizable(false)
                .show_separator_line(false)
                .frame(
                    egui::Frame::new()
                        .fill(colors::RAISED)
                        .inner_margin(Margin::symmetric(16, 12)),
                )
                .show(ui, |ui| self.ui_clip_editor_drawer(ui));
            ui.painter().hline(
                editor.response.rect.x_range(),
                editor.response.rect.top(),
                Stroke::new(1.0, colors::HAIRLINE),
            );
        }

        let toolbar = egui::Panel::top("soundboard_toolbar")
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(colors::PAGE)
                    .inner_margin(Margin::symmetric(16, 8)),
            )
            .show(ui, |ui| self.ui_soundboard_toolbar(ui));
        ui.painter().hline(
            toolbar.response.rect.x_range(),
            toolbar.response.rect.bottom() - 0.5,
            Stroke::new(1.0, colors::HAIRLINE),
        );

        let rail = egui::Panel::left("soundboard_categories")
            .exact_size(theme::SIDEBAR_WIDTH)
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(colors::PAGE)
                    .inner_margin(Margin::symmetric(12, 12)),
            )
            .show(ui, |ui| self.ui_category_rail(ui));
        ui.painter().vline(
            rail.response.rect.right() - 0.5,
            rail.response.rect.y_range(),
            Stroke::new(1.0, colors::HAIRLINE),
        );

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(colors::PAGE)
                    .inner_margin(Margin::symmetric(16, 0)),
            )
            .show(ui, |ui| self.ui_sound_table(ui));
    }

    fn ui_soundboard_toolbar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
            let search_width = (ui.available_width() - 420.0).clamp(140.0, 280.0);
            theme::text_input(ui, &mut self.search, "Search sounds", search_width);
            if theme::button(ui, "+ Add Sound", ButtonKind::Primary, true).clicked() {
                self.pick_add_sounds();
            }
            if theme::button(ui, "Import .spl", ButtonKind::Ghost, true).clicked() {
                self.pick_import_spl();
            }
            if theme::button(ui, "Export .spl", ButtonKind::Ghost, true).clicked() {
                self.pick_export_spl();
            }
            if theme::button(ui, "Load Demo", ButtonKind::Ghost, true).clicked() {
                let _ = self.load_demo_fixture();
            }
        });
    }

    fn ui_category_rail(&mut self, ui: &mut egui::Ui) {
        section_heading(ui, "Categories");
        ui.add_space(8.0);
        let list_height = (ui.available_height() - 84.0).max(60.0);
        ScrollArea::vertical()
            .id_salt("category_scroll")
            .max_height(list_height)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                let all_selected = self.selected_category.is_none();
                let all_label = format!("All Sounds ({})", self.list.sounds.len());
                if category_row(ui, all_selected, &all_label) {
                    self.select_category(None);
                }
                let categories: Vec<(usize, String, usize)> = self
                    .list
                    .categories
                    .iter()
                    .enumerate()
                    .filter(|(_, category)| category.kind != CategoryType::AllSounds)
                    .map(|(index, category)| {
                        (
                            index,
                            category.name.clone(),
                            category.sounds.len(),
                        )
                    })
                    .collect();
                for (index, name, count) in categories {
                    if category_row(
                        ui,
                        self.selected_category == Some(index),
                        &format!("{name} ({count})"),
                    ) {
                        self.select_category(Some(index));
                    }
                }
            });
        ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            if theme::button(ui, "+ Category", ButtonKind::Secondary, true).clicked() {
                let name = std::mem::take(&mut self.new_category_name);
                self.add_category(&name);
            }
            let width = (ui.available_width() - 2.0).max(80.0);
            theme::text_input(ui, &mut self.new_category_name, "New category", width);
        });
    }

    fn ui_sound_table(&mut self, ui: &mut egui::Ui) {
        if self.list.sounds.is_empty() {
            empty_state(
                ui,
                "No sounds loaded",
                "Import a .spl soundlist, add audio files, or load the demo library.",
            );
            return;
        }
        let filtered = self.filtered_sound_indices();
        if filtered.is_empty() {
            let message = if !self.search.trim().is_empty() {
                format!("No sounds match \"{}\".", self.search.trim())
            } else if let Some(name) = self
                .selected_category
                .and_then(|index| self.list.categories.get(index))
                .map(|category| category.name.clone())
            {
                format!("No sounds in {name}.")
            } else {
                "No sounds match the current filter.".to_string()
            };
            empty_state(ui, "Nothing to show", &message);
            return;
        }
        ScrollArea::vertical()
            .id_salt("sound_table_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let width = ui.available_width();
                sound_table_header(ui, width);
                ui.spacing_mut().item_spacing.y = 0.0;
                for index in filtered {
                    let (number, title, duration, hotkey, gain, active, selected) = {
                        let sound = &self.list.sounds[index];
                        (
                            index + 1,
                            sound.title.clone(),
                            display_duration(sound),
                            format_hotkey(&sound.hotkey),
                            self.edits.get(index).map(|edit| edit.gain_db).unwrap_or(0.0),
                            self.is_sound_active(index),
                            self.selected_sound == Some(index),
                        )
                    };
                    if let Some(action) = draw_sound_row(
                        ui,
                        width,
                        number,
                        &title,
                        &duration,
                        &hotkey,
                        gain,
                        active,
                        selected,
                    ) {
                        match action {
                            RowAction::Select => self.selected_sound = Some(index),
                            RowAction::Play => self.play_sound(index),
                            RowAction::Edit => self.open_clip_editor(index),
                            RowAction::BindToDeck => self.open_bind_sound_modal(index),
                        }
                    }
                }
            });
    }

    fn ui_transport_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(6.0, 0.0);
            if theme::button(ui, "Play", ButtonKind::Secondary, true).clicked() {
                self.play_selected();
            }
            let pause_label = if self.is_paused { "Resume" } else { "Pause" };
            if theme::button(ui, pause_label, ButtonKind::Secondary, true).clicked() {
                self.toggle_pause();
            }
            if theme::button(ui, "Stop", ButtonKind::Secondary, true).clicked() {
                self.stop_all();
            }
            ui.add_space(4.0);
            let active_title = self.active_sound_title();
            let title = active_title
                .as_deref()
                .map(|title| truncate_label(title, 20))
                .unwrap_or_else(|| "Nothing playing".into());
            let title_color = if active_title.is_some() {
                colors::TEXT
            } else {
                colors::TEXT_SECONDARY
            };
            ui.add_sized(
                [100.0, 24.0],
                egui::Label::new(RichText::new(title).color(title_color)).truncate(),
            );
            ui.add_space(4.0);
            for target in [
                RoutingTarget::MicAndSpeakers,
                RoutingTarget::MicOnly,
                RoutingTarget::SpeakersOnly,
            ] {
                if theme::choice_button(ui, routing_label(target), self.routing == target).clicked()
                {
                    self.set_routing(target);
                }
            }
            ui.add_space(4.0);
            field_label(ui, "Volume");
            let mut db = self.master_volume_db;
            if theme::slider(ui, &mut db, MIN_MASTER_DB..=MAX_MASTER_DB, 72.0).changed() {
                self.set_master_volume_db(db);
            }
            ui.add_sized(
                [44.0, 24.0],
                egui::Label::new(
                    RichText::new(format!("{:+.1} dB", self.master_volume_db))
                        .monospace()
                        .small()
                        .color(colors::TEXT_SECONDARY),
                )
                .halign(Align::RIGHT),
            );
            let mute_label = if self.mic_muted { "Mic muted" } else { "Mute mic" };
            if theme::choice_button(ui, mute_label, self.mic_muted).clicked() {
                self.toggle_mic_mute();
            }
            ui.add_space(4.0);
            self.ui_vu_meter(ui);
        });
    }

    fn ui_vu_meter(&self, ui: &mut egui::Ui) {
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(64.0, 28.0), Sense::hover());
        let painter = ui.painter();
        for (level, y_offset) in [(self.meter_l, -5.0), (self.meter_r, 1.0)] {
            let track = Rect::from_min_size(
                egui::pos2(rect.left(), rect.center().y + y_offset),
                Vec2::new(rect.width(), 4.0),
            );
            painter.rect_filled(track, CornerRadius::same(2), colors::INTERACTIVE);
            let clamped = level.clamp(0.0, 1.0);
            if clamped > 0.0 {
                let fill = Rect::from_min_size(
                    track.min,
                    Vec2::new(rect.width() * clamped, 4.0),
                );
                painter.rect_filled(fill, CornerRadius::same(2), colors::TEXT);
            }
        }
        response.on_hover_text(format!(
            "Output level: L {:.0}% · R {:.0}%",
            self.meter_l * 100.0,
            self.meter_r * 100.0
        ));
    }

    fn ui_clip_editor_drawer(&mut self, ui: &mut egui::Ui) {
        let Some(index) = self
            .selected_sound
            .filter(|&index| index < self.list.sounds.len())
        else {
            ui.horizontal(|ui| {
                section_heading(ui, "Clip editor");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if theme::button(ui, "Close", ButtonKind::Ghost, true).clicked() {
                        self.close_clip_editor();
                    }
                });
            });
            secondary_text(ui, "Select a sound and press Edit to open its clip.");
            return;
        };
        let title = self.list.sounds[index].title.clone();
        let duration_ms = self.clip_duration_ms(index);
        let decoded = self.decoded_clip_for(index);
        let peaks = match &decoded {
            Some(clip) => clip.peaks.clone(),
            None => {
                Self::waveform_peaks(index, &self.list.sounds[index], WAVEFORM_BARS)
            }
        };
        let edit_snapshot = match self.edits.get(index) {
            Some(edit) => edit.clone(),
            None => SoundEdit::default(),
        };
        let mut new_edit = edit_snapshot.clone();
        let mut playback_mode = self.playback_mode;
        let mut close_requested = false;

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            section_heading(ui, "Clip editor");
            ui.add_sized(
                [180.0, 22.0],
                egui::Label::new(RichText::new(&title).color(colors::TEXT)).truncate(),
            );
            ui.label(
                RichText::new(format!("{:.2}s", duration_ms as f32 / 1000.0))
                    .monospace()
                    .small()
                    .color(colors::TEXT_SECONDARY),
            );
            if let Some(clip) = &decoded {
                ui.label(
                    RichText::new(format!(
                        "{:.1} LUFS · {:.1} dB Soundpad",
                        clip.lufs,
                        deckpad_audio::lufs_to_soundpad_db(clip.lufs)
                    ))
                    .monospace()
                    .small()
                    .color(colors::TEXT_SECONDARY),
                );
            } else {
                ui.label(
                    RichText::new("No audio file decoded — waveform preview")
                        .small()
                        .color(colors::TEXT_SECONDARY),
                );
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if theme::button(ui, "Close", ButtonKind::Ghost, true).clicked() {
                    close_requested = true;
                }
            });
        });

        ui.add_space(8.0);
        let width = ui.available_width().max(160.0);
        let (wave_rect, _) = ui.allocate_exact_size(Vec2::new(width, 74.0), Sense::hover());
        let painter = ui.painter();
        let inner = wave_rect.shrink2(Vec2::new(2.0, 6.0));
        painter.hline(
            inner.x_range(),
            inner.center().y,
            Stroke::new(1.0, colors::HAIRLINE),
        );
        let duration_ms = duration_ms.max(1);
        let trim_start = edit_snapshot.trim_start_ms.unwrap_or(0).min(duration_ms);
        let trim_end = edit_snapshot
            .trim_end_ms
            .unwrap_or(duration_ms)
            .clamp(trim_start, duration_ms);
        let start_frac = trim_start as f32 / duration_ms as f32;
        let end_frac = trim_end as f32 / duration_ms as f32;
        let fade_in_end =
            start_frac + edit_snapshot.fade_in_ms as f32 / duration_ms as f32;
        let fade_out_start =
            end_frac - edit_snapshot.fade_out_ms as f32 / duration_ms as f32;
        let bar_count = peaks.len().max(1) as f32;
        let bar_w = (inner.width() / bar_count).max(1.0);
        let mid_y = inner.center().y;
        for (bar_index, peak) in peaks.iter().enumerate() {
            let frac = (bar_index as f32 + 0.5) / bar_count;
            let in_trim = frac >= start_frac && frac <= end_frac;
            let mut amp = peak * inner.height() * 0.46;
            if in_trim {
                if fade_in_end > start_frac && frac < fade_in_end {
                    amp *= ((frac - start_frac) / (fade_in_end - start_frac)).clamp(0.0, 1.0);
                }
                if fade_out_start < end_frac && frac > fade_out_start {
                    amp *= ((end_frac - frac) / (end_frac - fade_out_start)).clamp(0.0, 1.0);
                }
            }
            let amp = amp.max(1.0);
            let x = inner.left() + bar_index as f32 * bar_w;
            let bar = Rect::from_min_max(
                egui::pos2(x, mid_y - amp),
                egui::pos2(x + (bar_w - 1.0).max(1.0), mid_y + amp),
            );
            let color = if !in_trim {
                colors::INTERACTIVE
            } else {
                colors::TEXT
            };
            painter.rect_filled(bar, CornerRadius::same(1), color);
        }
        for frac in [start_frac, end_frac] {
            let x = inner.left() + inner.width() * frac.clamp(0.0, 1.0);
            painter.line_segment(
                [
                    egui::pos2(x, inner.top()),
                    egui::pos2(x, inner.bottom()),
                ],
                Stroke::new(1.0, colors::TEXT_SECONDARY),
            );
        }

        ui.add_space(8.0);
        let duration_f = duration_ms as f32;
        egui::Grid::new("clip_editor_controls")
            .num_columns(2)
            .spacing([16.0, 8.0])
            .show(ui, |ui| {
                field_label(ui, "Trim");
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let mut start =
                        new_edit.trim_start_ms.unwrap_or(0).min(duration_ms) as f32;
                    let mut end = new_edit
                        .trim_end_ms
                        .unwrap_or(duration_ms)
                        .clamp(start as u64, duration_ms) as f32;
                    let mut changed = false;
                    if theme::slider(ui, &mut start, 0.0..=duration_f, 128.0).changed() {
                        changed = true;
                    }
                    ui.label(
                        RichText::new(format!("{:.0} ms start", start))
                            .monospace()
                            .small()
                            .color(colors::TEXT_SECONDARY),
                    );
                    if theme::slider(ui, &mut end, 0.0..=duration_f, 128.0).changed() {
                        changed = true;
                    }
                    ui.label(
                        RichText::new(format!("{:.0} ms end", end))
                            .monospace()
                            .small()
                            .color(colors::TEXT_SECONDARY),
                    );
                    if changed {
                        if start > end {
                            end = start;
                        }
                        new_edit.trim_start_ms = Some(start.round() as u64);
                        new_edit.trim_end_ms = Some(end.round() as u64);
                    }
                });
                ui.end_row();

                field_label(ui, "Fades & gain");
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let mut fade_in = new_edit.fade_in_ms as f32;
                    let mut fade_out = new_edit.fade_out_ms as f32;
                    let mut gain = new_edit.gain_db;
                    if theme::slider(ui, &mut fade_in, 0.0..=2000.0, 104.0).changed() {
                        new_edit.fade_in_ms = fade_in.round() as u32;
                    }
                    ui.label(
                        RichText::new(format!("{} ms in", new_edit.fade_in_ms))
                            .monospace()
                            .small()
                            .color(colors::TEXT_SECONDARY),
                    );
                    if theme::slider(ui, &mut fade_out, 0.0..=2000.0, 104.0).changed() {
                        new_edit.fade_out_ms = fade_out.round() as u32;
                    }
                    ui.label(
                        RichText::new(format!("{} ms out", new_edit.fade_out_ms))
                            .monospace()
                            .small()
                            .color(colors::TEXT_SECONDARY),
                    );
                    if theme::slider(ui, &mut gain, -24.0..=24.0, 104.0).changed() {
                        new_edit.gain_db = gain;
                    }
                    ui.label(
                        RichText::new(format!("{:+.1} dB gain", new_edit.gain_db))
                            .monospace()
                            .small()
                            .color(colors::TEXT_SECONDARY),
                    );
                });
                ui.end_row();

                field_label(ui, "Normalize");
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let mut normalize = new_edit.normalize_target_db.is_some();
                    if theme::checkbox(ui, &mut normalize, "Auto-normalize").changed() {
                        new_edit.normalize_target_db = if normalize {
                            Some(-1.0)
                        } else {
                            None
                        };
                    }
                    if let Some(target) = new_edit.normalize_target_db.as_mut() {
                        let mut value = *target;
                        if theme::slider(ui, &mut value, -24.0..=0.0, 104.0).changed() {
                            *target = value;
                        }
                        ui.label(
                            RichText::new(format!("{:.1} dB peak target", *target))
                                .monospace()
                                .small()
                                .color(colors::TEXT_SECONDARY),
                        );
                    }
                    if theme::button(ui, "Reset Clip", ButtonKind::Ghost, true).clicked() {
                        new_edit = SoundEdit::default();
                    }
                });
                ui.end_row();

                field_label(ui, "Playback mode");
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    for mode in [
                        PlaybackMode::StopPrevious,
                        PlaybackMode::Overlap,
                        PlaybackMode::Loop,
                        PlaybackMode::Queue,
                    ] {
                        if theme::choice_button(
                            ui,
                            playback_mode_label(mode),
                            playback_mode == mode,
                        )
                        .clicked()
                        {
                            playback_mode = mode;
                        }
                    }
                });
                ui.end_row();
            });

        if new_edit != edit_snapshot && index < self.edits.len() {
            self.edits[index] = new_edit;
        }
        if playback_mode != self.playback_mode {
            self.playback_mode = playback_mode;
        }
        if close_requested {
            self.close_clip_editor();
        }
    }
}

fn category_row(ui: &mut egui::Ui, selected: bool, label: &str) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 30.0), Sense::click());
    let fill = if selected {
        colors::ACTIVE
    } else if response.hovered() {
        colors::INTERACTIVE
    } else {
        Color32::TRANSPARENT
    };
    if fill != Color32::TRANSPARENT {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(theme::RADIUS), fill);
    }
    let galley = ui.painter().layout_no_wrap(
        label.to_string(),
        FontId::proportional(13.0),
        colors::TEXT,
    );
    let text_color = if selected || response.hovered() {
        colors::TEXT
    } else {
        colors::TEXT_SECONDARY
    };
    ui.painter().galley_with_override_text_color(
        egui::pos2(
            rect.left() + 8.0,
            rect.center().y - galley.size().y / 2.0,
        ),
        galley,
        text_color,
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
}

fn empty_state(ui: &mut egui::Ui, title: &str, detail: &str) {
    ui.add_space(56.0);
    ui.vertical_centered(|ui| {
        ui.label(
            RichText::new(title)
                .font(theme::bold_font(15.0))
                .color(colors::TEXT),
        );
        ui.add_space(4.0);
        ui.label(RichText::new(detail).color(colors::TEXT_SECONDARY));
    });
}

fn sound_table_header(ui: &mut egui::Ui, width: f32) {
    let height = 30.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let columns = sound_columns(rect);
    let painter = ui.painter();
    let font = FontId::proportional(11.5);
    let color = colors::TEXT_SECONDARY;
    painter.text(
        egui::pos2(columns.number.right(), rect.center().y),
        Align2::RIGHT_CENTER,
        "#",
        font.clone(),
        color,
    );
    painter.text(
        egui::pos2(columns.name.left(), rect.center().y),
        Align2::LEFT_CENTER,
        "Name",
        font.clone(),
        color,
    );
    painter.text(
        egui::pos2(columns.duration.right(), rect.center().y),
        Align2::RIGHT_CENTER,
        "Duration",
        font.clone(),
        color,
    );
    painter.text(
        egui::pos2(columns.hotkey.left(), rect.center().y),
        Align2::LEFT_CENTER,
        "Hotkey",
        font.clone(),
        color,
    );
    painter.text(
        egui::pos2(columns.gain.right(), rect.center().y),
        Align2::RIGHT_CENTER,
        "Gain",
        font.clone(),
        color,
    );
    painter.text(
        columns.play.center(),
        Align2::CENTER_CENTER,
        "Play",
        font.clone(),
        color,
    );
    painter.text(
        columns.edit.center(),
        Align2::CENTER_CENTER,
        "Edit",
        font,
        color,
    );
    painter.hline(
        rect.x_range().shrink(8.0),
        rect.bottom() - 0.5,
        Stroke::new(1.0, colors::HAIRLINE),
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_sound_row(
    ui: &mut egui::Ui,
    width: f32,
    number: usize,
    title: &str,
    duration: &str,
    hotkey: &str,
    gain: f32,
    active: bool,
    selected: bool,
) -> Option<RowAction> {
    let (rect, row_response) = ui.allocate_exact_size(
        Vec2::new(width, theme::TABLE_ROW_HEIGHT),
        Sense::hover(),
    );
    let hovered = ui
        .ctx()
        .pointer_hover_pos()
        .is_some_and(|pos| rect.contains(pos));
    let painter = ui.painter();
    if active || selected || hovered {
        painter.rect_filled(rect, CornerRadius::same(0), colors::RAISED);
    }
    if active {
        let bar = Rect::from_min_max(
            egui::pos2(rect.left(), rect.top() + 5.0),
            egui::pos2(rect.left() + 2.0, rect.bottom() - 5.0),
        );
        painter.rect_filled(bar, CornerRadius::same(1), colors::ACCENT);
    }
    painter.hline(
        rect.x_range().shrink(8.0),
        rect.bottom() - 0.5,
        Stroke::new(1.0, colors::HAIRLINE.gamma_multiply(0.6)),
    );

    let columns = sound_columns(rect);
    let mono = FontId::monospace(12.0);
    painter.text(
        egui::pos2(columns.number.right(), rect.center().y),
        Align2::RIGHT_CENTER,
        number.to_string(),
        mono.clone(),
        colors::TEXT_SECONDARY,
    );
    painter.text(
        egui::pos2(columns.duration.right(), rect.center().y),
        Align2::RIGHT_CENTER,
        duration,
        mono.clone(),
        colors::TEXT_SECONDARY,
    );
    painter.text(
        egui::pos2(columns.hotkey.left(), rect.center().y),
        Align2::LEFT_CENTER,
        hotkey,
        mono.clone(),
        colors::TEXT_SECONDARY,
    );
    painter.text(
        egui::pos2(columns.gain.right(), rect.center().y),
        Align2::RIGHT_CENTER,
        format!("{gain:+.1} dB"),
        mono,
        colors::TEXT_SECONDARY,
    );

    let name_response = ui
        .scope_builder(
            egui::UiBuilder::new()
                .max_rect(columns.name.shrink2(Vec2::new(0.0, 2.0)))
                .layout(Layout::left_to_right(Align::Center)),
            |ui| {
                ui.add(
                    egui::Label::new(RichText::new(title).color(colors::TEXT))
                        .truncate()
                        .sense(Sense::click()),
                )
            },
        )
        .inner;

    let mut action = None;
    row_response.container_context_menu(|ui| {
        if ui.button("Bind to Stream Deck Key...").clicked() {
            action = Some(RowAction::BindToDeck);
            ui.close();
        }
        if ui.button("Play").clicked() {
            action = Some(RowAction::Play);
            ui.close();
        }
        if ui.button("Edit Clip").clicked() {
            action = Some(RowAction::Edit);
            ui.close();
        }
    });
    if name_response.clicked() {
        action = Some(RowAction::Select);
    }
    if theme::button_in_rect(
        ui,
        columns.play,
        ("sound_row_play", number),
        "Play",
        ButtonKind::Secondary,
        true,
    )
    .clicked()
    {
        action = Some(RowAction::Play);
    }
    if theme::button_in_rect(
        ui,
        columns.edit,
        ("sound_row_edit", number),
        "Edit",
        ButtonKind::Secondary,
        true,
    )
    .clicked()
    {
        action = Some(RowAction::Edit);
    }
    action
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Event, Modifiers, PointerButton, Pos2, RawInput};

    struct RowHarness {
        ctx: egui::Context,
        screen: Rect,
        row_rects: Vec<Rect>,
        row_width: f32,
        actions: Vec<Option<RowAction>>,
    }

    impl RowHarness {
        fn new(rows: usize, row_width: f32) -> Self {
            let ctx = egui::Context::default();
            theme::apply(&ctx);
            let screen = Rect::from_min_size(
                egui::Pos2::ZERO,
                Vec2::new(row_width + 40.0, 400.0),
            );
            let row_rects = (0..rows)
                .map(|row| {
                    Rect::from_min_size(
                        egui::pos2(0.0, row as f32 * theme::TABLE_ROW_HEIGHT),
                        Vec2::new(row_width, theme::TABLE_ROW_HEIGHT),
                    )
                })
                .collect();
            Self {
                ctx,
                screen,
                row_rects,
                row_width,
                actions: vec![None; rows],
            }
        }

        fn render(&mut self, events: Vec<Event>) {
            self.actions.fill(None);
            let input = RawInput {
                screen_rect: Some(self.screen),
                events,
                ..Default::default()
            };
            let row_rects = &self.row_rects;
            let row_width = self.row_width;
            let actions = &mut self.actions;
            let mut output = self.ctx.run_ui(input, |ui| {
                for (row, row_rect) in row_rects.iter().enumerate() {
                    actions[row] = ui
                        .scope_builder(
                            egui::UiBuilder::new()
                                .max_rect(*row_rect)
                                .layout(Layout::top_down(Align::Min)),
                            |ui| {
                                draw_sound_row(
                                    ui,
                                    row_width,
                                    row + 1,
                                    &format!("Sound {}", row + 1),
                                    "0:05",
                                    "",
                                    0.0,
                                    false,
                                    false,
                                )
                            },
                        )
                        .inner;
                }
            });
            output.textures_delta.clear();
        }

        fn click(&mut self, pos: Pos2) -> Vec<Option<RowAction>> {
            self.click_with(pos, PointerButton::Primary)
        }

        fn click_with(&mut self, pos: Pos2, button: PointerButton) -> Vec<Option<RowAction>> {
            self.render(Vec::new());
            self.render(vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button,
                    pressed: true,
                    modifiers: Modifiers::default(),
                },
            ]);
            self.render(vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button,
                    pressed: false,
                    modifiers: Modifiers::default(),
                },
            ]);
            self.actions.clone()
        }
    }

    #[test]
    fn soundboard_row_play_and_edit_buttons_fire_distinct_actions() {
        let mut harness = RowHarness::new(2, 760.0);
        for row in 0..2 {
            let columns = sound_columns(harness.row_rects[row]);
            let play_actions = harness.click(columns.play.center());
            assert_eq!(
                play_actions[row],
                Some(RowAction::Play),
                "row {row} Play click, all actions: {play_actions:?}"
            );
            let edit_actions = harness.click(columns.edit.center());
            assert_eq!(
                edit_actions[row],
                Some(RowAction::Edit),
                "row {row} Edit click, all actions: {edit_actions:?}"
            );
        }
    }

    #[test]
    fn soundboard_row_right_click_menu_fires_bind_to_deck() {
        let mut harness = RowHarness::new(1, 760.0);
        let row_rect = harness.row_rects[0];
        let columns = sound_columns(row_rect);
        harness.click_with(row_rect.center(), PointerButton::Secondary);
        harness.render(Vec::new());
        let all_rects = harness.ctx.interactive_rects_last_pass();
        let mut menu_rects: Vec<Rect> = all_rects
            .iter()
            .copied()
            .filter(|rect| {
                rect.width() > 80.0
                    && rect.height() < 60.0
                    && !rect.contains(columns.play.center())
                    && !rect.contains(columns.edit.center())
            })
            .collect();
        menu_rects.sort_by(|a, b| a.top().total_cmp(&b.top()));
        assert_eq!(
            menu_rects.len(),
            3,
            "right-clicking a sound row opens its 3-item context menu; rects: {all_rects:?}"
        );
        let bind_actions = harness.click(menu_rects[0].center());
        assert_eq!(
            bind_actions[0],
            Some(RowAction::BindToDeck),
            "first context menu item opens the bind modal, all actions: {bind_actions:?}"
        );
    }
}
