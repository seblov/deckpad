//! Automatic Push-to-Talk key injection (`docs/re/dsp-normalization.md` §8).
//!
//! Emulates Soundpad's Auto Keys:
//! - [`PttMode::PressAndHold`]: key-down when a mic-routed playback starts and key-up when
//!   the last mic-routed playback stops.
//! - [`PttMode::ToggleBeforeAndAfter`]: a 20 ms tap on start and another on stop.
//!
//! Platform drivers:
//! - Windows: [`WindowsSendInputPttDriver`] using shared Win32 `SendInput` (`crate::win_input`).
//! - Linux: [`LinuxPttDriver`] using `xdotool` (X11) or `/dev/uinput` evdev injection.
//! - macOS: [`MacOsCgEventPttDriver`] using CoreGraphics `CGEventCreateKeyboardEvent` / `CGEventPost`.
//! - Tests / fallback: [`MockPttDriver`] and [`NoopPttDriver`].

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// Hold duration of one tap in [`PttMode::ToggleBeforeAndAfter`] (20 ms per spec).
pub const PTT_TAP_HOLD_MS: u64 = 20;
/// Settle delay after each tap (20 ms per spec).
pub const PTT_TAP_SETTLE_MS: u64 = 20;

/// How the PTT key is pressed around mic-routed playback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PttMode {
    /// "Press and hold": key-down on mic-routed start, key-up on stop.
    PressAndHold,
    /// "Press before and after": tap the key on start and again on stop.
    ToggleBeforeAndAfter,
}

/// One synthetic key transition emitted by a [`PttDriver`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PttEvent {
    KeyDown(u16),
    KeyUp(u16),
}

/// Sink for synthetic key transitions. Tests use [`MockPttDriver`]; the real runtime uses
/// [`default_ptt_driver`].
pub trait PttDriver: Send {
    fn key_down(&mut self, vk: u16);
    fn key_up(&mut self, vk: u16);
}

/// Inert PTT driver that discards all key transitions.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopPttDriver;

impl PttDriver for NoopPttDriver {
    fn key_down(&mut self, _vk: u16) {}
    fn key_up(&mut self, _vk: u16) {}
}

/// Deterministic in-memory driver for tests. Never touches the OS input queue.
///
/// Clones share the same event log, so a test can keep a handle after boxing the driver
/// into a [`PttController`].
#[derive(Debug, Clone, Default)]
pub struct MockPttDriver {
    events: Arc<Mutex<Vec<PttEvent>>>,
}

impl MockPttDriver {
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of all events recorded so far.
    pub fn events(&self) -> Vec<PttEvent> {
        self.lock().clone()
    }

