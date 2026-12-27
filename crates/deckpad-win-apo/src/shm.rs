//! Named shared-memory transport for a single DeckPad APO instance.
//!
//! The mapping layout is the 64-byte [`ApoSharedHeader`] followed by
//! `capacity_samples` atomic `f32` ring slots. On Windows the region is a
//! pagefile-backed named file mapping (`CreateFileMappingW` / `OpenFileMappingW`
//! / `MapViewOfFile`), so the daemon producer and the `audiodg.exe` consumer
//! attach to the same named memory. Non-Windows targets use an in-process
//! named registry with the same API and lifetime semantics.

use std::fmt;

use crate::protocol::ApoError;

/// Errors from creating or opening a named APO shared-memory mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShmError {
    /// A mapping with this name already exists.
    AlreadyExists,
    /// No mapping with this name exists.
    NotFound,
    /// Operating-system failure (Win32 error code on Windows).
    Os(u32),
    /// The shared-memory header failed protocol validation.
    Protocol(ApoError),
}

impl From<ApoError> for ShmError {
    fn from(err: ApoError) -> Self {
        Self::Protocol(err)
    }
}

impl fmt::Display for ShmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyExists => f.write_str("APO shared-memory mapping already exists"),
            Self::NotFound => f.write_str("APO shared-memory mapping not found"),
            Self::Os(code) => write!(f, "APO shared-memory OS error {code}"),
            Self::Protocol(err) => write!(f, "APO shared-memory protocol error: {err}"),
        }
    }
}

impl std::error::Error for ShmError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Protocol(err) => Some(err),
            _ => None,
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)] // FFI boundary: Win32 file-mapping calls and raw mapping views.
mod windows_impl {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;
    use std::sync::atomic::AtomicU32;

    use super::ShmError;
    use crate::processor::{ApoProcessor, BufferFlag};
    use crate::protocol::{ApoError, ApoRingBuffer, ApoSharedHeader};

    type Handle = *mut c_void;

