//! Shared-memory transport protocol between `deckpad-daemon` and the APO.
//!
//! Layout is fixed and cache-line sized (`ApoSharedHeader` = 64 bytes) followed
//! by `capacity_samples` slots of interleaved IEEE-754 `f32` samples stored as
//! `AtomicU32` bits. Producer and consumer indices are monotonic sample
//! counters; wrapping is handled by modulo addressing. The real-time consumer
//! path (`ApoRingBuffer::pop_samples`) performs no allocation.

use std::fmt;
use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, Ordering};

/// Start-of-header magic: ASCII `"DKPD"` in little-endian byte order.
pub const APO_MAGIC: u32 = u32::from_le_bytes(*b"DKPD");

/// Shared-memory ABI version.
pub const APO_ABI_VERSION: u32 = 1;

/// Injection is enabled (daemon is streaming playback into the ring).
pub const FLAG_ACTIVE: u32 = 1 << 0;

/// Replace microphone audio with injected playback instead of additive mixing.
pub const FLAG_BLOCK_VOICE: u32 = 1 << 1;

/// Validation / allocation errors for the shared-memory protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApoError {
    InvalidMagic,
    UnsupportedVersion,
    InvalidSampleRate,
    InvalidChannels,
    InvalidCapacity,
    BufferTooSmall,
}

impl fmt::Display for ApoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidMagic => "invalid APO shared-memory magic",
            Self::UnsupportedVersion => "unsupported APO shared-memory ABI version",
            Self::InvalidSampleRate => "invalid APO sample rate (must be non-zero)",
            Self::InvalidChannels => "invalid APO channel count (must be non-zero)",
            Self::InvalidCapacity => "invalid APO ring capacity (must be non-zero)",
            Self::BufferTooSmall => "sample buffer is smaller than header capacity",
        };
        f.write_str(message)
    }
}

impl std::error::Error for ApoError {}

/// Fixed shared-memory header at the start of the transport mapping.
///
/// All mutable fields are atomics so producer and real-time consumer can share
/// the header without locks. Only the producer writes `write_idx`, `flags`,
/// `mic_amp_db_bits`, `sound_gain_bits` and `sequence`; only the consumer
/// writes `read_idx`.
#[repr(C)]
#[derive(Debug)]
pub struct ApoSharedHeader {
    magic: AtomicU32,
    version: AtomicU32,
    sample_rate: AtomicU32,
    channels: AtomicU16,
    capacity_samples: AtomicU32,
    flags: AtomicU32,
    sequence: AtomicU64,
    write_idx: AtomicU64,
    read_idx: AtomicU64,
    mic_amp_db_bits: AtomicU32,
    sound_gain_bits: AtomicU32,
    _reserved: [u32; 2],
}

impl ApoSharedHeader {
    /// Creates an inactive header with 0 dB mic gain and unity playback gain.
    pub fn new(sample_rate: u32, channels: u16, capacity_samples: u32) -> Self {
        Self {
            magic: AtomicU32::new(APO_MAGIC),
            version: AtomicU32::new(APO_ABI_VERSION),
            sample_rate: AtomicU32::new(sample_rate),
            channels: AtomicU16::new(channels),
            capacity_samples: AtomicU32::new(capacity_samples),
            flags: AtomicU32::new(0),
            sequence: AtomicU64::new(0),
            write_idx: AtomicU64::new(0),
            read_idx: AtomicU64::new(0),
            mic_amp_db_bits: AtomicU32::new(0.0_f32.to_bits()),
            sound_gain_bits: AtomicU32::new(1.0_f32.to_bits()),
            _reserved: [0; 2],
        }
    }

    /// Validates that the header describes a usable ring.
    pub fn validate(&self) -> Result<(), ApoError> {
        if self.magic.load(Ordering::Acquire) != APO_MAGIC {
            return Err(ApoError::InvalidMagic);
        }
        if self.version.load(Ordering::Acquire) != APO_ABI_VERSION {
            return Err(ApoError::UnsupportedVersion);
        }
        if self.sample_rate.load(Ordering::Acquire) == 0 {
            return Err(ApoError::InvalidSampleRate);
        }
        if self.channels.load(Ordering::Acquire) == 0 {
            return Err(ApoError::InvalidChannels);
        }
        if self.capacity_samples.load(Ordering::Acquire) == 0 {
            return Err(ApoError::InvalidCapacity);
        }
        Ok(())
    }

