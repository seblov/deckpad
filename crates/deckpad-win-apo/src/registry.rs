//! Pure data/planning for Windows APO COM registration and endpoint FX setup.
//!
//! Nothing in this module reads or writes the live registry; plans are plain
//! values a privileged helper can execute and tests can inspect.

use std::collections::BTreeMap;
use std::fmt;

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
pub const AUDIO_SIGNALPROCESSINGMODE_COMMUNICATIONS: &str =
    "{98951333-B9CD-48B1-A0A3-FF40682D73F7}";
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
                RegValue::MultiSz(vec![
                    AUDIO_SIGNALPROCESSINGMODE_DEFAULT.to_string(),
                    AUDIO_SIGNALPROCESSINGMODE_COMMUNICATIONS.to_string(),
                    AUDIO_SIGNALPROCESSINGMODE_RAW.to_string(),
                ]),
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

/// Errors returned by registry execution helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistryError {
    /// Insufficient privileges to modify the requested key (Win32 `ERROR_ACCESS_DENIED`).
    AccessDenied,
    /// The requested key or value was not found (Win32 `ERROR_FILE_NOT_FOUND`).
    NotFound,
    /// Registry path did not start with a recognized root hive (`HKLM\`, `HKCR\`, `HKCU\`).
    InvalidKey(String),
    /// Unexpected registry value type for a known field.
    InvalidValueType,
    /// Raw Win32 error code.
    Os(u32),
}

impl RegistryError {
    /// Maps the error to a standard Win32 `HRESULT` (`HRESULT_FROM_WIN32`).
    pub fn to_hresult(&self) -> i32 {
        match self {
            Self::AccessDenied => crate::com::E_ACCESSDENIED,
            Self::NotFound => hresult_from_win32(2),
            Self::InvalidKey(_) | Self::InvalidValueType => crate::com::E_INVALIDARG,
            Self::Os(code) => hresult_from_win32(*code),
        }
    }
}

/// Standard `HRESULT_FROM_WIN32` conversion.
pub const fn hresult_from_win32(code: u32) -> i32 {
    if code == 0 {
        0
    } else {
        ((code & 0x0000_FFFF) | 0x8007_0000) as i32
    }
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AccessDenied => f.write_str("registry access denied (elevation required)"),
            Self::NotFound => f.write_str("registry key or value not found"),
            Self::InvalidKey(key) => write!(f, "invalid registry key path: {key}"),
            Self::InvalidValueType => f.write_str("unexpected registry value type"),
            Self::Os(code) => write!(f, "Windows registry error {code}"),
        }
    }
}

impl std::error::Error for RegistryError {}

/// Abstraction over a Windows registry or an in-memory/dry-run store.
pub trait RegistryStore {
    fn get_value(&self, key: &str, name: &str) -> Result<Option<RegValue>, RegistryError>;
    fn set_value(&mut self, key: &str, name: &str, value: &RegValue) -> Result<(), RegistryError>;
    fn delete_value(&mut self, key: &str, name: &str) -> Result<(), RegistryError>;
    fn delete_key(&mut self, key: &str) -> Result<(), RegistryError>;
    fn key_exists(&self, key: &str) -> Result<bool, RegistryError>;
}

/// Safe in-memory / dry-run registry store for testing and dry-run previews.
///
/// Key and value-name lookups are case-insensitive (matching Windows registry
/// semantics) while preserving a chronological journal of every executed `RegOp`.
#[derive(Debug, Default, Clone)]
pub struct DryRunRegistry {
    keys: BTreeMap<String, BTreeMap<String, RegValue>>,
    journal: Vec<RegOp>,
    fail_on_write: Option<RegistryError>,
    fail_after_writes: Option<usize>,
    write_count: usize,
}

