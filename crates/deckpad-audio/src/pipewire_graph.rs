//! Cross-platform PipeWire virtual microphone graph, routing, format negotiation,
//! session lifecycle, and lock-free SPSC PCM ring-buffer layer.
//!
//! This module is intentionally platform-independent (compiled and tested on all OSes,
//! including Windows and macOS) so the PipeWire node properties, link planning, sample
//! format negotiation, underrun/overrun handling, and stream lifecycle logic can be
//! verified without requiring `libpipewire-0.3-dev`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::backend::{AudioDeviceInfo, AudioError, DeviceKind};
use crate::playback::PlaybackEngine;

/// Default PipeWire `node.name` for the DeckPad virtual microphone source.
pub const DECKPAD_VIRTUAL_MIC_NODE_NAME: &str = "deckpad_mic";
/// Default human-readable PipeWire `node.description` for the virtual microphone.
pub const DECKPAD_VIRTUAL_MIC_DESCRIPTION: &str = "DeckPad Mic";
/// PipeWire `media.class` that exposes the node as a virtual microphone source.
pub const DECKPAD_VIRTUAL_MIC_MEDIA_CLASS: &str = "Audio/Source/Virtual";
/// Underlying PipeWire adapter factory used to instantiate the virtual source node.
pub const PIPEWIRE_NULL_AUDIO_FACTORY: &str = "support.null-audio-sink";
/// PipeWire adapter factory name passed to `Core::create_object`.
pub const PIPEWIRE_ADAPTER_FACTORY: &str = "adapter";
/// PipeWire link factory name passed to `Core::create_object`.
pub const PIPEWIRE_LINK_FACTORY: &str = "link-factory";
/// Default PipeWire node name for DeckPad's PCM injection playback stream.
pub const DECKPAD_INJECT_STREAM_NAME: &str = "deckpad_mic_inject";
/// Default PipeWire node name for DeckPad's physical microphone capture stream.
pub const DECKPAD_CAPTURE_STREAM_NAME: &str = "deckpad_mic_capture";
/// Default virtual microphone sample rate in Hz.
pub const DEFAULT_SAMPLE_RATE: u32 = 48_000;
/// Default virtual microphone channel count (stereo).
pub const DEFAULT_CHANNELS: u16 = 2;
/// Default PipeWire processing quantum in frames (~5.33 ms at 48 kHz).
pub const DEFAULT_QUANTUM_FRAMES: u32 = 256;
/// Default ring-buffer capacity in frames (~85 ms at 48 kHz).
pub const DEFAULT_RING_BUFFER_FRAMES: usize = 4_096;

/// Standard PipeWire / SPA audio channel positions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ChannelPosition {
    Mono,
    Fl,
    Fr,
    Fc,
    Lfe,
    Rl,
    Rr,
    Aux(u16),
    Custom(String),
}

impl ChannelPosition {
    /// PipeWire `audio.position` token name.
    pub fn as_pw_str(&self) -> String {
        match self {
            ChannelPosition::Mono => "MONO".into(),
            ChannelPosition::Fl => "FL".into(),
            ChannelPosition::Fr => "FR".into(),
            ChannelPosition::Fc => "FC".into(),
            ChannelPosition::Lfe => "LFE".into(),
            ChannelPosition::Rl => "RL".into(),
            ChannelPosition::Rr => "RR".into(),
            ChannelPosition::Aux(n) => format!("AUX{n}"),
            ChannelPosition::Custom(name) => name.clone(),
        }
    }

    /// Parse a PipeWire channel position token (case-insensitive).
    pub fn from_pw_str(value: &str) -> Self {
        let trimmed = value.trim();
        match trimmed.to_ascii_uppercase().as_str() {
            "MONO" => ChannelPosition::Mono,
            "FL" => ChannelPosition::Fl,
            "FR" => ChannelPosition::Fr,
            "FC" => ChannelPosition::Fc,
            "LFE" => ChannelPosition::Lfe,
            "RL" => ChannelPosition::Rl,
            "RR" => ChannelPosition::Rr,
            upper if upper.starts_with("AUX") => upper[3..]
                .parse::<u16>()
                .map(ChannelPosition::Aux)
                .unwrap_or_else(|_| ChannelPosition::Custom(trimmed.to_string())),
            _ => ChannelPosition::Custom(trimmed.to_string()),
        }
    }

    /// Default channel positions for a given channel count.
    pub fn default_for_channels(channels: u16) -> Vec<Self> {
        match channels {
            0 | 1 => vec![ChannelPosition::Mono],
            2 => vec![ChannelPosition::Fl, ChannelPosition::Fr],
            4 => vec![
                ChannelPosition::Fl,
                ChannelPosition::Fr,
                ChannelPosition::Rl,
                ChannelPosition::Rr,
            ],
            6 => vec![
                ChannelPosition::Fl,
                ChannelPosition::Fr,
                ChannelPosition::Fc,
                ChannelPosition::Lfe,
                ChannelPosition::Rl,
                ChannelPosition::Rr,
            ],
            n => (0..n).map(ChannelPosition::Aux).collect(),
        }
    }
}

/// Format a slice of channel positions as a PipeWire `audio.position` list (e.g. `"FL,FR"`).
pub fn format_channel_positions(positions: &[ChannelPosition]) -> String {
    positions
        .iter()
        .map(ChannelPosition::as_pw_str)
        .collect::<Vec<_>>()
        .join(",")
}

/// Configuration for the DeckPad PipeWire virtual microphone node and streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PipeWireNodeConfig {
    pub node_name: String,
    pub node_description: String,
    pub media_class: String,
    pub media_role: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub channel_positions: Vec<ChannelPosition>,
    pub quantum_frames: u32,
    pub ring_buffer_frames: usize,
    pub object_linger: bool,
    pub autoconnect_streams: bool,
}

impl Default for PipeWireNodeConfig {
    fn default() -> Self {
        Self {
            node_name: DECKPAD_VIRTUAL_MIC_NODE_NAME.into(),
            node_description: DECKPAD_VIRTUAL_MIC_DESCRIPTION.into(),
            media_class: DECKPAD_VIRTUAL_MIC_MEDIA_CLASS.into(),
            media_role: "Communication".into(),
            sample_rate: DEFAULT_SAMPLE_RATE,
            channels: DEFAULT_CHANNELS,
            channel_positions: ChannelPosition::default_for_channels(DEFAULT_CHANNELS),
            quantum_frames: DEFAULT_QUANTUM_FRAMES,
            ring_buffer_frames: DEFAULT_RING_BUFFER_FRAMES,
            object_linger: false,
            autoconnect_streams: false,
        }
    }
}

impl PipeWireNodeConfig {
    /// Create a mono virtual microphone configuration at the given sample rate.
    pub fn mono(sample_rate: u32) -> Self {
        Self {
            sample_rate: sample_rate.max(1),
            channels: 1,
            channel_positions: ChannelPosition::default_for_channels(1),
            ..Self::default()
        }
    }

    /// Normalize invariants (non-zero rate/channels/quantum and matching channel positions).
    pub fn normalized(mut self) -> Self {
        self.sample_rate = self.sample_rate.max(1);
        self.channels = self.channels.max(1);
        self.quantum_frames = self.quantum_frames.max(16);
        self.ring_buffer_frames = self.ring_buffer_frames.max(self.quantum_frames as usize * 2);
        if self.node_name.trim().is_empty() {
            self.node_name = DECKPAD_VIRTUAL_MIC_NODE_NAME.into();
        }
        if self.node_description.trim().is_empty() {
            self.node_description = DECKPAD_VIRTUAL_MIC_DESCRIPTION.into();
        }
        if self.media_class.trim().is_empty() {
            self.media_class = DECKPAD_VIRTUAL_MIC_MEDIA_CLASS.into();
        }
        if self.channel_positions.len() != usize::from(self.channels) {
            self.channel_positions = ChannelPosition::default_for_channels(self.channels);
        }
        self
    }

    /// Desired `AudioFormatSpec` derived from this node configuration.
    pub fn desired_format(&self) -> AudioFormatSpec {
        let normalized = self.clone().normalized();
        AudioFormatSpec {
            format: PipeWireSampleFormat::F32Le,
            sample_rate: normalized.sample_rate,
            channels: normalized.channels,
            quantum_frames: normalized.quantum_frames,
        }
    }
}

/// Ordered PipeWire `pw_properties` dictionary ready to hand to PipeWire's C/Rust API.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PipeWireNodeProperties {
    entries: BTreeMap<String, String>,
}

impl PipeWireNodeProperties {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.entries.insert(key.into(), value.into());
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(String::as_str)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Build properties for creating the `Audio/Source/Virtual` adapter node (`DeckPad Mic`).
    pub fn for_virtual_mic_node(config: &PipeWireNodeConfig) -> Self {
        let cfg = config.clone().normalized();
        let mut props = Self::new();
        props.insert("factory.name", PIPEWIRE_NULL_AUDIO_FACTORY);
        props.insert("media.type", "Audio");
        props.insert("media.category", "Source");
        props.insert("media.class", cfg.media_class);
        props.insert("media.role", cfg.media_role);
        props.insert("node.name", cfg.node_name);
        props.insert("node.description", cfg.node_description.clone());
        props.insert("node.nick", cfg.node_description);
        props.insert("node.virtual", "true");
        props.insert("audio.rate", cfg.sample_rate.to_string());
        props.insert("audio.channels", cfg.channels.to_string());
        props.insert("audio.position", format_channel_positions(&cfg.channel_positions));
        props.insert(
            "node.latency",
            format!("{}/{}", cfg.quantum_frames, cfg.sample_rate),
        );
        props.insert(
            "object.linger",
            if cfg.object_linger { "true" } else { "false" },
        );
        props
    }

