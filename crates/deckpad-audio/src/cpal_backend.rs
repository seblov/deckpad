//! CPAL (WASAPI / ALSA / CoreAudio) audio backend: device enumeration and live speaker output.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};

use crate::apo_sink::{MicControlState, MicInjectionMode, MicInjectionSink};
use crate::backend::{AudioBackend, AudioDeviceInfo, AudioError, DeviceKind};
use crate::decoder::{convert_channels_interleaved, resample_interleaved};
use crate::pipewire_graph::{OverrunPolicy, PcmRingBuffer};
use crate::playback::PlaybackEngine;

/// Live OS audio backend backed by CPAL, with optional live microphone injection sink
/// (e.g. Windows APO shared-memory transport).
#[derive(Default)]
pub struct CpalBackend {
    output_stream: Option<cpal::Stream>,
    mic_sink: Option<Arc<dyn MicInjectionSink>>,
    running: bool,
}

impl CpalBackend {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attach or replace the microphone injection sink fed by the live render callback.
    ///
    /// Call before `start_playback_stream*` (or re-call `start_playback_stream_for_device`)
    /// so the active output stream picks up the new sink.
    pub fn set_mic_sink(&mut self, sink: Option<Arc<dyn MicInjectionSink>>) {
        if let Some(prev) = self.mic_sink.as_ref() {
            prev.deactivate();
        }
        self.mic_sink = sink;
    }

    /// Returns the currently attached microphone injection sink, if any.
    pub fn mic_sink(&self) -> Option<&Arc<dyn MicInjectionSink>> {
        self.mic_sink.as_ref()
    }

    /// Active microphone injection transport mode.
    pub fn mic_injection_mode(&self) -> MicInjectionMode {
        match self.mic_sink.as_ref() {
            Some(sink) => sink.mode(),
            None => MicInjectionMode::Disabled,
        }
    }

    /// Open the default output speaker device and start pulling rendered frames from `engine`.
    ///
    /// Uses a device output config matching the engine's sample rate and channel count when
    /// supported, otherwise the device default config with conversion in the callback.
    pub fn start_playback_stream(
        &mut self,
        engine: Arc<Mutex<PlaybackEngine>>,
    ) -> Result<(), AudioError> {
        self.start_playback_stream_for_device(engine, None)
    }

    /// Open a playback stream on the output device named `output_device_name`, or the system
    /// default output device when `None` (or blank).
    ///
    /// Any previously running playback stream is stopped before the new stream is opened so
    /// output devices can be hot-switched cleanly.
    pub fn start_playback_stream_for_device(
        &mut self,
        engine: Arc<Mutex<PlaybackEngine>>,
        output_device_name: Option<&str>,
    ) -> Result<(), AudioError> {
        let host = cpal::default_host();
        let device = match output_device_name
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            Some(name) => find_output_device(&host, name)?,
            None => host
                .default_output_device()
                .ok_or_else(|| AudioError::DeviceNotFound("no default output device".into()))?,
        };
        let (engine_rate, engine_channels) = {
            let guard = engine
                .lock()
                .map_err(|_| AudioError::Backend("playback engine lock poisoned".into()))?;
            let config = guard.config();
            (config.sample_rate.max(1), config.channels.max(1))
        };
        let supported = select_output_config(&device, engine_rate, engine_channels)?;
        let sample_format = supported.sample_format();
        let config = supported.config();
        self.stop_playback_stream();
        let stream = build_output_stream(
            &device,
            config,
            sample_format,
            engine,
            self.mic_sink.clone(),
        )?;
        stream
            .play()
            .map_err(|err| AudioError::Backend(format!("failed to start output stream: {err}")))?;
        self.output_stream = Some(stream);
        self.running = true;
        Ok(())
    }

    /// Stop and release the active speaker output stream, if any.
    pub fn stop_playback_stream(&mut self) {
        self.output_stream = None;
        if let Some(sink) = self.mic_sink.as_ref() {
            sink.deactivate();
        }
        self.running = false;
    }

    pub fn is_playback_stream_active(&self) -> bool {
        self.output_stream.is_some()
    }

    pub fn is_running(&self) -> bool {
        self.running
    }
}

impl AudioBackend for CpalBackend {
    fn name(&self) -> &'static str {
        #[cfg(target_os = "windows")]
        {
            "cpal-wasapi"
        }
        #[cfg(target_os = "linux")]
        {
            "cpal-alsa"
        }
        #[cfg(target_os = "macos")]
        {
            "cpal-coreaudio"
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        {
            "cpal"
        }
    }