    pub fn magic(&self) -> u32 {
        self.magic.load(Ordering::Acquire)
    }

    pub fn version(&self) -> u32 {
        self.version.load(Ordering::Acquire)
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate.load(Ordering::Acquire)
    }

    pub fn channels(&self) -> u16 {
        self.channels.load(Ordering::Acquire)
    }

    pub fn capacity_samples(&self) -> u32 {
        self.capacity_samples.load(Ordering::Acquire)
    }

    pub fn flags(&self) -> u32 {
        self.flags.load(Ordering::Acquire)
    }

    pub fn set_flags(&self, flags: u32) {
        self.flags.store(flags, Ordering::Release);
    }

    pub fn set_flag(&self, flag: u32, enabled: bool) {
        if enabled {
            self.flags.fetch_or(flag, Ordering::AcqRel);
        } else {
            self.flags.fetch_and(!flag, Ordering::AcqRel);
        }
    }

    pub fn is_active(&self) -> bool {
        self.flags.load(Ordering::Acquire) & FLAG_ACTIVE != 0
    }

    pub fn set_active(&self, active: bool) {
        self.set_flag(FLAG_ACTIVE, active);
    }

    pub fn is_block_voice(&self) -> bool {
        self.flags.load(Ordering::Acquire) & FLAG_BLOCK_VOICE != 0
    }

    pub fn set_block_voice(&self, block_voice: bool) {
        self.set_flag(FLAG_BLOCK_VOICE, block_voice);
    }

    pub fn write_idx(&self) -> u64 {
        self.write_idx.load(Ordering::Acquire)
    }

    pub fn read_idx(&self) -> u64 {
        self.read_idx.load(Ordering::Acquire)
    }

    /// Microphone gain in dB. Non-finite values read back as 0 dB.
    pub fn mic_amp_db(&self) -> f32 {
        let db = f32::from_bits(self.mic_amp_db_bits.load(Ordering::Acquire));
        if db.is_finite() { db } else { 0.0 }
    }

    pub fn set_mic_amp_db(&self, db: f32) {
        let sanitized = if db.is_finite() { db } else { 0.0 };
        self.mic_amp_db_bits
            .store(sanitized.to_bits(), Ordering::Release);
    }

    /// Linear gain applied to injected playback samples (default 1.0).
    pub fn sound_gain(&self) -> f32 {
        let gain = f32::from_bits(self.sound_gain_bits.load(Ordering::Acquire));
        if gain.is_finite() && gain >= 0.0 {
            gain
        } else {
            1.0
        }
    }

    pub fn set_sound_gain(&self, gain: f32) {
        let sanitized = if gain.is_finite() { gain.max(0.0) } else { 1.0 };
        self.sound_gain_bits
            .store(sanitized.to_bits(), Ordering::Release);
    }

    /// Monotonic producer heartbeat / control-generation counter.
    pub fn sequence(&self) -> u64 {
        self.sequence.load(Ordering::Acquire)
    }

    /// Bumps the heartbeat counter and returns the new value.
    pub fn bump_sequence(&self) -> u64 {
        self.sequence.fetch_add(1, Ordering::AcqRel) + 1
    }
}

/// Lock-free single-producer / single-consumer ring over shared-memory slots.
#[derive(Debug, Clone, Copy)]
pub struct ApoRingBuffer<'a> {
    header: &'a ApoSharedHeader,
    slots: &'a [AtomicU32],
}

impl<'a> ApoRingBuffer<'a> {
    /// Binds a validated header to a contiguous slot slice.
    pub fn new(header: &'a ApoSharedHeader, slots: &'a [AtomicU32]) -> Result<Self, ApoError> {
        header.validate()?;
        let capacity = header.capacity_samples() as usize;
        if slots.len() < capacity {
            return Err(ApoError::BufferTooSmall);
        }
        Ok(Self {
            header,
            slots: &slots[..capacity],
        })
    }

