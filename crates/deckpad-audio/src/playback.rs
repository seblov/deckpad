//! Playback state machine, routing, PTT timing, and frame rendering.
//!
//! Implements the DeckPad playback model described in `docs/re/dsp-normalization.md` and
//! `docs/architecture.md`. `Overlap` and `Queue` are DeckPad extensions beyond Soundpad's
//! single-stream default; `StopPrevious` matches Soundpad (one active stream per output).

use std::collections::VecDeque;

pub use deckpad_core::sound::{PlaybackMode, RoutingTarget};
use thiserror::Error;

use crate::dsp::{PTT_DELAY_MS_MAX, SoftLimiter, mic_amp_linear, mix_voice_sample};

/// Playback status values matching Soundpad's `GetPlayStatus` codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum PlaybackStatus {
    #[default]
    Stopped = 0,
    Playing = 1,
    Paused = 2,
    Seeking = 3,
}

impl PlaybackStatus {
    /// Numeric status code (0 = Stopped, 1 = Playing, 2 = Paused, 3 = Seeking).
    pub fn code(self) -> u8 {
        self as u8
    }

    /// Soundpad status string (`STOPPED`, `PLAYING`, `PAUSED`, `SEEKING`).
    pub fn as_str(self) -> &'static str {
        match self {
            PlaybackStatus::Stopped => "STOPPED",
            PlaybackStatus::Playing => "PLAYING",
            PlaybackStatus::Paused => "PAUSED",
            PlaybackStatus::Seeking => "SEEKING",
        }
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PlaybackError {
    #[error("sound clip has no channels")]
    ZeroChannels,
    #[error("sound clip has no frames")]
    EmptyClip,
    #[error("clip has {clip} channels, engine expects {expected}")]
    ChannelMismatch { clip: u16, expected: u16 },
    #[error("clip sample rate {clip} Hz does not match engine {expected} Hz")]
    SampleRateMismatch { clip: u32, expected: u32 },
}

/// Decoded float PCM clip in interleaved layout at the engine's sample rate/channels.
#[derive(Debug, Clone, PartialEq)]
pub struct SoundClip {
    pub samples: Vec<f32>,
    pub channels: u16,
    pub sample_rate: u32,
}

impl SoundClip {
    pub fn new(samples: Vec<f32>, channels: u16, sample_rate: u32) -> Self {
        Self {
            samples,
            channels,
            sample_rate,
        }
    }

    pub fn mono(samples: Vec<f32>, sample_rate: u32) -> Self {
        Self::new(samples, 1, sample_rate)
    }

    pub fn stereo_interleaved(samples: Vec<f32>, sample_rate: u32) -> Self {
        Self::new(samples, 2, sample_rate)
    }

    pub fn frames(&self) -> usize {
        let channels = self.channels as usize;
        self.samples.len().checked_div(channels).unwrap_or(0)
    }

    pub fn duration_ms(&self) -> u64 {
        let frames = self.frames() as u64;
        frames.saturating_mul(1000) / u64::from(self.sample_rate.max(1))
    }
}

/// Whether `routing` sends sound to the microphone injection path.
#[inline]
pub fn routes_mic(routing: RoutingTarget) -> bool {
    matches!(routing, RoutingTarget::MicAndSpeakers | RoutingTarget::MicOnly)
}

/// Whether `routing` sends sound to the local speaker monitor path.
#[inline]
pub fn routes_speakers(routing: RoutingTarget) -> bool {
    matches!(
        routing,
        RoutingTarget::MicAndSpeakers | RoutingTarget::SpeakersOnly
    )
}

/// PTT delay in milliseconds for a play request: mic route only, clamped to 0..=5000 ms.
/// Speakers-only playback is never delayed.
#[inline]
pub fn ptt_delay_ms_for_routing(routing: RoutingTarget, ptt_delay_ms: u32) -> u32 {
    if routes_mic(routing) {
        ptt_delay_ms.min(PTT_DELAY_MS_MAX)
    } else {
        0
    }
}

/// Engine configuration (matches the Soundpad preference names/ranges).
#[derive(Debug, Clone, PartialEq)]
pub struct PlaybackConfig {
    pub sample_rate: u32,
    pub channels: u16,
    /// Local speaker monitor volume fraction (Soundpad `playVolume / 100`).
    pub monitor_volume: f32,
    /// APO microphone amplification in dB (clamped to 30 dB when applied).
    pub mic_amp_db: f32,
    /// `filterBlockVoice`: mute the microphone while a mic-routed sound plays.
    pub block_voice: bool,
    /// Microphone ducking factor in [0, 1] while a sound plays (1 = no ducking).
    pub ducking: f32,
    /// Push-to-talk delay in milliseconds (mic route only, clamped to 0..=5000).
    pub ptt_delay_ms: u32,
    /// Allow resuming a paused sound through a different routing target.
    pub resume_in_another_play_mode: bool,
    /// `autoStopByHotkey`: hotkey-triggered sounds ignore loop/queue at natural end.
    pub auto_stop_by_hotkey: bool,
    /// Optional soft-clipping ceiling (DeckPad addition; `None` matches Soundpad's no limiter).
    pub ceiling: Option<f32>,
}

impl Default for PlaybackConfig {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 2,
            monitor_volume: 1.0,
            mic_amp_db: 0.0,
            block_voice: false,
            ducking: 1.0,
            ptt_delay_ms: 0,
            resume_in_another_play_mode: false,
            auto_stop_by_hotkey: true,
            ceiling: None,
        }
    }
}

impl PlaybackConfig {
    pub fn mono(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            channels: 1,
            ..Self::default()
        }
    }

    fn normalized(mut self) -> Self {
        self.sample_rate = self.sample_rate.max(1);
        self.channels = self.channels.max(1);
        self.ptt_delay_ms = self.ptt_delay_ms.min(PTT_DELAY_MS_MAX);
        self
    }
}

