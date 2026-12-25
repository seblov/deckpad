//! Real-time-safe APO processing core mirroring `IAudioProcessingObjectRT::APOProcess`.

use std::sync::atomic::{AtomicBool, Ordering};

use crate::protocol::{ApoError, ApoRingBuffer};

/// Maximum microphone gain boost in dB (higher values are clamped to 30 dB).
pub const MAX_MIC_AMP_DB: f32 = 30.0;

/// Below this magnitude the soft-clipper is exactly transparent.
pub const SOFT_CLIP_KNEE: f32 = 0.9;

/// `APO_CONNECTION_PROPERTY.u32BufferFlags` values.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferFlag {
    Invalid = 0,
    Valid = 1,
    Silent = 2,
}

impl BufferFlag {
    pub fn from_u32(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Invalid),
            1 => Some(Self::Valid),
            2 => Some(Self::Silent),
            _ => None,
        }
    }

    pub fn as_u32(self) -> u32 {
        self as u32
    }
}

/// Converts `MicAmpInDb` to linear gain, clamping boost to [`MAX_MIC_AMP_DB`].
pub fn mic_gain_from_db(amp_db: f32) -> f32 {
    if amp_db.is_nan() {
        return 1.0;
    }
    let db = amp_db.min(MAX_MIC_AMP_DB);
    if db == 0.0 {
        return 1.0;
    }
    10.0_f32.powf(db / 20.0)
}

/// Transparent below [`SOFT_CLIP_KNEE`], smoothly saturating toward +/-1.0 above.
pub fn soft_clip(sample: f32) -> f32 {
    if !sample.is_finite() {
        return if sample.is_nan() {
            0.0
        } else if sample.is_sign_positive() {
            1.0
        } else {
            -1.0
        };
    }
    let magnitude = sample.abs();
    if magnitude <= SOFT_CLIP_KNEE {
        return sample;
    }
    let range = 1.0 - SOFT_CLIP_KNEE;
    let excess = (magnitude - SOFT_CLIP_KNEE) / range;
    let clipped = SOFT_CLIP_KNEE + range * excess.tanh();
    clipped.copysign(sample)
}

fn apply_gain_and_clip(samples: &mut [f32], gain: f32) {
    for sample in samples {
        *sample = soft_clip(*sample * gain);
    }
}

/// Per-instance APO processor state. `process_block` performs no allocation.
#[derive(Debug)]
pub struct ApoProcessor {
    sample_rate: u32,
    channels: u16,
    was_active: AtomicBool,
}