    /// Build properties for DeckPad's PCM injection playback stream targeting the virtual mic.
    pub fn for_inject_stream(config: &PipeWireNodeConfig) -> Self {
        let cfg = config.clone().normalized();
        let mut props = Self::new();
        props.insert("media.type", "Audio");
        props.insert("media.category", "Playback");
        props.insert("media.role", cfg.media_role);
        props.insert("node.name", DECKPAD_INJECT_STREAM_NAME);
        props.insert("node.description", "DeckPad Mic Injection");
        props.insert("target.object", cfg.node_name);
        props.insert("audio.rate", cfg.sample_rate.to_string());
        props.insert("audio.channels", cfg.channels.to_string());
        props.insert("audio.position", format_channel_positions(&cfg.channel_positions));
        props.insert(
            "node.latency",
            format!("{}/{}", cfg.quantum_frames, cfg.sample_rate),
        );
        props.insert(
            "node.autoconnect",
            if cfg.autoconnect_streams { "true" } else { "false" },
        );
        props.insert("stream.dont-remix", "false");
        props
    }

    /// Build properties for capturing the physical microphone into DeckPad's mixer.
    pub fn for_capture_stream(
        config: &PipeWireNodeConfig,
        physical_mic_target: Option<&str>,
    ) -> Self {
        let cfg = config.clone().normalized();
        let mut props = Self::new();
        props.insert("media.type", "Audio");
        props.insert("media.category", "Capture");
        props.insert("media.role", cfg.media_role);
        props.insert("node.name", DECKPAD_CAPTURE_STREAM_NAME);
        props.insert("node.description", "DeckPad Physical Mic Capture");
        props.insert("audio.rate", cfg.sample_rate.to_string());
        props.insert("audio.channels", cfg.channels.to_string());
        props.insert("audio.position", format_channel_positions(&cfg.channel_positions));
        props.insert(
            "node.latency",
            format!("{}/{}", cfg.quantum_frames, cfg.sample_rate),
        );
        props.insert(
            "node.autoconnect",
            if cfg.autoconnect_streams { "true" } else { "false" },
        );
        if let Some(target) = physical_mic_target.map(str::trim).filter(|s| !s.is_empty()) {
            props.insert("target.object", target);
        }
        props
    }

    /// Build properties for creating a PipeWire port-to-port link via `link-factory`.
    pub fn for_link(link: &DesiredLink) -> Self {
        let mut props = Self::new();
        props.insert("link.output.node", link.output_node_id.to_string());
        props.insert("link.output.port", link.output_port_id.to_string());
        props.insert("link.input.node", link.input_node_id.to_string());
        props.insert("link.input.port", link.input_port_id.to_string());
        props.insert("object.linger", "false");
        props
    }
}

/// Supported interleaved PipeWire SPA PCM sample formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PipeWireSampleFormat {
    F32Le,
    S32Le,
    S24Le,
    S16Le,
}

impl PipeWireSampleFormat {
    /// Bytes per single channel sample.
    #[inline]
    pub const fn bytes_per_sample(self) -> usize {
        match self {
            PipeWireSampleFormat::F32Le | PipeWireSampleFormat::S32Le => 4,
            PipeWireSampleFormat::S24Le => 3,
            PipeWireSampleFormat::S16Le => 2,
        }
    }

    /// PipeWire SPA format identifier string.
    pub const fn spa_name(self) -> &'static str {
        match self {
            PipeWireSampleFormat::F32Le => "F32LE",
            PipeWireSampleFormat::S32Le => "S32LE",
            PipeWireSampleFormat::S24Le => "S24LE",
            PipeWireSampleFormat::S16Le => "S16LE",
        }
    }

    /// Preference rank (higher is preferred when negotiating against peer capabilities).
    #[inline]
    pub const fn preference_rank(self) -> u8 {
        match self {
            PipeWireSampleFormat::F32Le => 4,
            PipeWireSampleFormat::S32Le => 3,
            PipeWireSampleFormat::S24Le => 2,
            PipeWireSampleFormat::S16Le => 1,
        }
    }
}

/// Negotiated or requested PipeWire stream audio format specification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFormatSpec {
    pub format: PipeWireSampleFormat,
    pub sample_rate: u32,
    pub channels: u16,
    pub quantum_frames: u32,
}

impl Default for AudioFormatSpec {
    fn default() -> Self {
        Self {
            format: PipeWireSampleFormat::F32Le,
            sample_rate: DEFAULT_SAMPLE_RATE,
            channels: DEFAULT_CHANNELS,
            quantum_frames: DEFAULT_QUANTUM_FRAMES,
        }
    }
}

impl AudioFormatSpec {
    /// Stride in bytes for one interleaved frame across all channels.
    #[inline]
    pub fn frame_stride_bytes(self) -> usize {
        self.format.bytes_per_sample() * usize::from(self.channels.max(1))
    }

    /// Total bytes required for `frames` interleaved frames.
    #[inline]
    pub fn block_bytes(self, frames: usize) -> usize {
        self.frame_stride_bytes().saturating_mul(frames)
    }
}

/// Advertised capabilities of a PipeWire peer/graph for format negotiation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormatCapabilities {
    pub formats: Vec<PipeWireSampleFormat>,
    pub min_rate: u32,
    pub max_rate: u32,
    /// Discrete preferred rates; when empty, any rate in `[min_rate, max_rate]` is accepted.
    pub discrete_rates: Vec<u32>,
    pub min_channels: u16,
    pub max_channels: u16,
    pub min_quantum: u32,
    pub max_quantum: u32,
}

impl Default for FormatCapabilities {
    fn default() -> Self {
        Self {
            formats: vec![
                PipeWireSampleFormat::F32Le,
                PipeWireSampleFormat::S32Le,
                PipeWireSampleFormat::S24Le,
                PipeWireSampleFormat::S16Le,
            ],
            min_rate: 8_000,
            max_rate: 192_000,
            discrete_rates: vec![48_000, 44_100, 96_000, 32_000, 16_000],
            min_channels: 1,
            max_channels: 8,
            min_quantum: 32,
            max_quantum: 4_096,
        }
    }
}

/// Negotiate a concrete `AudioFormatSpec` given a desired spec and peer capabilities.
pub fn negotiate_format(
    desired: &AudioFormatSpec,
    caps: &FormatCapabilities,
) -> Result<AudioFormatSpec, AudioError> {
    if caps.formats.is_empty() {
        return Err(AudioError::Backend(
            "PipeWire format negotiation failed: peer offers no PCM formats".into(),
        ));
    }
    if caps.min_rate == 0 || caps.min_rate > caps.max_rate {
        return Err(AudioError::Backend(format!(
            "PipeWire format negotiation failed: invalid sample rate range {}..={}",
            caps.min_rate, caps.max_rate
        )));
    }
    if caps.min_channels == 0 || caps.min_channels > caps.max_channels {
        return Err(AudioError::Backend(format!(
            "PipeWire format negotiation failed: invalid channel range {}..={}",
            caps.min_channels, caps.max_channels
        )));
    }

    let format = if caps.formats.contains(&desired.format) {
        desired.format
    } else {
        caps.formats
            .iter()
            .copied()
            .max_by_key(|fmt| fmt.preference_rank())
            .ok_or_else(|| AudioError::Backend("no compatible PipeWire sample format".into()))?
    };

    let sample_rate = if caps.discrete_rates.is_empty() {
        desired.sample_rate.clamp(caps.min_rate, caps.max_rate)
    } else {
        let valid_rates: Vec<u32> = caps
            .discrete_rates
            .iter()
            .copied()
            .filter(|&r| r >= caps.min_rate && r <= caps.max_rate)
            .collect();
        if valid_rates.is_empty() {
            desired.sample_rate.clamp(caps.min_rate, caps.max_rate)
        } else if valid_rates.contains(&desired.sample_rate) {
            desired.sample_rate
        } else {
            valid_rates
                .into_iter()
                .min_by_key(|&r| (r.abs_diff(desired.sample_rate), std::cmp::Reverse(r)))
                .unwrap_or(caps.min_rate)
        }
    };

    let channels = desired
        .channels
        .max(1)
        .clamp(caps.min_channels, caps.max_channels);

    let min_q = caps.min_quantum.max(1);
    let max_q = caps.max_quantum.max(min_q);
    let quantum_frames = desired.quantum_frames.clamp(min_q, max_q);

    Ok(AudioFormatSpec {
        format,
        sample_rate,
        channels,
        quantum_frames,
    })
}