#[derive(Debug, Clone)]
struct PendingPlayback {
    clip: SoundClip,
    mode: PlaybackMode,
    routing: RoutingTarget,
    hotkey: bool,
}

#[derive(Debug, Clone)]
struct Voice {
    clip: SoundClip,
    mode: PlaybackMode,
    routing: RoutingTarget,
    hotkey: bool,
    /// Timeline position in frames. Timeline length is `delay_frames + total_frames`:
    /// speakers play at `position < total_frames`, mic plays at
    /// `delay_frames <= position < delay_frames + total_frames`.
    position: usize,
    total_frames: usize,
    delay_frames: usize,
}

impl Voice {
    fn timeline_len(&self) -> usize {
        self.delay_frames + self.total_frames
    }
}

/// Playback state machine with a frame renderer into separate mic-inject and speaker-monitor
/// interleaved float32 buffers.
#[derive(Debug, Clone)]
pub struct PlaybackEngine {
    config: PlaybackConfig,
    status: PlaybackStatus,
    voices: Vec<Voice>,
    queue: VecDeque<PendingPlayback>,
}

impl PlaybackEngine {
    pub fn new(config: PlaybackConfig) -> Self {
        Self {
            config: config.normalized(),
            status: PlaybackStatus::Stopped,
            voices: Vec::new(),
            queue: VecDeque::new(),
        }
    }

    pub fn config(&self) -> &PlaybackConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut PlaybackConfig {
        &mut self.config
    }

    pub fn status(&self) -> PlaybackStatus {
        self.status
    }

    pub fn active_voice_count(&self) -> usize {
        self.voices.len()
    }

    pub fn queued_count(&self) -> usize {
        self.queue.len()
    }

    pub fn current_routing(&self) -> Option<RoutingTarget> {
        self.voices.last().map(|voice| voice.routing)
    }

    fn validate_clip(&self, clip: &SoundClip) -> Result<(), PlaybackError> {
        if clip.channels == 0 {
            return Err(PlaybackError::ZeroChannels);
        }
        if clip.frames() == 0 {
            return Err(PlaybackError::EmptyClip);
        }
        let expected_channels = self.config.channels.max(1);
        if clip.channels != expected_channels {
            return Err(PlaybackError::ChannelMismatch {
                clip: clip.channels,
                expected: expected_channels,
            });
        }
        let expected_rate = self.config.sample_rate.max(1);
        if clip.sample_rate != expected_rate {
            return Err(PlaybackError::SampleRateMismatch {
                clip: clip.sample_rate,
                expected: expected_rate,
            });
        }
        Ok(())
    }

    fn start_voice(
        &mut self,
        clip: SoundClip,
        mode: PlaybackMode,
        routing: RoutingTarget,
        hotkey: bool,
    ) {
        let sample_rate = u64::from(self.config.sample_rate.max(1));
        let delay_ms = u64::from(ptt_delay_ms_for_routing(routing, self.config.ptt_delay_ms));
        let delay_frames = (delay_ms * sample_rate / 1000) as usize;
        let total_frames = clip.frames();
        self.voices.push(Voice {
            clip,
            mode,
            routing,
            hotkey,
            position: 0,
            total_frames,
            delay_frames,
        });
        self.status = PlaybackStatus::Playing;
    }

    /// Start or queue a sound according to `mode`.
    ///
    /// - `StopPrevious`: stops all current playback (and clears the queue) and starts `clip`.
    /// - `Loop`: stops current playback and loops `clip` until stopped or auto-stopped.
    /// - `Overlap`: adds `clip` as an additional voice mixed with any active voices.
    /// - `Queue`: appends `clip` after the current playback; starts immediately when idle.
    pub fn play(
        &mut self,
        clip: SoundClip,
        mode: PlaybackMode,
        routing: RoutingTarget,
        hotkey: bool,
    ) -> Result<(), PlaybackError> {
        self.validate_clip(&clip)?;
        match mode {
            PlaybackMode::StopPrevious | PlaybackMode::Loop => {
                self.voices.clear();
                self.queue.clear();
                self.start_voice(clip, mode, routing, hotkey);
            }
            PlaybackMode::Overlap => {
                self.start_voice(clip, mode, routing, hotkey);
            }
            PlaybackMode::Queue => {
                if self.voices.is_empty() || self.status == PlaybackStatus::Stopped {
                    self.start_voice(clip, mode, routing, hotkey);
                } else {
                    self.queue.push_back(PendingPlayback {
                        clip,
                        mode,
                        routing,
                        hotkey,
                    });
                }
            }
        }
        Ok(())
    }

    /// Stop all playback and clear the queue.
    pub fn stop(&mut self) {
        self.voices.clear();
        self.queue.clear();
        self.status = PlaybackStatus::Stopped;
    }

    /// Pause active playback. Returns `true` if the state changed to `Paused`.
    pub fn pause(&mut self) -> bool {
        if self.voices.is_empty() {
            return false;
        }
        match self.status {
            PlaybackStatus::Playing | PlaybackStatus::Seeking => {
                self.status = PlaybackStatus::Paused;
                true
            }
            PlaybackStatus::Paused | PlaybackStatus::Stopped => false,
        }
    }

    /// Resume paused playback with its current routing.
    pub fn resume(&mut self) -> bool {
        if self.status == PlaybackStatus::Paused && !self.voices.is_empty() {
            self.status = PlaybackStatus::Playing;
            true
        } else {
            false
        }
    }