    pub fn header(&self) -> &'a ApoSharedHeader {
        self.header
    }

    pub fn capacity_samples(&self) -> usize {
        self.slots.len()
    }

    /// Approximate number of readable samples (safe to call from either side).
    pub fn available_samples(&self) -> usize {
        let write = self.header.write_idx.load(Ordering::Acquire);
        let read = self.header.read_idx.load(Ordering::Acquire);
        write.wrapping_sub(read).min(self.slots.len() as u64) as usize
    }

    /// Number of samples that can currently be written.
    pub fn free_samples(&self) -> usize {
        self.slots.len() - self.available_samples()
    }

    /// Producer: writes as many samples as fit and returns the count written.
    pub fn push_samples(&self, samples: &[f32]) -> usize {
        let cap = self.slots.len();
        if cap == 0 || samples.is_empty() {
            return 0;
        }
        let write = self.header.write_idx.load(Ordering::Relaxed);
        let read = self.header.read_idx.load(Ordering::Acquire);
        let used = write.wrapping_sub(read).min(cap as u64) as usize;
        let free = cap - used;
        let n = samples.len().min(free);
        if n == 0 {
            return 0;
        }

        let start = (write % cap as u64) as usize;
        let first = n.min(cap - start);
        for (slot, sample) in self.slots[start..start + first]
            .iter()
            .zip(&samples[..first])
        {
            slot.store(sample.to_bits(), Ordering::Relaxed);
        }
        let remaining = n - first;
        for (slot, sample) in self.slots[..remaining].iter().zip(&samples[first..n]) {
            slot.store(sample.to_bits(), Ordering::Relaxed);
        }

        self.header
            .write_idx
            .store(write.wrapping_add(n as u64), Ordering::Release);
        n
    }

    /// Consumer (real-time safe): reads up to `out.len()` samples, returns count.
    pub fn pop_samples(&self, out: &mut [f32]) -> usize {
        let cap = self.slots.len();
        if cap == 0 || out.is_empty() {
            return 0;
        }
        let write = self.header.write_idx.load(Ordering::Acquire);
        let read = self.header.read_idx.load(Ordering::Relaxed);
        let available = write.wrapping_sub(read).min(cap as u64) as usize;
        let n = out.len().min(available);
        if n == 0 {
            return 0;
        }

        let start = (read % cap as u64) as usize;
        let first = n.min(cap - start);
        for (dst, slot) in out[..first]
            .iter_mut()
            .zip(&self.slots[start..start + first])
        {
            *dst = f32::from_bits(slot.load(Ordering::Relaxed));
        }
        let remaining = n - first;
        for (dst, slot) in out[first..n].iter_mut().zip(&self.slots[..remaining]) {
            *dst = f32::from_bits(slot.load(Ordering::Relaxed));
        }

        self.header
            .read_idx
            .store(read.wrapping_add(n as u64), Ordering::Release);
        n
    }

    /// Consumer: drops all buffered samples by advancing `read_idx` to `write_idx`.
    pub fn drain(&self) -> usize {
        let cap = self.slots.len() as u64;
        let write = self.header.write_idx.load(Ordering::Acquire);
        let read = self.header.read_idx.load(Ordering::Relaxed);
        let dropped = write.wrapping_sub(read).min(cap) as usize;
        if dropped > 0 {
            self.header.read_idx.store(write, Ordering::Release);
        }
        dropped
    }
}

/// Owned in-process backing store for a ring (used by tests and the daemon).
#[derive(Debug)]
pub struct ApoRingStorage {
    header: ApoSharedHeader,
    slots: Box<[AtomicU32]>,
}

impl ApoRingStorage {
    pub fn new(sample_rate: u32, channels: u16, capacity_samples: u32) -> Result<Self, ApoError> {
        let header = ApoSharedHeader::new(sample_rate, channels, capacity_samples);
        header.validate()?;
        let slots: Box<[AtomicU32]> = (0..capacity_samples)
            .map(|_| AtomicU32::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Ok(Self { header, slots })
    }

    pub fn header(&self) -> &ApoSharedHeader {
        &self.header
    }

    pub fn ring(&self) -> ApoRingBuffer<'_> {
        ApoRingBuffer {
            header: &self.header,
            slots: &self.slots,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};

    fn approx(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-6, "expected {b}, got {a}");
    }

