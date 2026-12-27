//! Cross-platform audio injection engine, DSP pipeline, loudness normalization,
//! playback state machine, and platform backend traits.

pub mod backend;
pub mod cpal_backend;
pub mod decoder;
pub mod dsp;
pub mod loudness;
pub mod playback;
pub mod recorder;

pub use backend::{AudioBackend, AudioDeviceInfo, AudioError, DeviceKind, StubBackend, default_backend};
pub use cpal_backend::CpalBackend;
pub use decoder::{
    DecodedAudio, convert_channels_interleaved, decode_file, extract_waveform_peaks,
    resample_interleaved,
};
pub use dsp::{
    DynamicNormalizer, Envelope, FadeCurve, LevelMeter, SoftLimiter, VoiceMixer, apply_gain,
    clamp_fixed_db, clamp_karaoke_ms, clamp_ptt_delay_ms, clamp_target_db, db_to_linear,
    default_target_lufs, fixed_adjustment_db, fixed_gain, linear_to_db, mic_amp_linear,
    mix_frame_soft_clip, mix_voice_sample, soft_clip_ceiling,
};
pub use loudness::{
    Biquad, BiquadCoeffs, KWeight, LoudnessMeter, LoudnessResult, block_loudness,
    gated_loudness_from_ms, lufs_to_soundpad_db, measure_loudness, soundpad_db_to_lufs,
};
pub use playback::{
    PlaybackConfig, PlaybackEngine, PlaybackError, PlaybackStatus, SoundClip, ptt_delay_ms_for_routing,
    routes_mic, routes_speakers,
};
pub use recorder::{
    AudioRecorder, RecordedClip, RecorderConfig, RecorderError, RecordingFormat, RecordingSource,
    encode_flac_pcm16, encode_wav_pcm16,
};