    const INVALID_HANDLE_VALUE: Handle = -1isize as Handle;
    const PAGE_READWRITE: u32 = 0x04;
    const FILE_MAP_WRITE: u32 = 0x0002;
    const FILE_MAP_READ: u32 = 0x0004;
    const FILE_MAP_ALL_ACCESS: u32 = FILE_MAP_READ | FILE_MAP_WRITE;
    const ERROR_FILE_NOT_FOUND: u32 = 2;
    const ERROR_ALREADY_EXISTS: u32 = 183;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn InitializeSecurityDescriptor(
            p_security_descriptor: *mut c_void,
            dw_revision: u32,
        ) -> i32;
        fn SetSecurityDescriptorDacl(
            p_security_descriptor: *mut c_void,
            b_dacl_present: i32,
            p_dacl: *const c_void,
            b_dacl_defaulted: i32,
        ) -> i32;
    }

    const SECURITY_DESCRIPTOR_REVISION: u32 = 1;

    #[repr(C)]
    struct SecurityAttributes {
        n_length: u32,
        lp_security_descriptor: *mut c_void,
        b_inherit_handle: i32,
    }

    /// 64-byte buffer matching `SECURITY_DESCRIPTOR` (40 bytes on x64, 20 on x86).
    #[repr(C, align(8))]
    struct RawSecurityDescriptor([u8; 64]);

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileMappingW(
            h_file: Handle,
            lp_file_mapping_attributes: *const c_void,
            fl_protect: u32,
            dw_maximum_size_high: u32,
            dw_maximum_size_low: u32,
            lp_name: *const u16,
        ) -> Handle;
        fn OpenFileMappingW(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            lp_name: *const u16,
        ) -> Handle;
        fn MapViewOfFile(
            h_file_mapping_object: Handle,
            dw_desired_access: u32,
            dw_file_offset_high: u32,
            dw_file_offset_low: u32,
            dw_number_of_bytes_to_map: usize,
        ) -> *mut c_void;
        fn UnmapViewOfFile(lp_base_address: *const c_void) -> i32;
        fn CloseHandle(h_object: Handle) -> i32;
        fn GetLastError() -> u32;
        fn SetLastError(dw_err_code: u32);
    }

    fn wide_name(name: &str) -> Vec<u16> {
        name.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn last_error() -> ShmError {
        // SAFETY: GetLastError takes no arguments and always succeeds.
        let code = unsafe { GetLastError() };
        match code {
            ERROR_FILE_NOT_FOUND => ShmError::NotFound,
            ERROR_ALREADY_EXISTS => ShmError::AlreadyExists,
            _ => ShmError::Os(code),
        }
    }

    fn mapping_size(capacity_samples: u32) -> Result<usize, ShmError> {
        (capacity_samples as usize)
            .checked_mul(size_of::<AtomicU32>())
            .and_then(|slots| size_of::<ApoSharedHeader>().checked_add(slots))
            .ok_or(ShmError::Protocol(ApoError::InvalidCapacity))
    }

    /// Handle to a named `ApoSharedHeader` + atomic ring-slot mapping.
    #[derive(Debug)]
    pub struct SharedApoMapping {
        handle: Handle,
        header: *mut ApoSharedHeader,
        slots: *mut AtomicU32,
        capacity_samples: u32,
    }

    // SAFETY: the mapping handle is owned by this value and the mapped memory is
    // synchronized through the header's atomics; all methods only touch atomics
    // through the mapping view.
    unsafe impl Send for SharedApoMapping {}
    // SAFETY: shared access to the mapping only performs atomic loads/stores.
    unsafe impl Sync for SharedApoMapping {}

    impl SharedApoMapping {
        /// Creates a new named mapping, failing with [`ShmError::AlreadyExists`]
        /// if another live mapping already owns `name`.
        pub fn create(
            name: &str,
            sample_rate: u32,
            channels: u16,
            capacity_samples: u32,
        ) -> Result<Self, ShmError> {
            let template = ApoSharedHeader::new(sample_rate, channels, capacity_samples);
            template.validate()?;
            let total = mapping_size(capacity_samples)?;
            let wide = wide_name(name);

            let mut raw_sd = RawSecurityDescriptor([0u8; 64]);
            let sa = SecurityAttributes {
                n_length: size_of::<SecurityAttributes>() as u32,
                lp_security_descriptor: raw_sd.0.as_mut_ptr().cast::<c_void>(),
                b_inherit_handle: 0,
            };
            // Give the named mapping a permissive NULL DACL so both the user-session
            // daemon and `audiodg.exe` (LOCAL SERVICE) can open it.
            // SAFETY: `raw_sd` is an 8-byte aligned 64-byte buffer, larger than
            // `SECURITY_DESCRIPTOR` on all Windows architectures.
            let sa_ptr = unsafe {
                let ok_init = InitializeSecurityDescriptor(
                    sa.lp_security_descriptor,
                    SECURITY_DESCRIPTOR_REVISION,
                );
                let ok_dacl = if ok_init != 0 {
                    SetSecurityDescriptorDacl(sa.lp_security_descriptor, 1, ptr::null(), 0)
                } else {
                    0
                };
                if ok_dacl != 0 {
                    ptr::addr_of!(sa).cast::<c_void>()
                } else {
                    ptr::null()
                }
            };

            // SAFETY: INVALID_HANDLE_VALUE selects pagefile-backed shared memory;
            // `wide` is NUL-terminated and valid for the call. SetLastError(0)
            // makes the ERROR_ALREADY_EXISTS check below deterministic.
            let handle = unsafe {
                SetLastError(0);
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    sa_ptr,
                    PAGE_READWRITE,
                    (total >> 32) as u32,
                    total as u32,
                    wide.as_ptr(),
                )
            };
            if handle.is_null() {
                return Err(last_error());
            }
            // SAFETY: GetLastError takes no arguments and the null check above
            // performed no intervening Win32 call.
            if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
                // SAFETY: `handle` is a live mapping handle returned above.
                unsafe { CloseHandle(handle) };
                return Err(ShmError::AlreadyExists);
            }

            // SAFETY: `handle` is a live mapping of `total` bytes.
            let view = unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, total) };
            if view.is_null() {
                let err = last_error();
                // SAFETY: `handle` is still a live handle on this error path.
                unsafe { CloseHandle(handle) };
                return Err(err);
            }

            let header = view.cast::<ApoSharedHeader>();
            // SAFETY: `view` is a 64 KiB-aligned mapping of at least `total` bytes,
            // so header + capacity_samples slots fits with slot alignment 4.
            let slots = unsafe {
                view.cast::<u8>()
                    .add(size_of::<ApoSharedHeader>())
                    .cast::<AtomicU32>()
            };
            // SAFETY: fresh mapping owned exclusively by this handle; write the
            // header (atomics are plain memory) before exposing the mapping.
            unsafe { ptr::write(header, template) };
            Ok(Self {
                handle,
                header,
                slots,
                capacity_samples,
            })
        }

        /// Creates a new named mapping, or opens an existing compatible mapping
        /// if another handle already owns `name` with the same sample rate and
        /// channel count.
        pub fn create_or_open(
            name: &str,
            sample_rate: u32,
            channels: u16,
            capacity_samples: u32,
        ) -> Result<Self, ShmError> {
            match Self::create(name, sample_rate, channels, capacity_samples) {
                Ok(mapping) => Ok(mapping),
                Err(ShmError::AlreadyExists) => {
                    let existing = Self::open(name)?;
                    let header = existing.header();
                    if header.sample_rate() == sample_rate && header.channels() == channels {
                        Ok(existing)
                    } else {
                        Err(ShmError::AlreadyExists)
                    }
                }
                Err(err) => Err(err),
            }
        }

        /// Opens an existing mapping by name and validates its header.
        pub fn open(name: &str) -> Result<Self, ShmError> {
            let wide = wide_name(name);
            // SAFETY: `wide` is NUL-terminated and valid for the call.
            let handle = unsafe { OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, wide.as_ptr()) };
            if handle.is_null() {
                return Err(last_error());
            }

            // Map only the header first so an undersized foreign mapping cannot
            // cause an out-of-bounds read before capacity is validated.
            // SAFETY: `handle` is live; MapViewOfFile fails if the section is
            // smaller than the header.
            let header_view = unsafe {
                MapViewOfFile(
                    handle,
                    FILE_MAP_ALL_ACCESS,
                    0,
                    0,
                    size_of::<ApoSharedHeader>(),
                )
            };
            if header_view.is_null() {
                let err = last_error();
                // SAFETY: `handle` is still live on this error path.
                unsafe { CloseHandle(handle) };
                return Err(err);
            }

            let capacity = {
                // SAFETY: `header_view` covers the full 64-byte header and is
                // 64 KiB-aligned.
                let header = unsafe { &*(header_view as *const ApoSharedHeader) };
                header.validate().map(|()| header.capacity_samples())
            };
            // SAFETY: `header_view` is a live mapped view, no reference survives
            // the block above.
            unsafe { UnmapViewOfFile(header_view) };
            let capacity = match capacity {
                Ok(capacity) => capacity,
                Err(err) => {
                    // SAFETY: `handle` is still live on this error path.
                    unsafe { CloseHandle(handle) };
                    return Err(ShmError::Protocol(err));
                }
            };

            let total = match mapping_size(capacity) {
                Ok(total) => total,
                Err(err) => {
                    // SAFETY: `handle` is still live on this error path.
                    unsafe { CloseHandle(handle) };
                    return Err(err);
                }
            };
            // SAFETY: `handle` is live; MapViewOfFile fails if the section is
            // smaller than header + validated capacity slots.
            let view = unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, total) };
            if view.is_null() {
                let err = last_error();
                // SAFETY: `handle` is still live on this error path.
                unsafe { CloseHandle(handle) };
                return Err(err);
            }

            let recheck = {
                // SAFETY: `view` is at least `total` bytes and 64 KiB-aligned.
                let header = unsafe { &*(view as *const ApoSharedHeader) };
                header.validate().and_then(|()| {
                    if header.capacity_samples() == capacity {
                        Ok(())
                    } else {
                        Err(ApoError::InvalidCapacity)
                    }
                })
            };
            if let Err(err) = recheck {
                // SAFETY: `view` and `handle` are live on this error path.
                unsafe {
                    UnmapViewOfFile(view);
                    CloseHandle(handle);
                }
                return Err(ShmError::Protocol(err));
            }

            let header = view.cast::<ApoSharedHeader>();
            // SAFETY: `view` is 64 KiB-aligned with room for the header plus
            // `capacity` slots.
            let slots = unsafe {
                view.cast::<u8>()
                    .add(size_of::<ApoSharedHeader>())
                    .cast::<AtomicU32>()
            };
            Ok(Self {
                handle,
                header,
                slots,
                capacity_samples: capacity,
            })
        }

        /// Shared header of the mapped ring.
        pub fn header(&self) -> &ApoSharedHeader {
            // SAFETY: `header` points into the live mapping owned by `self` and
            // all of its mutable fields are atomics.
            unsafe { &*self.header }
        }

        /// Binds the mapping header and slots into a ring buffer.
        pub fn ring(&self) -> Result<ApoRingBuffer<'_>, ApoError> {
            // SAFETY: `slots` points to `capacity_samples` AtomicU32 values
            // inside the live mapping; the slice borrows `self`.
            let slots =
                unsafe { std::slice::from_raw_parts(self.slots, self.capacity_samples as usize) };
            ApoRingBuffer::new(self.header(), slots)
        }

        /// Producer: writes as many samples as fit and returns the count written.
        pub fn push_samples(&self, samples: &[f32]) -> usize {
            self.ring().map_or(0, |ring| ring.push_samples(samples))
        }

        /// Consumer: drops all buffered samples and returns the count drained.
        pub fn drain(&self) -> usize {
            self.ring().map_or(0, |ring| ring.drain())
        }

        /// Bumps the header's monotonic heartbeat/generation counter.
        pub fn bump_sequence(&self) -> u64 {
            self.header().bump_sequence()
        }

        /// Consumer: processes one interleaved block through the mapped ring.
        pub fn process_block(
            &self,
            processor: &ApoProcessor,
            input_flag: BufferFlag,
            input: &[f32],
            output: &mut [f32],
            frames: usize,
        ) -> BufferFlag {
            match self.ring() {
                Ok(ring) => processor.process_block(Some(&ring), input_flag, input, output, frames),
                Err(_) => processor.process_block(None, input_flag, input, output, frames),
            }
        }

        pub fn set_active(&self, active: bool) {
            self.header().set_active(active);
        }

        pub fn set_block_voice(&self, block_voice: bool) {
            self.header().set_block_voice(block_voice);
        }

        pub fn set_mic_amp_db(&self, db: f32) {
            self.header().set_mic_amp_db(db);
        }

        pub fn set_sound_gain(&self, gain: f32) {
            self.header().set_sound_gain(gain);
        }
    }

    impl Drop for SharedApoMapping {
        fn drop(&mut self) {
            // SAFETY: both the view and handle came from MapViewOfFile /
            // CreateFileMappingW and are released exactly once here.
            unsafe {
                UnmapViewOfFile(self.header.cast::<c_void>());
                CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(not(windows))]
mod fallback_impl {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};

    use super::ShmError;
    use crate::processor::{ApoProcessor, BufferFlag};
    use crate::protocol::{ApoError, ApoRingBuffer, ApoRingStorage, ApoSharedHeader};

    #[derive(Debug)]
    struct InProcessMapping {
        storage: ApoRingStorage,
    }

    fn registry() -> &'static Mutex<HashMap<String, Arc<InProcessMapping>>> {
        static REGISTRY: OnceLock<Mutex<HashMap<String, Arc<InProcessMapping>>>> = OnceLock::new();
        REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
    }

    /// In-process stand-in for the Windows named mapping, keyed by name.
    #[derive(Debug)]
    pub struct SharedApoMapping {
        name: String,
        mapping: Arc<InProcessMapping>,
    }

    impl SharedApoMapping {
        pub fn create(
            name: &str,
            sample_rate: u32,
            channels: u16,
            capacity_samples: u32,
        ) -> Result<Self, ShmError> {
            let storage = ApoRingStorage::new(sample_rate, channels, capacity_samples)?;
            let mut guard = registry().lock().unwrap_or_else(|poison| poison.into_inner());
            if guard.contains_key(name) {
                return Err(ShmError::AlreadyExists);
            }
            let mapping = Arc::new(InProcessMapping { storage });
            guard.insert(name.to_string(), Arc::clone(&mapping));
            drop(guard);
            Ok(Self {
                name: name.to_string(),
                mapping,
            })
        }

        pub fn create_or_open(
            name: &str,
            sample_rate: u32,
            channels: u16,
            capacity_samples: u32,
        ) -> Result<Self, ShmError> {
            match Self::create(name, sample_rate, channels, capacity_samples) {
                Ok(mapping) => Ok(mapping),
                Err(ShmError::AlreadyExists) => {
                    let existing = Self::open(name)?;
                    let header = existing.header();
                    if header.sample_rate() == sample_rate && header.channels() == channels {
                        Ok(existing)
                    } else {
                        Err(ShmError::AlreadyExists)
                    }
                }
                Err(err) => Err(err),
            }
        }

        pub fn open(name: &str) -> Result<Self, ShmError> {
            let guard = registry().lock().unwrap_or_else(|poison| poison.into_inner());
            let mapping = Arc::clone(guard.get(name).ok_or(ShmError::NotFound)?);
            drop(guard);
            Ok(Self {
                name: name.to_string(),
                mapping,
            })
        }

        pub fn header(&self) -> &ApoSharedHeader {
            self.mapping.storage.header()
        }

        pub fn ring(&self) -> Result<ApoRingBuffer<'_>, ApoError> {
            Ok(self.mapping.storage.ring())
        }

        pub fn push_samples(&self, samples: &[f32]) -> usize {
            self.mapping.storage.ring().push_samples(samples)
        }

        pub fn drain(&self) -> usize {
            self.mapping.storage.ring().drain()
        }

        pub fn bump_sequence(&self) -> u64 {
            self.header().bump_sequence()
        }

        pub fn process_block(
            &self,
            processor: &ApoProcessor,
            input_flag: BufferFlag,
            input: &[f32],
            output: &mut [f32],
            frames: usize,
        ) -> BufferFlag {
            let ring = self.mapping.storage.ring();
            processor.process_block(Some(&ring), input_flag, input, output, frames)
        }

        pub fn set_active(&self, active: bool) {
            self.header().set_active(active);
        }

        pub fn set_block_voice(&self, block_voice: bool) {
            self.header().set_block_voice(block_voice);
        }

        pub fn set_mic_amp_db(&self, db: f32) {
            self.header().set_mic_amp_db(db);
        }

        pub fn set_sound_gain(&self, gain: f32) {
            self.header().set_sound_gain(gain);
        }
    }

    impl Drop for SharedApoMapping {
        fn drop(&mut self) {
            let mut guard = registry().lock().unwrap_or_else(|poison| poison.into_inner());
            // Registry + self.mapping remain when this is the last handle.
            let last_handle = guard.get(&self.name).is_some_and(|entry| {
                Arc::ptr_eq(entry, &self.mapping) && Arc::strong_count(entry) <= 2
            });
            if last_handle {
                guard.remove(&self.name);
            }
        }
    }
}

