//! Cross-platform OS executors for general Stream Deck actions
//! (hotkeys/macros, launching apps/commands, opening URLs, typing text, media keys).

use deckpad_core::config::ObsConfig;
use deckpad_core::deck::{MediaKey, ObsAction};
use std::process::{Command, Stdio};

/// Execute an OBS Studio WebSocket v5 action using `config`.
pub fn execute_obs_action(config: &ObsConfig, action: &ObsAction) -> Result<(), String> {
    crate::obs::execute_obs_action(config, action).map_err(|err| err.to_string())
}

/// Launch a program/command detached so it does not block the daemon.
pub fn run_command(program: &str, args: &[String]) -> Result<(), String> {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return Err("empty command program".into());
    }
    Command::new(trimmed)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("failed to launch '{trimmed}': {err}"))
}

/// Open a URL in the user's default web browser.
pub fn open_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("empty URL".into());
    }
    #[cfg(windows)]
    let result = Command::new("cmd")
        .args(["/C", "start", "", trimmed])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    #[cfg(target_os = "macos")]
    let result = Command::new("open")
        .arg(trimmed)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let result = Command::new("xdg-open")
        .arg(trimmed)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();

    result
        .map(|_| ())
        .map_err(|err| format!("failed to open URL '{trimmed}': {err}"))
}

/// Send a hotkey chord such as `Ctrl+Shift+M` or `F13`.
pub fn send_hotkey(chord: &str) -> Result<(), String> {
    let trimmed = chord.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        win_input::send_hotkey_chord(trimmed)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let xdo_chord = trimmed
            .replace("Ctrl", "ctrl")
            .replace("Shift", "shift")
            .replace("Alt", "alt")
            .replace("Super", "super");
        Command::new("xdotool")
            .args(["key", "--clearmodifiers", &xdo_chord])
            .status()
            .map_err(|err| format!("xdotool failed (install xdotool for Linux hotkeys): {err}"))
            .and_then(|s| {
                if s.success() {
                    Ok(())
                } else {
                    Err(format!("xdotool exited with {s}"))
                }
            })
    }
    #[cfg(target_os = "macos")]
    {
        let escaped = trimmed.replace('"', "\\\"");
        Command::new("osascript")
            .args([
                "-e",
                &format!("tell application \"System Events\" to keystroke \"{escaped}\""),
            ])
            .status()
            .map(|_| ())
            .map_err(|err| format!("osascript hotkey failed: {err}"))
    }
}

/// Type a text snippet (and optionally press Enter).
pub fn type_text(text: &str, press_enter: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        win_input::send_unicode_text(text, press_enter)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if !text.is_empty() {
            Command::new("xdotool")
                .args(["type", "--clearmodifiers", "--", text])
                .status()
                .map_err(|err| format!("xdotool type failed: {err}"))?;
        }
        if press_enter {
            Command::new("xdotool")
                .args(["key", "Return"])
                .status()
                .map_err(|err| format!("xdotool Return failed: {err}"))?;
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
        let mut script = format!("tell application \"System Events\" to keystroke \"{escaped}\"");
        if press_enter {
            script.push_str("\ntell application \"System Events\" to key code 36");
        }
        Command::new("osascript")
            .args(["-e", &script])
            .status()
            .map(|_| ())
            .map_err(|err| format!("osascript type_text failed: {err}"))
    }
}

/// Trigger a system media control key.
pub fn send_media_key(key: MediaKey) -> Result<(), String> {
    #[cfg(windows)]
    {
        win_input::send_media_vk(key)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let xdo_key = match key {
            MediaKey::PlayPause => "XF86AudioPlay",
            MediaKey::NextTrack => "XF86AudioNext",
            MediaKey::PrevTrack => "XF86AudioPrev",
            MediaKey::VolumeUp => "XF86AudioRaiseVolume",
            MediaKey::VolumeDown => "XF86AudioLowerVolume",
            MediaKey::Mute => "XF86AudioMute",
        };
        Command::new("xdotool")
            .args(["key", xdo_key])
            .status()
            .map(|_| ())
            .map_err(|err| format!("xdotool media key failed: {err}"))
    }
    #[cfg(target_os = "macos")]
    {
        let script = match key {
            MediaKey::VolumeUp => "set volume output volume ((output volume of (get volume settings)) + 6)",
            MediaKey::VolumeDown => "set volume output volume ((output volume of (get volume settings)) - 6)",
            MediaKey::Mute => "set volume output muted (not (output muted of (get volume settings)))",
            MediaKey::PlayPause | MediaKey::NextTrack | MediaKey::PrevTrack => {
                "tell application \"Music\" to playpause"
            }
        };
        Command::new("osascript")
            .args(["-e", script])
            .status()
            .map(|_| ())
            .map_err(|err| format!("osascript media key failed: {err}"))
    }
}