impl DryRunRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Configures subsequent write operations to fail with `err`.
    pub fn set_write_failure(&mut self, err: Option<RegistryError>) {
        self.fail_on_write = err;
    }

    /// Configures writes to fail with `err` once `succeed_count` writes have succeeded.
    pub fn fail_after_n_writes(&mut self, succeed_count: usize, err: RegistryError) {
        self.fail_after_writes = Some(succeed_count);
        self.fail_on_write = Some(err);
        self.write_count = 0;
    }

    /// Chronological list of every `RegOp` applied to this store.
    pub fn journal(&self) -> &[RegOp] {
        &self.journal
    }

    fn normalize_key(key: &str) -> Result<String, RegistryError> {
        let trimmed = key.trim().trim_end_matches('\\');
        let upper = trimmed.to_ascii_uppercase();
        if upper.starts_with(r"HKLM\")
            || upper.starts_with(r"HKCR\")
            || upper.starts_with(r"HKCU\")
        {
            Ok(trimmed.to_ascii_lowercase())
        } else {
            Err(RegistryError::InvalidKey(key.to_string()))
        }
    }

    fn normalize_name(name: &str) -> String {
        name.to_ascii_lowercase()
    }

    fn check_write_fault(&mut self) -> Result<(), RegistryError> {
        if let Some(err) = &self.fail_on_write {
            match self.fail_after_writes {
                Some(limit) if self.write_count < limit => {
                    self.write_count += 1;
                    Ok(())
                }
                _ => Err(err.clone()),
            }
        } else {
            Ok(())
        }
    }
}

impl RegistryStore for DryRunRegistry {
    fn get_value(&self, key: &str, name: &str) -> Result<Option<RegValue>, RegistryError> {
        let norm_key = Self::normalize_key(key)?;
        let norm_name = Self::normalize_name(name);
        Ok(self
            .keys
            .get(&norm_key)
            .and_then(|values| values.get(&norm_name))
            .cloned())
    }

    fn set_value(&mut self, key: &str, name: &str, value: &RegValue) -> Result<(), RegistryError> {
        let norm_key = Self::normalize_key(key)?;
        self.check_write_fault()?;
        let norm_name = Self::normalize_name(name);
        self.keys
            .entry(norm_key)
            .or_default()
            .insert(norm_name, value.clone());
        self.journal.push(RegOp::SetValue {
            key: key.to_string(),
            name: name.to_string(),
            value: value.clone(),
        });
        Ok(())
    }

    fn delete_value(&mut self, key: &str, name: &str) -> Result<(), RegistryError> {
        let norm_key = Self::normalize_key(key)?;
        let norm_name = Self::normalize_name(name);
        if let Some(values) = self.keys.get_mut(&norm_key) {
            values.remove(&norm_name);
        }
        self.journal.push(RegOp::DeleteValue {
            key: key.to_string(),
            name: name.to_string(),
        });
        Ok(())
    }

    fn delete_key(&mut self, key: &str) -> Result<(), RegistryError> {
        let norm_key = Self::normalize_key(key)?;
        let prefix = format!(r"{norm_key}\");
        self.keys
            .retain(|existing, _| existing != &norm_key && !existing.starts_with(&prefix));
        self.journal.push(RegOp::DeleteKey {
            key: key.to_string(),
        });
        Ok(())
    }

    fn key_exists(&self, key: &str) -> Result<bool, RegistryError> {
        let norm_key = Self::normalize_key(key)?;
        let prefix = format!(r"{norm_key}\");
        Ok(self
            .keys
            .keys()
            .any(|existing| existing == &norm_key || existing.starts_with(&prefix)))
    }
}

/// Applies a sequence of [`RegOp`] mutations to `store`.
pub fn apply_reg_ops(store: &mut impl RegistryStore, ops: &[RegOp]) -> Result<(), RegistryError> {
    for op in ops {
        match op {
            RegOp::SetValue { key, name, value } => store.set_value(key, name, value)?,
            RegOp::DeleteValue { key, name } => match store.delete_value(key, name) {
                Ok(()) | Err(RegistryError::NotFound) => {}
                Err(err) => return Err(err),
            },
            RegOp::DeleteKey { key } => match store.delete_key(key) {
                Ok(()) | Err(RegistryError::NotFound) => {}
                Err(err) => return Err(err),
            },
        }
    }
    Ok(())
}

/// Registers the APO class and COM server keys, rolling back on partial failure.
pub fn register_apo(
    store: &mut impl RegistryStore,
    spec: &ApoRegistrationSpec,
) -> Result<(), RegistryError> {
    let ops = spec.registration_ops();
    if let Err(err) = apply_reg_ops(store, &ops) {
        let _ = apply_reg_ops(store, &spec.unregistration_ops());
        return Err(err);
    }
    Ok(())
}

/// Unregisters the APO class and COM server keys, tolerating absent keys.
pub fn unregister_apo(
    store: &mut impl RegistryStore,
    spec: &ApoRegistrationSpec,
) -> Result<(), RegistryError> {
    apply_reg_ops(store, &spec.unregistration_ops())
}

/// Returns `true` when both the APO class key and COM `CLSID` key are present.
pub fn is_apo_registered(store: &impl RegistryStore, spec: &ApoRegistrationSpec) -> bool {
    store.key_exists(&spec.class_key()).unwrap_or(false)
        && store.key_exists(&spec.com_key()).unwrap_or(false)
}

/// Reads the current FX configuration snapshot for a capture endpoint.
pub fn read_endpoint_fx_snapshot(
    store: &impl RegistryStore,
    endpoint_guid: &str,
    mode: FxMode,
) -> Result<EndpointFxSnapshot, RegistryError> {
    let guid = normalize_guid(endpoint_guid);
    let capture_key = format!(r"{MMDEVICES_CAPTURE_ROOT}\{guid}");
    let fx_key = format!(r"{capture_key}\FxProperties");
    let properties_key = format!(r"{capture_key}\Properties");

    let original_apo_clsid = match store.get_value(&fx_key, mode.clsid_value_name())? {
        Some(RegValue::Sz(value)) if !value.is_empty() => Some(value),
        _ => None,
    };
    let friendly_name = match store.get_value(&fx_key, PKEY_FX_FRIENDLY_NAME)? {
        Some(RegValue::Sz(value)) if !value.is_empty() => Some(value),
        _ => None,
    };
    let processing_modes = match store.get_value(&fx_key, mode.processing_modes_value_name())? {
        Some(RegValue::MultiSz(values)) => Some(values),
        _ => None,
    };
    let disable_sys_fx = match store.get_value(&properties_key, PKEY_AUDIOENDPOINT_DISABLE_SYSFX)? {
        Some(RegValue::Dword(value)) => Some(value),
        _ => None,
    };

    Ok(EndpointFxSnapshot {
        original_apo_clsid,
        friendly_name,
        processing_modes,
        disable_sys_fx,
    })
}

/// Reads a previously saved endpoint FX backup snapshot from DeckPad's backup key.
pub fn read_backup_fx_snapshot(
    store: &impl RegistryStore,
    spec: &ApoRegistrationSpec,
    endpoint_guid: &str,
) -> Result<Option<(FxMode, EndpointFxSnapshot)>, RegistryError> {
    let guid = normalize_guid(endpoint_guid);
    let backup_key = format!(r"{}\Backup\Endpoints\{guid}", spec.config_key);
    if !store.key_exists(&backup_key)? {
        return Ok(None);
    }
    let mode = match store.get_value(&backup_key, BACKUP_MODE)? {
        Some(RegValue::Sz(text)) => match text.as_str() {
            "sfx" => FxMode::Sfx,
            "mfx" => FxMode::Mfx,
            "efx" => FxMode::Efx,
            _ => FxMode::Sfx,
        },
        _ => FxMode::Sfx,
    };
    let original_apo_clsid = match store.get_value(&backup_key, ORIGINAL_APO_VALUE_NAME)? {
        Some(RegValue::Sz(value)) => Some(value),
        _ => None,
    };
    let friendly_name = match store.get_value(&backup_key, BACKUP_ORIGINAL_FRIENDLY_NAME)? {
        Some(RegValue::Sz(value)) => Some(value),
        _ => None,
    };
    let processing_modes = match store.get_value(&backup_key, BACKUP_ORIGINAL_PROCESSING_MODES)? {
        Some(RegValue::MultiSz(values)) => Some(values),
        _ => None,
    };
    let disable_sys_fx = match store.get_value(&backup_key, BACKUP_ORIGINAL_DISABLE_SYSFX)? {
        Some(RegValue::Dword(value)) => Some(value),
        _ => None,
    };
    Ok(Some((
        mode,
        EndpointFxSnapshot {
            original_apo_clsid,
            friendly_name,
            processing_modes,
            disable_sys_fx,
        },
    )))
}

/// Snapshots, backs up, and installs DeckPad's APO onto a capture endpoint.
pub fn install_endpoint_fx(
    store: &mut impl RegistryStore,
    spec: &ApoRegistrationSpec,
    endpoint_guid: &str,
    mode: FxMode,
) -> Result<EndpointFxPlan, RegistryError> {
    let snapshot = read_endpoint_fx_snapshot(store, endpoint_guid, mode)?;
    let plan = spec.endpoint_fx_plan(endpoint_guid, mode, &snapshot);
    apply_reg_ops(store, &plan.backup_ops)?;
    apply_reg_ops(store, &plan.apply_ops)?;
    Ok(plan)
}

/// Restores a capture endpoint from its saved backup snapshot (or clears DeckPad's
/// FX entries if no backup exists) and removes the backup key.
pub fn restore_endpoint_fx(
    store: &mut impl RegistryStore,
    spec: &ApoRegistrationSpec,
    endpoint_guid: &str,
    fallback_mode: FxMode,
) -> Result<EndpointFxPlan, RegistryError> {
    let (mode, snapshot) = read_backup_fx_snapshot(store, spec, endpoint_guid)?
        .unwrap_or((fallback_mode, EndpointFxSnapshot::default()));
    let plan = spec.endpoint_fx_plan(endpoint_guid, mode, &snapshot);
    apply_reg_ops(store, &plan.restore_ops)?;
    Ok(plan)
}

#[cfg(windows)]
#[allow(unsafe_code)] // FFI boundary: Win32 advapi32 registry calls.
mod windows_reg {
    use std::ffi::c_void;
    use std::ptr;

    use super::{RegValue, RegistryError, RegistryStore};

    type HKey = *mut c_void;

    const HKEY_CLASSES_ROOT: HKey = 0x8000_0000usize as HKey;
    const HKEY_CURRENT_USER: HKey = 0x8000_0001usize as HKey;
    const HKEY_LOCAL_MACHINE: HKey = 0x8000_0002usize as HKey;

    const KEY_READ: u32 = 0x0002_0019;
    const KEY_WRITE: u32 = 0x0002_0006;

    const REG_SZ: u32 = 1;
    const REG_DWORD: u32 = 4;
    const REG_MULTI_SZ: u32 = 7;

    const ERROR_SUCCESS: u32 = 0;
    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_ACCESS_DENIED: u32 = 5;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            h_key: HKey,
            lp_sub_key: *const u16,
            ul_options: u32,
            sam_desired: u32,
            phk_result: *mut HKey,
        ) -> u32;
        fn RegCreateKeyExW(
            h_key: HKey,
            lp_sub_key: *const u16,
            reserved: u32,
            lp_class: *mut u16,
            dw_options: u32,
            sam_desired: u32,
            lp_security_attributes: *const c_void,
            phk_result: *mut HKey,
            lpdw_disposition: *mut u32,
        ) -> u32;
        fn RegQueryValueExW(
            h_key: HKey,
            lp_value_name: *const u16,
            lp_reserved: *mut u32,
            lp_type: *mut u32,
            lp_data: *mut u8,
            lpcb_data: *mut u32,
        ) -> u32;
        fn RegSetValueExW(
            h_key: HKey,
            lp_value_name: *const u16,
            reserved: u32,
            dw_type: u32,
            lp_data: *const u8,
            cb_data: u32,
        ) -> u32;
        fn RegDeleteValueW(h_key: HKey, lp_value_name: *const u16) -> u32;
        fn RegDeleteTreeW(h_key: HKey, lp_sub_key: *const u16) -> u32;
        fn RegCloseKey(h_key: HKey) -> u32;
    }

    fn map_err(code: u32) -> RegistryError {
        match code {
            ERROR_ACCESS_DENIED => RegistryError::AccessDenied,
            ERROR_FILE_NOT_FOUND => RegistryError::NotFound,
            other => RegistryError::Os(other),
        }
    }

    fn wide_z(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn split_hive(path: &str) -> Result<(HKey, String), RegistryError> {
        let trimmed = path.trim().trim_end_matches('\\');
        let Some((hive, subkey)) = trimmed.split_once('\\') else {
            return Err(RegistryError::InvalidKey(path.to_string()));
        };
        let root = match hive.to_ascii_uppercase().as_str() {
            "HKLM" | "HKEY_LOCAL_MACHINE" => HKEY_LOCAL_MACHINE,
            "HKCR" | "HKEY_CLASSES_ROOT" => HKEY_CLASSES_ROOT,
            "HKCU" | "HKEY_CURRENT_USER" => HKEY_CURRENT_USER,
            _ => return Err(RegistryError::InvalidKey(path.to_string())),
        };
        Ok((root, subkey.to_string()))
    }

    struct OwnedKey(HKey);

    impl Drop for OwnedKey {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is an open HKEY returned by RegOpenKeyExW/RegCreateKeyExW.
                unsafe {
                    RegCloseKey(self.0);
                }
            }
        }
    }

    /// Live Windows registry backend backed by `advapi32`.
    #[derive(Debug, Default, Clone, Copy)]
    pub struct WindowsRegistry;

    impl RegistryStore for WindowsRegistry {
        fn get_value(&self, key: &str, name: &str) -> Result<Option<RegValue>, RegistryError> {
            let (root, subkey) = split_hive(key)?;
            let subkey_w = wide_z(&subkey);
            let mut hkey: HKey = ptr::null_mut();
            // SAFETY: `subkey_w` is NUL-terminated; `hkey` is a writable out-pointer.
            let status =
                unsafe { RegOpenKeyExW(root, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) };
            if status == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
            if status != ERROR_SUCCESS {
                return Err(map_err(status));
            }
            let _owned = OwnedKey(hkey);

            let name_w = wide_z(name);
            let mut reg_type: u32 = 0;
            let mut size: u32 = 0;
            // SAFETY: querying required buffer size with null lp_data.
            let status = unsafe {
                RegQueryValueExW(
                    hkey,
                    name_w.as_ptr(),
                    ptr::null_mut(),
                    &mut reg_type,
                    ptr::null_mut(),
                    &mut size,
                )
            };
            if status == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
            if status != ERROR_SUCCESS {
                return Err(map_err(status));
            }

            let mut buf = vec![0u8; size as usize];
            // SAFETY: `buf` is allocated to `size` bytes.
            let status = unsafe {
                RegQueryValueExW(
                    hkey,
                    name_w.as_ptr(),
                    ptr::null_mut(),
                    &mut reg_type,
                    buf.as_mut_ptr(),
                    &mut size,
                )
            };
            if status != ERROR_SUCCESS {
                return Err(map_err(status));
            }
            buf.truncate(size as usize);

            match reg_type {
                REG_DWORD if buf.len() >= 4 => {
                    let value = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
                    Ok(Some(RegValue::Dword(value)))
                }
                REG_SZ => {
                    let units: Vec<u16> = buf
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&c| u16::from_le_bytes(c))
                        .collect();
                    let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
                    Ok(Some(RegValue::Sz(String::from_utf16_lossy(&units[..end]))))
                }
                REG_MULTI_SZ => {
                    let units: Vec<u16> = buf
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&c| u16::from_le_bytes(c))
                        .collect();
                    let items: Vec<String> = units
                        .split(|&c| c == 0)
                        .filter(|part| !part.is_empty())
                        .map(String::from_utf16_lossy)
                        .collect();
                    Ok(Some(RegValue::MultiSz(items)))
                }
                _ => Err(RegistryError::InvalidValueType),
            }
        }

        fn set_value(
            &mut self,
            key: &str,
            name: &str,
            value: &RegValue,
        ) -> Result<(), RegistryError> {
            let (root, subkey) = split_hive(key)?;
            let subkey_w = wide_z(&subkey);
            let mut hkey: HKey = ptr::null_mut();
            // SAFETY: `subkey_w` is NUL-terminated; `hkey` is a writable out-pointer.
            let status = unsafe {
                RegCreateKeyExW(
                    root,
                    subkey_w.as_ptr(),
                    0,
                    ptr::null_mut(),
                    0,
                    KEY_WRITE,
                    ptr::null(),
                    &mut hkey,
                    ptr::null_mut(),
                )
            };
            if status != ERROR_SUCCESS {
                return Err(map_err(status));
            }
            let _owned = OwnedKey(hkey);

            let name_w = wide_z(name);
            let (reg_type, bytes): (u32, Vec<u8>) = match value {
                RegValue::Dword(v) => (REG_DWORD, v.to_le_bytes().to_vec()),
                RegValue::Sz(text) => {
                    let wide = wide_z(text);
                    let mut out = Vec::with_capacity(wide.len() * 2);
                    for u in wide {
                        out.extend_from_slice(&u.to_le_bytes());
                    }
                    (REG_SZ, out)
                }
                RegValue::MultiSz(items) => {
                    let mut out = Vec::new();
                    for item in items {
                        for u in item.encode_utf16().chain(std::iter::once(0)) {
                            out.extend_from_slice(&u.to_le_bytes());
                        }
                    }
                    out.extend_from_slice(&0u16.to_le_bytes());
                    (REG_MULTI_SZ, out)
                }
            };

            // SAFETY: `name_w` is NUL-terminated and `bytes` is valid for `bytes.len()`.
            let status = unsafe {
                RegSetValueExW(
                    hkey,
                    name_w.as_ptr(),
                    0,
                    reg_type,
                    bytes.as_ptr(),
                    bytes.len() as u32,
                )
            };
            if status != ERROR_SUCCESS {
                return Err(map_err(status));
            }
            Ok(())
        }

        fn delete_value(&mut self, key: &str, name: &str) -> Result<(), RegistryError> {
            let (root, subkey) = split_hive(key)?;
            let subkey_w = wide_z(&subkey);
            let mut hkey: HKey = ptr::null_mut();
            // SAFETY: `subkey_w` is NUL-terminated; `hkey` is a writable out-pointer.
            let status =
                unsafe { RegOpenKeyExW(root, subkey_w.as_ptr(), 0, KEY_WRITE, &mut hkey) };
            if status == ERROR_FILE_NOT_FOUND {
                return Ok(());
            }
            if status != ERROR_SUCCESS {
                return Err(map_err(status));
            }
            let _owned = OwnedKey(hkey);

            let name_w = wide_z(name);
            // SAFETY: `name_w` is NUL-terminated and `hkey` is open for write.
            let status = unsafe { RegDeleteValueW(hkey, name_w.as_ptr()) };
            if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(map_err(status))
            }
        }

        fn delete_key(&mut self, key: &str) -> Result<(), RegistryError> {
            let (root, subkey) = split_hive(key)?;
            let subkey_w = wide_z(&subkey);
            // SAFETY: `subkey_w` is NUL-terminated; RegDeleteTreeW removes the subkey recursively.
            let status = unsafe { RegDeleteTreeW(root, subkey_w.as_ptr()) };
            if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                Err(map_err(status))
            }
        }

        fn key_exists(&self, key: &str) -> Result<bool, RegistryError> {
            let (root, subkey) = split_hive(key)?;
            let subkey_w = wide_z(&subkey);
            let mut hkey: HKey = ptr::null_mut();
            // SAFETY: `subkey_w` is NUL-terminated; `hkey` is a writable out-pointer.
            let status =
                unsafe { RegOpenKeyExW(root, subkey_w.as_ptr(), 0, KEY_READ, &mut hkey) };
            match status {
                ERROR_SUCCESS => {
                    let _owned = OwnedKey(hkey);
                    Ok(true)
                }
                ERROR_FILE_NOT_FOUND => Ok(false),
                other => Err(map_err(other)),
            }
        }
    }
}

