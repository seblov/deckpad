//! Real-time audio recorder & capture engine for microphone and system loopback.
//!
//! Supports:
//! - Live microphone capture via CPAL input streams.
//! - System-loopback (speakers) capture via WASAPI loopback on Windows (CPAL 0.18
//!   automatically enables `AUDCLNT_STREAMFLAGS_LOOPBACK` when opening an input stream on a
//!   render endpoint) and monitor-device fallback on Unix.
//! - Simultaneous `Both` capture mixing microphone and speakers into a single clip.
//! - Lock-free atomic live peak metering and elapsed recording duration in milliseconds.
//! - Pure-Rust WAV (PCM-16) and FLAC (RFC 9639 PCM-16) encoding.
//! - Deterministic synthetic PCM injection (`start_synthetic` / `push_mic_pcm` /
//!   `push_speaker_pcm`) for hardware-free unit testing.

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SizedSample, StreamConfig};
use thiserror::Error;

use crate::decoder::{convert_channels_interleaved, resample_interleaved};
use crate::dsp::linear_to_db;

/// Source(s) captured by [`AudioRecorder`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingSource {
    Microphone,
    Speakers,
    Both,
}

/// Output file format for encoded recordings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecordingFormat {
    #[default]
    Wav,
    Flac,
}

impl RecordingFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Flac => "flac",
        }
    }

    pub fn from_path(path: &Path) -> Self {
        match path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("flac") => Self::Flac,
            _ => Self::Wav,
        }
    }
}

/// Configuration for a recording session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecorderConfig {
    pub sample_rate: u32,
    pub channels: u16,
    pub format: RecordingFormat,
    /// Optional microphone input device name or ID (`None` uses the system default).
    pub input_device: Option<String>,
    /// Optional speaker output device name or ID for loopback capture (`None` uses default).
    pub output_device: Option<String>,
}

impl Default for RecorderConfig {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 2,
            format: RecordingFormat::Wav,
            input_device: None,
            output_device: None,
        }
    }
}

/// Errors returned by [`AudioRecorder`] and the WAV/FLAC encoders.
#[derive(Debug, Error)]
pub enum RecorderError {
    #[error("already recording from {0:?}")]
    AlreadyRecording(RecordingSource),
    #[error("no active recording")]
    NotRecording,
    #[error("audio capture device not found: {0}")]
    DeviceNotFound(String),
    #[error("recording feature unsupported on this platform: {0}")]
    Unsupported(String),
    #[error("audio capture stream error: {0}")]
    Stream(String),
    #[error("audio encoding error: {0}")]
    Encoding(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Finalized PCM clip produced by [`AudioRecorder::stop`].
#[derive(Debug, Clone, PartialEq)]
pub struct RecordedClip {
    /// Interleaved normalized PCM samples in `[-1.0, 1.0]`.
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_ms: u64,
    pub source: RecordingSource,
}

impl RecordedClip {
    /// Number of multi-channel frames in this clip.
    pub fn frame_count(&self) -> usize {
        let channels = usize::from(self.channels.max(1));
        self.samples.len() / channels
    }

    /// Encode this clip as 16-bit signed PCM WAV bytes.
    pub fn encode_wav(&self) -> Result<Vec<u8>, RecorderError> {
        encode_wav_pcm16(&self.samples, self.sample_rate, self.channels)
    }

    /// Encode this clip as 16-bit signed PCM FLAC bytes.
    pub fn encode_flac(&self) -> Result<Vec<u8>, RecorderError> {
        encode_flac_pcm16(&self.samples, self.sample_rate, self.channels)
    }

    /// Encode and write this clip to `path` in `format`, creating parent directories if needed.
    pub fn save(
        &self,
        path: impl AsRef<Path>,
        format: RecordingFormat,
    ) -> Result<(), RecorderError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let bytes = match format {
            RecordingFormat::Wav => self.encode_wav()?,
            RecordingFormat::Flac => self.encode_flac()?,
        };
        fs::write(path, bytes)?;
        Ok(())
    }

    /// Save this clip inferring WAV or FLAC from the file extension.
    pub fn save_auto(&self, path: impl AsRef<Path>) -> Result<(), RecorderError> {
        let path = path.as_ref();
        self.save(path, RecordingFormat::from_path(path))
    }
}

/// Lock-free metering + thread-safe PCM accumulator shared between capture callbacks and callers.
struct SharedCaptureState {
    source: RecordingSource,
    target_rate: u32,
    target_channels: u16,
    mic_peak_bits: AtomicU32,
    speaker_peak_bits: AtomicU32,
    frames_captured: AtomicU64,
    mic_samples: Mutex<Vec<f32>>,
    speaker_samples: Mutex<Vec<f32>>,
}

impl SharedCaptureState {
    fn new(source: RecordingSource, target_rate: u32, target_channels: u16) -> Self {
        Self {
            source,
            target_rate: target_rate.max(1),
            target_channels: target_channels.max(1),
            mic_peak_bits: AtomicU32::new(0.0f32.to_bits()),
            speaker_peak_bits: AtomicU32::new(0.0f32.to_bits()),
            frames_captured: AtomicU64::new(0),
            mic_samples: Mutex::new(Vec::new()),
            speaker_samples: Mutex::new(Vec::new()),
        }
    }