    /// Drain and return the events recorded so far.
    pub fn take_events(&self) -> Vec<PttEvent> {
        std::mem::take(&mut *self.lock())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<PttEvent>> {
        self.events
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}

impl PttDriver for MockPttDriver {
    fn key_down(&mut self, vk: u16) {
        self.lock().push(PttEvent::KeyDown(vk));
    }

    fn key_up(&mut self, vk: u16) {
        self.lock().push(PttEvent::KeyUp(vk));
    }
}

/// Whether the current compilation target has a native OS PTT driver.
pub const fn is_platform_ptt_supported() -> bool {
    cfg!(any(windows, target_os = "linux", target_os = "macos"))
}

/// Construct the native OS [`PttDriver`] for the current platform.
pub fn default_ptt_driver() -> Box<dyn PttDriver> {
    #[cfg(windows)]
    {
        Box::new(WindowsSendInputPttDriver)
    }
    #[cfg(target_os = "linux")]
    {
        Box::new(LinuxPttDriver::new())
    }
    #[cfg(target_os = "macos")]
    {
        Box::new(MacOsCgEventPttDriver)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Box::new(NoopPttDriver)
    }
}

/// Map a Win32 virtual-key code (from `.spl` / [`crate::hotkeys::HotkeyBinding`]) to an
/// X11 keysym name accepted by `xdotool` / X11.
pub fn vk_to_x11_keysym(vk: u16) -> Option<&'static str> {
    match vk {
        0x08 => Some("BackSpace"),
        0x09 => Some("Tab"),
        0x0D => Some("Return"),
        0x10 => Some("Shift_L"),
        0x11 => Some("Control_L"),
        0x12 => Some("Alt_L"),
        0x13 => Some("Pause"),
        0x14 => Some("Caps_Lock"),
        0x1B => Some("Escape"),
        0x20 => Some("space"),
        0x21 => Some("Page_Up"),
        0x22 => Some("Page_Down"),
        0x23 => Some("End"),
        0x24 => Some("Home"),
        0x25 => Some("Left"),
        0x26 => Some("Up"),
        0x27 => Some("Right"),
        0x28 => Some("Down"),
        0x2C => Some("Print"),
        0x2D => Some("Insert"),
        0x2E => Some("Delete"),
        0x30 => Some("0"),
        0x31 => Some("1"),
        0x32 => Some("2"),
        0x33 => Some("3"),
        0x34 => Some("4"),
        0x35 => Some("5"),
        0x36 => Some("6"),
        0x37 => Some("7"),
        0x38 => Some("8"),
        0x39 => Some("9"),
        0x41 => Some("a"),
        0x42 => Some("b"),
        0x43 => Some("c"),
        0x44 => Some("d"),
        0x45 => Some("e"),
        0x46 => Some("f"),
        0x47 => Some("g"),
        0x48 => Some("h"),
        0x49 => Some("i"),
        0x4A => Some("j"),
        0x4B => Some("k"),
        0x4C => Some("l"),
        0x4D => Some("m"),
        0x4E => Some("n"),
        0x4F => Some("o"),
        0x50 => Some("p"),
        0x51 => Some("q"),
        0x52 => Some("r"),
        0x53 => Some("s"),
        0x54 => Some("t"),
        0x55 => Some("u"),
        0x56 => Some("v"),
        0x57 => Some("w"),
        0x58 => Some("x"),
        0x59 => Some("y"),
        0x5A => Some("z"),
        0x5B => Some("Super_L"),
        0x5C => Some("Super_R"),
        0x60 => Some("KP_0"),
        0x61 => Some("KP_1"),
        0x62 => Some("KP_2"),
        0x63 => Some("KP_3"),
        0x64 => Some("KP_4"),
        0x65 => Some("KP_5"),
        0x66 => Some("KP_6"),
        0x67 => Some("KP_7"),
        0x68 => Some("KP_8"),
        0x69 => Some("KP_9"),
        0x70 => Some("F1"),
        0x71 => Some("F2"),
        0x72 => Some("F3"),
        0x73 => Some("F4"),
        0x74 => Some("F5"),
        0x75 => Some("F6"),
        0x76 => Some("F7"),
        0x77 => Some("F8"),
        0x78 => Some("F9"),
        0x79 => Some("F10"),
        0x7A => Some("F11"),
        0x7B => Some("F12"),
        0x7C => Some("F13"),
        0x7D => Some("F14"),
        0x7E => Some("F15"),
        0x7F => Some("F16"),
        0x80 => Some("F17"),
        0x81 => Some("F18"),
        0x82 => Some("F19"),
        0x83 => Some("F20"),
        0x84 => Some("F21"),
        0x85 => Some("F22"),
        0x86 => Some("F23"),
        0x87 => Some("F24"),
        0x90 => Some("Num_Lock"),
        0x91 => Some("Scroll_Lock"),
        _ => None,
    }
}

/// Map a Win32 virtual-key code to a Linux evdev `KEY_*` code (`linux/input-event-codes.h`).
pub fn vk_to_evdev_code(vk: u16) -> Option<u16> {
    match vk {
        0x08 => Some(14),  // KEY_BACKSPACE
        0x09 => Some(15),  // KEY_TAB
        0x0D => Some(28),  // KEY_ENTER
        0x10 => Some(42),  // KEY_LEFTSHIFT
        0x11 => Some(29),  // KEY_LEFTCTRL
        0x12 => Some(56),  // KEY_LEFTALT
        0x13 => Some(119), // KEY_PAUSE
        0x14 => Some(58),  // KEY_CAPSLOCK
        0x1B => Some(1),   // KEY_ESC
        0x20 => Some(57),  // KEY_SPACE
        0x21 => Some(104), // KEY_PAGEUP
        0x22 => Some(109), // KEY_PAGEDOWN
        0x23 => Some(107), // KEY_END
        0x24 => Some(102), // KEY_HOME
        0x25 => Some(105), // KEY_LEFT
        0x26 => Some(103), // KEY_UP
        0x27 => Some(106), // KEY_RIGHT
        0x28 => Some(108), // KEY_DOWN
        0x2C => Some(99),  // KEY_SYSRQ
        0x2D => Some(110), // KEY_INSERT
        0x2E => Some(111), // KEY_DELETE
        0x30 => Some(11),  // KEY_0
        0x31 => Some(2),   // KEY_1
        0x32 => Some(3),   // KEY_2
        0x33 => Some(4),   // KEY_3
        0x34 => Some(5),   // KEY_4
        0x35 => Some(6),   // KEY_5
        0x36 => Some(7),   // KEY_6
        0x37 => Some(8),   // KEY_7
        0x38 => Some(9),   // KEY_8
        0x39 => Some(10),  // KEY_9
        0x41 => Some(30),  // KEY_A
        0x42 => Some(48),  // KEY_B
        0x43 => Some(46),  // KEY_C
        0x44 => Some(32),  // KEY_D
        0x45 => Some(18),  // KEY_E
        0x46 => Some(33),  // KEY_F
        0x47 => Some(34),  // KEY_G
        0x48 => Some(35),  // KEY_H
        0x49 => Some(23),  // KEY_I
        0x4A => Some(36),  // KEY_J
        0x4B => Some(37),  // KEY_K
        0x4C => Some(38),  // KEY_L
        0x4D => Some(50),  // KEY_M
        0x4E => Some(49),  // KEY_N
        0x4F => Some(24),  // KEY_O
        0x50 => Some(25),  // KEY_P
        0x51 => Some(16),  // KEY_Q
        0x52 => Some(19),  // KEY_R
        0x53 => Some(31),  // KEY_S
        0x54 => Some(20),  // KEY_T
        0x55 => Some(22),  // KEY_U
        0x56 => Some(47),  // KEY_V
        0x57 => Some(17),  // KEY_W
        0x58 => Some(45),  // KEY_X
        0x59 => Some(21),  // KEY_Y
        0x5A => Some(44),  // KEY_Z
        0x5B => Some(125), // KEY_LEFTMETA
        0x5C => Some(126), // KEY_RIGHTMETA
        0x60 => Some(82),  // KEY_KP0
        0x61 => Some(79),  // KEY_KP1
        0x62 => Some(80),  // KEY_KP2
        0x63 => Some(81),  // KEY_KP3
        0x64 => Some(75),  // KEY_KP4
        0x65 => Some(76),  // KEY_KP5
        0x66 => Some(77),  // KEY_KP6
        0x67 => Some(71),  // KEY_KP7
        0x68 => Some(72),  // KEY_KP8
        0x69 => Some(73),  // KEY_KP9
        0x70 => Some(59),  // KEY_F1
        0x71 => Some(60),  // KEY_F2
        0x72 => Some(61),  // KEY_F3
        0x73 => Some(62),  // KEY_F4
        0x74 => Some(63),  // KEY_F5
        0x75 => Some(64),  // KEY_F6
        0x76 => Some(65),  // KEY_F7
        0x77 => Some(66),  // KEY_F8
        0x78 => Some(67),  // KEY_F9
        0x79 => Some(68),  // KEY_F10
        0x7A => Some(87),  // KEY_F11
        0x7B => Some(88),  // KEY_F12
        0x7C => Some(183), // KEY_F13
        0x7D => Some(184), // KEY_F14
        0x7E => Some(185), // KEY_F15
        0x7F => Some(186), // KEY_F16
        0x80 => Some(187), // KEY_F17
        0x81 => Some(188), // KEY_F18
        0x82 => Some(189), // KEY_F19
        0x83 => Some(190), // KEY_F20
        0x84 => Some(191), // KEY_F21
        0x85 => Some(192), // KEY_F22
        0x86 => Some(193), // KEY_F23
        0x87 => Some(194), // KEY_F24
        0x90 => Some(69),  // KEY_NUMLOCK
        0x91 => Some(70),  // KEY_SCROLLLOCK
        _ => None,
    }
}

/// Map a Win32 virtual-key code to a macOS Carbon/CoreGraphics virtual keycode (`CGKeyCode`).
pub fn vk_to_macos_keycode(vk: u16) -> Option<u16> {
    match vk {
        0x08 => Some(0x33), // kVK_Delete (Backspace)
        0x09 => Some(0x30), // kVK_Tab
        0x0D => Some(0x24), // kVK_Return
        0x10 => Some(0x38), // kVK_Shift
        0x11 => Some(0x3B), // kVK_Control
        0x12 => Some(0x3A), // kVK_Option
        0x14 => Some(0x39), // kVK_CapsLock
        0x1B => Some(0x35), // kVK_Escape
        0x20 => Some(0x31), // kVK_Space
        0x21 => Some(0x74), // kVK_PageUp
        0x22 => Some(0x79), // kVK_PageDown
        0x23 => Some(0x77), // kVK_End
        0x24 => Some(0x73), // kVK_Home
        0x25 => Some(0x7B), // kVK_LeftArrow
        0x26 => Some(0x7E), // kVK_UpArrow
        0x27 => Some(0x7C), // kVK_RightArrow
        0x28 => Some(0x7D), // kVK_DownArrow
        0x2E => Some(0x75), // kVK_ForwardDelete
        0x30 => Some(0x1D), // kVK_ANSI_0
        0x31 => Some(0x12), // kVK_ANSI_1
        0x32 => Some(0x13), // kVK_ANSI_2
        0x33 => Some(0x14), // kVK_ANSI_3
        0x34 => Some(0x15), // kVK_ANSI_4
        0x35 => Some(0x17), // kVK_ANSI_5
        0x36 => Some(0x16), // kVK_ANSI_6
        0x37 => Some(0x1A), // kVK_ANSI_7
        0x38 => Some(0x1C), // kVK_ANSI_8
        0x39 => Some(0x19), // kVK_ANSI_9
        0x41 => Some(0x00), // kVK_ANSI_A
        0x42 => Some(0x0B), // kVK_ANSI_B
        0x43 => Some(0x08), // kVK_ANSI_C
        0x44 => Some(0x02), // kVK_ANSI_D
        0x45 => Some(0x0E), // kVK_ANSI_E
        0x46 => Some(0x03), // kVK_ANSI_F
        0x47 => Some(0x05), // kVK_ANSI_G
        0x48 => Some(0x04), // kVK_ANSI_H
        0x49 => Some(0x22), // kVK_ANSI_I
        0x4A => Some(0x26), // kVK_ANSI_J
        0x4B => Some(0x28), // kVK_ANSI_K
        0x4C => Some(0x25), // kVK_ANSI_L
        0x4D => Some(0x2E), // kVK_ANSI_M
        0x4E => Some(0x2D), // kVK_ANSI_N
        0x4F => Some(0x1F), // kVK_ANSI_O
        0x50 => Some(0x23), // kVK_ANSI_P
        0x51 => Some(0x0C), // kVK_ANSI_Q
        0x52 => Some(0x0F), // kVK_ANSI_R
        0x53 => Some(0x01), // kVK_ANSI_S
        0x54 => Some(0x11), // kVK_ANSI_T
        0x55 => Some(0x20), // kVK_ANSI_U
        0x56 => Some(0x09), // kVK_ANSI_V
        0x57 => Some(0x0D), // kVK_ANSI_W
        0x58 => Some(0x07), // kVK_ANSI_X
        0x59 => Some(0x10), // kVK_ANSI_Y
        0x5A => Some(0x06), // kVK_ANSI_Z
        0x5B => Some(0x37), // kVK_Command
        0x5C => Some(0x36), // kVK_RightCommand
        0x60 => Some(0x52), // kVK_ANSI_Keypad0
        0x61 => Some(0x53), // kVK_ANSI_Keypad1
        0x62 => Some(0x54), // kVK_ANSI_Keypad2
        0x63 => Some(0x55), // kVK_ANSI_Keypad3
        0x64 => Some(0x56), // kVK_ANSI_Keypad4
        0x65 => Some(0x57), // kVK_ANSI_Keypad5
        0x66 => Some(0x58), // kVK_ANSI_Keypad6
        0x67 => Some(0x59), // kVK_ANSI_Keypad7
        0x68 => Some(0x5B), // kVK_ANSI_Keypad8
        0x69 => Some(0x5C), // kVK_ANSI_Keypad9
        0x70 => Some(0x7A), // kVK_F1
        0x71 => Some(0x78), // kVK_F2
        0x72 => Some(0x63), // kVK_F3
        0x73 => Some(0x76), // kVK_F4
        0x74 => Some(0x60), // kVK_F5
        0x75 => Some(0x61), // kVK_F6
        0x76 => Some(0x62), // kVK_F7
        0x77 => Some(0x64), // kVK_F8
        0x78 => Some(0x65), // kVK_F9
        0x79 => Some(0x6D), // kVK_F10
        0x7A => Some(0x67), // kVK_F11
        0x7B => Some(0x6F), // kVK_F12
        0x7C => Some(0x69), // kVK_F13
        0x7D => Some(0x6B), // kVK_F14
        0x7E => Some(0x71), // kVK_F15
        0x7F => Some(0x6A), // kVK_F16
        0x80 => Some(0x40), // kVK_F17
        0x81 => Some(0x4F), // kVK_F18
        0x82 => Some(0x50), // kVK_F19
        0x83 => Some(0x5A), // kVK_F20
        _ => None,
    }
}

/// Sends synthetic keyboard input through Win32 `SendInput`.
#[cfg(windows)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsSendInputPttDriver;

#[cfg(windows)]
impl PttDriver for WindowsSendInputPttDriver {
    fn key_down(&mut self, vk: u16) {
        send_key(vk, false);
    }

