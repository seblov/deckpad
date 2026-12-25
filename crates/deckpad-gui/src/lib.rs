//! Native `egui` (`eframe`) desktop GUI client for DeckPad.

pub mod app;
pub mod ipc_client;
pub mod theme;

pub use app::{DeckModel, DeckPadApp, NormalizeUnit, ViewTab};
pub use ipc_client::IpcClient;