/// Encode interleaved normalized `f32` samples (`[-1.0, 1.0]`) into PipeWire byte layout.
///
/// Returns the number of bytes written to `out`.
pub fn encode_f32_to_pw_bytes(
    samples: &[f32],
    format: PipeWireSampleFormat,
    out: &mut [u8],
) -> usize {
    let bps = format.bytes_per_sample();
    let count = samples.len().min(out.len() / bps);
    for (i, &sample) in samples.iter().take(count).enumerate() {
        let clamped = if sample.is_finite() {
            sample.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let offset = i * bps;
        match format {
            PipeWireSampleFormat::F32Le => {
                out[offset..offset + 4].copy_from_slice(&clamped.to_le_bytes());
            }
            PipeWireSampleFormat::S32Le => {
                let scaled = (f64::from(clamped) * f64::from(i32::MAX))
                    .round()
                    .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
                out[offset..offset + 4].copy_from_slice(&scaled.to_le_bytes());
            }
            PipeWireSampleFormat::S24Le => {
                const MAX_I24: f64 = 8_388_607.0;
                const MIN_I24: f64 = -8_388_608.0;
                let scaled = (f64::from(clamped) * MAX_I24)
                    .round()
                    .clamp(MIN_I24, MAX_I24) as i32;
                let bytes = scaled.to_le_bytes();
                out[offset..offset + 3].copy_from_slice(&bytes[0..3]);
            }
            PipeWireSampleFormat::S16Le => {
                let scaled = (f64::from(clamped) * f64::from(i16::MAX))
                    .round()
                    .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16;
                out[offset..offset + 2].copy_from_slice(&scaled.to_le_bytes());
            }
        }
    }
    count * bps
}

/// Decode PipeWire interleaved PCM bytes into normalized `f32` samples.
///
/// Returns the number of `f32` samples written to `out`.
pub fn decode_pw_bytes_to_f32(
    bytes: &[u8],
    format: PipeWireSampleFormat,
    out: &mut [f32],
) -> usize {
    let bps = format.bytes_per_sample();
    let count = (bytes.len() / bps).min(out.len());
    for (i, slot) in out.iter_mut().take(count).enumerate() {
        let offset = i * bps;
        *slot = match format {
            PipeWireSampleFormat::F32Le => {
                let raw = f32::from_le_bytes([
                    bytes[offset],
                    bytes[offset + 1],
                    bytes[offset + 2],
                    bytes[offset + 3],
                ]);
                if raw.is_finite() { raw } else { 0.0 }
            }
            PipeWireSampleFormat::S32Le => {
                let raw = i32::from_le_bytes([
                    bytes[offset],
                    bytes[offset + 1],
                    bytes[offset + 2],
                    bytes[offset + 3],
                ]);
                (f64::from(raw) / f64::from(i32::MAX)).clamp(-1.0, 1.0) as f32
            }
            PipeWireSampleFormat::S24Le => {
                let sign_ext = if bytes[offset + 2] & 0x80 != 0 {
                    0xFF
                } else {
                    0x00
                };
                let raw = i32::from_le_bytes([
                    bytes[offset],
                    bytes[offset + 1],
                    bytes[offset + 2],
                    sign_ext,
                ]);
                (f64::from(raw) / 8_388_607.0).clamp(-1.0, 1.0) as f32
            }
            PipeWireSampleFormat::S16Le => {
                let raw = i16::from_le_bytes([bytes[offset], bytes[offset + 1]]);
                (f64::from(raw) / f64::from(i16::MAX)).clamp(-1.0, 1.0) as f32
            }
        };
    }
    count
}

/// Policy when `PcmRingBuffer::write_frames` encounters insufficient free capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OverrunPolicy {
    /// Write as many frames as fit and drop the trailing excess frames.
    #[default]
    DropNewest,
    /// Reject the entire write (0 frames written) if the full block does not fit.
    RejectAll,
}

/// Runtime telemetry counters for `PcmRingBuffer`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RingBufferStats {
    pub frames_written: u64,
    pub frames_read: u64,
    pub underrun_events: u64,
    pub underrun_frames: u64,
    pub overrun_events: u64,
    pub overrun_frames: u64,
    pub high_water_frames: usize,
}

/// Lock-free, zero-`unsafe`, single-producer / single-consumer interleaved `f32` PCM ring buffer.
///
/// Designed for safe communication between DeckPad's render/decode thread and PipeWire's
/// real-time `process` audio callback without mutexes or heap allocations.
pub struct PcmRingBuffer {
    storage: Box<[AtomicU32]>,
    capacity_frames: usize,
    channels: usize,
    /// Monotonic frame write cursor (wraps modulo `capacity_frames` on indexing).
    write_frame: AtomicUsize,
    /// Monotonic frame read cursor (wraps modulo `capacity_frames` on indexing).
    read_frame: AtomicUsize,
    overrun_policy: OverrunPolicy,
    frames_written: AtomicU64,
    frames_read: AtomicU64,
    underrun_events: AtomicU64,
    underrun_frames: AtomicU64,
    overrun_events: AtomicU64,
    overrun_frames: AtomicU64,
    high_water_frames: AtomicUsize,
}

impl PcmRingBuffer {
    /// Create a new ring buffer holding up to `capacity_frames` interleaved frames.
    pub fn new(capacity_frames: usize, channels: u16, overrun_policy: OverrunPolicy) -> Self {
        let capacity_frames = capacity_frames.max(1);
        let channels = usize::from(channels.max(1));
        let total_samples = capacity_frames.saturating_mul(channels);
        let storage = (0..total_samples)
            .map(|_| AtomicU32::new(0))
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self {
            storage,
            capacity_frames,
            channels,
            write_frame: AtomicUsize::new(0),
            read_frame: AtomicUsize::new(0),
            overrun_policy,
            frames_written: AtomicU64::new(0),
            frames_read: AtomicU64::new(0),
            underrun_events: AtomicU64::new(0),
            underrun_frames: AtomicU64::new(0),
            overrun_events: AtomicU64::new(0),
            overrun_frames: AtomicU64::new(0),
            high_water_frames: AtomicUsize::new(0),
        }
    }

    pub fn capacity_frames(&self) -> usize {
        self.capacity_frames
    }

    pub fn channels(&self) -> u16 {
        self.channels as u16
    }

    pub fn overrun_policy(&self) -> OverrunPolicy {
        self.overrun_policy
    }

    /// Number of complete interleaved frames currently buffered and ready to read.
    pub fn available_frames(&self) -> usize {
        let write = self.write_frame.load(Ordering::Acquire);
        let read = self.read_frame.load(Ordering::Acquire);
        write.wrapping_sub(read).min(self.capacity_frames)
    }

    /// Number of free frames currently available for writing.
    pub fn free_frames(&self) -> usize {
        self.capacity_frames.saturating_sub(self.available_frames())
    }

    /// Current occupancy ratio in `[0.0, 1.0]`.
    pub fn fill_ratio(&self) -> f32 {
        self.available_frames() as f32 / self.capacity_frames as f32
    }

    /// Push interleaved `f32` frames into the ring buffer.
    ///
    /// Returns the number of frames actually written. Any dropped frames are recorded
    /// in `overrun_events` / `overrun_frames`.
    pub fn write_frames(&self, interleaved: &[f32]) -> usize {
        let requested_frames = interleaved.len() / self.channels;
        if requested_frames == 0 {
            return 0;
        }
        let write = self.write_frame.load(Ordering::Relaxed);
        let read = self.read_frame.load(Ordering::Acquire);
        let used = write.wrapping_sub(read);
        let free = self.capacity_frames.saturating_sub(used);

        let to_write = if requested_frames <= free {
            requested_frames
        } else {
            let dropped = match self.overrun_policy {
                OverrunPolicy::DropNewest => requested_frames - free,
                OverrunPolicy::RejectAll => requested_frames,
            };
            self.overrun_events.fetch_add(1, Ordering::Relaxed);
            self.overrun_frames
                .fetch_add(dropped as u64, Ordering::Relaxed);
            match self.overrun_policy {
                OverrunPolicy::DropNewest => free,
                OverrunPolicy::RejectAll => return 0,
            }
        };

        for frame_offset in 0..to_write {
            let ring_frame = write.wrapping_add(frame_offset) % self.capacity_frames;
            let dst_base = ring_frame * self.channels;
            let src_base = frame_offset * self.channels;
            for ch in 0..self.channels {
                self.storage[dst_base + ch]
                    .store(interleaved[src_base + ch].to_bits(), Ordering::Relaxed);
            }
        }

        let new_write = write.wrapping_add(to_write);
        self.write_frame.store(new_write, Ordering::Release);
        self.frames_written
            .fetch_add(to_write as u64, Ordering::Relaxed);
        let new_used = used.saturating_add(to_write).min(self.capacity_frames);
        self.high_water_frames.fetch_max(new_used, Ordering::Relaxed);
        to_write
    }

    /// Pop interleaved `f32` frames into `out`, zero-filling any shortfall (underrun) with silence.
    ///
    /// Returns the number of real buffered frames read (which is `< out.len() / channels` on underrun).
    pub fn read_frames_or_silence(&self, out: &mut [f32]) -> usize {
        let requested_frames = out.len() / self.channels;
        if requested_frames == 0 {
            return 0;
        }
        let read = self.read_frame.load(Ordering::Relaxed);
        let write = self.write_frame.load(Ordering::Acquire);
        let available = write.wrapping_sub(read).min(self.capacity_frames);
        let to_read = requested_frames.min(available);

        for frame_offset in 0..to_read {
            let ring_frame = read.wrapping_add(frame_offset) % self.capacity_frames;
            let src_base = ring_frame * self.channels;
            let dst_base = frame_offset * self.channels;
            for ch in 0..self.channels {
                let bits = self.storage[src_base + ch].load(Ordering::Relaxed);
                out[dst_base + ch] = f32::from_bits(bits);
            }
        }

        if to_read < requested_frames {
            let silence_start = to_read * self.channels;
            let silence_end = requested_frames * self.channels;
            out[silence_start..silence_end].fill(0.0);
            let missing = requested_frames - to_read;
            self.underrun_events.fetch_add(1, Ordering::Relaxed);
            self.underrun_frames
                .fetch_add(missing as u64, Ordering::Relaxed);
        }

        if to_read > 0 {
            self.read_frame
                .store(read.wrapping_add(to_read), Ordering::Release);
            self.frames_read
                .fetch_add(to_read as u64, Ordering::Relaxed);
        }

        to_read
    }

    /// Discard all currently buffered frames (intended for lifecycle transitions / stop).
    pub fn clear(&self) {
        let write = self.write_frame.load(Ordering::Acquire);
        self.read_frame.store(write, Ordering::Release);
    }