    fn push_mic(&self, samples: &[f32], src_rate: u32, src_channels: u16) {
        if samples.is_empty() || src_rate == 0 || src_channels == 0 {
            return;
        }
        let normalized = normalize_block(
            samples,
            src_rate,
            src_channels,
            self.target_rate,
            self.target_channels,
        );
        let peak = block_peak(&normalized);
        self.mic_peak_bits.store(peak.to_bits(), Ordering::Relaxed);
        let mut buf = self
            .mic_samples
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        buf.extend_from_slice(&normalized);
        let frames = (buf.len() / usize::from(self.target_channels)) as u64;
        self.frames_captured.fetch_max(frames, Ordering::Relaxed);
    }

    fn push_speaker(&self, samples: &[f32], src_rate: u32, src_channels: u16) {
        if samples.is_empty() || src_rate == 0 || src_channels == 0 {
            return;
        }
        let normalized = normalize_block(
            samples,
            src_rate,
            src_channels,
            self.target_rate,
            self.target_channels,
        );
        let peak = block_peak(&normalized);
        self.speaker_peak_bits
            .store(peak.to_bits(), Ordering::Relaxed);
        let mut buf = self
            .speaker_samples
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        buf.extend_from_slice(&normalized);
        let frames = (buf.len() / usize::from(self.target_channels)) as u64;
        self.frames_captured.fetch_max(frames, Ordering::Relaxed);
    }

    fn peak_linear(&self) -> f32 {
        let mic = f32::from_bits(self.mic_peak_bits.load(Ordering::Relaxed));
        let spk = f32::from_bits(self.speaker_peak_bits.load(Ordering::Relaxed));
        match self.source {
            RecordingSource::Microphone => mic,
            RecordingSource::Speakers => spk,
            RecordingSource::Both => mic.max(spk),
        }
    }

    fn position_ms(&self) -> u64 {
        let frames = self.frames_captured.load(Ordering::Relaxed);
        (frames.saturating_mul(1000)) / u64::from(self.target_rate)
    }

    fn finalize(&self) -> RecordedClip {
        let mut mic = self
            .mic_samples
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut spk = self
            .speaker_samples
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let samples = match self.source {
            RecordingSource::Microphone => std::mem::take(&mut *mic),
            RecordingSource::Speakers => std::mem::take(&mut *spk),
            RecordingSource::Both => {
                let len = mic.len().max(spk.len());
                let mut mixed = Vec::with_capacity(len);
                for idx in 0..len {
                    let a = mic.get(idx).copied().unwrap_or(0.0);
                    let b = spk.get(idx).copied().unwrap_or(0.0);
                    mixed.push((a + b).clamp(-1.0, 1.0));
                }
                mic.clear();
                spk.clear();
                mixed
            }
        };
        let frames = (samples.len() / usize::from(self.target_channels)) as u64;
        let duration_ms = (frames.saturating_mul(1000)) / u64::from(self.target_rate);
        RecordedClip {
            samples,
            sample_rate: self.target_rate,
            channels: self.target_channels,
            duration_ms,
            source: self.source,
        }
    }
}

struct ActiveRecording {
    source: RecordingSource,
    config: RecorderConfig,
    state: Arc<SharedCaptureState>,
    _streams: Vec<cpal::Stream>,
}

/// Audio recorder managing live CPAL capture streams (or synthetic test sessions),
/// lock-free peak metering, elapsed duration tracking, and WAV/FLAC export.
#[derive(Default)]
pub struct AudioRecorder {
    active: Option<ActiveRecording>,
}

impl AudioRecorder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_recording(&self) -> bool {
        self.active.is_some()
    }

    pub fn active_source(&self) -> Option<RecordingSource> {
        self.active.as_ref().map(|rec| rec.source)
    }

    pub fn active_config(&self) -> Option<&RecorderConfig> {
        self.active.as_ref().map(|rec| &rec.config)
    }

    /// Live peak amplitude in `0.0..=1.0` (`0.0` when idle).
    pub fn peak_linear(&self) -> f32 {
        self.active
            .as_ref()
            .map_or(0.0, |rec| rec.state.peak_linear())
    }

    /// Live peak amplitude in dBFS (`linear_to_db(0.0)` when idle or silent).
    pub fn peak_db(&self) -> f32 {
        linear_to_db(self.peak_linear())
    }

    /// Live peak scaled to Soundpad Remote Control's `GetRecordingPeak` integer range (`0..=111`).
    pub fn soundpad_peak(&self) -> i32 {
        (self.peak_linear().clamp(0.0, 1.0) * 111.0).trunc() as i32
    }

    /// Elapsed recorded duration in milliseconds (`0` when idle).
    pub fn position_ms(&self) -> u64 {
        self.active
            .as_ref()
            .map_or(0, |rec| rec.state.position_ms())
    }

    /// Start a hardware-free recording session where callers feed PCM via [`Self::push_mic_pcm`]
    /// and [`Self::push_speaker_pcm`].
    pub fn start_synthetic(
        &mut self,
        source: RecordingSource,
        config: RecorderConfig,
    ) -> Result<(), RecorderError> {
        if let Some(active) = &self.active {
            return Err(RecorderError::AlreadyRecording(active.source));
        }
        let state = Arc::new(SharedCaptureState::new(
            source,
            config.sample_rate,
            config.channels,
        ));
        self.active = Some(ActiveRecording {
            source,
            config,
            state,
            _streams: Vec::new(),
        });
        Ok(())
    }