impl ApoProcessor {
    pub fn new(sample_rate: u32, channels: u16) -> Result<Self, ApoError> {
        if sample_rate == 0 {
            return Err(ApoError::InvalidSampleRate);
        }
        if channels == 0 {
            return Err(ApoError::InvalidChannels);
        }
        Ok(Self {
            sample_rate,
            channels,
            was_active: AtomicBool::new(false),
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    /// Processes one interleaved `f32` block in place from `input` to `output`.
    ///
    /// - `Invalid` input returns `Invalid` without touching `output`.
    /// - When the ring is absent, inactive, or format-mismatched, microphone
    ///   audio passes through untouched (`Silent` stays silent).
    /// - When active and injected samples are available, they are mixed with
    ///   `mic * mic_gain` (or replace the block in block-voice mode).
    /// - A `Silent` input becomes `Valid` when injected samples are consumed.
    /// - `output` is not modified when input/output slices are shorter than
    ///   `frames * channels`.
    pub fn process_block(
        &self,
        ring: Option<&ApoRingBuffer<'_>>,
        input_flag: BufferFlag,
        input: &[f32],
        output: &mut [f32],
        frames: usize,
    ) -> BufferFlag {
        if input_flag == BufferFlag::Invalid {
            return BufferFlag::Invalid;
        }
        let Some(total) = frames.checked_mul(self.channels as usize) else {
            return BufferFlag::Invalid;
        };
        if input.len() < total || output.len() < total {
            return BufferFlag::Invalid;
        }
        let input = &input[..total];
        let output = &mut output[..total];

        let active_ring = ring.filter(|ring| {
            let header = ring.header();
            header.sample_rate() == self.sample_rate
                && header.channels() == self.channels
                && header.is_active()
        });

        let Some(active) = active_ring else {
            if self.was_active.swap(false, Ordering::AcqRel)
                && let Some(ring) = ring
            {
                ring.drain();
            }
            if input_flag == BufferFlag::Silent {
                output.fill(0.0);
                return BufferFlag::Silent;
            }
            output.copy_from_slice(input);
            return BufferFlag::Valid;
        };

        self.was_active.store(true, Ordering::Release);

        if total == 0 {
            return if input_flag == BufferFlag::Silent {
                BufferFlag::Silent
            } else {
                BufferFlag::Valid
            };
        }

        let header = active.header();
        let mic_gain = mic_gain_from_db(header.mic_amp_db());
        let sound_gain = header.sound_gain();
        let block_voice = header.is_block_voice();
        let input_silent = input_flag == BufferFlag::Silent;

        let injected = active.pop_samples(output);

        if injected > 0 {
            if block_voice {
                apply_gain_and_clip(&mut output[..injected], sound_gain);
                output[injected..].fill(0.0);
            } else {
                if input_silent {
                    for sample in &mut output[..injected] {
                        *sample = soft_clip(*sample * sound_gain);
                    }
                } else {
                    for (dst, mic) in output[..injected].iter_mut().zip(&input[..injected]) {
                        *dst = soft_clip(*mic * mic_gain + *dst * sound_gain);
                    }
                }

                let tail = &mut output[injected..];
                if input_silent {
                    tail.fill(0.0);
                } else if mic_gain == 1.0 {
                    tail.copy_from_slice(&input[injected..]);
                } else {
                    for (dst, mic) in tail.iter_mut().zip(&input[injected..]) {
                        *dst = soft_clip(*mic * mic_gain);
                    }
                }
            }
            return BufferFlag::Valid;
        }

        // Active but injected audio underran: microphone passes through with gain.
        if input_silent {
            output.fill(0.0);
            return BufferFlag::Silent;
        }
        if mic_gain == 1.0 {
            output.copy_from_slice(input);
        } else {
            for (dst, mic) in output.iter_mut().zip(input) {
                *dst = soft_clip(*mic * mic_gain);
            }
        }
        BufferFlag::Valid
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ApoRingStorage;

    fn approx(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-5, "expected {b}, got {a}");
    }

    fn processor(channels: u16) -> ApoProcessor {
        ApoProcessor::new(48_000, channels).unwrap()
    }

    #[test]
    fn soft_clip_is_transparent_then_limits() {
        assert_eq!(soft_clip(0.0), 0.0);
        assert_eq!(soft_clip(0.5), 0.5);
        assert_eq!(soft_clip(-SOFT_CLIP_KNEE), -SOFT_CLIP_KNEE);
        assert_eq!(soft_clip(0.9), 0.9);

        let clipped = soft_clip(1.5);
        assert!(clipped > 0.9 && clipped < 1.0, "got {clipped}");
        assert_eq!(soft_clip(-1.5), -clipped);
        assert!(soft_clip(100.0) <= 1.0);
        assert!(soft_clip(100.0) > 0.99);
        assert_eq!(soft_clip(f32::INFINITY), 1.0);
        assert_eq!(soft_clip(f32::NEG_INFINITY), -1.0);
        assert_eq!(soft_clip(f32::NAN), 0.0);

        let mut previous = soft_clip(0.0);
        for step in 1..=40 {
            let value = soft_clip(step as f32 * 0.1);
            assert!(value >= previous, "not monotonic at {step}");
            previous = value;
        }
    }

    #[test]
    fn mic_gain_conversion_clamps_at_30_db() {
        assert_eq!(mic_gain_from_db(0.0), 1.0);
        assert_eq!(mic_gain_from_db(f32::NAN), 1.0);
        approx(mic_gain_from_db(6.0206), 2.0);
        approx(mic_gain_from_db(-6.0206), 0.5);
        approx(mic_gain_from_db(30.0), 10.0_f32.powf(1.5));
        assert_eq!(mic_gain_from_db(60.0), mic_gain_from_db(30.0));
        assert_eq!(mic_gain_from_db(1000.0), mic_gain_from_db(30.0));
    }

    #[test]
    fn invalid_input_leaves_output_untouched() {
        let storage = ApoRingStorage::new(48_000, 1, 8).unwrap();
        storage.header().set_active(true);
        storage.ring().push_samples(&[0.25, 0.25]);
        let proc = processor(1);
        let input = [0.5_f32, 0.5];
        let mut output = [9.0_f32; 2];
        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Invalid,
            &input,
            &mut output,
            2,
        );
        assert_eq!(flag, BufferFlag::Invalid);
        assert_eq!(output, [9.0, 9.0]);
        assert_eq!(storage.ring().available_samples(), 2);

        let mut untouched = [7.0_f32; 2];
        assert_eq!(
            proc.process_block(
                Some(&storage.ring()),
                BufferFlag::Valid,
                &input[..1],
                &mut untouched,
                2
            ),
            BufferFlag::Invalid
        );
        assert_eq!(untouched, [7.0, 7.0]);
        assert_eq!(
            proc.process_block(
                Some(&storage.ring()),
                BufferFlag::Valid,
                &input,
                &mut untouched[..1],
                2
            ),
            BufferFlag::Invalid
        );
        assert_eq!(untouched, [7.0, 7.0]);
    }

    #[test]
    fn inactive_ring_passes_microphone_through() {
        let storage = ApoRingStorage::new(48_000, 2, 16).unwrap();
        storage.header().set_mic_amp_db(12.0);
        storage.ring().push_samples(&[0.9, 0.9, 0.9, 0.9]);
        let proc = processor(2);
        let input = [0.1_f32, -0.2, 0.3, -0.4];
        let mut output = [0.0_f32; 4];

        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Valid,
            &input,
            &mut output,
            2,
        );
        assert_eq!(flag, BufferFlag::Valid);
        assert_eq!(output, input);
        // Inactive mode neither consumes nor applies gain.
        assert_eq!(storage.ring().available_samples(), 4);

        let mut silent_out = [5.0_f32; 4];
        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Silent,
            &input,
            &mut silent_out,
            2,
        );
        assert_eq!(flag, BufferFlag::Silent);
        assert_eq!(silent_out, [0.0; 4]);

        assert_eq!(
            proc.process_block(None, BufferFlag::Valid, &input, &mut output, 2),
            BufferFlag::Valid
        );
        assert_eq!(output, input);
    }

