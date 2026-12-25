//! Direct native Elgato Stream Deck USB HID driver layer, key renderer, and unified virtual/physical deck manager.

pub mod actions;
pub mod codec;
pub mod device;
pub mod hid_protocol;
pub mod hidapi_transport;
pub mod manager;
pub mod renderer;
pub mod transport;

pub use actions::{ActionExecutor, DeckEvent, DeckInput};
pub use device::{
    DeviceDescriptor, ELGATO_DEVICES, ELGATO_VENDOR_ID, ImageFormat, ImageRotation, pid,
};
pub use hidapi_transport::{DiscoveredHidDeck, HidApiTransport, discover_elgato_devices};
pub use manager::{ConnectedDeck, DeckManager};
pub use renderer::{KeyRenderer, PlaybackState, RgbaImage};
pub use transport::{HidTransport, MemoryTransport};

use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum StreamDeckError {
    #[error("deck not found: {0}")]
    DeckNotFound(String),
    #[error("deck already connected: {0}")]
    DeckAlreadyConnected(String),
    #[error("HID transport error: {0}")]
    Hid(String),
    #[error("page index out of range: {0}")]
    PageOutOfRange(usize),
    #[error("folder not found: {0}")]
    FolderNotFound(Uuid),
    #[error("key index {key_index} out of range for deck with {key_count} keys")]
    KeyOutOfRange { key_index: usize, key_count: usize },
    #[error("virtual deck dimensions must be non-zero, got {rows}x{cols}")]
    InvalidVirtualDeck { rows: u8, cols: u8 },
    #[error("unsupported device: {0}")]
    UnsupportedDevice(String),
    #[error("image encoding error: {0}")]
    ImageEncoding(String),
}