    /// Snapshot of ring-buffer telemetry counters.
    pub fn stats(&self) -> RingBufferStats {
        RingBufferStats {
            frames_written: self.frames_written.load(Ordering::Relaxed),
            frames_read: self.frames_read.load(Ordering::Relaxed),
            underrun_events: self.underrun_events.load(Ordering::Relaxed),
            underrun_frames: self.underrun_frames.load(Ordering::Relaxed),
            overrun_events: self.overrun_events.load(Ordering::Relaxed),
            overrun_frames: self.overrun_frames.load(Ordering::Relaxed),
            high_water_frames: self.high_water_frames.load(Ordering::Relaxed),
        }
    }
}

/// Direction of a PipeWire port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PortDirection {
    Input,
    Output,
}

/// Discovered PipeWire graph node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphNode {
    pub id: u32,
    pub name: String,
    pub description: String,
    pub media_class: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub is_default: bool,
}

impl GraphNode {
    /// Classify this PipeWire node into DeckPad's `DeviceKind`, if it is an audio device node.
    pub fn device_kind(&self) -> Option<DeviceKind> {
        match self.media_class.as_str() {
            "Audio/Source/Virtual" => Some(DeviceKind::VirtualMic),
            "Audio/Source" => Some(DeviceKind::Input),
            "Audio/Sink" | "Audio/Duplex" => Some(DeviceKind::Output),
            _ => None,
        }
    }

    /// Whether this node is a DeckPad-owned virtual or stream node.
    pub fn is_deckpad_internal(&self) -> bool {
        self.name == DECKPAD_VIRTUAL_MIC_NODE_NAME
            || self.name == DECKPAD_INJECT_STREAM_NAME
            || self.name == DECKPAD_CAPTURE_STREAM_NAME
            || self.media_class == DECKPAD_VIRTUAL_MIC_MEDIA_CLASS
    }
}

/// Discovered PipeWire graph port belonging to a node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphPort {
    pub id: u32,
    pub node_id: u32,
    pub name: String,
    pub direction: PortDirection,
    pub channel_index: u16,
    pub channel_position: ChannelPosition,
}

/// Existing active link in the PipeWire graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphLink {
    pub id: u32,
    pub output_node_id: u32,
    pub output_port_id: u32,
    pub input_node_id: u32,
    pub input_port_id: u32,
}

/// Desired port-to-port link to be materialized via `link-factory`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DesiredLink {
    pub output_node_id: u32,
    pub output_port_id: u32,
    pub input_node_id: u32,
    pub input_port_id: u32,
}

impl From<&GraphLink> for DesiredLink {
    fn from(link: &GraphLink) -> Self {
        Self {
            output_node_id: link.output_node_id,
            output_port_id: link.output_port_id,
            input_node_id: link.input_node_id,
            input_port_id: link.input_port_id,
        }
    }
}

/// Minimal diff between currently managed links and desired links.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkPlan {
    pub to_create: Vec<DesiredLink>,
    pub to_destroy: Vec<u32>,
    pub unchanged: Vec<u32>,
}

impl LinkPlan {
    pub fn is_empty(&self) -> bool {
        self.to_create.is_empty() && self.to_destroy.is_empty()
    }
}

/// In-memory model of the PipeWire registry graph (nodes, ports, links).
#[derive(Debug, Clone, Default)]
pub struct PipeWireGraph {
    nodes: HashMap<u32, GraphNode>,
    ports: HashMap<u32, GraphPort>,
    links: HashMap<u32, GraphLink>,
}

impl PipeWireGraph {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn upsert_node(&mut self, node: GraphNode) {
        self.nodes.insert(node.id, node);
    }

    pub fn upsert_port(&mut self, port: GraphPort) {
        self.ports.insert(port.id, port);
    }

    pub fn upsert_link(&mut self, link: GraphLink) {
        self.links.insert(link.id, link);
    }

    /// Remove a global ID (node, port, or link), cascading dependent ports and links.
    pub fn remove_global(&mut self, id: u32) {
        if self.nodes.remove(&id).is_some() {
            let removed_ports: HashSet<u32> = self
                .ports
                .iter()
                .filter_map(|(&port_id, port)| (port.node_id == id).then_some(port_id))
                .collect();
            self.ports.retain(|port_id, _| !removed_ports.contains(port_id));
            self.links.retain(|_, link| {
                link.output_node_id != id
                    && link.input_node_id != id
                    && !removed_ports.contains(&link.output_port_id)
                    && !removed_ports.contains(&link.input_port_id)
            });
            return;
        }
        if self.ports.remove(&id).is_some() {
            self.links
                .retain(|_, link| link.output_port_id != id && link.input_port_id != id);
            return;
        }
        self.links.remove(&id);
    }

    pub fn node(&self, id: u32) -> Option<&GraphNode> {
        self.nodes.get(&id)
    }

    pub fn link(&self, id: u32) -> Option<&GraphLink> {
        self.links.get(&id)
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn port_count(&self) -> usize {
        self.ports.len()
    }

    pub fn link_count(&self) -> usize {
        self.links.len()
    }

    pub fn find_node_by_name(&self, name: &str) -> Option<&GraphNode> {
        self.nodes.values().find(|n| n.name == name)
    }

    /// Return all ports belonging to `node_id` in the given `direction`, ordered by `channel_index`.
    pub fn ports_for_node(&self, node_id: u32, direction: PortDirection) -> Vec<&GraphPort> {
        let mut ports: Vec<&GraphPort> = self
            .ports
            .values()
            .filter(|p| p.node_id == node_id && p.direction == direction)
            .collect();
        ports.sort_by_key(|p| (p.channel_index, p.id));
        ports
    }

    /// Enumerate audio devices currently present in the PipeWire graph.
    pub fn to_audio_devices(&self) -> Vec<AudioDeviceInfo> {
        let mut devices: Vec<AudioDeviceInfo> = self
            .nodes
            .values()
            .filter_map(|node| {
                let kind = node.device_kind()?;
                let display_name = if node.description.trim().is_empty() {
                    node.name.clone()
                } else {
                    node.description.clone()
                };
                Some(AudioDeviceInfo {
                    id: format!("pipewire:{}", node.name),
                    name: display_name,
                    kind,
                    sample_rate: node.sample_rate.max(1),
                    channels: node.channels.max(1),
                })
            })
            .collect();
        devices.sort_by(|a, b| a.id.cmp(&b.id));
        devices
    }

    /// Select a physical microphone source node, avoiding DeckPad's own nodes to prevent feedback.
    pub fn find_physical_mic(
        &self,
        preferred: Option<&str>,
        exclude_node_ids: &[u32],
    ) -> Option<&GraphNode> {
        let mut candidates: Vec<&GraphNode> = self
            .nodes
            .values()
            .filter(|node| {
                node.media_class == "Audio/Source"
                    && !node.is_deckpad_internal()
                    && !exclude_node_ids.contains(&node.id)
            })
            .collect();
        candidates.sort_by_key(|n| n.id);

        if let Some(pref) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
            let pref_stripped = pref.strip_prefix("pipewire:").unwrap_or(pref);
            let pref_lower = pref_stripped.to_ascii_lowercase();
            if let Some(exact) = candidates.iter().find(|n| {
                n.name == pref_stripped
                    || n.description == pref_stripped
                    || n.name == pref
                    || n.description == pref
            }) {
                return Some(*exact);
            }
            if let Some(ci) = candidates.iter().find(|n| {
                n.name.to_ascii_lowercase() == pref_lower
                    || n.description.to_ascii_lowercase() == pref_lower
            }) {
                return Some(*ci);
            }
            return None;
        }

        candidates
            .iter()
            .find(|n| n.is_default)
            .copied()
            .or_else(|| candidates.first().copied())
    }

    /// Plan channel-matched port links from `output_node_id` to `input_node_id`.
    ///
    /// Rejects self-links to prevent acoustic feedback loops. Handles exact channel-position
    /// matches (`FL -> FL`, `FR -> FR`), mono-to-stereo upmix (`MONO -> FL` + `MONO -> FR`),
    /// stereo-to-mono downmix (`FL -> MONO`), and positional fallback.
    pub fn plan_links_between(
        &self,
        output_node_id: u32,
        input_node_id: u32,
    ) -> Result<Vec<DesiredLink>, AudioError> {
        if output_node_id == input_node_id {
            return Err(AudioError::Backend(format!(
                "refusing to create feedback self-link on PipeWire node {output_node_id}"
            )));
        }
        if !self.nodes.contains_key(&output_node_id) {
            return Err(AudioError::DeviceNotFound(format!(
                "PipeWire output node {output_node_id} not found"
            )));
        }
        if !self.nodes.contains_key(&input_node_id) {
            return Err(AudioError::DeviceNotFound(format!(
                "PipeWire input node {input_node_id} not found"
            )));
        }

        let out_ports = self.ports_for_node(output_node_id, PortDirection::Output);
        let in_ports = self.ports_for_node(input_node_id, PortDirection::Input);
        if out_ports.is_empty() || in_ports.is_empty() {
            return Ok(Vec::new());
        }

        // Case 1: Mono source -> multi-channel destination (upmix mono to FL/FR or all inputs).
        if out_ports.len() == 1 && in_ports.len() > 1 {
            let src = out_ports[0];
            return Ok(in_ports
                .iter()
                .map(|dst| DesiredLink {
                    output_node_id,
                    output_port_id: src.id,
                    input_node_id,
                    input_port_id: dst.id,
                })
                .collect());
        }

        // Case 2: Multi-channel source -> mono destination (prefer FL, else channel 0).
        if out_ports.len() > 1 && in_ports.len() == 1 {
            let src = out_ports
                .iter()
                .find(|p| p.channel_position == ChannelPosition::Fl)
                .copied()
                .unwrap_or(out_ports[0]);
            return Ok(vec![DesiredLink {
                output_node_id,
                output_port_id: src.id,
                input_node_id,
                input_port_id: in_ports[0].id,
            }]);
        }

        // Case 3: Match by exact ChannelPosition first, then pair remaining ports by index.
        let mut links = Vec::new();
        let mut used_out = HashSet::new();
        let mut used_in = HashSet::new();

        for src in &out_ports {
            if let Some(dst) = in_ports
                .iter()
                .find(|dst| !used_in.contains(&dst.id) && dst.channel_position == src.channel_position)
            {
                used_out.insert(src.id);
                used_in.insert(dst.id);
                links.push(DesiredLink {
                    output_node_id,
                    output_port_id: src.id,
                    input_node_id,
                    input_port_id: dst.id,
                });
            }
        }

        let remaining_out: Vec<&GraphPort> = out_ports
            .into_iter()
            .filter(|p| !used_out.contains(&p.id))
            .collect();
        let remaining_in: Vec<&GraphPort> = in_ports
            .into_iter()
            .filter(|p| !used_in.contains(&p.id))
            .collect();

        for (src, dst) in remaining_out.into_iter().zip(remaining_in) {
            links.push(DesiredLink {
                output_node_id,
                output_port_id: src.id,
                input_node_id,
                input_port_id: dst.id,
            });
        }

        Ok(links)
    }

