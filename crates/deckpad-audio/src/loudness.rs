//! ITU-R BS.1770 style K-weighted, gated loudness measurement.
//!
//! Clean-room implementation of the behaviour documented in
//! `docs/re/dsp-normalization.md`:
//! - two-stage K-weighting biquad per channel (exact 48 kHz coefficients from the spec;
//!   sample-rate-aware design at other rates, a deliberate improvement over Soundpad's fixed
//!   48 kHz constants),
//! - 400 ms blocks with 100 ms hop (75 % overlap),
//! - absolute gate at -70 LUFS, relative gate at -10 LU, -0.691 offset, floor -112 LUFS,
//! - per-channel gated loudness, with the overall value being the arithmetic mean of the
//!   per-channel dB results (matching Soundpad's stereo display level),
//! - Soundpad display dB conversion (`LUFS + 112`).

/// Soundpad display dB offset: `soundpad_db = lufs + 112.0`.
pub const DB_OFFSET: f64 = 112.0;
/// Silence / unknown loudness floor in LUFS.
pub const FLOOR_LUFS: f64 = -112.0;
/// Absolute gate threshold in LUFS.
pub const ABSOLUTE_GATE_LUFS: f64 = -70.0;
/// Relative gate threshold below the first-stage mean, in LU (positive magnitude).
pub const RELATIVE_GATE_LU: f64 = 10.0;
/// BS.1770 loudness offset added to `10 * log10(mean_square)`.
pub const LOUDNESS_OFFSET: f64 = -0.691;

/// Convert LUFS to Soundpad display dB.
#[inline]
pub fn lufs_to_soundpad_db(lufs: f64) -> f64 {
    lufs + DB_OFFSET
}

/// Convert Soundpad display dB to LUFS.
#[inline]
pub fn soundpad_db_to_lufs(db: f64) -> f64 {
    db - DB_OFFSET
}

/// Direct-form-II biquad coefficients (denominator normalised so `a0 == 1`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadCoeffs {
    pub b0: f32,
    pub b1: f32,
    pub b2: f32,
    pub a1: f32,
    pub a2: f32,
}

/// BS.1770 stage-1 high-shelf coefficients for the given sample rate.
///
/// At 48 kHz the exact hard-coded values from the specification are returned.
pub fn high_shelf_coeffs(sample_rate: u32) -> BiquadCoeffs {
    if sample_rate == 48_000 {
        return BiquadCoeffs {
            b0: 1.535_124_9,
            b1: -2.691_696_2,
            b2: 1.198_392_8,
            a1: -1.690_659_3,
            a2: 0.732_480_8,
        };
    }
    let fs = sample_rate.max(1) as f64;
    let f0 = 1_681.974_450_955_533_f64;
    let g = 3.999_843_853_973_347_f64;
    let q = 0.707_175_236_955_419_6_f64;
    let k = (std::f64::consts::PI * f0 / fs).tan();
    let vh = 10.0_f64.powf(g / 20.0);
    let vb = vh.powf(0.499_666_774_154_541_6);
    let a0 = 1.0 + k / q + k * k;
    BiquadCoeffs {
        b0: ((vh + vb * k / q + k * k) / a0) as f32,
        b1: (2.0 * (k * k - vh) / a0) as f32,
        b2: ((vh - vb * k / q + k * k) / a0) as f32,
        a1: (2.0 * (k * k - 1.0) / a0) as f32,
        a2: ((1.0 - k / q + k * k) / a0) as f32,
    }
}

/// BS.1770 stage-2 high-pass coefficients for the given sample rate.
///
/// At 48 kHz the exact hard-coded values from the specification are returned.
pub fn high_pass_coeffs(sample_rate: u32) -> BiquadCoeffs {
    if sample_rate == 48_000 {
        return BiquadCoeffs {
            b0: 1.0,
            b1: -2.0,
            b2: 1.0,
            a1: -1.990_047_5,
            a2: 0.990_072_3,
        };
    }
    let fs = sample_rate.max(1) as f64;
    let f0 = 38.135_470_876_024_44_f64;
    let q = 0.500_327_037_323_877_3_f64;
    let k = (std::f64::consts::PI * f0 / fs).tan();
    let a0 = 1.0 + k / q + k * k;
    BiquadCoeffs {
        b0: 1.0,
        b1: -2.0,
        b2: 1.0,
        a1: (2.0 * (k * k - 1.0) / a0) as f32,
        a2: ((1.0 - k / q + k * k) / a0) as f32,
    }
}

