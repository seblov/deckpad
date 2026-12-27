//! Clean-room Windows Audio Processing Object (APO) core for DeckPad.
//!
//! Provides the shared-memory transport protocol, the real-time-safe mixing
//! processor, and pure registry planning for COM/APO/endpoint registration.
//! All identifiers are DeckPad-owned; no Soundpad/UniteFx GUIDs or registry
//! paths are reused.

#![deny(unsafe_code)]

pub mod apo_object;
pub mod com;
pub mod processor;
pub mod protocol;
pub mod registry;
pub mod shm;

pub use apo_object::apo_mapping_name;
pub use com::{
    DllCanUnloadNow, DllGetClassObject, DllRegisterServer, DllUnregisterServer,
    register_server_with, unregister_server_with,
};
pub use processor::{
    ApoProcessor, BufferFlag, MAX_MIC_AMP_DB, SOFT_CLIP_KNEE, mic_gain_from_db, soft_clip,
};
pub use protocol::{
    APO_ABI_VERSION, APO_MAGIC, ApoError, ApoRingBuffer, ApoRingStorage, ApoSharedHeader,
    FLAG_ACTIVE, FLAG_BLOCK_VOICE,
};
pub use registry::*;
pub use shm::{SharedApoMapping, ShmError};

/// Fresh DeckPad-owned APO COM class CLSID.
pub const DECKPAD_APO_CLSID: &str = "{A7E4C2D9-3B58-4F16-8D2A-6C9E1F5B7A30}";

/// Clean-room APO metadata.
pub const DECKPAD_APO_FRIENDLY_NAME: &str = "DeckPad APO";
pub const DECKPAD_APO_COPYRIGHT: &str = "Copyright (C) 2026 DeckPad";
pub const DECKPAD_APO_VERSION_MAJOR: u32 = 1;
pub const DECKPAD_APO_VERSION_MINOR: u32 = 0;

/// `APO_FLAG_DEFAULT` (`SAMPLESPERFRAME | FRAMESPERSECOND | BITSPERSAMPLE` must match).
pub const DECKPAD_APO_FLAGS: u32 = 0x0000_000E;
pub const DECKPAD_APO_MAX_INSTANCES: u32 = u32::MAX;

/// DeckPad service configuration key (replaces the vendor-specific key).
pub const DECKPAD_APO_CONFIG_KEY: &str = r"HKLM\SOFTWARE\DeckPad\Apo";
pub const DECKPAD_APO_BACKUP_ROOT: &str = r"HKLM\SOFTWARE\DeckPad\Apo\Backup\Endpoints";

/// Standard Windows APO interface IIDs (OS-defined ABI, not vendor GUIDs).
pub const IID_IUNKNOWN: &str = "{00000000-0000-0000-C000-000000000046}";
pub const IID_ICLASSFACTORY: &str = "{00000001-0000-0000-C000-000000000046}";
pub const IID_IAUDIOPROCESSINGOBJECT: &str = "{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}";
pub const IID_IAUDIOPROCESSINGOBJECTRT: &str = "{9E1D6A6D-DDBC-4E95-A4C7-AD64BA37846C}";
pub const IID_IAUDIOPROCESSINGOBJECTCONFIGURATION: &str = "{0E5ED805-ABA6-49C3-8F9A-2B8C889C4FA8}";
pub const IID_IAUDIOSYSTEMEFFECTS: &str = "{5FA00F27-ADD6-499A-8A9D-6B98521FA75B}";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deckpad_identifiers_do_not_reuse_soundpad_guids() {
        assert_eq!(DECKPAD_APO_CLSID, "{A7E4C2D9-3B58-4F16-8D2A-6C9E1F5B7A30}");
        assert_ne!(DECKPAD_APO_CLSID, "{27384E53-9860-0AC3-9519-C60EBCAA2C71}");
        assert_ne!(DECKPAD_APO_CLSID, "{27384E53-9860-0AC1-9519-C60EBCAA2C71}");
        assert_ne!(DECKPAD_APO_CLSID, "{27384E53-9860-0AC2-9519-C60EBCAA2C71}");
        assert!(DECKPAD_APO_CONFIG_KEY.starts_with(r"HKLM\SOFTWARE\DeckPad\"));
        assert_eq!(DECKPAD_APO_FLAGS & 0x1, 0, "APO_FLAG_INPLACE must be clear");
        assert_eq!(DECKPAD_APO_FLAGS & 0x10, 0, "APO_FLAG_MIXER must be clear");
    }
}
