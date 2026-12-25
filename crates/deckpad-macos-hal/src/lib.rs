//! macOS CoreAudio `AudioServerPlugIn` (HAL virtual microphone driver).
//!
//! Exposes a `DeckPad Virtual Mic` capture device backed by shared memory from `deckpad-daemon`.
//! Scheduled for Phase 5.

/// Identifier for the virtual CoreAudio HAL plugin bundle.
pub const HAL_BUNDLE_ID: &str = "dev.deckpad.VirtualMicDriver";
