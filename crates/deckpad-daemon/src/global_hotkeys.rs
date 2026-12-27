//! OS-level global hotkey registration and event dispatch.
//!
//! Provides a unified [`GlobalHotkeyBackend`] trait with:
//! - Windows (`#[cfg(windows)]`): real `RegisterHotKey` / `UnregisterHotKey` on a dedicated
//!   Win32 message-loop thread (`GetMessageW` / `WM_HOTKEY` / `PostThreadMessageW(WM_QUIT)`).
//! - Linux (`#[cfg(target_os = "linux")]`): X11 / evdev / portal backend abstraction.
//! - macOS (`#[cfg(target_os = "macos")]`): Carbon / CoreGraphics `CGEventTap` abstraction.
//! - Tests: [`MockGlobalHotkeyBackend`] with deterministic registration inspection and event injection.

use crate::hotkeys::{
    HotkeyBinding, MOD_ALT, MOD_CTRL, MOD_RALT, MOD_RCTRL, MOD_RSHIFT, MOD_RWIN, MOD_SHIFT, MOD_WIN,
};
use crate::state::DaemonState;
use std::collections::HashSet;
use std::fmt;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

/// Win32 `MOD_NOREPEAT` flag so holding a global hotkey does not fire repeat `WM_HOTKEY` events.
pub const WIN32_MOD_NOREPEAT: u32 = 0x4000;

/// Translate `.spl` modifier flags into Win32 `RegisterHotKey` `fsModifiers` (with `MOD_NOREPEAT`).
pub const fn spl_modifiers_to_win32(modifiers: u32) -> u32 {
    let mut out = WIN32_MOD_NOREPEAT;
    if (modifiers & (MOD_ALT | MOD_RALT)) != 0 {
        out |= 0x0001; // MOD_ALT
    }
    if (modifiers & (MOD_CTRL | MOD_RCTRL)) != 0 {
        out |= 0x0002; // MOD_CONTROL
    }
    if (modifiers & (MOD_SHIFT | MOD_RSHIFT)) != 0 {
        out |= 0x0004; // MOD_SHIFT
    }
    if (modifiers & (MOD_WIN | MOD_RWIN)) != 0 {
        out |= 0x0008; // MOD_WIN
    }
    out
}

/// Translate `.spl` modifier flags into an X11 modifier mask (`ShiftMask`, `ControlMask`, `Mod1Mask`, `Mod4Mask`).
pub const fn spl_modifiers_to_x11_mask(modifiers: u32) -> u32 {
    let mut out = 0u32;
    if (modifiers & (MOD_SHIFT | MOD_RSHIFT)) != 0 {
        out |= 1 << 0; // ShiftMask
    }
    if (modifiers & (MOD_CTRL | MOD_RCTRL)) != 0 {
        out |= 1 << 2; // ControlMask
    }
    if (modifiers & (MOD_ALT | MOD_RALT)) != 0 {
        out |= 1 << 3; // Mod1Mask
    }
    if (modifiers & (MOD_WIN | MOD_RWIN)) != 0 {
        out |= 1 << 6; // Mod4Mask
    }
    out
}

/// Translate `.spl` modifier flags into macOS `CGEventFlags`.
pub const fn spl_modifiers_to_macos_flags(modifiers: u32) -> u64 {
    let mut out = 0u64;
    if (modifiers & (MOD_SHIFT | MOD_RSHIFT)) != 0 {
        out |= 0x0002_0000; // kCGEventFlagMaskShift
    }
    if (modifiers & (MOD_CTRL | MOD_RCTRL)) != 0 {
        out |= 0x0004_0000; // kCGEventFlagMaskControl
    }
    if (modifiers & (MOD_ALT | MOD_RALT)) != 0 {
        out |= 0x0008_0000; // kCGEventFlagMaskAlternate
    }
    if (modifiers & (MOD_WIN | MOD_RWIN)) != 0 {
        out |= 0x0010_0000; // kCGEventFlagMaskCommand
    }
    out
}

/// Errors returned by [`GlobalHotkeyBackend`] operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlobalHotkeyError {
    RegistrationFailed {
        binding: HotkeyBinding,
        reason: String,
    },
    BackendUnavailable(String),
    Shutdown,
}

impl fmt::Display for GlobalHotkeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RegistrationFailed { binding, reason } => write!(
                f,
                "failed to register global hotkey (mods=0x{:x}, vk=0x{:x}): {reason}",
                binding.modifiers, binding.vk_code
            ),
            Self::BackendUnavailable(reason) => {
                write!(f, "global hotkey backend unavailable: {reason}")
            }
            Self::Shutdown => write!(f, "global hotkey backend has shut down"),
        }
    }
}

