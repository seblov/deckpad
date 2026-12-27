//! Physical Stream Deck hardware helpers: Elgato software detection and HID key polling.

use crate::state::DaemonState;
use deckpad_core::deck::DeckDeviceKind;
use deckpad_streamdeck::hid_protocol::{InputReportDecoder, parse_key_states_report};
use deckpad_streamdeck::{DeckEvent, DeviceDescriptor};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Delay between HID polling passes.
const POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Returns whether the Elgato Stream Deck software (`StreamDeck.exe`) is running.
pub fn is_elgato_streamdeck_running() -> bool {
    #[cfg(windows)]
    {
        win_process::is_process_running("StreamDeck.exe")
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Continuously poll connected physical Stream Decks for key, dial, and touch input.
pub fn poll_physical_decks(state: Arc<Mutex<DaemonState>>) {
    let mut decoders: HashMap<String, InputReportDecoder> = HashMap::new();
    loop {
        let _ = poll_physical_decks_with_decoders(&state, &mut decoders);
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Read one non-blocking report per connected deck, decode keys/dials/touchstrip/touch-points,
/// and dispatch all resulting [`DeckInput`] events.
pub fn poll_physical_decks_with_decoders(
    state: &Arc<Mutex<DaemonState>>,
    decoders: &mut HashMap<String, InputReportDecoder>,
) -> Vec<DeckEvent> {
    let decks: Vec<(String, DeckDeviceKind)> = {
        let state = lock(state);
        state
            .decks
            .list_decks()
            .into_iter()
            .map(|deck| (deck.id.clone(), deck.kind))
            .collect()
    };
    decoders.retain(|deck_id, _| decks.iter().any(|(id, _)| id == deck_id));
    let mut emitted = Vec::new();
    for (deck_id, kind) in decks {
        let Some(descriptor) = DeviceDescriptor::for_kind(kind) else {
            continue;
        };
        let report = {
            let mut state = lock(state);
            state.decks.read_report(&deck_id, 0)
        };
        let report = match report {
            Ok(Some(report)) => report,
            Ok(None) => continue,
            Err(err) => {
                tracing::debug!(
                    deck_id = %deck_id,
                    error = %err,
                    "failed to read Stream Deck HID report"
                );
                continue;
            }
        };
        let inputs = decoders
            .entry(deck_id.clone())
            .or_default()
            .decode(descriptor, &report);
        if inputs.is_empty() {
            continue;
        }
        let mut state = lock(state);
        for input in inputs {
            match state.handle_deck_input(&deck_id, input) {
                Ok(events) => emitted.extend(events),
                Err(err) => {
                    tracing::debug!(
                        deck_id = %deck_id,
                        error = %err,
                        "failed to dispatch Stream Deck input"
                    );
                }
            }
        }
    }
    emitted
}

/// Read one non-blocking report per connected deck and dispatch rising-edge key presses.
pub fn poll_physical_decks_once(
    state: &Arc<Mutex<DaemonState>>,
    previous: &mut HashMap<String, Vec<bool>>,
) {
    let decks: Vec<(String, DeckDeviceKind)> = {
        let state = lock(state);
        state
            .decks
            .list_decks()
            .into_iter()
            .map(|deck| (deck.id.clone(), deck.kind))
            .collect()
    };
    previous.retain(|deck_id, _| decks.iter().any(|(id, _)| id == deck_id));
    for (deck_id, kind) in decks {
        let Some(descriptor) = DeviceDescriptor::for_kind(kind) else {
            continue;
        };
        let report = {
            let mut state = lock(state);
            state.decks.read_report(&deck_id, 0)
        };
        let report = match report {
            Ok(Some(report)) => report,
            Ok(None) => continue,
            Err(err) => {
                tracing::debug!(
                    deck_id = %deck_id,
                    error = %err,
                    "failed to read Stream Deck HID report"
                );
                continue;
            }
        };
        let current = parse_key_states_report(descriptor, &report);
        let prev = previous
            .entry(deck_id.clone())
            .or_insert_with(|| vec![false; current.len()]);
        prev.resize(current.len(), false);
        let pressed: Vec<usize> = current
            .iter()
            .zip(prev.iter())
            .enumerate()
            .filter(|(_, (curr, prev))| **curr && !**prev)
            .map(|(key_index, _)| key_index)
            .collect();
        *prev = current;
        if pressed.is_empty() {
            continue;
        }
        let mut state = lock(state);
        for key_index in pressed {
            if let Err(err) = state.trigger_deck_key(&deck_id, key_index) {
                tracing::debug!(
                    deck_id = %deck_id,
                    key_index,
                    error = %err,
                    "failed to dispatch Stream Deck key press"
                );
            }
        }
    }
}

fn lock(state: &Arc<Mutex<DaemonState>>) -> std::sync::MutexGuard<'_, DaemonState> {
    state.lock().unwrap_or_else(|poison| poison.into_inner())
}

#[cfg(windows)]
mod win_process {
    use std::ffi::c_void;
    use std::mem::size_of;

    const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
    const INVALID_HANDLE_VALUE: *mut c_void = usize::MAX as *mut c_void;
    const MAX_PATH: usize = 260;

    #[repr(C)]
    struct ProcessEntry32W {
        dw_size: u32,
        cnt_usage: u32,
        th32_process_id: u32,
        th32_default_heap_id: usize,
        th32_module_id: u32,
        cnt_threads: u32,
        th32_parent_process_id: u32,
        pc_pri_class_base: i32,
        dw_flags: u32,
        sz_exe_file: [u16; MAX_PATH],
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> *mut c_void;
        fn Process32FirstW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(h_snapshot: *mut c_void, lppe: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    fn exe_name(entry: &ProcessEntry32W) -> String {
        let len = entry
            .sz_exe_file
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(MAX_PATH);
        String::from_utf16_lossy(&entry.sz_exe_file[..len])
    }

    pub fn is_process_running(target: &str) -> bool {
        // SAFETY: snapshot is checked for INVALID_HANDLE_VALUE and closed before returning.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE || snapshot.is_null() {
                return false;
            }
            let mut entry = ProcessEntry32W {
                dw_size: size_of::<ProcessEntry32W>() as u32,
                cnt_usage: 0,
                th32_process_id: 0,
                th32_default_heap_id: 0,
                th32_module_id: 0,
                cnt_threads: 0,
                th32_parent_process_id: 0,
                pc_pri_class_base: 0,
                dw_flags: 0,
                sz_exe_file: [0; MAX_PATH],
            };
            let mut found = false;
            if Process32FirstW(snapshot, &mut entry) != 0 {
                loop {
                    if exe_name(&entry).eq_ignore_ascii_case(target) {
                        found = true;
                        break;
                    }
                    if Process32NextW(snapshot, &mut entry) == 0 {
                        break;
                    }
                }
            }
            CloseHandle(snapshot);
            found
        }
    }
}
