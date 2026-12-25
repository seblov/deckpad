//! Windows Audio Processing Object (APO) for direct microphone audio injection.
//!
//! Design & COM/FX registration details will be populated from `docs/re/win-apo.md`
//! after Phase 1 reverse engineering on Windows.

/// Shared-memory header layout placeholder for lock-free audio transport between
/// `deckpad-daemon` and the APO DLL loaded inside `audiodg.exe`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct ApoSharedHeader {
    pub magic: u32,
    pub version: u32,
    pub sample_rate: u32,
    pub channels: u16,
    pub mute_mic: u16,
    pub write_pos: u64,
    pub read_pos: u64,
}

pub const APO_MAGIC: u32 = u32::from_le_bytes(*b"DKPD");
