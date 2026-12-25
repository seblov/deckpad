//! Pure-Rust DSP helpers: dB conversion, dynamic/fixed loudness normalization,
//! soft limiting, trim/fade envelopes, APO-style voice mixing, and level metering.
//!
//! Constants and behaviour follow `docs/re/dsp-normalization.md`.

use deckpad_core::sound::SoundEdit;

pub use crate::loudness::DB_OFFSET;
use crate::loudness::FLOOR_LUFS;

/// Soundpad "voice volume" default for the microphone route: 83 dB = -29 LUFS.
pub const MIC_DEFAULT_TARGET_DB: f64 = 83.0;
/// Soundpad recording / speakers-only default: 89 dB = -23 LUFS.
pub const SPEAKERS_DEFAULT_TARGET_DB: f64 = 89.0;
/// Microphone-route dynamic normalization default target in LUFS.
pub const MIC_DEFAULT_TARGET_LUFS: f64 = -29.0;
/// Speakers-only dynamic normalization target in LUFS (hard-coded in Soundpad).
pub const SPEAKERS_ONLY_TARGET_LUFS: f64 = -23.0;
/// Soundpad `normalizeTargetDecibel` clamp range in Soundpad dB (-53..-3 LUFS).
pub const TARGET_DB_MIN: f64 = 59.0;
pub const TARGET_DB_MAX: f64 = 109.0;
/// Fixed volume adjustment clamp in dB.
pub const FIXED_DB_MIN: f32 = -30.0;
pub const FIXED_DB_MAX: f32 = 30.0;
/// PTT delay clamp in milliseconds.
pub const PTT_DELAY_MS_MAX: u32 = 5000;
/// Karaoke / capture-line delay clamp in milliseconds.
pub const KARAOKE_MS_MIN: i32 = -1000;
pub const KARAOKE_MS_MAX: i32 = 1000;
/// Dynamic loudness tracking slew rate in LU per second (`duration_ms / 400` LU).
pub const SLEW_LU_PER_SEC: f64 = 2.5;
/// APO microphone amplification upper clamp in dB.
pub const MIC_AMP_DB_MAX: f32 = 30.0;

