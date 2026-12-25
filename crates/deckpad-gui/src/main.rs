//! Native `egui` (`eframe`) desktop GUI client for `deckpad-daemon`.
//!
//! `eframe` / `egui` and system-tray crates will be added in Phase 4 once the daemon IPC
//! and audio/Stream Deck engines are wired up.

use anyhow::Result;
use deckpad_core::config::AppConfig;
use tracing::info;

fn main() -> Result<()> {
    tracing_subscriber::fmt().init();
    let config = AppConfig::default();
    info!(
        routing = ?config.audio.default_routing,
        "deckpad-gui initialized (baseline scaffold; egui UI scheduled for Phase 4)"
    );
    Ok(())
}