    #[test]
    fn active_underrun_applies_mic_gain() {
        let storage = ApoRingStorage::new(48_000, 1, 8).unwrap();
        storage.header().set_active(true);
        let proc = processor(1);
        let input = [0.2_f32, -0.3, 0.0, 0.4];
        let mut output = [0.0_f32; 4];

        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Valid,
            &input,
            &mut output,
            4,
        );
        assert_eq!(flag, BufferFlag::Valid);
        assert_eq!(output, input);

        storage.header().set_mic_amp_db(6.0206);
        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Valid,
            &input,
            &mut output,
            4,
        );
        assert_eq!(flag, BufferFlag::Valid);
        approx(output[0], 0.4);
        approx(output[1], -0.6);
        approx(output[2], 0.0);
        approx(output[3], 0.8);

        let mut silent_out = [1.0_f32; 4];
        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Silent,
            &input,
            &mut silent_out,
            4,
        );
        assert_eq!(flag, BufferFlag::Silent);
        assert_eq!(silent_out, [0.0; 4]);
    }

    #[test]
    fn active_mix_adds_injected_audio() {
        let storage = ApoRingStorage::new(48_000, 2, 16).unwrap();
        storage.header().set_active(true);
        storage.ring().push_samples(&[0.1, 0.2, 0.3, 0.4, 0.9, 0.9]);
        let proc = processor(2);
        let input = [0.5_f32, 0.25, 0.1, 0.2];
        let mut output = [0.0_f32; 4];

        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Valid,
            &input,
            &mut output,
            2,
        );
        assert_eq!(flag, BufferFlag::Valid);
        approx(output[0], 0.6);
        approx(output[1], 0.45);
        approx(output[2], 0.4);
        approx(output[3], 0.6);
        assert_eq!(storage.ring().available_samples(), 2);
    }

    #[test]
    fn active_mix_uses_clamped_mic_gain() {
        let storage = ApoRingStorage::new(48_000, 1, 8).unwrap();
        storage.header().set_active(true);
        storage.header().set_mic_amp_db(60.0);
        storage.ring().push_samples(&[0.1, 0.2]);
        let proc = processor(1);
        let input = [0.01_f32, 0.02];
        let mut output = [0.0_f32; 2];

        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Valid,
            &input,
            &mut output,
            2,
        );
        assert_eq!(flag, BufferFlag::Valid);
        let clamped_gain = 10.0_f32.powf(1.5);
        approx(output[0], 0.01 * clamped_gain + 0.1);
        approx(output[1], 0.02 * clamped_gain + 0.2);
        // Unclamped 60 dB would have driven both samples into saturation.
        assert!(output[0] < 0.9 && output[1] < 0.9);
    }

    #[test]
    fn active_mix_soft_clips_sums() {
        let storage = ApoRingStorage::new(48_000, 1, 8).unwrap();
        storage.header().set_active(true);
        storage.ring().push_samples(&[0.9, -0.9]);
        let proc = processor(1);
        let input = [0.9_f32, -0.9];
        let mut output = [0.0_f32; 2];

        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Valid,
            &input,
            &mut output,
            2,
        );
        assert_eq!(flag, BufferFlag::Valid);
        assert!(output[0] > 0.9 && output[0] <= 1.0, "got {}", output[0]);
        assert!(output[1] < -0.9 && output[1] >= -1.0, "got {}", output[1]);
        approx(output[0], -output[1]);
    }

    #[test]
    fn mix_respects_sound_gain() {
        let storage = ApoRingStorage::new(48_000, 1, 8).unwrap();
        storage.header().set_active(true);
        storage.header().set_sound_gain(0.5);
        storage.ring().push_samples(&[0.4]);
        let proc = processor(1);
        let input = [0.2_f32];
        let mut output = [0.0_f32; 1];
        assert_eq!(
            proc.process_block(
                Some(&storage.ring()),
                BufferFlag::Valid,
                &input,
                &mut output,
                1
            ),
            BufferFlag::Valid
        );
        approx(output[0], 0.4);
    }

    #[test]
    fn block_voice_replaces_microphone() {
        let storage = ApoRingStorage::new(48_000, 2, 16).unwrap();
        storage.header().set_active(true);
        storage.header().set_block_voice(true);
        storage.ring().push_samples(&[0.1, -0.2, 0.3, -0.4]);
        let proc = processor(2);
        let input = [0.5_f32; 4];
        let mut output = [0.0_f32; 4];

        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Valid,
            &input,
            &mut output,
            2,
        );
        assert_eq!(flag, BufferFlag::Valid);
        assert_eq!(output, [0.1, -0.2, 0.3, -0.4]);
        assert_eq!(storage.ring().available_samples(), 0);
    }

    #[test]
    fn block_voice_partial_block_zeros_tail() {
        let storage = ApoRingStorage::new(48_000, 1, 8).unwrap();
        storage.header().set_active(true);
        storage.header().set_block_voice(true);
        storage.ring().push_samples(&[0.25]);
        let proc = processor(1);
        let input = [0.5_f32, 0.5, 0.5];
        let mut output = [9.0_f32; 3];

        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Valid,
            &input,
            &mut output,
            3,
        );
        assert_eq!(flag, BufferFlag::Valid);
        assert_eq!(output, [0.25, 0.0, 0.0]);

        // Next block underruns: microphone returns with mic gain.
        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Valid,
            &input,
            &mut output,
            3,
        );
        assert_eq!(flag, BufferFlag::Valid);
        assert_eq!(output, input);
    }

    #[test]
    fn silent_input_is_promoted_when_injected_audio_present() {
        let storage = ApoRingStorage::new(48_000, 1, 8).unwrap();
        storage.header().set_active(true);
        storage.ring().push_samples(&[0.1, 0.2]);
        let proc = processor(1);
        let input = [0.0_f32; 2];
        let mut output = [0.0_f32; 2];

        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Silent,
            &input,
            &mut output,
            2,
        );
        assert_eq!(flag, BufferFlag::Valid);
        approx(output[0], 0.1);
        approx(output[1], 0.2);

        let mut next = [0.0_f32; 2];
        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Silent,
            &input,
            &mut next,
            2,
        );
        assert_eq!(flag, BufferFlag::Silent);
        assert_eq!(next, [0.0, 0.0]);
    }

    #[test]
    fn silent_input_mix_uses_only_injected_audio_with_partial_tail_zeroed() {
        let storage = ApoRingStorage::new(48_000, 1, 8).unwrap();
        storage.header().set_active(true);
        storage.ring().push_samples(&[0.3]);
        let proc = processor(1);
        let input = [0.0_f32; 3];
        let mut output = [9.0_f32; 3];

        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Silent,
            &input,
            &mut output,
            3,
        );
        assert_eq!(flag, BufferFlag::Valid);
        approx(output[0], 0.3);
        assert_eq!(output[1], 0.0);
        assert_eq!(output[2], 0.0);
    }

    #[test]
    fn silent_input_stays_silent_when_block_voice_underruns() {
        let storage = ApoRingStorage::new(48_000, 1, 8).unwrap();
        storage.header().set_active(true);
        storage.header().set_block_voice(true);
        storage.header().set_mic_amp_db(12.0);
        let proc = processor(1);
        let input = [0.0_f32; 2];
        let mut output = [4.0_f32; 2];
        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Silent,
            &input,
            &mut output,
            2,
        );
        assert_eq!(flag, BufferFlag::Silent);
        assert_eq!(output, [0.0, 0.0]);
    }

    #[test]
    fn format_mismatch_bypasses_ring() {
        let storage = ApoRingStorage::new(44_100, 1, 8).unwrap();
        storage.header().set_active(true);
        storage.header().set_mic_amp_db(12.0);
        storage.ring().push_samples(&[0.9, 0.9]);
        let proc = processor(1);
        let input = [0.2_f32, -0.1];
        let mut output = [0.0_f32; 2];

        let flag = proc.process_block(
            Some(&storage.ring()),
            BufferFlag::Valid,
            &input,
            &mut output,
            2,
        );
        assert_eq!(flag, BufferFlag::Valid);
        assert_eq!(output, input);
        assert_eq!(storage.ring().available_samples(), 2);

        let stereo = processor(2);
        assert_eq!(
            stereo.process_block(
                Some(&storage.ring()),
                BufferFlag::Valid,
                &input,
                &mut output,
                1
            ),
            BufferFlag::Valid
        );
        assert_eq!(output, input);
    }

    #[test]
    fn deactivation_drains_stale_audio() {
        let storage = ApoRingStorage::new(48_000, 1, 8).unwrap();
        storage.header().set_active(true);
        storage.ring().push_samples(&[0.25, 0.25, 0.25, 0.25]);
        let proc = processor(1);
        let input = [0.1_f32];
        let mut output = [0.0_f32; 1];

        assert_eq!(
            proc.process_block(
                Some(&storage.ring()),
                BufferFlag::Valid,
                &input,
                &mut output,
                1
            ),
            BufferFlag::Valid
        );
        approx(output[0], 0.35);
        assert_eq!(storage.ring().available_samples(), 3);

        storage.header().set_active(false);
        assert_eq!(
            proc.process_block(
                Some(&storage.ring()),
                BufferFlag::Valid,
                &input,
                &mut output,
                1
            ),
            BufferFlag::Valid
        );
        approx(output[0], 0.1);
        assert_eq!(storage.ring().available_samples(), 0);

        storage.header().set_active(true);
        assert_eq!(
            proc.process_block(
                Some(&storage.ring()),
                BufferFlag::Valid,
                &input,
                &mut output,
                1
            ),
            BufferFlag::Valid
        );
        approx(output[0], 0.1);
    }

    #[test]
    fn zero_frames_and_constructor_validation() {
        let proc = processor(2);
        let mut output = [3.0_f32; 2];
        assert_eq!(
            proc.process_block(None, BufferFlag::Valid, &[], &mut output, 0),
            BufferFlag::Valid
        );
        assert_eq!(output, [3.0, 3.0]);
        assert_eq!(
            proc.process_block(None, BufferFlag::Silent, &[], &mut output, 0),
            BufferFlag::Silent
        );
        assert_eq!(
            proc.process_block(None, BufferFlag::Invalid, &[], &mut output, 0),
            BufferFlag::Invalid
        );

        assert_eq!(
            ApoProcessor::new(0, 2).unwrap_err(),
            ApoError::InvalidSampleRate
        );
        assert_eq!(
            ApoProcessor::new(48_000, 0).unwrap_err(),
            ApoError::InvalidChannels
        );
        assert_eq!(BufferFlag::from_u32(0), Some(BufferFlag::Invalid));
        assert_eq!(BufferFlag::from_u32(1), Some(BufferFlag::Valid));
        assert_eq!(BufferFlag::from_u32(2), Some(BufferFlag::Silent));
        assert_eq!(BufferFlag::from_u32(3), None);
        assert_eq!(BufferFlag::Silent.as_u32(), 2);
    }
}