/// Convert decibels to linear amplitude multiplier.
#[inline]
pub fn db_to_linear(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

/// Convert linear amplitude to decibels (clamped at -120 dB for silence).
#[inline]
pub fn linear_to_db(linear: f32) -> f32 {
    if linear <= 1e-6 {
        -120.0
    } else {
        20.0 * linear.log10()
    }
}

/// Mix a microphone sample with a soundboard sample, applying soft clipping to prevent harsh distortion.
#[inline]
pub fn mix_frame_soft_clip(mic_sample: f32, soundboard_sample: f32, mute_mic: bool) -> f32 {
    let mic = if mute_mic { 0.0 } else { mic_sample };
    let sum = mic + soundboard_sample;
    sum.tanh()
}

/// Clamp a Soundpad `normalizeTargetDecibel` value to [59, 109] dB.
#[inline]
pub fn clamp_target_db(target_db: f64) -> f64 {
    target_db.clamp(TARGET_DB_MIN, TARGET_DB_MAX)
}

/// Clamp a fixed volume adjustment to [-30, 30] dB.
#[inline]
pub fn clamp_fixed_db(db: f32) -> f32 {
    db.clamp(FIXED_DB_MIN, FIXED_DB_MAX)
}

/// Clamp a PTT delay in milliseconds to [0, 5000]; negative values become 0.
#[inline]
pub fn clamp_ptt_delay_ms(ms: i64) -> u32 {
    ms.clamp(0, i64::from(PTT_DELAY_MS_MAX)) as u32
}

/// Clamp a karaoke / capture-line delay to [-1000, 1000] ms.
#[inline]
pub fn clamp_karaoke_ms(ms: i32) -> i32 {
    ms.clamp(KARAOKE_MS_MIN, KARAOKE_MS_MAX)
}

/// Default dynamic target in LUFS for the active routing.
#[inline]
pub fn default_target_lufs(mic_route_active: bool) -> f64 {
    if mic_route_active {
        MIC_DEFAULT_TARGET_LUFS
    } else {
        SPEAKERS_ONLY_TARGET_LUFS
    }
}

/// Fixed-mode linear gain: `10^(clamp(db, -30, 30) / 20)`.
#[inline]
pub fn fixed_gain(db: f32) -> f32 {
    db_to_linear(clamp_fixed_db(db))
}

/// Fixed-gain calculator: `clamp(voice_db - average_soundfile_db, -30, 30)`.
#[inline]
pub fn fixed_adjustment_db(voice_db: f32, average_soundfile_db: f32) -> f32 {
    clamp_fixed_db(voice_db - average_soundfile_db)
}

/// Multiply interleaved samples in place by per-channel linear gains.
pub fn apply_gain(buf: &mut [f32], channels: u16, gains: &[f32]) {
    let channels = channels.max(1) as usize;
    if gains.is_empty() {
        return;
    }
    for (i, sample) in buf.iter_mut().enumerate() {
        let gain = gains.get(i % channels).copied().unwrap_or(1.0);
        *sample *= gain;
    }
}

/// Per-channel dynamic loudness normalizer with 2.5 LU/s slew.
///
/// The smoothed state tracks the source's per-channel measured loudness (seeded on the first
/// valid chunk so a sound gets its full normalization gain immediately). If the measured
/// source loudness changes, the tracked value moves toward it by at most
/// `duration_ms / 400` LU per chunk. The applied linear gain is `10^((target - smoothed) / 20)`.
/// Channels at or below the -112 LUFS floor receive no gain (unity).
///
/// `docs/re/dsp-normalization.md` describes the same `T - smoothed` gain and `duration_ms / 400`
/// slew; seeding the smoother with the first measured loudness avoids an inaudible/unbounded
/// ramp from the -112 floor while preserving the slew limit for every subsequent change.
#[derive(Debug, Clone, PartialEq)]
pub struct DynamicNormalizer {
    target_lufs: f64,
    channels: u16,
    smoothed_lufs: [f64; 2],
    initialized: [bool; 2],
}

impl DynamicNormalizer {
    /// Create a normalizer for `channels` (1 or 2) targeting `target_lufs`.
    pub fn new(target_lufs: f64, channels: u16) -> Self {
        Self {
            target_lufs,
            channels: channels.clamp(1, 2),
            smoothed_lufs: [FLOOR_LUFS; 2],
            initialized: [false; 2],
        }
    }

    /// Create a normalizer from a Soundpad `normalizeTargetDecibel` value (clamped [59, 109]).
    pub fn from_soundpad_db(target_db: f64, channels: u16) -> Self {
        Self::new(clamp_target_db(target_db) - DB_OFFSET, channels)
    }

    pub fn target_lufs(&self) -> f64 {
        self.target_lufs
    }

    pub fn set_target_lufs(&mut self, target_lufs: f64) {
        self.target_lufs = target_lufs;
    }

    /// Set the target from Soundpad display dB, clamped to [59, 109] dB.
    pub fn set_target_soundpad_db(&mut self, target_db: f64) {
        self.target_lufs = clamp_target_db(target_db) - DB_OFFSET;
    }

    pub fn target_soundpad_db(&self) -> f64 {
        self.target_lufs + DB_OFFSET
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    pub fn smoothed_lufs(&self) -> [f64; 2] {
        self.smoothed_lufs
    }

    pub fn reset(&mut self) {
        self.smoothed_lufs = [FLOOR_LUFS; 2];
        self.initialized = [false; 2];
    }

    /// Compute per-channel linear gains for a chunk of `duration_ms` with the given measured
    /// per-channel source loudness (LUFS).
    pub fn gains_for_chunk(&mut self, source_lufs: [f64; 2], duration_ms: f64) -> [f32; 2] {
        let delta = duration_ms.max(0.0) * SLEW_LU_PER_SEC / 1000.0;
        let mut gains = [1.0_f32; 2];
        for ch in 0..self.channels as usize {
            let source = source_lufs[ch];
            if !source.is_finite() || source <= FLOOR_LUFS {
                // Unknown or silent source: no gain applied on this channel.
                gains[ch] = 1.0;
                continue;
            }
            if !self.initialized[ch] {
                self.smoothed_lufs[ch] = source;
                self.initialized[ch] = true;
            } else {
                let diff = source - self.smoothed_lufs[ch];
                if diff.abs() <= delta {
                    self.smoothed_lufs[ch] = source;
                } else if diff > 0.0 {
                    self.smoothed_lufs[ch] += delta;
                } else {
                    self.smoothed_lufs[ch] -= delta;
                }
            }
            let gain_db = self.target_lufs - self.smoothed_lufs[ch];
            gains[ch] = 10.0_f64.powf(gain_db / 20.0) as f32;
        }
        gains
    }

    /// Compute and apply per-channel dynamic gains to an interleaved chunk in place.
    /// Returns the applied per-channel linear gains.
    pub fn process(
        &mut self,
        buf: &mut [f32],
        channels: u16,
        source_lufs: [f64; 2],
        duration_ms: f64,
    ) -> [f32; 2] {
        let gains = self.gains_for_chunk(source_lufs, duration_ms);
        apply_gain(buf, channels, &gains);
        gains
    }
}

/// Soft-clipping ceiling limiter.
///
/// Transparent below the knee (75 % of the ceiling), then smoothly saturates toward the
/// ceiling so the output magnitude never exceeds it. This is a deliberate DeckPad addition:
/// Soundpad has no limiter and relies on the output device conversion to clip.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoftLimiter {
    ceiling: f32,
    knee: f32,
}

impl SoftLimiter {
    pub fn new(ceiling: f32) -> Self {
        let ceiling = ceiling.abs().max(1e-6);
        Self {
            ceiling,
            knee: ceiling * 0.75,
        }
    }

    pub fn ceiling(&self) -> f32 {
        self.ceiling
    }

    pub fn knee(&self) -> f32 {
        self.knee
    }

    #[inline]
    pub fn process_sample(&self, x: f32) -> f32 {
        let magnitude = x.abs();
        if magnitude <= self.knee {
            return x;
        }
        let span = self.ceiling - self.knee;
        let limited = self.knee + span * ((magnitude - self.knee) / span).tanh();
        x.signum() * limited.min(self.ceiling)
    }

    pub fn process_buffer(&self, buf: &mut [f32]) {
        for sample in buf {
            *sample = self.process_sample(*sample);
        }
    }
}

/// One-shot soft ceiling sample processing.
#[inline]
pub fn soft_clip_ceiling(x: f32, ceiling: f32) -> f32 {
    SoftLimiter::new(ceiling).process_sample(x)
}

/// Fade shape for the envelope processor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FadeCurve {
    #[default]
    Linear,
    Cosine,
}

