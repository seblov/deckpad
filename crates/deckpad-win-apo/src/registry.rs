//! Pure data/planning for Windows APO COM registration and endpoint FX setup.
//!
//! Nothing in this module reads or writes the live registry; plans are plain
//! values a privileged helper can execute and tests can inspect.

use crate::{
    DECKPAD_APO_CLSID, DECKPAD_APO_CONFIG_KEY, DECKPAD_APO_COPYRIGHT, DECKPAD_APO_FLAGS,
    DECKPAD_APO_FRIENDLY_NAME, DECKPAD_APO_MAX_INSTANCES, DECKPAD_APO_VERSION_MAJOR,
    DECKPAD_APO_VERSION_MINOR, IID_IAUDIOPROCESSINGOBJECT,
};

pub const APO_CLASS_ROOT: &str = r"HKCR\AudioEngine\AudioProcessingObjects";
pub const COM_CLSID_ROOT: &str = r"HKLM\Software\Classes\CLSID";
pub const MMDEVICES_CAPTURE_ROOT: &str =
    r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture";
pub const DECKPAD_APO_BACKUP_ROOT: &str = r"HKLM\SOFTWARE\DeckPad\Apo\Backup\Endpoints";
pub const ORIGINAL_APO_VALUE_NAME: &str = "Original-Apo";

pub const DEFAULT_APO_CLASS_DESCRIPTION: &str = "DeckPad APO Class";
pub const DEFAULT_THREADING_MODEL: &str = "Both";

/// FX CLSID / metadata property keys (`PKEY_FX_*`).
pub const PKEY_FX_ASSOCIATION: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},0";
pub const PKEY_FX_PRE_MIX_EFFECT_CLSID: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},1";
pub const PKEY_FX_POST_MIX_EFFECT_CLSID: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},2";
pub const PKEY_FX_USER_INTERFACE_CLSID: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},3";
pub const PKEY_FX_FRIENDLY_NAME: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},4";
pub const PKEY_FX_STREAM_EFFECT_CLSID: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},5";
pub const PKEY_FX_MODE_EFFECT_CLSID: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},6";
pub const PKEY_FX_ENDPOINT_EFFECT_CLSID: &str = "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},7";

/// Processing-mode support lists (`PKEY_*_ProcessingModes_Supported_For_Streaming`).
pub const PKEY_SFX_PROCESSING_MODES_SUPPORTED_FOR_STREAMING: &str =
    "{d3993a3f-99c2-4402-b5ec-a92a0367664b},5";
pub const PKEY_MFX_PROCESSING_MODES_SUPPORTED_FOR_STREAMING: &str =
    "{d3993a3f-99c2-4402-b5ec-a92a0367664b},6";
pub const PKEY_EFX_PROCESSING_MODES_SUPPORTED_FOR_STREAMING: &str =
    "{d3993a3f-99c2-4402-b5ec-a92a0367664b},7";

pub const PKEY_AUDIOENDPOINT_GUID: &str = "{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},4";
pub const PKEY_AUDIOENDPOINT_DISABLE_SYSFX: &str = "{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5";

pub const AUDIO_SIGNALPROCESSINGMODE_DEFAULT: &str = "{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}";
pub const AUDIO_SIGNALPROCESSINGMODE_RAW: &str = "{9E90EA20-B493-4FD1-A1A8-7E1361A956CF}";

const BACKUP_ENDPOINT_GUID: &str = "EndpointGuid";
const BACKUP_MODE: &str = "Mode";
const BACKUP_APPLIED_CLSID: &str = "Applied-Clsid";
const BACKUP_ORIGINAL_FRIENDLY_NAME: &str = "Original-FriendlyName";
const BACKUP_ORIGINAL_PROCESSING_MODES: &str = "Original-ProcessingModes";
const BACKUP_ORIGINAL_DISABLE_SYSFX: &str = "Original-DisableSysFx";

