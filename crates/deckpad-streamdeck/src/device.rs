//! Elgato Stream Deck hardware descriptors: USB product IDs, key dimensions,
//! image format, and upload orientation for each supported model.

use deckpad_core::deck::DeckDeviceKind;

/// Elgato USB Vendor ID.
pub const ELGATO_VENDOR_ID: u16 = 0x0FD9;

/// Elgato USB Product IDs.
pub mod pid {
    pub const ORIGINAL: u16 = 0x0060;
    pub const ORIGINAL_V2: u16 = 0x006D;
    pub const MINI: u16 = 0x0063;
    pub const MINI_MK2: u16 = 0x0090;
    pub const XL: u16 = 0x006C;
    pub const XL_V2: u16 = 0x008F;
    pub const MK2: u16 = 0x0080;
    pub const PLUS: u16 = 0x0084;
    pub const PEDAL: u16 = 0x0086;
    pub const NEO: u16 = 0x009A;
}

/// Image encoding expected by a device's key upload command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    Bmp,
    Jpeg,
}

/// Rotation applied to a key image before upload so it appears upright on the key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageRotation {
    None,
    /// Rotate the rendered image 90 degrees clockwise (Stream Deck Mini family).
    Clockwise90,
    /// Rotate the rendered image 180 degrees (Classic, XL, and Neo families).
    Rotate180,
}

/// Static hardware description for one physical Stream Deck model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceDescriptor {
    pub kind: DeckDeviceKind,
    pub product_id: u16,
    pub name: &'static str,
    /// LCD key image dimensions `(width, height)`; `None` for display-less devices (Pedal).
    pub key_size: Option<(u16, u16)>,
    /// Key image encoding; `None` for display-less devices (Pedal).
    pub image_format: Option<ImageFormat>,
    pub image_rotation: ImageRotation,
    pub dial_count: u8,
}

/// Supported Elgato hardware table. Variant PIDs share a descriptor kind.
pub const ELGATO_DEVICES: &[DeviceDescriptor] = &[
    DeviceDescriptor {
        kind: DeckDeviceKind::ElgatoMini,
        product_id: pid::MINI,
        name: "Stream Deck Mini",
        key_size: Some((80, 80)),
        image_format: Some(ImageFormat::Bmp),
        image_rotation: ImageRotation::Clockwise90,
        dial_count: 0,
    },
    DeviceDescriptor {
        kind: DeckDeviceKind::ElgatoOriginal,
        product_id: pid::ORIGINAL,
        name: "Stream Deck (Original)",
        key_size: Some((72, 72)),
        image_format: Some(ImageFormat::Bmp),
        image_rotation: ImageRotation::Rotate180,
        dial_count: 0,
    },
    DeviceDescriptor {
        kind: DeckDeviceKind::ElgatoMk2,
        product_id: pid::MK2,
        name: "Stream Deck MK.2",
        key_size: Some((72, 72)),
        image_format: Some(ImageFormat::Jpeg),
        image_rotation: ImageRotation::Rotate180,
        dial_count: 0,
    },
    DeviceDescriptor {
        kind: DeckDeviceKind::ElgatoMk2,
        product_id: pid::ORIGINAL_V2,
        name: "Stream Deck (Original V2)",
        key_size: Some((72, 72)),
        image_format: Some(ImageFormat::Jpeg),
        image_rotation: ImageRotation::Rotate180,
        dial_count: 0,
    },
    DeviceDescriptor {
        kind: DeckDeviceKind::ElgatoXl,
        product_id: pid::XL,
        name: "Stream Deck XL",
        key_size: Some((96, 96)),
        image_format: Some(ImageFormat::Jpeg),
        image_rotation: ImageRotation::Rotate180,
        dial_count: 0,
    },
    DeviceDescriptor {
        kind: DeckDeviceKind::ElgatoXl,
        product_id: pid::XL_V2,
        name: "Stream Deck XL V2",
        key_size: Some((96, 96)),
        image_format: Some(ImageFormat::Jpeg),
        image_rotation: ImageRotation::Rotate180,
        dial_count: 0,
    },
    DeviceDescriptor {
        kind: DeckDeviceKind::ElgatoPlus,
        product_id: pid::PLUS,
        name: "Stream Deck Plus",
        key_size: Some((120, 120)),
        image_format: Some(ImageFormat::Jpeg),
        image_rotation: ImageRotation::None,
        dial_count: 4,
    },
    DeviceDescriptor {
        kind: DeckDeviceKind::ElgatoNeo,
        product_id: pid::NEO,
        name: "Stream Deck Neo",
        key_size: Some((96, 96)),
        image_format: Some(ImageFormat::Jpeg),
        image_rotation: ImageRotation::Rotate180,
        dial_count: 0,
    },
    DeviceDescriptor {
        kind: DeckDeviceKind::ElgatoPedal,
        product_id: pid::PEDAL,
        name: "Stream Deck Pedal",
        key_size: None,
        image_format: None,
        image_rotation: ImageRotation::None,
        dial_count: 0,
    },
    DeviceDescriptor {
        kind: DeckDeviceKind::ElgatoMini,
        product_id: pid::MINI_MK2,
        name: "Stream Deck Mini MK.2",
        key_size: Some((80, 80)),
        image_format: Some(ImageFormat::Bmp),
        image_rotation: ImageRotation::Clockwise90,
        dial_count: 0,
    },
];

