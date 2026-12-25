//! Pure-Rust DSP helpers (dB conversion, mixing, soft clipping).
//!
//! Exact normalization and limiter curves will be calibrated against Soundpad in Phase 1
//! (`docs/re/dsp-normalization.md`).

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
}
