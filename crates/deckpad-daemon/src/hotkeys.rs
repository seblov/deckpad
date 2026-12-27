//! Sound hotkey bindings and dispatch.
//!
//! Modifier bits and virtual-key codes follow Soundpad's `.spl` hotkey encoding
//! (`docs/re/spl-format.md` §4).

use deckpad_core::sound::SoundId;

/// `keyModifiers` bits from the `.spl` format.
pub const MOD_ALT: u32 = 0x01;
pub const MOD_CTRL: u32 = 0x02;
pub const MOD_SHIFT: u32 = 0x04;
pub const MOD_WIN: u32 = 0x08;
pub const MOD_RCTRL: u32 = 0x10;
pub const MOD_RSHIFT: u32 = 0x20;
pub const MOD_RWIN: u32 = 0x40;
pub const MOD_RALT: u32 = 0x80;

/// A global hotkey in Soundpad's `.spl` encoding: modifier bitmask plus Win32 virtual key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HotkeyBinding {
    pub modifiers: u32,
    pub vk_code: u16,
}

impl HotkeyBinding {
    pub const fn new(modifiers: u32, vk_code: u16) -> Self {
        Self {
            modifiers,
            vk_code,
        }
    }

    /// Parse strings such as `"Ctrl+Shift+F1"`, `"A"`, `"Alt+Space"` or `"VK118"`.
    pub fn parse(input: &str) -> Option<Self> {
        let raw = input.trim();
        if raw.is_empty() {
            return None;
        }
        let mut parts = raw.split('+').map(str::trim);
        let key_part = parts.next_back()?;
        let mut modifiers = 0u32;
        for part in parts {
            modifiers |= modifier_bit(part)?;
        }
        let vk_code = parse_vk(key_part)?;
        Some(Self {
            modifiers,
            vk_code,
        })
    }
}

fn modifier_bit(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "alt" => Some(MOD_ALT),
        "ctrl" | "control" => Some(MOD_CTRL),
        "shift" => Some(MOD_SHIFT),
        "win" | "windows" => Some(MOD_WIN),
        "rctrl" | "rightctrl" => Some(MOD_RCTRL),
        "rshift" | "rightshift" => Some(MOD_RSHIFT),
        "rwin" | "rightwin" => Some(MOD_RWIN),
        "ralt" | "rightalt" => Some(MOD_RALT),
        _ => None,
    }
}

fn parse_vk(name: &str) -> Option<u16> {
    if name.is_empty() {
        return None;
    }
    let upper = name.to_ascii_uppercase();
    if let Some(code) = upper
        .strip_prefix("VK")
        .and_then(|digits| digits.parse::<u16>().ok())
    {
        return (code != 0).then_some(code);
    }
    if let Some(number) = upper
        .strip_prefix('F')
        .and_then(|digits| digits.parse::<u16>().ok())
        && (1..=24).contains(&number)
    {
        return Some(0x70 + number - 1);
    }
    if let Some(number) = upper
        .strip_prefix("NUMPAD")
        .and_then(|digits| digits.parse::<u16>().ok())
        && number <= 9
    {
        return Some(0x60 + number);
    }
    let bytes = upper.as_bytes();
    if bytes.len() == 1 && bytes[0].is_ascii_alphanumeric() {
        return Some(u16::from(bytes[0]));
    }
    let vk = match upper.as_str() {
        "SPACE" => 0x20,
        "TAB" => 0x09,
        "ENTER" | "RETURN" => 0x0D,
        "ESC" | "ESCAPE" => 0x1B,
        "BACKSPACE" | "BACK" => 0x08,
        "DELETE" | "DEL" => 0x2E,
        "INSERT" | "INS" => 0x2D,
        "HOME" => 0x24,
        "END" => 0x23,
        "PAGEUP" | "PGUP" => 0x21,
        "PAGEDOWN" | "PGDN" => 0x22,
        "UP" | "ARROWUP" => 0x26,
        "DOWN" | "ARROWDOWN" => 0x28,
        "LEFT" | "ARROWLEFT" => 0x25,
        "RIGHT" | "ARROWRIGHT" => 0x27,
        "CAPSLOCK" => 0x14,
        "NUMLOCK" => 0x90,
        "SCROLLLOCK" => 0x91,
        "PAUSE" => 0x13,
        "PRINTSCREEN" | "PRTSC" => 0x2C,
        _ => return None,
    };
    Some(vk)
}

/// What a bound hotkey launches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HotkeyTarget {
    SoundId(SoundId),
    /// 1-based Soundpad-compatible sound index.
    Index(u32),
    /// Stop all active soundboard playback.
    StopAll,
}

/// Result of dispatching a hotkey press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyAction {
    Play { target: HotkeyTarget },
    Stop,
    Unbound,
}