/// Registry value data types used by the plans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegValue {
    Sz(String),
    MultiSz(Vec<String>),
    Dword(u32),
}

impl RegValue {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::Sz(_) => "REG_SZ",
            Self::MultiSz(_) => "REG_MULTI_SZ",
            Self::Dword(_) => "REG_DWORD",
        }
    }
}

/// One registry mutation. `DeleteKey` is recursive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegOp {
    SetValue {
        key: String,
        name: String,
        value: RegValue,
    },
    DeleteValue {
        key: String,
        name: String,
    },
    DeleteKey {
        key: String,
    },
}

/// Endpoint effect slot DeckPad attaches to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FxMode {
    /// Stream effect (SFX).
    Sfx,
    /// Mode effect (MFX).
    Mfx,
    /// Endpoint effect (EFX).
    Efx,
}

impl FxMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sfx => "sfx",
            Self::Mfx => "mfx",
            Self::Efx => "efx",
        }
    }

    pub fn clsid_value_name(self) -> &'static str {
        match self {
            Self::Sfx => PKEY_FX_STREAM_EFFECT_CLSID,
            Self::Mfx => PKEY_FX_MODE_EFFECT_CLSID,
            Self::Efx => PKEY_FX_ENDPOINT_EFFECT_CLSID,
        }
    }

    pub fn processing_modes_value_name(self) -> &'static str {
        match self {
            Self::Sfx => PKEY_SFX_PROCESSING_MODES_SUPPORTED_FOR_STREAMING,
            Self::Mfx => PKEY_MFX_PROCESSING_MODES_SUPPORTED_FOR_STREAMING,
            Self::Efx => PKEY_EFX_PROCESSING_MODES_SUPPORTED_FOR_STREAMING,
        }
    }
}

/// Pre-existing endpoint values captured before DeckPad's FX plan is applied.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EndpointFxSnapshot {
    /// Existing effect CLSID in the slot DeckPad will occupy (cascaded APO).
    pub original_apo_clsid: Option<String>,
    pub friendly_name: Option<String>,
    pub processing_modes: Option<Vec<String>>,
    pub disable_sys_fx: Option<u32>,
}

/// Clean-room APO registration descriptor and plan generator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApoRegistrationSpec {
    pub clsid: String,
    pub dll_path: String,
    pub friendly_name: String,
    pub copyright: String,
    pub major_version: u32,
    pub minor_version: u32,
    pub config_key: String,
}

impl ApoRegistrationSpec {
    pub fn new(dll_path: impl Into<String>) -> Self {
        Self {
            clsid: DECKPAD_APO_CLSID.to_string(),
            dll_path: dll_path.into(),
            friendly_name: DECKPAD_APO_FRIENDLY_NAME.to_string(),
            copyright: DECKPAD_APO_COPYRIGHT.to_string(),
            major_version: DECKPAD_APO_VERSION_MAJOR,
            minor_version: DECKPAD_APO_VERSION_MINOR,
            config_key: DECKPAD_APO_CONFIG_KEY.to_string(),
        }
    }

    /// `HKCR\AudioEngine\AudioProcessingObjects\{CLSID}`.
    pub fn class_key(&self) -> String {
        format!(r"{APO_CLASS_ROOT}\{}", self.clsid)
    }

    /// `HKLM\Software\Classes\CLSID\{CLSID}`.
    pub fn com_key(&self) -> String {
        format!(r"{COM_CLSID_ROOT}\{}", self.clsid)
    }