#[cfg(windows)]
pub use windows_impl::SharedApoMapping;
#[cfg(not(windows))]
pub use fallback_impl::SharedApoMapping;

#[cfg(test)]
mod tests {
    use std::process;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::APO_ABI_VERSION;
    use crate::APO_MAGIC;
    use crate::processor::{ApoProcessor, BufferFlag};

    static NEXT_ID: AtomicU32 = AtomicU32::new(0);

    fn unique_name() -> String {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        format!("Local\\DeckPadApoTest_{}_{}", process::id(), id)
    }

    fn approx(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-5, "expected {b}, got {a}");
    }

    #[test]
    fn shared_mapping_round_trip_between_create_and_open_handles() {
        let name = unique_name();
        assert!(matches!(
            SharedApoMapping::open(&name),
            Err(ShmError::NotFound)
        ));

        let producer = SharedApoMapping::create(&name, 48_000, 2, 16).unwrap();
        assert!(matches!(
            SharedApoMapping::create(&name, 48_000, 2, 16),
            Err(ShmError::AlreadyExists)
        ));

        {
            let header = producer.header();
            assert_eq!(header.magic(), APO_MAGIC);
            assert_eq!(header.version(), APO_ABI_VERSION);
            assert_eq!(header.sample_rate(), 48_000);
            assert_eq!(header.channels(), 2);
            assert_eq!(header.capacity_samples(), 16);
            assert!(!header.is_active());
        }

        let consumer = SharedApoMapping::open(&name).unwrap();
        assert_eq!(consumer.header().magic(), APO_MAGIC);
        assert_eq!(consumer.header().capacity_samples(), 16);

        // Control setters on one view are visible through the other view.
        producer.set_active(true);
        producer.set_block_voice(true);
        producer.set_mic_amp_db(6.0206);
        producer.set_sound_gain(0.5);
        assert!(consumer.header().is_active());
        assert!(consumer.header().is_block_voice());
        approx(consumer.header().mic_amp_db(), 6.0206);
        approx(consumer.header().sound_gain(), 0.5);

        // Samples pushed by the producer are visible through the consumer view.
        let samples = [0.1_f32, -0.2, 0.3, -0.4];
        assert_eq!(producer.push_samples(&samples), 4);
        assert_eq!(consumer.ring().unwrap().available_samples(), 4);
        let mut raw = [0.0_f32; 4];
        assert_eq!(consumer.ring().unwrap().pop_samples(&mut raw), 4);
        assert_eq!(raw, samples);
        assert_eq!(producer.ring().unwrap().available_samples(), 0);

        // Consumer processing draws injected samples through the shared mapping.
        assert_eq!(producer.push_samples(&[0.1_f32, -0.2, 0.3, -0.4]), 4);
        let processor = ApoProcessor::new(48_000, 2).unwrap();
        let input = [0.2_f32, -0.1, 0.05, 0.1];
        let mut output = [0.0_f32; 4];
        let flag = consumer.process_block(&processor, BufferFlag::Valid, &input, &mut output, 2);
        assert_eq!(flag, BufferFlag::Valid);
        // block_voice replaces the microphone with sound_gain-scaled playback.
        approx(output[0], 0.05);
        approx(output[1], -0.1);
        approx(output[2], 0.15);
        approx(output[3], -0.2);
        assert_eq!(producer.ring().unwrap().available_samples(), 0);
        assert_eq!(producer.header().write_idx(), 8);
        assert_eq!(consumer.header().read_idx(), 8);

        // Mix mode: mic * 2 + playback * 0.5, all below the soft-clip knee.
        producer.set_block_voice(false);
        assert_eq!(producer.push_samples(&[0.1_f32, -0.2, 0.3, -0.4]), 4);
        let flag = consumer.process_block(&processor, BufferFlag::Valid, &input, &mut output, 2);
        assert_eq!(flag, BufferFlag::Valid);
        approx(output[0], 0.45);
        approx(output[1], -0.3);
        approx(output[2], 0.25);
        approx(output[3], 0.0);
        assert_eq!(producer.ring().unwrap().available_samples(), 0);

        // The name disappears once every handle to the mapping is closed.
        drop(producer);
        assert!(SharedApoMapping::open(&name).is_ok());
        drop(consumer);
        assert!(matches!(
            SharedApoMapping::open(&name),
            Err(ShmError::NotFound)
        ));
    }

    #[test]
    fn shared_mapping_validates_arguments_and_error_display() {
        assert!(matches!(
            SharedApoMapping::create(&unique_name(), 0, 2, 16),
            Err(ShmError::Protocol(ApoError::InvalidSampleRate))
        ));
        assert!(matches!(
            SharedApoMapping::create(&unique_name(), 48_000, 0, 16),
            Err(ShmError::Protocol(ApoError::InvalidChannels))
        ));
        assert!(matches!(
            SharedApoMapping::create(&unique_name(), 48_000, 2, 0),
            Err(ShmError::Protocol(ApoError::InvalidCapacity))
        ));
        assert!(!ShmError::AlreadyExists.to_string().is_empty());
        assert!(!ShmError::NotFound.to_string().is_empty());
        assert!(!ShmError::Os(5).to_string().is_empty());
        assert!(!ShmError::Protocol(ApoError::InvalidMagic).to_string().is_empty());
        assert!(std::error::Error::source(&ShmError::Protocol(ApoError::InvalidMagic)).is_some());
    }

    #[test]
    fn shared_mapping_create_or_open_and_drain() {
        let name = unique_name();
        let first = SharedApoMapping::create_or_open(&name, 48_000, 2, 16).unwrap();
        let second = SharedApoMapping::create_or_open(&name, 48_000, 2, 16).unwrap();
        assert_eq!(second.header().sample_rate(), 48_000);
        assert_eq!(second.header().channels(), 2);

        // Format mismatch on existing mapping returns AlreadyExists.
        assert!(matches!(
            SharedApoMapping::create_or_open(&name, 44_100, 2, 16),
            Err(ShmError::AlreadyExists)
        ));
        assert!(matches!(
            SharedApoMapping::create_or_open(&name, 48_000, 1, 16),
            Err(ShmError::AlreadyExists)
        ));

        assert_eq!(first.push_samples(&[0.1, 0.2, 0.3, 0.4]), 4);
        assert_eq!(second.drain(), 4);
        assert_eq!(first.ring().unwrap().available_samples(), 0);
        assert_eq!(first.bump_sequence(), 1);
        assert_eq!(second.header().sequence(), 1);
    }
}
