//! Unified manager for physical Elgato Stream Decks and in-app virtual decks:
//! connection lifecycle, profile assignment, page/folder navigation, and key bindings.

use crate::StreamDeckError;
use crate::codec::{encode_for_device, encode_neo_infobar_jpeg, encode_touchstrip_jpeg};
use crate::device::DeviceDescriptor;
use crate::hid_protocol::{
    PLUS_TOUCHSTRIP_HEIGHT, PLUS_TOUCHSTRIP_SEGMENT_WIDTH, PLUS_TOUCHSTRIP_SEGMENTS,
    PLUS_TOUCHSTRIP_WIDTH, build_brightness_report, build_infobar_image_reports,
    build_key_image_reports, build_reset_report, build_touchstrip_image_reports,
};
use crate::hidapi_transport::{HidApiTransport, discover_elgato_devices};
use crate::renderer::{
    InfobarRenderer, InfobarState, KeyRenderer, PlaybackState, RgbaImage, TouchStripRenderer,
    TouchStripSegment,
};
use crate::transport::{HidTransport, MemoryTransport};
use deckpad_core::deck::{DeckAction, DeckDeviceKind, DeckKey, DeckPage, DeckProfile, KeyVisual};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use uuid::Uuid;

/// Hardware descriptor for a connected physical or virtual deck.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedDeck {
    pub id: String,
    pub serial: Option<String>,
    pub kind: DeckDeviceKind,
    pub active_page: usize,
}

struct ManagedDeck {
    deck: ConnectedDeck,
    profile: DeckProfile,
    transport: Option<Box<dyn HidTransport>>,
    /// Previously visited pages, most recent last. Restored by `pop_page`.
    page_stack: Vec<usize>,
}

/// Unified manager for physical Elgato Stream Decks and in-app virtual decks.
#[derive(Default)]
pub struct DeckManager {
    decks: HashMap<String, ManagedDeck>,
}

impl fmt::Debug for DeckManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut ids: Vec<&str> = self.decks.keys().map(String::as_str).collect();
        ids.sort_unstable();
        f.debug_struct("DeckManager").field("decks", &ids).finish()
    }
}

