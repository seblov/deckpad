//! Real USB HID transport for physical Elgato Stream Decks backed by `hidapi`.

use crate::StreamDeckError;
use crate::device::{DeviceDescriptor, ELGATO_VENDOR_ID};
use crate::transport::HidTransport;
use deckpad_core::deck::DeckDeviceKind;
use hidapi::{HidApi, HidDevice};
use std::ffi::CString;

const INPUT_REPORT_BUF_LEN: usize = 1024;

/// A physical Elgato Stream Deck enumerated on the USB/HID bus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredHidDeck {
    pub path: String,
    pub serial: Option<String>,
    pub product_id: u16,
    pub kind: DeckDeviceKind,
    pub descriptor: &'static DeviceDescriptor,
}

fn hid_error(err: impl std::fmt::Display) -> StreamDeckError {
    StreamDeckError::Hid(err.to_string())
}

/// Enumerate connected Elgato Stream Decks with a known [`DeviceDescriptor`],
/// ordered by HID path for deterministic attachment.
pub fn discover_elgato_devices() -> Result<Vec<DiscoveredHidDeck>, StreamDeckError> {
    let api = HidApi::new().map_err(hid_error)?;
    let mut decks: Vec<DiscoveredHidDeck> = api
        .device_list()
        .filter(|info| info.vendor_id() == ELGATO_VENDOR_ID)
        .filter_map(|info| {
            let descriptor = DeviceDescriptor::from_product_id(info.product_id())?;
            Some(DiscoveredHidDeck {
                path: info.path().to_string_lossy().into_owned(),
                serial: info.serial_number().map(str::to_string),
                product_id: info.product_id(),
                kind: descriptor.kind,
                descriptor,
            })
        })
        .collect();
    decks.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(decks)
}

/// [`HidTransport`] backed by an open `hidapi` device handle.
#[derive(Debug)]
pub struct HidApiTransport {
    device: HidDevice,
}

impl HidApiTransport {
    /// Open a physical HID device by the path reported by [`discover_elgato_devices`].
    pub fn open_path(path: &str) -> Result<Self, StreamDeckError> {
        let api = HidApi::new().map_err(hid_error)?;
        let path = CString::new(path).map_err(hid_error)?;
        let device = api.open_path(&path).map_err(hid_error)?;
        Ok(Self { device })
    }
}

impl HidTransport for HidApiTransport {
    fn write_report(&mut self, report: &[u8]) -> Result<(), StreamDeckError> {
        self.device.write(report).map(|_| ()).map_err(hid_error)
    }

    fn write_feature_report(&mut self, data: &[u8]) -> Result<(), StreamDeckError> {
        self.device.send_feature_report(data).map_err(hid_error)
    }

    fn read_report(&mut self, timeout_ms: u64) -> Result<Option<Vec<u8>>, StreamDeckError> {
        let mut buf = vec![0u8; INPUT_REPORT_BUF_LEN];
        let timeout_ms = timeout_ms.min(i32::MAX as u64) as i32;
        let len = self
            .device
            .read_timeout(&mut buf, timeout_ms)
            .map_err(hid_error)?;
        buf.truncate(len);
        Ok((len > 0).then_some(buf))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discover_elgato_devices_smoke() {
        let decks = discover_elgato_devices().expect("hidapi enumeration should succeed");
        for deck in &decks {
            assert_eq!(deck.descriptor.product_id, deck.product_id);
            assert_eq!(deck.descriptor.kind, deck.kind);
            assert_eq!(
                DeviceDescriptor::from_vendor_product(ELGATO_VENDOR_ID, deck.product_id),
                Some(deck.descriptor)
            );
        }
    }

    #[test]
    fn open_path_rejects_invalid_paths() {
        let err = HidApiTransport::open_path(r"\\?\deckpad-nonexistent-hid-path").unwrap_err();
        assert!(matches!(err, StreamDeckError::Hid(_)));

        let err = HidApiTransport::open_path("bad\0path").unwrap_err();
        assert!(matches!(err, StreamDeckError::Hid(_)));
    }
}
