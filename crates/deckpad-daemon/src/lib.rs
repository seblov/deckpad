//! Headless DeckPad daemon runtime: shared state, native IPC, and Soundpad
//! Remote Control compatibility.

pub mod actions_exec;
pub mod deck_hw;
pub mod global_hotkeys;
pub mod hotkeys;
pub mod ipc_server;
pub mod obs;
pub mod plugin_bridge;
pub mod ptt;
pub mod remote_control;
pub mod state;
#[cfg(windows)]
pub(crate) mod win_input;