/// Maps hotkey bindings to sounds and applies `autoStopByHotkey` toggle semantics:
/// with the toggle enabled (default), pressing the active sound's hotkey stops playback;
/// with it disabled, the press replays the sound instead.
#[derive(Debug, Clone)]
pub struct HotkeyDispatcher {
    bindings: Vec<(HotkeyBinding, HotkeyTarget)>,
    auto_stop_by_hotkey: bool,
}

impl Default for HotkeyDispatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl HotkeyDispatcher {
    pub fn new() -> Self {
        Self::with_auto_stop(true)
    }

    pub fn with_auto_stop(auto_stop_by_hotkey: bool) -> Self {
        Self {
            bindings: Vec::new(),
            auto_stop_by_hotkey,
        }
    }

    pub fn auto_stop_by_hotkey(&self) -> bool {
        self.auto_stop_by_hotkey
    }

    pub fn set_auto_stop_by_hotkey(&mut self, enabled: bool) {
        self.auto_stop_by_hotkey = enabled;
    }

    /// Bind `binding` to `target`, replacing any previous target for the same binding.
    pub fn bind(&mut self, binding: HotkeyBinding, target: HotkeyTarget) {
        if let Some(existing) = self
            .bindings
            .iter_mut()
            .find(|(candidate, _)| *candidate == binding)
        {
            existing.1 = target;
        } else {
            self.bindings.push((binding, target));
        }
    }

    pub fn unbind(&mut self, binding: HotkeyBinding) {
        self.bindings
            .retain(|(candidate, _)| *candidate != binding);
    }

    pub fn clear(&mut self) {
        self.bindings.clear();
    }

    pub fn target_for(&self, binding: HotkeyBinding) -> Option<HotkeyTarget> {
        self.bindings
            .iter()
            .find(|(candidate, _)| *candidate == binding)
            .map(|(_, target)| *target)
    }

    /// All currently configured `(binding, target)` pairs.
    pub fn bindings(&self) -> &[(HotkeyBinding, HotkeyTarget)] {
        &self.bindings
    }

    /// All currently bound [`HotkeyBinding`]s.
    pub fn active_bindings(&self) -> Vec<HotkeyBinding> {
        self.bindings.iter().map(|(binding, _)| *binding).collect()
    }

