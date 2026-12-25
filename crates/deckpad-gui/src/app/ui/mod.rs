//! Tabbed workspace rendering for DeckPad: top bar, Soundboard, Stream Deck, Settings.

mod deck;
mod settings;
mod soundboard;

use crate::app::{DAEMON_STATUS_POLL_INTERVAL, DeckPadApp, ViewTab};
use crate::theme::{self, ButtonKind, colors};
use eframe::egui::{
    self, Align, Layout, Margin, RichText, Sense, Stroke, Vec2,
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

pub(super) fn hairline(ui: &mut egui::Ui) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 1.0), Sense::hover());
    ui.painter().hline(
        rect.x_range(),
        rect.center().y,
        Stroke::new(1.0, colors::HAIRLINE),
    );
}

impl DeckPadApp {
    /// Render the full workspace into `ui`: top bar plus only the active tab.
    pub fn ui_root(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let now = Instant::now();
        self.tick(now);
        if self.has_activity() {
            ctx.request_repaint_after(Duration::from_millis(33));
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
                if theme::button(ui, "Reconnect", ButtonKind::Secondary, true).clicked() {
                    self.reconnect_daemon();
                }
                let (status, color, tooltip) = if self.ipc.is_connected() {
                    let backend = if self.backend_name.is_empty() {
                        "daemon"
                    } else {
                        self.backend_name.as_str()
                    };
                    (
                        format!("Connected · {backend}"),
                        colors::CONNECTED,
                        format!("Connected to deckpad-daemon at {}", self.ipc.endpoint()),
                    )
                } else {
                    let tooltip = match self.ipc.last_error() {
                        Some(err) => format!("Standalone mode — {err}"),
                        None => "Standalone mode — start deckpad-daemon and press Reconnect"
                            .to_string(),
                    };
                    ("Standalone".to_string(), colors::WARNING, tooltip)
                };
                ui.add(
                    egui::Label::new(
                        RichText::new(status)
                            .size(12.5)
                            .color(color),
                    )
                    .truncate(),
                )
                .on_hover_text(tooltip);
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