    /// Values for the APO class key (`DllRegisterServer` contract).
    pub fn class_registration_ops(&self) -> Vec<RegOp> {
        let key = self.class_key();
        vec![
            set(
                &key,
                "FriendlyName",
                RegValue::Sz(self.friendly_name.clone()),
            ),
            set(&key, "Copyright", RegValue::Sz(self.copyright.clone())),
            set(&key, "MajorVersion", RegValue::Dword(self.major_version)),
            set(&key, "MinorVersion", RegValue::Dword(self.minor_version)),
            set(&key, "Flags", RegValue::Dword(DECKPAD_APO_FLAGS)),
            set(&key, "MinInputConnections", RegValue::Dword(1)),
            set(&key, "MaxInputConnections", RegValue::Dword(1)),
            set(&key, "MinOutputConnections", RegValue::Dword(1)),
            set(&key, "MaxOutputConnections", RegValue::Dword(1)),
            set(
                &key,
                "MaxInstances",
                RegValue::Dword(DECKPAD_APO_MAX_INSTANCES),
            ),
            set(&key, "NumAPOInterfaces", RegValue::Dword(1)),
            set(
                &key,
                "APOInterface0",
                RegValue::Sz(IID_IAUDIOPROCESSINGOBJECT.to_string()),
            ),
        ]
    }

    /// COM in-proc server entries (`CLSID` default name + `InprocServer32`).
    pub fn com_server_ops(&self) -> Vec<RegOp> {
        let com_key = self.com_key();
        let inproc_key = format!(r"{com_key}\InprocServer32");
        vec![
            set(
                &com_key,
                "",
                RegValue::Sz(DEFAULT_APO_CLASS_DESCRIPTION.to_string()),
            ),
            set(&inproc_key, "", RegValue::Sz(self.dll_path.clone())),
            set(
                &inproc_key,
                "ThreadingModel",
                RegValue::Sz(DEFAULT_THREADING_MODEL.to_string()),
            ),
        ]
    }

    /// Complete install plan: APO class key plus COM server key values.
    pub fn registration_ops(&self) -> Vec<RegOp> {
        let mut ops = self.class_registration_ops();
        ops.extend(self.com_server_ops());
        ops
    }

    /// Complete uninstall plan: removes only DeckPad-owned keys.
    pub fn unregistration_ops(&self) -> Vec<RegOp> {
        vec![del_key(&self.class_key()), del_key(&self.com_key())]
    }