impl FadeCurve {
    /// Map progress in [0, 1] (0 = quiet edge, 1 = full level) to a gain.
    #[inline]
    pub fn factor(self, progress: f32) -> f32 {
        let p = progress.clamp(0.0, 1.0);
        match self {
            FadeCurve::Linear => p,
            FadeCurve::Cosine => 0.5 * (1.0 - (std::f32::consts::PI * p).cos()),
        }
    }
}

fn ms_to_frames(ms: u64, sample_rate: u32) -> usize {
    let frames = u128::from(ms) * u128::from(sample_rate.max(1)) / 1000;
    usize::try_from(frames).unwrap_or(usize::MAX)
}

fn fade_progress(position: usize, fade_frames: usize) -> f32 {
    if fade_frames <= 1 {
        0.0
    } else {
        position as f32 / (fade_frames - 1) as f32
    }
}

/// Trim range and linear/cosine fade-in/fade-out envelope for a clip.
///
/// `trim_end_ms` is an absolute end position in milliseconds from the clip start
/// (exclusive). Frames outside the trimmed range have gain 0.
#[derive(Debug, Clone, PartialEq)]
pub struct Envelope {
    pub sample_rate: u32,
    pub total_frames: usize,
    pub trim_start_ms: Option<u64>,
    pub trim_end_ms: Option<u64>,
    pub fade_in_ms: u32,
    pub fade_out_ms: u32,
    pub curve: FadeCurve,
}