    fn list_devices(&self) -> Result<Vec<AudioDeviceInfo>, AudioError> {
        let host = cpal::default_host();
        let devices = host.devices().map_err(|err| {
            AudioError::Backend(format!("failed to enumerate audio devices: {err}"))
        })?;
        let mut out = Vec::new();
        for device in devices {
            let base_id = device
                .id()
                .map(|id| id.to_string())
                .unwrap_or_else(|_| format!("device-{}", out.len()));
            let raw_name = device.to_string();
            let name = if raw_name.trim().is_empty() {
                base_id.clone()
            } else {
                raw_name
            };
            if device.supports_input()
                && let Some(config) = device.default_input_config().ok().or_else(|| {
                    device
                        .supported_input_configs()
                        .ok()
                        .and_then(|mut ranges| ranges.next())
                        .map(|range| range.with_max_sample_rate())
                })
            {
                out.push(AudioDeviceInfo {
                    id: format!("{base_id}:input"),
                    name: name.clone(),
                    kind: DeviceKind::Input,
                    sample_rate: config.sample_rate(),
                    channels: config.channels(),
                });
            }
            if device.supports_output()
                && let Some(config) = device.default_output_config().ok().or_else(|| {
                    device
                        .supported_output_configs()
                        .ok()
                        .and_then(|mut ranges| ranges.next())
                        .map(|range| range.with_max_sample_rate())
                })
            {
                out.push(AudioDeviceInfo {
                    id: format!("{base_id}:output"),
                    name,
                    kind: DeviceKind::Output,
                    sample_rate: config.sample_rate(),
                    channels: config.channels(),
                });
            }
        }
        Ok(out)
    }

    fn start(&mut self) -> Result<(), AudioError> {
        self.running = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), AudioError> {
        self.output_stream = None;
        self.running = false;
        Ok(())
    }
}

fn find_output_device(host: &cpal::Host, name: &str) -> Result<cpal::Device, AudioError> {
    let devices = host
        .output_devices()
        .map_err(|err| AudioError::Backend(format!("failed to enumerate output devices: {err}")))?;
    let requested = name.trim();
    let requested_id = requested.strip_suffix(":output").unwrap_or(requested);
    let lowered = requested.to_lowercase();
    let lowered_id = requested_id.to_lowercase();
    let mut case_insensitive_match = None;
    for device in devices {
        let device_name = device.to_string();
        let device_id = device.id().ok().map(|id| id.to_string());
        if device_name == name
            || device_name.trim() == requested
            || device_id.as_deref() == Some(requested_id)
        {
            return Ok(device);
        }
        if case_insensitive_match.is_none()
            && (device_name.trim().to_lowercase() == lowered
                || device_id
                    .as_deref()
                    .is_some_and(|id| id.to_lowercase() == lowered_id))
        {
            case_insensitive_match = Some(device);
        }
    }
    case_insensitive_match
        .ok_or_else(|| AudioError::DeviceNotFound(format!("no output device named '{name}'")))
}

fn select_output_config(
    device: &cpal::Device,
    rate: u32,
    channels: u16,
) -> Result<cpal::SupportedStreamConfig, AudioError> {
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
    // Fallback when no device config matches the engine format. Rate conversion in the output
    // callback restarts interpolation each block, which can click at block boundaries.
    // shortcut: per-callback resampling when device rejects engine rate/channels, upgrade to a
    // stateful streaming resampler when that mismatch is common on real hardware.
    device
        .default_output_config()
        .map_err(|err| AudioError::Backend(format!("no output config available: {err}")))
}