    fn key_up(&mut self, vk: u16) {
        send_key(vk, true);
    }
}

#[cfg(windows)]
fn send_key(vk: u16, key_up: bool) {
    if let Err(err) = crate::win_input::send_vk(vk, key_up) {
        tracing::warn!(vk, key_up, error = %err, "SendInput failed for PTT key");
    }
}

/// Sends synthetic PTT key transitions on Linux via `xdotool` (X11) or `ydotool` (uinput/Wayland).
#[cfg(target_os = "linux")]
#[derive(Debug, Default, Clone)]
pub struct LinuxPttDriver;

#[cfg(target_os = "linux")]
impl LinuxPttDriver {
    pub fn new() -> Self {
        Self
    }

    fn emit(&self, vk: u16, pressed: bool) {
        if let Some(evdev_code) = vk_to_evdev_code(vk) {
            let state = if pressed { 1 } else { 0 };
            if let Ok(status) = std::process::Command::new("ydotool")
                .args(["key", &format!("{evdev_code}:{state}")])
                .status()
                && status.success()
            {
                return;
            }
        }
        let Some(keysym) = vk_to_x11_keysym(vk) else {
            tracing::warn!(vk, pressed, "unmapped virtual key for Linux PTT");
            return;
        };
        let subcommand = if pressed { "keydown" } else { "keyup" };
        match std::process::Command::new("xdotool")
            .args([subcommand, keysym])
            .status()
        {
            Ok(status) if status.success() => {}
            Ok(status) => {
                tracing::warn!(
                    vk,
                    keysym,
                    subcommand,
                    status = %status,
                    "xdotool failed for Linux PTT key"
                );
            }
            Err(err) => {
                tracing::warn!(
                    vk,
                    keysym,
                    subcommand,
                    error = %err,
                    "failed to invoke xdotool/ydotool for Linux PTT key"
                );
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl PttDriver for LinuxPttDriver {
    fn key_down(&mut self, vk: u16) {
        self.emit(vk, true);
    }

    fn key_up(&mut self, vk: u16) {
        self.emit(vk, false);
    }
}

/// Sends synthetic PTT key transitions on macOS via CoreGraphics `CGEventPost`.
#[cfg(target_os = "macos")]
#[derive(Debug, Default, Clone, Copy)]
pub struct MacOsCgEventPttDriver;

#[cfg(target_os = "macos")]
mod macos_cg {
    use std::ffi::c_void;

    pub const K_CG_HID_EVENT_TAP: u32 = 0;

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreateKeyboardEvent(
            source: *const c_void,
            virtual_key: u16,
            key_down: bool,
        ) -> *mut c_void;
        fn CGEventPost(tap: u32, event: *mut c_void);
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    pub fn send_key(keycode: u16, key_down: bool) -> bool {
        // SAFETY: CoreGraphics returns a newly retained CGEventRef (or null on failure);
        // we post and release it when non-null.
        unsafe {
            let event = CGEventCreateKeyboardEvent(std::ptr::null(), keycode, key_down);
            if event.is_null() {
                return false;
            }
            CGEventPost(K_CG_HID_EVENT_TAP, event);
            CFRelease(event.cast());
            true
        }
    }
}

#[cfg(target_os = "macos")]
impl PttDriver for MacOsCgEventPttDriver {
    fn key_down(&mut self, vk: u16) {
        let Some(keycode) = vk_to_macos_keycode(vk) else {
            tracing::warn!(vk, "unmapped virtual key for macOS PTT");
            return;
        };
        if !macos_cg::send_key(keycode, true) {
            tracing::warn!(vk, keycode, "CGEventCreateKeyboardEvent failed for PTT key_down");
        }
    }

    fn key_up(&mut self, vk: u16) {
        let Some(keycode) = vk_to_macos_keycode(vk) else {
            tracing::warn!(vk, "unmapped virtual key for macOS PTT");
            return;
        };
        if !macos_cg::send_key(keycode, false) {
            tracing::warn!(vk, keycode, "CGEventCreateKeyboardEvent failed for PTT key_up");
        }
    }
}

/// Tracks whether mic-routed playback is active and drives a [`PttDriver`] accordingly.
///
/// The controller is serialized by `&mut self` and always releases a held key on stop,
/// reconfiguration, or drop so a PTT key can never remain stuck down.
pub struct PttController {
    driver: Box<dyn PttDriver>,
    key: Option<u16>,
    mode: PttMode,
    mic_active: bool,
    held_key: Option<u16>,
}

impl PttController {
    pub fn new(driver: Box<dyn PttDriver>) -> Self {
        Self {
            driver,
            key: None,
            mode: PttMode::PressAndHold,
            mic_active: false,
            held_key: None,
        }
    }

    pub fn with_key(driver: Box<dyn PttDriver>, key: u16, mode: PttMode) -> Self {
        let mut controller = Self::new(driver);
        controller.configure(Some(key), mode);
        controller
    }

    /// Set the PTT key and mode, releasing any currently held key first.
    pub fn configure(&mut self, key: Option<u16>, mode: PttMode) {
        self.release_held();
        self.key = key;
        self.mode = mode;
        self.mic_active = false;
    }

    /// Swap the driver (e.g. mock -> `SendInput` at startup), preserving key and mode.
    pub fn set_driver(&mut self, driver: Box<dyn PttDriver>) {
        self.release_held();
        self.driver = driver;
        if self.mic_active
            && self.mode == PttMode::PressAndHold
            && let Some(key) = self.key
        {
            self.press(key);
        }
    }

    pub fn key(&self) -> Option<u16> {
        self.key
    }

    pub fn mode(&self) -> PttMode {
        self.mode
    }

    pub fn is_mic_active(&self) -> bool {
        self.mic_active
    }

    /// Whether the key is currently held down on the driver.
    pub fn is_held(&self) -> bool {
        self.held_key.is_some()
    }

    /// Notify the controller whether any mic-routed playback is active. Repeated calls with
    /// the same value are no-ops, so overlapping/queued mic sounds keep the key held once.
    pub fn set_mic_active(&mut self, active: bool) {
        if active == self.mic_active {
            return;
        }
        self.mic_active = active;
        let Some(key) = self.key else {
            return;
        };
        match self.mode {
            PttMode::PressAndHold => {
                if active {
                    self.press(key);
                } else {
                    self.release_held();
                }
            }
            PttMode::ToggleBeforeAndAfter => self.tap(key),
        }
    }

    fn press(&mut self, key: u16) {
        if self.held_key == Some(key) {
            return;
        }
        self.release_held();
        self.driver.key_down(key);
        self.held_key = Some(key);
    }

    fn release_held(&mut self) {
        if let Some(key) = self.held_key.take() {
            self.driver.key_up(key);
        }
    }

    fn tap(&mut self, key: u16) {
        self.press(key);
        thread::sleep(Duration::from_millis(PTT_TAP_HOLD_MS));
        self.release_held();
        thread::sleep(Duration::from_millis(PTT_TAP_SETTLE_MS));
    }
}

impl Drop for PttController {
    fn drop(&mut self) {
        self.release_held();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    const VK_PTT: u16 = 0x76; // F7

    fn mock_controller(key: u16, mode: PttMode) -> (PttController, MockPttDriver) {
        let driver = MockPttDriver::new();
        let handle = driver.clone();
        (PttController::with_key(Box::new(driver), key, mode), handle)
    }

    #[test]
    fn press_and_hold_down_once_and_up_on_release() {
        let (mut ptt, log) = mock_controller(VK_PTT, PttMode::PressAndHold);
        assert_eq!(ptt.mode(), PttMode::PressAndHold);
        assert_eq!(ptt.key(), Some(VK_PTT));

        ptt.set_mic_active(true);
        assert!(ptt.is_held());
        assert_eq!(log.events(), vec![PttEvent::KeyDown(VK_PTT)]);

        // A second mic-routed start does not re-press the already held key.
        ptt.set_mic_active(true);
        assert_eq!(log.events(), vec![PttEvent::KeyDown(VK_PTT)]);

        ptt.set_mic_active(false);
        assert!(!ptt.is_held());
        assert_eq!(
            log.events(),
            vec![PttEvent::KeyDown(VK_PTT), PttEvent::KeyUp(VK_PTT)]
        );

        // Releasing again is a no-op.
        ptt.set_mic_active(false);
        assert_eq!(log.events().len(), 2);
    }

    #[test]
    fn toggle_before_and_after_taps_on_start_and_stop() {
        let (mut ptt, log) = mock_controller(VK_PTT, PttMode::ToggleBeforeAndAfter);
        assert_eq!(PTT_TAP_HOLD_MS, 20);
        assert_eq!(PTT_TAP_SETTLE_MS, 20);

        let started = Instant::now();
        ptt.set_mic_active(true);
        let start_tap = started.elapsed();
        assert_eq!(
            log.events(),
            vec![PttEvent::KeyDown(VK_PTT), PttEvent::KeyUp(VK_PTT)]
        );
        assert!(!ptt.is_held());
        assert!(start_tap >= Duration::from_millis(PTT_TAP_HOLD_MS + PTT_TAP_SETTLE_MS));

        // Duplicate start does not emit another tap.
        ptt.set_mic_active(true);
        assert_eq!(log.events().len(), 2);

        let stopped = Instant::now();
        ptt.set_mic_active(false);
        let stop_tap = stopped.elapsed();
        assert_eq!(
            log.events(),
            vec![
                PttEvent::KeyDown(VK_PTT),
                PttEvent::KeyUp(VK_PTT),
                PttEvent::KeyDown(VK_PTT),
                PttEvent::KeyUp(VK_PTT),
            ]
        );
        assert!(!ptt.is_held());
        assert!(stop_tap >= Duration::from_millis(PTT_TAP_HOLD_MS + PTT_TAP_SETTLE_MS));
    }

    #[test]
    fn drop_releases_a_held_key() {
        let (mut ptt, log) = mock_controller(VK_PTT, PttMode::PressAndHold);
        ptt.set_mic_active(true);
        assert!(ptt.is_held());
        drop(ptt);
        assert_eq!(
            log.events(),
            vec![PttEvent::KeyDown(VK_PTT), PttEvent::KeyUp(VK_PTT)]
        );

        // Dropping when nothing is held emits nothing extra.
        let (ptt, log) = mock_controller(VK_PTT, PttMode::PressAndHold);
        drop(ptt);
        assert!(log.events().is_empty());
    }

    #[test]
    fn configure_releases_held_key_and_no_key_is_inert() {
        let (mut ptt, log) = mock_controller(VK_PTT, PttMode::PressAndHold);
        ptt.set_mic_active(true);
        ptt.configure(Some(0x77), PttMode::PressAndHold);
        assert_eq!(
            log.events(),
            vec![PttEvent::KeyDown(VK_PTT), PttEvent::KeyUp(VK_PTT)]
        );
        assert!(!ptt.is_held());
        // mic_active was reset by configure, so release is a no-op; a fresh start uses the new key.
        ptt.set_mic_active(false);
        ptt.set_mic_active(true);
        assert_eq!(
            log.events(),
            vec![
                PttEvent::KeyDown(VK_PTT),
                PttEvent::KeyUp(VK_PTT),
                PttEvent::KeyDown(0x77),
            ]
        );

        let inert = MockPttDriver::new();
        let handle = inert.clone();
        let mut ptt = PttController::new(Box::new(inert));
        ptt.set_mic_active(true);
        ptt.set_mic_active(false);
        assert!(handle.events().is_empty());
        assert!(!ptt.is_held());
    }

    #[test]
    fn set_driver_releases_old_driver_and_preserves_hold_state() {
        let (mut ptt, old_log) = mock_controller(VK_PTT, PttMode::PressAndHold);
        ptt.set_mic_active(true);
        let new_driver = MockPttDriver::new();
        let new_log = new_driver.clone();
        ptt.set_driver(Box::new(new_driver));
        assert_eq!(
            old_log.events(),
            vec![PttEvent::KeyDown(VK_PTT), PttEvent::KeyUp(VK_PTT)]
        );
        assert_eq!(new_log.events(), vec![PttEvent::KeyDown(VK_PTT)]);
        ptt.set_mic_active(false);
        assert_eq!(
            new_log.events(),
            vec![PttEvent::KeyDown(VK_PTT), PttEvent::KeyUp(VK_PTT)]
        );
    }

    #[test]
    fn cross_platform_vk_mappings_cover_common_ptt_keys() {
        // Function keys F1..F24
        assert_eq!(vk_to_x11_keysym(0x70), Some("F1"));
        assert_eq!(vk_to_x11_keysym(0x7C), Some("F13"));
        assert_eq!(vk_to_x11_keysym(0x87), Some("F24"));
        assert_eq!(vk_to_evdev_code(0x70), Some(59));
        assert_eq!(vk_to_evdev_code(0x7C), Some(183));
        assert_eq!(vk_to_macos_keycode(0x70), Some(0x7A));
        assert_eq!(vk_to_macos_keycode(0x7C), Some(0x69));

        // Common PTT keys: V, Space, CapsLock, NumPad0
        assert_eq!(vk_to_x11_keysym(0x56), Some("v"));
        assert_eq!(vk_to_evdev_code(0x56), Some(47));
        assert_eq!(vk_to_macos_keycode(0x56), Some(0x09));

        assert_eq!(vk_to_x11_keysym(0x20), Some("space"));
        assert_eq!(vk_to_evdev_code(0x20), Some(57));
        assert_eq!(vk_to_macos_keycode(0x20), Some(0x31));

        assert_eq!(vk_to_x11_keysym(0x14), Some("Caps_Lock"));
        assert_eq!(vk_to_evdev_code(0x14), Some(58));
        assert_eq!(vk_to_macos_keycode(0x14), Some(0x39));

        assert_eq!(vk_to_x11_keysym(0x60), Some("KP_0"));
        assert_eq!(vk_to_evdev_code(0x60), Some(82));
        assert_eq!(vk_to_macos_keycode(0x60), Some(0x52));

        // Unknown VK returns None cleanly.
        assert_eq!(vk_to_x11_keysym(0xFFFF), None);
        assert_eq!(vk_to_evdev_code(0xFFFF), None);
        assert_eq!(vk_to_macos_keycode(0xFFFF), None);
    }

    #[test]
    fn noop_and_default_driver_construct_cleanly() {
        let mut noop = PttController::with_key(Box::new(NoopPttDriver), VK_PTT, PttMode::PressAndHold);
        noop.set_mic_active(true);
        assert!(noop.is_held());
        noop.set_mic_active(false);
        assert!(!noop.is_held());

        assert!(is_platform_ptt_supported());
        // Constructing the platform driver without pressing keys does not touch the OS input queue.
        let _platform_driver = default_ptt_driver();
    }
}