impl Envelope {
    pub fn new(total_frames: usize, sample_rate: u32) -> Self {
        Self {
            sample_rate: sample_rate.max(1),
            total_frames,
            trim_start_ms: None,
            trim_end_ms: None,
            fade_in_ms: 0,
            fade_out_ms: 0,
            curve: FadeCurve::Linear,
        }
    }

    /// Build an envelope from non-destructive [`SoundEdit`] settings.
    pub fn from_edit(
        edit: &SoundEdit,
        total_frames: usize,
        sample_rate: u32,
        curve: FadeCurve,
    ) -> Self {
        Self {
            sample_rate: sample_rate.max(1),
            total_frames,
            trim_start_ms: edit.trim_start_ms,
            trim_end_ms: edit.trim_end_ms,
            fade_in_ms: edit.fade_in_ms,
            fade_out_ms: edit.fade_out_ms,
            curve,
        }
    }

    /// Frames retained after trimming: `start..end` (end exclusive).
    pub fn trimmed_range(&self) -> std::ops::Range<usize> {
        let sr = self.sample_rate.max(1);
        let start = self
            .trim_start_ms
            .map(|ms| ms_to_frames(ms, sr))
            .unwrap_or(0)
            .min(self.total_frames);
        let mut end = self
            .trim_end_ms
            .map(|ms| ms_to_frames(ms, sr))
            .unwrap_or(self.total_frames)
            .min(self.total_frames);
        if end < start {
            end = start;
        }
        start..end
    }

    /// Gain applied to `clip_frame` (absolute frame index within the untrimmed clip).
    pub fn gain_at(&self, clip_frame: usize) -> f32 {
        let range = self.trimmed_range();
        if !range.contains(&clip_frame) {
            return 0.0;
        }
        let trimmed_len = range.end - range.start;
        let rel = clip_frame - range.start;
        let sr = self.sample_rate.max(1);
        let fade_in_frames = ms_to_frames(u64::from(self.fade_in_ms), sr).min(trimmed_len);
        let fade_out_frames = ms_to_frames(u64::from(self.fade_out_ms), sr).min(trimmed_len);

        let mut gain = 1.0_f32;
        if fade_in_frames > 0 && rel < fade_in_frames {
            gain *= self.curve.factor(fade_progress(rel, fade_in_frames));
        }
        let from_end = trimmed_len - 1 - rel;
        if fade_out_frames > 0 && from_end < fade_out_frames {
            gain *= self.curve.factor(fade_progress(from_end, fade_out_frames));
        }
        gain
    }

    /// Apply trim + fade gains to an interleaved buffer starting at absolute clip frame
    /// `start_frame`.
    pub fn process(&self, buf: &mut [f32], channels: u16, start_frame: usize) {
        let channels = channels.max(1) as usize;
        let frames = buf.len() / channels;
        for frame in 0..frames {
            let gain = self.gain_at(start_frame.saturating_add(frame));
            let base = frame * channels;
            for ch in 0..channels {
                buf[base + ch] *= gain;
            }
        }
    }
}

/// Linear microphone amplification factor: `10^(min(db, 30) / 20)`.
#[inline]
pub fn mic_amp_linear(mic_amp_db: f32) -> f32 {
    db_to_linear(mic_amp_db.min(MIC_AMP_DB_MAX))
}

/// APO-equivalent voice/sound mix for one sample.
///
/// - No sound playing (`sound == None`): `mic * mic_amp`.
/// - Sound playing with `block_voice`: the sound fully replaces the voice.
/// - Otherwise: `mic * mic_amp * ducking + sound` (no saturation; linear float sum).
///
/// `ducking` in [0, 1] attenuates the microphone contribution while a sound is active
/// (`1.0` = no ducking, `0.0` = voice muted under the sound).
#[inline]
pub fn mix_voice_sample(
    mic: f32,
    sound: Option<f32>,
    mic_amp_db: f32,
    block_voice: bool,
    ducking: f32,
) -> f32 {
    let mic_out = mic * mic_amp_linear(mic_amp_db);
    match sound {
        Some(snd) if block_voice => snd,
        Some(snd) => mic_out * ducking.clamp(0.0, 1.0) + snd,
        None => mic_out,
    }
}

/// Reusable APO-style voice mixer settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VoiceMixer {
    pub mic_amp_db: f32,
    pub block_voice: bool,
    pub ducking: f32,
}