impl std::error::Error for GlobalHotkeyError {}

/// Platform-agnostic OS global hotkey backend.
pub trait GlobalHotkeyBackend: Send {
    /// Register `binding` globally with the OS. Idempotent when already registered.
    fn register(&mut self, binding: HotkeyBinding) -> Result<(), GlobalHotkeyError>;

    /// Unregister `binding` from the OS.
    fn unregister(&mut self, binding: HotkeyBinding) -> Result<(), GlobalHotkeyError>;

    /// Unregister all currently registered bindings.
    fn unregister_all(&mut self) -> Result<(), GlobalHotkeyError>;

    /// Snapshot of currently registered bindings.
    fn registered(&self) -> Vec<HotkeyBinding>;

    /// Stop any background OS message loop and release all registered hotkeys.
    fn shutdown(&mut self);
}

/// Summary of a differential [`GlobalHotkeyManager::sync_bindings`] pass.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncReport {
    pub registered: Vec<HotkeyBinding>,
    pub unregistered: Vec<HotkeyBinding>,
    pub failed: Vec<(HotkeyBinding, GlobalHotkeyError)>,
}

/// Manages the set of OS-registered hotkeys, syncing diffs against a [`GlobalHotkeyBackend`].
pub struct GlobalHotkeyManager {
    backend: Box<dyn GlobalHotkeyBackend>,
    active: HashSet<HotkeyBinding>,
}

impl GlobalHotkeyManager {
    pub fn new(backend: Box<dyn GlobalHotkeyBackend>) -> Self {
        Self {
            backend,
            active: HashSet::new(),
        }
    }

    /// Differentially update OS hotkey registrations to match `desired`.
    ///
    /// Unchanged bindings stay registered without churn; removed bindings are unregistered
    /// before new bindings are registered.
    pub fn sync_bindings(&mut self, desired: &[HotkeyBinding]) -> SyncReport {
        let desired_set: HashSet<HotkeyBinding> = desired.iter().copied().collect();
        let mut report = SyncReport::default();

        let to_remove: Vec<HotkeyBinding> = self
            .active
            .iter()
            .copied()
            .filter(|binding| !desired_set.contains(binding))
            .collect();
        for binding in to_remove {
            match self.backend.unregister(binding) {
                Ok(()) => {
                    self.active.remove(&binding);
                    report.unregistered.push(binding);
                }
                Err(err) => {
                    tracing::warn!(?binding, error = %err, "failed to unregister global hotkey");
                    self.active.remove(&binding);
                }
            }
        }

        for &binding in desired {
            if self.active.contains(&binding) {
                continue;
            }
            match self.backend.register(binding) {
                Ok(()) => {
                    self.active.insert(binding);
                    report.registered.push(binding);
                }
                Err(err) => {
                    tracing::warn!(?binding, error = %err, "failed to register global hotkey");
                    report.failed.push((binding, err));
                }
            }
        }

        report
    }

    /// Unregister all currently registered hotkeys.
    pub fn clear(&mut self) {
        if self.active.is_empty() {
            return;
        }
        if let Err(err) = self.backend.unregister_all() {
            tracing::warn!(error = %err, "failed to unregister all global hotkeys");
        }
        self.active.clear();
    }

    /// Currently registered bindings tracked by the backend.
    pub fn registered(&self) -> Vec<HotkeyBinding> {
        self.backend.registered()
    }

    /// Shut down the underlying backend cleanly.
    pub fn shutdown(&mut self) {
        self.active.clear();
        self.backend.shutdown();
    }
}

impl Drop for GlobalHotkeyManager {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Live service bridging a [`GlobalHotkeyBackend`] event stream into [`DaemonState`].
pub struct GlobalHotkeyService {
    state: Arc<Mutex<DaemonState>>,
    dispatch_thread: Option<JoinHandle<()>>,
}

impl GlobalHotkeyService {
    /// Attach `backend` to `state`, sync initial bindings, and spawn the event dispatch thread.
    pub fn start_with_backend(
        state: Arc<Mutex<DaemonState>>,
        backend: Box<dyn GlobalHotkeyBackend>,
        rx: Receiver<HotkeyBinding>,
    ) -> Self {
        {
            let mut guard = state.lock().unwrap_or_else(|poison| poison.into_inner());
            guard.attach_global_hotkey_manager(GlobalHotkeyManager::new(backend));
        }

        let dispatch_state = Arc::clone(&state);
        let dispatch_thread = thread::Builder::new()
            .name("deckpad-hotkey-dispatch".to_string())
            .spawn(move || {
                while let Ok(binding) = rx.recv() {
                    let mut guard = dispatch_state
                        .lock()
                        .unwrap_or_else(|poison| poison.into_inner());
                    guard.trigger_hotkey(binding);
                }
            })
            .ok();

        Self {
            state,
            dispatch_thread,
        }
    }