    /// Compute the minimal diff between `managed_link_ids` currently active in the graph
    /// and the new set of `desired` links.
    pub fn diff_links(&self, managed_link_ids: &[u32], desired: &[DesiredLink]) -> LinkPlan {
        let desired_set: HashSet<&DesiredLink> = desired.iter().collect();
        let mut already_present = HashSet::new();
        let mut to_destroy = Vec::new();
        let mut unchanged = Vec::new();

        for &link_id in managed_link_ids {
            if let Some(existing) = self.links.get(&link_id) {
                let key = DesiredLink::from(existing);
                if desired_set.contains(&key) {
                    unchanged.push(link_id);
                    already_present.insert(key);
                } else {
                    to_destroy.push(link_id);
                }
            }
        }

        let to_create = desired
            .iter()
            .filter(|d| !already_present.contains(*d))
            .cloned()
            .collect();

        LinkPlan {
            to_create,
            to_destroy,
            unchanged,
        }
    }
}

/// High-level PipeWire session lifecycle state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionState {
    Stopped,
    Connecting,
    NodeCreating,
    Running,
    Stopping,
    Error(String),
}

/// PipeWire stream connection state (mirrors `pw_stream_state`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamState {
    Unconnected,
    Connecting,
    Paused,
    Streaming,
    Error(String),
}

/// Ordered teardown checklist returned when stopping a PipeWire session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TeardownPlan {
    pub destroy_link_ids: Vec<u32>,
    pub disconnect_inject_stream: bool,
    pub disconnect_capture_stream: bool,
    pub destroy_virtual_node_id: Option<u32>,
    pub disconnect_core: bool,
}

impl TeardownPlan {
    pub fn has_work(&self) -> bool {
        !self.destroy_link_ids.is_empty()
            || self.disconnect_inject_stream
            || self.disconnect_capture_stream
            || self.destroy_virtual_node_id.is_some()
            || self.disconnect_core
    }
}

/// Complete cross-platform PipeWire session state machine and routing coordinator.
#[derive(Debug, Clone)]
pub struct PipeWireSession {
    config: PipeWireNodeConfig,
    state: SessionState,
    inject_stream_state: StreamState,
    capture_stream_state: StreamState,
    negotiated_format: AudioFormatSpec,
    virtual_node_id: Option<u32>,
    inject_node_id: Option<u32>,
    capture_node_id: Option<u32>,
    selected_physical_mic: Option<String>,
    managed_link_ids: Vec<u32>,
    graph: PipeWireGraph,
}

impl PipeWireSession {
    pub fn new(config: PipeWireNodeConfig) -> Self {
        let normalized = config.normalized();
        let negotiated_format = normalized.desired_format();
        Self {
            config: normalized,
            state: SessionState::Stopped,
            inject_stream_state: StreamState::Unconnected,
            capture_stream_state: StreamState::Unconnected,
            negotiated_format,
            virtual_node_id: None,
            inject_node_id: None,
            capture_node_id: None,
            selected_physical_mic: None,
            managed_link_ids: Vec::new(),
            graph: PipeWireGraph::new(),
        }
    }

    pub fn config(&self) -> &PipeWireNodeConfig {
        &self.config
    }

    pub fn state(&self) -> &SessionState {
        &self.state
    }

    pub fn is_running(&self) -> bool {
        self.state == SessionState::Running
    }

    pub fn inject_stream_state(&self) -> &StreamState {
        &self.inject_stream_state
    }

    pub fn capture_stream_state(&self) -> &StreamState {
        &self.capture_stream_state
    }

    pub fn negotiated_format(&self) -> AudioFormatSpec {
        self.negotiated_format
    }

    pub fn virtual_node_id(&self) -> Option<u32> {
        self.virtual_node_id
    }

    pub fn inject_node_id(&self) -> Option<u32> {
        self.inject_node_id
    }

    pub fn capture_node_id(&self) -> Option<u32> {
        self.capture_node_id
    }

    pub fn selected_physical_mic(&self) -> Option<&str> {
        self.selected_physical_mic.as_deref()
    }

    pub fn set_selected_physical_mic(&mut self, name: Option<String>) {
        self.selected_physical_mic = name.and_then(|s| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        });
    }

    pub fn managed_link_ids(&self) -> &[u32] {
        &self.managed_link_ids
    }

    pub fn graph(&self) -> &PipeWireGraph {
        &self.graph
    }

    pub fn graph_mut(&mut self) -> &mut PipeWireGraph {
        &mut self.graph
    }

    /// Begin connecting to the PipeWire daemon.
    pub fn begin_start(&mut self) -> Result<(), AudioError> {
        match &self.state {
            SessionState::Stopped | SessionState::Error(_) => {
                self.state = SessionState::Connecting;
                Ok(())
            }
            other => Err(AudioError::Backend(format!(
                "cannot start PipeWire session from state {other:?}"
            ))),
        }
    }

    /// Record that the PipeWire core connection succeeded and virtual node creation has started.
    pub fn on_connected(&mut self) -> Result<(), AudioError> {
        if self.state != SessionState::Connecting {
            return Err(AudioError::Backend(format!(
                "expected Connecting state on_connected, got {:?}",
                self.state
            )));
        }
        self.state = SessionState::NodeCreating;
        Ok(())
    }

    /// Record that the virtual microphone node was created and registered in the graph.
    pub fn on_virtual_node_ready(&mut self, node_id: u32) -> Result<(), AudioError> {
        if self.state != SessionState::NodeCreating {
            return Err(AudioError::Backend(format!(
                "expected NodeCreating state on_virtual_node_ready, got {:?}",
                self.state
            )));
        }
        self.virtual_node_id = Some(node_id);
        self.state = SessionState::Running;
        Ok(())
    }

    pub fn set_inject_node_id(&mut self, node_id: Option<u32>) {
        self.inject_node_id = node_id;
    }

    pub fn set_capture_node_id(&mut self, node_id: Option<u32>) {
        self.capture_node_id = node_id;
    }

    pub fn on_inject_stream_state(&mut self, state: StreamState) {
        self.inject_stream_state = state;
    }

    pub fn on_capture_stream_state(&mut self, state: StreamState) {
        self.capture_stream_state = state;
    }

    /// Negotiate and store the active stream format against peer capabilities.
    pub fn negotiate_stream_format(
        &mut self,
        caps: &FormatCapabilities,
    ) -> Result<AudioFormatSpec, AudioError> {
        let negotiated = negotiate_format(&self.config.desired_format(), caps)?;
        self.negotiated_format = negotiated;
        Ok(negotiated)
    }

    /// Transition the session into an error state.
    pub fn on_error(&mut self, message: impl Into<String>) {
        self.state = SessionState::Error(message.into());
    }

    /// Record newly created/destroyed managed link IDs after applying a `LinkPlan`.
    pub fn record_managed_links(&mut self, active_ids: Vec<u32>) {
        self.managed_link_ids = active_ids;
    }

    /// Plan all managed PipeWire links for the current graph state:
    /// 1. `deckpad_mic_inject` -> `deckpad_mic` (virtual microphone injection path)
    /// 2. `<selected physical mic>` -> `deckpad_mic_capture` (when capture stream & mic exist)
    pub fn plan_routing(&self) -> Result<LinkPlan, AudioError> {
        let mut desired = Vec::new();
        let mut excluded = Vec::new();
        if let Some(v_id) = self.virtual_node_id {
            excluded.push(v_id);
        }
        if let Some(i_id) = self.inject_node_id {
            excluded.push(i_id);
        }
        if let Some(c_id) = self.capture_node_id {
            excluded.push(c_id);
        }

        if let (Some(inject_id), Some(virtual_id)) = (self.inject_node_id, self.virtual_node_id) {
            desired.extend(self.graph.plan_links_between(inject_id, virtual_id)?);
        }

        if let Some(capture_id) = self.capture_node_id
            && let Some(physical_mic) = self
                .graph
                .find_physical_mic(self.selected_physical_mic.as_deref(), &excluded)
        {
            desired.extend(self.graph.plan_links_between(physical_mic.id, capture_id)?);
        }

        Ok(self.graph.diff_links(&self.managed_link_ids, &desired))
    }

    /// Begin clean teardown and return the ordered `TeardownPlan`.
    ///
    /// Calling `begin_stop()` on an already `Stopped` session is idempotent and returns
    /// an empty plan.
    pub fn begin_stop(&mut self) -> TeardownPlan {
        if self.state == SessionState::Stopped {
            return TeardownPlan::default();
        }
        let disconnect_core = !matches!(self.state, SessionState::Stopped);
        self.state = SessionState::Stopping;
        TeardownPlan {
            destroy_link_ids: self.managed_link_ids.clone(),
            disconnect_inject_stream: self.inject_stream_state != StreamState::Unconnected,
            disconnect_capture_stream: self.capture_stream_state != StreamState::Unconnected,
            destroy_virtual_node_id: self.virtual_node_id,
            disconnect_core,
        }
    }

    /// Complete teardown and reset all transient handles back to `Stopped`.
    pub fn finish_stop(&mut self) {
        if let Some(node_id) = self.virtual_node_id.take() {
            self.graph.remove_global(node_id);
        }
        for link_id in self.managed_link_ids.drain(..) {
            self.graph.remove_global(link_id);
        }
        self.inject_node_id = None;
        self.capture_node_id = None;
        self.inject_stream_state = StreamState::Unconnected;
        self.capture_stream_state = StreamState::Unconnected;
        self.state = SessionState::Stopped;
    }
}