/// A single transposed direct-form-II biquad filter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Biquad {
    coeffs: BiquadCoeffs,
    z1: f32,
    z2: f32,
}

impl Biquad {
    pub fn new(coeffs: BiquadCoeffs) -> Self {
        Self {
            coeffs,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let c = self.coeffs;
        let y = c.b0 * x + self.z1;
        self.z1 = c.b1 * x - c.a1 * y + self.z2;
        self.z2 = c.b2 * x - c.a2 * y;
        y
    }

    pub fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }

    pub fn coeffs(&self) -> BiquadCoeffs {
        self.coeffs
    }
}

/// Two-stage K-weighting filter for one channel.
#[derive(Debug, Clone, PartialEq)]
pub struct KWeight {
    shelf: Biquad,
    high_pass: Biquad,
}

impl KWeight {
    pub fn new(sample_rate: u32) -> Self {
        let [shelf, high_pass] = Self::coeffs(sample_rate);
        Self {
            shelf: Biquad::new(shelf),
            high_pass: Biquad::new(high_pass),
        }
    }

    /// Stage-1 (high shelf) and stage-2 (high pass) coefficients for `sample_rate`.
    pub fn coeffs(sample_rate: u32) -> [BiquadCoeffs; 2] {
        [high_shelf_coeffs(sample_rate), high_pass_coeffs(sample_rate)]
    }

    /// Filter one sample through both stages.
    #[inline]
    pub fn process(&mut self, sample: f32) -> f32 {
        self.high_pass.process(self.shelf.process(sample))
    }

    pub fn reset(&mut self) {
        self.shelf.reset();
        self.high_pass.reset();
    }
}

/// Block loudness in LUFS from a K-weighted mean-square value.
#[inline]
pub fn block_loudness(mean_square: f64) -> f64 {
    if !mean_square.is_finite() || mean_square <= 0.0 {
        return FLOOR_LUFS;
    }
    let loudness = 10.0 * mean_square.log10() + LOUDNESS_OFFSET;
    loudness.max(FLOOR_LUFS)
}

/// Gated loudness (LUFS) for one channel from its per-block mean-square values.
///
/// Gate 1 keeps blocks above -70 LUFS; gate 2 keeps blocks above
/// `(first-stage mean loudness) - 10 LU`. Returns `-112.0` when nothing passes.
pub fn gated_loudness_from_ms(blocks_ms: &[f64]) -> f64 {
    let mut abs_sum = 0.0;
    let mut abs_count = 0usize;
    for &ms in blocks_ms {
        if block_loudness(ms) > ABSOLUTE_GATE_LUFS {
            abs_sum += ms;
            abs_count += 1;
        }
    }
    if abs_count == 0 {
        return FLOOR_LUFS;
    }
    let first_stage_mean = abs_sum / abs_count as f64;
    let relative_threshold = block_loudness(first_stage_mean) - RELATIVE_GATE_LU;

    let mut rel_sum = 0.0;
    let mut rel_count = 0usize;
    for &ms in blocks_ms {
        let loudness = block_loudness(ms);
        if loudness > ABSOLUTE_GATE_LUFS && loudness > relative_threshold {
            rel_sum += ms;
            rel_count += 1;
        }
    }
    if rel_count == 0 {
        return FLOOR_LUFS;
    }
    block_loudness(rel_sum / rel_count as f64)
}

/// Result of a loudness measurement.
#[derive(Debug, Clone, PartialEq)]
pub struct LoudnessResult {
    /// Overall gated loudness in LUFS (mean of per-channel results).
    pub lufs: f64,
    /// Per-channel gated loudness in LUFS.
    pub per_channel_lufs: Vec<f64>,
    /// Per-channel, per-block K-weighted mean-square values.
    pub blocks_ms: Vec<Vec<f64>>,
}