    /// Resume paused playback, optionally switching routing when
    /// `resume_in_another_play_mode` is enabled. Returns `false` (state unchanged) when the
    /// routing change is not permitted or nothing is paused.
    pub fn resume_with_routing(&mut self, routing: RoutingTarget) -> bool {
        if self.status != PlaybackStatus::Paused || self.voices.is_empty() {
            return false;
        }
        let current = self
            .voices
            .last()
            .map_or(routing, |voice| voice.routing);
        if routing != current && !self.config.resume_in_another_play_mode {
            return false;
        }
        for voice in &mut self.voices {
            voice.routing = routing;
        }
        self.status = PlaybackStatus::Playing;
        true
    }

    /// Toggle between playing and paused (status 1 <-> 2).
    pub fn toggle_pause(&mut self) -> PlaybackStatus {
        if self.status == PlaybackStatus::Paused {
            self.resume();
        } else {
            self.pause();
        }
        self.status
    }

    /// Absolute seek in milliseconds. While playing this enters the transient `Seeking`
    /// state, which resolves back to `Playing` on the next `render_block`. Seeking while
    /// paused updates the position and stays `Paused`.
    pub fn seek_ms(&mut self, position_ms: u64) -> PlaybackStatus {
        if self.status == PlaybackStatus::Stopped || self.voices.is_empty() {
            return self.status;
        }
        let sample_rate = u128::from(self.config.sample_rate.max(1));
        let target = (u128::from(position_ms) * sample_rate / 1000) as usize;
        for voice in &mut self.voices {
            voice.position = target.min(voice.total_frames);
        }
        if matches!(
            self.status,
            PlaybackStatus::Playing | PlaybackStatus::Seeking
        ) {
            self.status = PlaybackStatus::Seeking;
        }
        self.status
    }

    /// Relative seek in milliseconds (positive forward, negative backward).
    pub fn jump_ms(&mut self, delta_ms: i64) -> PlaybackStatus {
        if self.status == PlaybackStatus::Stopped {
            return PlaybackStatus::Stopped;
        }
        let current = self.position_ms() as i64;
        let target = current.saturating_add(delta_ms).max(0) as u64;
        self.seek_ms(target)
    }

    /// Playback position in milliseconds of the current (most recently started) voice.
    pub fn position_ms(&self) -> u64 {
        let Some(voice) = self.voices.last() else {
            return 0;
        };
        let sample_rate = u128::from(self.config.sample_rate.max(1));
        let frames = voice.position.min(voice.total_frames) as u128;
        (frames * 1000 / sample_rate) as u64
    }

    /// Duration in milliseconds of the current (most recently started) voice.
    pub fn duration_ms(&self) -> u64 {
        let Some(voice) = self.voices.last() else {
            return 0;
        };
        let sample_rate = u128::from(self.config.sample_rate.max(1));
        (voice.total_frames as u128 * 1000 / sample_rate) as u64
    }

    /// Whether automatic PTT should hold the key down: a mic-routed playback has not
    /// reached `Stopped` (includes PTT/karaoke delay, queue/repeat continuations, and pause).
    pub fn ptt_active(&self) -> bool {
        self.status != PlaybackStatus::Stopped
            && self.voices.iter().any(|voice| routes_mic(voice.routing))
    }

    /// Whether the engine is actively playing (not paused/stopped) with at least one
    /// voice routed to the microphone (`MicOnly` or `MicAndSpeakers`).
    pub fn has_mic_routed_voice(&self) -> bool {
        matches!(self.status, PlaybackStatus::Playing | PlaybackStatus::Seeking)
            && self.voices.iter().any(|voice| routes_mic(voice.routing))
    }

    /// Remaining PTT delay in milliseconds before mic injection starts for mic-routed voices.
    pub fn ptt_delay_remaining_ms(&self) -> u32 {
        if self.status == PlaybackStatus::Stopped {
            return 0;
        }
        let sample_rate = u64::from(self.config.sample_rate.max(1));
        let mut remaining_frames = 0usize;
        for voice in &self.voices {
            if routes_mic(voice.routing) && voice.position < voice.delay_frames {
                remaining_frames = remaining_frames.max(voice.delay_frames - voice.position);
            }
        }
        if remaining_frames == 0 {
            return 0;
        }
        let frames = remaining_frames as u64;
        ((frames * 1000).div_ceil(sample_rate)) as u32
    }

    fn resolve_finished_voices(&mut self) {
        if self.status != PlaybackStatus::Playing {
            return;
        }
        let mut i = 0;
        while i < self.voices.len() {
            if self.voices[i].position < self.voices[i].timeline_len() {
                i += 1;
                continue;
            }
            let mode = self.voices[i].mode;
            let auto_stop = self.voices[i].hotkey && self.config.auto_stop_by_hotkey;
            if mode == PlaybackMode::Loop && !auto_stop {
                self.voices[i].position = 0;
                i += 1;
            } else {
                self.voices.remove(i);
                if auto_stop {
                    self.queue.clear();
                }
            }
        }
        if self.voices.is_empty() {
            if let Some(next) = self.queue.pop_front() {
                self.start_voice(next.clip, next.mode, next.routing, next.hotkey);
            } else {
                self.status = PlaybackStatus::Stopped;
            }
        }
    }

    fn apply_ceiling(&self, mic_out: &mut [f32], speaker_out: &mut [f32]) {
        if let Some(ceiling) = self.config.ceiling {
            let limiter = SoftLimiter::new(ceiling);
            limiter.process_buffer(mic_out);
            limiter.process_buffer(speaker_out);
        }
    }

