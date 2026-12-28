//! Standard Windows COM in-proc server entry points and minimal `IClassFactory`.
//!
//! `DllGetClassObject` serves a class factory for [`DECKPAD_APO_CLSID`] only and
//! rejects every other CLSID with `CLASS_E_CLASSNOTAVAILABLE`. Registration
//! writes are intentionally left to the elevated DeckPad helper, so loading or
//! calling these exports never mutates the registry.

#![allow(unsafe_code)] // FFI boundary: COM vtables, raw GUID pointers, and out-pointers.

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};

pub const S_OK: i32 = 0;
pub const S_FALSE: i32 = 1;
pub const E_NOTIMPL: i32 = 0x8000_4001u32 as i32;
pub const E_NOINTERFACE: i32 = 0x8000_4002u32 as i32;
pub const E_POINTER: i32 = 0x8000_4003u32 as i32;
pub const CLASS_E_NOAGGREGATION: i32 = 0x8004_0110u32 as i32;
pub const CLASS_E_CLASSNOTAVAILABLE: i32 = 0x8004_0111u32 as i32;
pub const E_INVALIDARG: i32 = 0x8007_0057u32 as i32;
pub const E_ACCESSDENIED: i32 = 0x8007_0005u32 as i32;
pub const E_OUTOFMEMORY: i32 = 0x8007_000Eu32 as i32;

/// COM GUID layout matching the Win32 `GUID` structure.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl Guid {
    pub const fn new(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> Self {
        Self {
            data1,
            data2,
            data3,
            data4,
        }
    }
}

/// `{A7E4C2D9-3B58-4F16-8D2A-6C9E1F5B7A30}` ([`crate::DECKPAD_APO_CLSID`]).
pub const CLSID_DECKPAD_APO: Guid = Guid::new(
    0xA7E4_C2D9,
    0x3B58,
    0x4F16,
    [0x8D, 0x2A, 0x6C, 0x9E, 0x1F, 0x5B, 0x7A, 0x30],
);

/// `IID_IUnknown` = `{00000000-0000-0000-C000-000000000046}`.
pub const IID_IUNKNOWN_GUID: Guid = Guid::new(0, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);

/// `IID_IClassFactory` = `{00000001-0000-0000-C000-000000000046}`.
pub const IID_ICLASSFACTORY_GUID: Guid = Guid::new(1, 0, 0, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);

/// `IID_IAudioProcessingObject` = `{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}`.
pub const IID_IAUDIOPROCESSINGOBJECT_GUID: Guid = Guid::new(
    0xFD7F_2B29,
    0x24D0,
    0x4B5C,
    [0xB1, 0x77, 0x59, 0x2C, 0x39, 0xF9, 0xCA, 0x10],
);

/// `IID_IAudioProcessingObjectRT` = `{9E1D6A6D-DDBC-4E95-A4C7-AD64BA37846C}`.
pub const IID_IAUDIOPROCESSINGOBJECTRT_GUID: Guid = Guid::new(
    0x9E1D_6A6D,
    0xDDBC,
    0x4E95,
    [0xA4, 0xC7, 0xAD, 0x64, 0xBA, 0x37, 0x84, 0x6C],
);

/// `IID_IAudioProcessingObjectConfiguration` = `{0E5ED805-ABA6-49C3-8F9A-2B8C889C4FA8}`.
pub const IID_IAUDIOPROCESSINGOBJECTCONFIGURATION_GUID: Guid = Guid::new(
    0x0E5E_D805,
    0xABA6,
    0x49C3,
    [0x8F, 0x9A, 0x2B, 0x8C, 0x88, 0x9C, 0x4F, 0xA8],
);

/// `IID_IAudioSystemEffects` = `{5FA00F27-ADD6-499A-8A9D-6B98521FA75B}`.
pub const IID_IAUDIOSYSTEMEFFECTS_GUID: Guid = Guid::new(
    0x5FA0_0F27,
    0xADD6,
    0x499A,
    [0x8A, 0x9D, 0x6B, 0x98, 0x52, 0x1F, 0xA7, 0x5B],
);