    #[test]
    fn header_is_cache_line_sized_with_stable_field_offsets() {
        assert_eq!(size_of::<ApoSharedHeader>(), 64);
        assert_eq!(align_of::<ApoSharedHeader>(), 8);
        assert_eq!(offset_of!(ApoSharedHeader, magic), 0);
        assert_eq!(offset_of!(ApoSharedHeader, version), 4);
        assert_eq!(offset_of!(ApoSharedHeader, sample_rate), 8);
        assert_eq!(offset_of!(ApoSharedHeader, channels), 12);
        assert_eq!(offset_of!(ApoSharedHeader, capacity_samples), 16);
        assert_eq!(offset_of!(ApoSharedHeader, flags), 20);
        assert_eq!(offset_of!(ApoSharedHeader, sequence), 24);
        assert_eq!(offset_of!(ApoSharedHeader, write_idx), 32);
        assert_eq!(offset_of!(ApoSharedHeader, read_idx), 40);
        assert_eq!(offset_of!(ApoSharedHeader, mic_amp_db_bits), 48);
        assert_eq!(offset_of!(ApoSharedHeader, sound_gain_bits), 52);
    }

    #[test]
    fn header_defaults_and_accessors() {
        let header = ApoSharedHeader::new(48_000, 2, 1_024);
        header.validate().unwrap();
        assert_eq!(header.magic(), APO_MAGIC);
        assert_eq!(header.magic(), 0x4450_4B44);
        assert_eq!(header.version(), APO_ABI_VERSION);
        assert_eq!(header.sample_rate(), 48_000);
        assert_eq!(header.channels(), 2);
        assert_eq!(header.capacity_samples(), 1_024);
        assert_eq!(header.flags(), 0);
        assert!(!header.is_active());
        assert!(!header.is_block_voice());
        assert_eq!(header.write_idx(), 0);
        assert_eq!(header.read_idx(), 0);
        approx(header.mic_amp_db(), 0.0);
        approx(header.sound_gain(), 1.0);
        assert_eq!(header.sequence(), 0);

        header.set_active(true);
        header.set_block_voice(true);
        assert!(header.is_active());
        assert!(header.is_block_voice());
        assert_eq!(header.flags(), FLAG_ACTIVE | FLAG_BLOCK_VOICE);
        header.set_active(false);
        assert!(!header.is_active());
        assert!(header.is_block_voice());

        header.set_mic_amp_db(6.0);
        approx(header.mic_amp_db(), 6.0);
        header.set_mic_amp_db(f32::NAN);
        approx(header.mic_amp_db(), 0.0);
        header.set_sound_gain(0.5);
        approx(header.sound_gain(), 0.5);
        header.set_sound_gain(f32::INFINITY);
        approx(header.sound_gain(), 1.0);

        assert_eq!(header.bump_sequence(), 1);
        assert_eq!(header.bump_sequence(), 2);
        header.set_flags(FLAG_ACTIVE);
        assert!(header.is_active());
        assert!(!header.is_block_voice());
    }

    #[test]
    fn header_and_ring_validation() {
        let header = ApoSharedHeader::new(48_000, 2, 8);
        let slots: Vec<AtomicU32> = (0..8).map(|_| AtomicU32::new(0)).collect();
        assert!(ApoRingBuffer::new(&header, &slots).is_ok());
        assert_eq!(
            ApoRingBuffer::new(&header, &slots[..4]).unwrap_err(),
            ApoError::BufferTooSmall
        );

        let bad_rate = ApoSharedHeader::new(0, 2, 8);
        assert_eq!(bad_rate.validate(), Err(ApoError::InvalidSampleRate));
        let bad_channels = ApoSharedHeader::new(48_000, 0, 8);
        assert_eq!(bad_channels.validate(), Err(ApoError::InvalidChannels));
        let bad_capacity = ApoSharedHeader::new(48_000, 2, 0);
        assert_eq!(bad_capacity.validate(), Err(ApoError::InvalidCapacity));
        assert_eq!(
            ApoRingStorage::new(48_000, 2, 0).unwrap_err(),
            ApoError::InvalidCapacity
        );

        let bad_magic = ApoSharedHeader::new(48_000, 2, 8);
        bad_magic.magic.store(0, Ordering::Relaxed);
        assert_eq!(bad_magic.validate(), Err(ApoError::InvalidMagic));
        let bad_version = ApoSharedHeader::new(48_000, 2, 8);
        bad_version.version.store(99, Ordering::Relaxed);
        assert_eq!(bad_version.validate(), Err(ApoError::UnsupportedVersion));

        assert!(!ApoError::InvalidMagic.to_string().is_empty());
    }