    /// Resolve a hotkey press against `active`, the target currently playing (if any).
    pub fn dispatch(&self, binding: HotkeyBinding, active: Option<HotkeyTarget>) -> HotkeyAction {
        let Some(target) = self.target_for(binding) else {
            return HotkeyAction::Unbound;
        };
        if target == HotkeyTarget::StopAll {
            return HotkeyAction::Stop;
        }
        if self.auto_stop_by_hotkey && active == Some(target) {
            HotkeyAction::Stop
        } else {
            HotkeyAction::Play { target }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifier_bits_match_spl_encoding() {
        assert_eq!(
            [
                MOD_ALT, MOD_CTRL, MOD_SHIFT, MOD_WIN, MOD_RCTRL, MOD_RSHIFT, MOD_RWIN, MOD_RALT,
            ],
            [0x01, 0x02, 0x04, 0x08, 0x10, 0x20, 0x40, 0x80]
        );
    }

    #[test]
    fn parses_modifiers_and_key_names() {
        let binding = HotkeyBinding::parse("Ctrl+Shift+F1").unwrap();
        assert_eq!(binding.modifiers, MOD_CTRL | MOD_SHIFT);
        assert_eq!(binding.vk_code, 0x70);
        assert_eq!(
            binding,
            HotkeyBinding::new(0x02 | 0x04, 0x70),
            "Ctrl+Shift+F1 = modifiers 6, VK_F1 0x70"
        );

        assert_eq!(
            HotkeyBinding::parse("A"),
            Some(HotkeyBinding::new(0, 0x41))
        );
        assert_eq!(
            HotkeyBinding::parse("  ctrl + shift + f12 "),
            Some(HotkeyBinding::new(MOD_CTRL | MOD_SHIFT, 0x7B))
        );
        assert_eq!(
            HotkeyBinding::parse("alt+Win+Space"),
            Some(HotkeyBinding::new(MOD_ALT | MOD_WIN, 0x20))
        );
        assert_eq!(
            HotkeyBinding::parse("VK118"),
            Some(HotkeyBinding::new(0, 0x76))
        );
        assert_eq!(
            HotkeyBinding::parse("RAlt+NumPad5"),
            Some(HotkeyBinding::new(MOD_RALT, 0x65))
        );
        assert_eq!(
            HotkeyBinding::parse("Ctrl+Delete"),
            Some(HotkeyBinding::new(MOD_CTRL, 0x2E))
        );

        for invalid in [
            "",
            "   ",
            "Ctrl+",
            "Ctrl++",
            "Ctrl+Nope",
            "F25",
            "VK0",
            "Num12",
            "Hyper+A",
        ] {
            assert_eq!(HotkeyBinding::parse(invalid), None, "input = {invalid:?}");
        }
    }

    #[test]
    fn dispatcher_triggers_bound_targets_and_toggles_active_sound() {
        let id = SoundId::new();
        let f1 = HotkeyBinding::parse("Ctrl+Shift+F1").unwrap();
        let f2 = HotkeyBinding::parse("F2").unwrap();
        let unbound = HotkeyBinding::parse("F3").unwrap();

        let mut dispatcher = HotkeyDispatcher::new();
        assert!(dispatcher.auto_stop_by_hotkey());
        dispatcher.bind(f1, HotkeyTarget::SoundId(id));
        dispatcher.bind(f2, HotkeyTarget::Index(2));

        // Unbound key does nothing.
        assert_eq!(dispatcher.dispatch(unbound, None), HotkeyAction::Unbound);

        // Bound key starts its target when nothing (or another sound) is active.
        assert_eq!(
            dispatcher.dispatch(f1, None),
            HotkeyAction::Play {
                target: HotkeyTarget::SoundId(id)
            }
        );
        assert_eq!(
            dispatcher.dispatch(f1, Some(HotkeyTarget::Index(2))),
            HotkeyAction::Play {
                target: HotkeyTarget::SoundId(id)
            }
        );
        // Pressing the active sound's hotkey stops playback.
        assert_eq!(
            dispatcher.dispatch(f1, Some(HotkeyTarget::SoundId(id))),
            HotkeyAction::Stop
        );
        assert_eq!(
            dispatcher.dispatch(f2, Some(HotkeyTarget::Index(2))),
            HotkeyAction::Stop
        );
        assert_eq!(
            dispatcher.dispatch(f2, None),
            HotkeyAction::Play {
                target: HotkeyTarget::Index(2)
            }
        );

        // With auto_stop_by_hotkey off, the active hotkey replays instead of stopping.
        dispatcher.set_auto_stop_by_hotkey(false);
        assert!(!dispatcher.auto_stop_by_hotkey());
        assert_eq!(
            dispatcher.dispatch(f1, Some(HotkeyTarget::SoundId(id))),
            HotkeyAction::Play {
                target: HotkeyTarget::SoundId(id)
            }
        );

        let mut replay = HotkeyDispatcher::with_auto_stop(false);
        replay.bind(f1, HotkeyTarget::SoundId(id));
        assert_eq!(
            replay.dispatch(f1, Some(HotkeyTarget::SoundId(id))),
            HotkeyAction::Play {
                target: HotkeyTarget::SoundId(id)
            }
        );
    }

    #[test]
    fn rebinding_and_unbinding_replace_targets() {
        let f1 = HotkeyBinding::parse("Ctrl+F1").unwrap();
        let first = HotkeyTarget::Index(1);
        let second = HotkeyTarget::Index(2);
        let mut dispatcher = HotkeyDispatcher::new();
        dispatcher.bind(f1, first);
        dispatcher.bind(f1, second);
        assert_eq!(dispatcher.target_for(f1), Some(second));
        assert_eq!(
            dispatcher.dispatch(f1, Some(first)),
            HotkeyAction::Play { target: second }
        );

        dispatcher.unbind(f1);
        assert_eq!(dispatcher.target_for(f1), None);
        assert_eq!(dispatcher.dispatch(f1, None), HotkeyAction::Unbound);

        dispatcher.bind(f1, first);
        dispatcher.clear();
        assert_eq!(dispatcher.dispatch(f1, None), HotkeyAction::Unbound);
    }

    #[test]
    fn stop_all_target_always_dispatches_stop_and_lists_active_bindings() {
        let f1 = HotkeyBinding::parse("Ctrl+F1").unwrap();
        let esc = HotkeyBinding::parse("Ctrl+Shift+Escape").unwrap();
        let mut dispatcher = HotkeyDispatcher::with_auto_stop(false);
        dispatcher.bind(f1, HotkeyTarget::Index(1));
        dispatcher.bind(esc, HotkeyTarget::StopAll);

        assert_eq!(dispatcher.active_bindings(), vec![f1, esc]);
        assert_eq!(dispatcher.bindings().len(), 2);
        // StopAll always resolves to Stop even with auto_stop_by_hotkey disabled or nothing active.
        assert_eq!(dispatcher.dispatch(esc, None), HotkeyAction::Stop);
        assert_eq!(
            dispatcher.dispatch(esc, Some(HotkeyTarget::Index(1))),
            HotkeyAction::Stop
        );
    }
}