    /// Start live OS audio capture via CPAL (microphone input, WASAPI loopback, or both).
    pub fn start_hardware(
        &mut self,
        source: RecordingSource,
        config: RecorderConfig,
    ) -> Result<(), RecorderError> {
        if let Some(active) = &self.active {
            return Err(RecorderError::AlreadyRecording(active.source));
        }
        let host = cpal::default_host();
        let state = Arc::new(SharedCaptureState::new(
            source,
            config.sample_rate,
            config.channels,
        ));
        let mut streams = Vec::new();

        if matches!(source, RecordingSource::Microphone | RecordingSource::Both) {
            let device = resolve_input_device(&host, config.input_device.as_deref())?;
            let supported = select_input_config(&device, config.sample_rate, config.channels)?;
            let stream = build_capture_stream(
                &device,
                supported.config(),
                supported.sample_format(),
                Arc::clone(&state),
                CaptureLane::Microphone,
            )?;
            stream
                .play()
                .map_err(|err| RecorderError::Stream(format!("failed to start mic stream: {err}")))?;
            streams.push(stream);
        }

        if matches!(source, RecordingSource::Speakers | RecordingSource::Both) {
            let stream = open_loopback_stream(
                &host,
                config.output_device.as_deref(),
                config.sample_rate,
                config.channels,
                Arc::clone(&state),
            )?;
            stream.play().map_err(|err| {
                RecorderError::Stream(format!("failed to start loopback stream: {err}"))
            })?;
            streams.push(stream);
        }

        self.active = Some(ActiveRecording {
            source,
            config,
            state,
            _streams: streams,
        });
        Ok(())
    }

    /// Push interleaved microphone PCM samples into the active recording session.
    pub fn push_mic_pcm(
        &self,
        samples: &[f32],
        sample_rate: u32,
        channels: u16,
    ) -> Result<(), RecorderError> {
        let active = self.active.as_ref().ok_or(RecorderError::NotRecording)?;
        active.state.push_mic(samples, sample_rate, channels);
        Ok(())
    }

    /// Push interleaved speaker/loopback PCM samples into the active recording session.
    pub fn push_speaker_pcm(
        &self,
        samples: &[f32],
        sample_rate: u32,
        channels: u16,
    ) -> Result<(), RecorderError> {
        let active = self.active.as_ref().ok_or(RecorderError::NotRecording)?;
        active.state.push_speaker(samples, sample_rate, channels);
        Ok(())
    }

    /// Stop the active recording, release any hardware streams, and return the captured clip.
    pub fn stop(&mut self) -> Result<RecordedClip, RecorderError> {
        let active = self.active.take().ok_or(RecorderError::NotRecording)?;
        // Drop live CPAL streams before finalizing the PCM buffers so no callback is in flight.
        drop(active._streams);
        Ok(active.state.finalize())
    }
}

#[derive(Clone, Copy)]
enum CaptureLane {
    Microphone,
    Speakers,
}

fn normalize_block(
    samples: &[f32],
    src_rate: u32,
    src_channels: u16,
    dst_rate: u32,
    dst_channels: u16,
) -> Vec<f32> {
    let channel_matched = if src_channels == dst_channels {
        samples.to_vec()
    } else {
        convert_channels_interleaved(samples, src_channels, dst_channels)
    };
    if src_rate == dst_rate {
        channel_matched
    } else {
        resample_interleaved(&channel_matched, dst_channels, src_rate, dst_rate)
    }
}

fn block_peak(samples: &[f32]) -> f32 {
    samples
        .iter()
        .fold(0.0f32, |acc, &s| acc.max(s.abs().clamp(0.0, 1.0)))
}

fn resolve_input_device(
    host: &cpal::Host,
    requested: Option<&str>,
) -> Result<cpal::Device, RecorderError> {
    match requested.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => find_device_by_name(
            host.input_devices()
                .map_err(|err| RecorderError::Stream(format!("enumerate inputs failed: {err}")))?,
            name,
            ":input",
        ),
        None => host
            .default_input_device()
            .ok_or_else(|| RecorderError::DeviceNotFound("no default input device".into())),
    }
}

fn resolve_output_device(
    host: &cpal::Host,
    requested: Option<&str>,
) -> Result<cpal::Device, RecorderError> {
    match requested.map(str::trim).filter(|name| !name.is_empty()) {
        Some(name) => find_device_by_name(
            host.output_devices()
                .map_err(|err| RecorderError::Stream(format!("enumerate outputs failed: {err}")))?,
            name,
            ":output",
        ),
        None => host
            .default_output_device()
            .ok_or_else(|| RecorderError::DeviceNotFound("no default output device".into())),
    }
}

