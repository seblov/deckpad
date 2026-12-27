//! Shared Win32 `SendInput` keyboard injection bindings.
//!
//! Centralizing the `user32::SendInput` extern declaration and `INPUT` layout in a single
//! module prevents `clashing_extern_declarations` warnings between [`crate::ptt`] and
//! [`crate::actions_exec`].

use std::io;
use std::mem::size_of;

pub const INPUT_KEYBOARD: u32 = 0x0001;
pub const KEYEVENTF_KEYUP: u32 = 0x0002;
pub const KEYEVENTF_UNICODE: u32 = 0x0004;

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct MouseInput {
    pub dx: i32,
    pub dy: i32,
    pub mouse_data: u32,
    pub dw_flags: u32,
    pub time: u32,
    pub dw_extra_info: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct KeybdInput {
    pub w_vk: u16,
    pub w_scan: u16,
    pub dw_flags: u32,
    pub time: u32,
    pub dw_extra_info: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub union InputUnion {
    pub mi: MouseInput,
    pub ki: KeybdInput,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Input {
    pub r#type: u32,
    pub u: InputUnion,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn SendInput(c_inputs: u32, p_inputs: *const Input, cb_size: i32) -> u32;
}

/// Construct a Win32 `INPUT_KEYBOARD` record.
pub fn key_event(vk: u16, scan: u16, flags: u32) -> Input {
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

/// Dispatch a slice of Win32 `INPUT` records via `SendInput`.
pub fn send_inputs(inputs: &[Input]) -> io::Result<u32> {
    if inputs.is_empty() {
        return Ok(0);
    }
    // SAFETY: `inputs` is a contiguous slice of valid Win32 `INPUT` structs.
    let sent = unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            size_of::<Input>() as i32,
        )
    };
    if sent == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(sent)
    }
}

/// Send a single virtual-key down or up event via `SendInput`.
pub fn send_vk(vk: u16, key_up: bool) -> io::Result<()> {
    let flags = if key_up { KEYEVENTF_KEYUP } else { 0 };
    let input = key_event(vk, 0, flags);
    let sent = send_inputs(std::slice::from_ref(&input))?;
    if sent == 1 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_struct_matches_win32_abi_size() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(size_of::<Input>(), 40);
        #[cfg(target_pointer_width = "32")]
        assert_eq!(size_of::<Input>(), 28);
    }

    #[test]
    fn send_inputs_empty_slice_is_noop() {
        assert_eq!(send_inputs(&[]).unwrap(), 0);
    }
}
