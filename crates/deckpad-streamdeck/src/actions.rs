//! Action executor and event emission layer.
//!
//! Resolves raw key/dial input into typed [`DeckEvent`]s. Navigation actions
//! (`SwitchPage`, `OpenFolder`, `NavigateBack`) are applied to the
//! [`DeckManager`] directly; all other [`DeckAction`]s are emitted as
//! [`DeckEvent::Action`] for the daemon to dispatch.

use crate::StreamDeckError;
use crate::manager::DeckManager;
use deckpad_core::deck::DeckAction;

/// Raw input from a physical deck or virtual grid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeckInput {
    KeyPress {
        key_index: usize,
    },
    KeyRelease {
        key_index: usize,
    },
    DialRotate {
        dial_index: usize,
        delta: i32,
    },
    DialPress {
        dial_index: usize,
    },
    DialRelease {
        dial_index: usize,
    },
    /// Stream Deck+ touchstrip tap or long press.
    TouchTap {
        x: u16,
        y: u16,
        long: bool,
    },
    /// Stream Deck+ touchstrip swipe gesture.
    TouchSwipe {
        start_x: u16,
        start_y: u16,
        end_x: u16,
        end_y: u16,
    },
    /// Stream Deck Neo capacitive touch point pressed (`0` = left, `1` = right).
    TouchPointPress {
        point_index: usize,
    },
    /// Stream Deck Neo capacitive touch point released (`0` = left, `1` = right).
    TouchPointRelease {
        point_index: usize,
    },
}

/// Typed event emitted after processing deck input.
#[derive(Debug, Clone, PartialEq)]
pub enum DeckEvent {
    KeyPressed {
        deck_id: String,
        key_index: usize,
    },
    KeyReleased {
        deck_id: String,
        key_index: usize,
    },
    DialRotated {
        deck_id: String,
        dial_index: usize,
        delta: i32,
    },
    DialPressed {
        deck_id: String,
        dial_index: usize,
    },
    DialReleased {
        deck_id: String,
        dial_index: usize,
    },
    TouchTapped {
        deck_id: String,
        x: u16,
        y: u16,
        long: bool,
    },
    TouchSwiped {
        deck_id: String,
        start_x: u16,
        start_y: u16,
        end_x: u16,
        end_y: u16,
    },
    TouchPointPressed {
        deck_id: String,
        point_index: usize,
    },
    TouchPointReleased {
        deck_id: String,
        point_index: usize,
    },
    /// Internal navigation changed the deck's active page.
    PageChanged {
        deck_id: String,
        page_index: usize,
    },
    /// External action to dispatch (soundboard, hotkey, shell, media, OBS).
    Action {
        deck_id: String,
        action: DeckAction,
    },
}

/// Stateless executor mapping deck input to navigation updates and events.
pub struct ActionExecutor;

impl ActionExecutor {
    /// Process one raw input event from `deck_id`.
    pub fn handle_input(
        manager: &mut DeckManager,
        deck_id: &str,
        input: DeckInput,
    ) -> Result<Vec<DeckEvent>, StreamDeckError> {
        if manager.deck(deck_id).is_none() {
            return Err(StreamDeckError::DeckNotFound(deck_id.to_string()));
        }
        let deck = deck_id.to_string();
        match input {
            DeckInput::KeyPress { key_index } => {
                let mut events = vec![DeckEvent::KeyPressed {
                    deck_id: deck,
                    key_index,
                }];
                if let Some(action) = manager.resolve_key_action(deck_id, key_index).cloned() {
                    events.extend(Self::execute_action(manager, deck_id, &action)?);
                }
                Ok(events)
            }
            DeckInput::KeyRelease { key_index } => Ok(vec![DeckEvent::KeyReleased {
                deck_id: deck,
                key_index,
            }]),
            DeckInput::DialRotate { dial_index, delta } => Ok(vec![DeckEvent::DialRotated {
                deck_id: deck,
                dial_index,
                delta,
            }]),
            DeckInput::DialPress { dial_index } => Ok(vec![DeckEvent::DialPressed {
                deck_id: deck,
                dial_index,
            }]),
            DeckInput::DialRelease { dial_index } => Ok(vec![DeckEvent::DialReleased {
                deck_id: deck,
                dial_index,
            }]),
            DeckInput::TouchTap { x, y, long } => Ok(vec![DeckEvent::TouchTapped {
                deck_id: deck,
                x,
                y,
                long,
            }]),
            DeckInput::TouchSwipe {
                start_x,
                start_y,
                end_x,
                end_y,
            } => Ok(vec![DeckEvent::TouchSwiped {
                deck_id: deck,
                start_x,
                start_y,
                end_x,
                end_y,
            }]),
            DeckInput::TouchPointPress { point_index } => Ok(vec![DeckEvent::TouchPointPressed {
                deck_id: deck,
                point_index,
            }]),
            DeckInput::TouchPointRelease { point_index } => {
                Ok(vec![DeckEvent::TouchPointReleased {
                    deck_id: deck,
                    point_index,
                }])
            }
        }
    }