/// `IID_IAudioSystemEffects2` = `{BAFE99D2-7436-44CE-9E0E-4D89AFBFFF56}` (required for SFX/MFX/EFX APOs on Windows 8.1/10/11).
pub const IID_IAUDIOSYSTEMEFFECTS2_GUID: Guid = Guid::new(
    0xBAFE_99D2,
    0x7436,
    0x44CE,
    [0x9E, 0x0E, 0x4D, 0x89, 0xAF, 0xBF, 0xFF, 0x56],
);

static LIVE_OBJECTS: AtomicU32 = AtomicU32::new(0);
static SERVER_LOCKS: AtomicU32 = AtomicU32::new(0);

pub(crate) fn increment_live_objects() {
    LIVE_OBJECTS.fetch_add(1, Ordering::AcqRel);
}

pub(crate) fn decrement_live_objects() {
    LIVE_OBJECTS.fetch_sub(1, Ordering::AcqRel);
}

#[cfg(test)]
static COM_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) fn lock_com_tests() -> std::sync::MutexGuard<'static, ()> {
    COM_TEST_LOCK
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

#[repr(C)]
pub(crate) struct IClassFactoryVtbl {
    pub(crate) query_interface:
        unsafe extern "system" fn(*mut ClassFactory, *const Guid, *mut *mut c_void) -> i32,
    pub(crate) add_ref: unsafe extern "system" fn(*mut ClassFactory) -> u32,
    pub(crate) release: unsafe extern "system" fn(*mut ClassFactory) -> u32,
    pub(crate) create_instance: unsafe extern "system" fn(
        *mut ClassFactory,
        *mut c_void,
        *const Guid,
        *mut *mut c_void,
    ) -> i32,
    pub(crate) lock_server: unsafe extern "system" fn(*mut ClassFactory, i32) -> i32,
}

static CLASS_FACTORY_VTBL: IClassFactoryVtbl = IClassFactoryVtbl {
    query_interface: factory_query_interface,
    add_ref: factory_add_ref,
    release: factory_release,
    create_instance: factory_create_instance,
    lock_server: factory_lock_server,
};

/// Minimal `IClassFactory` object: vtable pointer first, then refcount.
#[repr(C)]
pub(crate) struct ClassFactory {
    vtbl: *const IClassFactoryVtbl,
    refs: AtomicU32,
}

unsafe extern "system" fn factory_query_interface(
    this: *mut ClassFactory,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> i32 {
    if ppv.is_null() {
        return E_POINTER;
    }
    // SAFETY: COM contract provides a writable out-pointer.
    unsafe { *ppv = ptr::null_mut() };
    if this.is_null() || riid.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: `riid` is non-null; read_unaligned tolerates any caller alignment.
    let iid = unsafe { ptr::read_unaligned(riid) };
    if iid != IID_IUNKNOWN_GUID && iid != IID_ICLASSFACTORY_GUID {
        return E_NOINTERFACE;
    }
    // SAFETY: `this` points to a live factory; AddRef before returning it.
    unsafe {
        (*this).refs.fetch_add(1, Ordering::AcqRel);
        *ppv = this.cast::<c_void>();
    }
    S_OK
}

unsafe extern "system" fn factory_add_ref(this: *mut ClassFactory) -> u32 {
    if this.is_null() {
        return 0;
    }
    // SAFETY: `this` points to a live factory for the duration of the call.
    unsafe { (*this).refs.fetch_add(1, Ordering::AcqRel) + 1 }
}

unsafe extern "system" fn factory_release(this: *mut ClassFactory) -> u32 {
    if this.is_null() {
        return 0;
    }
    // SAFETY: `this` points to a live factory; the final decrement frees it.
    unsafe {
        let refs = &(*this).refs;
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
                        LIVE_OBJECTS.fetch_sub(1, Ordering::AcqRel);
                        drop(Box::from_raw(this));
                    }
                    return current - 1;
                }
                Err(actual) => current = actual,
            }
        }
    }
}