fn find_device_by_name<I>(
    devices: I,
    name: &str,
    id_suffix: &str,
) -> Result<cpal::Device, RecorderError>
where
    I: Iterator<Item = cpal::Device>,
{
    let requested = name.trim();
    let requested_id = requested.strip_suffix(id_suffix).unwrap_or(requested);
    let lowered = requested.to_lowercase();
    let lowered_id = requested_id.to_lowercase();
    let mut case_insensitive = None;
    for device in devices {
        let device_name = device.to_string();
        let device_id = device.id().ok().map(|id| id.to_string());
        if device_name == name
            || device_name.trim() == requested
            || device_id.as_deref() == Some(requested_id)
        {
            return Ok(device);
        }
        if case_insensitive.is_none()
            && (device_name.trim().to_lowercase() == lowered
                || device_id
                    .as_deref()
                    .is_some_and(|id| id.to_lowercase() == lowered_id))
        {
            case_insensitive = Some(device);
        }
    }
    case_insensitive
        .ok_or_else(|| RecorderError::DeviceNotFound(format!("no audio device named '{name}'")))
}

fn select_input_config(
    device: &cpal::Device,
    rate: u32,
    channels: u16,
) -> Result<cpal::SupportedStreamConfig, RecorderError> {
    if let Ok(ranges) = device.supported_input_configs() {
        let mut fallback = None;
        for range in ranges {
            if range.channels() == channels && range.contains_rate(rate) {
                let candidate = range.with_sample_rate(rate);
                if candidate.sample_format() == SampleFormat::F32 {
                    return Ok(candidate);
                }
                if fallback.is_none() {
                    fallback = Some(candidate);
                }
            }
        }
        if let Some(config) = fallback {
            return Ok(config);
        }
    }
    device
        .default_input_config()
        .map_err(|err| RecorderError::Stream(format!("no input config available: {err}")))
}

fn select_output_config_for_loopback(
    device: &cpal::Device,
    rate: u32,
    channels: u16,
) -> Result<cpal::SupportedStreamConfig, RecorderError> {
    if let Ok(ranges) = device.supported_output_configs() {
        let mut fallback = None;
        for range in ranges {
            if range.channels() == channels && range.contains_rate(rate) {
                let candidate = range.with_sample_rate(rate);
                if candidate.sample_format() == SampleFormat::F32 {
                    return Ok(candidate);
                }
                if fallback.is_none() {
                    fallback = Some(candidate);
                }
            }
        }
        if let Some(config) = fallback {
            return Ok(config);
        }
    }
    device
        .default_output_config()
        .map_err(|err| RecorderError::Stream(format!("no loopback output config available: {err}")))
}

fn open_loopback_stream(
    host: &cpal::Host,
    output_device_name: Option<&str>,
    target_rate: u32,
    target_channels: u16,
    state: Arc<SharedCaptureState>,
) -> Result<cpal::Stream, RecorderError> {
    #[cfg(target_os = "windows")]
    {
        // On Windows WASAPI, CPAL 0.18 automatically attaches AUDCLNT_STREAMFLAGS_LOOPBACK
        // when build_input_stream is called on a render (output) device.
        let device = resolve_output_device(host, output_device_name)?;
        let supported =
            select_output_config_for_loopback(&device, target_rate, target_channels)?;
        build_capture_stream(
            &device,
            supported.config(),
            supported.sample_format(),
            state,
            CaptureLane::Speakers,
        )
    }
    #[cfg(not(target_os = "windows"))]
    {
        // On Unix (PipeWire / PulseAudio), look for a `.monitor` or `Monitor of` input device.
        let inputs = host
            .input_devices()
            .map_err(|err| RecorderError::Stream(format!("enumerate inputs failed: {err}")))?;
        let mut monitor_device = None;
        for device in inputs {
            let name = device.to_string();
            let lower = name.to_lowercase();
            let is_monitor = lower.contains("monitor") || lower.contains("loopback");
            if is_monitor {
                if let Some(wanted) = output_device_name.map(str::trim).filter(|s| !s.is_empty()) {
                    if lower.contains(&wanted.to_lowercase()) {
                        monitor_device = Some(device);
                        break;
                    }
                } else {
                    monitor_device = Some(device);
                    break;
                }
            }
        }
        let device = monitor_device.ok_or_else(|| {
            RecorderError::Unsupported(
                "system-loopback capture requires a monitor/loopback input device on this platform"
                    .into(),
            )
        })?;
        let supported = select_input_config(&device, target_rate, target_channels)?;
        build_capture_stream(
            &device,
            supported.config(),
            supported.sample_format(),
            state,
            CaptureLane::Speakers,
        )
    }
}

fn build_capture_stream(
    device: &cpal::Device,
    config: StreamConfig,
    sample_format: SampleFormat,
    state: Arc<SharedCaptureState>,
    lane: CaptureLane,
) -> Result<cpal::Stream, RecorderError> {
    match sample_format {
        SampleFormat::F32 => build_typed_input_stream::<f32>(device, config, state, lane),
        SampleFormat::F64 => build_typed_input_stream::<f64>(device, config, state, lane),
        SampleFormat::I16 => build_typed_input_stream::<i16>(device, config, state, lane),
        SampleFormat::U16 => build_typed_input_stream::<u16>(device, config, state, lane),
        SampleFormat::I32 => build_typed_input_stream::<i32>(device, config, state, lane),
        SampleFormat::U32 => build_typed_input_stream::<u32>(device, config, state, lane),
        SampleFormat::I8 => build_typed_input_stream::<i8>(device, config, state, lane),
        SampleFormat::U8 => build_typed_input_stream::<u8>(device, config, state, lane),
        SampleFormat::I64 => build_typed_input_stream::<i64>(device, config, state, lane),
        SampleFormat::U64 => build_typed_input_stream::<u64>(device, config, state, lane),
        SampleFormat::I24 => build_typed_input_stream::<cpal::I24>(device, config, state, lane),
        SampleFormat::U24 => build_typed_input_stream::<cpal::U24>(device, config, state, lane),
        other => Err(RecorderError::Stream(format!(
            "unsupported input sample format: {other}"
        ))),
    }
}

