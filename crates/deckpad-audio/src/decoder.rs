//! Audio file decoding (Symphonia), sample-rate/channel conversion, and waveform peaks.

use std::fs::File;
use std::path::Path;

use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;

use crate::backend::AudioError;
use crate::loudness::measure_loudness;

/// Decoded audio converted to the requested playback format, with measured loudness.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedAudio {
    /// Interleaved `f32` samples at `target_sample_rate` and `channels`.
    pub samples: Vec<f32>,
    /// Native sample rate of the decoded file in Hz.
    pub original_sample_rate: u32,
    /// Sample rate of `samples` in Hz.
    pub target_sample_rate: u32,
    /// Channel count of `samples` (the target channel count).
    pub channels: u16,
    /// Clip duration in milliseconds.
    pub duration_ms: u64,
    /// Gated BS.1770 loudness in LUFS, measured on the native-rate source samples.
    pub lufs: f64,
}

/// Decode an audio file with Symphonia and convert it to `target_sample_rate` / `target_channels`.
///
/// Loudness is measured at the source's native sample rate and channel count before resampling.
/// Decoding errors on individual packets are skipped; I/O, probe, and unsupported-format errors fail.
pub fn decode_file(
    path: &Path,
    target_sample_rate: u32,
    target_channels: u16,
) -> Result<DecodedAudio, AudioError> {
    if target_sample_rate == 0 || target_channels == 0 {
        return Err(AudioError::Decode(
            "target sample rate and channel count must be non-zero".into(),
        ));
    }

    let file = File::open(path)
        .map_err(|err| AudioError::Decode(format!("failed to open {}: {err}", path.display())))?;
    let source = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|ext| ext.to_str()) {
        hint.with_extension(extension);
    }
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            source,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|err| {
            AudioError::Decode(format!("failed to probe {}: {err}", path.display()))
        })?;

    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| AudioError::Decode(format!("no audio track in {}", path.display())))?;
    let track_id = track.id;
    let codec_params = track
        .codec_params
        .as_ref()
        .and_then(|params| params.audio())
        .ok_or_else(|| {
            AudioError::Decode(format!("missing audio codec parameters in {}", path.display()))
        })?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(codec_params, &AudioDecoderOptions::default())
        .map_err(|err| {
            AudioError::Decode(format!(
                "unsupported audio codec in {}: {err}",
                path.display()
            ))
        })?;

    let mut native = Vec::<f32>::new();
    let mut original_sample_rate = 0u32;
    let mut source_channels = 0u16;

    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            Ok(None) => break,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(err) => {
                return Err(AudioError::Decode(format!(
                    "failed to read packet from {}: {err}",
                    path.display()
                )));
            }
        };
        if packet.track_id != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(buffer) => {
                let spec = buffer.spec();
                let rate = spec.rate();
                let channels = spec.channels().count();
                if rate == 0 || channels == 0 || channels > usize::from(u16::MAX) {
                    continue;
                }
                if original_sample_rate == 0 {
                    original_sample_rate = rate;
                    source_channels = channels as u16;
                } else if rate != original_sample_rate || channels != usize::from(source_channels) {
                    // Mid-stream format changes are skipped to keep one interleaved layout.
                    continue;
                }
                let start = native.len();
                native.resize(start + buffer.samples_interleaved(), 0.0);
                buffer.copy_to_slice_interleaved(&mut native[start..]);
            }
            Err(SymphoniaError::DecodeError(_)) | Err(SymphoniaError::IoError(_)) => continue,
            Err(err) => {
                return Err(AudioError::Decode(format!(
                    "failed to decode {}: {err}",
                    path.display()
                )));
            }
        }
    }

    if native.is_empty() || source_channels == 0 || original_sample_rate == 0 {
        return Err(AudioError::Decode(format!(
            "no audio samples decoded from {}",
            path.display()
        )));
    }

    let lufs = measure_loudness(&native, original_sample_rate, source_channels).lufs;
    let source_frames = native.len() / usize::from(source_channels);
    let duration_ms =
        (source_frames as u64).saturating_mul(1000) / u64::from(original_sample_rate);

    let at_target_rate =
        resample_interleaved(&native, source_channels, original_sample_rate, target_sample_rate);
    let samples = convert_channels_interleaved(&at_target_rate, source_channels, target_channels);
    if samples.len() < usize::from(target_channels) {
        return Err(AudioError::Decode(format!(
            "decoded clip from {} is too short",
            path.display()
        )));
    }

    Ok(DecodedAudio {
        samples,
        original_sample_rate,
        target_sample_rate,
        channels: target_channels,
        duration_ms,
        lufs,
    })
}