#[cfg(windows)]
pub use windows_reg::WindowsRegistry;

/// Read-only check for whether the DeckPad APO COM/class keys are registered
/// on the current Windows machine. Always returns `false` on non-Windows.
pub fn is_apo_registered_on_system() -> bool {
    #[cfg(windows)]
    {
        is_apo_registered(&WindowsRegistry, &ApoRegistrationSpec::new(""))
    }
    #[cfg(not(windows))]
    {
        false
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
                    AUDIO_SIGNALPROCESSINGMODE_DEFAULT.to_string(),
                    AUDIO_SIGNALPROCESSINGMODE_COMMUNICATIONS.to_string(),
                    AUDIO_SIGNALPROCESSINGMODE_RAW.to_string(),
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
                AUDIO_SIGNALPROCESSINGMODE_DEFAULT.into(),
                AUDIO_SIGNALPROCESSINGMODE_COMMUNICATIONS.into(),
                AUDIO_SIGNALPROCESSINGMODE_RAW.into(),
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

    #[test]
    fn dry_run_registry_executes_apo_registration_and_rollback() {
        let spec = ApoRegistrationSpec::new(DLL_PATH);
        let mut reg = DryRunRegistry::new();
        assert!(!is_apo_registered(&reg, &spec));

        register_apo(&mut reg, &spec).unwrap();
        assert!(is_apo_registered(&reg, &spec));
        assert_eq!(
            reg.get_value(&spec.class_key(), "FriendlyName").unwrap(),
            Some(RegValue::Sz("DeckPad APO".into()))
        );
        assert_eq!(
            reg.get_value(&format!(r"{}\InprocServer32", spec.com_key()), "")
                .unwrap(),
            Some(RegValue::Sz(DLL_PATH.into()))
        );
        assert_eq!(reg.journal().len(), 15);

        unregister_apo(&mut reg, &spec).unwrap();
        assert!(!is_apo_registered(&reg, &spec));
        assert_eq!(
            reg.get_value(&spec.class_key(), "FriendlyName").unwrap(),
            None
        );

        // Partial write failure rolls back all keys cleanly.
        let mut failing = DryRunRegistry::new();
        failing.fail_after_n_writes(4, RegistryError::AccessDenied);
        let err = register_apo(&mut failing, &spec).unwrap_err();
        assert_eq!(err, RegistryError::AccessDenied);
        assert_eq!(err.to_hresult(), crate::com::E_ACCESSDENIED);
        assert!(!is_apo_registered(&failing, &spec));
        assert_eq!(
            failing
                .get_value(&spec.class_key(), "FriendlyName")
                .unwrap(),
            None
        );
    }

    #[test]
    fn dry_run_registry_endpoint_fx_install_and_restore_round_trip() {
        let spec = ApoRegistrationSpec::new(DLL_PATH);
        let mut reg = DryRunRegistry::new();
        let fx_key = format!(r"{MMDEVICES_CAPTURE_ROOT}\{ENDPOINT}\FxProperties");
        let props_key = format!(r"{MMDEVICES_CAPTURE_ROOT}\{ENDPOINT}\Properties");

        // Pre-populate a vendor APO on the capture endpoint.
        reg.set_value(
            &fx_key,
            PKEY_FX_STREAM_EFFECT_CLSID,
            &RegValue::Sz(VENDOR_CLSID.into()),
        )
        .unwrap();
        reg.set_value(
            &fx_key,
            PKEY_FX_FRIENDLY_NAME,
            &RegValue::Sz("Vendor Mic FX".into()),
        )
        .unwrap();
        reg.set_value(
            &fx_key,
            PKEY_SFX_PROCESSING_MODES_SUPPORTED_FOR_STREAMING,
            &RegValue::MultiSz(vec![
                AUDIO_SIGNALPROCESSINGMODE_DEFAULT.into(),
                AUDIO_SIGNALPROCESSINGMODE_RAW.into(),
            ]),
        )
        .unwrap();
        reg.set_value(
            &props_key,
            PKEY_AUDIOENDPOINT_DISABLE_SYSFX,
            &RegValue::Dword(1),
        )
        .unwrap();

        let install_plan = install_endpoint_fx(&mut reg, &spec, ENDPOINT, FxMode::Sfx).unwrap();
        assert_eq!(
            install_plan.original_apo_clsid.as_deref(),
            Some(VENDOR_CLSID)
        );
        assert_eq!(
            reg.get_value(&fx_key, PKEY_FX_STREAM_EFFECT_CLSID).unwrap(),
            Some(RegValue::Sz(DECKPAD_APO_CLSID.into()))
        );
        assert_eq!(
            reg.get_value(&props_key, PKEY_AUDIOENDPOINT_DISABLE_SYSFX)
                .unwrap(),
            Some(RegValue::Dword(0))
        );
        assert_eq!(
            reg.get_value(DECKPAD_APO_CONFIG_KEY, ORIGINAL_APO_VALUE_NAME)
                .unwrap(),
            Some(RegValue::Sz(VENDOR_CLSID.into()))
        );
        assert!(reg.key_exists(&install_plan.backup_key).unwrap());

        // Restore puts the vendor APO and SysFx state back and removes DeckPad backup.
        restore_endpoint_fx(&mut reg, &spec, ENDPOINT, FxMode::Efx).unwrap();
        assert_eq!(
            reg.get_value(&fx_key, PKEY_FX_STREAM_EFFECT_CLSID).unwrap(),
            Some(RegValue::Sz(VENDOR_CLSID.into()))
        );
        assert_eq!(
            reg.get_value(&fx_key, PKEY_FX_FRIENDLY_NAME).unwrap(),
            Some(RegValue::Sz("Vendor Mic FX".into()))
        );
        assert_eq!(
            reg.get_value(&fx_key, PKEY_SFX_PROCESSING_MODES_SUPPORTED_FOR_STREAMING)
                .unwrap(),
            Some(RegValue::MultiSz(vec![
                AUDIO_SIGNALPROCESSINGMODE_DEFAULT.into(),
                AUDIO_SIGNALPROCESSINGMODE_RAW.into(),
            ]))
        );
        assert_eq!(
            reg.get_value(&props_key, PKEY_AUDIOENDPOINT_DISABLE_SYSFX)
                .unwrap(),
            Some(RegValue::Dword(1))
        );
        assert_eq!(
            reg.get_value(DECKPAD_APO_CONFIG_KEY, ORIGINAL_APO_VALUE_NAME)
                .unwrap(),
            None
        );
        assert!(!reg.key_exists(&install_plan.backup_key).unwrap());
    }

    #[test]
    fn registry_error_and_hresult_mapping() {
        assert_eq!(hresult_from_win32(0), 0);
        assert_eq!(hresult_from_win32(5), crate::com::E_ACCESSDENIED);
        assert_eq!(
            RegistryError::NotFound.to_hresult(),
            0x8007_0002u32 as i32
        );
        assert_eq!(
            RegistryError::InvalidKey("bad".into()).to_hresult(),
            crate::com::E_INVALIDARG
        );
        assert!(!RegistryError::AccessDenied.to_string().is_empty());
        assert!(!RegistryError::NotFound.to_string().is_empty());
        assert!(!RegistryError::InvalidValueType.to_string().is_empty());
        assert!(!RegistryError::Os(87).to_string().is_empty());

        let reg = DryRunRegistry::new();
        assert!(matches!(
            reg.get_value("INVALID_HIVE\\Key", "Val"),
            Err(RegistryError::InvalidKey(_))
        ));
    }
}