fn build_typed_input_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    state: Arc<SharedCaptureState>,
    lane: CaptureLane,
) -> Result<cpal::Stream, RecorderError>
where
    T: SizedSample,
    f32: cpal::FromSample<T>,
{
    let src_rate = config.sample_rate.max(1);
    let src_channels = config.channels.max(1);
    let mut scratch: Vec<f32> = Vec::new();

    device
        .build_input_stream::<T, _, _>(
            config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                scratch.clear();
                scratch.reserve(data.len());
                for &sample in data {
                    scratch.push(sample.to_sample::<f32>());
                }
                match lane {
                    CaptureLane::Microphone => state.push_mic(&scratch, src_rate, src_channels),
                    CaptureLane::Speakers => state.push_speaker(&scratch, src_rate, src_channels),
                }
            },
            move |err| {
                eprintln!("deckpad-audio: recorder capture stream error: {err}");
            },
            None,
        )
        .map_err(|err| RecorderError::Stream(format!("failed to build capture stream: {err}")))
}

// ---------------------------------------------------------------------------
// Pure-Rust WAV (PCM-16) and FLAC (RFC 9639 PCM-16) encoders
// ---------------------------------------------------------------------------

fn f32_to_pcm16(sample: f32) -> i16 {
    let clamped = sample.clamp(-1.0, 1.0);
    if clamped <= -1.0 {
        i16::MIN
    } else {
        (clamped * f32::from(i16::MAX)).round() as i16
    }
}

/// Encode interleaved `f32` samples as a standard 16-bit signed PCM RIFF/WAVE file.
pub fn encode_wav_pcm16(
    samples: &[f32],
    sample_rate: u32,
    channels: u16,
) -> Result<Vec<u8>, RecorderError> {
    if sample_rate == 0 || channels == 0 {
        return Err(RecorderError::Encoding(
            "WAV sample_rate and channels must be non-zero".into(),
        ));
    }
    let data_bytes = samples
        .len()
        .checked_mul(2)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| RecorderError::Encoding("WAV payload exceeds 4 GiB RIFF limit".into()))?;
    let riff_size = 36u32
        .checked_add(data_bytes)
        .ok_or_else(|| RecorderError::Encoding("WAV file exceeds 4 GiB RIFF limit".into()))?;
    let byte_rate = sample_rate
        .checked_mul(u32::from(channels))
        .and_then(|v| v.checked_mul(2))
        .ok_or_else(|| RecorderError::Encoding("WAV byte rate overflow".into()))?;
    let block_align = channels
        .checked_mul(2)
        .ok_or_else(|| RecorderError::Encoding("WAV block align overflow".into()))?;

    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format tag
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());

    for &sample in samples {
        out.extend_from_slice(&f32_to_pcm16(sample).to_le_bytes());
    }
    Ok(out)
}