fn build_output_stream(
    device: &cpal::Device,
    config: StreamConfig,
    sample_format: SampleFormat,
    engine: Arc<Mutex<PlaybackEngine>>,
    mic_sink: Option<Arc<dyn MicInjectionSink>>,
) -> Result<cpal::Stream, AudioError> {
    match sample_format {
        SampleFormat::F32 => build_typed_stream::<f32>(device, config, engine, mic_sink),
        SampleFormat::F64 => build_typed_stream::<f64>(device, config, engine, mic_sink),
        SampleFormat::I16 => build_typed_stream::<i16>(device, config, engine, mic_sink),
        SampleFormat::U16 => build_typed_stream::<u16>(device, config, engine, mic_sink),
        SampleFormat::I32 => build_typed_stream::<i32>(device, config, engine, mic_sink),
        SampleFormat::U32 => build_typed_stream::<u32>(device, config, engine, mic_sink),
        SampleFormat::I8 => build_typed_stream::<i8>(device, config, engine, mic_sink),
        SampleFormat::U8 => build_typed_stream::<u8>(device, config, engine, mic_sink),
        SampleFormat::I64 => build_typed_stream::<i64>(device, config, engine, mic_sink),
        SampleFormat::U64 => build_typed_stream::<u64>(device, config, engine, mic_sink),
        SampleFormat::I24 => build_typed_stream::<cpal::I24>(device, config, engine, mic_sink),
        SampleFormat::U24 => build_typed_stream::<cpal::U24>(device, config, engine, mic_sink),
        other => Err(AudioError::Backend(format!(
            "unsupported output sample format: {other}"
        ))),
    }
}

fn build_typed_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    engine: Arc<Mutex<PlaybackEngine>>,
    mic_sink: Option<Arc<dyn MicInjectionSink>>,
) -> Result<cpal::Stream, AudioError>
where
    T: SizedSample + FromSample<f32>,
{
    let stream_channels = usize::from(config.channels.max(1));
    let stream_rate = config.sample_rate.max(1);
    let device_channels = config.channels.max(1);
    let mut mic_in: Vec<f32> = Vec::new();
    let mut mic_out: Vec<f32> = Vec::new();
    let mut speaker_out: Vec<f32> = Vec::new();
    let mut resampled: Vec<f32> = Vec::new();
    let mut converted: Vec<f32> = Vec::new();

    device
        .build_output_stream::<T, _, _>(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                let frames = data.len() / stream_channels;
                if frames == 0 {
                    return;
                }
                let Ok(mut engine) = engine.lock() else {
                    data.fill(T::EQUILIBRIUM);
                    return;
                };
                let (engine_rate, engine_channels, block_voice, mic_amp_db) = {
                    let cfg = engine.config();
                    (
                        cfg.sample_rate.max(1),
                        cfg.channels.max(1),
                        cfg.block_voice,
                        cfg.mic_amp_db,
                    )
                };
                let was_mic_active = engine.has_mic_routed_voice();
                let engine_channels_usize = usize::from(engine_channels);
                let in_frames = if engine_rate == stream_rate {
                    frames
                } else {
                    ((frames as u128 * u128::from(engine_rate) + u128::from(stream_rate) - 1)
                        / u128::from(stream_rate)) as usize
                };
                let samples_needed = in_frames * engine_channels_usize;
                if mic_in.len() < samples_needed {
                    mic_in.resize(samples_needed, 0.0);
                    mic_out.resize(samples_needed, 0.0);
                    speaker_out.resize(samples_needed, 0.0);
                }
                let rendered = engine.render_block(
                    &mic_in[..samples_needed],
                    &mut mic_out[..samples_needed],
                    &mut speaker_out[..samples_needed],
                );
                drop(engine);

                let rendered_sample_count = rendered * engine_channels_usize;
                if let Some(sink) = mic_sink.as_ref() {
                    if was_mic_active {
                        sink.update_control(MicControlState {
                            active: true,
                            block_voice,
                            mic_amp_db,
                            sound_gain: 1.0,
                        });
                        sink.push_interleaved(
                            &mic_out[..rendered_sample_count],
                            engine_rate,
                            engine_channels,
                        );
                    } else {
                        sink.deactivate();
                    }
                }

                let rendered_samples = &speaker_out[..rendered_sample_count];

                let rate_converted: &[f32] = if engine_rate == stream_rate {
                    rendered_samples
                } else {
                    resampled.clear();
                    resampled.extend(resample_interleaved(
                        rendered_samples,
                        engine_channels,
                        engine_rate,
                        stream_rate,
                    ));
                    &resampled
                };
                let final_samples: &[f32] = if engine_channels_usize == stream_channels {
                    rate_converted
                } else {
                    converted.clear();
                    converted.extend(convert_channels_interleaved(
                        rate_converted,
                        engine_channels,
                        device_channels,
                    ));
                    &converted
                };
                for (index, sample) in data.iter_mut().enumerate() {
                    *sample = T::from_sample(final_samples.get(index).copied().unwrap_or(0.0));
                }
            },
            move |err| {
                eprintln!("deckpad-audio: output stream error: {err}");
            },
            None,
        )
        .map_err(|err| AudioError::Backend(format!("failed to build output stream: {err}")))
}