impl Default for VoiceMixer {
    fn default() -> Self {
        Self {
            mic_amp_db: 0.0,
            block_voice: false,
            ducking: 1.0,
        }
    }
}

impl VoiceMixer {
    pub fn mic_amp(&self) -> f32 {
        mic_amp_linear(self.mic_amp_db)
    }

    #[inline]
    pub fn mix_frame(&self, mic: f32, sound: Option<f32>) -> f32 {
        mix_voice_sample(mic, sound, self.mic_amp_db, self.block_voice, self.ducking)
    }

    /// Mix whole buffers. A `sound` shorter than `out` stops being active once exhausted.
    pub fn mix_block(&self, mic: &[f32], sound: Option<&[f32]>, out: &mut [f32]) {
        for (i, slot) in out.iter_mut().enumerate() {
            let mic_sample = mic.get(i).copied().unwrap_or(0.0);
            let sound_sample = sound.and_then(|s| s.get(i).copied());
            *slot = self.mix_frame(mic_sample, sound_sample);
        }
    }
}

/// Live peak/RMS level meter (accumulates until `reset` or `take`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct LevelMeter {
    peak: f32,
    sum_squares: f64,
    samples: u64,
}

impl LevelMeter {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn push(&mut self, sample: f32) {
        let magnitude = sample.abs();
        if magnitude > self.peak {
            self.peak = magnitude;
        }
        let s = f64::from(sample);
        self.sum_squares += s * s;
        self.samples += 1;
    }