    /// Builds backup, apply and restore plans for one capture endpoint.
    ///
    /// Execute `plan.backup_ops` first, then `plan.apply_ops`; run
    /// `plan.restore_ops` on uninstall.
    pub fn endpoint_fx_plan(
        &self,
        endpoint_guid: &str,
        mode: FxMode,
        snapshot: &EndpointFxSnapshot,
    ) -> EndpointFxPlan {
        let guid = normalize_guid(endpoint_guid);
        let capture_key = format!(r"{MMDEVICES_CAPTURE_ROOT}\{guid}");
        let fx_key = format!(r"{capture_key}\FxProperties");
        let properties_key = format!(r"{capture_key}\Properties");
        let backup_key = format!(r"{}\Backup\Endpoints\{guid}", self.config_key);
        let clsid_pkey = mode.clsid_value_name();
        let modes_pkey = mode.processing_modes_value_name();

        let mut backup_ops = vec![
            set(
                &backup_key,
                BACKUP_ENDPOINT_GUID,
                RegValue::Sz(guid.clone()),
            ),
            set(
                &backup_key,
                BACKUP_MODE,
                RegValue::Sz(mode.as_str().to_string()),
            ),
            set(
                &backup_key,
                BACKUP_APPLIED_CLSID,
                RegValue::Sz(self.clsid.clone()),
            ),
        ];
        if let Some(original) = &snapshot.original_apo_clsid {
            backup_ops.push(set(
                &backup_key,
                ORIGINAL_APO_VALUE_NAME,
                RegValue::Sz(original.clone()),
            ));
        }
        if let Some(friendly) = &snapshot.friendly_name {
            backup_ops.push(set(
                &backup_key,
                BACKUP_ORIGINAL_FRIENDLY_NAME,
                RegValue::Sz(friendly.clone()),
            ));
        }
        if let Some(modes) = &snapshot.processing_modes {
            backup_ops.push(set(
                &backup_key,
                BACKUP_ORIGINAL_PROCESSING_MODES,
                RegValue::MultiSz(modes.clone()),
            ));
        }
        if let Some(disable) = snapshot.disable_sys_fx {
            backup_ops.push(set(
                &backup_key,
                BACKUP_ORIGINAL_DISABLE_SYSFX,
                RegValue::Dword(disable),
            ));
        }

        let mut apply_ops = vec![
            set(
                &fx_key,
                PKEY_FX_FRIENDLY_NAME,
                RegValue::Sz(self.friendly_name.clone()),
            ),
            set(&fx_key, clsid_pkey, RegValue::Sz(self.clsid.clone())),
            set(
                &fx_key,
                modes_pkey,
                RegValue::MultiSz(vec![AUDIO_SIGNALPROCESSINGMODE_DEFAULT.to_string()]),
            ),
            set(
                &properties_key,
                PKEY_AUDIOENDPOINT_DISABLE_SYSFX,
                RegValue::Dword(0),
            ),
        ];
        match &snapshot.original_apo_clsid {
            Some(original) => apply_ops.push(set(
                &self.config_key,
                ORIGINAL_APO_VALUE_NAME,
                RegValue::Sz(original.clone()),
            )),
            None => apply_ops.push(del_value(&self.config_key, ORIGINAL_APO_VALUE_NAME)),
        }

        let mut restore_ops = Vec::new();
        restore_or_delete(
            &mut restore_ops,
            &fx_key,
            clsid_pkey,
            snapshot.original_apo_clsid.clone().map(RegValue::Sz),
        );
        restore_or_delete(
            &mut restore_ops,
            &fx_key,
            PKEY_FX_FRIENDLY_NAME,
            snapshot.friendly_name.clone().map(RegValue::Sz),
        );
        restore_or_delete(
            &mut restore_ops,
            &fx_key,
            modes_pkey,
            snapshot.processing_modes.clone().map(RegValue::MultiSz),
        );
        restore_or_delete(
            &mut restore_ops,
            &properties_key,
            PKEY_AUDIOENDPOINT_DISABLE_SYSFX,
            snapshot.disable_sys_fx.map(RegValue::Dword),
        );
        restore_ops.push(del_value(&self.config_key, ORIGINAL_APO_VALUE_NAME));
        restore_ops.push(del_key(&backup_key));

        EndpointFxPlan {
            endpoint_guid: guid,
            mode,
            fx_key,
            properties_key,
            backup_key,
            original_apo_clsid: snapshot.original_apo_clsid.clone(),
            backup_ops,
            apply_ops,
            restore_ops,
        }
    }
}

/// Backup/apply/restore plan for one capture endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointFxPlan {
    pub endpoint_guid: String,
    pub mode: FxMode,
    pub fx_key: String,
    pub properties_key: String,
    pub backup_key: String,
    pub original_apo_clsid: Option<String>,
    pub backup_ops: Vec<RegOp>,
    pub apply_ops: Vec<RegOp>,
    pub restore_ops: Vec<RegOp>,
}

fn normalize_guid(endpoint_guid: &str) -> String {
    let trimmed = endpoint_guid.trim();
    let inner = trimmed.strip_prefix('{').unwrap_or(trimmed);
    let inner = inner.strip_suffix('}').unwrap_or(inner);
    format!("{{{inner}}}")
}

fn set(key: &str, name: &str, value: RegValue) -> RegOp {
    RegOp::SetValue {
        key: key.to_string(),
        name: name.to_string(),
        value,
    }
}

fn del_value(key: &str, name: &str) -> RegOp {
    RegOp::DeleteValue {
        key: key.to_string(),
        name: name.to_string(),
    }
}

fn del_key(key: &str) -> RegOp {
    RegOp::DeleteKey {
        key: key.to_string(),
    }
}

