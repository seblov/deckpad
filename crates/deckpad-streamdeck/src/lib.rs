//! Direct native Elgato Stream Deck USB HID driver layer, key renderer, and unified virtual/physical deck manager.

use deckpad_core::deck::{DeckAction, DeckDeviceKind, DeckProfile};
use std::collections::HashMap;
use thiserror::Error;

/// Elgato USB Vendor ID.
pub const ELGATO_VENDOR_ID: u16 = 0x0FD9;

#[derive(Debug, Error)]
pub enum StreamDeckError {
    #[error("deck not found: {0}")]
    DeckNotFound(String),
    #[error("HID transport error: {0}")]
    Hid(String),
}

/// Hardware descriptor for a connected physical or virtual deck.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectedDeck {
    pub id: String,
    pub serial: Option<String>,
    pub kind: DeckDeviceKind,
    pub active_page: usize,
}

/// Unified manager for physical Elgato Stream Decks and in-app virtual decks.
#[derive(Debug, Default)]
pub struct DeckManager {
    decks: HashMap<String, ConnectedDeck>,
    profiles: HashMap<String, DeckProfile>,
}

impl DeckManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_deck(&mut self, deck: ConnectedDeck, profile: DeckProfile) {
        let id = deck.id.clone();
        self.decks.insert(id.clone(), deck);
        self.profiles.insert(id, profile);
    }

    pub fn list_decks(&self) -> Vec<&ConnectedDeck> {
        self.decks.values().collect()
    }

    /// Resolve the action bound to `key_index` on the deck's currently active page.
    pub fn resolve_key_action(&self, deck_id: &str, key_index: usize) -> Option<&DeckAction> {
        let deck = self.decks.get(deck_id)?;
        let profile = self.profiles.get(deck_id)?;
        let page = profile.pages.get(deck.active_page)?;
        page.keys.get(&key_index).map(|k| &k.action)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deckpad_core::deck::{DeckKey, DeckPage, KeyVisual};
    use std::collections::BTreeMap;
    use uuid::Uuid;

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
}
