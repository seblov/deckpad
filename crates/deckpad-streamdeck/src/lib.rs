//! Direct native Elgato Stream Deck USB HID driver layer, key renderer, and unified virtual/physical deck manager.

pub mod actions;
pub mod animation;
pub mod codec;
pub mod device;
pub mod hid_protocol;
pub mod hidapi_transport;
pub mod manager;
pub mod plugin_host;
pub mod renderer;
pub mod transport;

pub use actions::{ActionExecutor, DeckEvent, DeckInput};
pub use animation::{
    AnimatedKeyTicker, AnimationFrameUpdate, DecodedGif, DecodedGifFrame, EncodedAnimationFrame,
    PreparedKeyAnimation, decode_gif_bytes, decode_gif_file,
};
pub use device::{
    DeviceDescriptor, ELGATO_DEVICES, ELGATO_VENDOR_ID, ImageFormat, ImageRotation, pid,
};
pub use hid_protocol::{HardwareInputReport, InputReportDecoder};
pub use hidapi_transport::{DiscoveredHidDeck, HidApiTransport, discover_elgato_devices};
pub use manager::{ConnectedDeck, DeckManager};
pub use plugin_host::{
    DiscoveredPlugin, ELGATO_ENCRYPTED_MAGIC, PluginActionManifest, PluginDeviceInfo, PluginError,
    PluginHost, PluginHostEvent, PluginManifest, PluginNodejsConfig, PluginStateManifest,
    deckpad_user_plugin_dir, default_plugin_dirs, discover_plugins, install_plugin_bundle,
    parse_plugin_manifest,
};
pub use renderer::{
    InfobarRenderer, InfobarState, KeyRenderer, PlaybackState, RgbaImage, TouchStripRenderer,
    TouchStripSegment,
};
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