/// Live microphone-routed secondary output sink backed by a dedicated CPAL playback stream
/// (e.g. an Elgato Wave Link virtual channel or VB-Audio Virtual Cable input).
///
/// Receives `mic_out` PCM pushed from the primary speaker render callback via a lock-free
/// [`PcmRingBuffer`] and plays it to `device_name` in parallel with the user's headphones.
pub struct CpalVirtualOutputSink {
    device_name: String,
    sample_rate: u32,
    channels: u16,
    ring: Arc<PcmRingBuffer>,
    active: Arc<AtomicBool>,
    // Held behind a Mutex so `CpalVirtualOutputSink` is `Send + Sync` on all platforms;
    // the real-time audio callback never acquires this lock.
    _stream: Mutex<Option<cpal::Stream>>,
}

impl CpalVirtualOutputSink {
    /// Open a live CPAL output stream on `device_name` to receive mic-routed soundboard audio.
    pub fn open(
        device_name: impl Into<String>,
        preferred_rate: u32,
        preferred_channels: u16,
    ) -> Result<Self, AudioError> {
        let device_name = device_name.into();
        let trimmed = device_name.trim();
        if trimmed.is_empty() {
            return Err(AudioError::DeviceNotFound(
                "virtual mic output device name is empty".into(),
            ));
        }
        let host = cpal::default_host();
        let device = find_output_device(&host, trimmed)?;
        let supported = select_output_config(&device, preferred_rate.max(1), preferred_channels.max(1))?;
        let sample_format = supported.sample_format();
        let config = supported.config();
        let sample_rate = config.sample_rate.max(1);
        let channels = config.channels.max(1);
        // 250 ms lock-free ring buffer absorbs clock jitter between the two playback devices.
        let capacity_frames = ((u64::from(sample_rate) * 250) / 1000).max(512) as usize;
        let ring = Arc::new(PcmRingBuffer::new(
            capacity_frames,
            channels,
            OverrunPolicy::DropNewest,
        ));
        let active = Arc::new(AtomicBool::new(false));
        let stream = build_ring_output_stream(
            &device,
            config,
            sample_format,
            Arc::clone(&ring),
            Arc::clone(&active),
        )?;
        stream.play().map_err(|err| {
            AudioError::Backend(format!(
                "failed to start virtual mic output stream on '{device_name}': {err}"
            ))
        })?;
        Ok(Self {
            device_name,
            sample_rate,
            channels,
            ring,
            active,
            _stream: Mutex::new(Some(stream)),
        })
    }
}

impl Drop for CpalVirtualOutputSink {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
        if let Ok(mut guard) = self._stream.lock() {
            *guard = None;
        }
    }
}