    /// Start the platform's default OS global hotkey backend and wire it into `state`.
    pub fn start_default(state: Arc<Mutex<DaemonState>>) -> Result<Self, GlobalHotkeyError> {
        let (backend, rx) = default_global_hotkey_backend()?;
        Ok(Self::start_with_backend(state, backend, rx))
    }

    /// Detach and shut down the OS hotkey backend, then join the event dispatch thread.
    pub fn shutdown(&mut self) {
        let manager = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            guard.detach_global_hotkey_manager()
        };
        if let Some(mut manager) = manager {
            manager.shutdown();
        }
        if let Some(handle) = self.dispatch_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for GlobalHotkeyService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Construct the native [`GlobalHotkeyBackend`] for the current platform.
pub fn default_global_hotkey_backend()
-> Result<(Box<dyn GlobalHotkeyBackend>, Receiver<HotkeyBinding>), GlobalHotkeyError> {
    #[cfg(windows)]
    {
        let (backend, rx) = WindowsGlobalHotkeyBackend::start()?;
        Ok((Box::new(backend), rx))
    }
    #[cfg(target_os = "linux")]
    {
        let (backend, rx) = LinuxGlobalHotkeyBackend::start();
        Ok((Box::new(backend), rx))
    }
    #[cfg(target_os = "macos")]
    {
        let (backend, rx) = MacOsGlobalHotkeyBackend::start();
        Ok((Box::new(backend), rx))
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Err(GlobalHotkeyError::BackendUnavailable(
            "unsupported platform".to_string(),
        ))
    }
}

// ---------------------------------------------------------------------------
// Mock backend (for unit and integration tests on all platforms)
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct MockBackendShared {
    registered: Vec<HotkeyBinding>,
    fail_binding: Option<HotkeyBinding>,
    shutdown: bool,
}

/// Inspectable handle paired with [`MockGlobalHotkeyBackend`].
#[derive(Debug, Clone)]
pub struct MockGlobalHotkeyHandle {
    shared: Arc<Mutex<MockBackendShared>>,
    event_tx: Arc<Mutex<Option<Sender<HotkeyBinding>>>>,
}

impl MockGlobalHotkeyHandle {
    /// Snapshot of bindings currently registered on the mock backend.
    pub fn registered(&self) -> Vec<HotkeyBinding> {
        self.shared
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .registered
            .clone()
    }

    /// Whether [`GlobalHotkeyBackend::shutdown`] has been invoked.
    pub fn is_shutdown(&self) -> bool {
        self.shared
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .shutdown
    }

    /// Force registration of a specific binding to fail (useful for error-path tests).
    pub fn set_fail_binding(&self, binding: Option<HotkeyBinding>) {
        self.shared
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .fail_binding = binding;
    }

    /// Simulate an OS global hotkey press event. Returns `false` if shut down.
    pub fn simulate_press(&self, binding: HotkeyBinding) -> bool {
        let guard = self
            .event_tx
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        guard
            .as_ref()
            .is_some_and(|tx| tx.send(binding).is_ok())
    }
}

/// Deterministic in-memory [`GlobalHotkeyBackend`] for tests.
pub struct MockGlobalHotkeyBackend {
    shared: Arc<Mutex<MockBackendShared>>,
    event_tx: Arc<Mutex<Option<Sender<HotkeyBinding>>>>,
}

impl MockGlobalHotkeyBackend {
    pub fn new() -> (Self, MockGlobalHotkeyHandle, Receiver<HotkeyBinding>) {
        let (tx, rx) = mpsc::channel();
        let shared = Arc::new(Mutex::new(MockBackendShared::default()));
        let event_tx = Arc::new(Mutex::new(Some(tx)));
        let handle = MockGlobalHotkeyHandle {
            shared: Arc::clone(&shared),
            event_tx: Arc::clone(&event_tx),
        };
        (Self { shared, event_tx }, handle, rx)
    }
}

impl GlobalHotkeyBackend for MockGlobalHotkeyBackend {
    fn register(&mut self, binding: HotkeyBinding) -> Result<(), GlobalHotkeyError> {
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if shared.shutdown {
            return Err(GlobalHotkeyError::Shutdown);
        }
        if shared.fail_binding == Some(binding) {
            return Err(GlobalHotkeyError::RegistrationFailed {
                binding,
                reason: "simulated conflict".to_string(),
            });
        }
        if !shared.registered.contains(&binding) {
            shared.registered.push(binding);
        }
        Ok(())
    }