impl DeckManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a deck without a HID transport (e.g. an in-app virtual grid).
    /// Replaces any existing deck with the same ID.
    pub fn register_deck(&mut self, deck: ConnectedDeck, profile: DeckProfile) {
        let id = deck.id.clone();
        self.decks.insert(
            id,
            ManagedDeck {
                deck,
                profile,
                transport: None,
                page_stack: Vec::new(),
            },
        );
    }

    /// Connect a deck with its HID transport and initial profile.
    pub fn connect_deck(
        &mut self,
        deck: ConnectedDeck,
        transport: Box<dyn HidTransport>,
        profile: DeckProfile,
    ) -> Result<(), StreamDeckError> {
        if self.decks.contains_key(&deck.id) {
            return Err(StreamDeckError::DeckAlreadyConnected(deck.id));
        }
        let id = deck.id.clone();
        self.decks.insert(
            id,
            ManagedDeck {
                deck,
                profile,
                transport: Some(transport),
                page_stack: Vec::new(),
            },
        );
        Ok(())
    }

    /// Disconnect and remove a deck, dropping its transport and profile binding.
    pub fn disconnect_deck(&mut self, deck_id: &str) -> Result<ConnectedDeck, StreamDeckError> {
        self.decks
            .remove(deck_id)
            .map(|entry| entry.deck)
            .ok_or_else(|| StreamDeckError::DeckNotFound(deck_id.to_string()))
    }

    /// Create an in-app virtual deck with a default single-page profile and
    /// an in-memory transport.
    pub fn create_virtual_deck(
        &mut self,
        id: impl Into<String>,
        rows: u8,
        cols: u8,
    ) -> Result<(), StreamDeckError> {
        if rows == 0 || cols == 0 {
            return Err(StreamDeckError::InvalidVirtualDeck { rows, cols });
        }
        let id = id.into();
        if self.decks.contains_key(&id) {
            return Err(StreamDeckError::DeckAlreadyConnected(id));
        }
        let kind = DeckDeviceKind::Virtual { rows, cols };
        let profile = DeckProfile {
            id: Uuid::new_v4(),
            name: format!("Virtual {rows}x{cols}"),
            device_kind: kind,
            pages: vec![DeckPage {
                id: Uuid::new_v4(),
                name: "Main".into(),
                keys: BTreeMap::new(), dials: Default::default()
            }],
        };
        let deck = ConnectedDeck {
            id: id.clone(),
            serial: None,
            kind,
            active_page: 0,
        };
        self.decks.insert(
            id,
            ManagedDeck {
                deck,
                profile,
                transport: Some(Box::new(MemoryTransport::new())),
                page_stack: Vec::new(),
            },
        );
        Ok(())
    }

    /// Discover plugged-in Elgato Stream Decks and attach any not already
    /// connected, returning the IDs of newly attached decks.
    pub fn connect_discovered_devices(&mut self) -> Result<Vec<String>, StreamDeckError> {
        let mut connected = Vec::new();
        for discovered in discover_elgato_devices()? {
            let id = match discovered.serial.as_deref() {
                Some(serial) if !serial.is_empty() => serial.to_string(),
                _ => discovered.path.clone(),
            };
            if self.decks.contains_key(&id) {
                continue;
            }
            // A deck that fails to open (e.g. held exclusively) is retried on the next call.
            let Ok(transport) = HidApiTransport::open_path(&discovered.path) else {
                continue;
            };
            let profile = DeckProfile {
                id: Uuid::new_v4(),
                name: format!("{} ({id})", discovered.descriptor.name),
                device_kind: discovered.kind,
                pages: vec![DeckPage {
                    id: Uuid::new_v4(),
                    name: "Main".into(),
                    keys: BTreeMap::new(), dials: Default::default()
                }],
            };
            let deck = ConnectedDeck {
                id: id.clone(),
                serial: discovered.serial,
                kind: discovered.kind,
                active_page: 0,
            };
            self.connect_deck(deck, Box::new(transport), profile)?;
            connected.push(id);
        }
        Ok(connected)
    }

    /// All connected decks, ordered by ID for deterministic iteration.
    pub fn list_decks(&self) -> Vec<&ConnectedDeck> {
        let mut decks: Vec<&ConnectedDeck> = self.decks.values().map(|e| &e.deck).collect();
        decks.sort_by(|a, b| a.id.cmp(&b.id));
        decks
    }

    pub fn deck(&self, deck_id: &str) -> Option<&ConnectedDeck> {
        self.decks.get(deck_id).map(|e| &e.deck)
    }

    pub fn profile(&self, deck_id: &str) -> Option<&DeckProfile> {
        self.decks.get(deck_id).map(|e| &e.profile)
    }

    pub fn active_page(&self, deck_id: &str) -> Option<usize> {
        self.decks.get(deck_id).map(|e| e.deck.active_page)
    }

    /// Folder/page history stack, most recent entry last.
    pub fn folder_stack(&self, deck_id: &str) -> Option<&[usize]> {
        self.decks.get(deck_id).map(|e| e.page_stack.as_slice())
    }

    /// Assign (or switch) the profile for a deck. Resets to page 0 and clears
    /// the folder stack because old page indices no longer apply.
    pub fn assign_profile(
        &mut self,
        deck_id: &str,
        profile: DeckProfile,
    ) -> Result<(), StreamDeckError> {
        let entry = self
            .decks
            .get_mut(deck_id)
            .ok_or_else(|| StreamDeckError::DeckNotFound(deck_id.to_string()))?;
        entry.profile = profile;
        entry.deck.active_page = 0;
        entry.page_stack.clear();
        Ok(())
    }

    /// Send an output report through the deck's HID transport.
    pub fn write_report(&mut self, deck_id: &str, report: &[u8]) -> Result<(), StreamDeckError> {
        let entry = self
            .decks
            .get_mut(deck_id)
            .ok_or_else(|| StreamDeckError::DeckNotFound(deck_id.to_string()))?;
        match entry.transport.as_mut() {
            Some(transport) => transport.write_report(report),
            None => Err(StreamDeckError::Hid(format!(
                "no HID transport attached to deck '{deck_id}'"
            ))),
        }
    }

    /// Send a HID feature report (brightness, reset, ...) through the deck's transport.
    pub fn write_feature_report(
        &mut self,
        deck_id: &str,
        report: &[u8],
    ) -> Result<(), StreamDeckError> {
        let entry = self
            .decks
            .get_mut(deck_id)
            .ok_or_else(|| StreamDeckError::DeckNotFound(deck_id.to_string()))?;
        match entry.transport.as_mut() {
            Some(transport) => transport.write_feature_report(report),
            None => Err(StreamDeckError::Hid(format!(
                "no HID transport attached to deck '{deck_id}'"
            ))),
        }
    }

    fn deck_descriptor(
        &self,
        deck_id: &str,
    ) -> Result<&'static DeviceDescriptor, StreamDeckError> {
        let entry = self
            .decks
            .get(deck_id)
            .ok_or_else(|| StreamDeckError::DeckNotFound(deck_id.to_string()))?;
        DeviceDescriptor::for_kind(entry.deck.kind)
            .ok_or_else(|| StreamDeckError::UnsupportedDevice(deck_id.to_string()))
    }

    /// Set the deck's global brightness; `percent` is clamped to `0..=100`.
    pub fn set_brightness(&mut self, deck_id: &str, percent: u8) -> Result<(), StreamDeckError> {
        let report = build_brightness_report(self.deck_descriptor(deck_id)?, percent);
        self.write_feature_report(deck_id, &report)
    }

    /// Reset the deck through its HID reset feature report.
    pub fn reset_deck(&mut self, deck_id: &str) -> Result<(), StreamDeckError> {
        let report = build_reset_report(self.deck_descriptor(deck_id)?);
        self.write_feature_report(deck_id, &report)
    }

    /// Read an input report from the deck's HID transport.
    pub fn read_report(
        &mut self,
        deck_id: &str,
        timeout_ms: u64,
    ) -> Result<Option<Vec<u8>>, StreamDeckError> {
        let entry = self
            .decks
            .get_mut(deck_id)
            .ok_or_else(|| StreamDeckError::DeckNotFound(deck_id.to_string()))?;
        match entry.transport.as_mut() {
            Some(transport) => transport.read_report(timeout_ms),
            None => Err(StreamDeckError::Hid(format!(
                "no HID transport attached to deck '{deck_id}'"
            ))),
        }
    }

    /// Render `key_index` on the deck's active page (a blank visual when
    /// unbound), encode it for the deck's hardware, and write the HID image
    /// reports through the deck's transport.
    pub fn render_and_upload_key(
        &mut self,
        deck_id: &str,
        key_index: u8,
        state: &PlaybackState,
    ) -> Result<(), StreamDeckError> {
        let entry = self
            .decks
            .get(deck_id)
            .ok_or_else(|| StreamDeckError::DeckNotFound(deck_id.to_string()))?;
        let kind = entry.deck.kind;
        let key_count = kind.key_count();
        if usize::from(key_index) >= key_count {
            return Err(StreamDeckError::KeyOutOfRange {
                key_index: usize::from(key_index),
                key_count,
            });
        }
        let descriptor = DeviceDescriptor::for_kind(kind)
            .ok_or_else(|| StreamDeckError::UnsupportedDevice(deck_id.to_string()))?;
        let Some((width, height)) = descriptor
            .key_size
            .filter(|_| descriptor.image_format.is_some())
        else {
            return Err(StreamDeckError::UnsupportedDevice(deck_id.to_string()));
        };
        let renderer = KeyRenderer::new(u32::from(width), u32::from(height));

        let default_visual = KeyVisual::default();
        let visual = entry
            .profile
            .pages
            .get(entry.deck.active_page)
            .and_then(|page| page.keys.get(&usize::from(key_index)))
            .map(|key| &key.visual)
            .unwrap_or(&default_visual);

        let image = renderer.render(visual, state);
        let encoded = encode_for_device(&image, descriptor)?;
        let reports = build_key_image_reports(descriptor, key_index, &encoded)?;
        for report in &reports {
            self.write_report(deck_id, report)?;
        }
        Ok(())
    }

    /// Upload an RGBA image to a sub-rectangle `(x, y)` on a Stream Deck+ touchstrip.
    pub fn upload_touchstrip_region(
        &mut self,
        deck_id: &str,
        x: u16,
        y: u16,
        image: &RgbaImage,
    ) -> Result<(), StreamDeckError> {
        let descriptor = self.deck_descriptor(deck_id)?;
        let width = u16::try_from(image.width).map_err(|_| {
            StreamDeckError::ImageEncoding(format!("width {} exceeds u16", image.width))
        })?;
        let height = u16::try_from(image.height).map_err(|_| {
            StreamDeckError::ImageEncoding(format!("height {} exceeds u16", image.height))
        })?;
        let encoded = encode_touchstrip_jpeg(image)?;
        let reports =
            build_touchstrip_image_reports(descriptor, x, y, width, height, &encoded)?;
        for report in &reports {
            self.write_report(deck_id, report)?;
        }
        Ok(())
    }

    /// Upload a full `800x100` RGBA image to a Stream Deck+ touchstrip.
    pub fn upload_touchstrip_full(
        &mut self,
        deck_id: &str,
        image: &RgbaImage,
    ) -> Result<(), StreamDeckError> {
        if image.width != u32::from(PLUS_TOUCHSTRIP_WIDTH)
            || image.height != u32::from(PLUS_TOUCHSTRIP_HEIGHT)
        {
            return Err(StreamDeckError::ImageEncoding(format!(
                "full touchstrip image must be {}x{}, got {}x{}",
                PLUS_TOUCHSTRIP_WIDTH, PLUS_TOUCHSTRIP_HEIGHT, image.width, image.height
            )));
        }
        self.upload_touchstrip_region(deck_id, 0, 0, image)
    }

    /// Render and upload one `200x100` dial segment (`segment_index` in `0..4`)
    /// on a Stream Deck+ touchstrip.
    pub fn upload_touchstrip_segment(
        &mut self,
        deck_id: &str,
        segment_index: u8,
        segment: &TouchStripSegment,
    ) -> Result<(), StreamDeckError> {
        if segment_index >= PLUS_TOUCHSTRIP_SEGMENTS {
            return Err(StreamDeckError::ImageEncoding(format!(
                "touchstrip segment index {segment_index} out of range (0..{PLUS_TOUCHSTRIP_SEGMENTS})"
            )));
        }
        let x = u16::from(segment_index) * PLUS_TOUCHSTRIP_SEGMENT_WIDTH;
        let image = TouchStripRenderer::render_segment(segment);
        self.upload_touchstrip_region(deck_id, x, 0, &image)
    }

    /// Encode (rotated 180° JPEG) and upload a `248x58` RGBA image to a Stream Deck Neo infobar.
    pub fn upload_infobar(
        &mut self,
        deck_id: &str,
        image: &RgbaImage,
    ) -> Result<(), StreamDeckError> {
        let descriptor = self.deck_descriptor(deck_id)?;
        let encoded = encode_neo_infobar_jpeg(image)?;
        let reports = build_infobar_image_reports(descriptor, &encoded)?;
        for report in &reports {
            self.write_report(deck_id, report)?;
        }
        Ok(())
    }

    /// Render an [`InfobarState`] and upload it to a Stream Deck Neo infobar.
    pub fn render_and_upload_infobar(
        &mut self,
        deck_id: &str,
        state: &InfobarState,
    ) -> Result<(), StreamDeckError> {
        let image = InfobarRenderer::render(state);
        self.upload_infobar(deck_id, &image)
    }

    /// Resolve the key bound to `key_index` on the deck's currently active page.
    pub fn resolve_key(&self, deck_id: &str, key_index: usize) -> Option<&DeckKey> {
        let entry = self.decks.get(deck_id)?;
        let page = entry.profile.pages.get(entry.deck.active_page)?;
        page.keys.get(&key_index)
    }

    /// Resolve the action bound to `key_index` on the deck's currently active page.
    pub fn resolve_key_action(&self, deck_id: &str, key_index: usize) -> Option<&DeckAction> {
        self.resolve_key(deck_id, key_index).map(|k| &k.action)
    }

    /// Bind or replace the key at `(page_index, key_index)`.
    pub fn set_key_binding(
        &mut self,
        deck_id: &str,
        page_index: usize,
        key_index: usize,
        key: DeckKey,
    ) -> Result<(), StreamDeckError> {
        let entry = self
            .decks
            .get_mut(deck_id)
            .ok_or_else(|| StreamDeckError::DeckNotFound(deck_id.to_string()))?;
        let key_count = entry.deck.kind.key_count();
        if key_index >= key_count {
            return Err(StreamDeckError::KeyOutOfRange {
                key_index,
                key_count,
            });
        }
        let page = entry
            .profile
            .pages
            .get_mut(page_index)
            .ok_or(StreamDeckError::PageOutOfRange(page_index))?;
        page.keys.insert(key_index, key);
        Ok(())
    }

    /// Remove the binding at `(page_index, key_index)`, if present.
    pub fn clear_key_binding(
        &mut self,
        deck_id: &str,
        page_index: usize,
        key_index: usize,
    ) -> Result<(), StreamDeckError> {
        let entry = self
            .decks
            .get_mut(deck_id)
            .ok_or_else(|| StreamDeckError::DeckNotFound(deck_id.to_string()))?;
        let key_count = entry.deck.kind.key_count();
        if key_index >= key_count {
            return Err(StreamDeckError::KeyOutOfRange {
                key_index,
                key_count,
            });
        }
        let page = entry
            .profile
            .pages
            .get_mut(page_index)
            .ok_or(StreamDeckError::PageOutOfRange(page_index))?;
        page.keys.remove(&key_index);
        Ok(())
    }

    /// Jump directly to `page_index` without touching the folder stack.
    pub fn switch_page(&mut self, deck_id: &str, page_index: usize) -> Result<(), StreamDeckError> {
        let entry = self
            .decks
            .get_mut(deck_id)
            .ok_or_else(|| StreamDeckError::DeckNotFound(deck_id.to_string()))?;
        if page_index >= entry.profile.pages.len() {
            return Err(StreamDeckError::PageOutOfRange(page_index));
        }
        entry.deck.active_page = page_index;
        Ok(())
    }

    /// Push the current page onto the folder stack and navigate to `page_index`.
    pub fn push_page(&mut self, deck_id: &str, page_index: usize) -> Result<(), StreamDeckError> {
        let entry = self
            .decks
            .get_mut(deck_id)
            .ok_or_else(|| StreamDeckError::DeckNotFound(deck_id.to_string()))?;
        if page_index >= entry.profile.pages.len() {
            return Err(StreamDeckError::PageOutOfRange(page_index));
        }
        let current = entry.deck.active_page;
        entry.page_stack.push(current);
        entry.deck.active_page = page_index;
        Ok(())
    }

    /// Return to the most recent page on the folder stack.
    /// Returns `None` when the stack is empty.
    pub fn pop_page(&mut self, deck_id: &str) -> Result<Option<usize>, StreamDeckError> {
        let entry = self
            .decks
            .get_mut(deck_id)
            .ok_or_else(|| StreamDeckError::DeckNotFound(deck_id.to_string()))?;
        while let Some(previous) = entry.page_stack.pop() {
            if previous < entry.profile.pages.len() {
                entry.deck.active_page = previous;
                return Ok(Some(previous));
            }
        }
        Ok(None)
    }

    /// Open the folder/page identified by `folder_id`: pushes the current page
    /// onto the folder stack and switches to the matching page. Returns the new
    /// active page index.
    pub fn open_folder(
        &mut self,
        deck_id: &str,
        folder_id: Uuid,
    ) -> Result<usize, StreamDeckError> {
        let entry = self
            .decks
            .get_mut(deck_id)
            .ok_or_else(|| StreamDeckError::DeckNotFound(deck_id.to_string()))?;
        let target = entry
            .profile
            .pages
            .iter()
            .position(|page| page.id == folder_id)
            .ok_or(StreamDeckError::FolderNotFound(folder_id))?;
        let current = entry.deck.active_page;
        entry.page_stack.push(current);
        entry.deck.active_page = target;
        Ok(target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{encode_bmp, encode_jpeg};
    use deckpad_core::deck::KeyVisual;

    fn key(label: &str, action: DeckAction) -> DeckKey {
        DeckKey {
            visual: KeyVisual {
                label: label.into(),
                ..Default::default()
            },
            action,
        }
    }

    fn profile_with_pages(kind: DeckDeviceKind, names: &[&str]) -> DeckProfile {
        DeckProfile {
            id: Uuid::new_v4(),
            name: "Test".into(),
            device_kind: kind,
            pages: names
                .iter()
                .map(|name| DeckPage {
                    id: Uuid::new_v4(),
                    name: (*name).into(),
                    keys: BTreeMap::new(), dials: Default::default()
                })
                .collect(),
        }
    }

    fn virtual_deck(id: &str, rows: u8, cols: u8) -> ConnectedDeck {
        ConnectedDeck {
            id: id.into(),
            serial: None,
            kind: DeckDeviceKind::Virtual { rows, cols },
            active_page: 0,
        }
    }

    #[test]
    fn resolves_virtual_deck_key_action() {
        let mut mgr = DeckManager::new();
        let mut keys = BTreeMap::new();
        keys.insert(
            0,
            DeckKey {
                visual: KeyVisual {
                    label: "Stop".into(),
                    ..Default::default()
                },
                action: DeckAction::StopAll,
            },
        );
        let profile = DeckProfile {
            id: Uuid::new_v4(),
            name: "Default".into(),
            device_kind: DeckDeviceKind::Virtual { rows: 3, cols: 5 },
            pages: vec![DeckPage {
                id: Uuid::new_v4(),
                name: "Main".into(),
                keys,
                dials: Default::default(),
            }],
        };
        mgr.register_deck(
            ConnectedDeck {
                id: "virtual-0".into(),
                serial: None,
                kind: DeckDeviceKind::Virtual { rows: 3, cols: 5 },
                active_page: 0,
            },
            profile,
        );

        assert_eq!(
            mgr.resolve_key_action("virtual-0", 0),
            Some(&DeckAction::StopAll)
        );
        assert_eq!(mgr.resolve_key_action("virtual-0", 1), None);
    }

    #[test]
    fn connect_and_disconnect_deck_lifecycle() {
        let mut mgr = DeckManager::new();
        let transport = MemoryTransport::new();
        let probe = transport.clone();
        let profile = profile_with_pages(DeckDeviceKind::ElgatoMk2, &["Main", "Media"]);
        let deck = ConnectedDeck {
            id: "sd-1".into(),
            serial: Some("SER123".into()),
            kind: DeckDeviceKind::ElgatoMk2,
            active_page: 0,
        };

        mgr.connect_deck(deck.clone(), Box::new(transport), profile.clone())
            .unwrap();
        assert_eq!(mgr.list_decks(), vec![&deck]);
        assert_eq!(mgr.deck("sd-1"), Some(&deck));
        assert_eq!(mgr.profile("sd-1"), Some(&profile));

        mgr.write_report("sd-1", &[0x02, 0x07, 0x00]).unwrap();
        assert_eq!(probe.written_reports(), vec![vec![0x02, 0x07, 0x00]]);
        probe.push_input_report(vec![0x01, 0x00, 0x01]);
        assert_eq!(
            mgr.read_report("sd-1", 5).unwrap(),
            Some(vec![0x01, 0x00, 0x01])
        );
        assert_eq!(mgr.read_report("sd-1", 0).unwrap(), None);

        let duplicate = mgr
            .connect_deck(
                deck.clone(),
                Box::new(MemoryTransport::new()),
                profile.clone(),
            )
            .unwrap_err();
        assert_eq!(
            duplicate,
            StreamDeckError::DeckAlreadyConnected("sd-1".into())
        );

        assert_eq!(mgr.disconnect_deck("sd-1").unwrap(), deck);
        assert!(mgr.list_decks().is_empty());
        assert_eq!(mgr.resolve_key_action("sd-1", 0), None);
        assert_eq!(
            mgr.disconnect_deck("sd-1"),
            Err(StreamDeckError::DeckNotFound("sd-1".into()))
        );
        assert_eq!(
            mgr.write_report("sd-1", &[0x02]),
            Err(StreamDeckError::DeckNotFound("sd-1".into()))
        );
        assert_eq!(
            mgr.read_report("sd-1", 0),
            Err(StreamDeckError::DeckNotFound("sd-1".into()))
        );
    }

    #[test]
    fn register_deck_without_transport_reports_hid_error() {
        let mut mgr = DeckManager::new();
        mgr.register_deck(
            virtual_deck("v", 2, 2),
            profile_with_pages(DeckDeviceKind::Virtual { rows: 2, cols: 2 }, &["Main"]),
        );
        let err = mgr.write_report("v", &[0x01]).unwrap_err();
        assert!(matches!(err, StreamDeckError::Hid(_)));
        let err = mgr.read_report("v", 0).unwrap_err();
        assert!(matches!(err, StreamDeckError::Hid(_)));
    }

    #[test]
    fn assign_profile_resets_page_and_folder_stack() {
        let kind = DeckDeviceKind::Virtual { rows: 2, cols: 2 };
        let mut mgr = DeckManager::new();
        let old = profile_with_pages(kind, &["Main", "Folder"]);
        let folder_id = old.pages[1].id;
        mgr.register_deck(virtual_deck("deck", 2, 2), old);
        mgr.open_folder("deck", folder_id).unwrap();
        assert_eq!(mgr.active_page("deck"), Some(1));
        assert_eq!(mgr.folder_stack("deck"), Some(&[0usize][..]));

        let mut new_profile = profile_with_pages(kind, &["Home", "Second", "Third"]);
        new_profile.pages[0]
            .keys
            .insert(0, key("Stop", DeckAction::StopAll));
        mgr.assign_profile("deck", new_profile.clone()).unwrap();

        assert_eq!(mgr.profile("deck"), Some(&new_profile));
        assert_eq!(mgr.active_page("deck"), Some(0));
        assert_eq!(mgr.folder_stack("deck"), Some(&[][..]));
        assert_eq!(
            mgr.resolve_key_action("deck", 0),
            Some(&DeckAction::StopAll)
        );
        assert_eq!(
            mgr.assign_profile("missing", new_profile),
            Err(StreamDeckError::DeckNotFound("missing".into()))
        );
    }

    #[test]
    fn page_navigation_and_folder_stack() {
        let kind = DeckDeviceKind::Virtual { rows: 2, cols: 2 };
        let mut mgr = DeckManager::new();
        let profile = profile_with_pages(kind, &["Main", "Folder A", "Folder B"]);
        let p1 = profile.pages[1].id;
        let p2 = profile.pages[2].id;
        mgr.register_deck(virtual_deck("deck", 2, 2), profile);

        assert_eq!(mgr.active_page("deck"), Some(0));
        assert_eq!(mgr.folder_stack("deck"), Some(&[][..]));

        assert_eq!(mgr.open_folder("deck", p1).unwrap(), 1);
        assert_eq!(mgr.active_page("deck"), Some(1));
        assert_eq!(mgr.folder_stack("deck"), Some(&[0usize][..]));

        assert_eq!(mgr.open_folder("deck", p2).unwrap(), 2);
        assert_eq!(mgr.active_page("deck"), Some(2));
        assert_eq!(mgr.folder_stack("deck"), Some(&[0usize, 1][..]));

        assert_eq!(mgr.pop_page("deck").unwrap(), Some(1));
        assert_eq!(mgr.active_page("deck"), Some(1));
        assert_eq!(mgr.pop_page("deck").unwrap(), Some(0));
        assert_eq!(mgr.active_page("deck"), Some(0));
        assert_eq!(mgr.folder_stack("deck"), Some(&[][..]));
        assert_eq!(mgr.pop_page("deck").unwrap(), None);
        assert_eq!(mgr.active_page("deck"), Some(0));

        // Direct page switch does not push history.
        mgr.switch_page("deck", 2).unwrap();
        assert_eq!(mgr.active_page("deck"), Some(2));
        assert_eq!(mgr.folder_stack("deck"), Some(&[][..]));
        assert_eq!(
            mgr.switch_page("deck", 9),
            Err(StreamDeckError::PageOutOfRange(9))
        );
        assert_eq!(mgr.active_page("deck"), Some(2));

        // push_page records the current page before switching.
        mgr.push_page("deck", 1).unwrap();
        assert_eq!(mgr.active_page("deck"), Some(1));
        assert_eq!(mgr.folder_stack("deck"), Some(&[2usize][..]));
        assert_eq!(
            mgr.push_page("deck", 9),
            Err(StreamDeckError::PageOutOfRange(9))
        );
        assert_eq!(mgr.folder_stack("deck"), Some(&[2usize][..]));
        assert_eq!(mgr.pop_page("deck").unwrap(), Some(2));
        assert_eq!(mgr.active_page("deck"), Some(2));

        // Unknown folder leaves navigation state untouched.
        let missing = Uuid::new_v4();
        assert_eq!(
            mgr.open_folder("deck", missing),
            Err(StreamDeckError::FolderNotFound(missing))
        );
        assert_eq!(mgr.active_page("deck"), Some(2));
        assert_eq!(mgr.folder_stack("deck"), Some(&[][..]));

        // Reopening the current folder still round-trips through the stack.
        assert_eq!(mgr.open_folder("deck", p2).unwrap(), 2);
        assert_eq!(mgr.pop_page("deck").unwrap(), Some(2));
        assert_eq!(mgr.active_page("deck"), Some(2));

        assert_eq!(
            mgr.switch_page("missing", 0),
            Err(StreamDeckError::DeckNotFound("missing".into()))
        );
        assert_eq!(
            mgr.push_page("missing", 0),
            Err(StreamDeckError::DeckNotFound("missing".into()))
        );
        assert_eq!(
            mgr.pop_page("missing"),
            Err(StreamDeckError::DeckNotFound("missing".into()))
        );
        assert_eq!(
            mgr.open_folder("missing", p1),
            Err(StreamDeckError::DeckNotFound("missing".into()))
        );
    }

    #[test]
    fn key_binding_updates_and_validation() {
        let mut mgr = DeckManager::new();
        mgr.create_virtual_deck("virtual-0", 2, 2).unwrap();

        mgr.set_key_binding("virtual-0", 0, 0, key("Stop", DeckAction::StopAll))
            .unwrap();
        assert_eq!(
            mgr.resolve_key_action("virtual-0", 0),
            Some(&DeckAction::StopAll)
        );
        assert_eq!(
            mgr.resolve_key("virtual-0", 0).unwrap().visual.label,
            "Stop"
        );
        assert_eq!(mgr.resolve_key_action("virtual-0", 1), None);

        mgr.set_key_binding("virtual-0", 0, 0, key("Mute", DeckAction::ToggleMicMute))
            .unwrap();
        assert_eq!(
            mgr.resolve_key_action("virtual-0", 0),
            Some(&DeckAction::ToggleMicMute)
        );
        mgr.set_key_binding("virtual-0", 0, 3, key("Last", DeckAction::StopAll))
            .unwrap();
        assert_eq!(
            mgr.resolve_key_action("virtual-0", 3),
            Some(&DeckAction::StopAll)
        );

        assert_eq!(
            mgr.set_key_binding("virtual-0", 0, 4, key("Bad", DeckAction::StopAll)),
            Err(StreamDeckError::KeyOutOfRange {
                key_index: 4,
                key_count: 4
            })
        );
        assert_eq!(
            mgr.set_key_binding("virtual-0", 1, 0, key("Bad", DeckAction::StopAll)),
            Err(StreamDeckError::PageOutOfRange(1))
        );
        assert_eq!(
            mgr.set_key_binding("missing", 0, 0, key("Bad", DeckAction::StopAll)),
            Err(StreamDeckError::DeckNotFound("missing".into()))
        );

        mgr.clear_key_binding("virtual-0", 0, 0).unwrap();
        assert_eq!(mgr.resolve_key_action("virtual-0", 0), None);
        mgr.clear_key_binding("virtual-0", 0, 0).unwrap();
        assert_eq!(
            mgr.clear_key_binding("virtual-0", 0, 4),
            Err(StreamDeckError::KeyOutOfRange {
                key_index: 4,
                key_count: 4
            })
        );
        assert_eq!(
            mgr.clear_key_binding("virtual-0", 5, 0),
            Err(StreamDeckError::PageOutOfRange(5))
        );
    }

    #[test]
    fn create_virtual_deck_validation_and_defaults() {
        let mut mgr = DeckManager::new();
        mgr.create_virtual_deck("virtual-0", 3, 5).unwrap();
        let deck = mgr.deck("virtual-0").unwrap();
        assert_eq!(deck.kind, DeckDeviceKind::Virtual { rows: 3, cols: 5 });
        assert_eq!(deck.serial, None);
        assert_eq!(deck.active_page, 0);

        let profile = mgr.profile("virtual-0").unwrap();
        assert_eq!(
            profile.device_kind,
            DeckDeviceKind::Virtual { rows: 3, cols: 5 }
        );
        assert_eq!(profile.pages.len(), 1);
        assert_eq!(profile.pages[0].name, "Main");

        assert_eq!(
            mgr.create_virtual_deck("virtual-0", 2, 2),
            Err(StreamDeckError::DeckAlreadyConnected("virtual-0".into()))
        );
        assert_eq!(
            mgr.create_virtual_deck("empty", 0, 3),
            Err(StreamDeckError::InvalidVirtualDeck { rows: 0, cols: 3 })
        );
        assert_eq!(
            mgr.create_virtual_deck("empty", 3, 0),
            Err(StreamDeckError::InvalidVirtualDeck { rows: 3, cols: 0 })
        );
        assert!(mgr.deck("empty").is_none());

        mgr.create_virtual_deck("virtual-1", 1, 1).unwrap();
        let ids: Vec<&str> = mgr.list_decks().iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, vec!["virtual-0", "virtual-1"]);

        mgr.write_report("virtual-0", &[0x02, 0x00]).unwrap();
        assert_eq!(mgr.read_report("virtual-0", 0).unwrap(), None);
    }

    fn connect_hardware_deck(
        mgr: &mut DeckManager,
        id: &str,
        kind: DeckDeviceKind,
    ) -> MemoryTransport {
        let transport = MemoryTransport::new();
        let probe = transport.clone();
        let mut profile = profile_with_pages(kind, &["Main"]);
        profile.pages[0]
            .keys
            .insert(0, key("Play", DeckAction::StopAll));
        mgr.connect_deck(
            ConnectedDeck {
                id: id.into(),
                serial: None,
                kind,
                active_page: 0,
            },
            Box::new(transport),
            profile,
        )
        .unwrap();
        probe
    }

    #[test]
    fn render_and_upload_key_writes_v2_jpeg_reports_via_transport() {
        let mut mgr = DeckManager::new();
        let probe = connect_hardware_deck(&mut mgr, "mk2", DeckDeviceKind::ElgatoMk2);
        let state = PlaybackState {
            active: true,
            muted: false,
            progress: 0.5,
        };

        mgr.render_and_upload_key("mk2", 0, &state).unwrap();
        let reports = probe.take_written_reports();
        assert!(reports.len() > 1);
        assert!(
            reports
                .iter()
                .all(|r| r.len() == 1024 && r[..2] == [0x02, 0x07] && r[2] == 0)
        );

        let mut jpeg = Vec::new();
        for (page, report) in reports.iter().enumerate() {
            assert_eq!(
                u16::from_le_bytes(report[6..8].try_into().unwrap()) as usize,
                page
            );
            assert_eq!(report[3], u8::from(page + 1 == reports.len()));
            let len = u16::from_le_bytes(report[4..6].try_into().unwrap()) as usize;
            jpeg.extend_from_slice(&report[8..8 + len]);
        }
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        assert_eq!(&jpeg[jpeg.len() - 2..], &[0xFF, 0xD9]);

        let desc = DeviceDescriptor::for_kind(DeckDeviceKind::ElgatoMk2).unwrap();
        let image =
            KeyRenderer::new(72, 72).render(&mgr.resolve_key("mk2", 0).unwrap().visual, &state);
        let expected = encode_for_device(&image, desc).unwrap();
        assert_eq!(jpeg, expected);

        // Unbound keys render and upload a blank visual.
        mgr.render_and_upload_key("mk2", 1, &PlaybackState::default())
            .unwrap();
        let blank_reports = probe.take_written_reports();
        let mut blank_jpeg = Vec::new();
        for report in &blank_reports {
            let len = u16::from_le_bytes(report[4..6].try_into().unwrap()) as usize;
            blank_jpeg.extend_from_slice(&report[8..8 + len]);
        }
        let blank_image =
            KeyRenderer::new(72, 72).render(&KeyVisual::default(), &PlaybackState::default());
        assert_eq!(blank_jpeg, encode_for_device(&blank_image, desc).unwrap());
    }

    #[test]
    fn render_and_upload_key_writes_v1_bmp_reports_for_original() {
        let mut mgr = DeckManager::new();
        let probe = connect_hardware_deck(&mut mgr, "orig", DeckDeviceKind::ElgatoOriginal);
        let state = PlaybackState::default();

        mgr.render_and_upload_key("orig", 0, &state).unwrap();
        let reports = probe.take_written_reports();
        assert_eq!(reports.len(), 2);
        assert!(
            reports
                .iter()
                .all(|r| r.len() == 8191 && r[..2] == [0x02, 0x01] && r[5] == 5)
        );
        let mut bmp = Vec::new();
        for (page, report) in reports.iter().enumerate() {
            assert_eq!(report[2], (page + 1) as u8);
            assert_eq!(report[4], u8::from(page + 1 == reports.len()));
            bmp.extend_from_slice(&report[16..]);
        }
        bmp.truncate(54 + 72 * 72 * 3);
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(i32::from_le_bytes(bmp[18..22].try_into().unwrap()), 72);
        assert_eq!(i32::from_le_bytes(bmp[22..26].try_into().unwrap()), 72);

        let desc = DeviceDescriptor::for_kind(DeckDeviceKind::ElgatoOriginal).unwrap();
        let image =
            KeyRenderer::new(72, 72).render(&mgr.resolve_key("orig", 0).unwrap().visual, &state);
        assert_eq!(bmp, encode_for_device(&image, desc).unwrap());
        assert_eq!(bmp, encode_bmp(&image.rotate_180()));
    }

    #[test]
    fn render_and_upload_key_encodes_mini_bmp_and_rejects_invalid_decks() {
        let mut mgr = DeckManager::new();
        let probe = connect_hardware_deck(&mut mgr, "mini", DeckDeviceKind::ElgatoMini);
        mgr.render_and_upload_key("mini", 0, &PlaybackState::default())
            .unwrap();
        let reports = probe.take_written_reports();
        assert!(reports.len() > 1);
        assert!(
            reports
                .iter()
                .all(|r| r.len() == 1024 && r[..2] == [0x02, 0x01])
        );
        let mut bmp = Vec::new();
        for report in &reports {
            bmp.extend_from_slice(&report[16..]);
        }
        bmp.truncate(54 + 80 * 80 * 3);
        let desc = DeviceDescriptor::for_kind(DeckDeviceKind::ElgatoMini).unwrap();
        let image = KeyRenderer::new(80, 80).render(
            &mgr.resolve_key("mini", 0).unwrap().visual,
            &PlaybackState::default(),
        );
        assert_eq!(bmp, encode_bmp(&image.rotate_90_clockwise()));
        assert_eq!(bmp, encode_for_device(&image, desc).unwrap());

        // JPEG codec path for a Plus key (no rotation).
        let plus_probe = connect_hardware_deck(&mut mgr, "plus", DeckDeviceKind::ElgatoPlus);
        mgr.render_and_upload_key("plus", 0, &PlaybackState::default())
            .unwrap();
        let plus_reports = plus_probe.take_written_reports();
        let mut jpeg = Vec::new();
        for report in &plus_reports {
            let len = u16::from_le_bytes(report[4..6].try_into().unwrap()) as usize;
            jpeg.extend_from_slice(&report[8..8 + len]);
        }
        let plus_desc = DeviceDescriptor::for_kind(DeckDeviceKind::ElgatoPlus).unwrap();
        let plus_image = KeyRenderer::new(120, 120).render(
            &mgr.resolve_key("plus", 0).unwrap().visual,
            &PlaybackState::default(),
        );
        assert_eq!(
            jpeg,
            encode_jpeg(&plus_image, crate::codec::DEFAULT_JPEG_QUALITY).unwrap()
        );
        assert_eq!(jpeg, encode_for_device(&plus_image, plus_desc).unwrap());

        mgr.create_virtual_deck("virtual-0", 2, 2).unwrap();
        assert!(matches!(
            mgr.render_and_upload_key("virtual-0", 0, &PlaybackState::default()),
            Err(StreamDeckError::UnsupportedDevice(_))
        ));
        assert_eq!(
            mgr.render_and_upload_key("missing", 0, &PlaybackState::default()),
            Err(StreamDeckError::DeckNotFound("missing".into()))
        );
        assert_eq!(
            mgr.render_and_upload_key("mini", 6, &PlaybackState::default()),
            Err(StreamDeckError::KeyOutOfRange {
                key_index: 6,
                key_count: 6
            })
        );
        connect_hardware_deck(&mut mgr, "pedal", DeckDeviceKind::ElgatoPedal);
        assert!(matches!(
            mgr.render_and_upload_key("pedal", 0, &PlaybackState::default()),
            Err(StreamDeckError::UnsupportedDevice(_))
        ));
    }

    #[test]
    fn set_brightness_and_reset_send_feature_reports() {
        let mut mgr = DeckManager::new();
        let mk2 = connect_hardware_deck(&mut mgr, "mk2", DeckDeviceKind::ElgatoMk2);

        mgr.set_brightness("mk2", 40).unwrap();
        let reports = mk2.take_written_feature_reports();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].len(), 32);
        assert_eq!(&reports[0][..3], &[0x03, 0x08, 40]);
        assert!(mk2.written_reports().is_empty());

        mgr.set_brightness("mk2", 250).unwrap();
        let reports = mk2.take_written_feature_reports();
        assert_eq!(reports[0][2], 100);

        mgr.reset_deck("mk2").unwrap();
        let reports = mk2.take_written_feature_reports();
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].len(), 32);
        assert_eq!(&reports[0][..2], &[0x03, 0x02]);
        assert!(mk2.written_reports().is_empty());

        let orig = connect_hardware_deck(&mut mgr, "orig", DeckDeviceKind::ElgatoOriginal);
        mgr.set_brightness("orig", 75).unwrap();
        mgr.reset_deck("orig").unwrap();
        let reports = orig.take_written_feature_reports();
        assert_eq!(reports.len(), 2);
        assert_eq!(reports[0].len(), 17);
        assert_eq!(&reports[0][..6], &[0x05, 0x55, 0xAA, 0xD1, 0x01, 75]);
        assert_eq!(reports[1].len(), 17);
        assert_eq!(&reports[1][..2], &[0x0B, 0x63]);
        assert!(orig.written_reports().is_empty());

        mgr.create_virtual_deck("virtual-0", 2, 2).unwrap();
        assert!(matches!(
            mgr.set_brightness("virtual-0", 50),
            Err(StreamDeckError::UnsupportedDevice(_))
        ));
        assert!(matches!(
            mgr.reset_deck("virtual-0"),
            Err(StreamDeckError::UnsupportedDevice(_))
        ));

        mgr.register_deck(
            ConnectedDeck {
                id: "bare".into(),
                serial: None,
                kind: DeckDeviceKind::ElgatoMk2,
                active_page: 0,
            },
            profile_with_pages(DeckDeviceKind::ElgatoMk2, &["Main"]),
        );
        assert!(matches!(
            mgr.set_brightness("bare", 50),
            Err(StreamDeckError::Hid(_))
        ));
        assert!(matches!(
            mgr.reset_deck("bare"),
            Err(StreamDeckError::Hid(_))
        ));

        assert_eq!(
            mgr.set_brightness("missing", 50),
            Err(StreamDeckError::DeckNotFound("missing".into()))
        );
        assert_eq!(
            mgr.reset_deck("missing"),
            Err(StreamDeckError::DeckNotFound("missing".into()))
        );
    }

    #[test]
    fn connect_discovered_devices_smoke() {
        let mut mgr = DeckManager::new();
        let ids = mgr
            .connect_discovered_devices()
            .expect("HID discovery should succeed");
        for id in &ids {
            let deck = mgr.deck(id).expect("attached deck should be registered");
            assert!(DeviceDescriptor::for_kind(deck.kind).is_some());
            assert!(mgr.profile(id).is_some());
        }
        // A second scan must not fail or duplicate already-connected decks.
        assert!(mgr.connect_discovered_devices().is_ok());
    }

    #[test]
    fn upload_plus_touchstrip_and_neo_infobar_reports() {
        let mut mgr = DeckManager::new();

        let plus_transport = MemoryTransport::new();
        let plus_probe = plus_transport.clone();
        mgr.connect_deck(
            ConnectedDeck {
                id: "plus-1".into(),
                serial: None,
                kind: DeckDeviceKind::ElgatoPlus,
                active_page: 0,
            },
            Box::new(plus_transport),
            profile_with_pages(DeckDeviceKind::ElgatoPlus, &["Main"]),
        )
        .unwrap();

        let seg = TouchStripSegment {
            title: "VOL".into(),
            value: "80%".into(),
            progress: Some(0.8),
            ..Default::default()
        };
        mgr.upload_touchstrip_segment("plus-1", 1, &seg).unwrap();
        let seg_reports = plus_probe.take_written_reports();
        assert!(!seg_reports.is_empty());
        assert_eq!(&seg_reports[0][0..2], &[0x02, 0x0C]);
        assert_eq!(
            u16::from_le_bytes(seg_reports[0][2..4].try_into().unwrap()),
            200
        );

        let full = TouchStripRenderer::render_full(&[
            seg,
            TouchStripSegment::default(),
            TouchStripSegment::default(),
            TouchStripSegment::default(),
        ]);
        mgr.upload_touchstrip_full("plus-1", &full).unwrap();
        let full_reports = plus_probe.take_written_reports();
        assert!(!full_reports.is_empty());
        assert_eq!(
            u16::from_le_bytes(full_reports[0][6..8].try_into().unwrap()),
            800
        );

        let neo_transport = MemoryTransport::new();
        let neo_probe = neo_transport.clone();
        mgr.connect_deck(
            ConnectedDeck {
                id: "neo-1".into(),
                serial: None,
                kind: DeckDeviceKind::ElgatoNeo,
                active_page: 0,
            },
            Box::new(neo_transport),
            profile_with_pages(DeckDeviceKind::ElgatoNeo, &["Main"]),
        )
        .unwrap();

        mgr.render_and_upload_infobar(
            "neo-1",
            &InfobarState {
                center_text: "MAIN".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let neo_reports = neo_probe.take_written_reports();
        assert!(!neo_reports.is_empty());
        assert_eq!(&neo_reports[0][0..2], &[0x02, 0x0B]);

        // Cross-device mismatches fail cleanly.
        assert!(matches!(
            mgr.render_and_upload_infobar("plus-1", &InfobarState::default()),
            Err(StreamDeckError::UnsupportedDevice(_))
        ));
        assert!(matches!(
            mgr.upload_touchstrip_full("neo-1", &full),
            Err(StreamDeckError::UnsupportedDevice(_))
        ));
    }
}
