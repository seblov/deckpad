use thiserror::Error;

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("audio backend not initialized: {0}")]
    NotInitialized(String),
    #[error("device not found: {0}")]
    DeviceNotFound(String),
    #[error("backend error: {0}")]
    Backend(String),
    #[error("decode error: {0}")]
    Decode(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Input,
    Output,
    VirtualMic,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub sample_rate: u32,
    pub channels: u16,
}

/// Platform abstraction for microphone injection and local monitor playback.
///
/// Concrete implementations:
/// - Linux: PipeWire virtual microphone (`DeckPad Mic`)
/// - Windows: `deckpad-win-apo` shared-memory transport + WASAPI/virtual-device fallback
/// - macOS: `deckpad-macos-hal` CoreAudio AudioServerPlugIn transport
pub trait AudioBackend: Send + Sync {
    fn name(&self) -> &'static str;
    fn list_devices(&self) -> Result<Vec<AudioDeviceInfo>, AudioError>;
    fn start(&mut self) -> Result<(), AudioError>;
    fn stop(&mut self) -> Result<(), AudioError>;
}

/// Null/stub backend used before platform drivers are attached or in headless unit tests.
#[derive(Debug, Default)]
pub struct StubBackend {
    running: bool,
}

impl AudioBackend for StubBackend {
    fn name(&self) -> &'static str {
        #[cfg(target_os = "linux")]
        {
            "linux-pipewire (stub)"
        }
        #[cfg(target_os = "windows")]
        {
            "windows-apo-or-wasapi (stub)"
        }
        #[cfg(target_os = "macos")]
        {
            "macos-coreaudio-hal (stub)"
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
        {
            "generic (stub)"
        }
    }

    fn list_devices(&self) -> Result<Vec<AudioDeviceInfo>, AudioError> {
        Ok(Vec::new())
    }

    fn start(&mut self) -> Result<(), AudioError> {
        self.running = true;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), AudioError> {
        self.running = false;
        Ok(())
    }
}

/// Returns the default platform audio backend.
///
/// - Linux: native PipeWire virtual microphone (`DeckPad Mic`) backend.
/// - Windows / macOS: CPAL when an OS audio host is available, otherwise `StubBackend`.
pub fn default_backend() -> Box<dyn AudioBackend> {
    #[cfg(target_os = "linux")]
    {
        Box::new(crate::linux_pipewire::PipeWireBackend::new())
    }
    #[cfg(not(target_os = "linux"))]
    {
        if <cpal::Host as cpal::traits::HostTrait>::is_available() {
            Box::new(crate::cpal_backend::CpalBackend::new())
        } else {
            Box::new(StubBackend::default())
        }
    }
}
