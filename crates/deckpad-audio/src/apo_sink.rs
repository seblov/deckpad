//! Windows APO shared-memory microphone injection sink with CPAL/WASAPI fallback.
//!
//! Streams live interleaved `f32` PCM for `MicOnly` and `MicAndSpeakers` routes into
//! `deckpad-win-apo`'s lock-free [`SharedApoMapping`] ring buffer. When the Windows APO
//! is not registered or the shared-memory channel cannot be opened, a clean
//! [`FallbackMicSink`] keeps speaker monitoring and CPAL/WASAPI playback operational
//! across all platforms.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use deckpad_win_apo::{SharedApoMapping, apo_mapping_name, is_apo_registered_on_system};

use crate::backend::AudioError;
use crate::decoder::{convert_channels_interleaved, resample_interleaved};
use crate::playback::PlaybackEngine;

/// Default shared-memory ring duration in milliseconds (250 ms = 24,000 samples at 48 kHz stereo).
pub const DEFAULT_APO_RING_DURATION_MS: u32 = 250;

/// Control state synchronized into the APO shared-memory header.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MicControlState {
    pub active: bool,
    pub block_voice: bool,
    pub mic_amp_db: f32,
    pub sound_gain: f32,
}

impl Default for MicControlState {
    fn default() -> Self {
        Self {
            active: false,
            block_voice: false,
            mic_amp_db: 0.0,
            sound_gain: 1.0,
        }
    }
}

/// Active microphone injection transport mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MicInjectionMode {
    /// Streaming live PCM into a Windows APO shared-memory mapping.
    WindowsApo { mapping_name: String },
    /// Streaming live mic-routed PCM to a secondary playback device (e.g. Wave Link / VB-Cable).
    VirtualOutput { device_name: String },
    /// APO unavailable or non-Windows target; continuing with CPAL/WASAPI fallback.
    FallbackCpal { reason: String },
    /// Microphone injection disabled.
    Disabled,
}

impl MicInjectionMode {
    pub fn is_apo(&self) -> bool {
        matches!(self, Self::WindowsApo { .. })
    }

    pub fn is_virtual_output(&self) -> bool {
        matches!(self, Self::VirtualOutput { .. })
    }
}

/// Cross-platform sink receiving live mic-routed PCM from the audio render loop.
pub trait MicInjectionSink: Send + Sync {
    fn mode(&self) -> MicInjectionMode;
    fn sample_rate(&self) -> u32;
    fn channels(&self) -> u16;
    fn update_control(&self, control: MicControlState);
    fn push_interleaved(&self, samples: &[f32], sample_rate: u32, channels: u16) -> usize;
    fn deactivate(&self);
}

/// Live microphone injection sink backed by `deckpad-win-apo::SharedApoMapping`.
#[derive(Debug)]
pub struct WindowsApoSink {
    mapping_name: String,
    mapping: SharedApoMapping,
    sample_rate: u32,
    channels: u16,
}

impl WindowsApoSink {
    /// Computes the default ring capacity in interleaved samples for `sample_rate` and `channels`.
    pub fn default_capacity_samples(sample_rate: u32, channels: u16) -> u32 {
        let rate = u64::from(sample_rate.max(1));
        let ch = u64::from(channels.max(1));
        let frames = (rate * u64::from(DEFAULT_APO_RING_DURATION_MS) / 1000).max(256);
        (frames * ch).min(u64::from(u32::MAX)) as u32
    }

    /// Creates a new named shared-memory mapping for APO injection.
    pub fn create(
        mapping_name: impl Into<String>,
        sample_rate: u32,
        channels: u16,
        capacity_samples: u32,
    ) -> Result<Self, AudioError> {
        let mapping_name = mapping_name.into();
        let mapping =
            SharedApoMapping::create(&mapping_name, sample_rate, channels, capacity_samples)
                .map_err(|err| {
                    AudioError::Backend(format!(
                        "failed to create APO shared mapping '{mapping_name}': {err}"
                    ))
                })?;
        Ok(Self {
            mapping_name,
            mapping,
            sample_rate,
            channels,
        })
    }