    #[test]
    fn ring_push_pop_and_bounds() {
        let storage = ApoRingStorage::new(48_000, 2, 4).unwrap();
        let ring = storage.ring();
        assert_eq!(ring.capacity_samples(), 4);
        assert_eq!(ring.available_samples(), 0);
        assert_eq!(ring.free_samples(), 4);

        assert_eq!(ring.push_samples(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]), 4);
        assert_eq!(ring.available_samples(), 4);
        assert_eq!(ring.free_samples(), 0);
        assert_eq!(ring.push_samples(&[7.0]), 0);

        let mut out = [0.0; 6];
        assert_eq!(ring.pop_samples(&mut out), 4);
        assert_eq!(out[..4], [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(ring.available_samples(), 0);
        assert_eq!(ring.pop_samples(&mut out), 0);

        assert_eq!(ring.push_samples(&[0.25]), 1);
        let mut one = [0.0; 1];
        assert_eq!(ring.pop_samples(&mut one), 1);
        approx(one[0], 0.25);
    }

    #[test]
    fn ring_wraps_around_preserving_sample_order() {
        let storage = ApoRingStorage::new(48_000, 1, 8).unwrap();
        let ring = storage.ring();

        assert_eq!(ring.push_samples(&[0.0, 1.0, 2.0, 3.0, 4.0, 5.0]), 6);
        let mut out = [0.0; 4];
        assert_eq!(ring.pop_samples(&mut out), 4);
        assert_eq!(out, [0.0, 1.0, 2.0, 3.0]);

        // write_idx = 6, read_idx = 4, free = 6; push 6 wraps past slot 7 to slot 0..3.
        assert_eq!(ring.push_samples(&[6.0, 7.0, 8.0, 9.0, 10.0, 11.0]), 6);
        assert_eq!(ring.available_samples(), 8);
        assert_eq!(ring.push_samples(&[12.0]), 0);

        let mut all = [0.0; 8];
        assert_eq!(ring.pop_samples(&mut all), 8);
        assert_eq!(all, [4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0]);
        assert_eq!(ring.available_samples(), 0);
    }

    #[test]
    fn ring_partial_pop_and_drain() {
        let storage = ApoRingStorage::new(48_000, 2, 8).unwrap();
        let ring = storage.ring();
        assert_eq!(ring.push_samples(&[1.0, 2.0, 3.0, 4.0, 5.0]), 5);

        let mut small = [0.0; 2];
        assert_eq!(ring.pop_samples(&mut small), 2);
        assert_eq!(small, [1.0, 2.0]);
        assert_eq!(ring.available_samples(), 3);

        assert_eq!(ring.drain(), 3);
        assert_eq!(ring.available_samples(), 0);
        assert_eq!(ring.drain(), 0);
        assert_eq!(storage.header().read_idx(), 5);
        assert_eq!(storage.header().write_idx(), 5);

        // After drain the ring is reusable.
        assert_eq!(ring.push_samples(&[9.0]), 1);
        let mut one = [0.0; 1];
        assert_eq!(ring.pop_samples(&mut one), 1);
        assert_eq!(one, [9.0]);
    }

    #[test]
    fn ring_push_pop_with_threads_is_lossless() {
        use std::sync::Arc;
        use std::thread;

        let storage = Arc::new(ApoRingStorage::new(48_000, 1, 64).unwrap());
        let producer_storage = Arc::clone(&storage);
        let total = 10_000usize;

        let producer = thread::spawn(move || {
            let ring = producer_storage.ring();
            let mut next = 0usize;
            while next < total {
                let mut chunk = [0.0_f32; 7];
                for (i, slot) in chunk.iter_mut().enumerate() {
                    *slot = (next + i) as f32;
                }
                let want = chunk.len().min(total - next);
                let written = ring.push_samples(&chunk[..want]);
                next += written;
                if written == 0 {
                    std::thread::yield_now();
                }
            }
        });

        let consumer_storage = Arc::clone(&storage);
        let consumer = thread::spawn(move || {
            let ring = consumer_storage.ring();
            let mut received = 0usize;
            let mut buf = [0.0_f32; 5];
            while received < total {
                let got = ring.pop_samples(&mut buf);
                for &sample in &buf[..got] {
                    assert_eq!(sample, received as f32);
                    received += 1;
                }
                if got == 0 {
                    std::thread::yield_now();
                }
            }
        });

        producer.join().unwrap();
        consumer.join().unwrap();
        assert_eq!(storage.ring().available_samples(), 0);
    }
}