impl DeviceDescriptor {
    /// Primary descriptor for a device kind; `None` for virtual decks.
    pub fn for_kind(kind: DeckDeviceKind) -> Option<&'static DeviceDescriptor> {
        ELGATO_DEVICES.iter().find(|d| d.kind == kind)
    }

    /// Descriptor for an Elgato USB product ID (any known hardware revision).
    pub fn from_product_id(product_id: u16) -> Option<&'static DeviceDescriptor> {
        ELGATO_DEVICES.iter().find(|d| d.product_id == product_id)
    }

    /// Descriptor lookup that also validates the USB vendor ID.
    pub fn from_vendor_product(
        vendor_id: u16,
        product_id: u16,
    ) -> Option<&'static DeviceDescriptor> {
        if vendor_id != ELGATO_VENDOR_ID {
            return None;
        }
        Self::from_product_id(product_id)
    }

    /// Touchstrip LCD dimensions `(width, height)` for Stream Deck+ (`800x100`).
    pub fn touchstrip_size(&self) -> Option<(u16, u16)> {
        match self.kind {
            DeckDeviceKind::ElgatoPlus => Some((800, 100)),
            _ => None,
        }
    }

    /// Infobar LCD dimensions `(width, height)` for Stream Deck Neo (`248x58`).
    pub fn infobar_size(&self) -> Option<(u16, u16)> {
        match self.kind {
            DeckDeviceKind::ElgatoNeo => Some((248, 58)),
            _ => None,
        }
    }

    /// Number of capacitive touch points on the device (`2` on Stream Deck Neo).
    pub fn touch_point_count(&self) -> u8 {
        match self.kind {
            DeckDeviceKind::ElgatoNeo => 2,
            _ => 0,
        }
    }

    pub fn has_touchstrip(&self) -> bool {
        self.touchstrip_size().is_some()
    }

    pub fn has_infobar(&self) -> bool {
        self.infobar_size().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(kind: DeckDeviceKind) -> (u16, Option<(u16, u16)>, Option<ImageFormat>, ImageRotation) {
        let d = DeviceDescriptor::for_kind(kind).expect("descriptor for kind");
        (d.product_id, d.key_size, d.image_format, d.image_rotation)
    }

    #[test]
    fn elgato_vendor_id_matches_usb_spec() {
        assert_eq!(ELGATO_VENDOR_ID, 0x0FD9);
    }

    #[test]
    fn descriptor_table_matches_hardware_specs() {
        assert_eq!(
            spec(DeckDeviceKind::ElgatoMini),
            (
                pid::MINI,
                Some((80, 80)),
                Some(ImageFormat::Bmp),
                ImageRotation::Clockwise90
            )
        );
        assert_eq!(
            spec(DeckDeviceKind::ElgatoOriginal),
            (
                pid::ORIGINAL,
                Some((72, 72)),
                Some(ImageFormat::Bmp),
                ImageRotation::Rotate180
            )
        );
        assert_eq!(
            spec(DeckDeviceKind::ElgatoMk2),
            (
                pid::MK2,
                Some((72, 72)),
                Some(ImageFormat::Jpeg),
                ImageRotation::Rotate180
            )
        );
        assert_eq!(
            spec(DeckDeviceKind::ElgatoXl),
            (
                pid::XL,
                Some((96, 96)),
                Some(ImageFormat::Jpeg),
                ImageRotation::Rotate180
            )
        );
        assert_eq!(
            spec(DeckDeviceKind::ElgatoPlus),
            (
                pid::PLUS,
                Some((120, 120)),
                Some(ImageFormat::Jpeg),
                ImageRotation::None
            )
        );
        assert_eq!(
            spec(DeckDeviceKind::ElgatoNeo),
            (
                pid::NEO,
                Some((96, 96)),
                Some(ImageFormat::Jpeg),
                ImageRotation::Rotate180
            )
        );
        assert_eq!(
            spec(DeckDeviceKind::ElgatoPedal),
            (pid::PEDAL, None, None, ImageRotation::None)
        );
    }

    #[test]
    fn variant_pids_and_vendor_lookup_resolve_to_same_kind() {
        for (product_id, kind) in [
            (pid::MINI, DeckDeviceKind::ElgatoMini),
            (pid::MINI_MK2, DeckDeviceKind::ElgatoMini),
            (pid::ORIGINAL, DeckDeviceKind::ElgatoOriginal),
            (pid::ORIGINAL_V2, DeckDeviceKind::ElgatoMk2),
            (pid::MK2, DeckDeviceKind::ElgatoMk2),
            (pid::XL, DeckDeviceKind::ElgatoXl),
            (pid::XL_V2, DeckDeviceKind::ElgatoXl),
            (pid::PLUS, DeckDeviceKind::ElgatoPlus),
            (pid::NEO, DeckDeviceKind::ElgatoNeo),
            (pid::PEDAL, DeckDeviceKind::ElgatoPedal),
        ] {
            let d = DeviceDescriptor::from_vendor_product(ELGATO_VENDOR_ID, product_id)
                .expect("known Elgato PID");
            assert_eq!(d.kind, kind);
            assert_eq!(d.product_id, product_id);
        }
        assert!(DeviceDescriptor::from_vendor_product(0x1234, pid::MK2).is_none());
        assert!(DeviceDescriptor::from_product_id(0xFFFF).is_none());
    }

    #[test]
    fn descriptors_agree_with_core_grid_and_capabilities() {
        for d in ELGATO_DEVICES {
            let (rows, cols) = d.kind.grid_size();
            assert!(rows > 0 && cols > 0, "{} grid must be non-empty", d.name);
            assert_eq!(
                d.dial_count == 4,
                d.kind.has_dials(),
                "{} dial count",
                d.name
            );
            if d.kind == DeckDeviceKind::ElgatoPedal {
                assert!(d.key_size.is_none() && d.image_format.is_none());
            } else {
                assert!(d.key_size.is_some() && d.image_format.is_some());
            }
        }
        assert!(DeviceDescriptor::for_kind(DeckDeviceKind::Virtual { rows: 3, cols: 5 }).is_none());
    }

    #[test]
    fn plus_and_neo_extra_hardware_capabilities() {
        let plus = DeviceDescriptor::for_kind(DeckDeviceKind::ElgatoPlus).unwrap();
        assert_eq!(plus.dial_count, 4);
        assert_eq!(plus.touchstrip_size(), Some((800, 100)));
        assert!(plus.has_touchstrip());
        assert!(!plus.has_infobar());
        assert_eq!(plus.touch_point_count(), 0);

        let neo = DeviceDescriptor::for_kind(DeckDeviceKind::ElgatoNeo).unwrap();
        assert_eq!(neo.dial_count, 0);
        assert_eq!(neo.infobar_size(), Some((248, 58)));
        assert!(neo.has_infobar());
        assert!(!neo.has_touchstrip());
        assert_eq!(neo.touch_point_count(), 2);

        let mk2 = DeviceDescriptor::for_kind(DeckDeviceKind::ElgatoMk2).unwrap();
        assert!(!mk2.has_touchstrip());
        assert!(!mk2.has_infobar());
        assert_eq!(mk2.touch_point_count(), 0);
    }
}