#[cfg(windows)]
mod win_input {
    use deckpad_core::deck::MediaKey;
    use std::mem::size_of;

    const INPUT_KEYBOARD: u32 = 1;
    const KEYEVENTF_KEYUP: u32 = 0x0002;
    const KEYEVENTF_UNICODE: u32 = 0x0004;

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
    #[derive(Clone, Copy)]
    union InputUnion {
        ki: KeybdInput,
        _pad: [u8; 32],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Input {
        r#type: u32,
        u: InputUnion,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SendInput(c_inputs: u32, p_inputs: *const Input, cb_size: i32) -> u32;
    }

    fn key_event(vk: u16, scan: u16, flags: u32) -> Input {
        Input {
            r#type: INPUT_KEYBOARD,
            u: InputUnion {
                ki: KeybdInput {
                    w_vk: vk,
                    w_scan: scan,
                    dw_flags: flags,
                    time: 0,
                    dw_extra_info: 0,
                },
            },
        }
    }

    fn dispatch_inputs(inputs: &[Input]) -> Result<(), String> {
        if inputs.is_empty() {
            return Ok(());
        }
        // SAFETY: inputs is a contiguous slice of valid Win32 INPUT structs.
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                size_of::<Input>() as i32,
            )
        };
        if sent == 0 {
            Err("Win32 SendInput returned 0".into())
        } else {
            Ok(())
        }
    }

    fn parse_vk(token: &str) -> Option<u16> {
        let up = token.trim().to_ascii_uppercase();
        match up.as_str() {
            "CTRL" | "CONTROL" => Some(0x11),
            "SHIFT" => Some(0x10),
            "ALT" | "OPTION" => Some(0x12),
            "WIN" | "SUPER" | "CMD" => Some(0x5B),
            "SPACE" => Some(0x20),
            "ENTER" | "RETURN" => Some(0x0D),
            "TAB" => Some(0x09),
            "ESC" | "ESCAPE" => Some(0x1B),
            "BACKSPACE" => Some(0x08),
            "DELETE" | "DEL" => Some(0x2E),
            "LEFT" => Some(0x25),
            "UP" => Some(0x26),
            "RIGHT" => Some(0x27),
            "DOWN" => Some(0x28),
            s if s.starts_with('F') => {
                let n: u16 = s[1..].parse().ok()?;
                (1..=24).contains(&n).then_some(0x6F + n)
            }
            s if s.len() == 1 => {
                let b = s.as_bytes()[0];
                if b.is_ascii_alphanumeric() {
                    Some(u16::from(b))
                } else {
                    None
                }
            }
            s if s.starts_with("VK_") => u16::from_str_radix(&s[3..], 16).ok(),
            _ => None,
        }
    }

    pub fn send_hotkey_chord(chord: &str) -> Result<(), String> {
        let vks: Vec<u16> = chord.split('+').filter_map(parse_vk).collect();
        if vks.is_empty() {
            return Err(format!("unrecognized hotkey chord '{chord}'"));
        }
        let mut inputs = Vec::with_capacity(vks.len() * 2);
        for &vk in &vks {
            inputs.push(key_event(vk, 0, 0));
        }
        for &vk in vks.iter().rev() {
            inputs.push(key_event(vk, 0, KEYEVENTF_KEYUP));
        }
        dispatch_inputs(&inputs)
    }

    pub fn send_unicode_text(text: &str, press_enter: bool) -> Result<(), String> {
        let mut inputs = Vec::new();
        for unit in text.encode_utf16() {
            inputs.push(key_event(0, unit, KEYEVENTF_UNICODE));
            inputs.push(key_event(0, unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
        }
        if press_enter {
            inputs.push(key_event(0x0D, 0, 0));
            inputs.push(key_event(0x0D, 0, KEYEVENTF_KEYUP));
        }
        dispatch_inputs(&inputs)
    }

    pub fn send_media_vk(key: MediaKey) -> Result<(), String> {
        let vk: u16 = match key {
            MediaKey::PlayPause => 0xB3,
            MediaKey::NextTrack => 0xB0,
            MediaKey::PrevTrack => 0xB1,
            MediaKey::VolumeUp => 0xAF,
            MediaKey::VolumeDown => 0xAE,
            MediaKey::Mute => 0xAD,
        };
        dispatch_inputs(&[key_event(vk, 0, 0), key_event(vk, 0, KEYEVENTF_KEYUP)])
    }
}
