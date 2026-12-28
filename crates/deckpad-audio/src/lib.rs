//! Cross-platform audio injection engine, DSP pipeline, loudness normalization,
//! playback state machine, and platform backend traits.

pub mod apo_sink;
pub mod backend;
pub mod cpal_backend;
pub mod decoder;
pub mod dsp;
#[cfg(target_os = "linux")]
pub mod linux_pipewire;
pub mod loudness;
pub mod pipewire_graph;
pub mod playback;
pub mod recorder;

pub use apo_sink::{
    DEFAULT_APO_RING_DURATION_MS, FallbackMicSink, MicControlState, MicInjectionMode,
    MicInjectionSink, WindowsApoSink, create_windows_apo_sink_or_fallback,
    create_windows_apo_sink_with_probe, extract_windows_endpoint_guid,
    render_and_push_to_mic_sink,
};
pub use backend::{AudioBackend, AudioDeviceInfo, AudioError, DeviceKind, StubBackend, default_backend};
pub use cpal_backend::{CpalBackend, CpalVirtualOutputSink};
#[cfg(target_os = "linux")]
pub use linux_pipewire::PipeWireBackend;
pub use pipewire_graph::{
    AudioFormatSpec, ChannelPosition, DECKPAD_CAPTURE_STREAM_NAME, DECKPAD_INJECT_STREAM_NAME,
    DECKPAD_VIRTUAL_MIC_DESCRIPTION, DECKPAD_VIRTUAL_MIC_MEDIA_CLASS,
    DECKPAD_VIRTUAL_MIC_NODE_NAME, DesiredLink, FormatCapabilities, GraphLink, GraphNode,
    GraphPort, LinkPlan, OverrunPolicy, PcmRingBuffer, PipeWireGraph, PipeWireNodeConfig,
    PipeWireNodeProperties, PipeWireSampleFormat, PipeWireSession, PortDirection, RingBufferStats,
    SessionState, StreamState, TeardownPlan, VirtualMicBridge, decode_pw_bytes_to_f32,
    encode_f32_to_pw_bytes, negotiate_format,
};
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