/// Encode interleaved `f32` samples as a spec-compliant 16-bit PCM FLAC stream (RFC 9639).
///
/// Uses fixed-size 4096-sample frames with verbatim 16-bit subframes, exact CRC-8 frame
/// headers, and exact CRC-16 frame footers. Supports 1..=8 channels and any sample rate up to
/// 655,350 Hz.
pub fn encode_flac_pcm16(
    samples: &[f32],
    sample_rate: u32,
    channels: u16,
) -> Result<Vec<u8>, RecorderError> {
    if sample_rate == 0 || sample_rate > 655_350 {
        return Err(RecorderError::Encoding(format!(
            "unsupported FLAC sample rate: {sample_rate}"
        )));
    }
    if channels == 0 || channels > 8 {
        return Err(RecorderError::Encoding(format!(
            "unsupported FLAC channel count: {channels}"
        )));
    }

    const BLOCK_SIZE: usize = 4096;
    let ch = usize::from(channels);
    let total_frames = samples.len() / ch;
    let max_block_size: u16 = if total_frames == 0 {
        BLOCK_SIZE as u16
    } else {
        total_frames.min(BLOCK_SIZE) as u16
    };
    let min_block_size: u16 = max_block_size;

    let mut out = Vec::with_capacity(42 + total_frames * ch * 2 + 64);

    // 1. Stream marker "fLaC"
    out.extend_from_slice(b"fLaC");

    // 2. STREAMINFO metadata block (last=1, type=0, length=34)
    out.push(0x80);
    out.extend_from_slice(&[0x00, 0x00, 34]);
    out.extend_from_slice(&min_block_size.to_be_bytes());
    out.extend_from_slice(&max_block_size.to_be_bytes());
    out.extend_from_slice(&[0u8; 3]); // min frame size (unknown)
    out.extend_from_slice(&[0u8; 3]); // max frame size (unknown)

    // 20-bit sample_rate | 3-bit (channels - 1) | 5-bit (bps - 1) | 36-bit total_samples
    let total_u64 = total_frames as u64;
    let sr = sample_rate & 0x0F_FFFF;
    let ch_bits = u32::from(channels - 1) & 0x07;
    let bps_bits = 15u32; // 16 - 1
    out.push(((sr >> 12) & 0xFF) as u8);
    out.push(((sr >> 4) & 0xFF) as u8);
    out.push((((sr & 0x0F) << 4) | (ch_bits << 1) | ((bps_bits >> 4) & 0x01)) as u8);
    out.push((((bps_bits & 0x0F) << 4) | (((total_u64 >> 32) as u32) & 0x0F)) as u8);
    out.extend_from_slice(&(total_u64 as u32).to_be_bytes());
    // 16-byte MD5 signature (all zeroes = unset, valid per RFC 9639 §8.2)
    out.extend_from_slice(&[0u8; 16]);

    // 3. Encode audio frames
    let mut frame_index: u32 = 0;
    let mut offset_frames = 0usize;
    while offset_frames < total_frames {
        let block_frames = (total_frames - offset_frames).min(BLOCK_SIZE);
        let frame_start = out.len();

        // Sync code (14 bits = 0x3FFE), reserved (0), blocking strategy (0 = fixed)
        out.push(0xFF);
        out.push(0xF8);

        // Block size code (4 bits) + sample rate code (4 bits)
        let (bs_code, bs_extra) = flac_block_size_code(block_frames);
        let (sr_code, sr_extra) = flac_sample_rate_code(sample_rate);
        out.push((bs_code << 4) | sr_code);

        // Channel assignment (4 bits = channels - 1 independent) + sample size (3 bits = 100b for 16-bit) + reserved (0)
        let ch_assign = (channels - 1) as u8;
        out.push((ch_assign << 4) | 0b0000_1000);

        // UTF-8 coded frame number
        write_flac_utf8_u32(&mut out, frame_index);

        // Optional uncommon block size
        match bs_extra {
            FlacExtra::None => {}
            FlacExtra::U8(v) => out.push(v),
            FlacExtra::U16(v) => out.extend_from_slice(&v.to_be_bytes()),
        }

        // Optional uncommon sample rate
        match sr_extra {
            FlacExtra::None => {}
            FlacExtra::U8(v) => out.push(v),
            FlacExtra::U16(v) => out.extend_from_slice(&v.to_be_bytes()),
        }

        // Frame header CRC-8
        let header_crc = flac_crc8(&out[frame_start..]);
        out.push(header_crc);

        // Subframes (one per channel, VERBATIM 16-bit signed big-endian)
        for channel in 0..ch {
            // Subframe header: 0 (pad) | 000001 (VERBATIM) | 0 (no wasted bits) = 0x02
            out.push(0x02);
            for frame in 0..block_frames {
                let sample = samples[(offset_frames + frame) * ch + channel];
                out.extend_from_slice(&f32_to_pcm16(sample).to_be_bytes());
            }
        }

        // Frame footer CRC-16 over entire frame (including sync code through end of subframes)
        let footer_crc = flac_crc16(&out[frame_start..]);
        out.extend_from_slice(&footer_crc.to_be_bytes());

        offset_frames += block_frames;
        frame_index += 1;
    }

    Ok(out)
}

enum FlacExtra {
    None,
    U8(u8),
    U16(u16),
}

fn flac_block_size_code(block_frames: usize) -> (u8, FlacExtra) {
    match block_frames {
        192 => (0b0001, FlacExtra::None),
        576 => (0b0010, FlacExtra::None),
        1152 => (0b0011, FlacExtra::None),
        2304 => (0b0100, FlacExtra::None),
        4608 => (0b0101, FlacExtra::None),
        256 => (0b1000, FlacExtra::None),
        512 => (0b1001, FlacExtra::None),
        1024 => (0b1010, FlacExtra::None),
        2048 => (0b1011, FlacExtra::None),
        4096 => (0b1100, FlacExtra::None),
        1..=256 => (0b0110, FlacExtra::U8((block_frames - 1) as u8)),
        _ => (0b0111, FlacExtra::U16((block_frames - 1) as u16)),
    }
}

fn flac_sample_rate_code(sample_rate: u32) -> (u8, FlacExtra) {
    match sample_rate {
        88_200 => (0b0001, FlacExtra::None),
        176_400 => (0b0010, FlacExtra::None),
        192_000 => (0b0011, FlacExtra::None),
        8_000 => (0b0100, FlacExtra::None),
        16_000 => (0b0101, FlacExtra::None),
        22_050 => (0b0110, FlacExtra::None),
        24_000 => (0b0111, FlacExtra::None),
        32_000 => (0b1000, FlacExtra::None),
        44_100 => (0b1001, FlacExtra::None),
        48_000 => (0b1010, FlacExtra::None),
        96_000 => (0b1011, FlacExtra::None),
        sr if sr <= 65_535 => (0b1101, FlacExtra::U16(sr as u16)),
        sr if sr.is_multiple_of(10) && sr / 10 <= 65_535 => {
            (0b1110, FlacExtra::U16((sr / 10) as u16))
        }
        _ => (0b0000, FlacExtra::None), // get from STREAMINFO
    }
}