impl LoudnessResult {
    /// Overall level on the Soundpad display scale (`LUFS + 112`).
    pub fn soundpad_db(&self) -> f64 {
        lufs_to_soundpad_db(self.lufs)
    }

    /// Per-channel levels on the Soundpad display scale.
    pub fn per_channel_soundpad_db(&self) -> Vec<f64> {
        self.per_channel_lufs
            .iter()
            .map(|&lufs| lufs_to_soundpad_db(lufs))
            .collect()
    }

    /// Number of completed 400 ms blocks.
    pub fn block_count(&self) -> usize {
        self.blocks_ms.first().map_or(0, Vec::len)
    }
}

/// Streaming K-weighted, gated loudness meter.
///
/// `push` accepts interleaved float PCM. Blocks of `0.4 * sample_rate` frames with a hop of
/// `0.1 * sample_rate` frames are accumulated as samples arrive; trailing partial blocks are
/// ignored by `finalize`.
#[derive(Debug, Clone)]
pub struct LoudnessMeter {
    channels: usize,
    sample_rate: u32,
    block_frames: usize,
    hop_frames: usize,
    filters: Vec<KWeight>,
    ring: Vec<Vec<f32>>,
    ring_pos: usize,
    window_sum_sq: Vec<f64>,
    frames_seen: usize,
    blocks_ms: Vec<Vec<f64>>,
}