    pub fn push_slice(&mut self, samples: &[f32]) {
        for &sample in samples {
            self.push(sample);
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn peak(&self) -> f32 {
        self.peak
    }

    pub fn rms(&self) -> f32 {
        if self.samples == 0 {
            0.0
        } else {
            (self.sum_squares / self.samples as f64).sqrt() as f32
        }
    }

    pub fn peak_db(&self) -> f32 {
        linear_to_db(self.peak)
    }

    pub fn rms_db(&self) -> f32 {
        linear_to_db(self.rms())
    }

    pub fn sample_count(&self) -> u64 {
        self.samples
    }

    /// Return `(peak, rms)` and reset for the next measurement window.
    pub fn take(&mut self) -> (f32, f32) {
        let values = (self.peak(), self.rms());
        self.reset();
        values
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_conversion_round_trips() {
        assert!((db_to_linear(0.0) - 1.0).abs() < 1e-6);
        assert!((db_to_linear(-6.0) - 0.501_187).abs() < 1e-4);
        assert!((linear_to_db(1.0) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn mix_respects_mic_mute_and_bounds() {
        assert_eq!(mix_frame_soft_clip(0.8, 0.0, true), 0.0);
        let hot = mix_frame_soft_clip(1.0, 1.0, false);
        assert!(hot < 1.0 && hot > 0.9);
    }

    #[test]
    fn fixed_gain_matches_soundpad_default_and_clamps() {
        assert!((fixed_gain(-15.0) - 0.177_827_94).abs() < 1e-5);
        assert!((fixed_gain(50.0) - db_to_linear(30.0)).abs() < 1e-6);
        assert!((fixed_gain(-50.0) - db_to_linear(-30.0)).abs() < 1e-6);
        assert_eq!(fixed_adjustment_db(83.0, 98.0), -15.0);
        assert_eq!(fixed_adjustment_db(120.0, 80.0), 30.0);
        assert_eq!(fixed_adjustment_db(50.0, 100.0), -30.0);
    }

    #[test]
    fn target_constants_and_defaults_match_spec() {
        assert_eq!(MIC_DEFAULT_TARGET_LUFS, MIC_DEFAULT_TARGET_DB - DB_OFFSET);
        assert_eq!(SPEAKERS_ONLY_TARGET_LUFS, SPEAKERS_DEFAULT_TARGET_DB - DB_OFFSET);
        assert_eq!(default_target_lufs(true), -29.0);
        assert_eq!(default_target_lufs(false), -23.0);
        assert_eq!(clamp_target_db(10.0), 59.0);
        assert_eq!(clamp_target_db(200.0), 109.0);
        assert_eq!(clamp_ptt_delay_ms(-5), 0);
        assert_eq!(clamp_ptt_delay_ms(6000), 5000);
        assert_eq!(clamp_karaoke_ms(-5000), -1000);
        assert_eq!(clamp_karaoke_ms(5000), 1000);
    }

    #[test]
    fn dynamic_normalizer_computes_target_minus_source_gain() {
        // -20 LUFS source, -29 LUFS target -> -9 dB -> 0.3548 linear.
        let mut norm = DynamicNormalizer::new(-29.0, 1);
        let gains = norm.gains_for_chunk([-20.0, FLOOR_LUFS], 100.0);
        assert!((gains[0] - 10.0_f32.powf(-9.0 / 20.0)).abs() < 1e-6);
        assert_eq!(gains[1], 1.0);
        // A 1 kHz sine at -20 dBFS (peak) measures about -23 LUFS.
        let frames = 48_000 * 2;
        let samples: Vec<f32> = (0..frames)
            .map(|i| {
                let t = i as f64 / 48_000.0;
                (0.1 * (2.0 * std::f64::consts::PI * 1000.0 * t).sin()) as f32
            })
            .collect();
        let measured = crate::loudness::measure_loudness(&samples, 48_000, 1).lufs;
        let mut norm = DynamicNormalizer::new(-29.0, 1);
        let gains = norm.gains_for_chunk([measured, FLOOR_LUFS], 100.0);
        assert!((gains[0] - 0.5).abs() < 0.02, "gain = {}", gains[0]);
        assert!((norm.target_soundpad_db() - 83.0).abs() < 1e-9);
    }

    #[test]
    fn dynamic_normalizer_soundpad_db_target_is_clamped() {
        assert_eq!(DynamicNormalizer::from_soundpad_db(83.0, 1).target_lufs(), -29.0);
        assert_eq!(DynamicNormalizer::from_soundpad_db(200.0, 1).target_lufs(), -3.0);
        assert_eq!(DynamicNormalizer::from_soundpad_db(0.0, 1).target_lufs(), -53.0);
        let mut norm = DynamicNormalizer::new(-29.0, 1);
        norm.set_target_soundpad_db(89.0);
        assert_eq!(norm.target_lufs(), -23.0);
    }

    #[test]
    fn dynamic_normalizer_slew_is_2_5_lu_per_second() {
        let mut norm = DynamicNormalizer::new(-29.0, 1);
        // First chunk seeds the source loudness (-20 LUFS) -> gain = -9 dB.
        let g0 = norm.gains_for_chunk([-20.0, FLOOR_LUFS], 100.0)[0];
        assert!((20.0 * g0.log10() - (-9.0)).abs() < 1e-4);

        // Source loudness jumps to -40 LUFS. Each 100 ms chunk may move at most 0.25 LU.
        let mut prev_gain_db = 20.0 * g0.log10();
        for _ in 0..80 {
            let gain = norm.gains_for_chunk([-40.0, FLOOR_LUFS], 100.0)[0];
            let gain_db = 20.0 * gain.log10();
            let step = (gain_db - prev_gain_db).abs();
            assert!(step <= 0.25 + 1e-4, "step = {step}");
            prev_gain_db = gain_db;
        }
        // After 8 s at 2.5 LU/s the 20 LU source change is fully tracked:
        // gain = -29 - (-40) = +11 dB.
        assert!((prev_gain_db - 11.0).abs() < 1e-3, "gain_db = {prev_gain_db}");
    }

    #[test]
    fn dynamic_normalizer_tracks_stereo_channels_independently() {
        let mut norm = DynamicNormalizer::new(-29.0, 2);
        let gains = norm.gains_for_chunk([-20.0, -40.0], 100.0);
        assert!((20.0 * gains[0].log10() - (-9.0)).abs() < 1e-4);
        assert!((20.0 * gains[1].log10() - 11.0).abs() < 1e-4);
        assert_eq!(norm.smoothed_lufs(), [-20.0, -40.0]);
    }

    #[test]
    fn dynamic_normalizer_skips_silent_source() {
        let mut norm = DynamicNormalizer::new(-29.0, 2);
        let gains = norm.gains_for_chunk([FLOOR_LUFS, f64::NAN], 100.0);
        assert_eq!(gains, [1.0, 1.0]);
        let mut buf = [0.25_f32, -0.5];
        let applied = norm.process(&mut buf, 2, [FLOOR_LUFS, FLOOR_LUFS], 100.0);
        assert_eq!(applied, [1.0, 1.0]);
        assert_eq!(buf, [0.25, -0.5]);
    }

    #[test]
    fn apply_gain_uses_per_channel_gains() {
        let mut buf = [0.5_f32, 0.5, 0.5, 0.5];
        apply_gain(&mut buf, 2, &[0.5, 2.0]);
        assert_eq!(buf, [0.25, 1.0, 0.25, 1.0]);
    }

    #[test]
    fn soft_limiter_is_transparent_below_knee_and_bounded() {
        let limiter = SoftLimiter::new(1.0);
        assert_eq!(limiter.process_sample(0.5), 0.5);
        assert_eq!(limiter.process_sample(-0.75), -0.75);
        let hot = limiter.process_sample(4.0);
        assert!(hot > 0.75 && hot <= 1.0);
        let negative = limiter.process_sample(-4.0);
        assert!((-1.0..-0.75).contains(&negative), "negative = {negative}");
        assert!(limiter.process_sample(-100.0).abs() <= 1.0);
        // Monotonic in the limiting region.
        assert!(limiter.process_sample(2.0) > limiter.process_sample(1.0));
        // Default ceiling helper.
        assert!(soft_clip_ceiling(10.0, 0.5).abs() <= 0.5);
        assert_eq!(soft_clip_ceiling(0.1, 0.5), 0.1);
    }

    #[test]
    fn envelope_trims_and_fades_linearly() {
        let mut env = Envelope::new(10, 1000);
        env.trim_start_ms = Some(1);
        env.trim_end_ms = Some(9);
        env.fade_in_ms = 4;
        env.fade_out_ms = 4;
        env.curve = FadeCurve::Linear;
        assert_eq!(env.trimmed_range(), 1..9);

        let gains: Vec<f32> = (0..10).map(|f| env.gain_at(f)).collect();
        assert_eq!(gains[0], 0.0);
        // Fade in over frames 1..=4: 0, 1/3, 2/3, 1.
        assert!((gains[1] - 0.0).abs() < 1e-6);
        assert!((gains[2] - 1.0 / 3.0).abs() < 1e-6);
        assert!((gains[3] - 2.0 / 3.0).abs() < 1e-6);
        assert!((gains[4] - 1.0).abs() < 1e-6);
        // Fade out over frames 5..=8: 1, 2/3, 1/3, 0.
        assert!((gains[5] - 1.0).abs() < 1e-6);
        assert!((gains[6] - 2.0 / 3.0).abs() < 1e-6);
        assert!((gains[7] - 1.0 / 3.0).abs() < 1e-6);
        assert!((gains[8] - 0.0).abs() < 1e-6);
        assert_eq!(gains[9], 0.0);
    }

    #[test]
    fn envelope_cosine_fade_matches_half_cosine() {
        let mut env = Envelope::new(5, 1000);
        env.fade_in_ms = 5;
        env.curve = FadeCurve::Cosine;
        let gains: Vec<f32> = (0..5).map(|f| env.gain_at(f)).collect();
        assert!((gains[0] - 0.0).abs() < 1e-6);
        assert!((gains[2] - 0.5).abs() < 1e-6);
        assert!((gains[4] - 1.0).abs() < 1e-6);
        let quarter = 0.5 * (1.0 - (std::f32::consts::PI / 4.0).cos());
        assert!((gains[1] - quarter).abs() < 1e-6);
        assert!((gains[3] - (1.0 - quarter)).abs() < 1e-6);
    }

    #[test]
    fn envelope_process_applies_to_interleaved_buffer() {
        let mut env = Envelope::new(4, 1000);
        env.fade_in_ms = 4;
        let mut buf = [0.5_f32, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5];
        env.process(&mut buf, 2, 0);
        // Frame gains: 0, 1/3, 2/3, 1 on both channels.
        assert!((buf[0]).abs() < 1e-6 && (buf[1]).abs() < 1e-6);
        assert!((buf[2] - 0.5 / 3.0).abs() < 1e-6 && (buf[3] - 0.5 / 3.0).abs() < 1e-6);
        assert!((buf[4] - 1.0 / 3.0).abs() < 1e-6 && (buf[5] - 1.0 / 3.0).abs() < 1e-6);
        assert!((buf[6] - 0.5).abs() < 1e-6 && (buf[7] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn envelope_from_sound_edit_uses_fields() {
        let edit = SoundEdit {
            gain_db: 0.0,
            normalize_target_db: None,
            trim_start_ms: Some(0),
            trim_end_ms: Some(10),
            fade_in_ms: 2,
            fade_out_ms: 2,
        };
        let env = Envelope::from_edit(&edit, 10, 1000, FadeCurve::Linear);
        assert_eq!(env.trimmed_range(), 0..10);
        assert_eq!(env.gain_at(0), 0.0);
        assert_eq!(env.gain_at(9), 0.0);
    }

    #[test]
    fn voice_mixing_matches_apo_equation() {
        assert!((mix_voice_sample(0.2, Some(0.3), 0.0, false, 1.0) - 0.5).abs() < 1e-6);
        assert!((mix_voice_sample(0.2, Some(0.3), 0.0, true, 1.0) - 0.3).abs() < 1e-6);
        // No sound active: voice passes through at mic amp.
        assert!((mix_voice_sample(0.2, None, 0.0, true, 1.0) - 0.2).abs() < 1e-6);
        // Mic amp +6 dB doubles the mic contribution (none/0.2 -> 0.4).
        assert!((mix_voice_sample(0.2, None, 6.0206, false, 1.0) - 0.4).abs() < 1e-4);
        // Mic amp clamp at 30 dB.
        let clamped = mix_voice_sample(0.1, None, 40.0, false, 1.0);
        let expected = 0.1 * db_to_linear(30.0);
        assert!((clamped - expected).abs() < 1e-5);
        // Ducking attenuates the microphone while a sound is active.
        assert!((mix_voice_sample(0.2, Some(0.3), 0.0, false, 0.5) - 0.4).abs() < 1e-6);
        // No saturation/limiting in the mixer.
        assert!((mix_voice_sample(2.0, Some(2.0), 0.0, false, 1.0) - 4.0).abs() < 1e-6);
    }

    #[test]
    fn voice_mixer_block_tracks_sound_end() {
        let mixer = VoiceMixer {
            mic_amp_db: 0.0,
            block_voice: false,
            ducking: 1.0,
        };
        let mic = [0.1_f32; 4];
        let sound = [0.5_f32, 0.5];
        let mut out = [0.0_f32; 4];
        mixer.mix_block(&mic, Some(&sound), &mut out);
        assert!((out[0] - 0.6).abs() < 1e-6);
        assert!((out[1] - 0.6).abs() < 1e-6);
        assert!((out[2] - 0.1).abs() < 1e-6);
        assert!((out[3] - 0.1).abs() < 1e-6);

        let blocking = VoiceMixer {
            block_voice: true,
            ..mixer
        };
        blocking.mix_block(&mic, Some(&sound), &mut out);
        assert!((out[0] - 0.5).abs() < 1e-6);
        assert!((out[2] - 0.1).abs() < 1e-6);
    }

    #[test]
    fn level_meter_reports_peak_and_rms() {
        let mut meter = LevelMeter::new();
        assert_eq!(meter.peak(), 0.0);
        assert_eq!(meter.rms(), 0.0);
        meter.push_slice(&[0.5, -0.5, 0.5, -0.5]);
        assert!((meter.peak() - 0.5).abs() < 1e-6);
        assert!((meter.rms() - 0.5).abs() < 1e-6);
        assert_eq!(meter.sample_count(), 4);

        meter.reset();
        meter.push_slice(&[1.0, 0.0]);
        assert!((meter.peak() - 1.0).abs() < 1e-6);
        assert!((meter.rms() - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);

        let (peak, rms) = meter.take();
        assert!((peak - 1.0).abs() < 1e-6);
        assert!((rms - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        assert_eq!(meter.sample_count(), 0);
        assert_eq!(meter.peak_db(), -120.0);
    }
}