    /// Render `frames = mic_input.len() / channels` interleaved frames into separate
    /// mic-inject and speaker-monitor buffers.
    ///
    /// - Speaker monitor: sum of speaker-routed sound voices times `monitor_volume`.
    /// - Mic injection: APO-style mix of `mic_input` with mic-routed sound voices
    ///   (`block_voice` replaces the mic while sound is active; PTT delay holds mic sound
    ///   back while speakers start immediately).
    /// - When paused/stopped, the mic passes through at `mic_amp` and speakers are silent.
    ///
    /// Returns the number of frames rendered (limited by the shortest slice).
    pub fn render_block(
        &mut self,
        mic_input: &[f32],
        mic_out: &mut [f32],
        speaker_out: &mut [f32],
    ) -> usize {
        let channels = self.config.channels.max(1) as usize;
        let frames = (mic_input.len() / channels)
            .min(mic_out.len() / channels)
            .min(speaker_out.len() / channels);
        if frames == 0 {
            return 0;
        }
        let sample_count = frames * channels;
        mic_out[..sample_count].fill(0.0);
        speaker_out[..sample_count].fill(0.0);

        if self.status == PlaybackStatus::Seeking {
            self.status = PlaybackStatus::Playing;
        }

        if self.status != PlaybackStatus::Playing {
            let mic_amp = mic_amp_linear(self.config.mic_amp_db);
            for frame in 0..frames {
                let base = frame * channels;
                for ch in 0..channels {
                    mic_out[base + ch] = mic_input[base + ch] * mic_amp;
                }
            }
            self.apply_ceiling(&mut mic_out[..sample_count], &mut speaker_out[..sample_count]);
            return frames;
        }

        for frame in 0..frames {
            self.resolve_finished_voices();
            let base = frame * channels;
            for ch in 0..channels {
                let mut mic_sound = 0.0_f32;
                let mut mic_sound_active = false;
                let mut speaker_sound = 0.0_f32;
                for voice in &self.voices {
                    if routes_mic(voice.routing) && voice.position >= voice.delay_frames {
                        let sound_frame = voice.position - voice.delay_frames;
                        if sound_frame < voice.total_frames {
                            mic_sound += voice.clip.samples[sound_frame * channels + ch];
                            mic_sound_active = true;
                        }
                    }
                    if routes_speakers(voice.routing) && voice.position < voice.total_frames {
                        speaker_sound += voice.clip.samples[voice.position * channels + ch];
                    }
                }
                mic_out[base + ch] = mix_voice_sample(
                    mic_input[base + ch],
                    if mic_sound_active {
                        Some(mic_sound)
                    } else {
                        None
                    },
                    self.config.mic_amp_db,
                    self.config.block_voice,
                    self.config.ducking,
                );
                speaker_out[base + ch] = speaker_sound * self.config.monitor_volume;
            }
            for voice in &mut self.voices {
                voice.position += 1;
            }
        }
        self.resolve_finished_voices();
        self.apply_ceiling(&mut mic_out[..sample_count], &mut speaker_out[..sample_count]);
        frames
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mono_engine() -> PlaybackEngine {
        PlaybackEngine::new(PlaybackConfig::mono(1000))
    }

    fn mono_clip(frames: usize, value: f32) -> SoundClip {
        SoundClip::mono(vec![value; frames], 1000)
    }

    fn render_mono(
        engine: &mut PlaybackEngine,
        mic: f32,
        frames: usize,
    ) -> (Vec<f32>, Vec<f32>) {
        let mic_in = vec![mic; frames];
        let mut mic_out = vec![0.0; frames];
        let mut speaker_out = vec![0.0; frames];
        let rendered = engine.render_block(&mic_in, &mut mic_out, &mut speaker_out);
        assert_eq!(rendered, frames);
        (mic_out, speaker_out)
    }

    #[test]
    fn initial_state_is_stopped() {
        let engine = mono_engine();
        assert_eq!(engine.status(), PlaybackStatus::Stopped);
        assert_eq!(engine.status().code(), 0);
        assert_eq!(engine.status().as_str(), "STOPPED");
        assert_eq!(engine.position_ms(), 0);
        assert_eq!(engine.duration_ms(), 0);
        assert!(!engine.ptt_active());
        assert_eq!(PlaybackStatus::Playing.code(), 1);
        assert_eq!(PlaybackStatus::Paused.code(), 2);
        assert_eq!(PlaybackStatus::Seeking.code(), 3);
        assert_eq!(PlaybackStatus::Playing.as_str(), "PLAYING");
        assert_eq!(PlaybackStatus::Paused.as_str(), "PAUSED");
        assert_eq!(PlaybackStatus::Seeking.as_str(), "SEEKING");
    }

    #[test]
    fn stop_previous_replaces_current_sound() {
        let mut engine = mono_engine();
        engine
            .play(mono_clip(10, 0.1), PlaybackMode::StopPrevious, RoutingTarget::MicAndSpeakers, false)
            .unwrap();
        let (_, spk) = render_mono(&mut engine, 0.0, 4);
        assert!(spk.iter().all(|&s| (s - 0.1).abs() < 1e-6));
        assert_eq!(engine.status(), PlaybackStatus::Playing);
        assert_eq!(engine.position_ms(), 4);

        engine
            .play(mono_clip(5, 0.2), PlaybackMode::StopPrevious, RoutingTarget::MicAndSpeakers, false)
            .unwrap();
        assert_eq!(engine.active_voice_count(), 1);
        assert_eq!(engine.position_ms(), 0);
        assert_eq!(engine.duration_ms(), 5);
        let (_, spk) = render_mono(&mut engine, 0.0, 3);
        assert!(spk.iter().all(|&s| (s - 0.2).abs() < 1e-6), "spk = {spk:?}");
        assert_eq!(engine.position_ms(), 3);
        let (_, spk) = render_mono(&mut engine, 0.0, 2);
        assert!(spk.iter().all(|&s| (s - 0.2).abs() < 1e-6));
        assert_eq!(engine.status(), PlaybackStatus::Stopped);
        assert_eq!(engine.position_ms(), 0);
    }

    #[test]
    fn overlap_mixes_adds_voices_and_keeps_longer_one() {
        let mut engine = mono_engine();
        engine
            .play(mono_clip(5, 0.1), PlaybackMode::StopPrevious, RoutingTarget::SpeakersOnly, false)
            .unwrap();
        engine
            .play(mono_clip(10, 0.2), PlaybackMode::Overlap, RoutingTarget::SpeakersOnly, false)
            .unwrap();
        assert_eq!(engine.active_voice_count(), 2);

        let (_, spk) = render_mono(&mut engine, 0.0, 5);
        assert!(spk.iter().all(|&s| (s - 0.3).abs() < 1e-6), "spk = {spk:?}");
        assert_eq!(engine.status(), PlaybackStatus::Playing);
        assert_eq!(engine.active_voice_count(), 1);
        assert_eq!(engine.position_ms(), 5);

        let (_, spk) = render_mono(&mut engine, 0.0, 5);
        assert!(spk.iter().all(|&s| (s - 0.2).abs() < 1e-6), "spk = {spk:?}");
        assert_eq!(engine.status(), PlaybackStatus::Stopped);
    }

    #[test]
    fn loop_restarts_at_natural_end_until_stopped() {
        let mut engine = mono_engine();
        engine
            .play(mono_clip(5, 0.1), PlaybackMode::Loop, RoutingTarget::SpeakersOnly, false)
            .unwrap();
        let (_, spk) = render_mono(&mut engine, 0.0, 12);
        assert!(spk.iter().all(|&s| (s - 0.1).abs() < 1e-6), "spk = {spk:?}");
        assert_eq!(engine.status(), PlaybackStatus::Playing);
        assert_eq!(engine.position_ms(), 2);

        engine.stop();
        assert_eq!(engine.status(), PlaybackStatus::Stopped);
        assert_eq!(engine.active_voice_count(), 0);
        let (_, spk) = render_mono(&mut engine, 0.0, 3);
        assert!(spk.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn queue_plays_items_in_order_and_starts_when_idle() {
        let mut engine = mono_engine();
        engine
            .play(mono_clip(5, 0.1), PlaybackMode::Queue, RoutingTarget::SpeakersOnly, false)
            .unwrap();
        assert_eq!(engine.status(), PlaybackStatus::Playing);
        assert_eq!(engine.queued_count(), 0);

        engine
            .play(mono_clip(5, 0.2), PlaybackMode::Queue, RoutingTarget::SpeakersOnly, false)
            .unwrap();
        engine
            .play(mono_clip(5, 0.3), PlaybackMode::Queue, RoutingTarget::SpeakersOnly, false)
            .unwrap();
        assert_eq!(engine.queued_count(), 2);
        assert_eq!(engine.duration_ms(), 5);

        let (_, spk) = render_mono(&mut engine, 0.0, 5);
        assert!(spk.iter().all(|&s| (s - 0.1).abs() < 1e-6), "spk = {spk:?}");
        assert_eq!(engine.status(), PlaybackStatus::Playing);
        assert_eq!(engine.queued_count(), 1);
        assert_eq!(engine.position_ms(), 0);

        let (_, spk) = render_mono(&mut engine, 0.0, 5);
        assert!(spk.iter().all(|&s| (s - 0.2).abs() < 1e-6), "spk = {spk:?}");
        assert_eq!(engine.queued_count(), 0);
        let (_, spk) = render_mono(&mut engine, 0.0, 5);
        assert!(spk.iter().all(|&s| (s - 0.3).abs() < 1e-6), "spk = {spk:?}");
        assert_eq!(engine.status(), PlaybackStatus::Stopped);
    }

    #[test]
    fn routing_controls_mic_injection_and_speaker_monitor() {
        let mut config = PlaybackConfig::mono(1000);
        config.monitor_volume = 0.5;
        let clip = || SoundClip::mono(vec![0.2, 0.2, 0.2], 1000);

        // MicOnly: mixed into mic path, speakers silent.
        let mut engine = PlaybackEngine::new(config.clone());
        engine
            .play(clip(), PlaybackMode::StopPrevious, RoutingTarget::MicOnly, false)
            .unwrap();
        let (mic, spk) = render_mono(&mut engine, 0.1, 3);
        assert!(mic.iter().all(|&s| (s - 0.3).abs() < 1e-6), "mic = {mic:?}");
        assert!(spk.iter().all(|&s| s == 0.0), "spk = {spk:?}");

        // SpeakersOnly: mic passthrough with amp, speakers volume-scaled.
        let mut engine = PlaybackEngine::new(config.clone());
        engine.config_mut().mic_amp_db = 6.0206; // x2
        engine
            .play(clip(), PlaybackMode::StopPrevious, RoutingTarget::SpeakersOnly, false)
            .unwrap();
        let (mic, spk) = render_mono(&mut engine, 0.1, 3);
        assert!(mic.iter().all(|&s| (s - 0.2).abs() < 1e-4), "mic = {mic:?}");
        assert!(spk.iter().all(|&s| (s - 0.1).abs() < 1e-6), "spk = {spk:?}");

        // MicAndSpeakers: both paths carry the sound.
        let mut engine = PlaybackEngine::new(config);
        engine
            .play(clip(), PlaybackMode::StopPrevious, RoutingTarget::MicAndSpeakers, false)
            .unwrap();
        let (mic, spk) = render_mono(&mut engine, 0.1, 3);
        assert!(mic.iter().all(|&s| (s - 0.3).abs() < 1e-6), "mic = {mic:?}");
        assert!(spk.iter().all(|&s| (s - 0.1).abs() < 1e-6), "spk = {spk:?}");
    }

    #[test]
    fn block_voice_replaces_mic_only_while_sound_active() {
        let mut config = PlaybackConfig::mono(1000);
        config.block_voice = true;
        let mut engine = PlaybackEngine::new(config);
        engine
            .play(mono_clip(2, 0.3), PlaybackMode::StopPrevious, RoutingTarget::MicOnly, false)
            .unwrap();
        let (mic, _) = render_mono(&mut engine, 0.5, 2);
        assert!(mic.iter().all(|&s| (s - 0.3).abs() < 1e-6), "mic = {mic:?}");
        assert_eq!(engine.status(), PlaybackStatus::Stopped);
        // Sound buffer exhausted: mic returns to normal passthrough.
        let (mic, _) = render_mono(&mut engine, 0.5, 2);
        assert!(mic.iter().all(|&s| (s - 0.5).abs() < 1e-6), "mic = {mic:?}");
    }

    #[test]
    fn ducking_scales_mic_while_sound_is_active() {
        let mut config = PlaybackConfig::mono(1000);
        config.ducking = 0.5;
        let mut engine = PlaybackEngine::new(config);
        engine
            .play(mono_clip(2, 0.3), PlaybackMode::StopPrevious, RoutingTarget::MicOnly, false)
            .unwrap();
        let (mic, _) = render_mono(&mut engine, 0.2, 2);
        // 0.2 * 1.0 * 0.5 + 0.3 = 0.4
        assert!(mic.iter().all(|&s| (s - 0.4).abs() < 1e-6), "mic = {mic:?}");
        let (mic, _) = render_mono(&mut engine, 0.2, 1);
        assert!((mic[0] - 0.2).abs() < 1e-6);
    }

    #[test]
    fn mic_amp_is_clamped_to_30_db() {
        let mut config = PlaybackConfig::mono(1000);
        config.mic_amp_db = 40.0;
        let mut engine = PlaybackEngine::new(config);
        engine
            .play(mono_clip(1, 0.0), PlaybackMode::StopPrevious, RoutingTarget::MicOnly, false)
            .unwrap();
        let (mic, _) = render_mono(&mut engine, 0.1, 1);
        let expected = 0.1 * crate::dsp::db_to_linear(30.0);
        assert!((mic[0] - expected).abs() < 1e-5, "mic = {mic:?}");
    }

    #[test]
    fn stereo_buffers_are_interleaved() {
        let config = PlaybackConfig {
            sample_rate: 1000,
            channels: 2,
            monitor_volume: 1.0,
            ..PlaybackConfig::default()
        };
        let mut engine = PlaybackEngine::new(config);
        let clip = SoundClip::stereo_interleaved(vec![0.1, -0.2, 0.3, -0.4], 1000);
        engine
            .play(clip, PlaybackMode::StopPrevious, RoutingTarget::MicAndSpeakers, false)
            .unwrap();
        let mic_in = [0.01, 0.02, 0.03, 0.04];
        let mut mic_out = [0.0; 4];
        let mut spk_out = [0.0; 4];
        assert_eq!(engine.render_block(&mic_in, &mut mic_out, &mut spk_out), 2);
        assert!((mic_out[0] - 0.11).abs() < 1e-6);
        assert!((mic_out[1] - (-0.18)).abs() < 1e-6);
        assert!((mic_out[2] - 0.33).abs() < 1e-6);
        assert!((mic_out[3] - (-0.36)).abs() < 1e-6);
        assert!((spk_out[0] - 0.1).abs() < 1e-6);
        assert!((spk_out[1] - (-0.2)).abs() < 1e-6);
        assert!((spk_out[2] - 0.3).abs() < 1e-6);
        assert!((spk_out[3] - (-0.4)).abs() < 1e-6);
        assert_eq!(engine.status(), PlaybackStatus::Stopped);
    }

    #[test]
    fn pause_resume_and_seek_transitions() {
        let mut engine = mono_engine();
        engine
            .play(mono_clip(10, 0.1), PlaybackMode::StopPrevious, RoutingTarget::MicAndSpeakers, false)
            .unwrap();
        let _ = render_mono(&mut engine, 0.0, 3);
        assert_eq!(engine.position_ms(), 3);

        assert!(engine.pause());
        assert_eq!(engine.status(), PlaybackStatus::Paused);
        assert!(!engine.pause());
        let (mic, spk) = render_mono(&mut engine, 0.25, 2);
        assert!(mic.iter().all(|&s| (s - 0.25).abs() < 1e-6));
        assert!(spk.iter().all(|&s| s == 0.0));
        assert_eq!(engine.position_ms(), 3);

        // Seeking while paused updates position and stays paused.
        assert_eq!(engine.seek_ms(5), PlaybackStatus::Paused);
        assert_eq!(engine.position_ms(), 5);
        let _ = render_mono(&mut engine, 0.0, 2);
        assert_eq!(engine.position_ms(), 5);

        assert!(engine.resume());
        assert_eq!(engine.status(), PlaybackStatus::Playing);
        assert!(!engine.resume());
        let (_, spk) = render_mono(&mut engine, 0.0, 2);
        assert!(spk.iter().all(|&s| (s - 0.1).abs() < 1e-6));
        assert_eq!(engine.position_ms(), 7);

        // Absolute seek enters transient Seeking, resolved by the next render.
        assert_eq!(engine.seek_ms(8), PlaybackStatus::Seeking);
        assert_eq!(engine.status(), PlaybackStatus::Seeking);
        assert_eq!(engine.position_ms(), 8);
        let (_, spk) = render_mono(&mut engine, 0.0, 1);
        assert_eq!(engine.status(), PlaybackStatus::Playing);
        assert_eq!(engine.position_ms(), 9);
        assert!((spk[0] - 0.1).abs() < 1e-6);

        // Relative jump backward.
        assert_eq!(engine.jump_ms(-4), PlaybackStatus::Seeking);
        assert_eq!(engine.position_ms(), 5);
        let _ = render_mono(&mut engine, 0.0, 1);
        assert_eq!(engine.status(), PlaybackStatus::Playing);
        assert_eq!(engine.position_ms(), 6);

        // Seeking past the end clamps to duration and finishes on next render.
        assert_eq!(engine.seek_ms(999), PlaybackStatus::Seeking);
        let _ = render_mono(&mut engine, 0.0, 1);
        assert_eq!(engine.status(), PlaybackStatus::Stopped);

        // Toggle pause and stopped no-ops.
        assert_eq!(engine.seek_ms(2), PlaybackStatus::Stopped);
        assert_eq!(engine.jump_ms(5), PlaybackStatus::Stopped);
        engine
            .play(mono_clip(4, 0.1), PlaybackMode::StopPrevious, RoutingTarget::MicOnly, false)
            .unwrap();
        assert_eq!(engine.toggle_pause(), PlaybackStatus::Paused);
        assert_eq!(engine.toggle_pause(), PlaybackStatus::Playing);
        engine.stop();
        assert!(!engine.pause());
        assert!(!engine.resume());
    }

    #[test]
    fn resume_in_another_play_mode_is_gated_by_config() {
        // Default: routing change on resume is refused.
        let mut engine = mono_engine();
        engine
            .play(mono_clip(4, 0.2), PlaybackMode::StopPrevious, RoutingTarget::MicOnly, false)
            .unwrap();
        let _ = render_mono(&mut engine, 0.0, 1);
        assert!(engine.pause());
        assert!(!engine.resume_with_routing(RoutingTarget::SpeakersOnly));
        assert_eq!(engine.status(), PlaybackStatus::Paused);
        assert_eq!(engine.current_routing(), Some(RoutingTarget::MicOnly));
        assert!(engine.resume());
        assert_eq!(engine.status(), PlaybackStatus::Playing);

        // Enabled: paused sound resumes through the new route.
        let mut config = PlaybackConfig::mono(1000);
        config.resume_in_another_play_mode = true;
        let mut engine = PlaybackEngine::new(config);
        engine
            .play(mono_clip(4, 0.2), PlaybackMode::StopPrevious, RoutingTarget::MicOnly, false)
            .unwrap();
        let _ = render_mono(&mut engine, 0.0, 1);
        assert!(engine.pause());
        assert!(engine.resume_with_routing(RoutingTarget::SpeakersOnly));
        assert_eq!(engine.status(), PlaybackStatus::Playing);
        assert_eq!(engine.current_routing(), Some(RoutingTarget::SpeakersOnly));
        let (mic, spk) = render_mono(&mut engine, 0.1, 3);
        assert!(mic.iter().all(|&s| (s - 0.1).abs() < 1e-6), "mic = {mic:?}");
        assert!(spk.iter().all(|&s| (s - 0.2).abs() < 1e-6), "spk = {spk:?}");
        assert_eq!(engine.status(), PlaybackStatus::Stopped);
        // Nothing paused for another resume.
        assert!(!engine.resume_with_routing(RoutingTarget::SpeakersOnly));
    }

    #[test]
    fn ptt_delay_holds_mic_while_speakers_start_immediately() {
        let mut config = PlaybackConfig::mono(1000);
        config.ptt_delay_ms = 3;
        let mut engine = PlaybackEngine::new(config);
        engine
            .play(mono_clip(5, 0.2), PlaybackMode::StopPrevious, RoutingTarget::MicAndSpeakers, false)
            .unwrap();
        assert!(engine.ptt_active());
        assert_eq!(engine.ptt_delay_remaining_ms(), 3);
        assert_eq!(engine.duration_ms(), 5);

        let (mic, spk) = render_mono(&mut engine, 0.0, 1);
        assert_eq!(spk[0], 0.2);
        assert_eq!(mic[0], 0.0);
        assert_eq!(engine.ptt_delay_remaining_ms(), 2);
        assert_eq!(engine.position_ms(), 1);

        let (mic, spk) = render_mono(&mut engine, 0.0, 2);
        assert!(spk.iter().all(|&s| (s - 0.2).abs() < 1e-6));
        assert!(mic.iter().all(|&s| s == 0.0));
        assert_eq!(engine.ptt_delay_remaining_ms(), 0);
        assert!(engine.ptt_active());

        let (mic, spk) = render_mono(&mut engine, 0.0, 5);
        // Speakers: sound positions 3..5 (2 frames), then silence.
        assert_eq!(spk, vec![0.2, 0.2, 0.0, 0.0, 0.0]);
        // Mic: sound positions 0..5 once the 3-frame delay has elapsed.
        assert!(mic.iter().all(|&s| (s - 0.2).abs() < 1e-6), "mic = {mic:?}");
        assert_eq!(engine.status(), PlaybackStatus::Stopped);
        assert!(!engine.ptt_active());
        assert_eq!(engine.ptt_delay_remaining_ms(), 0);
    }

    #[test]
    fn ptt_delay_does_not_apply_to_speakers_only_and_clamps() {
        let mut config = PlaybackConfig::mono(1000);
        config.ptt_delay_ms = 6000;
        let mut engine = PlaybackEngine::new(config.clone());
        // Roughly: 5000 ms at 1 kHz = 5000 frames of delay.
        engine
            .play(mono_clip(5, 0.2), PlaybackMode::StopPrevious, RoutingTarget::MicOnly, false)
            .unwrap();
        assert_eq!(engine.ptt_delay_remaining_ms(), 5000);
        engine.stop();

        engine
            .play(mono_clip(5, 0.2), PlaybackMode::StopPrevious, RoutingTarget::SpeakersOnly, false)
            .unwrap();
        assert!(!engine.ptt_active());
        assert_eq!(engine.ptt_delay_remaining_ms(), 0);
        let (mic, spk) = render_mono(&mut engine, 0.1, 5);
        assert!(spk.iter().all(|&s| (s - 0.2).abs() < 1e-6));
        assert!(mic.iter().all(|&s| (s - 0.1).abs() < 1e-6));

        assert_eq!(ptt_delay_ms_for_routing(RoutingTarget::MicOnly, 6000), 5000);
        assert_eq!(ptt_delay_ms_for_routing(RoutingTarget::MicAndSpeakers, 200), 200);
        assert_eq!(ptt_delay_ms_for_routing(RoutingTarget::SpeakersOnly, 6000), 0);
    }

    #[test]
    fn ptt_stays_active_through_pause_and_queue_until_stopped() {
        let mut engine = mono_engine();
        engine
            .play(mono_clip(3, 0.1), PlaybackMode::StopPrevious, RoutingTarget::MicOnly, false)
            .unwrap();
        engine
            .play(mono_clip(3, 0.2), PlaybackMode::Queue, RoutingTarget::MicOnly, false)
            .unwrap();
        assert!(engine.ptt_active());
        assert!(engine.pause());
        assert_eq!(engine.status(), PlaybackStatus::Paused);
        assert!(engine.ptt_active());
        assert!(engine.resume());
        let _ = render_mono(&mut engine, 0.0, 3);
        assert_eq!(engine.status(), PlaybackStatus::Playing);
        assert_eq!(engine.position_ms(), 0);
        assert!(engine.ptt_active());
        let _ = render_mono(&mut engine, 0.0, 3);
        assert_eq!(engine.status(), PlaybackStatus::Stopped);
        assert!(!engine.ptt_active());
    }

    #[test]
    fn hotkey_auto_stop_ignores_loop_and_queue() {
        let mut engine = mono_engine();
        engine
            .play(mono_clip(5, 0.1), PlaybackMode::Loop, RoutingTarget::SpeakersOnly, true)
            .unwrap();
        let (_, spk) = render_mono(&mut engine, 0.0, 5);
        assert!(spk.iter().all(|&s| (s - 0.1).abs() < 1e-6));
        assert_eq!(engine.status(), PlaybackStatus::Stopped);

        // A hotkey-triggered queued item stops and clears the rest of the queue.
        let mut engine = mono_engine();
        engine
            .play(mono_clip(5, 0.1), PlaybackMode::StopPrevious, RoutingTarget::SpeakersOnly, false)
            .unwrap();
        engine
            .play(mono_clip(3, 0.2), PlaybackMode::Queue, RoutingTarget::SpeakersOnly, true)
            .unwrap();
        engine
            .play(mono_clip(2, 0.3), PlaybackMode::Queue, RoutingTarget::SpeakersOnly, false)
            .unwrap();
        let (_, spk) = render_mono(&mut engine, 0.0, 5);
        assert!(spk.iter().all(|&s| (s - 0.1).abs() < 1e-6));
        assert_eq!(engine.status(), PlaybackStatus::Playing);
        let _ = render_mono(&mut engine, 0.0, 3);
        assert_eq!(engine.status(), PlaybackStatus::Stopped);
        assert_eq!(engine.queued_count(), 0);

        // With auto_stop_by_hotkey disabled, hotkey playback loops normally.
        let mut config = PlaybackConfig::mono(1000);
        config.auto_stop_by_hotkey = false;
        let mut engine = PlaybackEngine::new(config);
        engine
            .play(mono_clip(5, 0.1), PlaybackMode::Loop, RoutingTarget::SpeakersOnly, true)
            .unwrap();
        let _ = render_mono(&mut engine, 0.0, 5);
        assert_eq!(engine.status(), PlaybackStatus::Playing);
    }

    #[test]
    fn ceiling_limits_rendered_buffers() {
        let mut config = PlaybackConfig::mono(1000);
        config.ceiling = Some(0.5);
        let mut engine = PlaybackEngine::new(config);
        engine
            .play(mono_clip(2, 0.4), PlaybackMode::StopPrevious, RoutingTarget::MicAndSpeakers, false)
            .unwrap();
        let (mic, spk) = render_mono(&mut engine, 0.4, 2);
        assert!(mic.iter().all(|&s| s.abs() <= 0.5), "mic = {mic:?}");
        assert!(mic.iter().all(|&s| s > 0.49), "mic = {mic:?}");
        assert!(spk.iter().all(|&s| s.abs() <= 0.5), "spk = {spk:?}");
        assert!(spk.iter().all(|&s| s > 0.39), "spk = {spk:?}");
    }

    #[test]
    fn invalid_clips_are_rejected_without_changing_state() {
        let mut engine = mono_engine();
        engine
            .play(mono_clip(4, 0.1), PlaybackMode::StopPrevious, RoutingTarget::SpeakersOnly, false)
            .unwrap();
        assert_eq!(
            engine.play(SoundClip::new(vec![], 1, 1000), PlaybackMode::StopPrevious, RoutingTarget::MicOnly, false),
            Err(PlaybackError::EmptyClip)
        );
        assert_eq!(
            engine.play(SoundClip::new(vec![0.1], 0, 1000), PlaybackMode::StopPrevious, RoutingTarget::MicOnly, false),
            Err(PlaybackError::ZeroChannels)
        );
        assert_eq!(
            engine.play(SoundClip::mono(vec![0.1], 44_100), PlaybackMode::StopPrevious, RoutingTarget::MicOnly, false),
            Err(PlaybackError::SampleRateMismatch { clip: 44_100, expected: 1000 })
        );
        assert_eq!(
            engine.play(SoundClip::stereo_interleaved(vec![0.1, 0.1], 1000), PlaybackMode::StopPrevious, RoutingTarget::MicOnly, false),
            Err(PlaybackError::ChannelMismatch { clip: 2, expected: 1 })
        );
        assert_eq!(engine.status(), PlaybackStatus::Playing);
        assert_eq!(engine.active_voice_count(), 1);
    }
}