fn write_flac_utf8_u32(out: &mut Vec<u8>, value: u32) {
    if value < 0x80 {
        out.push(value as u8);
    } else if value < 0x800 {
        out.push(0xC0 | ((value >> 6) as u8));
        out.push(0x80 | ((value & 0x3F) as u8));
    } else if value < 0x1_0000 {
        out.push(0xE0 | ((value >> 12) as u8));
        out.push(0x80 | (((value >> 6) & 0x3F) as u8));
        out.push(0x80 | ((value & 0x3F) as u8));
    } else if value < 0x20_0000 {
        out.push(0xF0 | ((value >> 18) as u8));
        out.push(0x80 | (((value >> 12) & 0x3F) as u8));
        out.push(0x80 | (((value >> 6) & 0x3F) as u8));
        out.push(0x80 | ((value & 0x3F) as u8));
    } else if value < 0x400_0000 {
        out.push(0xF8 | ((value >> 24) as u8));
        out.push(0x80 | (((value >> 18) & 0x3F) as u8));
        out.push(0x80 | (((value >> 12) & 0x3F) as u8));
        out.push(0x80 | (((value >> 6) & 0x3F) as u8));
        out.push(0x80 | ((value & 0x3F) as u8));
    } else {
        out.push(0xFC | ((value >> 30) as u8));
        out.push(0x80 | (((value >> 24) & 0x3F) as u8));
        out.push(0x80 | (((value >> 18) & 0x3F) as u8));
        out.push(0x80 | (((value >> 12) & 0x3F) as u8));
        out.push(0x80 | (((value >> 6) & 0x3F) as u8));
        out.push(0x80 | ((value & 0x3F) as u8));
    }
}

