//! Native cross-platform system tray support (`tray-icon`):
//! Show/Hide Window, Stop All, Quit menu items, graceful icon loading/generation,
//! and close-to-tray helpers.

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// High-level actions triggered from the native system tray.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    ShowHide,
    StopAll,
    Quit,
}

/// Maps platform menu item IDs to [`TrayAction`] variants.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrayMenuIds {
    pub show_hide: String,
    pub stop_all: String,
    pub quit: String,
}

impl TrayMenuIds {
    pub fn new(
        show_hide: impl Into<String>,
        stop_all: impl Into<String>,
        quit: impl Into<String>,
    ) -> Self {
        Self {
            show_hide: show_hide.into(),
            stop_all: stop_all.into(),
            quit: quit.into(),
        }
    }

    /// Resolve a tray menu event ID to its corresponding [`TrayAction`].
    pub fn resolve(&self, id: &str) -> Option<TrayAction> {
        if id == self.show_hide {
            Some(TrayAction::ShowHide)
        } else if id == self.stop_all {
            Some(TrayAction::StopAll)
        } else if id == self.quit {
            Some(TrayAction::Quit)
        } else {
            None
        }
    }
}

/// Decide whether a window close request should hide the window to the system tray
/// instead of exiting the application.
pub fn should_hide_to_tray(
    minimize_to_tray: bool,
    quit_requested: bool,
    pending_exit_for_update: bool,
    tray_available: bool,
) -> bool {
    minimize_to_tray && tray_available && !quit_requested && !pending_exit_for_update
}

/// Generate a crisp procedural RGBA8 fallback icon (`size × size`) in the studio dark
/// palette with an amber center pad glyph.
pub fn generate_fallback_icon_rgba(size: u32) -> (Vec<u8>, u32, u32) {
    let size = size.clamp(16, 128);
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let margin = (size / 8).max(2);
    let inner_start = size / 4;
    let inner_end = size - inner_start;

    for y in 0..size {
        for x in 0..size {
            let idx = ((y * size + x) * 4) as usize;
            let in_bg = x >= margin && x < size - margin && y >= margin && y < size - margin;
            let in_pad = x >= inner_start && x < inner_end && y >= inner_start && y < inner_end;
            let color = if in_pad {
                // Studio amber accent (#E89B2D)
                [0xE8, 0x9B, 0x2D, 0xFF]
            } else if in_bg {
                // Studio raised dark (#1C1F24)
                [0x1C, 0x1F, 0x24, 0xFF]
            } else {
                [0x00, 0x00, 0x00, 0x00]
            };
            rgba[idx..idx + 4].copy_from_slice(&color);
        }
    }
    (rgba, size, size)
}

/// Load the embedded `deckpad.png` icon as RGBA8, falling back to a procedural icon.
pub fn load_tray_icon_rgba() -> (Vec<u8>, u32, u32) {
    if let Ok(data) =
        eframe::icon_data::from_png_bytes(include_bytes!("../../../packaging/assets/deckpad.png"))
        && data.width > 0
        && data.height > 0
        && data.rgba.len() == (data.width as usize) * (data.height as usize) * 4
    {
        return (data.rgba, data.width, data.height);
    }
    generate_fallback_icon_rgba(32)
}

/// Owns the live OS system tray icon and polls menu / click events.
/// Dropping [`TrayController`] removes the icon cleanly from the OS tray.
pub struct TrayController {
    _tray_icon: TrayIcon,
    ids: TrayMenuIds,
}

impl TrayController {
    /// Create and register the native system tray icon and context menu.
    pub fn new() -> Result<Self, String> {
        let menu = Menu::new();
        let show_hide_item = MenuItem::new("Show / Hide DeckPad", true, None);
        let stop_all_item = MenuItem::new("Stop All", true, None);
        let quit_item = MenuItem::new("Quit", true, None);

        let ids = TrayMenuIds::new(
            show_hide_item.id().0.clone(),
            stop_all_item.id().0.clone(),
            quit_item.id().0.clone(),
        );

        menu.append(&show_hide_item)
            .map_err(|err| format!("failed to add Show/Hide tray item: {err}"))?;
        menu.append(&stop_all_item)
            .map_err(|err| format!("failed to add Stop All tray item: {err}"))?;
        menu.append(&PredefinedMenuItem::separator())
            .map_err(|err| format!("failed to add tray separator: {err}"))?;
        menu.append(&quit_item)
            .map_err(|err| format!("failed to add Quit tray item: {err}"))?;

        let (rgba, width, height) = load_tray_icon_rgba();
        let icon = Icon::from_rgba(rgba, width, height)
            .map_err(|err| format!("failed to construct tray icon: {err}"))?;

        let tray_icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip("DeckPad")
            .with_icon(icon)
            .build()
            .map_err(|err| format!("failed to build system tray icon: {err}"))?;

        Ok(Self {
            _tray_icon: tray_icon,
            ids,
        })
    }

    /// Drain all pending tray menu and tray icon click events.
    pub fn poll_actions(&self) -> Vec<TrayAction> {
        let mut actions = Vec::new();
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            if let Some(action) = self.ids.resolve(&event.id.0) {
                actions.push(action);
            }
        }
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            match event {
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
                | TrayIconEvent::DoubleClick {
                    button: MouseButton::Left,
                    ..
                } => {
                    actions.push(TrayAction::ShowHide);
                }
                _ => {}
            }
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_ids_map_to_expected_tray_actions() {
        let ids = TrayMenuIds::new("item-show", "item-stop", "item-quit");
        assert_eq!(ids.resolve("item-show"), Some(TrayAction::ShowHide));
        assert_eq!(ids.resolve("item-stop"), Some(TrayAction::StopAll));
        assert_eq!(ids.resolve("item-quit"), Some(TrayAction::Quit));
        assert_eq!(ids.resolve("unknown-id"), None);
    }

    #[test]
    fn close_to_tray_decision_respects_quit_and_update_flags() {
        assert!(should_hide_to_tray(true, false, false, true));
        assert!(!should_hide_to_tray(false, false, false, true));
        assert!(!should_hide_to_tray(true, true, false, true));
        assert!(!should_hide_to_tray(true, false, true, true));
        assert!(!should_hide_to_tray(true, false, false, false));
    }

    #[test]
    fn fallback_icon_generates_valid_non_empty_rgba() {
        let (rgba, width, height) = generate_fallback_icon_rgba(32);
        assert_eq!(width, 32);
        assert_eq!(height, 32);
        assert_eq!(rgba.len(), 32 * 32 * 4);
        // Center pixel should be the amber accent (#E89B2D).
        let center_idx = ((16 * 32 + 16) * 4) as usize;
        assert_eq!(&rgba[center_idx..center_idx + 4], &[0xE8, 0x9B, 0x2D, 0xFF]);
    }

    #[test]
    fn load_tray_icon_returns_valid_rgba_dimensions() {
        let (rgba, width, height) = load_tray_icon_rgba();
        assert!(width > 0 && height > 0);
        assert_eq!(rgba.len(), (width as usize) * (height as usize) * 4);
    }
}
