//! Automatic Push-to-Talk key injection (`docs/re/dsp-normalization.md` §8).
//!
//! Emulates Soundpad's Auto Keys:
//! - [`PttMode::PressAndHold`]: key-down when a mic-routed playback starts and key-up when
//!   the last mic-routed playback stops.
//! - [`PttMode::ToggleBeforeAndAfter`]: a 20 ms tap on start and another on stop.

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
/// `WindowsSendInputPttDriver` on Windows.
pub trait PttDriver: Send {
    fn key_down(&mut self, vk: u16);
    fn key_up(&mut self, vk: u16);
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
mod win32 {
    use std::io;

    pub const INPUT_KEYBOARD: u32 = 0x0001;
    pub const KEYEVENTF_KEYUP: u32 = 0x0002;

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    struct MouseInput {
        dx: i32,
        dy: i32,
        mouse_data: u32,
        dw_flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct KeybdInput {
        w_vk: u16,
        w_scan: u16,
        dw_flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    #[repr(C)]
    #[allow(dead_code)]
    union InputUnion {
        mi: MouseInput,
        ki: KeybdInput,
    }

    #[repr(C)]
    struct Input {
        r#type: u32,
        u: InputUnion,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SendInput(c_inputs: u32, p_inputs: *const Input, cb_size: i32) -> u32;
    }

    pub fn send_key(vk: u16, key_up: bool) -> io::Result<()> {
        let input = Input {
            r#type: INPUT_KEYBOARD,
            u: InputUnion {
                ki: KeybdInput {
                    w_vk: vk,
                    w_scan: 0,
                    dw_flags: if key_up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dw_extra_info: 0,
                },
            },
        };
        // SAFETY: `input` is a valid INPUT_KEYBOARD struct for the duration of the call.
        let sent = unsafe { SendInput(1, &input, std::mem::size_of::<Input>() as i32) };
        if sent == 1 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

#[cfg(windows)]
fn send_key(vk: u16, key_up: bool) {
    if let Err(err) = win32::send_key(vk, key_up) {
        tracing::warn!(vk, key_up, error = %err, "SendInput failed for PTT key");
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
}