impl MicInjectionSink for CpalVirtualOutputSink {
    fn mode(&self) -> MicInjectionMode {
        MicInjectionMode::VirtualOutput {
            device_name: self.device_name.clone(),
        }
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn update_control(&self, control: MicControlState) {
        self.active.store(control.active, Ordering::Release);
        if !control.active {
            self.ring.clear();
        }
    }

    fn push_interleaved(&self, samples: &[f32], sample_rate: u32, channels: u16) -> usize {
        if samples.is_empty() || channels == 0 || sample_rate == 0 {
            return 0;
        }
        self.active.store(true, Ordering::Release);
        if sample_rate == self.sample_rate && channels == self.channels {
            return self.ring.write_frames(samples) * usize::from(self.channels);
        }
        let converted = if channels == self.channels {
            samples.to_vec()
        } else {
            convert_channels_interleaved(samples, channels, self.channels)
        };
        let resampled = if sample_rate == self.sample_rate {
            converted
        } else {
            resample_interleaved(&converted, self.channels, sample_rate, self.sample_rate)
        };
        self.ring.write_frames(&resampled) * usize::from(self.channels)
    }

    fn deactivate(&self) {
        self.active.store(false, Ordering::Release);
        self.ring.clear();
    }
}

fn build_ring_output_stream(
    device: &cpal::Device,
    config: StreamConfig,
    sample_format: SampleFormat,
    ring: Arc<PcmRingBuffer>,
    active: Arc<AtomicBool>,
) -> Result<cpal::Stream, AudioError> {
    match sample_format {
        SampleFormat::F32 => build_typed_ring_stream::<f32>(device, config, ring, active),
        SampleFormat::F64 => build_typed_ring_stream::<f64>(device, config, ring, active),
        SampleFormat::I16 => build_typed_ring_stream::<i16>(device, config, ring, active),
        SampleFormat::U16 => build_typed_ring_stream::<u16>(device, config, ring, active),
        SampleFormat::I32 => build_typed_ring_stream::<i32>(device, config, ring, active),
        SampleFormat::U32 => build_typed_ring_stream::<u32>(device, config, ring, active),
        SampleFormat::I8 => build_typed_ring_stream::<i8>(device, config, ring, active),
        SampleFormat::U8 => build_typed_ring_stream::<u8>(device, config, ring, active),
        SampleFormat::I64 => build_typed_ring_stream::<i64>(device, config, ring, active),
        SampleFormat::U64 => build_typed_ring_stream::<u64>(device, config, ring, active),
        SampleFormat::I24 => build_typed_ring_stream::<cpal::I24>(device, config, ring, active),
        SampleFormat::U24 => build_typed_ring_stream::<cpal::U24>(device, config, ring, active),
        other => Err(AudioError::Backend(format!(
            "unsupported virtual output sample format: {other}"
        ))),
    }
}

fn build_typed_ring_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    ring: Arc<PcmRingBuffer>,
    active: Arc<AtomicBool>,
) -> Result<cpal::Stream, AudioError>
where
    T: SizedSample + FromSample<f32>,
{
    let mut scratch: Vec<f32> = Vec::new();
    device
        .build_output_stream::<T, _, _>(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                if !active.load(Ordering::Acquire) {
                    data.fill(T::EQUILIBRIUM);
                    return;
                }
                if scratch.len() < data.len() {
                    scratch.resize(data.len(), 0.0);
                }
                let buf = &mut scratch[..data.len()];
                ring.read_frames_or_silence(buf);
                for (dst, &src) in data.iter_mut().zip(buf.iter()) {
                    *dst = T::from_sample(src.clamp(-1.0, 1.0));
                }
            },
            |_err| {},
            None,
        )
        .map_err(|err| {
            AudioError::Backend(format!("failed to build virtual output stream: {err}"))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpal_backend_lists_real_devices() {
        let backend = CpalBackend::new();
        let expected_name = if cfg!(target_os = "windows") {
            "cpal-wasapi"
        } else if cfg!(target_os = "linux") {
            "cpal-alsa"
        } else if cfg!(target_os = "macos") {
            "cpal-coreaudio"
        } else {
            "cpal"
        };
        assert_eq!(backend.name(), expected_name);
        let devices = backend
            .list_devices()
            .expect("CPAL device enumeration failed");
        for device in &devices {
            assert!(!device.id.is_empty(), "empty device id: {device:?}");
            assert!(!device.name.is_empty(), "empty device name: {device:?}");
            assert!(device.sample_rate > 0, "zero sample rate: {device:?}");
            assert!(device.channels > 0, "zero channels: {device:?}");
            assert!(
                matches!(device.kind, DeviceKind::Input | DeviceKind::Output),
                "unexpected device kind: {device:?}"
            );
        }
    }

    #[test]
    fn list_devices_matches_host_outputs_and_defaults() {
        let backend = CpalBackend::new();
        let listed = backend
            .list_devices()
            .expect("CPAL device enumeration failed");
        let host = cpal::default_host();

        let mut ids: Vec<&str> = listed.iter().map(|device| device.id.as_str()).collect();
        ids.sort_unstable();
        let total = ids.len();
        ids.dedup();
        assert_eq!(ids.len(), total, "duplicate device ids: {listed:?}");

        let has_config = |device: &cpal::Device, input: bool| {
            if input {
                device.default_input_config().is_ok()
                    || device
                        .supported_input_configs()
                        .is_ok_and(|mut ranges| ranges.next().is_some())
            } else {
                device.default_output_config().is_ok()
                    || device
                        .supported_output_configs()
                        .is_ok_and(|mut ranges| ranges.next().is_some())
            }
        };
        let matches_entry = |entry: &&AudioDeviceInfo,
                             kind: DeviceKind,
                             name: &str,
                             id: Option<&str>,
                             suffix: &str| {
            entry.kind == kind
                && entry.name == name
                && id.is_none_or(|id| entry.id == format!("{id}:{suffix}"))
        };

        let host_devices: Vec<_> = host
            .devices()
            .expect("host device enumeration failed")
            .collect();
        let mut expected_count = 0usize;
        for device in &host_devices {
            let name = device.to_string();
            let id = device.id().ok().map(|id| id.to_string());
            for (supported, input, kind, suffix) in [
                (device.supports_input(), true, DeviceKind::Input, "input"),
                (
                    device.supports_output(),
                    false,
                    DeviceKind::Output,
                    "output",
                ),
            ] {
                if !supported || !has_config(device, input) {
                    continue;
                }
                expected_count += 1;
                let matched = listed
                    .iter()
                    .filter(|entry| matches_entry(entry, kind, &name, id.as_deref(), suffix))
                    .count();
                assert_eq!(
                    matched, 1,
                    "expected one {kind:?} entry for {name:?} ({id:?}) in {listed:?}"
                );
            }
        }
        assert_eq!(
            listed.len(),
            expected_count,
            "listed devices do not match host enumeration: {listed:?}"
        );

        if let Some(default_output) = host.default_output_device() {
            let name = default_output.to_string();
            let id = default_output.id().ok().map(|id| id.to_string());
            let matched = listed
                .iter()
                .filter(|entry| {
                    matches_entry(entry, DeviceKind::Output, &name, id.as_deref(), "output")
                })
                .count();
            assert_eq!(
                matched, 1,
                "default output {name:?} missing from {listed:?}"
            );
        }
        if let Some(default_input) = host.default_input_device() {
            let name = default_input.to_string();
            let id = default_input.id().ok().map(|id| id.to_string());
            let matched = listed
                .iter()
                .filter(|entry| {
                    matches_entry(entry, DeviceKind::Input, &name, id.as_deref(), "input")
                })
                .count();
            assert_eq!(matched, 1, "default input {name:?} missing from {listed:?}");
        }
    }

    #[test]
    fn start_playback_stream_for_device_rejects_unknown_output_device() {
        let mut backend = CpalBackend::new();
        let engine = Arc::new(Mutex::new(PlaybackEngine::new(
            crate::playback::PlaybackConfig::default(),
        )));
        let missing = "DeckPad Missing Output Device (test)";
        let error = backend
            .start_playback_stream_for_device(engine, Some(missing))
            .expect_err("selecting an unknown output device must fail");
        match error {
            AudioError::DeviceNotFound(message) => {
                assert!(
                    message.contains(missing),
                    "missing device error should name {missing:?}, got {message:?}"
                );
            }
            other => panic!("expected DeviceNotFound for missing device, got {other:?}"),
        }
        assert!(!backend.is_playback_stream_active());
        assert!(!backend.is_running());
    }

    #[test]
    fn starts_default_playback_stream_when_output_device_available() {
        let host = cpal::default_host();
        let Some(default_output) = host.default_output_device() else {
            return;
        };
        let default_name = default_output.to_string();
        let mut backend = CpalBackend::new();
        let engine = Arc::new(Mutex::new(PlaybackEngine::new(
            crate::playback::PlaybackConfig::default(),
        )));
        backend
            .start_playback_stream(Arc::clone(&engine))
            .unwrap_or_else(|err| {
                panic!("default output {default_name:?} failed to open stream: {err}")
            });
        assert!(backend.is_playback_stream_active());
        assert!(backend.is_running());
        backend.stop_playback_stream();
        assert!(!backend.is_playback_stream_active());
        assert!(!backend.is_running());

        backend
            .start_playback_stream_for_device(Arc::clone(&engine), Some(&default_name))
            .unwrap_or_else(|err| {
                panic!("named output {default_name:?} failed to open stream: {err}")
            });
        assert!(backend.is_playback_stream_active());
        backend.stop_playback_stream();
    }

    #[test]
    fn default_backend_prefers_cpal_when_host_available() {
        let backend = crate::default_backend();
        #[cfg(target_os = "linux")]
        {
            assert_eq!(backend.name(), "linux-pipewire");
        }
        #[cfg(not(target_os = "linux"))]
        {
            if <cpal::Host as cpal::traits::HostTrait>::is_available() {
                assert!(
                    backend.name().starts_with("cpal"),
                    "backend = {}",
                    backend.name()
                );
            } else {
                assert!(
                    backend.name().ends_with("(stub)"),
                    "backend = {}",
                    backend.name()
                );
            }
        }
    }
}