/// Resample interleaved `f32` PCM with Catmull-Rom cubic interpolation.
///
/// Returns the input unchanged when the rates match (or the input is empty/invalid).
pub fn resample_interleaved(
    samples: &[f32],
    channels: u16,
    source_rate: u32,
    target_rate: u32,
) -> Vec<f32> {
    let channels = usize::from(channels);
    if channels == 0
        || source_rate == 0
        || target_rate == 0
        || source_rate == target_rate
        || samples.is_empty()
    {
        return samples.to_vec();
    }
    let source_frames = samples.len() / channels;
    if source_frames == 0 {
        return Vec::new();
    }
    let target_frames = ((source_frames as u128 * u128::from(target_rate)
        + u128::from(source_rate) / 2)
        / u128::from(source_rate)) as usize;
    if target_frames == 0 {
        return Vec::new();
    }

    let step = f64::from(source_rate) / f64::from(target_rate);
    let max_index = (source_frames - 1) as isize;
    let mut out = Vec::with_capacity(target_frames * channels);
    for frame in 0..target_frames {
        let position = frame as f64 * step;
        let base = position.floor() as isize;
        let frac = position - base as f64;
        let frac2 = frac * frac;
        let frac3 = frac2 * frac;
        let w0 = (-0.5 * frac + frac2 - 0.5 * frac3) as f32;
        let w1 = (1.0 - 2.5 * frac2 + 1.5 * frac3) as f32;
        let w2 = (0.5 * frac + 2.0 * frac2 - 1.5 * frac3) as f32;
        let w3 = (-0.5 * frac2 + 0.5 * frac3) as f32;
        let i0 = (base - 1).clamp(0, max_index) as usize;
        let i1 = base.clamp(0, max_index) as usize;
        let i2 = (base + 1).clamp(0, max_index) as usize;
        let i3 = (base + 2).clamp(0, max_index) as usize;
        for ch in 0..channels {
            let p0 = samples[i0 * channels + ch];
            let p1 = samples[i1 * channels + ch];
            let p2 = samples[i2 * channels + ch];
            let p3 = samples[i3 * channels + ch];
            out.push(p0 * w0 + p1 * w1 + p2 * w2 + p3 * w3);
        }
    }
    out
}

/// Convert interleaved `f32` PCM between channel counts.
///
/// Mono to multi-channel duplicates the mono channel; multi-channel to a lower count averages the
/// source channels per frame; other upmixes cycle the source channels.
pub fn convert_channels_interleaved(
    samples: &[f32],
    source_channels: u16,
    target_channels: u16,
) -> Vec<f32> {
    let source = usize::from(source_channels);
    let target = usize::from(target_channels);
    if source == 0 || target == 0 || source == target {
        return samples.to_vec();
    }
    let frames = samples.len() / source;
    if frames == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(frames * target);
    if target <= source {
        let inv = 1.0 / source as f32;
        for frame in 0..frames {
            let base = frame * source;
            let value = samples[base..base + source].iter().sum::<f32>() * inv;
            for _ in 0..target {
                out.push(value);
            }
        }
    } else {
        for frame in 0..frames {
            let base = frame * source;
            for ch in 0..target {
                out.push(samples[base + ch % source]);
            }
        }
    }
    out
}

