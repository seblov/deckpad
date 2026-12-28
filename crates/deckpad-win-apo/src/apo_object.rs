//! Windows APO COM object implementation for DeckPad.
//!
//! Exposes `IAudioProcessingObject`, `IAudioProcessingObjectConfiguration`,
//! `IAudioProcessingObjectRT`, and `IAudioSystemEffects` through a
//! multi-vtable COM object backed by [`ApoProcessor`] and an optional
//! [`SharedApoMapping`].

#![allow(unsafe_code)] // FFI boundary: COM vtables, raw GUID pointers, and out-pointers.

use std::cell::UnsafeCell;
use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};

use crate::com::{
    CLSID_DECKPAD_APO, E_INVALIDARG, E_NOINTERFACE, E_OUTOFMEMORY, E_POINTER, Guid,
    IID_IAUDIOPROCESSINGOBJECTCONFIGURATION_GUID, IID_IAUDIOPROCESSINGOBJECTRT_GUID,
    IID_IAUDIOPROCESSINGOBJECT_GUID, IID_IAUDIOSYSTEMEFFECTS2_GUID, IID_IAUDIOSYSTEMEFFECTS_GUID,
    IID_IUNKNOWN_GUID, S_OK,
};
use crate::processor::{ApoProcessor, BufferFlag};
use crate::protocol::ApoError;
use crate::shm::SharedApoMapping;
use crate::{
    DECKPAD_APO_COPYRIGHT, DECKPAD_APO_FLAGS, DECKPAD_APO_FRIENDLY_NAME, DECKPAD_APO_MAX_INSTANCES,
    DECKPAD_APO_VERSION_MAJOR, DECKPAD_APO_VERSION_MINOR,
};

/// APO format-mismatch error codes from `audioenginebaseapo.h`.
pub const APOERR_NOT_INITIALIZED: i32 = 0x887D_0002u32 as i32;
pub const APOERR_FORMAT_NOT_SUPPORTED: i32 = 0x887D_0003u32 as i32;
pub const APOERR_BUFFERS_OVERLAP: i32 = 0x887D_0005u32 as i32;
pub const APOERR_ALREADY_UNLOCKED: i32 = 0x887D_0006u32 as i32;
pub const APOERR_NUM_CONNECTIONS_INVALID: i32 = 0x887D_0007u32 as i32;
pub const APOERR_INVALID_CONNECTION_FORMAT: i32 = 0x887D_0009u32 as i32;
pub const APOERR_APO_LOCKED: i32 = 0x887D_000Au32 as i32;