/// Cross-platform audio bridge connecting `PlaybackEngine` to PipeWire PCM ring buffers.
///
/// The render/pump side pulls physical mic samples from `capture_ring`, runs
/// `PlaybackEngine::render_block`, and pushes mixed mic output into `inject_ring`.
/// PipeWire's real-time callbacks read/write bytes through `fill_pipewire_output_buffer`
/// and `ingest_pipewire_capture_buffer` without locking `PlaybackEngine`.
pub struct VirtualMicBridge {
    format: AudioFormatSpec,
    capture_ring: Arc<PcmRingBuffer>,
    inject_ring: Arc<PcmRingBuffer>,
    engine: Mutex<Option<Arc<Mutex<PlaybackEngine>>>>,
}

impl VirtualMicBridge {
    pub fn new(format: AudioFormatSpec, ring_buffer_frames: usize) -> Self {
        let channels = format.channels.max(1);
        let capacity = ring_buffer_frames.max(format.quantum_frames as usize * 2);
        Self {
            format,
            capture_ring: Arc::new(PcmRingBuffer::new(
                capacity,
                channels,
                OverrunPolicy::DropNewest,
            )),
            inject_ring: Arc::new(PcmRingBuffer::new(
                capacity,
                channels,
                OverrunPolicy::DropNewest,
            )),
            engine: Mutex::new(None),
        }
    }

    pub fn format(&self) -> AudioFormatSpec {
        self.format
    }

    pub fn capture_ring(&self) -> Arc<PcmRingBuffer> {
        Arc::clone(&self.capture_ring)
    }

    pub fn inject_ring(&self) -> Arc<PcmRingBuffer> {
        Arc::clone(&self.inject_ring)
    }

    pub fn attach_engine(&self, engine: Arc<Mutex<PlaybackEngine>>) {
        if let Ok(mut slot) = self.engine.lock() {
            *slot = Some(engine);
        }
    }

    pub fn detach_engine(&self) {
        if let Ok(mut slot) = self.engine.lock() {
            *slot = None;
        }
    }

    /// Clear both PCM ring buffers (e.g., on stop or format change).
    pub fn clear_buffers(&self) {
        self.capture_ring.clear();
        self.inject_ring.clear();
    }

    /// Render `frames` from the attached `PlaybackEngine` (or pass through captured mic
    /// when no engine is attached) and push the mixed mic output into `inject_ring`.
    ///
    /// Returns the number of frames pushed into `inject_ring`.
    pub fn pump_engine_block(&self, frames: usize) -> Result<usize, AudioError> {
        if frames == 0 {
            return Ok(0);
        }
        let channels = usize::from(self.format.channels.max(1));
        let samples = frames * channels;
        let mut mic_in = vec![0.0_f32; samples];
        self.capture_ring.read_frames_or_silence(&mut mic_in);

        let engine_opt = self
            .engine
            .lock()
            .map_err(|_| AudioError::Backend("virtual mic bridge lock poisoned".into()))?
            .clone();

        let Some(engine_arc) = engine_opt else {
            return Ok(self.inject_ring.write_frames(&mic_in));
        };

        let mut mic_out = vec![0.0_f32; samples];
        let mut speaker_out = vec![0.0_f32; samples];
        let rendered = {
            let mut engine = engine_arc
                .lock()
                .map_err(|_| AudioError::Backend("playback engine lock poisoned".into()))?;
            engine.render_block(&mic_in, &mut mic_out, &mut speaker_out)
        };
        let rendered_samples = rendered * channels;
        Ok(self
            .inject_ring
            .write_frames(&mic_out[..rendered_samples]))
    }

    /// Fill a PipeWire output stream buffer (`out_bytes`) from `inject_ring` in the
    /// negotiated `PipeWireSampleFormat`, zero-filling any underrun frames with silence.
    ///
    /// Returns the number of bytes written.
    pub fn fill_pipewire_output_buffer(&self, out_bytes: &mut [u8]) -> usize {
        let stride = self.format.frame_stride_bytes();
        if stride == 0 {
            return 0;
        }
        let frames = out_bytes.len() / stride;
        if frames == 0 {
            return 0;
        }
        let channels = usize::from(self.format.channels.max(1));
        let mut scratch = vec![0.0_f32; frames * channels];
        self.inject_ring.read_frames_or_silence(&mut scratch);
        encode_f32_to_pw_bytes(&scratch, self.format.format, out_bytes)
    }

