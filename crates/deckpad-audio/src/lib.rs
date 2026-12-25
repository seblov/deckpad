//! Cross-platform audio injection engine, DSP pipeline, and platform backend traits.

pub mod backend;
pub mod dsp;

pub use backend::{AudioBackend, AudioDeviceInfo, AudioError, DeviceKind, default_backend};
pub use dsp::{db_to_linear, linear_to_db, mix_frame_soft_clip};