/// CRC-8 with polynomial `x^8 + x^2 + x^1 + 1` (`0x07`).
fn flac_crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &byte in bytes {
        crc ^= byte;
        for _ in 0..8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

/// CRC-16 with polynomial `x^16 + x^15 + x^2 + 1` (`0x8005`).
fn flac_crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &byte in bytes {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x8005;
            } else {
                crc <<= 1;
            }
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decoder::decode_file;
    use std::f32::consts::TAU;
    use std::path::PathBuf;

    fn sine_wave(frames: usize, sample_rate: u32, channels: u16, freq: f32, amp: f32) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * usize::from(channels));
        for frame in 0..frames {
            let value = (frame as f32 / sample_rate as f32 * freq * TAU).sin() * amp;
            for _ in 0..channels {
                out.push(value);
            }
        }
        out
    }

    fn temp_file(name: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("deckpad-recorder-{unique}-{name}"))
    }

    #[test]
    fn synthetic_microphone_lifecycle_peak_and_duration() {
        let mut recorder = AudioRecorder::new();
        assert!(!recorder.is_recording());
        assert_eq!(recorder.active_source(), None);
        assert_eq!(recorder.peak_linear(), 0.0);
        assert_eq!(recorder.soundpad_peak(), 0);
        assert_eq!(recorder.position_ms(), 0);
        assert!(matches!(recorder.stop(), Err(RecorderError::NotRecording)));

        recorder
            .start_synthetic(RecordingSource::Microphone, RecorderConfig::default())
            .expect("start synthetic mic recording");
        assert!(recorder.is_recording());
        assert_eq!(recorder.active_source(), Some(RecordingSource::Microphone));
        assert!(matches!(
            recorder.start_synthetic(RecordingSource::Speakers, RecorderConfig::default()),
            Err(RecorderError::AlreadyRecording(RecordingSource::Microphone))
        ));

        // Feed 0.5 seconds (24,000 frames at 48 kHz stereo) at amplitude 0.5
        let half_sec = sine_wave(24_000, 48_000, 2, 440.0, 0.5);
        recorder
            .push_mic_pcm(&half_sec, 48_000, 2)
            .expect("push mic samples");
        assert_eq!(recorder.position_ms(), 500);
        assert!((recorder.peak_linear() - 0.5).abs() < 0.01);
        assert!(recorder.soundpad_peak() >= 54 && recorder.soundpad_peak() <= 56);
        assert!((recorder.peak_db() - linear_to_db(0.5)).abs() < 0.2);

        // Feed another 0.25 seconds at amplitude 0.8
        let quarter_sec = sine_wave(12_000, 48_000, 2, 880.0, 0.8);
        recorder
            .push_mic_pcm(&quarter_sec, 48_000, 2)
            .expect("push more mic samples");
        assert_eq!(recorder.position_ms(), 750);
        assert!((recorder.peak_linear() - 0.8).abs() < 0.01);

        let clip = recorder.stop().expect("stop recording");
        assert!(!recorder.is_recording());
        assert_eq!(recorder.position_ms(), 0);
        assert_eq!(recorder.peak_linear(), 0.0);
        assert_eq!(clip.source, RecordingSource::Microphone);
        assert_eq!(clip.sample_rate, 48_000);
        assert_eq!(clip.channels, 2);
        assert_eq!(clip.frame_count(), 36_000);
        assert_eq!(clip.duration_ms, 750);
    }

    #[test]
    fn synthetic_both_mixes_mic_and_speakers_with_format_conversion() {
        let mut recorder = AudioRecorder::new();
        recorder
            .start_synthetic(
                RecordingSource::Both,
                RecorderConfig {
                    sample_rate: 48_000,
                    channels: 2,
                    ..RecorderConfig::default()
                },
            )
            .expect("start Both recording");

        // Mic is mono 24 kHz constant +0.4 (2400 frames = 100 ms -> resampled to 4800 stereo frames)
        let mic_mono = vec![0.4f32; 2_400];
        recorder
            .push_mic_pcm(&mic_mono, 24_000, 1)
            .expect("push mic");
        // Speakers is stereo 48 kHz constant +0.35 (4800 frames = 100 ms)
        let spk_stereo = vec![0.35f32; 4_800 * 2];
        recorder
            .push_speaker_pcm(&spk_stereo, 48_000, 2)
            .expect("push speakers");

        assert_eq!(recorder.position_ms(), 100);
        assert!((recorder.peak_linear() - 0.4).abs() < 0.01);

        let clip = recorder.stop().expect("stop Both");
        assert_eq!(clip.source, RecordingSource::Both);
        assert_eq!(clip.frame_count(), 4_800);
        assert_eq!(clip.duration_ms, 100);
        // Mixed interior samples should be ~0.75 (0.4 + 0.35)
        let mid = clip.samples[clip.samples.len() / 2];
        assert!(
            (mid - 0.75).abs() < 0.02,
            "expected mixed sample ~0.75, got {mid}"
        );
    }

    #[test]
    fn wav_and_flac_round_trip_through_symphonia_decoder() {
        let mut recorder = AudioRecorder::new();
        recorder
            .start_synthetic(RecordingSource::Speakers, RecorderConfig::default())
            .expect("start speakers");
        // 5000 frames spans > 1 FLAC block (4096 + 904) to exercise multi-frame encoding!
        let signal = sine_wave(5_000, 48_000, 2, 440.0, 0.6);
        recorder
            .push_speaker_pcm(&signal, 48_000, 2)
            .expect("push speakers");
        let clip = recorder.stop().expect("stop");

        let wav_path = temp_file("roundtrip.wav");
        clip.save(&wav_path, RecordingFormat::Wav)
            .expect("save WAV");
        let decoded_wav = decode_file(&wav_path, 48_000, 2).expect("decode WAV");
        assert_eq!(decoded_wav.original_sample_rate, 48_000);
        assert_eq!(decoded_wav.target_sample_rate, 48_000);
        assert_eq!(decoded_wav.channels, 2);
        assert_eq!(decoded_wav.samples.len(), clip.samples.len());
        for (orig, dec) in clip.samples.iter().zip(decoded_wav.samples.iter()) {
            assert!(
                (orig - dec).abs() < 1e-3,
                "WAV sample mismatch: orig={orig} dec={dec}"
            );
        }
        let _ = fs::remove_file(&wav_path);

        let flac_path = temp_file("roundtrip.flac");
        clip.save(&flac_path, RecordingFormat::Flac)
            .expect("save FLAC");
        let decoded_flac = decode_file(&flac_path, 48_000, 2).expect("decode FLAC");
        assert_eq!(decoded_flac.original_sample_rate, 48_000);
        assert_eq!(decoded_flac.target_sample_rate, 48_000);
        assert_eq!(decoded_flac.channels, 2);
        assert_eq!(decoded_flac.samples.len(), clip.samples.len());
        for (orig, dec) in clip.samples.iter().zip(decoded_flac.samples.iter()) {
            assert!(
                (orig - dec).abs() < 1e-3,
                "FLAC sample mismatch: orig={orig} dec={dec}"
            );
        }
        let _ = fs::remove_file(&flac_path);
    }

    #[test]
    fn start_hardware_rejects_unknown_device() {
        let mut recorder = AudioRecorder::new();
        let err = recorder
            .start_hardware(
                RecordingSource::Microphone,
                RecorderConfig {
                    input_device: Some("DeckPad Nonexistent Mic (test)".into()),
                    ..RecorderConfig::default()
                },
            )
            .expect_err("unknown mic device must fail");
        assert!(matches!(err, RecorderError::DeviceNotFound(_)));
        assert!(!recorder.is_recording());
    }

    #[test]
    fn hardware_loopback_opens_when_default_output_available_on_windows() {
        #[cfg(target_os = "windows")]
        {
            let host = cpal::default_host();
            if host.default_output_device().is_none() {
                return;
            }
            let mut recorder = AudioRecorder::new();
            recorder
                .start_hardware(RecordingSource::Speakers, RecorderConfig::default())
                .expect("WASAPI loopback stream should open on default output");
            assert!(recorder.is_recording());
            assert_eq!(recorder.active_source(), Some(RecordingSource::Speakers));
            let clip = recorder.stop().expect("stop loopback recording");
            assert!(!recorder.is_recording());
            assert_eq!(clip.source, RecordingSource::Speakers);
        }
    }
}
