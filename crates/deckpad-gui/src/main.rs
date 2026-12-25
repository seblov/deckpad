//! Native `egui` (`eframe`) desktop GUI client for DeckPad.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use deckpad_gui::app::{APP_TITLE, DeckPadApp};
use eframe::egui;

fn main() -> eframe::Result {
    let _ = tracing_subscriber::fmt().try_init();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1360.0, 860.0])
            .with_min_inner_size([980.0, 620.0])
            .with_title(APP_TITLE),
        ..Default::default()
    };
    eframe::run_native(
        APP_TITLE,
        options,
        Box::new(|cc| Ok(Box::new(DeckPadApp::new(cc)))),
    )
}