    /// Execute a resolved action: navigation mutates the manager and emits
    /// `PageChanged`; everything else is returned as `DeckEvent::Action`.
    pub fn execute_action(
        manager: &mut DeckManager,
        deck_id: &str,
        action: &DeckAction,
    ) -> Result<Vec<DeckEvent>, StreamDeckError> {
        if manager.deck(deck_id).is_none() {
            return Err(StreamDeckError::DeckNotFound(deck_id.to_string()));
        }
        let deck = deck_id.to_string();
        let event = match action {
            DeckAction::SwitchPage { page_index } => {
                manager.switch_page(deck_id, *page_index)?;
                Some(DeckEvent::PageChanged {
                    deck_id: deck,
                    page_index: *page_index,
                })
            }
            DeckAction::OpenFolder { folder_id } => {
                let page_index = manager.open_folder(deck_id, *folder_id)?;
                Some(DeckEvent::PageChanged {
                    deck_id: deck,
                    page_index,
                })
            }
            DeckAction::NavigateBack => {
                manager
                    .pop_page(deck_id)?
                    .map(|page_index| DeckEvent::PageChanged {
                        deck_id: deck,
                        page_index,
                    })
            }
            external => Some(DeckEvent::Action {
                deck_id: deck,
                action: external.clone(),
            }),
        };
        Ok(event.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manager::ConnectedDeck;
    use deckpad_core::deck::{
        DeckDeviceKind, DeckKey, DeckPage, DeckProfile, KeyVisual, MediaKey, ObsAction,
    };
    use deckpad_core::sound::{CategoryId, RoutingTarget, SoundId};
    use std::collections::BTreeMap;
    use uuid::Uuid;

    fn key(label: &str, action: DeckAction) -> DeckKey {
        DeckKey {
            visual: KeyVisual {
                label: label.into(),
                ..Default::default()
            },
            action,
        }
    }

    struct Fixture {
        mgr: DeckManager,
        sound_id: SoundId,
    }

    fn fixture() -> Fixture {
        let sound_id = SoundId::new();
        let folder_a = Uuid::new_v4();
        let folder_b = Uuid::new_v4();
        let kind = DeckDeviceKind::Virtual { rows: 2, cols: 4 };

        let mut main_keys = BTreeMap::new();
        main_keys.insert(
            0,
            key(
                "Play",
                DeckAction::PlaySound {
                    sound_id,
                    routing: Some(RoutingTarget::MicOnly),
                },
            ),
        );
        main_keys.insert(
            1,
            key(
                "Open A",
                DeckAction::OpenFolder {
                    folder_id: folder_a,
                },
            ),
        );
        main_keys.insert(2, key("Page 2", DeckAction::SwitchPage { page_index: 2 }));

        let mut folder_a_keys = BTreeMap::new();
        folder_a_keys.insert(0, key("Mute", DeckAction::ToggleMicMute));
        folder_a_keys.insert(1, key("Back", DeckAction::NavigateBack));
        folder_a_keys.insert(
            2,
            key(
                "Open B",
                DeckAction::OpenFolder {
                    folder_id: folder_b,
                },
            ),
        );

        let mut folder_b_keys = BTreeMap::new();
        folder_b_keys.insert(0, key("Stop", DeckAction::StopAll));
        folder_b_keys.insert(1, key("Back", DeckAction::NavigateBack));
        folder_b_keys.insert(2, key("Home", DeckAction::SwitchPage { page_index: 0 }));

        let profile = DeckProfile {
            id: Uuid::new_v4(),
            name: "Actions".into(),
            device_kind: kind,
            pages: vec![
                DeckPage {
                    id: Uuid::new_v4(),
                    name: "Main".into(),
                    keys: main_keys, dials: Default::default()
                },
                DeckPage {
                    id: folder_a,
                    name: "Folder A".into(),
                    keys: folder_a_keys, dials: Default::default()
                },
                DeckPage {
                    id: folder_b,
                    name: "Folder B".into(),
                    keys: folder_b_keys, dials: Default::default()
                },
            ],
        };
        let mut mgr = DeckManager::new();
        mgr.register_deck(
            ConnectedDeck {
                id: "deck-1".into(),
                serial: None,
                kind,
                active_page: 0,
            },
            profile,
        );
        Fixture { mgr, sound_id }
    }

    fn press(mgr: &mut DeckManager, key_index: usize) -> Vec<DeckEvent> {
        ActionExecutor::handle_input(mgr, "deck-1", DeckInput::KeyPress { key_index }).unwrap()
    }

    #[test]
    fn key_press_and_release_resolve_actions() {
        let mut f = fixture();

        let events = press(&mut f.mgr, 0);
        assert_eq!(
            events,
            vec![
                DeckEvent::KeyPressed {
                    deck_id: "deck-1".into(),
                    key_index: 0
                },
                DeckEvent::Action {
                    deck_id: "deck-1".into(),
                    action: DeckAction::PlaySound {
                        sound_id: f.sound_id,
                        routing: Some(RoutingTarget::MicOnly),
                    },
                },
            ]
        );

        let release = ActionExecutor::handle_input(
            &mut f.mgr,
            "deck-1",
            DeckInput::KeyRelease { key_index: 0 },
        )
        .unwrap();
        assert_eq!(
            release,
            vec![DeckEvent::KeyReleased {
                deck_id: "deck-1".into(),
                key_index: 0
            }]
        );

        let unbound = press(&mut f.mgr, 7);
        assert_eq!(
            unbound,
            vec![DeckEvent::KeyPressed {
                deck_id: "deck-1".into(),
                key_index: 7
            }]
        );

        let missing = StreamDeckError::DeckNotFound("missing".into());
        assert_eq!(
            ActionExecutor::handle_input(
                &mut f.mgr,
                "missing",
                DeckInput::KeyPress { key_index: 0 }
            ),
            Err(missing.clone())
        );
        assert_eq!(
            ActionExecutor::handle_input(
                &mut f.mgr,
                "missing",
                DeckInput::KeyRelease { key_index: 0 }
            ),
            Err(missing)
        );
    }

    #[test]
    fn open_folder_and_back_are_handled_internally() {
        let mut f = fixture();

        // Main key 1 opens Folder A.
        assert_eq!(
            press(&mut f.mgr, 1),
            vec![
                DeckEvent::KeyPressed {
                    deck_id: "deck-1".into(),
                    key_index: 1
                },
                DeckEvent::PageChanged {
                    deck_id: "deck-1".into(),
                    page_index: 1
                },
            ]
        );
        assert_eq!(f.mgr.active_page("deck-1"), Some(1));
        assert_eq!(f.mgr.folder_stack("deck-1"), Some(&[0usize][..]));

        // Folder A key 0 now resolves to its own binding, not Main's.
        assert_eq!(
            press(&mut f.mgr, 0),
            vec![
                DeckEvent::KeyPressed {
                    deck_id: "deck-1".into(),
                    key_index: 0
                },
                DeckEvent::Action {
                    deck_id: "deck-1".into(),
                    action: DeckAction::ToggleMicMute,
                },
            ]
        );

        // Folder A key 2 opens Folder B.
        assert_eq!(
            press(&mut f.mgr, 2),
            vec![
                DeckEvent::KeyPressed {
                    deck_id: "deck-1".into(),
                    key_index: 2
                },
                DeckEvent::PageChanged {
                    deck_id: "deck-1".into(),
                    page_index: 2
                },
            ]
        );
        assert_eq!(f.mgr.folder_stack("deck-1"), Some(&[0usize, 1][..]));

        // Folder B key 1 navigates back to Folder A, then back to Main.
        assert_eq!(
            press(&mut f.mgr, 1),
            vec![
                DeckEvent::KeyPressed {
                    deck_id: "deck-1".into(),
                    key_index: 1
                },
                DeckEvent::PageChanged {
                    deck_id: "deck-1".into(),
                    page_index: 1
                },
            ]
        );
        assert_eq!(
            press(&mut f.mgr, 1),
            vec![
                DeckEvent::KeyPressed {
                    deck_id: "deck-1".into(),
                    key_index: 1
                },
                DeckEvent::PageChanged {
                    deck_id: "deck-1".into(),
                    page_index: 0
                },
            ]
        );
        assert_eq!(f.mgr.active_page("deck-1"), Some(0));
        assert_eq!(f.mgr.folder_stack("deck-1"), Some(&[][..]));

        // Back with an empty stack is handled internally as a no-op.
        assert_eq!(
            ActionExecutor::execute_action(&mut f.mgr, "deck-1", &DeckAction::NavigateBack)
                .unwrap(),
            vec![]
        );
        assert_eq!(f.mgr.active_page("deck-1"), Some(0));

        // Folder navigation errors propagate.
        let missing_folder = Uuid::new_v4();
        assert_eq!(
            ActionExecutor::execute_action(
                &mut f.mgr,
                "deck-1",
                &DeckAction::OpenFolder {
                    folder_id: missing_folder
                }
            ),
            Err(StreamDeckError::FolderNotFound(missing_folder))
        );
        assert_eq!(f.mgr.active_page("deck-1"), Some(0));
    }

    #[test]
    fn switch_page_is_handled_internally() {
        let mut f = fixture();

        // Main key 2 switches directly to page 2.
        assert_eq!(
            press(&mut f.mgr, 2),
            vec![
                DeckEvent::KeyPressed {
                    deck_id: "deck-1".into(),
                    key_index: 2
                },
                DeckEvent::PageChanged {
                    deck_id: "deck-1".into(),
                    page_index: 2
                },
            ]
        );
        assert_eq!(f.mgr.active_page("deck-1"), Some(2));
        assert_eq!(f.mgr.folder_stack("deck-1"), Some(&[][..]));

        // Folder B key 2 switches back to page 0.
        assert_eq!(
            press(&mut f.mgr, 2),
            vec![
                DeckEvent::KeyPressed {
                    deck_id: "deck-1".into(),
                    key_index: 2
                },
                DeckEvent::PageChanged {
                    deck_id: "deck-1".into(),
                    page_index: 0
                },
            ]
        );
        assert_eq!(f.mgr.active_page("deck-1"), Some(0));

        assert_eq!(
            ActionExecutor::execute_action(
                &mut f.mgr,
                "deck-1",
                &DeckAction::SwitchPage { page_index: 42 }
            ),
            Err(StreamDeckError::PageOutOfRange(42))
        );
        assert_eq!(f.mgr.active_page("deck-1"), Some(0));
    }

    #[test]
    fn dial_input_emits_typed_events() {
        let mut f = fixture();

        assert_eq!(
            ActionExecutor::handle_input(
                &mut f.mgr,
                "deck-1",
                DeckInput::DialRotate {
                    dial_index: 1,
                    delta: -3
                }
            )
            .unwrap(),
            vec![DeckEvent::DialRotated {
                deck_id: "deck-1".into(),
                dial_index: 1,
                delta: -3
            }]
        );
        assert_eq!(
            ActionExecutor::handle_input(
                &mut f.mgr,
                "deck-1",
                DeckInput::DialPress { dial_index: 2 }
            )
            .unwrap(),
            vec![DeckEvent::DialPressed {
                deck_id: "deck-1".into(),
                dial_index: 2
            }]
        );
        assert_eq!(
            ActionExecutor::handle_input(
                &mut f.mgr,
                "missing",
                DeckInput::DialPress { dial_index: 0 }
            ),
            Err(StreamDeckError::DeckNotFound("missing".into()))
        );
    }

    #[test]
    fn plus_touch_and_neo_touch_point_inputs_emit_typed_events() {
        let mut f = fixture();

        assert_eq!(
            ActionExecutor::handle_input(
                &mut f.mgr,
                "deck-1",
                DeckInput::DialRelease { dial_index: 2 }
            )
            .unwrap(),
            vec![DeckEvent::DialReleased {
                deck_id: "deck-1".into(),
                dial_index: 2
            }]
        );
        assert_eq!(
            ActionExecutor::handle_input(
                &mut f.mgr,
                "deck-1",
                DeckInput::TouchTap {
                    x: 150,
                    y: 40,
                    long: true
                }
            )
            .unwrap(),
            vec![DeckEvent::TouchTapped {
                deck_id: "deck-1".into(),
                x: 150,
                y: 40,
                long: true
            }]
        );
        assert_eq!(
            ActionExecutor::handle_input(
                &mut f.mgr,
                "deck-1",
                DeckInput::TouchSwipe {
                    start_x: 10,
                    start_y: 50,
                    end_x: 700,
                    end_y: 50
                }
            )
            .unwrap(),
            vec![DeckEvent::TouchSwiped {
                deck_id: "deck-1".into(),
                start_x: 10,
                start_y: 50,
                end_x: 700,
                end_y: 50
            }]
        );
        assert_eq!(
            ActionExecutor::handle_input(
                &mut f.mgr,
                "deck-1",
                DeckInput::TouchPointPress { point_index: 0 }
            )
            .unwrap(),
            vec![DeckEvent::TouchPointPressed {
                deck_id: "deck-1".into(),
                point_index: 0
            }]
        );
        assert_eq!(
            ActionExecutor::handle_input(
                &mut f.mgr,
                "deck-1",
                DeckInput::TouchPointRelease { point_index: 1 }
            )
            .unwrap(),
            vec![DeckEvent::TouchPointReleased {
                deck_id: "deck-1".into(),
                point_index: 1
            }]
        );
    }

    #[test]
    fn external_actions_are_emitted_for_daemon_dispatch() {
        let mut f = fixture();
        let actions = vec![
            DeckAction::StopAll,
            DeckAction::TogglePause,
            DeckAction::ToggleMicMute,
            DeckAction::SetRouting(RoutingTarget::SpeakersOnly),
            DeckAction::SelectCategory(CategoryId::new()),
            DeckAction::AdjustVolume { delta_db: -1.5 },
            DeckAction::SendHotkey {
                chord: "Ctrl+Shift+M".into(),
            },
            DeckAction::RunCommand {
                program: "notepad.exe".into(),
                args: vec!["a.txt".into()],
            },
            DeckAction::MediaControl(MediaKey::PlayPause),
            DeckAction::Obs(ObsAction::ToggleRecord),
        ];

        for action in actions {
            let events = ActionExecutor::execute_action(&mut f.mgr, "deck-1", &action).unwrap();
            assert_eq!(
                events,
                vec![DeckEvent::Action {
                    deck_id: "deck-1".into(),
                    action: action.clone(),
                }]
            );
        }

        assert_eq!(
            ActionExecutor::execute_action(&mut f.mgr, "missing", &DeckAction::StopAll),
            Err(StreamDeckError::DeckNotFound("missing".into()))
        );
    }
}