/// Extract normalized peak amplitudes (`0.0..=1.0`) for a GUI waveform display.
///
/// Splits the clip into `bins` equal frame ranges, takes the largest absolute sample across all
/// channels in each bin, and scales so the loudest bin is `1.0`. Silence returns all zeros.
pub fn extract_waveform_peaks(samples: &[f32], channels: u16, bins: usize) -> Vec<f32> {
    if bins == 0 {
        return Vec::new();
    }
    let channels = usize::from(channels.max(1));
    let frames = samples.len() / channels;
    if frames == 0 {
        return vec![0.0; bins];
    }
    let mut peaks = vec![0.0f32; bins];
    let mut max_peak = 0.0f32;
    for (bin, peak) in peaks.iter_mut().enumerate() {
        let start = bin * frames / bins;
        let end = ((bin + 1) * frames / bins).max(start + 1).min(frames);
        let mut bin_peak = 0.0f32;
        for frame in start..end {
            let base = frame * channels;
            for ch in 0..channels {
                let value = samples[base + ch].abs();
                if value.is_finite() && value > bin_peak {
                    bin_peak = value;
                }
            }
        }
        *peak = bin_peak;
        if bin_peak > max_peak {
            max_peak = bin_peak;
        }
    }
    if max_peak > 0.0 {
        for peak in &mut peaks {
            *peak = (*peak / max_peak).clamp(0.0, 1.0);
        }
    }
    peaks
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;
    use std::fs;
    use std::path::PathBuf;

    fn temp_wav(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("deckpad-audio-{}-{name}.wav", std::process::id()))
    }

    fn write_pcm16_wav(path: &Path, samples: &[f32], sample_rate: u32, channels: u16) {
        let data_len = (samples.len() * 2) as u32;
        let mut bytes = Vec::with_capacity(44 + data_len as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * u32::from(channels) * 2).to_le_bytes());
        bytes.extend_from_slice(&(channels * 2).to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for &sample in samples {
            let value = (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16;
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        fs::write(path, bytes).unwrap();
    }

    fn sine(freq_hz: f64, amplitude: f64, sample_rate: u32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| {
                (amplitude * (2.0 * PI * freq_hz * i as f64 / f64::from(sample_rate)).sin()) as f32
            })
            .collect()
    }

    #[test]
    fn decode_wav_resamples_and_upmixes_to_target() {
        let path = temp_wav("mono-44k");
        let source_rate = 44_100;
        let mono = sine(1000.0, 0.5, source_rate, source_rate as usize);
        write_pcm16_wav(&path, &mono, source_rate, 1);

        let decoded = decode_file(&path, 48_000, 2).unwrap();
        let _ = fs::remove_file(&path);

        assert_eq!(decoded.original_sample_rate, 44_100);
        assert_eq!(decoded.target_sample_rate, 48_000);
        assert_eq!(decoded.channels, 2);
        assert_eq!(decoded.duration_ms, 1000);
        assert_eq!(decoded.samples.len(), 48_000 * 2);

        let left: Vec<f32> = decoded.samples.iter().step_by(2).copied().collect();
        let right: Vec<f32> = decoded.samples.iter().skip(1).step_by(2).copied().collect();
        for (l, r) in left.iter().zip(&right) {
            assert!((l - r).abs() < 1e-6, "mono upmix mismatch: {l} vs {r}");
        }

        let crossings = left
            .windows(2)
            .filter(|window| window[0] <= 0.0 && window[1] > 0.0)
            .count();
        assert!((crossings as i32 - 1000).abs() <= 2, "crossings = {crossings}");
        let peak = left.iter().fold(0.0f32, |max, &sample| max.max(sample.abs()));
        assert!((peak - 0.5).abs() < 0.03, "peak = {peak}");
        // BS.1770: 0.5 amplitude 1 kHz sine is about -9.03 LUFS.
        assert!((decoded.lufs - (-9.03)).abs() < 0.3, "lufs = {}", decoded.lufs);
    }

    #[test]
    fn decode_wav_downmixes_stereo_and_downmixes_rate() {
        let path = temp_wav("stereo-48k");
        let frames = 48_000;
        let left = sine(1000.0, 0.4, 48_000, frames);
        let right = sine(1000.0, 0.2, 48_000, frames);
        let mut stereo = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            stereo.push(left[i]);
            stereo.push(right[i]);
        }
        write_pcm16_wav(&path, &stereo, 48_000, 2);

        let decoded = decode_file(&path, 24_000, 1).unwrap();
        let _ = fs::remove_file(&path);

        assert_eq!(decoded.original_sample_rate, 48_000);
        assert_eq!(decoded.target_sample_rate, 24_000);
        assert_eq!(decoded.channels, 1);
        assert_eq!(decoded.duration_ms, 1000);
        assert_eq!(decoded.samples.len(), 24_000);
        let peak = decoded
            .samples
            .iter()
            .fold(0.0f32, |max, &sample| max.max(sample.abs()));
        assert!((peak - 0.3).abs() < 0.03, "peak = {peak}");
        // Native stereo loudness: mean of ~-10.97 LUFS (L) and ~-16.99 LUFS (R).
        assert!((decoded.lufs - (-14.0)).abs() < 0.4, "lufs = {}", decoded.lufs);
    }

    #[test]
    fn decode_rejects_zero_target_and_missing_files() {
        let path = temp_wav("zero-target");
        write_pcm16_wav(&path, &[0.0; 16], 8_000, 1);
        assert!(matches!(decode_file(&path, 0, 2), Err(AudioError::Decode(_))));
        assert!(matches!(
            decode_file(&path, 48_000, 0),
            Err(AudioError::Decode(_))
        ));
        let _ = fs::remove_file(&path);
        assert!(matches!(
            decode_file(Path::new("definitely-missing-deckpad-audio.wav"), 48_000, 2),
            Err(AudioError::Decode(_))
        ));
    }

    #[test]
    fn resample_identity_length_and_constant_signal() {
        let stereo = vec![0.1, -0.2, 0.3, -0.4, 0.5, -0.6];
        assert_eq!(resample_interleaved(&stereo, 2, 48_000, 48_000), stereo);
        assert_eq!(resample_interleaved(&[], 2, 48_000, 44_100), Vec::<f32>::new());

        // 441 frames @ 44.1 kHz = 10 ms -> 480 frames @ 48 kHz.
        let mono = vec![0.25f32; 441];
        let up = resample_interleaved(&mono, 1, 44_100, 48_000);
        assert_eq!(up.len(), 480);
        assert!(up.iter().all(|&sample| (sample - 0.25).abs() < 1e-6));

        // 441 frames @ 48 kHz = 405.16875 frames @ 44.1 kHz -> rounded to 405.
        let down = resample_interleaved(&mono, 1, 48_000, 44_100);
        assert_eq!(down.len(), 405);
        assert!(down.iter().all(|&sample| (sample - 0.25).abs() < 1e-6));
    }

    #[test]
    fn resample_preserves_sine_frequency_48k_to_44k1() {
        let source_rate = 48_000;
        let target_rate = 44_100;
        let frames = 4_800;
        let input = sine(1000.0, 1.0, source_rate, frames);
        let output = resample_interleaved(&input, 1, source_rate, target_rate);
        assert_eq!(output.len(), 4_410);
        let mut max_error = 0.0f32;
        for (i, &sample) in output.iter().enumerate().skip(5).take(output.len() - 10) {
            let expected = (2.0 * PI * 1000.0 * i as f64 / f64::from(target_rate)).sin() as f32;
            max_error = max_error.max((sample - expected).abs());
        }
        assert!(max_error < 0.02, "max_error = {max_error}");
    }

    #[test]
    fn channel_conversion_handles_mono_stereo_and_generic() {
        assert_eq!(convert_channels_interleaved(&[], 1, 2), Vec::<f32>::new());
        assert_eq!(convert_channels_interleaved(&[0.1, 0.3], 2, 2), vec![0.1, 0.3]);
        assert_eq!(
            convert_channels_interleaved(&[0.1, -0.2], 1, 2),
            vec![0.1, 0.1, -0.2, -0.2]
        );
        let mono = convert_channels_interleaved(&[0.1, 0.3, -0.2, 0.0], 2, 1);
        assert_eq!(mono.len(), 2);
        assert!((mono[0] - 0.2).abs() < 1e-6);
        assert!((mono[1] - (-0.1)).abs() < 1e-6);

        let down = convert_channels_interleaved(&[0.1, 0.2, 0.3, 0.4], 4, 2);
        assert_eq!(down.len(), 2);
        assert!((down[0] - 0.25).abs() < 1e-6 && (down[1] - 0.25).abs() < 1e-6);
    }

    #[test]
    fn waveform_peaks_are_normalized_per_clip_bins() {
        assert_eq!(extract_waveform_peaks(&[], 1, 4), vec![0.0; 4]);
        assert_eq!(extract_waveform_peaks(&[0.5; 8], 1, 0), Vec::<f32>::new());
        assert_eq!(extract_waveform_peaks(&[0.0; 8], 2, 3), vec![0.0; 3]);

        let mut mono = vec![0.25f32; 50];
        mono.extend(vec![-0.5f32; 50]);
        let peaks = extract_waveform_peaks(&mono, 1, 2);
        assert_eq!(peaks.len(), 2);
        assert!((peaks[0] - 0.5).abs() < 1e-6, "peaks = {peaks:?}");
        assert!((peaks[1] - 1.0).abs() < 1e-6, "peaks = {peaks:?}");

        let stereo = [0.1f32, 0.4, -0.2, 0.2];
        assert_eq!(extract_waveform_peaks(&stereo, 2, 2), vec![1.0, 0.5]);

        let more_bins = extract_waveform_peaks(&[0.1, -0.5, 0.25], 1, 5);
        assert_eq!(more_bins.len(), 5);
        assert!(more_bins.iter().all(|&peak| (0.0..=1.0).contains(&peak)));
        let max = more_bins.iter().copied().fold(0.0f32, f32::max);
        assert!((max - 1.0).abs() < 1e-6, "max = {max}");
    }
}