unsafe extern "system" fn factory_create_instance(
    this: *mut ClassFactory,
    punk_outer: *mut c_void,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> i32 {
    if ppv.is_null() {
        return E_POINTER;
    }
    // SAFETY: COM contract provides a writable out-pointer.
    unsafe { *ppv = ptr::null_mut() };
    if this.is_null() || riid.is_null() {
        return E_INVALIDARG;
    }
    if !punk_outer.is_null() {
        // SAFETY: `riid` is non-null; read_unaligned tolerates any alignment.
        let iid = unsafe { ptr::read_unaligned(riid) };
        if iid != IID_IUNKNOWN_GUID {
            return E_NOINTERFACE;
        }
        return CLASS_E_NOAGGREGATION;
    }
    let object = crate::apo_object::create_apo_object();
    let hr = crate::apo_object::query_apo_interface(object, riid, ppv);
    crate::apo_object::release_apo_object(object);
    hr
}

unsafe extern "system" fn factory_lock_server(this: *mut ClassFactory, lock: i32) -> i32 {
    if this.is_null() {
        return E_INVALIDARG;
    }
    if lock != 0 {
        SERVER_LOCKS.fetch_add(1, Ordering::AcqRel);
    } else {
        let mut current = SERVER_LOCKS.load(Ordering::Acquire);
        while current > 0 {
            match SERVER_LOCKS.compare_exchange_weak(
                current,
                current - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(actual) => current = actual,
            }
        }
    }
    S_OK
}

/// Standard `DllCanUnloadNow`: `S_OK` only when no live objects or locks remain.
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> i32 {
    if LIVE_OBJECTS.load(Ordering::Acquire) == 0 && SERVER_LOCKS.load(Ordering::Acquire) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}

/// Standard `DllGetClassObject`: only [`crate::DECKPAD_APO_CLSID`] is served.
// COM entry point contract supplies valid (or null, checked here) pointers.
#[allow(clippy::not_unsafe_ptr_arg_deref)]
#[unsafe(no_mangle)]
pub extern "system" fn DllGetClassObject(
    rclsid: *const Guid,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> i32 {
    if ppv.is_null() {
        return E_POINTER;
    }
    // SAFETY: COM contract provides a writable out-pointer.
    unsafe { *ppv = ptr::null_mut() };
    if rclsid.is_null() || riid.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: both pointers are non-null; read_unaligned tolerates alignment.
    let clsid = unsafe { ptr::read_unaligned(rclsid) };
    if clsid != CLSID_DECKPAD_APO {
        return CLASS_E_CLASSNOTAVAILABLE;
    }

    let factory = Box::into_raw(Box::new(ClassFactory {
        vtbl: &CLASS_FACTORY_VTBL,
        refs: AtomicU32::new(1),
    }));
    LIVE_OBJECTS.fetch_add(1, Ordering::AcqRel);
    // SAFETY: `factory` is a live factory; QueryInterface AddRefs on success.
    let hr = unsafe { factory_query_interface(factory, riid, ppv) };
    // SAFETY: release our creation reference; the caller owns the QI reference.
    unsafe { factory_release(factory) };
    hr
}

/// Testable COM registration helper executing `ApoRegistrationSpec::registration_ops`
/// against any [`crate::registry::RegistryStore`].
pub fn register_server_with(
    store: &mut impl crate::registry::RegistryStore,
    dll_path: &str,
) -> i32 {
    if dll_path.trim().is_empty() {
        return E_INVALIDARG;
    }
    let spec = crate::registry::ApoRegistrationSpec::new(dll_path);
    match crate::registry::register_apo(store, &spec) {
        Ok(()) => S_OK,
        Err(err) => err.to_hresult(),
    }
}

/// Testable COM unregistration helper executing `ApoRegistrationSpec::unregistration_ops`
/// against any [`crate::registry::RegistryStore`].
pub fn unregister_server_with(store: &mut impl crate::registry::RegistryStore) -> i32 {
    let spec = crate::registry::ApoRegistrationSpec::new("");
    match crate::registry::unregister_apo(store, &spec) {
        Ok(()) => S_OK,
        Err(err) => err.to_hresult(),
    }
}

#[cfg(all(windows, not(test)))]
fn current_dll_path() -> Option<String> {
    const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x0000_0004;
    const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x0000_0002;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleExW(
            dw_flags: u32,
            lp_module_name: *const c_void,
            ph_module: *mut *mut c_void,
        ) -> i32;
        fn GetModuleFileNameW(
            h_module: *mut c_void,
            lp_filename: *mut u16,
            n_size: u32,
        ) -> u32;
    }

    let mut module: *mut c_void = ptr::null_mut();
    let anchor = DllRegisterServer as *const c_void;
    // SAFETY: `anchor` is the address of a function inside this DLL;
    // `GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT` does not increment refcount.
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            anchor,
            &mut module,
        )
    };
    if ok == 0 || module.is_null() {
        return None;
    }
    let mut buf = vec![0u16; 1024];
    // SAFETY: `module` is a live HMODULE for this DLL and `buf` has 1024 elements.
    let len = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// Standard `DllRegisterServer`.