    /// Creates a named mapping or attaches to an existing compatible mapping.
    pub fn create_or_open(
        mapping_name: impl Into<String>,
        sample_rate: u32,
        channels: u16,
        capacity_samples: u32,
    ) -> Result<Self, AudioError> {
        let mapping_name = mapping_name.into();
        let mapping = SharedApoMapping::create_or_open(
            &mapping_name,
            sample_rate,
            channels,
            capacity_samples,
        )
        .map_err(|err| {
            AudioError::Backend(format!(
                "failed to create or open APO shared mapping '{mapping_name}': {err}"
            ))
        })?;
        Ok(Self {
            mapping_name,
            mapping,
            sample_rate,
            channels,
        })
    }

    /// Creates or attaches to the canonical APO mapping for `endpoint_guid` (or the default
    /// mapping when `endpoint_guid` is `None`).
    pub fn for_endpoint(
        endpoint_guid: Option<&str>,
        sample_rate: u32,
        channels: u16,
    ) -> Result<Self, AudioError> {
        let name = apo_mapping_name(endpoint_guid);
        let capacity = Self::default_capacity_samples(sample_rate, channels);
        Self::create_or_open(name, sample_rate, channels, capacity)
    }

    pub fn mapping_name(&self) -> &str {
        &self.mapping_name
    }

    pub fn mapping(&self) -> &SharedApoMapping {
        &self.mapping
    }

    pub fn is_active(&self) -> bool {
        self.mapping.header().is_active()
    }

    pub fn is_block_voice(&self) -> bool {
        self.mapping.header().is_block_voice()
    }

    pub fn available_samples(&self) -> usize {
        self.mapping.ring().map_or(0, |r| r.available_samples())
    }

    pub fn pop_samples(&self, out: &mut [f32]) -> usize {
        self.mapping.ring().map_or(0, |r| r.pop_samples(out))
    }
}

impl MicInjectionSink for WindowsApoSink {
    fn mode(&self) -> MicInjectionMode {
        MicInjectionMode::WindowsApo {
            mapping_name: self.mapping_name.clone(),
        }
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn update_control(&self, control: MicControlState) {
        let header = self.mapping.header();
        let was_active = header.is_active();
        header.set_block_voice(control.block_voice);
        header.set_mic_amp_db(control.mic_amp_db);
        header.set_sound_gain(control.sound_gain);
        header.set_active(control.active);
        if was_active != control.active {
            header.bump_sequence();
        }
    }

    fn push_interleaved(&self, samples: &[f32], sample_rate: u32, channels: u16) -> usize {
        if samples.is_empty() || sample_rate == 0 || channels == 0 {
            return 0;
        }
        let rate_converted: std::borrow::Cow<'_, [f32]> = if sample_rate == self.sample_rate {
            std::borrow::Cow::Borrowed(samples)
        } else {
            std::borrow::Cow::Owned(resample_interleaved(
                samples,
                channels,
                sample_rate,
                self.sample_rate,
            ))
        };
        let channel_converted: std::borrow::Cow<'_, [f32]> = if channels == self.channels {
            rate_converted
        } else {
            std::borrow::Cow::Owned(convert_channels_interleaved(
                &rate_converted,
                channels,
                self.channels,
            ))
        };
        self.mapping.push_samples(&channel_converted)
    }

    fn deactivate(&self) {
        let header = self.mapping.header();
        if header.is_active() {
            header.set_active(false);
            header.bump_sequence();
        }
    }
}

/// Lazy-attaching Windows APO sink for non-elevated user-session daemons.
///
/// On Windows, creating a `Global\` file mapping requires `SeCreateGlobalPrivilege`,
/// which `audiodg.exe` holds when `LockForProcess` runs on a capture endpoint, while
/// a non-elevated `deckpad-daemon` can `OpenFileMappingW` it once created. This sink
/// retries `SharedApoMapping::open` periodically and dynamically converts PCM to the
/// APO's locked sample rate and channel count.
pub struct LazyWindowsApoSink {
    primary_name: String,
    fallback_name: String,
    mapping: Mutex<Option<SharedApoMapping>>,
    last_attempt: Mutex<Option<Instant>>,
    fallback_rate: u32,
    fallback_channels: u16,
}