impl LoudnessMeter {
    pub fn new(sample_rate: u32, channels: u16) -> Self {
        let sample_rate = sample_rate.max(1);
        let channels = channels.max(1) as usize;
        let sr = sample_rate as usize;
        let block_frames = (sr * 4 / 10).max(1);
        let hop_frames = (sr / 10).max(1);
        Self {
            channels,
            sample_rate,
            block_frames,
            hop_frames,
            filters: (0..channels).map(|_| KWeight::new(sample_rate)).collect(),
            ring: vec![vec![0.0; block_frames]; channels],
            ring_pos: 0,
            window_sum_sq: vec![0.0; channels],
            frames_seen: 0,
            blocks_ms: vec![Vec::new(); channels],
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn block_frames(&self) -> usize {
        self.block_frames
    }

    pub fn hop_frames(&self) -> usize {
        self.hop_frames
    }

    /// Feed interleaved float PCM; a trailing partial frame is ignored.
    pub fn push(&mut self, interleaved: &[f32]) {
        let frames = interleaved.len() / self.channels;
        for frame in 0..frames {
            let base = frame * self.channels;
            let overwrite = self.frames_seen >= self.block_frames;
            for ch in 0..self.channels {
                let y = self.filters[ch].process(interleaved[base + ch]);
                if overwrite {
                    let old = self.ring[ch][self.ring_pos];
                    self.window_sum_sq[ch] -= (old as f64) * (old as f64);
                }
                self.ring[ch][self.ring_pos] = y;
                let y64 = y as f64;
                self.window_sum_sq[ch] += y64 * y64;
            }
            self.ring_pos += 1;
            if self.ring_pos == self.block_frames {
                self.ring_pos = 0;
            }
            self.frames_seen += 1;
            if self.frames_seen >= self.block_frames
                && (self.frames_seen - self.block_frames).is_multiple_of(self.hop_frames)
            {
                let denom = self.block_frames as f64;
                for ch in 0..self.channels {
                    let ms = (self.window_sum_sq[ch] / denom).max(0.0);
                    self.blocks_ms[ch].push(ms);
                }
            }
        }
    }

    /// Compute the gated loudness result from the data pushed so far.
    pub fn finalize(&self) -> LoudnessResult {
        let per_channel_lufs: Vec<f64> = self
            .blocks_ms
            .iter()
            .map(|blocks| gated_loudness_from_ms(blocks))
            .collect();
        let lufs = if per_channel_lufs.is_empty() {
            FLOOR_LUFS
        } else {
            let mean = per_channel_lufs.iter().sum::<f64>() / per_channel_lufs.len() as f64;
            mean.max(FLOOR_LUFS)
        };
        LoudnessResult {
            lufs,
            per_channel_lufs,
            blocks_ms: self.blocks_ms.clone(),
        }
    }

    pub fn reset(&mut self) {
        for filter in &mut self.filters {
            filter.reset();
        }
        for ring in &mut self.ring {
            ring.fill(0.0);
        }
        self.window_sum_sq.fill(0.0);
        self.ring_pos = 0;
        self.frames_seen = 0;
        for blocks in &mut self.blocks_ms {
            blocks.clear();
        }
    }
}

/// One-shot convenience helper: measure interleaved float PCM.
pub fn measure_loudness(samples: &[f32], sample_rate: u32, channels: u16) -> LoudnessResult {
    let mut meter = LoudnessMeter::new(sample_rate, channels);
    meter.push(samples);
    meter.finalize()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    fn sine(amplitude: f32, freq_hz: f64, sample_rate: u32, channels: usize, frames: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * channels);
        for i in 0..frames {
            let t = i as f64 / sample_rate as f64;
            let s = (amplitude as f64 * (2.0 * PI * freq_hz * t).sin()) as f32;
            for _ in 0..channels {
                out.push(s);
            }
        }
        out
    }

    #[test]
    fn exact_48k_coefficients_match_spec() {
        let [shelf, high_pass] = KWeight::coeffs(48_000);
        assert_eq!(
            shelf,
            BiquadCoeffs {
                b0: 1.535_124_9,
                b1: -2.691_696_2,
                b2: 1.198_392_8,
                a1: -1.690_659_3,
                a2: 0.732_480_8,
            }
        );
        assert_eq!(
            high_pass,
            BiquadCoeffs {
                b0: 1.0,
                b1: -2.0,
                b2: 1.0,
                a1: -1.990_047_5,
                a2: 0.990_072_3,
            }
        );
    }

    #[test]
    fn sample_rate_aware_coefficients_are_stable_and_distinct() {
        let coeffs_44k = KWeight::coeffs(44_100);
        let coeffs_48k = KWeight::coeffs(48_000);
        assert_ne!(coeffs_44k, coeffs_48k);
        for c in coeffs_44k {
            assert!(c.b0.is_finite() && c.b1.is_finite() && c.b2.is_finite());
            assert!(c.a1.is_finite() && c.a2.is_finite());
            // Stable second-order section: poles inside the unit circle.
            assert!(c.a2.abs() < 1.0);
            assert!((c.a1).abs() < 1.0 + c.a2);
        }
        // A 1 kHz sine at 44.1 kHz should still measure close to the 48 kHz calibration.
        let samples = sine(1.0, 1000.0, 44_100, 1, 44_100 * 4);
        let result = measure_loudness(&samples, 44_100, 1);
        assert!((result.lufs - (-3.01)).abs() < 0.15, "lufs = {}", result.lufs);
    }

    #[test]
    fn mono_1khz_full_scale_sine_is_about_minus_3_lufs() {
        let samples = sine(1.0, 1000.0, 48_000, 1, 48_000 * 4);
        let result = measure_loudness(&samples, 48_000, 1);
        assert!(
            (result.lufs - (-3.01)).abs() < 0.1,
            "expected ~-3.01 LUFS, got {}",
            result.lufs
        );
        // 4 s = exactly 37 blocks at 400 ms / 100 ms hop.
        assert_eq!(result.block_count(), 37);
        assert_eq!(result.per_channel_lufs.len(), 1);
        // Soundpad dB = LUFS + 112.
        assert!((result.soundpad_db() - 108.99).abs() < 0.1);
    }

    #[test]
    fn stereo_result_is_mean_of_channel_loudness() {
        // Left: 0 dBFS sine, right: -20 dBFS sine.
        let frames = 48_000 * 2;
        let left = sine(1.0, 1000.0, 48_000, 1, frames);
        let right = sine(0.1, 1000.0, 48_000, 1, frames);
        let mut stereo = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            stereo.push(left[i]);
            stereo.push(right[i]);
        }
        let result = measure_loudness(&stereo, 48_000, 2);
        assert!((result.per_channel_lufs[0] - (-3.01)).abs() < 0.1);
        assert!((result.per_channel_lufs[1] - (-23.01)).abs() < 0.1);
        let expected_mean = (result.per_channel_lufs[0] + result.per_channel_lufs[1]) / 2.0;
        assert!((result.lufs - expected_mean).abs() < 1e-9);
    }