///
/// On Windows production DLL builds, resolves this DLL's path and writes the
/// DeckPad APO class + COM `InprocServer32` keys (rolling back on failure).
/// In unit-test and non-Windows builds, returns `E_ACCESSDENIED` without
/// mutating the live registry.
#[unsafe(no_mangle)]
pub extern "system" fn DllRegisterServer() -> i32 {
    #[cfg(all(windows, not(test)))]
    {
        let Some(dll_path) = current_dll_path() else {
            return E_INVALIDARG;
        };
        let mut reg = crate::registry::WindowsRegistry;
        register_server_with(&mut reg, &dll_path)
    }
    #[cfg(any(not(windows), test))]
    {
        E_ACCESSDENIED
    }
}

/// Standard `DllUnregisterServer`.
///
/// On Windows production DLL builds, removes only DeckPad-owned APO/CLSID keys
/// (tolerating absent keys). In unit-test and non-Windows builds, returns `S_OK`
/// without mutating the live registry.
#[unsafe(no_mangle)]
pub extern "system" fn DllUnregisterServer() -> i32 {
    #[cfg(all(windows, not(test)))]
    {
        let mut reg = crate::registry::WindowsRegistry;
        unregister_server_with(&mut reg)
    }
    #[cfg(any(not(windows), test))]
    {
        S_OK
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DECKPAD_APO_CLSID, IID_ICLASSFACTORY, IID_IUNKNOWN};

    fn parse_guid(text: &str) -> Guid {
        let hex: String = text.chars().filter(|c| c.is_ascii_hexdigit()).collect();
        assert_eq!(hex.len(), 32, "invalid GUID string {text}");
        let dword = |start: usize| u32::from_str_radix(&hex[start..start + 8], 16).unwrap();
        let word = |start: usize| u16::from_str_radix(&hex[start..start + 4], 16).unwrap();
        let mut data4 = [0u8; 8];
        for (i, slot) in data4.iter_mut().enumerate() {
            let start = 16 + i * 2;
            *slot = u8::from_str_radix(&hex[start..start + 2], 16).unwrap();
        }
        Guid::new(dword(0), word(8), word(12), data4)
    }

    #[test]
    fn guid_constants_match_lib_identifiers() {
        assert_eq!(parse_guid(DECKPAD_APO_CLSID), CLSID_DECKPAD_APO);
        assert_eq!(parse_guid(IID_IUNKNOWN), IID_IUNKNOWN_GUID);
        assert_eq!(parse_guid(IID_ICLASSFACTORY), IID_ICLASSFACTORY_GUID);
        assert_eq!(
            parse_guid(crate::IID_IAUDIOPROCESSINGOBJECT),
            IID_IAUDIOPROCESSINGOBJECT_GUID
        );
        assert_eq!(
            parse_guid(crate::IID_IAUDIOPROCESSINGOBJECTRT),
            IID_IAUDIOPROCESSINGOBJECTRT_GUID
        );
        assert_eq!(
            parse_guid(crate::IID_IAUDIOPROCESSINGOBJECTCONFIGURATION),
            IID_IAUDIOPROCESSINGOBJECTCONFIGURATION_GUID
        );
        assert_eq!(
            parse_guid(crate::IID_IAUDIOSYSTEMEFFECTS),
            IID_IAUDIOSYSTEMEFFECTS_GUID
        );
        assert_eq!(CLSID_DECKPAD_APO.data1, 0xA7E4_C2D9);
        assert_eq!(CLSID_DECKPAD_APO.data4[7], 0x30);
        assert_eq!(IID_IUNKNOWN_GUID.data1, 0);
        assert_eq!(IID_ICLASSFACTORY_GUID.data1, 1);
        assert_eq!(std::mem::size_of::<Guid>(), 16);
        assert_eq!(std::mem::align_of::<Guid>(), 4);
    }

    #[test]
    fn dll_exports_validate_clsid_and_track_factory_lifetime() {
        let _guard = lock_com_tests();
        assert_eq!(DllCanUnloadNow(), S_OK);

        // Registration entry points never touch HKLM in-process.
        assert_eq!(DllRegisterServer(), E_ACCESSDENIED);
        assert_eq!(DllUnregisterServer(), S_OK);
        assert_eq!(DllCanUnloadNow(), S_OK);

        // Unknown CLSIDs (including Soundpad's) are rejected and null the out-pointer.
        let sentinel = ptr::dangling_mut::<c_void>();
        for clsid in [
            parse_guid("{27384E53-9860-0AC3-9519-C60EBCAA2C71}"),
            parse_guid("{11111111-2222-3333-4444-555555555555}"),
        ] {
            let mut out = sentinel;
            let hr = DllGetClassObject(&clsid, &IID_ICLASSFACTORY_GUID, &mut out);
            assert_eq!(hr, CLASS_E_CLASSNOTAVAILABLE);
            assert!(out.is_null());
        }

        // Null arguments and unsupported IIDs fail cleanly without leaking objects.
        let mut out = sentinel;
        assert_eq!(
            DllGetClassObject(ptr::null(), &IID_ICLASSFACTORY_GUID, &mut out),
            E_INVALIDARG
        );
        assert!(out.is_null());
        out = sentinel;
        assert_eq!(
            DllGetClassObject(&CLSID_DECKPAD_APO, ptr::null(), &mut out),
            E_INVALIDARG
        );
        assert!(out.is_null());
        assert_eq!(
            DllGetClassObject(&CLSID_DECKPAD_APO, &IID_ICLASSFACTORY_GUID, ptr::null_mut()),
            E_POINTER
        );
        let apo_iid = parse_guid(crate::IID_IAUDIOPROCESSINGOBJECT);
        out = sentinel;
        assert_eq!(
            DllGetClassObject(&CLSID_DECKPAD_APO, &apo_iid, &mut out),
            E_NOINTERFACE
        );
        assert!(out.is_null());
        assert_eq!(DllCanUnloadNow(), S_OK);

        // Valid CLSID + IID_IClassFactory returns a live factory.
        let mut obj: *mut c_void = ptr::null_mut();
        let hr = DllGetClassObject(&CLSID_DECKPAD_APO, &IID_ICLASSFACTORY_GUID, &mut obj);
        assert_eq!(hr, S_OK);
        assert!(!obj.is_null());
        assert_eq!(DllCanUnloadNow(), S_FALSE);

        // Dispatch through the raw COM vtable to prove the layout.
        // SAFETY: `obj` is a live ClassFactory whose first word is the vtable pointer.
        let vtbl = unsafe { &**obj.cast::<*const IClassFactoryVtbl>() };
        let factory = obj.cast::<ClassFactory>();

        let mut unknown = sentinel;
        let hr = unsafe { (vtbl.query_interface)(factory, &CLSID_DECKPAD_APO, &mut unknown) };
        assert_eq!(hr, E_NOINTERFACE);
        assert!(unknown.is_null());

        let mut qi_unknown = ptr::null_mut();
        let hr = unsafe { (vtbl.query_interface)(factory, &IID_IUNKNOWN_GUID, &mut qi_unknown) };
        assert_eq!(hr, S_OK);
        assert_eq!(qi_unknown, obj);

        let mut qi_factory = ptr::null_mut();
        let hr =
            unsafe { (vtbl.query_interface)(factory, &IID_ICLASSFACTORY_GUID, &mut qi_factory) };
        assert_eq!(hr, S_OK);
        assert_eq!(qi_factory, obj);
        assert_eq!(unsafe { (vtbl.add_ref)(factory) }, 4);
        assert_eq!(unsafe { (vtbl.release)(factory) }, 3);
        assert_eq!(unsafe { (vtbl.release)(factory) }, 2);
        assert_eq!(unsafe { (vtbl.release)(factory) }, 1);

        // CreateInstance produces a real APO object tracked by DllCanUnloadNow.
        out = sentinel;
        let hr = unsafe { (vtbl.create_instance)(factory, ptr::null_mut(), &apo_iid, &mut out) };
        assert_eq!(hr, S_OK);
        assert!(!out.is_null());
        assert_eq!(DllCanUnloadNow(), S_FALSE);
        crate::apo_object::release_apo_object(out.cast::<crate::apo_object::DeckPadApoObject>());
        out = sentinel;
        let hr = unsafe { (vtbl.create_instance)(factory, ptr::null_mut(), &CLSID_DECKPAD_APO, &mut out) };
        assert_eq!(hr, E_NOINTERFACE);
        assert!(out.is_null());
        let hr = unsafe {
            (vtbl.create_instance)(factory, sentinel, &CLSID_DECKPAD_APO, &mut out)
        };
        assert_eq!(hr, E_NOINTERFACE);
        let hr =
            unsafe { (vtbl.create_instance)(factory, sentinel, &IID_IUNKNOWN_GUID, &mut out) };
        assert_eq!(hr, CLASS_E_NOAGGREGATION);

        // A server lock keeps the DLL loaded even after the factory is released.
        assert_eq!(unsafe { (vtbl.lock_server)(factory, 1) }, S_OK);
        assert_eq!(DllCanUnloadNow(), S_FALSE);
        assert_eq!(unsafe { (vtbl.release)(factory) }, 0);
        assert_eq!(DllCanUnloadNow(), S_FALSE);

        // A fresh factory clears the global lock and then unloads cleanly.
        let mut obj2: *mut c_void = ptr::null_mut();
        let hr = DllGetClassObject(&CLSID_DECKPAD_APO, &IID_ICLASSFACTORY_GUID, &mut obj2);
        assert_eq!(hr, S_OK);
        assert!(!obj2.is_null());
        let vtbl2 = unsafe { &**obj2.cast::<*const IClassFactoryVtbl>() };
        let factory2 = obj2.cast::<ClassFactory>();
        assert_eq!(unsafe { (vtbl2.lock_server)(factory2, 0) }, S_OK);
        assert_eq!(unsafe { (vtbl2.release)(factory2) }, 0);
        assert_eq!(DllCanUnloadNow(), S_OK);
    }

    #[test]
    fn register_and_unregister_server_with_dry_run_registry() {
        use crate::registry::{ApoRegistrationSpec, DryRunRegistry, RegistryError, is_apo_registered};

        let dll_path = r"C:\Program Files\DeckPad\deckpad_win_apo.dll";
        let spec = ApoRegistrationSpec::new(dll_path);
        let mut reg = DryRunRegistry::new();

        assert_eq!(register_server_with(&mut reg, ""), E_INVALIDARG);
        assert!(!is_apo_registered(&reg, &spec));

        assert_eq!(register_server_with(&mut reg, dll_path), S_OK);
        assert!(is_apo_registered(&reg, &spec));

        assert_eq!(unregister_server_with(&mut reg), S_OK);
        assert!(!is_apo_registered(&reg, &spec));
        // Second unregister is idempotent.
        assert_eq!(unregister_server_with(&mut reg), S_OK);

        // Non-elevated failure maps to E_ACCESSDENIED.
        reg.set_write_failure(Some(RegistryError::AccessDenied));
        assert_eq!(register_server_with(&mut reg, dll_path), E_ACCESSDENIED);
        assert!(!is_apo_registered(&reg, &spec));
    }
}