impl LazyWindowsApoSink {
    pub fn new(endpoint_guid: Option<&str>, sample_rate: u32, channels: u16) -> Self {
        let primary_name = apo_mapping_name(endpoint_guid);
        let fallback_name = apo_mapping_name(None);
        let initial = SharedApoMapping::open(&primary_name)
            .ok()
            .or_else(|| SharedApoMapping::open(&fallback_name).ok());
        Self {
            primary_name,
            fallback_name,
            mapping: Mutex::new(initial),
            last_attempt: Mutex::new(None),
            fallback_rate: sample_rate.max(1),
            fallback_channels: channels.max(1),
        }
    }

    fn with_mapping<R>(&self, f: impl FnOnce(&SharedApoMapping) -> R) -> Option<R> {
        let mut guard = self.mapping.lock().unwrap_or_else(|p| p.into_inner());
        if guard.is_none() {
            let mut last = self.last_attempt.lock().unwrap_or_else(|p| p.into_inner());
            let now = Instant::now();
            let should_try = last
                .map(|prev| now.saturating_duration_since(prev) >= Duration::from_millis(250))
                .unwrap_or(true);
            if should_try {
                *last = Some(now);
                *guard = SharedApoMapping::open(&self.primary_name)
                    .ok()
                    .or_else(|| SharedApoMapping::open(&self.fallback_name).ok());
            }
        }
        guard.as_ref().map(f)
    }
}

impl MicInjectionSink for LazyWindowsApoSink {
    fn mode(&self) -> MicInjectionMode {
        MicInjectionMode::WindowsApo {
            mapping_name: self.primary_name.clone(),
        }
    }

    fn sample_rate(&self) -> u32 {
        self.with_mapping(|m| m.header().sample_rate().max(1))
            .unwrap_or(self.fallback_rate)
    }

    fn channels(&self) -> u16 {
        self.with_mapping(|m| m.header().channels().max(1))
            .unwrap_or(self.fallback_channels)
    }

    fn update_control(&self, control: MicControlState) {
        self.with_mapping(|mapping| {
            let header = mapping.header();
            let was_active = header.is_active();
            header.set_block_voice(control.block_voice);
            header.set_mic_amp_db(control.mic_amp_db);
            header.set_sound_gain(control.sound_gain);
            header.set_active(control.active);
            if was_active != control.active {
                header.bump_sequence();
            }
        });
    }

    fn push_interleaved(&self, samples: &[f32], sample_rate: u32, channels: u16) -> usize {
        if samples.is_empty() || sample_rate == 0 || channels == 0 {
            return 0;
        }
        self.with_mapping(|mapping| {
            let target_rate = mapping.header().sample_rate().max(1);
            let target_channels = mapping.header().channels().max(1);
            let rate_converted: std::borrow::Cow<'_, [f32]> = if sample_rate == target_rate {
                std::borrow::Cow::Borrowed(samples)
            } else {
                std::borrow::Cow::Owned(resample_interleaved(
                    samples,
                    channels,
                    sample_rate,
                    target_rate,
                ))
            };
            let channel_converted: std::borrow::Cow<'_, [f32]> = if channels == target_channels {
                rate_converted
            } else {
                std::borrow::Cow::Owned(convert_channels_interleaved(
                    &rate_converted,
                    channels,
                    target_channels,
                ))
            };
            mapping.push_samples(&channel_converted)
        })
        .unwrap_or(0)
    }

    fn deactivate(&self) {
        if let Ok(guard) = self.mapping.lock()
            && let Some(mapping) = guard.as_ref()
        {
            let header = mapping.header();
            if header.is_active() {
                header.set_active(false);
                header.bump_sequence();
            }
        }
    }
}

/// Inert CPAL/WASAPI fallback sink used when the Windows APO is unavailable or on non-Windows.
#[derive(Debug, Clone)]
pub struct FallbackMicSink {
    reason: String,
    sample_rate: u32,
    channels: u16,
}

impl FallbackMicSink {
    pub fn new(reason: impl Into<String>, sample_rate: u32, channels: u16) -> Self {
        Self {
            reason: reason.into(),
            sample_rate: sample_rate.max(1),
            channels: channels.max(1),
        }
    }

    pub fn reason(&self) -> &str {
        &self.reason
    }
}