    /// Decode an incoming PipeWire capture buffer (`in_bytes`) from the physical mic
    /// and push the frames into `capture_ring`.
    ///
    /// Returns the number of frames pushed.
    pub fn ingest_pipewire_capture_buffer(&self, in_bytes: &[u8]) -> usize {
        let stride = self.format.frame_stride_bytes();
        if stride == 0 {
            return 0;
        }
        let frames = in_bytes.len() / stride;
        if frames == 0 {
            return 0;
        }
        let channels = usize::from(self.format.channels.max(1));
        let mut scratch = vec![0.0_f32; frames * channels];
        let decoded = decode_pw_bytes_to_f32(in_bytes, self.format.format, &mut scratch);
        let decoded_frames = decoded / channels;
        self.capture_ring
            .write_frames(&scratch[..decoded_frames * channels])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::{PlaybackConfig, PlaybackMode, RoutingTarget, SoundClip};

    fn make_node(
        id: u32,
        name: &str,
        desc: &str,
        media_class: &str,
        is_default: bool,
    ) -> GraphNode {
        GraphNode {
            id,
            name: name.into(),
            description: desc.into(),
            media_class: media_class.into(),
            sample_rate: 48_000,
            channels: 2,
            is_default,
        }
    }

    fn make_port(
        id: u32,
        node_id: u32,
        name: &str,
        direction: PortDirection,
        channel_index: u16,
        channel_position: ChannelPosition,
    ) -> GraphPort {
        GraphPort {
            id,
            node_id,
            name: name.into(),
            direction,
            channel_index,
            channel_position,
        }
    }

    #[test]
    fn virtual_mic_node_properties_match_pipewire_spec() {
        let cfg = PipeWireNodeConfig::default();
        let props = PipeWireNodeProperties::for_virtual_mic_node(&cfg);

        assert_eq!(props.get("factory.name"), Some("support.null-audio-sink"));
        assert_eq!(props.get("media.type"), Some("Audio"));
        assert_eq!(props.get("media.category"), Some("Source"));
        assert_eq!(props.get("media.class"), Some("Audio/Source/Virtual"));
        assert_eq!(props.get("media.role"), Some("Communication"));
        assert_eq!(props.get("node.name"), Some("deckpad_mic"));
        assert_eq!(props.get("node.description"), Some("DeckPad Mic"));
        assert_eq!(props.get("node.nick"), Some("DeckPad Mic"));
        assert_eq!(props.get("node.virtual"), Some("true"));
        assert_eq!(props.get("audio.rate"), Some("48000"));
        assert_eq!(props.get("audio.channels"), Some("2"));
        assert_eq!(props.get("audio.position"), Some("FL,FR"));
        assert_eq!(props.get("node.latency"), Some("256/48000"));
        assert_eq!(props.get("object.linger"), Some("false"));
    }

    #[test]
    fn mono_config_and_stream_properties_are_well_formed() {
        let cfg = PipeWireNodeConfig::mono(44_100);
        let node_props = PipeWireNodeProperties::for_virtual_mic_node(&cfg);
        assert_eq!(node_props.get("audio.channels"), Some("1"));
        assert_eq!(node_props.get("audio.position"), Some("MONO"));
        assert_eq!(node_props.get("audio.rate"), Some("44100"));

        let inject_props = PipeWireNodeProperties::for_inject_stream(&cfg);
        assert_eq!(inject_props.get("media.category"), Some("Playback"));
        assert_eq!(inject_props.get("node.name"), Some("deckpad_mic_inject"));
        assert_eq!(inject_props.get("target.object"), Some("deckpad_mic"));

        let capture_props =
            PipeWireNodeProperties::for_capture_stream(&cfg, Some("alsa_input.usb-mic"));
        assert_eq!(capture_props.get("media.category"), Some("Capture"));
        assert_eq!(capture_props.get("node.name"), Some("deckpad_mic_capture"));
        assert_eq!(capture_props.get("target.object"), Some("alsa_input.usb-mic"));
    }

    #[test]
    fn format_negotiation_prefers_exact_match_and_falls_back_cleanly() {
        let desired = AudioFormatSpec::default();
        let caps = FormatCapabilities::default();
        let negotiated = negotiate_format(&desired, &caps).unwrap();
        assert_eq!(negotiated, desired);

        // Peer only supports S16LE & S24LE at 44100 Hz mono, quantum 512..=1024
        let constrained = FormatCapabilities {
            formats: vec![PipeWireSampleFormat::S16Le, PipeWireSampleFormat::S24Le],
            min_rate: 8_000,
            max_rate: 44_100,
            discrete_rates: vec![44_100, 16_000],
            min_channels: 1,
            max_channels: 1,
            min_quantum: 512,
            max_quantum: 1_024,
        };
        let negotiated = negotiate_format(&desired, &constrained).unwrap();
        assert_eq!(negotiated.format, PipeWireSampleFormat::S24Le);
        assert_eq!(negotiated.sample_rate, 44_100);
        assert_eq!(negotiated.channels, 1);
        assert_eq!(negotiated.quantum_frames, 512);

        // Empty format list is rejected
        let empty = FormatCapabilities {
            formats: Vec::new(),
            ..Default::default()
        };
        assert!(negotiate_format(&desired, &empty).is_err());
    }

    #[test]
    fn sample_format_encode_decode_round_trips() {
        let input = [-1.0_f32, -0.5, 0.0, 0.25, 0.75, 1.0];
        for (format, tol) in [
            (PipeWireSampleFormat::F32Le, 1e-6_f32),
            (PipeWireSampleFormat::S32Le, 1e-6_f32),
            (PipeWireSampleFormat::S24Le, 1e-5_f32),
            (PipeWireSampleFormat::S16Le, 1e-4_f32),
        ] {
            let mut bytes = vec![0u8; input.len() * format.bytes_per_sample()];
            let written = encode_f32_to_pw_bytes(&input, format, &mut bytes);
            assert_eq!(written, bytes.len());

            let mut decoded = vec![0.0_f32; input.len()];
            let count = decode_pw_bytes_to_f32(&bytes, format, &mut decoded);
            assert_eq!(count, input.len());

            for (expected, actual) in input.iter().zip(decoded.iter()) {
                assert!(
                    (expected - actual).abs() <= tol,
                    "format {format:?}: expected {expected}, got {actual}"
                );
            }
        }

        // Non-finite / out-of-range samples clamp safely
        let weird = [f32::NAN, f32::INFINITY, -2.5, 3.0];
        let mut bytes = vec![0u8; weird.len() * 2];
        encode_f32_to_pw_bytes(&weird, PipeWireSampleFormat::S16Le, &mut bytes);
        let mut decoded = vec![0.0_f32; weird.len()];
        decode_pw_bytes_to_f32(&bytes, PipeWireSampleFormat::S16Le, &mut decoded);
        assert_eq!(decoded[0], 0.0);
        assert_eq!(decoded[1], 0.0);
        assert!((decoded[2] + 1.0).abs() < 1e-3);
        assert!((decoded[3] - 1.0).abs() < 1e-3);
    }

    #[test]
    fn ring_buffer_handles_wraparound_underrun_and_overrun() {
        let ring = PcmRingBuffer::new(4, 2, OverrunPolicy::DropNewest);
        assert_eq!(ring.capacity_frames(), 4);
        assert_eq!(ring.available_frames(), 0);
        assert_eq!(ring.free_frames(), 4);

        // Write 3 stereo frames
        let written = ring.write_frames(&[0.1, -0.1, 0.2, -0.2, 0.3, -0.3]);
        assert_eq!(written, 3);
        assert_eq!(ring.available_frames(), 3);

        // Read 2 stereo frames
        let mut out = vec![0.0; 4];
        let read = ring.read_frames_or_silence(&mut out);
        assert_eq!(read, 2);
        assert_eq!(out, vec![0.1, -0.1, 0.2, -0.2]);
        assert_eq!(ring.available_frames(), 1);

        // Write 5 stereo frames -> only 3 fit (wrap-around + overrun of 2 frames)
        let written = ring.write_frames(&[
            0.4, -0.4, 0.5, -0.5, 0.6, -0.6, 0.7, -0.7, 0.8, -0.8,
        ]);
        assert_eq!(written, 3);
        assert_eq!(ring.available_frames(), 4);
        let stats = ring.stats();
        assert_eq!(stats.overrun_events, 1);
        assert_eq!(stats.overrun_frames, 2);
        assert_eq!(stats.high_water_frames, 4);

        // Request 6 stereo frames -> 4 real frames + 2 silence frames (underrun)
        let mut out = vec![9.0; 12];
        let read = ring.read_frames_or_silence(&mut out);
        assert_eq!(read, 4);
        assert_eq!(
            out,
            vec![0.3, -0.3, 0.4, -0.4, 0.5, -0.5, 0.6, -0.6, 0.0, 0.0, 0.0, 0.0]
        );
        let stats = ring.stats();
        assert_eq!(stats.underrun_events, 1);
        assert_eq!(stats.underrun_frames, 2);
        assert_eq!(stats.frames_written, 6);
        assert_eq!(stats.frames_read, 6);
    }

    #[test]
    fn ring_buffer_reject_all_overrun_policy() {
        let ring = PcmRingBuffer::new(2, 1, OverrunPolicy::RejectAll);
        assert_eq!(ring.write_frames(&[1.0, 2.0, 3.0]), 0);
        assert_eq!(ring.available_frames(), 0);
        let stats = ring.stats();
        assert_eq!(stats.overrun_events, 1);
        assert_eq!(stats.overrun_frames, 3);

        assert_eq!(ring.write_frames(&[0.25, 0.5]), 2);
        assert_eq!(ring.available_frames(), 2);
        ring.clear();
        assert_eq!(ring.available_frames(), 0);
    }

    #[test]
    fn ring_buffer_spsc_multithreaded_integrity() {
        let ring = Arc::new(PcmRingBuffer::new(128, 1, OverrunPolicy::DropNewest));
        let producer_ring = Arc::clone(&ring);
        let total_frames = 2_000usize;

        let producer = std::thread::spawn(move || {
            let mut next = 0usize;
            while next < total_frames {
                let batch_end = (next + 16).min(total_frames);
                let batch: Vec<f32> = (next..batch_end).map(|i| i as f32).collect();
                let wrote = producer_ring.write_frames(&batch);
                next += wrote;
                if wrote == 0 {
                    std::thread::yield_now();
                }
            }
        });

        let mut received = Vec::with_capacity(total_frames);
        let mut buf = [0.0_f32; 16];
        while received.len() < total_frames {
            let n = ring.read_frames_or_silence(&mut buf);
            received.extend_from_slice(&buf[..n]);
            if n == 0 {
                std::thread::yield_now();
            }
        }
        producer.join().unwrap();

        assert_eq!(received.len(), total_frames);
        for (i, &v) in received.iter().enumerate() {
            assert_eq!(v, i as f32);
        }
    }

    #[test]
    fn graph_device_enumeration_and_physical_mic_selection_avoids_virtual_mic() {
        let mut graph = PipeWireGraph::new();
        graph.upsert_node(make_node(
            10,
            DECKPAD_VIRTUAL_MIC_NODE_NAME,
            DECKPAD_VIRTUAL_MIC_DESCRIPTION,
            DECKPAD_VIRTUAL_MIC_MEDIA_CLASS,
            true,
        ));
        graph.upsert_node(make_node(
            20,
            "alsa_input.usb-mic",
            "USB Condenser Mic",
            "Audio/Source",
            true,
        ));
        graph.upsert_node(make_node(
            30,
            "alsa_output.headphones",
            "USB Headphones",
            "Audio/Sink",
            true,
        ));

        let devices = graph.to_audio_devices();
        assert_eq!(devices.len(), 3);
        assert!(devices.iter().any(|d| d.kind == DeviceKind::VirtualMic
            && d.name == "DeckPad Mic"
            && d.id == "pipewire:deckpad_mic"));
        assert!(devices.iter().any(|d| d.kind == DeviceKind::Input
            && d.name == "USB Condenser Mic"));
        assert!(devices.iter().any(|d| d.kind == DeviceKind::Output
            && d.name == "USB Headphones"));

        // Default physical mic skips deckpad_mic even though deckpad_mic has is_default = true
        let mic = graph.find_physical_mic(None, &[]).unwrap();
        assert_eq!(mic.id, 20);

        // Case-insensitive lookup by description
        let mic_by_desc = graph
            .find_physical_mic(Some("usb condenser mic"), &[])
            .unwrap();
        assert_eq!(mic_by_desc.id, 20);
    }

    #[test]
    fn link_planner_matches_channels_handles_mono_upmix_and_rejects_self_links() {
        let mut graph = PipeWireGraph::new();
        graph.upsert_node(make_node(1, "inject", "Inject", "Stream/Output/Audio", false));
        graph.upsert_node(make_node(
            2,
            DECKPAD_VIRTUAL_MIC_NODE_NAME,
            DECKPAD_VIRTUAL_MIC_DESCRIPTION,
            DECKPAD_VIRTUAL_MIC_MEDIA_CLASS,
            false,
        ));
        graph.upsert_node(make_node(3, "mono_mic", "Mono Mic", "Audio/Source", true));

        // Stereo inject outputs (FL, FR)
        graph.upsert_port(make_port(101, 1, "output_FL", PortDirection::Output, 0, ChannelPosition::Fl));
        graph.upsert_port(make_port(102, 1, "output_FR", PortDirection::Output, 1, ChannelPosition::Fr));

        // Stereo virtual mic inputs (reversed index order to verify position matching!)
        graph.upsert_port(make_port(201, 2, "input_FR", PortDirection::Input, 0, ChannelPosition::Fr));
        graph.upsert_port(make_port(202, 2, "input_FL", PortDirection::Input, 1, ChannelPosition::Fl));

        // Mono physical mic output
        graph.upsert_port(make_port(301, 3, "capture_MONO", PortDirection::Output, 0, ChannelPosition::Mono));

        let stereo_links = graph.plan_links_between(1, 2).unwrap();
        assert_eq!(
            stereo_links,
            vec![
                DesiredLink {
                    output_node_id: 1,
                    output_port_id: 101,
                    input_node_id: 2,
                    input_port_id: 202,
                },
                DesiredLink {
                    output_node_id: 1,
                    output_port_id: 102,
                    input_node_id: 2,
                    input_port_id: 201,
                },
            ]
        );

        // Mono -> Stereo upmix links MONO to both FL and FR
        let upmix_links = graph.plan_links_between(3, 2).unwrap();
        assert_eq!(upmix_links.len(), 2);
        assert!(upmix_links.iter().all(|l| l.output_port_id == 301));

        // Self-link is rejected to avoid feedback loop
        assert!(graph.plan_links_between(2, 2).is_err());

        // Diff links: one existing unchanged, one stale destroyed, one missing created
        graph.upsert_link(GraphLink {
            id: 900,
            output_node_id: 1,
            output_port_id: 101,
            input_node_id: 2,
            input_port_id: 202,
        });
        graph.upsert_link(GraphLink {
            id: 901,
            output_node_id: 3,
            output_port_id: 301,
            input_node_id: 2,
            input_port_id: 201,
        });
        let plan = graph.diff_links(&[900, 901], &stereo_links);
        assert_eq!(plan.unchanged, vec![900]);
        assert_eq!(plan.to_destroy, vec![901]);
        assert_eq!(plan.to_create.len(), 1);
        assert_eq!(plan.to_create[0].output_port_id, 102);

        // Removing a node cascades to ports and links
        graph.remove_global(2);
        assert_eq!(graph.node(2), None);
        assert_eq!(graph.ports_for_node(2, PortDirection::Input).len(), 0);
        assert_eq!(graph.link_count(), 0);
    }

    #[test]
    fn session_lifecycle_and_clean_teardown() {
        let mut session = PipeWireSession::new(PipeWireNodeConfig::default());
        assert_eq!(session.state(), &SessionState::Stopped);
        assert!(!session.begin_stop().has_work());

        session.begin_start().unwrap();
        assert_eq!(session.state(), &SessionState::Connecting);
        assert!(session.begin_start().is_err());

        session.on_connected().unwrap();
        assert_eq!(session.state(), &SessionState::NodeCreating);

        session.on_virtual_node_ready(42).unwrap();
        assert!(session.is_running());
        assert_eq!(session.virtual_node_id(), Some(42));

        session.set_inject_node_id(Some(43));
        session.on_inject_stream_state(StreamState::Streaming);
        session.record_managed_links(vec![100, 101]);

        let teardown = session.begin_stop();
        assert_eq!(session.state(), &SessionState::Stopping);
        assert!(teardown.has_work());
        assert_eq!(teardown.destroy_link_ids, vec![100, 101]);
        assert!(teardown.disconnect_inject_stream);
        assert!(!teardown.disconnect_capture_stream);
        assert_eq!(teardown.destroy_virtual_node_id, Some(42));
        assert!(teardown.disconnect_core);

        session.finish_stop();
        assert_eq!(session.state(), &SessionState::Stopped);
        assert_eq!(session.virtual_node_id(), None);
        assert!(session.managed_link_ids().is_empty());
        assert_eq!(session.inject_stream_state(), &StreamState::Unconnected);
    }

    #[test]
    fn virtual_mic_bridge_injects_playback_engine_and_handles_underrun() {
        let format = AudioFormatSpec {
            format: PipeWireSampleFormat::F32Le,
            sample_rate: 48_000,
            channels: 1,
            quantum_frames: 4,
        };
        let bridge = VirtualMicBridge::new(format, 32);

        let engine = Arc::new(Mutex::new(PlaybackEngine::new(PlaybackConfig::mono(48_000))));
        engine
            .lock()
            .unwrap()
            .play(
                SoundClip::mono(vec![0.25, 0.5, 0.75, 0.25], 48_000),
                PlaybackMode::StopPrevious,
                RoutingTarget::MicOnly,
                false,
            )
            .unwrap();
        bridge.attach_engine(Arc::clone(&engine));

        // Feed physical mic audio (0.1) via PipeWire capture buffer
        let mut mic_bytes = vec![0u8; 4 * 4];
        encode_f32_to_pw_bytes(&[0.1, 0.1, 0.1, 0.1], PipeWireSampleFormat::F32Le, &mut mic_bytes);
        assert_eq!(bridge.ingest_pipewire_capture_buffer(&mic_bytes), 4);

        // Pump engine -> mixes 0.1 mic + sound clip into inject ring
        assert_eq!(bridge.pump_engine_block(4).unwrap(), 4);

        // PipeWire output callback pulls 6 frames -> 4 mixed frames + 2 silence frames (underrun)
        let mut out_bytes = vec![0u8; 6 * 4];
        assert_eq!(bridge.fill_pipewire_output_buffer(&mut out_bytes), 24);
        let mut decoded = vec![0.0_f32; 6];
        decode_pw_bytes_to_f32(&out_bytes, PipeWireSampleFormat::F32Le, &mut decoded);
        assert!((decoded[0] - 0.35).abs() < 1e-5);
        assert!((decoded[1] - 0.60).abs() < 1e-5);
        assert!((decoded[2] - 0.85).abs() < 1e-5);
        assert!((decoded[3] - 0.35).abs() < 1e-5);
        assert_eq!(decoded[4], 0.0);
        assert_eq!(decoded[5], 0.0);
        assert_eq!(bridge.inject_ring().stats().underrun_events, 1);
        assert_eq!(bridge.inject_ring().stats().underrun_frames, 2);
    }

    #[test]
    fn session_routing_plans_inject_and_capture_links_and_handles_mic_hotswap() {
        let mut session = PipeWireSession::new(PipeWireNodeConfig::default());
        session.begin_start().unwrap();
        session.on_connected().unwrap();
        session.on_virtual_node_ready(10).unwrap();
        session.set_inject_node_id(Some(11));
        session.set_capture_node_id(Some(12));

        let g = session.graph_mut();
        g.upsert_node(make_node(
            10,
            DECKPAD_VIRTUAL_MIC_NODE_NAME,
            DECKPAD_VIRTUAL_MIC_DESCRIPTION,
            DECKPAD_VIRTUAL_MIC_MEDIA_CLASS,
            false,
        ));
        g.upsert_node(make_node(11, DECKPAD_INJECT_STREAM_NAME, "Inject", "Stream/Output/Audio", false));
        g.upsert_node(make_node(12, DECKPAD_CAPTURE_STREAM_NAME, "Capture", "Stream/Input/Audio", false));
        g.upsert_node(make_node(20, "alsa_input.mic_a", "Mic A", "Audio/Source", true));
        g.upsert_node(make_node(21, "alsa_input.mic_b", "Mic B", "Audio/Source", false));

        // Ports (mono for simplicity)
        g.upsert_port(make_port(100, 10, "input_MONO", PortDirection::Input, 0, ChannelPosition::Mono));
        g.upsert_port(make_port(110, 11, "output_MONO", PortDirection::Output, 0, ChannelPosition::Mono));
        g.upsert_port(make_port(120, 12, "input_MONO", PortDirection::Input, 0, ChannelPosition::Mono));
        g.upsert_port(make_port(200, 20, "capture_MONO", PortDirection::Output, 0, ChannelPosition::Mono));
        g.upsert_port(make_port(210, 21, "capture_MONO", PortDirection::Output, 0, ChannelPosition::Mono));

        let plan1 = session.plan_routing().unwrap();
        assert_eq!(plan1.to_create.len(), 2);
        assert!(plan1.to_create.contains(&DesiredLink {
            output_node_id: 11,
            output_port_id: 110,
            input_node_id: 10,
            input_port_id: 100,
        }));
        assert!(plan1.to_create.contains(&DesiredLink {
            output_node_id: 20,
            output_port_id: 200,
            input_node_id: 12,
            input_port_id: 120,
        }));

        // Materialize links in graph and record them as managed
        session.graph_mut().upsert_link(GraphLink {
            id: 500,
            output_node_id: 11,
            output_port_id: 110,
            input_node_id: 10,
            input_port_id: 100,
        });
        session.graph_mut().upsert_link(GraphLink {
            id: 501,
            output_node_id: 20,
            output_port_id: 200,
            input_node_id: 12,
            input_port_id: 120,
        });
        session.record_managed_links(vec![500, 501]);

        // Hot-swap physical mic to Mic B: inject link stays unchanged, Mic A link destroyed, Mic B link created
        session.set_selected_physical_mic(Some("Mic B".into()));
        let plan2 = session.plan_routing().unwrap();
        assert_eq!(plan2.unchanged, vec![500]);
        assert_eq!(plan2.to_destroy, vec![501]);
        assert_eq!(
            plan2.to_create,
            vec![DesiredLink {
                output_node_id: 21,
                output_port_id: 210,
                input_node_id: 12,
                input_port_id: 120,
            }]
        );
    }

    #[test]
    fn session_error_state_can_recover_on_restart() {
        let mut session = PipeWireSession::new(PipeWireNodeConfig::default());
        session.begin_start().unwrap();
        session.on_error("daemon unavailable");
        assert_eq!(
            session.state(),
            &SessionState::Error("daemon unavailable".into())
        );

        // Recovery via begin_start() is permitted from Error state
        session.begin_start().unwrap();
        assert_eq!(session.state(), &SessionState::Connecting);
        session.on_connected().unwrap();
        session.on_virtual_node_ready(77).unwrap();
        assert!(session.is_running());
    }
}