    #[test]
    fn block_alignment_is_400ms_with_100ms_hop() {
        let samples = sine(0.5, 1000.0, 48_000, 1, 48_000); // 1.0 s
        let result = measure_loudness(&samples, 48_000, 1);
        // floor((1.0 - 0.4) / 0.1) + 1 = 7 blocks.
        assert_eq!(result.block_count(), 7);

        let short = sine(0.5, 1000.0, 48_000, 1, 19_199); // just under 400 ms
        assert_eq!(measure_loudness(&short, 48_000, 1).lufs, FLOOR_LUFS);
        assert_eq!(measure_loudness(&short, 48_000, 1).block_count(), 0);
    }

    #[test]
    fn absolute_gate_drops_quiet_blocks_and_silence_is_floor() {
        assert_eq!(gated_loudness_from_ms(&[]), FLOOR_LUFS);
        assert_eq!(gated_loudness_from_ms(&[0.0, 0.0]), FLOOR_LUFS);
        let below_abs_gate = 10.0_f64.powf((-75.0 + 0.691) / 10.0);
        assert_eq!(gated_loudness_from_ms(&[below_abs_gate; 8]), FLOOR_LUFS);
    }

    #[test]
    fn relative_gate_drops_blocks_10_lu_below_first_stage_mean() {
        let ms_for = |lufs: f64| 10.0_f64.powf((lufs + 0.691) / 10.0);
        // First stage (above -70): one block at -20, one at -25, one at -50.
        // Mean ms -> about -21.3 LUFS, relative threshold about -31.3 LUFS, so
        // the -50 block is dropped and the remaining mean is close to -20/-25.
        let blocks = [ms_for(-20.0), ms_for(-25.0), ms_for(-50.0), 0.0, 0.0];
        let result = gated_loudness_from_ms(&blocks);
        let expected_mean_ms = (ms_for(-20.0) + ms_for(-25.0)) / 2.0;
        let expected = 10.0 * expected_mean_ms.log10() - 0.691;
        assert!((result - expected).abs() < 1e-9, "result = {result}, expected = {expected}");
        // The gated result is above the ungated first-stage mean because loud blocks win.
        let first_stage = (blocks[0] + blocks[1] + blocks[2]) / 3.0;
        let ungated = 10.0 * first_stage.log10() - 0.691;
        assert!(result > ungated);
    }

    #[test]
    fn loudness_uses_floor_for_zero_ms() {
        assert_eq!(block_loudness(0.0), FLOOR_LUFS);
        assert_eq!(block_loudness(-1.0), FLOOR_LUFS);
        assert_eq!(block_loudness(f64::NAN), FLOOR_LUFS);
        // Extremely quiet non-zero blocks clamp to the -112 floor.
        let tiny = 10.0_f64.powf((-130.0) / 10.0);
        assert_eq!(block_loudness(tiny), FLOOR_LUFS);
    }

    #[test]
    fn soundpad_db_conversion_helpers() {
        assert!((lufs_to_soundpad_db(-29.0) - 83.0).abs() < 1e-9);
        assert!((lufs_to_soundpad_db(-23.0) - 89.0).abs() < 1e-9);
        assert!((lufs_to_soundpad_db(-112.0) - 0.0).abs() < 1e-9);
        assert!((soundpad_db_to_lufs(83.0) - (-29.0)).abs() < 1e-9);
        assert!((soundpad_db_to_lufs(89.0) - (-23.0)).abs() < 1e-9);
        assert!((soundpad_db_to_lufs(96.0) - (-16.0)).abs() < 1e-9);
    }

    #[test]
    fn meter_reset_clears_state() {
        let samples = sine(1.0, 1000.0, 48_000, 1, 48_000);
        let mut meter = LoudnessMeter::new(48_000, 1);
        meter.push(&samples);
        assert!(meter.finalize().lufs > -4.0);
        meter.reset();
        assert_eq!(meter.finalize().lufs, FLOOR_LUFS);
        assert_eq!(meter.finalize().block_count(), 0);
    }
}