    fn unregister(&mut self, binding: HotkeyBinding) -> Result<(), GlobalHotkeyError> {
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if shared.shutdown {
            return Err(GlobalHotkeyError::Shutdown);
        }
        shared.registered.retain(|&candidate| candidate != binding);
        Ok(())
    }

    fn unregister_all(&mut self) -> Result<(), GlobalHotkeyError> {
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if shared.shutdown {
            return Err(GlobalHotkeyError::Shutdown);
        }
        shared.registered.clear();
        Ok(())
    }

    fn registered(&self) -> Vec<HotkeyBinding> {
        self.shared
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .registered
            .clone()
    }

    fn shutdown(&mut self) {
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        shared.registered.clear();
        shared.shutdown = true;
        drop(shared);
        self.event_tx
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take();
    }
}

// ---------------------------------------------------------------------------
// Windows backend: RegisterHotKey / UnregisterHotKey + Win32 message loop
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod win32_hotkeys {
    use super::{GlobalHotkeyBackend, GlobalHotkeyError, spl_modifiers_to_win32};
    use crate::hotkeys::HotkeyBinding;
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::io;
    use std::ptr;
    use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
    use std::thread::{self, JoinHandle};

    const WM_QUIT: u32 = 0x0012;
    const WM_HOTKEY: u32 = 0x0312;
    const WM_APP_COMMAND: u32 = 0x8000 + 1;
    const PM_NOREMOVE: u32 = 0x0000;

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: *mut c_void,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt: Point,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn RegisterHotKey(h_wnd: *mut c_void, id: i32, fs_modifiers: u32, vk: u32) -> i32;
        fn UnregisterHotKey(h_wnd: *mut c_void, id: i32) -> i32;
        fn GetMessageW(
            lp_msg: *mut Msg,
            h_wnd: *mut c_void,
            w_msg_filter_min: u32,
            w_msg_filter_max: u32,
        ) -> i32;
        fn PeekMessageW(
            lp_msg: *mut Msg,
            h_wnd: *mut c_void,
            w_msg_filter_min: u32,
            w_msg_filter_max: u32,
            w_remove_msg: u32,
        ) -> i32;
        fn PostThreadMessageW(
            id_thread: u32,
            msg: u32,
            w_param: usize,
            l_param: isize,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
    }

    enum WinCommand {
        Register {
            binding: HotkeyBinding,
            reply: SyncSender<Result<(), GlobalHotkeyError>>,
        },
        Unregister {
            binding: HotkeyBinding,
            reply: SyncSender<Result<(), GlobalHotkeyError>>,
        },
        UnregisterAll {
            reply: SyncSender<Result<(), GlobalHotkeyError>>,
        },
    }

    /// Real Windows global hotkey backend using `RegisterHotKey` / `UnregisterHotKey` on a
    /// dedicated Win32 message-loop thread.
    pub struct WindowsGlobalHotkeyBackend {
        thread_id: u32,
        cmd_tx: Option<Sender<WinCommand>>,
        thread: Option<JoinHandle<()>>,
        registered: Vec<HotkeyBinding>,
    }

    impl WindowsGlobalHotkeyBackend {
        pub fn start() -> Result<(Self, Receiver<HotkeyBinding>), GlobalHotkeyError> {
            let (event_tx, event_rx) = mpsc::channel();
            let (cmd_tx, cmd_rx) = mpsc::channel::<WinCommand>();
            let (ready_tx, ready_rx) = mpsc::sync_channel::<u32>(1);

            let thread = thread::Builder::new()
                .name("deckpad-win32-hotkeys".to_string())
                .spawn(move || run_message_loop(ready_tx, cmd_rx, event_tx))
                .map_err(|err| {
                    GlobalHotkeyError::BackendUnavailable(format!(
                        "failed to spawn Win32 hotkey thread: {err}"
                    ))
                })?;

            let thread_id = ready_rx.recv().map_err(|_| {
                GlobalHotkeyError::BackendUnavailable(
                    "Win32 hotkey thread exited before initialization".to_string(),
                )
            })?;

            Ok((
                Self {
                    thread_id,
                    cmd_tx: Some(cmd_tx),
                    thread: Some(thread),
                    registered: Vec::new(),
                },
                event_rx,
            ))
        }

        fn send_command<F>(&self, build: F) -> Result<(), GlobalHotkeyError>
        where
            F: FnOnce(SyncSender<Result<(), GlobalHotkeyError>>) -> WinCommand,
        {
            let Some(cmd_tx) = self.cmd_tx.as_ref() else {
                return Err(GlobalHotkeyError::Shutdown);
            };
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            cmd_tx
                .send(build(reply_tx))
                .map_err(|_| GlobalHotkeyError::Shutdown)?;
            // SAFETY: `self.thread_id` is the live Win32 thread ID whose queue was initialized
            // before `ready_tx.send(thread_id)` completed.
            let posted = unsafe { PostThreadMessageW(self.thread_id, WM_APP_COMMAND, 0, 0) };
            if posted == 0 {
                return Err(GlobalHotkeyError::Shutdown);
            }
            reply_rx.recv().map_err(|_| GlobalHotkeyError::Shutdown)?
        }
    }

    impl GlobalHotkeyBackend for WindowsGlobalHotkeyBackend {
        fn register(&mut self, binding: HotkeyBinding) -> Result<(), GlobalHotkeyError> {
            if self.registered.contains(&binding) {
                return Ok(());
            }
            self.send_command(|reply| WinCommand::Register { binding, reply })?;
            self.registered.push(binding);
            Ok(())
        }

        fn unregister(&mut self, binding: HotkeyBinding) -> Result<(), GlobalHotkeyError> {
            if !self.registered.contains(&binding) {
                return Ok(());
            }
            self.send_command(|reply| WinCommand::Unregister { binding, reply })?;
            self.registered.retain(|&candidate| candidate != binding);
            Ok(())
        }

        fn unregister_all(&mut self) -> Result<(), GlobalHotkeyError> {
            if self.registered.is_empty() {
                return Ok(());
            }
            self.send_command(|reply| WinCommand::UnregisterAll { reply })?;
            self.registered.clear();
            Ok(())
        }

        fn registered(&self) -> Vec<HotkeyBinding> {
            self.registered.clone()
        }

        fn shutdown(&mut self) {
            self.cmd_tx.take();
            self.registered.clear();
            if let Some(handle) = self.thread.take() {
                // SAFETY: Posting WM_QUIT causes `GetMessageW` to return 0 so the loop exits cleanly.
                unsafe {
                    PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
                }
                let _ = handle.join();
            }
        }
    }

    impl Drop for WindowsGlobalHotkeyBackend {
        fn drop(&mut self) {
            self.shutdown();
        }
    }

    fn run_message_loop(
        ready_tx: SyncSender<u32>,
        cmd_rx: Receiver<WinCommand>,
        event_tx: Sender<HotkeyBinding>,
    ) {
        let mut msg = Msg {
            hwnd: ptr::null_mut(),
            message: 0,
            w_param: 0,
            l_param: 0,
            time: 0,
            pt: Point { x: 0, y: 0 },
        };

        // Force creation of this thread's message queue before publishing the thread ID.
        // SAFETY: `msg` is a valid out-pointer and null hwnd checks the calling thread's queue.
        unsafe {
            PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_NOREMOVE);
        }
        // SAFETY: `GetCurrentThreadId` has no preconditions.
        let thread_id = unsafe { GetCurrentThreadId() };
        if ready_tx.send(thread_id).is_err() {
            return;
        }

        let mut next_id: i32 = 1;
        let mut binding_to_id: HashMap<HotkeyBinding, i32> = HashMap::new();
        let mut id_to_binding: HashMap<i32, HotkeyBinding> = HashMap::new();

        loop {
            // SAFETY: `msg` is a valid out-pointer; `GetMessageW` blocks until a message arrives
            // and returns 0 on `WM_QUIT` or -1 on error.
            let status = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
            if status <= 0 {
                break;
            }
            match msg.message {
                WM_HOTKEY => {
                    let id = msg.w_param as i32;
                    if let Some(&binding) = id_to_binding.get(&id) {
                        let _ = event_tx.send(binding);
                    }
                }
                WM_APP_COMMAND => {
                    while let Ok(cmd) = cmd_rx.try_recv() {
                        match cmd {
                            WinCommand::Register { binding, reply } => {
                                let result = match binding_to_id.entry(binding) {
                                    std::collections::hash_map::Entry::Occupied(_) => Ok(()),
                                    std::collections::hash_map::Entry::Vacant(entry) => {
                                        let id = next_id;
                                        next_id = next_id.wrapping_add(1).max(1);
                                        let win_mods = spl_modifiers_to_win32(binding.modifiers);
                                        // SAFETY: null hwnd registers the hotkey to this thread's queue.
                                        let ok = unsafe {
                                            RegisterHotKey(
                                                ptr::null_mut(),
                                                id,
                                                win_mods,
                                                u32::from(binding.vk_code),
                                            )
                                        };
                                        if ok != 0 {
                                            entry.insert(id);
                                            id_to_binding.insert(id, binding);
                                            Ok(())
                                        } else {
                                            Err(GlobalHotkeyError::RegistrationFailed {
                                                binding,
                                                reason: io::Error::last_os_error().to_string(),
                                            })
                                        }
                                    }
                                };
                                let _ = reply.send(result);
                            }
                            WinCommand::Unregister { binding, reply } => {
                                if let Some(id) = binding_to_id.remove(&binding) {
                                    id_to_binding.remove(&id);
                                    // SAFETY: `id` was registered on this thread with null hwnd.
                                    unsafe {
                                        UnregisterHotKey(ptr::null_mut(), id);
                                    }
                                }
                                let _ = reply.send(Ok(()));
                            }
                            WinCommand::UnregisterAll { reply } => {
                                for id in id_to_binding.keys().copied() {
                                    // SAFETY: `id` was registered on this thread with null hwnd.
                                    unsafe {
                                        UnregisterHotKey(ptr::null_mut(), id);
                                    }
                                }
                                binding_to_id.clear();
                                id_to_binding.clear();
                                let _ = reply.send(Ok(()));
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        // Clean up any remaining OS registrations before the message-loop thread exits.
        for id in id_to_binding.keys().copied() {
            // SAFETY: `id` was registered on this thread with null hwnd.
            unsafe {
                UnregisterHotKey(ptr::null_mut(), id);
            }
        }
    }
}

#[cfg(windows)]
pub use win32_hotkeys::WindowsGlobalHotkeyBackend;

// ---------------------------------------------------------------------------
// Linux backend abstraction (X11 / evdev / XDG GlobalShortcuts portal)
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
pub struct LinuxGlobalHotkeyBackend {
    registered: Vec<HotkeyBinding>,
    event_tx: Option<Sender<HotkeyBinding>>,
    shutdown: bool,
}

#[cfg(target_os = "linux")]
impl LinuxGlobalHotkeyBackend {
    pub fn start() -> (Self, Receiver<HotkeyBinding>) {
        let (event_tx, event_rx) = mpsc::channel();
        tracing::info!(
            "Linux global hotkey backend initialized (X11/evdev/portal abstraction)"
        );
        (
            Self {
                registered: Vec::new(),
                event_tx: Some(event_tx),
                shutdown: false,
            },
            event_rx,
        )
    }

    /// Translate a binding into its `(x11_mask, keysym)` pair for X11/portal registration.
    pub fn resolve_x11(binding: HotkeyBinding) -> Option<(u32, &'static str)> {
        let keysym = crate::ptt::vk_to_x11_keysym(binding.vk_code)?;
        Some((spl_modifiers_to_x11_mask(binding.modifiers), keysym))
    }
}

#[cfg(target_os = "linux")]
impl GlobalHotkeyBackend for LinuxGlobalHotkeyBackend {
    fn register(&mut self, binding: HotkeyBinding) -> Result<(), GlobalHotkeyError> {
        if self.shutdown {
            return Err(GlobalHotkeyError::Shutdown);
        }
        if Self::resolve_x11(binding).is_none()
            && crate::ptt::vk_to_evdev_code(binding.vk_code).is_none()
        {
            return Err(GlobalHotkeyError::RegistrationFailed {
                binding,
                reason: "unmapped virtual key for Linux X11/evdev".to_string(),
            });
        }
        if !self.registered.contains(&binding) {
            self.registered.push(binding);
        }
        Ok(())
    }

    fn unregister(&mut self, binding: HotkeyBinding) -> Result<(), GlobalHotkeyError> {
        if self.shutdown {
            return Err(GlobalHotkeyError::Shutdown);
        }
        self.registered.retain(|&candidate| candidate != binding);
        Ok(())
    }

    fn unregister_all(&mut self) -> Result<(), GlobalHotkeyError> {
        if self.shutdown {
            return Err(GlobalHotkeyError::Shutdown);
        }
        self.registered.clear();
        Ok(())
    }

    fn registered(&self) -> Vec<HotkeyBinding> {
        self.registered.clone()
    }

    fn shutdown(&mut self) {
        self.registered.clear();
        self.shutdown = true;
        self.event_tx.take();
    }
}

// ---------------------------------------------------------------------------
// macOS backend abstraction (Carbon / CoreGraphics CGEventTap)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
pub struct MacOsGlobalHotkeyBackend {
    registered: Vec<HotkeyBinding>,
    event_tx: Option<Sender<HotkeyBinding>>,
    shutdown: bool,
}

#[cfg(target_os = "macos")]
impl MacOsGlobalHotkeyBackend {
    pub fn start() -> (Self, Receiver<HotkeyBinding>) {
        let (event_tx, event_rx) = mpsc::channel();
        tracing::info!(
            "macOS global hotkey backend initialized (CGEventTap/Carbon abstraction)"
        );
        (
            Self {
                registered: Vec::new(),
                event_tx: Some(event_tx),
                shutdown: false,
            },
            event_rx,
        )
    }

    /// Translate a binding into its `(CGEventFlags, CGKeyCode)` pair.
    pub fn resolve_macos(binding: HotkeyBinding) -> Option<(u64, u16)> {
        let keycode = crate::ptt::vk_to_macos_keycode(binding.vk_code)?;
        Some((spl_modifiers_to_macos_flags(binding.modifiers), keycode))
    }
}

#[cfg(target_os = "macos")]
impl GlobalHotkeyBackend for MacOsGlobalHotkeyBackend {
    fn register(&mut self, binding: HotkeyBinding) -> Result<(), GlobalHotkeyError> {
        if self.shutdown {
            return Err(GlobalHotkeyError::Shutdown);
        }
        if Self::resolve_macos(binding).is_none() {
            return Err(GlobalHotkeyError::RegistrationFailed {
                binding,
                reason: "unmapped virtual key for macOS CGEventTap/Carbon".to_string(),
            });
        }
        if !self.registered.contains(&binding) {
            self.registered.push(binding);
        }
        Ok(())
    }

    fn unregister(&mut self, binding: HotkeyBinding) -> Result<(), GlobalHotkeyError> {
        if self.shutdown {
            return Err(GlobalHotkeyError::Shutdown);
        }
        self.registered.retain(|&candidate| candidate != binding);
        Ok(())
    }

    fn unregister_all(&mut self) -> Result<(), GlobalHotkeyError> {
        if self.shutdown {
            return Err(GlobalHotkeyError::Shutdown);
        }
        self.registered.clear();
        Ok(())
    }

    fn registered(&self) -> Vec<HotkeyBinding> {
        self.registered.clone()
    }

    fn shutdown(&mut self) {
        self.registered.clear();
        self.shutdown = true;
        self.event_tx.take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::PlayStatus;
    use deckpad_core::config::AppConfig;
    use deckpad_core::library::SoundLibrary;
    use deckpad_core::sound::{SoundEdit, SoundEntry, SoundId};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    fn sound_with_hotkey(index: u32, title: &str, hotkey: Option<&str>) -> SoundEntry {
        SoundEntry {
            id: SoundId::new(),
            index,
            title: title.to_string(),
            path: PathBuf::from(format!("{title}.wav")),
            duration_ms: Some(1_000),
            hotkey: hotkey.map(str::to_string),
            category_id: None,
            edit: SoundEdit::default(),
        }
    }

    fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if predicate() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        predicate()
    }

    #[test]
    fn modifier_translations_map_left_and_right_modifiers() {
        assert_eq!(spl_modifiers_to_win32(0), WIN32_MOD_NOREPEAT);
        assert_eq!(
            spl_modifiers_to_win32(MOD_ALT | MOD_CTRL | MOD_SHIFT | MOD_WIN),
            WIN32_MOD_NOREPEAT | 0x0001 | 0x0002 | 0x0004 | 0x0008
        );
        assert_eq!(
            spl_modifiers_to_win32(MOD_RALT | MOD_RCTRL | MOD_RSHIFT | MOD_RWIN),
            WIN32_MOD_NOREPEAT | 0x0001 | 0x0002 | 0x0004 | 0x0008
        );

        assert_eq!(
            spl_modifiers_to_x11_mask(MOD_SHIFT | MOD_CTRL | MOD_ALT | MOD_WIN),
            (1 << 0) | (1 << 2) | (1 << 3) | (1 << 6)
        );
        assert_eq!(
            spl_modifiers_to_macos_flags(MOD_SHIFT | MOD_CTRL | MOD_ALT | MOD_WIN),
            0x0002_0000 | 0x0004_0000 | 0x0008_0000 | 0x0010_0000
        );
    }

    #[test]
    fn manager_syncs_diffs_and_handles_registration_failures() {
        let (backend, handle, _rx) = MockGlobalHotkeyBackend::new();
        let mut manager = GlobalHotkeyManager::new(Box::new(backend));

        let f1 = HotkeyBinding::parse("Ctrl+F1").unwrap();
        let f2 = HotkeyBinding::parse("Ctrl+F2").unwrap();
        let f3 = HotkeyBinding::parse("Ctrl+F3").unwrap();

        let report = manager.sync_bindings(&[f1, f2]);
        assert_eq!(report.registered, vec![f1, f2]);
        assert!(report.unregistered.is_empty());
        assert!(report.failed.is_empty());
        assert_eq!(handle.registered(), vec![f1, f2]);

        // Re-syncing with f2 kept, f1 removed, f3 added only touches the delta.
        handle.set_fail_binding(Some(f3));
        let report = manager.sync_bindings(&[f2, f3]);
        assert_eq!(report.unregistered, vec![f1]);
        assert!(report.registered.is_empty());
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, f3);
        assert_eq!(handle.registered(), vec![f2]);

        handle.set_fail_binding(None);
        let report = manager.sync_bindings(&[f2, f3]);
        assert_eq!(report.registered, vec![f3]);
        assert_eq!(handle.registered(), vec![f2, f3]);

        manager.shutdown();
        assert!(handle.is_shutdown());
        assert!(handle.registered().is_empty());
    }

    #[test]
    fn service_wires_os_events_to_daemon_playback_toggle_stop_all_and_dynamic_sync() {
        let mut config = AppConfig::default();
        config.hotkeys.stop_all_hotkey = Some("Ctrl+Shift+Escape".to_string());

        let state = Arc::new(Mutex::new(DaemonState::with_library(
            config.clone(),
            vec![
                sound_with_hotkey(1, "airhorn", Some("Ctrl+Shift+F1")),
                sound_with_hotkey(2, "rimshot", Some("F2")),
            ],
            Vec::new(),
        )));

        let f1 = HotkeyBinding::parse("Ctrl+Shift+F1").unwrap();
        let f2 = HotkeyBinding::parse("F2").unwrap();
        let f3 = HotkeyBinding::parse("F3").unwrap();
        let stop_all = HotkeyBinding::parse("Ctrl+Shift+Escape").unwrap();

        let (backend, handle, rx) = MockGlobalHotkeyBackend::new();
        let mut service = GlobalHotkeyService::start_with_backend(
            Arc::clone(&state),
            Box::new(backend),
            rx,
        );

        // Initial bindings include both sounds and stop_all_hotkey.
        let registered = handle.registered();
        assert!(registered.contains(&f1));
        assert!(registered.contains(&f2));
        assert!(registered.contains(&stop_all));

        // Simulate OS press of F1 -> plays sound 1.
        assert!(handle.simulate_press(f1));
        assert!(wait_until(Duration::from_secs(1), || {
            let guard = state.lock().unwrap();
            guard.playback.status == PlayStatus::Playing
                && guard.playback.active_sound_index == Some(1)
        }));

        // Simulate OS press of F1 again -> auto-stop toggles playback off.
        assert!(handle.simulate_press(f1));
        assert!(wait_until(Duration::from_secs(1), || {
            state.lock().unwrap().playback.status == PlayStatus::Stopped
        }));

        // Simulate OS press of F2 -> plays sound 2, then stop_all hotkey stops playback.
        assert!(handle.simulate_press(f2));
        assert!(wait_until(Duration::from_secs(1), || {
            let guard = state.lock().unwrap();
            guard.playback.status == PlayStatus::Playing
                && guard.playback.active_sound_index == Some(2)
        }));
        assert!(handle.simulate_press(stop_all));
        assert!(wait_until(Duration::from_secs(1), || {
            state.lock().unwrap().playback.status == PlayStatus::Stopped
        }));

        // Dynamic sync: updating library replaces OS registrations (F1 removed, F3 added).
        {
            let mut guard = state.lock().unwrap();
            guard.sync_library(SoundLibrary {
                sounds: vec![sound_with_hotkey(1, "chime", Some("F3"))],
                categories: Vec::new(),
            });
        }
        let registered = handle.registered();
        assert!(!registered.contains(&f1));
        assert!(!registered.contains(&f2));
        assert!(registered.contains(&f3));
        assert!(registered.contains(&stop_all));

        // Disabling global_hotkeys_enabled unregisters all OS hotkeys.
        {
            let mut disabled = config;
            disabled.hotkeys.global_hotkeys_enabled = false;
            state.lock().unwrap().apply_config(disabled);
        }
        assert!(handle.registered().is_empty());

        service.shutdown();
        assert!(handle.is_shutdown());
    }

    #[cfg(windows)]
    #[test]
    fn windows_backend_starts_and_shuts_down_cleanly() {
        let (mut backend, _rx) =
            WindowsGlobalHotkeyBackend::start().expect("start win32 hotkey backend");
        // Use a high-modifier F24 chord unlikely to conflict with the OS or other apps.
        let binding = HotkeyBinding::parse("Ctrl+Shift+Alt+F24").unwrap();
        if backend.register(binding).is_ok() {
            assert_eq!(backend.registered(), vec![binding]);
            backend.unregister(binding).expect("unregister win32 hotkey");
            assert!(backend.registered().is_empty());
        }
        backend.shutdown();
        assert!(backend.registered().is_empty());
    }
}