/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT` = `{00000003-0000-0010-8000-00aa00389b71}`.
pub const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_GUID: Guid = Guid::new(
    0x0000_0003,
    0x0000,
    0x0010,
    [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
);

/// `PKEY_AudioEndpoint_GUID` format GUID = `{1da5d803-d492-4edd-8c23-e0c0ffee7f0e}`.
const PKEY_AUDIOENDPOINT_GUID_FMTID: Guid = Guid::new(
    0x1DA5_D803,
    0xD492,
    0x4EDD,
    [0x8C, 0x23, 0xE0, 0xC0, 0xFF, 0xEE, 0x7F, 0x0E],
);
const PKEY_AUDIOENDPOINT_GUID_PID: u32 = 4;

/// `APO_CONNECTION_DESCRIPTOR_SIGNATURE` = MSVC multi-character constant `'ACDS'`.
const APO_CONNECTION_DESCRIPTOR_SIGNATURE: u32 = 0x4143_4453;
const VT_LPWSTR: u16 = 31;

/// `APO_REG_PROPERTIES` layout matching `audioenginebaseapo.h` (0x444 bytes).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ApoRegProperties {
    pub clsid: Guid,
    pub flags: u32,
    pub friendly_name: [u16; 256],
    pub copyright_info: [u16; 256],
    pub major_version: u32,
    pub minor_version: u32,
    pub min_input_connections: u32,
    pub max_input_connections: u32,
    pub min_output_connections: u32,
    pub max_output_connections: u32,
    pub max_instances: u32,
    pub num_apo_interfaces: u32,
    pub iid_apo_interface_list: [Guid; 1],
}

/// 36-byte `UNCOMPRESSEDAUDIOFORMAT` from `audiomediatype.h`.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq)]
struct UncompressedAudioFormat {
    guid_format_type: Guid,
    dw_samples_per_frame: u32,
    dw_bytes_per_sample_container: u32,
    dw_valid_bits_per_sample: u32,
    f_frames_per_second: f32,
    dw_channel_mask: u32,
}

/// `APO_CONNECTION_DESCRIPTOR` (40 bytes on x64).
#[repr(C)]
struct ApoConnectionDescriptor {
    kind: i32,
    p_buffer: usize,
    max_frame_count: u32,
    p_format: *mut IAudioMediaType,
    signature: u32,
}

/// `APO_CONNECTION_PROPERTY` (24 bytes on x64).
#[repr(C)]
struct ApoConnectionProperty {
    p_buffer: usize,
    valid_frame_count: u32,
    buffer_flags: u32,
    signature: u32,
}

/// `APOInitBaseStruct` (20 bytes).
#[repr(C)]
struct ApoInitBaseStruct {
    cb_size: u32,
    clsid: Guid,
}

/// `APOInitSystemEffects` (56 bytes; `pAPOEndpointProperties` at +0x18).
#[repr(C)]
struct ApoInitSystemEffects {
    base: ApoInitBaseStruct,
    p_apo_endpoint_properties: *mut IPropertyStore,
    p_apo_system_effects_properties: *mut IPropertyStore,
    p_reserved: *mut c_void,
    p_device_collection: *mut c_void,
}

/// `APOInitSystemEffects2` (88 bytes).
#[repr(C)]
struct ApoInitSystemEffects2 {
    base: ApoInitBaseStruct,
    p_apo_endpoint_properties: *mut IPropertyStore,
    p_apo_system_effects_properties: *mut IPropertyStore,
    p_reserved: *mut c_void,
    p_device_collection: *mut c_void,
    n_software_io_device_in_collection: u32,
    n_software_io_connector_index: u32,
    audio_processing_mode: Guid,
    initialize_for_discovery_only: i32,
}

/// `PROPERTYKEY` (20 bytes).
#[repr(C)]
struct PropertyKey {
    fmtid: Guid,
    pid: u32,
}

/// `PROPVARIANT` (24 bytes on 64-bit Windows; only VT_EMPTY/VT_LPWSTR read).
#[repr(C)]
struct PropVariant {
    vt: u16,
    reserved: [u16; 3],
    data: [u64; 2],
}

#[repr(C)]
struct IPropertyStore {
    lp_vtbl: *const IPropertyStoreVtbl,
}

#[repr(C)]
struct IPropertyStoreVtbl {
    query_interface: QueryInterfaceFn,
    add_ref: AddRefFn,
    release: ReleaseFn,
    get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
    get_at: unsafe extern "system" fn(*mut c_void, u32, *mut PropertyKey) -> i32,
    get_value: unsafe extern "system" fn(
        *mut c_void,
        *const PropertyKey,
        *mut PropVariant,
    ) -> i32,
    set_value: unsafe extern "system" fn(
        *mut c_void,
        *const PropertyKey,
        *const PropVariant,
    ) -> i32,
    commit: unsafe extern "system" fn(*mut c_void) -> i32,
}

#[repr(C)]
struct IAudioMediaType {
    lp_vtbl: *const IAudioMediaTypeVtbl,
}

#[repr(C)]
struct IAudioMediaTypeVtbl {
    query_interface: QueryInterfaceFn,
    add_ref: AddRefFn,
    release: ReleaseFn,
    is_compressed_format: unsafe extern "system" fn(*mut c_void, *mut i32) -> i32,
    is_equal: unsafe extern "system" fn(*mut c_void, *mut IAudioMediaType, *mut u32) -> i32,
    get_audio_format: unsafe extern "system" fn(*mut c_void) -> *const c_void,
    get_uncompressed_audio_format:
        unsafe extern "system" fn(*mut c_void, *mut UncompressedAudioFormat) -> i32,
}

type QueryInterfaceFn =
    unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
type AddRefFn = unsafe extern "system" fn(*mut c_void) -> u32;
type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;

#[cfg(test)]
#[repr(C)]
struct IUnknownVtbl {
    query_interface: QueryInterfaceFn,
    add_ref: AddRefFn,
    release: ReleaseFn,
}

#[repr(C)]
struct IAudioProcessingObjectVtbl {
    query_interface: QueryInterfaceFn,
    add_ref: AddRefFn,
    release: ReleaseFn,
    reset: unsafe extern "system" fn(*mut c_void) -> i32,
    get_latency: unsafe extern "system" fn(*mut c_void, *mut i64) -> i32,
    get_registration_properties:
        unsafe extern "system" fn(*mut c_void, *mut *mut ApoRegProperties) -> i32,
    initialize: unsafe extern "system" fn(*mut c_void, u32, *mut u8) -> i32,
    is_input_format_supported: unsafe extern "system" fn(
        *mut c_void,
        *mut IAudioMediaType,
        *mut IAudioMediaType,
        *mut *mut IAudioMediaType,
    ) -> i32,
    is_output_format_supported: unsafe extern "system" fn(
        *mut c_void,
        *mut IAudioMediaType,
        *mut IAudioMediaType,
        *mut *mut IAudioMediaType,
    ) -> i32,
    get_input_channel_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32,
}

#[repr(C)]
struct IAudioProcessingObjectConfigurationVtbl {
    query_interface: QueryInterfaceFn,
    add_ref: AddRefFn,
    release: ReleaseFn,
    lock_for_process: unsafe extern "system" fn(
        *mut c_void,
        u32,
        *const *mut ApoConnectionDescriptor,
        u32,
        *const *mut ApoConnectionDescriptor,
    ) -> i32,
    unlock_for_process: unsafe extern "system" fn(*mut c_void) -> i32,
}

#[repr(C)]
struct IAudioProcessingObjectRTVtbl {
    query_interface: QueryInterfaceFn,
    add_ref: AddRefFn,
    release: ReleaseFn,
    apo_process: unsafe extern "system" fn(
        *mut c_void,
        u32,
        *const *mut ApoConnectionProperty,
        u32,
        *mut *mut ApoConnectionProperty,
    ),
    calc_input_frames: unsafe extern "system" fn(*mut c_void, u32) -> u32,
    calc_output_frames: unsafe extern "system" fn(*mut c_void, u32) -> u32,
}

#[repr(C)]
struct ApoInterface {
    vtbl: *const IAudioProcessingObjectVtbl,
}

#[repr(C)]
struct ConfigInterface {
    vtbl: *const IAudioProcessingObjectConfigurationVtbl,
}

#[repr(C)]
struct RtInterface {
    vtbl: *const IAudioProcessingObjectRTVtbl,
}

#[repr(C)]
struct IAudioSystemEffects2Vtbl {
    query_interface: QueryInterfaceFn,
    add_ref: AddRefFn,
    release: ReleaseFn,
    get_effects_list: unsafe extern "system" fn(
        *mut c_void,
        *mut *mut Guid,
        *mut u32,
        *mut c_void,
    ) -> i32,
}

#[repr(C)]
struct EffectsInterface {
    vtbl: *const IAudioSystemEffects2Vtbl,
}

#[derive(Debug, Clone, Copy)]
struct LockedFormat {
    channels: u16,
}

#[derive(Default)]
struct ControlState {
    initialized: bool,
    endpoint_guid: Option<String>,
    locked: Option<LockedFormat>,
}

struct ApoRuntime {
    processor: ApoProcessor,
    mapping: Option<SharedApoMapping>,
}

/// Reference-counted COM APO object with one sub-object vtable per interface.
#[repr(C)]
pub struct DeckPadApoObject {
    apo: ApoInterface,
    config: ConfigInterface,
    rt: RtInterface,
    effects: EffectsInterface,
    refs: AtomicU32,
    control: Mutex<ControlState>,
    runtime: UnsafeCell<Option<ApoRuntime>>,
}

/// Named shared-memory mapping for an APO endpoint.
///
/// Production builds use `Global\DeckPadApo_<sanitized-endpoint>` so the
/// user-session daemon and `audiodg.exe` can share it. Unit-test builds use
/// the non-privileged `Local\` namespace.
pub fn apo_mapping_name(endpoint_guid: Option<&str>) -> String {
    let namespace = if cfg!(test) { "Local" } else { "Global" };
    let mut name = format!("{namespace}\\DeckPadApo");
    if let Some(guid) = endpoint_guid {
        let suffix: String = guid
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            .collect();
        if !suffix.is_empty() {
            name.push('_');
            name.push_str(&suffix);
        }
    }
    name
}

fn wide_fixed<const N: usize>(text: &str) -> [u16; N] {
    let mut out = [0u16; N];
    for (dst, ch) in out.iter_mut().take(N - 1).zip(text.encode_utf16()) {
        *dst = ch;
    }
    out
}

fn registration_properties() -> ApoRegProperties {
    ApoRegProperties {
        clsid: CLSID_DECKPAD_APO,
        flags: DECKPAD_APO_FLAGS,
        friendly_name: wide_fixed(DECKPAD_APO_FRIENDLY_NAME),
        copyright_info: wide_fixed(DECKPAD_APO_COPYRIGHT),
        major_version: DECKPAD_APO_VERSION_MAJOR,
        minor_version: DECKPAD_APO_VERSION_MINOR,
        min_input_connections: 1,
        max_input_connections: 1,
        min_output_connections: 1,
        max_output_connections: 1,
        max_instances: DECKPAD_APO_MAX_INSTANCES,
        num_apo_interfaces: 1,
        iid_apo_interface_list: [IID_IAUDIOPROCESSINGOBJECT_GUID],
    }
}

#[cfg(windows)]
#[link(name = "ole32")]
unsafe extern "system" {
    fn CoTaskMemAlloc(cb: usize) -> *mut c_void;
    fn PropVariantClear(pvar: *mut PropVariant) -> i32;
}

#[cfg(all(windows, test))]
#[link(name = "ole32")]
unsafe extern "system" {
    fn CoTaskMemFree(pv: *mut c_void);
}

fn alloc_reg_properties(props: ApoRegProperties) -> *mut ApoRegProperties {
    #[cfg(windows)]
    {
        // SAFETY: CoTaskMemAlloc returns COM-task memory sized for APO_REG_PROPERTIES.
        let ptr = unsafe { CoTaskMemAlloc(size_of::<ApoRegProperties>()) }
            .cast::<ApoRegProperties>();
        if ptr.is_null() {
            return ptr;
        }
        // SAFETY: ptr is writable for size_of::<ApoRegProperties>() bytes; props is Copy.
        unsafe { ptr::write(ptr, props) };
        ptr
    }
    #[cfg(not(windows))]
    {
        Box::into_raw(Box::new(props))
    }
}

#[cfg(test)]
fn free_reg_properties(ptr: *mut ApoRegProperties) {
    if ptr.is_null() {
        return;
    }
    #[cfg(windows)]
    {
        // SAFETY: ptr came from alloc_reg_properties via CoTaskMemAlloc.
        unsafe { CoTaskMemFree(ptr.cast()) };
    }
    #[cfg(not(windows))]
    {
        // SAFETY: ptr came from alloc_reg_properties via Box::into_raw.
        unsafe { drop(Box::from_raw(ptr)) };
    }
}

fn prop_variant_clear(pv: &mut PropVariant) {
    #[cfg(windows)]
    {
        // SAFETY: pv is zero-initialized or filled by IPropertyStore::GetValue.
        unsafe {
            let _ = PropVariantClear(pv);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = pv;
    }
}

fn read_endpoint_guid(store: *mut IPropertyStore) -> Option<String> {
    if store.is_null() {
        return None;
    }
    // SAFETY: store is a COM interface pointer whose first field is the vtable pointer.
    let vtbl = unsafe { (*store).lp_vtbl };
    if vtbl.is_null() {
        return None;
    }
    let key = PropertyKey {
        fmtid: PKEY_AUDIOENDPOINT_GUID_FMTID,
        pid: PKEY_AUDIOENDPOINT_GUID_PID,
    };
    let mut pv = PropVariant {
        vt: 0,
        reserved: [0; 3],
        data: [0; 2],
    };
    // SAFETY: store/vtbl are live and pv is a writable PROPVARIANT.
    let hr = unsafe { ((*vtbl).get_value)(store.cast(), &key, &mut pv) };
    let mut result = None;
    if hr == S_OK && pv.vt == VT_LPWSTR {
        let text = pv.data[0] as *const u16;
        if !text.is_null() {
            let mut len = 0usize;
            // SAFETY: the property store returns a NUL-terminated UTF-16 string.
            while len < 1024 && unsafe { *text.add(len) } != 0 {
                len += 1;
            }
            // SAFETY: `len` elements were just validated as readable.
            let slice = unsafe { std::slice::from_raw_parts(text, len) };
            result = Some(String::from_utf16_lossy(slice));
        }
    }
    prop_variant_clear(&mut pv);
    result
}

fn validate_float_format(format: &UncompressedAudioFormat) -> Result<FloatFormat, i32> {
    if format.guid_format_type != KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_GUID
        || format.dw_bytes_per_sample_container != 4
        || format.dw_valid_bits_per_sample != 32
        || format.dw_samples_per_frame == 0
        || format.dw_samples_per_frame > 4096
    {
        return Err(APOERR_FORMAT_NOT_SUPPORTED);
    }
    let fps = format.f_frames_per_second;
    if !fps.is_finite() || fps <= 0.0 || fps > u32::MAX as f32 {
        return Err(APOERR_FORMAT_NOT_SUPPORTED);
    }
    let rounded = fps.round();
    if rounded < 1.0 {
        return Err(APOERR_FORMAT_NOT_SUPPORTED);
    }
    Ok(FloatFormat {
        sample_rate: rounded as u32,
        channels: format.dw_samples_per_frame as u16,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FloatFormat {
    sample_rate: u32,
    channels: u16,
}

fn read_float_format(format: *mut IAudioMediaType) -> Result<FloatFormat, i32> {
    if format.is_null() {
        return Err(E_INVALIDARG);
    }
    // SAFETY: format is a COM interface pointer; read its vtable pointer.
    let vtbl = unsafe { (*format).lp_vtbl };
    if vtbl.is_null() {
        return Err(APOERR_FORMAT_NOT_SUPPORTED);
    }
    let mut raw = UncompressedAudioFormat {
        guid_format_type: Guid::new(0, 0, 0, [0; 8]),
        dw_samples_per_frame: 0,
        dw_bytes_per_sample_container: 0,
        dw_valid_bits_per_sample: 0,
        f_frames_per_second: 0.0,
        dw_channel_mask: 0,
    };
    // SAFETY: format/vtbl are live COM objects; GetUncompressedAudioFormat fills raw.
    let hr = unsafe { ((*vtbl).get_uncompressed_audio_format)(format.cast(), &mut raw) };
    if hr != S_OK {
        return Err(APOERR_FORMAT_NOT_SUPPORTED);
    }
    validate_float_format(&raw)
}

fn check_format_supported(
    opposite: *mut IAudioMediaType,
    requested: *mut IAudioMediaType,
    pp_supported: *mut *mut IAudioMediaType,
) -> i32 {
    if !pp_supported.is_null() {
        // SAFETY: pp_supported is a writable out-pointer.
        unsafe { *pp_supported = ptr::null_mut() };
    }
    if requested.is_null() {
        return E_INVALIDARG;
    }
    let req = match read_float_format(requested) {
        Ok(format) => format,
        Err(err) => return err,
    };
    if !opposite.is_null() {
        let opp = match read_float_format(opposite) {
            Ok(format) => format,
            Err(err) => return err,
        };
        if opp != req {
            return APOERR_INVALID_CONNECTION_FORMAT;
        }
    }
    if pp_supported.is_null() {
        return S_OK;
    }
    // SAFETY: requested was validated above, so its vtable is readable.
    let vtbl = unsafe { (*requested).lp_vtbl };
    if vtbl.is_null() {
        return APOERR_FORMAT_NOT_SUPPORTED;
    }
    // SAFETY: requested is a live COM interface; return it with a caller-owned reference.
    unsafe {
        let _ = ((*vtbl).add_ref)(requested.cast::<c_void>());
        *pp_supported = requested;
    }
    S_OK
}

impl DeckPadApoObject {
    fn new() -> Self {
        Self {
            apo: ApoInterface { vtbl: &APO_VTBL },
            config: ConfigInterface { vtbl: &CONFIG_VTBL },
            rt: RtInterface { vtbl: &RT_VTBL },
            effects: EffectsInterface {
                vtbl: &SYSTEM_EFFECTS_VTBL,
            },
            refs: AtomicU32::new(1),
            control: Mutex::new(ControlState::default()),
            runtime: UnsafeCell::new(None),
        }
    }

    fn control_state(&self) -> MutexGuard<'_, ControlState> {
        self.control
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    fn query_interface(&self, riid: *const Guid, ppv: *mut *mut c_void) -> i32 {
        if ppv.is_null() {
            return E_POINTER;
        }
        // SAFETY: ppv is a writable out-pointer.
        unsafe { *ppv = ptr::null_mut() };
        if riid.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: riid is non-null; read_unaligned tolerates alignment.
        let iid = unsafe { ptr::read_unaligned(riid) };
        let interface: *mut c_void = if iid == IID_IUNKNOWN_GUID
            || iid == IID_IAUDIOPROCESSINGOBJECT_GUID
        {
            ptr::addr_of!(self.apo).cast_mut().cast::<c_void>()
        } else if iid == IID_IAUDIOPROCESSINGOBJECTCONFIGURATION_GUID {
            ptr::addr_of!(self.config).cast_mut().cast::<c_void>()
        } else if iid == IID_IAUDIOPROCESSINGOBJECTRT_GUID {
            ptr::addr_of!(self.rt).cast_mut().cast::<c_void>()
        } else if iid == IID_IAUDIOSYSTEMEFFECTS_GUID || iid == IID_IAUDIOSYSTEMEFFECTS2_GUID {
            ptr::addr_of!(self.effects).cast_mut().cast::<c_void>()
        } else {
            return E_NOINTERFACE;
        };
        self.add_ref();
        // SAFETY: ppv is writable and interface points into this live object.
        unsafe { *ppv = interface };
        S_OK
    }

    fn add_ref(&self) -> u32 {
        self.refs.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn reset(&self) -> i32 {
        S_OK
    }

    fn get_latency(&self, p_time: *mut i64) -> i32 {
        if p_time.is_null() {
            return E_POINTER;
        }
        // SAFETY: p_time is a writable out-pointer.
        unsafe { *p_time = 0 };
        S_OK
    }

    fn get_registration_properties(&self, pp_reg_props: *mut *mut ApoRegProperties) -> i32 {
        if pp_reg_props.is_null() {
            return E_POINTER;
        }
        // SAFETY: pp_reg_props is a writable out-pointer.
        unsafe { *pp_reg_props = ptr::null_mut() };
        let ptr = alloc_reg_properties(registration_properties());
        if ptr.is_null() {
            return E_OUTOFMEMORY;
        }
        // SAFETY: pp_reg_props is writable.
        unsafe { *pp_reg_props = ptr };
        S_OK
    }

    fn initialize(&self, cb_data_size: u32, pby_data: *mut u8) -> i32 {
        if pby_data.is_null()
            || (cb_data_size as usize != size_of::<ApoInitSystemEffects>()
                && cb_data_size as usize != size_of::<ApoInitSystemEffects2>())
        {
            return E_INVALIDARG;
        }
        // SAFETY: cb_data_size >= size_of::<ApoInitSystemEffects>(), so the pointer
        // field at offset 0x18 is readable; read_unaligned tolerates alignment.
        let store = unsafe {
            ptr::read_unaligned(
                pby_data
                    .add(offset_of!(ApoInitSystemEffects, p_apo_endpoint_properties))
                    .cast::<*mut IPropertyStore>(),
            )
        };
        let endpoint_guid = read_endpoint_guid(store);
        let mut state = self.control_state();
        state.initialized = true;
        state.endpoint_guid = endpoint_guid;
        S_OK
    }

    fn get_input_channel_count(&self, pu32_channel_count: *mut u32) -> i32 {
        if pu32_channel_count.is_null() {
            return E_POINTER;
        }
        let state = self.control_state();
        if let Some(locked) = state.locked {
            // SAFETY: pu32_channel_count is a writable out-pointer.
            unsafe { *pu32_channel_count = locked.channels as u32 };
            S_OK
        } else if state.initialized {
            // SAFETY: pu32_channel_count is a writable out-pointer.
            unsafe { *pu32_channel_count = 0 };
            S_OK
        } else {
            APOERR_NOT_INITIALIZED
        }
    }

    fn lock_for_process(
        &self,
        num_in: u32,
        pp_in: *const *mut ApoConnectionDescriptor,
        num_out: u32,
        pp_out: *const *mut ApoConnectionDescriptor,
    ) -> i32 {
        if pp_in.is_null() || pp_out.is_null() {
            return E_POINTER;
        }
        if num_in != 1 || num_out != 1 {
            return APOERR_NUM_CONNECTIONS_INVALID;
        }
        // SAFETY: pp_in/pp_out each point to an array of at least one descriptor pointer.
        let in_desc_ptr = unsafe { *pp_in };
        let out_desc_ptr = unsafe { *pp_out };
        if in_desc_ptr.is_null() || out_desc_ptr.is_null() {
            return E_INVALIDARG;
        }
        // SAFETY: descriptor pointers are valid for the duration of the call.
        let in_desc = unsafe { &*in_desc_ptr };
        let out_desc = unsafe { &*out_desc_ptr };
        if in_desc.signature != APO_CONNECTION_DESCRIPTOR_SIGNATURE
            || out_desc.signature != APO_CONNECTION_DESCRIPTOR_SIGNATURE
        {
            return APOERR_INVALID_CONNECTION_FORMAT;
        }
        let in_format = match read_float_format(in_desc.p_format) {
            Ok(format) => format,
            Err(err) => {
                return if err == E_INVALIDARG {
                    err
                } else {
                    APOERR_INVALID_CONNECTION_FORMAT
                };
            }
        };
        let out_format = match read_float_format(out_desc.p_format) {
            Ok(format) => format,
            Err(err) => {
                return if err == E_INVALIDARG {
                    err
                } else {
                    APOERR_INVALID_CONNECTION_FORMAT
                };
            }
        };
        if in_format != out_format {
            return APOERR_INVALID_CONNECTION_FORMAT;
        }
        if in_desc.p_buffer != 0 && in_desc.p_buffer == out_desc.p_buffer {
            return APOERR_BUFFERS_OVERLAP;
        }

        let mut state = self.control_state();
        if state.locked.is_some() {
            return APOERR_APO_LOCKED;
        }
        let processor = match ApoProcessor::new(in_format.sample_rate, in_format.channels) {
            Ok(processor) => processor,
            Err(ApoError::InvalidSampleRate | ApoError::InvalidChannels) => {
                return APOERR_INVALID_CONNECTION_FORMAT;
            }
            Err(_) => return APOERR_INVALID_CONNECTION_FORMAT,
        };
        // First try an endpoint-specific mapping (for per-device or isolated tests),
        // then create or open the canonical `Global\DeckPadApo` mapping. Inside
        // `audiodg.exe` (LOCAL SERVICE), we hold `SeCreateGlobalPrivilege` so creating
        // the `Global\` mapping with a permissive NULL DACL lets a non-elevated
        // `deckpad-daemon` open it without admin privileges.
        let default_capacity = ((u64::from(in_format.sample_rate.max(1))
            * u64::from(in_format.channels.max(1))
            / 4)
            .max(256))
            .min(u64::from(u32::MAX)) as u32;
        let mapping = SharedApoMapping::open(&apo_mapping_name(state.endpoint_guid.as_deref()))
            .ok()
            .or_else(|| {
                SharedApoMapping::create_or_open(
                    &apo_mapping_name(None),
                    in_format.sample_rate,
                    in_format.channels,
                    default_capacity,
                )
                .ok()
            });
        // SAFETY: COM contract serializes LockForProcess/UnlockForProcess against
        // APOProcess; no RT call is in flight while the runtime state is installed.
        unsafe { *self.runtime.get() = Some(ApoRuntime { processor, mapping }) };
        state.locked = Some(LockedFormat {
            channels: in_format.channels,
        });
        S_OK
    }

    fn unlock_for_process(&self) -> i32 {
        let mut state = self.control_state();
        // SAFETY: COM contract serializes UnlockForProcess against APOProcess; no RT
        // call is in flight while the runtime state is removed.
        let runtime = unsafe { (*self.runtime.get()).take() };
        if runtime.is_none() {
            return APOERR_ALREADY_UNLOCKED;
        }
        state.locked = None;
        drop(state);
        drop(runtime);
        S_OK
    }

    fn apo_process(
        &self,
        num_inputs: u32,
        inputs: *const *mut ApoConnectionProperty,
        num_outputs: u32,
        outputs: *mut *mut ApoConnectionProperty,
    ) {
        if num_inputs != 1 || num_outputs != 1 || inputs.is_null() || outputs.is_null() {
            return;
        }
        // SAFETY: inputs/outputs point to single-element pointer arrays.
        let input_ptr = unsafe { *inputs };
        let output_ptr = unsafe { *outputs };
        if input_ptr.is_null() || output_ptr.is_null() || input_ptr == output_ptr {
            return;
        }
        // SAFETY: input_ptr is a valid APO_CONNECTION_PROPERTY for this call.
        let input_prop = unsafe { &*input_ptr };
        let input_flag = match BufferFlag::from_u32(input_prop.buffer_flags) {
            Some(BufferFlag::Invalid) | None => return,
            Some(flag) => flag,
        };
        let in_buffer = input_prop.p_buffer;
        let valid_frames = input_prop.valid_frame_count;
        // SAFETY: output_ptr is a distinct valid APO_CONNECTION_PROPERTY for this call.
        let out_buffer = unsafe { (*output_ptr).p_buffer };

        // SAFETY: COM contract guarantees LockForProcess completed and control calls
        // (LockForProcess/UnlockForProcess) are not concurrent with APOProcess.
        let runtime = unsafe { (*self.runtime.get()).as_ref() };
        let Some(runtime) = runtime else {
            return;
        };
        let channels = runtime.processor.channels() as usize;
        let frames = valid_frames as usize;
        let Some(total) = frames.checked_mul(channels) else {
            return;
        };
        if total == 0 {
            let flag = if input_flag == BufferFlag::Silent {
                BufferFlag::Silent
            } else {
                BufferFlag::Valid
            };
            // SAFETY: output_ptr is a distinct valid APO_CONNECTION_PROPERTY.
            let output_prop = unsafe { &mut *output_ptr };
            output_prop.valid_frame_count = 0;
            output_prop.buffer_flags = flag.as_u32();
            return;
        }
        if in_buffer == 0 || out_buffer == 0 {
            return;
        }
        let Some(byte_len) = total.checked_mul(size_of::<f32>()) else {
            return;
        };
        let Some(in_end) = in_buffer.checked_add(byte_len) else {
            return;
        };
        let Some(out_end) = out_buffer.checked_add(byte_len) else {
            return;
        };
        // APO_FLAG_INPLACE is clear in the registration flags, so buffers must not overlap.
        if in_buffer < out_end && out_buffer < in_end {
            return;
        }
        // SAFETY: both buffers are non-overlapping, non-null, and sized for total f32s.
        let input_samples = unsafe { std::slice::from_raw_parts(in_buffer as *const f32, total) };
        // SAFETY: out_buffer is distinct from in_buffer and sized for total f32s.
        let output_samples =
            unsafe { std::slice::from_raw_parts_mut(out_buffer as *mut f32, total) };
        let ring = runtime.mapping.as_ref().and_then(|m| m.ring().ok());
        let output_flag =
            runtime
                .processor
                .process_block(ring.as_ref(), input_flag, input_samples, output_samples, frames);
        if output_flag == BufferFlag::Invalid {
            return;
        }
        // SAFETY: output_ptr is a distinct valid APO_CONNECTION_PROPERTY.
        let output_prop = unsafe { &mut *output_ptr };
        output_prop.valid_frame_count = valid_frames;
        output_prop.buffer_flags = output_flag.as_u32();
    }
}

unsafe fn release_object(object: *mut DeckPadApoObject) -> u32 {
    // SAFETY: object is a live DeckPadApoObject pointer owned by a caller reference.
    unsafe {
        let refs = &(*object).refs;
        let mut current = refs.load(Ordering::Acquire);
        loop {
            if current == 0 {
                return 0;
            }
            match refs.compare_exchange_weak(
                current,
                current - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    if current == 1 {
                        drop(Box::from_raw(object));
                        crate::com::decrement_live_objects();
                    }
                    return current - 1;
                }
                Err(actual) => current = actual,
            }
        }
    }
}

pub(crate) fn create_apo_object() -> *mut DeckPadApoObject {
    let object = Box::into_raw(Box::new(DeckPadApoObject::new()));
    crate::com::increment_live_objects();
    object
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub(crate) fn query_apo_interface(
    object: *mut DeckPadApoObject,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> i32 {
    if object.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: object is a live pointer returned by create_apo_object.
    let object_ref = unsafe { &*object };
    object_ref.query_interface(riid, ppv)
}

#[allow(clippy::not_unsafe_ptr_arg_deref)]
pub(crate) fn release_apo_object(object: *mut DeckPadApoObject) -> u32 {
    if object.is_null() {
        return 0;
    }
    // SAFETY: object is a live primary interface pointer owning a caller reference.
    unsafe { release_object(object) }
}

unsafe fn interface_to_object(this: *mut c_void, offset: usize) -> *mut DeckPadApoObject {
    // SAFETY: `this` points to an interface sub-object embedded at `offset` in a
    // live DeckPadApoObject.
    unsafe { this.cast::<u8>().sub(offset).cast::<DeckPadApoObject>() }
}

macro_rules! iunknown_thunks {
    ($qi:ident, $add:ident, $rel:ident, $offset:expr) => {
        unsafe extern "system" fn $qi(
            this: *mut c_void,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> i32 {
            if this.is_null() {
                return E_INVALIDARG;
            }
            // SAFETY: `this` is a live interface sub-object pointer.
            let object = unsafe { interface_to_object(this, $offset) };
            // SAFETY: object is live for this call.
            unsafe { (*object).query_interface(riid, ppv) }
        }

        unsafe extern "system" fn $add(this: *mut c_void) -> u32 {
            if this.is_null() {
                return 0;
            }
            // SAFETY: `this` is a live interface sub-object pointer.
            let object = unsafe { interface_to_object(this, $offset) };
            // SAFETY: object is live for this call.
            unsafe { (*object).add_ref() }
        }

        unsafe extern "system" fn $rel(this: *mut c_void) -> u32 {
            if this.is_null() {
                return 0;
            }
            // SAFETY: `this` is a live interface sub-object pointer.
            let object = unsafe { interface_to_object(this, $offset) };
            // SAFETY: object owns the reference being released.
            unsafe { release_object(object) }
        }
    };
}

iunknown_thunks!(apo_query_interface, apo_add_ref, apo_release, 0);
iunknown_thunks!(
    config_query_interface,
    config_add_ref,
    config_release,
    offset_of!(DeckPadApoObject, config)
);
iunknown_thunks!(
    rt_query_interface,
    rt_add_ref,
    rt_release,
    offset_of!(DeckPadApoObject, rt)
);
iunknown_thunks!(
    effects_query_interface,
    effects_add_ref,
    effects_release,
    offset_of!(DeckPadApoObject, effects)
);

unsafe extern "system" fn apo_reset(this: *mut c_void) -> i32 {
    if this.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: primary interface pointer for a live object at offset 0.
    let object = unsafe { interface_to_object(this, 0) };
    // SAFETY: object is live for this call.
    unsafe { (*object).reset() }
}

unsafe extern "system" fn apo_get_latency(this: *mut c_void, p_time: *mut i64) -> i32 {
    if this.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: primary interface pointer for a live object at offset 0.
    let object = unsafe { interface_to_object(this, 0) };
    // SAFETY: object is live for this call.
    unsafe { (*object).get_latency(p_time) }
}

unsafe extern "system" fn apo_get_registration_properties(
    this: *mut c_void,
    pp_reg_props: *mut *mut ApoRegProperties,
) -> i32 {
    if this.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: primary interface pointer for a live object at offset 0.
    let object = unsafe { interface_to_object(this, 0) };
    // SAFETY: object is live for this call.
    unsafe { (*object).get_registration_properties(pp_reg_props) }
}

unsafe extern "system" fn apo_initialize(
    this: *mut c_void,
    cb_data_size: u32,
    pby_data: *mut u8,
) -> i32 {
    if this.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: primary interface pointer for a live object at offset 0.
    let object = unsafe { interface_to_object(this, 0) };
    // SAFETY: object is live for this call.
    unsafe { (*object).initialize(cb_data_size, pby_data) }
}

unsafe extern "system" fn apo_is_input_format_supported(
    this: *mut c_void,
    opposite: *mut IAudioMediaType,
    requested: *mut IAudioMediaType,
    pp_supported: *mut *mut IAudioMediaType,
) -> i32 {
    if this.is_null() {
        return E_INVALIDARG;
    }
    check_format_supported(opposite, requested, pp_supported)
}

unsafe extern "system" fn apo_is_output_format_supported(
    this: *mut c_void,
    opposite: *mut IAudioMediaType,
    requested: *mut IAudioMediaType,
    pp_supported: *mut *mut IAudioMediaType,
) -> i32 {
    if this.is_null() {
        return E_INVALIDARG;
    }
    check_format_supported(opposite, requested, pp_supported)
}

unsafe extern "system" fn apo_get_input_channel_count(
    this: *mut c_void,
    pu32_channel_count: *mut u32,
) -> i32 {
    if this.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: primary interface pointer for a live object at offset 0.
    let object = unsafe { interface_to_object(this, 0) };
    // SAFETY: object is live for this call.
    unsafe { (*object).get_input_channel_count(pu32_channel_count) }
}

unsafe extern "system" fn config_lock_for_process(
    this: *mut c_void,
    num_in: u32,
    pp_in: *const *mut ApoConnectionDescriptor,
    num_out: u32,
    pp_out: *const *mut ApoConnectionDescriptor,
) -> i32 {
    if this.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: configuration interface pointer for a live object.
    let object = unsafe {
        interface_to_object(this, offset_of!(DeckPadApoObject, config))
    };
    // SAFETY: object is live for this call.
    unsafe { (*object).lock_for_process(num_in, pp_in, num_out, pp_out) }
}

unsafe extern "system" fn config_unlock_for_process(this: *mut c_void) -> i32 {
    if this.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: configuration interface pointer for a live object.
    let object = unsafe {
        interface_to_object(this, offset_of!(DeckPadApoObject, config))
    };
    // SAFETY: object is live for this call.
    unsafe { (*object).unlock_for_process() }
}

unsafe extern "system" fn rt_apo_process(
    this: *mut c_void,
    num_inputs: u32,
    inputs: *const *mut ApoConnectionProperty,
    num_outputs: u32,
    outputs: *mut *mut ApoConnectionProperty,
) {
    if this.is_null() {
        return;
    }
    // SAFETY: RT interface pointer for a live object.
    let object = unsafe { interface_to_object(this, offset_of!(DeckPadApoObject, rt)) };
    // SAFETY: object is live for this call.
    unsafe { (*object).apo_process(num_inputs, inputs, num_outputs, outputs) }
}

unsafe extern "system" fn rt_calc_input_frames(_this: *mut c_void, frames: u32) -> u32 {
    frames
}

unsafe extern "system" fn rt_calc_output_frames(_this: *mut c_void, frames: u32) -> u32 {
    frames
}

static APO_VTBL: IAudioProcessingObjectVtbl = IAudioProcessingObjectVtbl {
    query_interface: apo_query_interface,
    add_ref: apo_add_ref,
    release: apo_release,
    reset: apo_reset,
    get_latency: apo_get_latency,
    get_registration_properties: apo_get_registration_properties,
    initialize: apo_initialize,
    is_input_format_supported: apo_is_input_format_supported,
    is_output_format_supported: apo_is_output_format_supported,
    get_input_channel_count: apo_get_input_channel_count,
};

static CONFIG_VTBL: IAudioProcessingObjectConfigurationVtbl =
    IAudioProcessingObjectConfigurationVtbl {
        query_interface: config_query_interface,
        add_ref: config_add_ref,
        release: config_release,
        lock_for_process: config_lock_for_process,
        unlock_for_process: config_unlock_for_process,
    };

static RT_VTBL: IAudioProcessingObjectRTVtbl = IAudioProcessingObjectRTVtbl {
    query_interface: rt_query_interface,
    add_ref: rt_add_ref,
    release: rt_release,
    apo_process: rt_apo_process,
    calc_input_frames: rt_calc_input_frames,
    calc_output_frames: rt_calc_output_frames,
};

unsafe extern "system" fn effects_get_effects_list(
    this: *mut c_void,
    pp_effects_ids: *mut *mut Guid,
    pc_effects: *mut u32,
    _event: *mut c_void,
) -> i32 {
    if this.is_null() {
        return E_INVALIDARG;
    }
    if pp_effects_ids.is_null() || pc_effects.is_null() {
        return E_POINTER;
    }
    // SAFETY: both out-pointers were validated non-null above.
    unsafe {
        *pp_effects_ids = ptr::null_mut();
        *pc_effects = 0;
    }
    S_OK
}

static SYSTEM_EFFECTS_VTBL: IAudioSystemEffects2Vtbl = IAudioSystemEffects2Vtbl {
    query_interface: effects_query_interface,
    add_ref: effects_add_ref,
    release: effects_release,
    get_effects_list: effects_get_effects_list,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::com::{
        CLSID_DECKPAD_APO, DllCanUnloadNow, DllGetClassObject, E_NOTIMPL,
        IID_ICLASSFACTORY_GUID, S_FALSE, lock_com_tests,
    };
    use std::sync::atomic::AtomicU32;

    const APO_CONNECTION_PROPERTY_SIGNATURE: u32 = 0x4143_5053; // MSVC 'ACPS'

    fn approx(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-5, "expected {b}, got {a}");
    }

    fn utf16_string(fixed: &[u16]) -> String {
        let len = fixed.iter().position(|&c| c == 0).unwrap_or(fixed.len());
        String::from_utf16_lossy(&fixed[..len])
    }

    unsafe fn release_unknown(ptr: *mut c_void) -> u32 {
        let vtbl = unsafe { &**(ptr.cast::<*const IUnknownVtbl>()) };
        unsafe { (vtbl.release)(ptr) }
    }

    fn run_apo_process(
        rt: *mut c_void,
        rt_vtbl: &IAudioProcessingObjectRTVtbl,
        input: &mut [f32],
        output: &mut [f32],
        valid_frames: u32,
        input_flag: BufferFlag,
        initial_output: (u32, u32),
    ) -> (u32, u32) {
        let mut in_prop = ApoConnectionProperty {
            p_buffer: input.as_mut_ptr() as usize,
            valid_frame_count: valid_frames,
            buffer_flags: input_flag.as_u32(),
            signature: APO_CONNECTION_PROPERTY_SIGNATURE,
        };
        let mut out_prop = ApoConnectionProperty {
            p_buffer: output.as_mut_ptr() as usize,
            valid_frame_count: initial_output.0,
            buffer_flags: initial_output.1,
            signature: APO_CONNECTION_PROPERTY_SIGNATURE,
        };
        let in_props = [&mut in_prop as *mut ApoConnectionProperty];
        let mut out_props = [&mut out_prop as *mut ApoConnectionProperty];
        unsafe {
            (rt_vtbl.apo_process)(rt, 1, in_props.as_ptr(), 1, out_props.as_mut_ptr());
        }
        (out_prop.valid_frame_count, out_prop.buffer_flags)
    }

    #[repr(C)]
    struct FakeMediaType {
        vtbl: *const IAudioMediaTypeVtbl,
        format: UncompressedAudioFormat,
        refs: AtomicU32,
    }

    impl FakeMediaType {
        fn new(format: UncompressedAudioFormat) -> Self {
            Self {
                vtbl: &FAKE_MEDIA_TYPE_VTBL,
                format,
                refs: AtomicU32::new(1),
            }
        }

        fn as_interface(&mut self) -> *mut IAudioMediaType {
            (self as *mut FakeMediaType).cast::<IAudioMediaType>()
        }
    }

    unsafe extern "system" fn fake_media_qi(
        _this: *mut c_void,
        _riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> i32 {
        if !ppv.is_null() {
            unsafe { *ppv = ptr::null_mut() };
        }
        E_NOINTERFACE
    }

    unsafe extern "system" fn fake_media_add_ref(this: *mut c_void) -> u32 {
        let media = unsafe { &*this.cast::<FakeMediaType>() };
        media.refs.fetch_add(1, Ordering::AcqRel) + 1
    }

    unsafe extern "system" fn fake_media_release(this: *mut c_void) -> u32 {
        let media = unsafe { &*this.cast::<FakeMediaType>() };
        let mut current = media.refs.load(Ordering::Acquire);
        loop {
            if current == 0 {
                return 0;
            }
            match media.refs.compare_exchange_weak(
                current,
                current - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return current - 1,
                Err(actual) => current = actual,
            }
        }
    }

    unsafe extern "system" fn fake_media_is_compressed(
        _this: *mut c_void,
        compressed: *mut i32,
    ) -> i32 {
        if compressed.is_null() {
            return E_POINTER;
        }
        unsafe { *compressed = 0 };
        S_OK
    }

    unsafe extern "system" fn fake_media_is_equal(
        _this: *mut c_void,
        _other: *mut IAudioMediaType,
        flags: *mut u32,
    ) -> i32 {
        if flags.is_null() {
            return E_POINTER;
        }
        unsafe { *flags = 0 };
        S_OK
    }

    unsafe extern "system" fn fake_media_get_audio_format(_this: *mut c_void) -> *const c_void {
        ptr::null()
    }

    unsafe extern "system" fn fake_media_get_uncompressed(
        this: *mut c_void,
        format: *mut UncompressedAudioFormat,
    ) -> i32 {
        if format.is_null() {
            return E_POINTER;
        }
        let media = unsafe { &*this.cast::<FakeMediaType>() };
        unsafe { *format = media.format };
        S_OK
    }

    static FAKE_MEDIA_TYPE_VTBL: IAudioMediaTypeVtbl = IAudioMediaTypeVtbl {
        query_interface: fake_media_qi,
        add_ref: fake_media_add_ref,
        release: fake_media_release,
        is_compressed_format: fake_media_is_compressed,
        is_equal: fake_media_is_equal,
        get_audio_format: fake_media_get_audio_format,
        get_uncompressed_audio_format: fake_media_get_uncompressed,
    };

    fn float_format(sample_rate: f32, channels: u32) -> UncompressedAudioFormat {
        UncompressedAudioFormat {
            guid_format_type: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT_GUID,
            dw_samples_per_frame: channels,
            dw_bytes_per_sample_container: 4,
            dw_valid_bits_per_sample: 32,
            f_frames_per_second: sample_rate,
            dw_channel_mask: 3,
        }
    }

    fn pcm16_format(sample_rate: f32, channels: u32) -> UncompressedAudioFormat {
        UncompressedAudioFormat {
            guid_format_type: Guid::new(
                0x0000_0001,
                0x0000,
                0x0010,
                [0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71],
            ),
            dw_samples_per_frame: channels,
            dw_bytes_per_sample_container: 2,
            dw_valid_bits_per_sample: 16,
            f_frames_per_second: sample_rate,
            dw_channel_mask: 3,
        }
    }

    #[repr(C)]
    struct FakePropertyStore {
        vtbl: *const IPropertyStoreVtbl,
        guid_ptr: *mut u16,
    }

    #[cfg(windows)]
    fn alloc_guid_string(text: &str) -> *mut u16 {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let byte_len = wide.len() * size_of::<u16>();
        // SAFETY: CoTaskMemAlloc allocates memory PropVariantClear can free.
        let ptr = unsafe { super::CoTaskMemAlloc(byte_len) }.cast::<u16>();
        assert!(!ptr.is_null());
        // SAFETY: ptr is writable for wide.len() u16s.
        unsafe { ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len()) };
        ptr
    }

    #[cfg(not(windows))]
    fn alloc_guid_string(text: &str) -> *mut u16 {
        let mut wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let ptr = wide.as_mut_ptr();
        std::mem::forget(wide);
        ptr
    }

    impl FakePropertyStore {
        fn new(endpoint_guid: &str) -> Self {
            Self {
                vtbl: &FAKE_PROPERTY_STORE_VTBL,
                guid_ptr: alloc_guid_string(endpoint_guid),
            }
        }

        fn as_interface(&mut self) -> *mut IPropertyStore {
            (self as *mut FakePropertyStore).cast::<IPropertyStore>()
        }
    }

    unsafe extern "system" fn fake_prop_qi(
        _this: *mut c_void,
        _riid: *const Guid,
        ppv: *mut *mut c_void,
    ) -> i32 {
        if !ppv.is_null() {
            unsafe { *ppv = ptr::null_mut() };
        }
        E_NOINTERFACE
    }

    unsafe extern "system" fn fake_prop_add_ref(_this: *mut c_void) -> u32 {
        1
    }

    unsafe extern "system" fn fake_prop_release(_this: *mut c_void) -> u32 {
        1
    }

    unsafe extern "system" fn fake_prop_get_count(
        _this: *mut c_void,
        count: *mut u32,
    ) -> i32 {
        if count.is_null() {
            return E_POINTER;
        }
        unsafe { *count = 1 };
        S_OK
    }

    unsafe extern "system" fn fake_prop_get_at(
        _this: *mut c_void,
        _index: u32,
        key: *mut PropertyKey,
    ) -> i32 {
        if key.is_null() {
            return E_POINTER;
        }
        unsafe {
            *key = PropertyKey {
                fmtid: PKEY_AUDIOENDPOINT_GUID_FMTID,
                pid: PKEY_AUDIOENDPOINT_GUID_PID,
            };
        }
        S_OK
    }

    unsafe extern "system" fn fake_prop_get_value(
        this: *mut c_void,
        key: *const PropertyKey,
        value: *mut PropVariant,
    ) -> i32 {
        if key.is_null() || value.is_null() {
            return E_POINTER;
        }
        let store = unsafe { &*this.cast::<FakePropertyStore>() };
        let key = unsafe { &*key };
        unsafe {
            *value = PropVariant {
                vt: 0,
                reserved: [0; 3],
                data: [0; 2],
            };
        }
        if key.fmtid == PKEY_AUDIOENDPOINT_GUID_FMTID && key.pid == PKEY_AUDIOENDPOINT_GUID_PID {
            unsafe {
                (*value).vt = VT_LPWSTR;
                (*value).data[0] = store.guid_ptr as u64;
            }
        }
        S_OK
    }

    unsafe extern "system" fn fake_prop_set_value(
        _this: *mut c_void,
        _key: *const PropertyKey,
        _value: *const PropVariant,
    ) -> i32 {
        E_NOTIMPL
    }

    unsafe extern "system" fn fake_prop_commit(_this: *mut c_void) -> i32 {
        S_OK
    }

    static FAKE_PROPERTY_STORE_VTBL: IPropertyStoreVtbl = IPropertyStoreVtbl {
        query_interface: fake_prop_qi,
        add_ref: fake_prop_add_ref,
        release: fake_prop_release,
        get_count: fake_prop_get_count,
        get_at: fake_prop_get_at,
        get_value: fake_prop_get_value,
        set_value: fake_prop_set_value,
        commit: fake_prop_commit,
    };

    struct ComObject {
        factory: *mut c_void,
        apo: *mut c_void,
        config: *mut c_void,
        rt: *mut c_void,
        effects: *mut c_void,
    }

    fn create_com_object() -> ComObject {
        let mut factory: *mut c_void = ptr::null_mut();
        let hr = DllGetClassObject(&CLSID_DECKPAD_APO, &IID_ICLASSFACTORY_GUID, &mut factory);
        assert_eq!(hr, S_OK);
        assert!(!factory.is_null());
        let factory_vtbl = unsafe {
            &**(factory.cast::<*const crate::com::IClassFactoryVtbl>())
        };
        let mut apo: *mut c_void = ptr::null_mut();
        let hr = unsafe {
            (factory_vtbl.create_instance)(
                factory.cast(),
                ptr::null_mut(),
                &IID_IAUDIOPROCESSINGOBJECT_GUID,
                &mut apo,
            )
        };
        assert_eq!(hr, S_OK);
        assert!(!apo.is_null());
        let apo_vtbl = unsafe { &**(apo.cast::<*const IAudioProcessingObjectVtbl>()) };

        let mut config: *mut c_void = ptr::null_mut();
        let mut rt: *mut c_void = ptr::null_mut();
        let mut effects: *mut c_void = ptr::null_mut();
        for (iid, out) in [
            (IID_IAUDIOPROCESSINGOBJECTCONFIGURATION_GUID, &mut config),
            (IID_IAUDIOPROCESSINGOBJECTRT_GUID, &mut rt),
            (IID_IAUDIOSYSTEMEFFECTS_GUID, &mut effects),
        ] {
            let hr = unsafe { (apo_vtbl.query_interface)(apo, &iid, out) };
            assert_eq!(hr, S_OK);
            assert!(!out.is_null());
        }
        ComObject {
            factory,
            apo,
            config,
            rt,
            effects,
        }
    }

    impl ComObject {
        fn release_all(self) {
            for ptr in [self.effects, self.rt, self.config, self.apo, self.factory] {
                unsafe { release_unknown(ptr) };
            }
        }
    }

    #[test]
    fn apo_abi_layouts_match_windows_headers() {
        assert_eq!(size_of::<ApoRegProperties>(), 0x444);
        assert_eq!(size_of::<UncompressedAudioFormat>(), 36);
        assert_eq!(size_of::<ApoConnectionDescriptor>(), 40);
        assert_eq!(offset_of!(ApoConnectionDescriptor, kind), 0);
        assert_eq!(offset_of!(ApoConnectionDescriptor, p_buffer), 8);
        assert_eq!(offset_of!(ApoConnectionDescriptor, max_frame_count), 16);
        assert_eq!(offset_of!(ApoConnectionDescriptor, p_format), 24);
        assert_eq!(offset_of!(ApoConnectionDescriptor, signature), 32);
        assert_eq!(size_of::<ApoConnectionProperty>(), 24);
        assert_eq!(offset_of!(ApoConnectionProperty, p_buffer), 0);
        assert_eq!(offset_of!(ApoConnectionProperty, valid_frame_count), 8);
        assert_eq!(offset_of!(ApoConnectionProperty, buffer_flags), 12);
        assert_eq!(offset_of!(ApoConnectionProperty, signature), 16);
        assert_eq!(size_of::<ApoInitBaseStruct>(), 20);
        assert_eq!(size_of::<ApoInitSystemEffects>(), 0x38);
        assert_eq!(
            offset_of!(ApoInitSystemEffects, p_apo_endpoint_properties),
            0x18
        );
        assert_eq!(size_of::<ApoInitSystemEffects2>(), 0x58);
        assert_eq!(
            offset_of!(ApoInitSystemEffects2, n_software_io_device_in_collection),
            0x38
        );
        assert_eq!(offset_of!(ApoInitSystemEffects2, audio_processing_mode), 0x40);
        assert_eq!(
            offset_of!(ApoInitSystemEffects2, initialize_for_discovery_only),
            0x50
        );
        assert_eq!(size_of::<PropertyKey>(), 20);
        assert_eq!(APO_CONNECTION_DESCRIPTOR_SIGNATURE, 0x4143_4453);
        assert!(apo_mapping_name(Some("{ABC-123}")).contains("ABC-123"));
    }

    #[test]
    fn com_lifecycle_mixes_audio_promotes_silence_and_releases() {
        let _guard = lock_com_tests();
        let endpoint = "{0CF4C9E2-514C-4388-9A40-F309900B673D}";
        let mut store = FakePropertyStore::new(endpoint);

        let mapping_name = apo_mapping_name(Some(endpoint));
        let producer = SharedApoMapping::create(&mapping_name, 48_000, 2, 64).unwrap();
        producer.set_active(true);
        assert_eq!(producer.push_samples(&[0.1, 0.2, 0.3, 0.4]), 4);

        let mut input_media = FakeMediaType::new(float_format(48_000.0, 2));
        let mut output_media = FakeMediaType::new(float_format(48_000.0, 2));
        let input_media_ptr = input_media.as_interface();
        let output_media_ptr = output_media.as_interface();

        let mut factory: *mut c_void = ptr::null_mut();
        assert_eq!(
            DllGetClassObject(&CLSID_DECKPAD_APO, &IID_ICLASSFACTORY_GUID, &mut factory),
            S_OK
        );
        let factory_vtbl =
            unsafe { &**(factory.cast::<*const crate::com::IClassFactoryVtbl>()) };
        let mut apo: *mut c_void = ptr::null_mut();
        let hr = unsafe {
            (factory_vtbl.create_instance)(
                factory.cast(),
                ptr::null_mut(),
                &IID_IAUDIOPROCESSINGOBJECT_GUID,
                &mut apo,
            )
        };
        assert_eq!(hr, S_OK);
        assert!(!apo.is_null());
        assert_eq!(DllCanUnloadNow(), S_FALSE);

        // Factory release must not unload while the APO object is alive.
        assert_eq!(unsafe { release_unknown(factory) }, 0);
        assert_eq!(DllCanUnloadNow(), S_FALSE);

        let apo_vtbl = unsafe { &**(apo.cast::<*const IAudioProcessingObjectVtbl>()) };

        // Query all interfaces and check pointer adjustment.
        let mut unknown: *mut c_void = ptr::null_mut();
        let mut apo_again: *mut c_void = ptr::null_mut();
        let mut config: *mut c_void = ptr::null_mut();
        let mut rt: *mut c_void = ptr::null_mut();
        let mut effects: *mut c_void = ptr::null_mut();
        assert_eq!(
            unsafe { (apo_vtbl.query_interface)(apo, &IID_IUNKNOWN_GUID, &mut unknown) },
            S_OK
        );
        assert_eq!(unknown, apo);
        assert_eq!(
            unsafe {
                (apo_vtbl.query_interface)(
                    apo,
                    &IID_IAUDIOPROCESSINGOBJECT_GUID,
                    &mut apo_again,
                )
            },
            S_OK
        );
        assert_eq!(apo_again, apo);
        assert_eq!(
            unsafe {
                (apo_vtbl.query_interface)(
                    apo,
                    &IID_IAUDIOPROCESSINGOBJECTCONFIGURATION_GUID,
                    &mut config,
                )
            },
            S_OK
        );
        assert_eq!(
            unsafe {
                (apo_vtbl.query_interface)(apo, &IID_IAUDIOPROCESSINGOBJECTRT_GUID, &mut rt)
            },
            S_OK
        );
        assert_eq!(
            unsafe {
                (apo_vtbl.query_interface)(apo, &IID_IAUDIOSYSTEMEFFECTS_GUID, &mut effects)
            },
            S_OK
        );
        let mut effects2: *mut c_void = ptr::null_mut();
        assert_eq!(
            unsafe {
                (apo_vtbl.query_interface)(apo, &IID_IAUDIOSYSTEMEFFECTS2_GUID, &mut effects2)
            },
            S_OK
        );
        assert_eq!(effects2, effects);
        let effects2_vtbl =
            unsafe { &**(effects2.cast::<*const IAudioSystemEffects2Vtbl>()) };
        let mut effects_ids: *mut Guid = ptr::dangling_mut();
        let mut num_effects = 99u32;
        assert_eq!(
            unsafe {
                (effects2_vtbl.get_effects_list)(
                    effects2,
                    &mut effects_ids,
                    &mut num_effects,
                    ptr::null_mut(),
                )
            },
            S_OK
        );
        assert!(effects_ids.is_null());
        assert_eq!(num_effects, 0);
        assert_eq!(unsafe { release_unknown(effects2) }, 6);
        assert_ne!(config, apo);
        assert_ne!(rt, apo);
        assert_ne!(effects, apo);
        assert_ne!(config, rt);
        assert_ne!(rt, effects);
        let mut unsupported: *mut c_void = ptr::dangling_mut();
        assert_eq!(
            unsafe { (apo_vtbl.query_interface)(apo, &CLSID_DECKPAD_APO, &mut unsupported) },
            E_NOINTERFACE
        );
        assert!(unsupported.is_null());

        let config_vtbl = unsafe {
            &**(config.cast::<*const IAudioProcessingObjectConfigurationVtbl>())
        };
        let rt_vtbl =
            unsafe { &**(rt.cast::<*const IAudioProcessingObjectRTVtbl>()) };

        // QueryInterface from a non-primary sub-object adjusts back to the same object.
        let mut rt_again: *mut c_void = ptr::null_mut();
        assert_eq!(
            unsafe {
                (config_vtbl.query_interface)(config, &IID_IAUDIOPROCESSINGOBJECTRT_GUID, &mut rt_again)
            },
            S_OK
        );
        assert_eq!(rt_again, rt);

        // Registration properties.
        let mut props: *mut ApoRegProperties = ptr::null_mut();
        assert_eq!(
            unsafe { (apo_vtbl.get_registration_properties)(apo, &mut props) },
            S_OK
        );
        assert!(!props.is_null());
        let reg = unsafe { &*props };
        assert_eq!(reg.clsid, CLSID_DECKPAD_APO);
        assert_eq!(reg.flags, 0x0E);
        assert_eq!(utf16_string(&reg.friendly_name), "DeckPad APO");
        assert_eq!(utf16_string(&reg.copyright_info), "Copyright (C) 2026 DeckPad");
        assert_eq!(reg.major_version, 1);
        assert_eq!(reg.minor_version, 0);
        assert_eq!(reg.min_input_connections, 1);
        assert_eq!(reg.max_input_connections, 1);
        assert_eq!(reg.min_output_connections, 1);
        assert_eq!(reg.max_output_connections, 1);
        assert_eq!(reg.max_instances, u32::MAX);
        assert_eq!(reg.num_apo_interfaces, 1);
        assert_eq!(
            reg.iid_apo_interface_list[0],
            IID_IAUDIOPROCESSINGOBJECT_GUID
        );
        free_reg_properties(props);

        assert_eq!(unsafe { (apo_vtbl.reset)(apo) }, S_OK);
        let mut latency = -1i64;
        assert_eq!(unsafe { (apo_vtbl.get_latency)(apo, &mut latency) }, S_OK);
        assert_eq!(latency, 0);

        // Not initialized yet; then initialize with an APOInitSystemEffects blob.
        let mut channel_count = 99u32;
        assert_eq!(
            unsafe { (apo_vtbl.get_input_channel_count)(apo, &mut channel_count) },
            APOERR_NOT_INITIALIZED
        );
        let mut init = ApoInitSystemEffects {
            base: ApoInitBaseStruct {
                cb_size: size_of::<ApoInitSystemEffects>() as u32,
                clsid: CLSID_DECKPAD_APO,
            },
            p_apo_endpoint_properties: store.as_interface(),
            p_apo_system_effects_properties: ptr::null_mut(),
            p_reserved: ptr::null_mut(),
            p_device_collection: ptr::null_mut(),
        };
        assert_eq!(
            unsafe {
                (apo_vtbl.initialize)(
                    apo,
                    size_of::<ApoInitSystemEffects>() as u32,
                    (&mut init as *mut ApoInitSystemEffects).cast::<u8>(),
                )
            },
            S_OK
        );
        assert_eq!(
            unsafe { (apo_vtbl.get_input_channel_count)(apo, &mut channel_count) },
            S_OK
        );
        assert_eq!(channel_count, 0);

        // Format negotiation accepts 32-bit float and AddRefs the returned media type.
        let mut supported: *mut IAudioMediaType = ptr::null_mut();
        assert_eq!(
            unsafe {
                (apo_vtbl.is_input_format_supported)(
                    apo,
                    ptr::null_mut(),
                    input_media_ptr,
                    &mut supported,
                )
            },
            S_OK
        );
        assert_eq!(supported, input_media_ptr);
        assert_eq!(input_media.refs.load(Ordering::Acquire), 2);
        let media_vtbl = unsafe { &*(*input_media_ptr).lp_vtbl };
        unsafe { (media_vtbl.release)(input_media_ptr.cast()) };
        assert_eq!(input_media.refs.load(Ordering::Acquire), 1);
        let mut output_supported: *mut IAudioMediaType = ptr::null_mut();
        assert_eq!(
            unsafe {
                (apo_vtbl.is_output_format_supported)(
                    apo,
                    input_media_ptr,
                    output_media_ptr,
                    &mut output_supported,
                )
            },
            S_OK
        );
        assert_eq!(output_supported, output_media_ptr);
        let out_media_vtbl = unsafe { &*(*output_media_ptr).lp_vtbl };
        unsafe { (out_media_vtbl.release)(output_media_ptr.cast()) };

        let desc_in_buf = [0.0f32; 4];
        let desc_out_buf = [0.0f32; 4];
        let mut in_desc = ApoConnectionDescriptor {
            kind: 0,
            p_buffer: desc_in_buf.as_ptr() as usize,
            max_frame_count: 8,
            p_format: input_media_ptr,
            signature: APO_CONNECTION_DESCRIPTOR_SIGNATURE,
        };
        let mut out_desc = ApoConnectionDescriptor {
            kind: 0,
            p_buffer: desc_out_buf.as_ptr() as usize,
            max_frame_count: 8,
            p_format: output_media_ptr,
            signature: APO_CONNECTION_DESCRIPTOR_SIGNATURE,
        };
        let in_descs = [&mut in_desc as *mut ApoConnectionDescriptor];
        let out_descs = [&mut out_desc as *mut ApoConnectionDescriptor];
        assert_eq!(
            unsafe {
                (config_vtbl.lock_for_process)(
                    config,
                    1,
                    in_descs.as_ptr(),
                    1,
                    out_descs.as_ptr(),
                )
            },
            S_OK
        );
        assert_eq!(
            unsafe { (apo_vtbl.get_input_channel_count)(apo, &mut channel_count) },
            S_OK
        );
        assert_eq!(channel_count, 2);

        // Silent input is promoted to VALID by injected audio.
        let mut silent_input = [0.0f32; 4];
        let mut output_block = [9.0f32; 4];
        let out_state = run_apo_process(
            rt,
            rt_vtbl,
            &mut silent_input,
            &mut output_block,
            2,
            BufferFlag::Silent,
            (0, BufferFlag::Invalid.as_u32()),
        );
        assert_eq!(out_state, (2, BufferFlag::Valid.as_u32()));
        approx(output_block[0], 0.1);
        approx(output_block[1], 0.2);
        approx(output_block[2], 0.3);
        approx(output_block[3], 0.4);

        // Real mixing: mic + injected playback through the raw COM vtable.
        assert_eq!(producer.push_samples(&[0.05, -0.1, 0.15, -0.2]), 4);
        let mut mic_input = [0.5, 0.25, 0.1, 0.2];
        let mut mixed_output = [0.0; 4];
        let out_state = run_apo_process(
            rt,
            rt_vtbl,
            &mut mic_input,
            &mut mixed_output,
            2,
            BufferFlag::Valid,
            (0, BufferFlag::Invalid.as_u32()),
        );
        assert_eq!(out_state, (2, BufferFlag::Valid.as_u32()));
        approx(mixed_output[0], 0.55);
        approx(mixed_output[1], 0.15);
        approx(mixed_output[2], 0.25);
        approx(mixed_output[3], 0.0);

        // BUFFER_INVALID leaves output buffer and properties untouched.
        let mut untouched_output = [7.0; 4];
        let out_state = run_apo_process(
            rt,
            rt_vtbl,
            &mut mic_input,
            &mut untouched_output,
            2,
            BufferFlag::Invalid,
            (99, 77),
        );
        assert_eq!(untouched_output, [7.0; 4]);
        assert_eq!(out_state, (99, 77));

        assert_eq!(unsafe { (rt_vtbl.calc_input_frames)(rt, 13) }, 13);
        assert_eq!(unsafe { (rt_vtbl.calc_output_frames)(rt, 21) }, 21);

        assert_eq!(
            unsafe { (config_vtbl.unlock_for_process)(config) },
            S_OK
        );
        assert_eq!(
            unsafe { (config_vtbl.unlock_for_process)(config) },
            APOERR_ALREADY_UNLOCKED
        );

        drop(producer);

        // Release every reference; the final Release returns 0 and unloads cleanly.
        let mut refs = vec![
            unknown,
            apo_again,
            config,
            rt,
            effects,
            rt_again,
            apo,
        ];
        let last = refs.pop().unwrap();
        assert_eq!(DllCanUnloadNow(), S_FALSE);
        for ptr in refs {
            assert!(unsafe { release_unknown(ptr) } > 0);
        }
        assert_eq!(unsafe { release_unknown(last) }, 0);
        assert_eq!(DllCanUnloadNow(), S_OK);
    }

    #[test]
    fn format_initialize_and_lock_validation_errors() {
        let _guard = lock_com_tests();
        let com = create_com_object();
        let apo_vtbl = unsafe { &**(com.apo.cast::<*const IAudioProcessingObjectVtbl>()) };
        let config_vtbl = unsafe {
            &**(com.config.cast::<*const IAudioProcessingObjectConfigurationVtbl>())
        };
        let rt_vtbl = unsafe { &**(com.rt.cast::<*const IAudioProcessingObjectRTVtbl>()) };

        let mut float_input = FakeMediaType::new(float_format(48_000.0, 2));
        let mut float_output = FakeMediaType::new(float_format(48_000.0, 2));
        let mut float_other_rate = FakeMediaType::new(float_format(44_100.0, 2));
        let mut pcm_input = FakeMediaType::new(pcm16_format(48_000.0, 2));
        let float_input_ptr = float_input.as_interface();
        let float_output_ptr = float_output.as_interface();
        let float_other_rate_ptr = float_other_rate.as_interface();
        let pcm_input_ptr = pcm_input.as_interface();

        let mut supported: *mut IAudioMediaType = ptr::dangling_mut();
        assert_eq!(
            unsafe {
                (apo_vtbl.is_input_format_supported)(
                    com.apo,
                    ptr::null_mut(),
                    pcm_input_ptr,
                    &mut supported,
                )
            },
            APOERR_FORMAT_NOT_SUPPORTED
        );
        assert!(supported.is_null());
        assert_eq!(
            unsafe {
                (apo_vtbl.is_input_format_supported)(
                    com.apo,
                    ptr::null_mut(),
                    float_input_ptr,
                    ptr::null_mut(),
                )
            },
            S_OK
        );
        assert_eq!(float_input.refs.load(Ordering::Acquire), 1);
        assert_eq!(
            unsafe {
                (apo_vtbl.is_input_format_supported)(
                    com.apo,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut supported,
                )
            },
            E_INVALIDARG
        );
        assert_eq!(
            unsafe {
                (apo_vtbl.is_input_format_supported)(
                    com.apo,
                    float_other_rate_ptr,
                    float_input_ptr,
                    &mut supported,
                )
            },
            APOERR_INVALID_CONNECTION_FORMAT
        );
        assert!(supported.is_null());

        // Initialize accepts 0x38 and 0x58 blobs and rejects bad sizes/null data.
        let mut init56 = ApoInitSystemEffects {
            base: ApoInitBaseStruct {
                cb_size: 0x38,
                clsid: CLSID_DECKPAD_APO,
            },
            p_apo_endpoint_properties: ptr::null_mut(),
            p_apo_system_effects_properties: ptr::null_mut(),
            p_reserved: ptr::null_mut(),
            p_device_collection: ptr::null_mut(),
        };
        let mut init88 = ApoInitSystemEffects2 {
            base: ApoInitBaseStruct {
                cb_size: 0x58,
                clsid: CLSID_DECKPAD_APO,
            },
            p_apo_endpoint_properties: ptr::null_mut(),
            p_apo_system_effects_properties: ptr::null_mut(),
            p_reserved: ptr::null_mut(),
            p_device_collection: ptr::null_mut(),
            n_software_io_device_in_collection: 0,
            n_software_io_connector_index: 0,
            audio_processing_mode: Guid::new(0, 0, 0, [0; 8]),
            initialize_for_discovery_only: 0,
        };
        let init56_ptr = (&mut init56 as *mut ApoInitSystemEffects).cast::<u8>();
        let init88_ptr = (&mut init88 as *mut ApoInitSystemEffects2).cast::<u8>();
        assert_eq!(
            unsafe { (apo_vtbl.initialize)(com.apo, 0, init56_ptr) },
            E_INVALIDARG
        );
        assert_eq!(
            unsafe { (apo_vtbl.initialize)(com.apo, 0x40, init56_ptr) },
            E_INVALIDARG
        );
        assert_eq!(
            unsafe { (apo_vtbl.initialize)(com.apo, 0x38, ptr::null_mut()) },
            E_INVALIDARG
        );
        assert_eq!(
            unsafe { (apo_vtbl.initialize)(com.apo, 0x38, init56_ptr) },
            S_OK
        );
        assert_eq!(
            unsafe { (apo_vtbl.initialize)(com.apo, 0x58, init88_ptr) },
            S_OK
        );

        let desc_in_buf = [0.0f32; 4];
        let desc_out_buf = [0.0f32; 4];
        let mut in_desc = ApoConnectionDescriptor {
            kind: 0,
            p_buffer: desc_in_buf.as_ptr() as usize,
            max_frame_count: 4,
            p_format: float_input_ptr,
            signature: APO_CONNECTION_DESCRIPTOR_SIGNATURE,
        };
        let mut out_desc = ApoConnectionDescriptor {
            kind: 0,
            p_buffer: desc_out_buf.as_ptr() as usize,
            max_frame_count: 4,
            p_format: float_output_ptr,
            signature: APO_CONNECTION_DESCRIPTOR_SIGNATURE,
        };
        let in_descs = [&mut in_desc as *mut ApoConnectionDescriptor];
        let out_descs = [&mut out_desc as *mut ApoConnectionDescriptor];

        assert_eq!(
            unsafe {
                (config_vtbl.lock_for_process)(
                    com.config,
                    2,
                    in_descs.as_ptr(),
                    1,
                    out_descs.as_ptr(),
                )
            },
            APOERR_NUM_CONNECTIONS_INVALID
        );
        assert_eq!(
            unsafe {
                (config_vtbl.lock_for_process)(
                    com.config,
                    1,
                    ptr::null(),
                    1,
                    out_descs.as_ptr(),
                )
            },
            E_POINTER
        );

        let mut pcm_desc = ApoConnectionDescriptor {
            kind: 0,
            p_buffer: 0,
            max_frame_count: 4,
            p_format: pcm_input_ptr,
            signature: APO_CONNECTION_DESCRIPTOR_SIGNATURE,
        };
        let pcm_descs = [&mut pcm_desc as *mut ApoConnectionDescriptor];
        assert_eq!(
            unsafe {
                (config_vtbl.lock_for_process)(
                    com.config,
                    1,
                    pcm_descs.as_ptr(),
                    1,
                    out_descs.as_ptr(),
                )
            },
            APOERR_INVALID_CONNECTION_FORMAT
        );

        let mut rate_desc = ApoConnectionDescriptor {
            kind: 0,
            p_buffer: 0,
            max_frame_count: 4,
            p_format: float_other_rate_ptr,
            signature: APO_CONNECTION_DESCRIPTOR_SIGNATURE,
        };
        let rate_descs = [&mut rate_desc as *mut ApoConnectionDescriptor];
        assert_eq!(
            unsafe {
                (config_vtbl.lock_for_process)(
                    com.config,
                    1,
                    in_descs.as_ptr(),
                    1,
                    rate_descs.as_ptr(),
                )
            },
            APOERR_INVALID_CONNECTION_FORMAT
        );

        let mut overlap_desc = ApoConnectionDescriptor {
            kind: 0,
            p_buffer: in_desc.p_buffer,
            max_frame_count: 4,
            p_format: float_output_ptr,
            signature: APO_CONNECTION_DESCRIPTOR_SIGNATURE,
        };
        let overlap_descs = [&mut overlap_desc as *mut ApoConnectionDescriptor];
        assert_eq!(
            unsafe {
                (config_vtbl.lock_for_process)(
                    com.config,
                    1,
                    in_descs.as_ptr(),
                    1,
                    overlap_descs.as_ptr(),
                )
            },
            APOERR_BUFFERS_OVERLAP
        );

        let mut wrong_sig = ApoConnectionDescriptor {
            kind: 0,
            p_buffer: 0,
            max_frame_count: 4,
            p_format: float_input_ptr,
            signature: 0,
        };
        let wrong_sig_descs = [&mut wrong_sig as *mut ApoConnectionDescriptor];
        assert_eq!(
            unsafe {
                (config_vtbl.lock_for_process)(
                    com.config,
                    1,
                    wrong_sig_descs.as_ptr(),
                    1,
                    out_descs.as_ptr(),
                )
            },
            APOERR_INVALID_CONNECTION_FORMAT
        );

        assert_eq!(
            unsafe {
                (config_vtbl.lock_for_process)(
                    com.config,
                    1,
                    in_descs.as_ptr(),
                    1,
                    out_descs.as_ptr(),
                )
            },
            S_OK
        );
        assert_eq!(
            unsafe {
                (config_vtbl.lock_for_process)(
                    com.config,
                    1,
                    in_descs.as_ptr(),
                    1,
                    out_descs.as_ptr(),
                )
            },
            APOERR_APO_LOCKED
        );

        let mut channel_count = 0u32;
        assert_eq!(
            unsafe { (apo_vtbl.get_input_channel_count)(com.apo, &mut channel_count) },
            S_OK
        );
        assert_eq!(channel_count, 2);

        // No mapping exists: mic passes through Valid and stays Silent for Silent.
        let mut mic_input = [0.25, -0.5, 0.75, 0.0];
        let mut passthrough_output = [0.0; 4];
        let out_state = run_apo_process(
            com.rt,
            rt_vtbl,
            &mut mic_input,
            &mut passthrough_output,
            2,
            BufferFlag::Valid,
            (0, BufferFlag::Invalid.as_u32()),
        );
        assert_eq!(out_state, (2, BufferFlag::Valid.as_u32()));
        assert_eq!(passthrough_output, mic_input);

        let mut silent_input = [0.25, -0.5, 0.75, 0.0];
        let mut silent_output = [3.0; 4];
        let out_state = run_apo_process(
            com.rt,
            rt_vtbl,
            &mut silent_input,
            &mut silent_output,
            2,
            BufferFlag::Silent,
            (0, BufferFlag::Invalid.as_u32()),
        );
        assert_eq!(out_state, (2, BufferFlag::Silent.as_u32()));
        assert_eq!(silent_output, [0.0; 4]);

        assert_eq!(
            unsafe { (config_vtbl.unlock_for_process)(com.config) },
            S_OK
        );
        com.release_all();
        assert_eq!(DllCanUnloadNow(), S_OK);
    }
}