fn restore_or_delete(ops: &mut Vec<RegOp>, key: &str, name: &str, original: Option<RegValue>) {
    match original {
        Some(value) => ops.push(set(key, name, value)),
        None => ops.push(del_value(key, name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DLL_PATH: &str = r"C:\Program Files\DeckPad\deckpad-win-apo.dll";
    const ENDPOINT: &str = "{0CF4C9E2-514C-4388-9A40-F309900B673D}";
    const VENDOR_CLSID: &str = "{11111111-2222-3333-4444-555555555555}";

    fn find_set<'a>(ops: &'a [RegOp], key: &str, name: &str) -> Option<&'a RegValue> {
        ops.iter().find_map(|op| match op {
            RegOp::SetValue {
                key: op_key,
                name: op_name,
                value,
            } if op_key == key && op_name == name => Some(value),
            _ => None,
        })
    }

    fn count_sets(ops: &[RegOp]) -> usize {
        ops.iter()
            .filter(|op| matches!(op, RegOp::SetValue { .. }))
            .count()
    }

    #[test]
    fn class_registration_matches_apo_reg_properties() {
        let spec = ApoRegistrationSpec::new(DLL_PATH);
        assert_eq!(
            spec.class_key(),
            r"HKCR\AudioEngine\AudioProcessingObjects\{A7E4C2D9-3B58-4F16-8D2A-6C9E1F5B7A30}"
        );
        let expected = [
            ("FriendlyName", RegValue::Sz("DeckPad APO".into())),
            (
                "Copyright",
                RegValue::Sz("Copyright (C) 2026 DeckPad".into()),
            ),
            ("MajorVersion", RegValue::Dword(1)),
            ("MinorVersion", RegValue::Dword(0)),
            ("Flags", RegValue::Dword(0x0000_000E)),
            ("MinInputConnections", RegValue::Dword(1)),
            ("MaxInputConnections", RegValue::Dword(1)),
            ("MinOutputConnections", RegValue::Dword(1)),
            ("MaxOutputConnections", RegValue::Dword(1)),
            ("MaxInstances", RegValue::Dword(u32::MAX)),
            ("NumAPOInterfaces", RegValue::Dword(1)),
            (
                "APOInterface0",
                RegValue::Sz("{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}".into()),
            ),
        ];
        let ops = spec.class_registration_ops();
        assert_eq!(ops.len(), expected.len());
        for (op, (name, value)) in ops.iter().zip(expected) {
            assert_eq!(
                op,
                &RegOp::SetValue {
                    key: spec.class_key(),
                    name: name.to_string(),
                    value,
                }
            );
        }
        assert_eq!(RegValue::Sz(String::new()).kind_name(), "REG_SZ");
        assert_eq!(RegValue::MultiSz(Vec::new()).kind_name(), "REG_MULTI_SZ");
        assert_eq!(RegValue::Dword(0).kind_name(), "REG_DWORD");
    }

    #[test]
    fn com_server_registration_and_unregistration() {
        let spec = ApoRegistrationSpec::new(DLL_PATH);
        let com_key = format!(r"HKLM\Software\Classes\CLSID\{DECKPAD_APO_CLSID}");
        let inproc_key = format!(r"{com_key}\InprocServer32");
        let ops = spec.com_server_ops();
        assert_eq!(
            ops,
            vec![
                RegOp::SetValue {
                    key: com_key.clone(),
                    name: String::new(),
                    value: RegValue::Sz("DeckPad APO Class".into()),
                },
                RegOp::SetValue {
                    key: inproc_key.clone(),
                    name: String::new(),
                    value: RegValue::Sz(DLL_PATH.into()),
                },
                RegOp::SetValue {
                    key: inproc_key,
                    name: "ThreadingModel".into(),
                    value: RegValue::Sz("Both".into()),
                },
            ]
        );

        let all = spec.registration_ops();
        assert_eq!(all.len(), 15);
        assert_eq!(count_sets(&all), 15);

        assert_eq!(
            spec.unregistration_ops(),
            vec![
                RegOp::DeleteKey {
                    key: spec.class_key(),
                },
                RegOp::DeleteKey { key: com_key },
            ]
        );
    }

    #[test]
    fn identifiers_and_plan_are_clean_room() {
        let spec = ApoRegistrationSpec::new(DLL_PATH);
        let plan = spec.endpoint_fx_plan(ENDPOINT, FxMode::Sfx, &EndpointFxSnapshot::default());
        let rendered = format!(
            "{:?}",
            (
                &spec.clsid,
                spec.registration_ops(),
                spec.unregistration_ops(),
                plan
            )
        );
        assert!(!rendered.contains("27384E53"));
        assert!(!rendered.contains("Leppsoft"));
        assert!(!rendered.contains("UniteFx"));
        assert_ne!(spec.clsid, "{27384E53-9860-0AC3-9519-C60EBCAA2C71}");
        assert_eq!(DECKPAD_APO_CLSID, "{A7E4C2D9-3B58-4F16-8D2A-6C9E1F5B7A30}");
    }

    #[test]
    fn fx_mode_maps_to_expected_pkeys() {
        assert_eq!(
            FxMode::Sfx.clsid_value_name(),
            "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},5"
        );
        assert_eq!(
            FxMode::Sfx.processing_modes_value_name(),
            "{d3993a3f-99c2-4402-b5ec-a92a0367664b},5"
        );
        assert_eq!(
            FxMode::Mfx.clsid_value_name(),
            "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},6"
        );
        assert_eq!(
            FxMode::Mfx.processing_modes_value_name(),
            "{d3993a3f-99c2-4402-b5ec-a92a0367664b},6"
        );
        assert_eq!(
            FxMode::Efx.clsid_value_name(),
            "{d04e05a6-594b-4fb6-a80d-01af5eed7d1d},7"
        );
        assert_eq!(
            FxMode::Efx.processing_modes_value_name(),
            "{d3993a3f-99c2-4402-b5ec-a92a0367664b},7"
        );
        assert_eq!(FxMode::Sfx.as_str(), "sfx");
        assert_eq!(FxMode::Mfx.as_str(), "mfx");
        assert_eq!(FxMode::Efx.as_str(), "efx");

        let spec = ApoRegistrationSpec::new(DLL_PATH);
        for (mode, clsid_pkey, modes_pkey) in [
            (
                FxMode::Sfx,
                PKEY_FX_STREAM_EFFECT_CLSID,
                PKEY_SFX_PROCESSING_MODES_SUPPORTED_FOR_STREAMING,
            ),
            (
                FxMode::Mfx,
                PKEY_FX_MODE_EFFECT_CLSID,
                PKEY_MFX_PROCESSING_MODES_SUPPORTED_FOR_STREAMING,
            ),
            (
                FxMode::Efx,
                PKEY_FX_ENDPOINT_EFFECT_CLSID,
                PKEY_EFX_PROCESSING_MODES_SUPPORTED_FOR_STREAMING,
            ),
        ] {
            let plan = spec.endpoint_fx_plan(ENDPOINT, mode, &EndpointFxSnapshot::default());
            let fx_key = &plan.fx_key;
            assert_eq!(
                find_set(&plan.apply_ops, fx_key, clsid_pkey),
                Some(&RegValue::Sz(spec.clsid.clone()))
            );
            assert_eq!(
                find_set(&plan.apply_ops, fx_key, modes_pkey),
                Some(&RegValue::MultiSz(vec![
                    AUDIO_SIGNALPROCESSINGMODE_DEFAULT.to_string()
                ]))
            );
        }
    }

    #[test]
    fn endpoint_plan_backs_up_applies_and_restores_original_fx() {
        let spec = ApoRegistrationSpec::new(DLL_PATH);
        let snapshot = EndpointFxSnapshot {
            original_apo_clsid: Some(VENDOR_CLSID.into()),
            friendly_name: Some("Vendor FX".into()),
            processing_modes: Some(vec![
                AUDIO_SIGNALPROCESSINGMODE_DEFAULT.into(),
                AUDIO_SIGNALPROCESSINGMODE_RAW.into(),
            ]),
            disable_sys_fx: Some(1),
        };
        // Unbraced/lowercase input is normalized to a braced GUID.
        let plan = spec.endpoint_fx_plan(
            "0cf4c9e2-514c-4388-9a40-f309900b673d",
            FxMode::Sfx,
            &snapshot,
        );

        assert_eq!(plan.endpoint_guid, "{0cf4c9e2-514c-4388-9a40-f309900b673d}");
        assert_eq!(
            plan.fx_key,
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture\{0cf4c9e2-514c-4388-9a40-f309900b673d}\FxProperties"
        );
        assert_eq!(
            plan.properties_key,
            r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture\{0cf4c9e2-514c-4388-9a40-f309900b673d}\Properties"
        );
        assert_eq!(
            plan.backup_key,
            r"HKLM\SOFTWARE\DeckPad\Apo\Backup\Endpoints\{0cf4c9e2-514c-4388-9a40-f309900b673d}"
        );
        assert_eq!(plan.original_apo_clsid.as_deref(), Some(VENDOR_CLSID));
        assert_eq!(plan.mode, FxMode::Sfx);

        // Backup captures the pre-existing FX configuration and cascade APO.
        assert_eq!(
            find_set(&plan.backup_ops, &plan.backup_key, "EndpointGuid"),
            Some(&RegValue::Sz(
                "{0cf4c9e2-514c-4388-9a40-f309900b673d}".into()
            ))
        );
        assert_eq!(
            find_set(&plan.backup_ops, &plan.backup_key, "Mode"),
            Some(&RegValue::Sz("sfx".into()))
        );
        assert_eq!(
            find_set(&plan.backup_ops, &plan.backup_key, "Applied-Clsid"),
            Some(&RegValue::Sz(DECKPAD_APO_CLSID.into()))
        );
        assert_eq!(
            find_set(&plan.backup_ops, &plan.backup_key, "Original-Apo"),
            Some(&RegValue::Sz(VENDOR_CLSID.into()))
        );
        assert_eq!(
            find_set(&plan.backup_ops, &plan.backup_key, "Original-FriendlyName"),
            Some(&RegValue::Sz("Vendor FX".into()))
        );
        assert_eq!(
            find_set(
                &plan.backup_ops,
                &plan.backup_key,
                "Original-ProcessingModes"
            ),
            Some(&RegValue::MultiSz(vec![
                AUDIO_SIGNALPROCESSINGMODE_DEFAULT.into(),
                AUDIO_SIGNALPROCESSINGMODE_RAW.into(),
            ]))
        );
        assert_eq!(
            find_set(&plan.backup_ops, &plan.backup_key, "Original-DisableSysFx"),
            Some(&RegValue::Dword(1))
        );

        // Apply writes DeckPad's FX chain and cascade config.
        assert_eq!(plan.apply_ops.len(), 5);
        assert_eq!(
            find_set(&plan.apply_ops, &plan.fx_key, PKEY_FX_FRIENDLY_NAME),
            Some(&RegValue::Sz("DeckPad APO".into()))
        );
        assert_eq!(
            find_set(&plan.apply_ops, &plan.fx_key, PKEY_FX_STREAM_EFFECT_CLSID),
            Some(&RegValue::Sz(DECKPAD_APO_CLSID.into()))
        );
        assert_eq!(
            find_set(
                &plan.apply_ops,
                &plan.fx_key,
                PKEY_SFX_PROCESSING_MODES_SUPPORTED_FOR_STREAMING
            ),
            Some(&RegValue::MultiSz(vec![
                AUDIO_SIGNALPROCESSINGMODE_DEFAULT.into()
            ]))
        );
        assert_eq!(
            find_set(
                &plan.apply_ops,
                &plan.properties_key,
                PKEY_AUDIOENDPOINT_DISABLE_SYSFX
            ),
            Some(&RegValue::Dword(0))
        );
        assert_eq!(
            find_set(&plan.apply_ops, DECKPAD_APO_CONFIG_KEY, "Original-Apo"),
            Some(&RegValue::Sz(VENDOR_CLSID.into()))
        );

        // Restore puts every captured value back and removes DeckPad's backup/config.
        assert_eq!(
            plan.restore_ops,
            vec![
                RegOp::SetValue {
                    key: plan.fx_key.clone(),
                    name: PKEY_FX_STREAM_EFFECT_CLSID.into(),
                    value: RegValue::Sz(VENDOR_CLSID.into()),
                },
                RegOp::SetValue {
                    key: plan.fx_key.clone(),
                    name: PKEY_FX_FRIENDLY_NAME.into(),
                    value: RegValue::Sz("Vendor FX".into()),
                },
                RegOp::SetValue {
                    key: plan.fx_key.clone(),
                    name: PKEY_SFX_PROCESSING_MODES_SUPPORTED_FOR_STREAMING.into(),
                    value: RegValue::MultiSz(vec![
                        AUDIO_SIGNALPROCESSINGMODE_DEFAULT.into(),
                        AUDIO_SIGNALPROCESSINGMODE_RAW.into(),
                    ]),
                },
                RegOp::SetValue {
                    key: plan.properties_key.clone(),
                    name: PKEY_AUDIOENDPOINT_DISABLE_SYSFX.into(),
                    value: RegValue::Dword(1),
                },
                RegOp::DeleteValue {
                    key: DECKPAD_APO_CONFIG_KEY.into(),
                    name: "Original-Apo".into(),
                },
                RegOp::DeleteKey {
                    key: plan.backup_key.clone(),
                },
            ]
        );
    }

    #[test]
    fn endpoint_plan_without_original_apo_cleans_up_on_restore() {
        let spec = ApoRegistrationSpec::new(DLL_PATH);
        let plan = spec.endpoint_fx_plan(ENDPOINT, FxMode::Mfx, &EndpointFxSnapshot::default());

        assert_eq!(plan.original_apo_clsid, None);
        assert_eq!(count_sets(&plan.backup_ops), 3);
        assert_eq!(
            find_set(&plan.backup_ops, &plan.backup_key, "Original-Apo"),
            None
        );
        // No pre-existing cascade: remove any stale DeckPad cascade setting.
        assert!(plan.apply_ops.contains(&RegOp::DeleteValue {
            key: DECKPAD_APO_CONFIG_KEY.into(),
            name: "Original-Apo".into(),
        }));
        assert_eq!(
            find_set(&plan.apply_ops, &plan.fx_key, PKEY_FX_MODE_EFFECT_CLSID),
            Some(&RegValue::Sz(DECKPAD_APO_CLSID.into()))
        );

        let expected_restore = vec![
            RegOp::DeleteValue {
                key: plan.fx_key.clone(),
                name: PKEY_FX_MODE_EFFECT_CLSID.into(),
            },
            RegOp::DeleteValue {
                key: plan.fx_key.clone(),
                name: PKEY_FX_FRIENDLY_NAME.into(),
            },
            RegOp::DeleteValue {
                key: plan.fx_key.clone(),
                name: PKEY_MFX_PROCESSING_MODES_SUPPORTED_FOR_STREAMING.into(),
            },
            RegOp::DeleteValue {
                key: plan.properties_key.clone(),
                name: PKEY_AUDIOENDPOINT_DISABLE_SYSFX.into(),
            },
            RegOp::DeleteValue {
                key: DECKPAD_APO_CONFIG_KEY.into(),
                name: "Original-Apo".into(),
            },
            RegOp::DeleteKey {
                key: plan.backup_key.clone(),
            },
        ];
        assert_eq!(plan.restore_ops, expected_restore);
    }
}