impl MicInjectionSink for FallbackMicSink {
    fn mode(&self) -> MicInjectionMode {
        MicInjectionMode::FallbackCpal {
            reason: self.reason.clone(),
        }
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn update_control(&self, _control: MicControlState) {}

    fn push_interleaved(&self, _samples: &[f32], _sample_rate: u32, _channels: u16) -> usize {
        0
    }

    fn deactivate(&self) {}
}

/// Extracts a braced Windows endpoint GUID (`{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}`)
/// from a WASAPI/CPAL device ID string if present.
///
/// Handles both bare GUIDs (`{0cf4c9e2-...}`) and WASAPI MMDevice IDs such as
/// `{0.0.1.00000000}.{0cf4c9e2-514c-4388-9a40-f309900b673d}:input`.
pub fn extract_windows_endpoint_guid(device_id: &str) -> Option<String> {
    let bytes = device_id.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{'
            && i + 38 <= bytes.len()
            && bytes[i + 37] == b'}'
        {
            let candidate = &device_id[i + 1..i + 37];
            if is_guid_body(candidate) {
                return Some(format!("{{{candidate}}}"));
            }
        }
        i += 1;
    }
    None
}

fn is_guid_body(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (idx, &ch) in b.iter().enumerate() {
        let is_dash = matches!(idx, 8 | 13 | 18 | 23);
        if is_dash {
            if ch != b'-' {
                return false;
            }
        } else if !ch.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

/// Selects the Windows APO shared-memory sink when available, or falls back cleanly
/// to [`FallbackMicSink`] when the APO is not registered, inaccessible, or on non-Windows.
pub fn create_windows_apo_sink_or_fallback(
    input_device: Option<&str>,
    sample_rate: u32,
    channels: u16,
    allow_fallback: bool,
) -> Result<Arc<dyn MicInjectionSink>, AudioError> {
    let endpoint_guid = input_device.and_then(extract_windows_endpoint_guid);
    create_windows_apo_sink_with_probe(
        endpoint_guid.as_deref(),
        sample_rate,
        channels,
        allow_fallback,
        is_apo_registered_on_system(),
    )
}

/// Testable version of [`create_windows_apo_sink_or_fallback`] accepting an explicit
/// `apo_registered` probe result.
pub fn create_windows_apo_sink_with_probe(
    endpoint_guid: Option<&str>,
    sample_rate: u32,
    channels: u16,
    allow_fallback: bool,
    apo_registered: bool,
) -> Result<Arc<dyn MicInjectionSink>, AudioError> {
    #[cfg(not(windows))]
    {
        let _ = (endpoint_guid, apo_registered);
        if allow_fallback {
            return Ok(Arc::new(FallbackMicSink::new(
                "Windows APO is only available on Windows",
                sample_rate,
                channels,
            )));
        }
        Err(AudioError::Backend(
            "Windows APO is only available on Windows".into(),
        ))
    }
    #[cfg(windows)]
    {
        if !apo_registered {
            let reason = "DeckPad Windows APO is not registered; using CPAL/WASAPI fallback";
            if allow_fallback {
                return Ok(Arc::new(FallbackMicSink::new(reason, sample_rate, channels)));
            }
            return Err(AudioError::Backend(reason.into()));
        }
        match WindowsApoSink::for_endpoint(endpoint_guid, sample_rate, channels) {
            Ok(sink) => Ok(Arc::new(sink)),
            Err(_) => {
                // Non-elevated user-session daemons cannot create `Global\` mappings,
                // or `audiodg.exe` has not locked the capture endpoint yet. Keep a
                // lazy-attaching APO sink armed so audio streams the instant an app
                // opens the microphone.
                Ok(Arc::new(LazyWindowsApoSink::new(
                    endpoint_guid,
                    sample_rate,
                    channels,
                )))
            }
        }
    }
}

/// Renders one block from `engine` with silent local mic input and forwards any
/// mic-routed playback PCM + control flags into `sink`.
///
/// Returns `(rendered_frames, pushed_samples)`.
pub fn render_and_push_to_mic_sink(
    engine: &mut PlaybackEngine,
    sink: &dyn MicInjectionSink,
    frames: usize,
) -> (usize, usize) {
    let (engine_rate, engine_channels, block_voice, mic_amp_db) = {
        let cfg = engine.config();
        (
            cfg.sample_rate.max(1),
            cfg.channels.max(1),
            cfg.block_voice,
            cfg.mic_amp_db,
        )
    };
    let channels_usize = usize::from(engine_channels);
    let samples_needed = frames.saturating_mul(channels_usize);
    if samples_needed == 0 {
        return (0, 0);
    }
    let was_mic_active = engine.has_mic_routed_voice();
    let mic_in = vec![0.0f32; samples_needed];
    let mut mic_out = vec![0.0f32; samples_needed];
    let mut speaker_out = vec![0.0f32; samples_needed];
    let rendered = engine.render_block(&mic_in, &mut mic_out, &mut speaker_out);
    if was_mic_active {
        sink.update_control(MicControlState {
            active: true,
            block_voice,
            mic_amp_db,
            sound_gain: 1.0,
        });
        let pushed = sink.push_interleaved(
            &mic_out[..rendered * channels_usize],
            engine_rate,
            engine_channels,
        );
        (rendered, pushed)
    } else {
        sink.deactivate();
        (rendered, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::{PlaybackConfig, PlaybackMode, RoutingTarget, SoundClip};
    use deckpad_win_apo::{ApoProcessor, BufferFlag};
    use std::process;
    use std::sync::atomic::{AtomicU32, Ordering};

    static NEXT_TEST_ID: AtomicU32 = AtomicU32::new(0);

    fn unique_mapping_name() -> String {
        let id = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
        format!("Local\\DeckPadAudioApoSinkTest_{}_{}", process::id(), id)
    }

    fn approx(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-5, "expected {b}, got {a}");
    }

    #[test]
    fn extracts_windows_endpoint_guid_from_wasapi_ids() {
        assert_eq!(
            extract_windows_endpoint_guid(
                "{0.0.1.00000000}.{0cf4c9e2-514c-4388-9a40-f309900b673d}:input"
            ),
            Some("{0cf4c9e2-514c-4388-9a40-f309900b673d}".to_string())
        );
        assert_eq!(
            extract_windows_endpoint_guid("{A7E4C2D9-3B58-4F16-8D2A-6C9E1F5B7A30}"),
            Some("{A7E4C2D9-3B58-4F16-8D2A-6C9E1F5B7A30}".to_string())
        );
        assert_eq!(extract_windows_endpoint_guid("Microphone (USB Audio)"), None);
        assert_eq!(extract_windows_endpoint_guid("{not-a-guid}"), None);
    }

    #[test]
    fn windows_apo_sink_streams_mic_routed_pcm_to_apo_processor() {
        let mapping_name = unique_mapping_name();
        let sink = WindowsApoSink::create(&mapping_name, 48_000, 2, 1024).unwrap();
        assert_eq!(
            sink.mode(),
            MicInjectionMode::WindowsApo {
                mapping_name: mapping_name.clone()
            }
        );
        assert!(sink.mode().is_apo());

        // Consumer side (simulating audiodg.exe opening the named mapping).
        let consumer = SharedApoMapping::open(&mapping_name).unwrap();
        let processor = ApoProcessor::new(48_000, 2).unwrap();

        let mut engine = PlaybackEngine::new(PlaybackConfig::default());
        let clip = SoundClip::stereo_interleaved(vec![0.25, -0.25, 0.5, -0.5], 48_000);
        engine
            .play(
                clip,
                PlaybackMode::StopPrevious,
                RoutingTarget::MicAndSpeakers,
                false,
            )
            .unwrap();

        let (rendered, pushed) = render_and_push_to_mic_sink(&mut engine, &sink, 2);
        assert_eq!(rendered, 2);
        assert_eq!(pushed, 4);
        assert!(consumer.header().is_active());
        assert!(!consumer.header().is_block_voice());

        // APO mixes live mic input with the injected soundboard audio.
        let mic_in = [0.1_f32, 0.1, 0.2, -0.1];
        let mut out = [0.0_f32; 4];
        let flag = consumer.process_block(&processor, BufferFlag::Valid, &mic_in, &mut out, 2);
        assert_eq!(flag, BufferFlag::Valid);
        approx(out[0], 0.35);
        approx(out[1], -0.15);
        approx(out[2], 0.7);
        approx(out[3], -0.6);

        // Next block is stopped -> sink deactivates and APO passes mic through cleanly.
        let (_, pushed_after) = render_and_push_to_mic_sink(&mut engine, &sink, 2);
        assert_eq!(pushed_after, 0);
        assert!(!consumer.header().is_active());
        let flag = consumer.process_block(&processor, BufferFlag::Valid, &mic_in, &mut out, 2);
        assert_eq!(flag, BufferFlag::Valid);
        assert_eq!(out, mic_in);
    }

    #[test]
    fn speakers_only_routing_does_not_stream_into_apo_ring() {
        let mapping_name = unique_mapping_name();
        let sink = WindowsApoSink::create(&mapping_name, 48_000, 2, 1024).unwrap();
        let consumer = SharedApoMapping::open(&mapping_name).unwrap();

        let mut engine = PlaybackEngine::new(PlaybackConfig::default());
        let clip = SoundClip::stereo_interleaved(vec![0.4; 8], 48_000);
        engine
            .play(
                clip,
                PlaybackMode::StopPrevious,
                RoutingTarget::SpeakersOnly,
                false,
            )
            .unwrap();

        let (rendered, pushed) = render_and_push_to_mic_sink(&mut engine, &sink, 4);
        assert_eq!(rendered, 4);
        assert_eq!(pushed, 0);
        assert!(!consumer.header().is_active());
        assert_eq!(consumer.ring().unwrap().available_samples(), 0);
    }

    #[test]
    fn mic_only_with_block_voice_replaces_mic_in_apo() {
        let mapping_name = unique_mapping_name();
        let sink = WindowsApoSink::create(&mapping_name, 48_000, 1, 1024).unwrap();
        let consumer = SharedApoMapping::open(&mapping_name).unwrap();
        let processor = ApoProcessor::new(48_000, 1).unwrap();

        let mut cfg = PlaybackConfig::mono(48_000);
        cfg.block_voice = true;
        let mut engine = PlaybackEngine::new(cfg);
        let clip = SoundClip::mono(vec![0.3, -0.4, 0.2, 0.1], 48_000);
        engine
            .play(
                clip,
                PlaybackMode::StopPrevious,
                RoutingTarget::MicOnly,
                false,
            )
            .unwrap();

        let (rendered, pushed) = render_and_push_to_mic_sink(&mut engine, &sink, 4);
        assert_eq!(rendered, 4);
        assert_eq!(pushed, 4);
        assert!(consumer.header().is_active());
        assert!(consumer.header().is_block_voice());

        let mic_in = [0.8_f32; 4];
        let mut out = [0.0_f32; 4];
        let flag = consumer.process_block(&processor, BufferFlag::Valid, &mic_in, &mut out, 4);
        assert_eq!(flag, BufferFlag::Valid);
        approx(out[0], 0.3);
        approx(out[1], -0.4);
        approx(out[2], 0.2);
        approx(out[3], 0.1);
    }

    #[test]
    fn apo_sink_converts_channel_count_and_sample_rate_when_mismatched() {
        let mapping_name = unique_mapping_name();
        // Mapping is mono 48 kHz, producer pushes stereo 48 kHz.
        let sink = WindowsApoSink::create(&mapping_name, 48_000, 1, 1024).unwrap();
        let consumer = SharedApoMapping::open(&mapping_name).unwrap();

        let pushed = sink.push_interleaved(&[0.2, 0.6, -0.4, 0.0], 48_000, 2);
        assert_eq!(pushed, 2);
        let mut out = [0.0_f32; 2];
        assert_eq!(consumer.ring().unwrap().pop_samples(&mut out), 2);
        approx(out[0], 0.4);
        approx(out[1], -0.2);
    }

    #[test]
    fn fallback_sink_used_when_apo_not_registered_or_rejected() {
        let sink = create_windows_apo_sink_with_probe(None, 48_000, 2, true, false).unwrap();
        assert!(!sink.mode().is_apo());
        assert!(matches!(sink.mode(), MicInjectionMode::FallbackCpal { .. }));
        assert_eq!(sink.push_interleaved(&[0.5, 0.5], 48_000, 2), 0);

        let err = create_windows_apo_sink_with_probe(None, 48_000, 2, false, false)
            .err()
            .expect("must fail when fallback is disallowed and APO is unregistered");
        assert!(matches!(err, AudioError::Backend(_)));
    }
}
