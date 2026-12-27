//! Native `egui` (`eframe`) desktop GUI client for DeckPad.

pub mod app;
pub mod ipc_client;
pub mod plugin_panel;
pub mod recorder_panel;
pub mod theme;
pub mod tray;
pub mod waveform_editor;

pub use app::{DeckModel, DeckPadApp, NormalizeUnit, ViewTab};
pub use ipc_client::IpcClient;
pub use plugin_panel::{PluginPanelAction, PluginPanelState};
pub use recorder_panel::{RecorderPanelState, RecorderPhase, RecorderUiAction};
pub use tray::{TrayAction, TrayController, TrayMenuIds};
pub use waveform_editor::{TrimHandle, WaveformEditorAction, WaveformEditorState};
