//! Clean-room Soundpad Remote Control wire protocol parser and command engine.
//!
//! Behaviour follows `docs/re/remote-control-api.md`: case-insensitive command
//! names, verbatim quoted arguments, Delphi `Val`-style integers where noted,
//! raw getter payloads, and `R-*` status responses.

use crate::state::{
    AddCategoryError, AddSoundError, DaemonState, PlayError, RecordingSource,
    RemoveCategoryError, ALL_SOUNDS_CATEGORY_INDEX,
};
use deckpad_core::sound::{RoutingTarget, SoundEntry};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::Mutex;

/// Maximum request/response pipe message size (0x40000 bytes).
pub const MAX_MESSAGE_SIZE: usize = 0x40000;

pub const R200: &str = "R-200";
pub const R400: &str = "R-400";
pub const R500: &str = "R-500";
pub const R404_COMMAND_NOT_FOUND: &str = "R-404: Command not found.";
pub const R403_CLI: &str = "R-403: Command not available from command line.";
pub const R403_TRIAL: &str = "R-403: Command not available in trial version.";

const R400_EXPECTS_1: &str = "R-400: Expects 1 param.";
const R400_EXPECTS_2: &str = "R-400: Expects 2 params.";
const R400_EXPECTS_3: &str = "R-400: Expects 3 params.";
const R400_EXPECTS_1_OR_3: &str = "R-400: Expects 1 or 3 params.";
const R400_EXPECTS_2_OR_4: &str = "R-400: Expects 2 or 4 params.";
const R400_EXPECTS_0_OR_2: &str = "R-400: Expects 0 or 2 params.";
const R400_EXPECTS_0_OR_1: &str = "R-400: Expects 0 or 1 param.";
const R400_EXPECTS_1_2_OR_3: &str = "R-400: Expects 1, 2 or 3 params.";
const R400_EXPECTS_0_1_OR_2: &str = "R-400: Expects 0, 1 or 2 params.";
const R400_NOT_A_NUMBER: &str = "R-400: Expects param to be a number.";
const R400_EMPTY_CATEGORY: &str = "R-400: Category name must not be empty.";
const R400_VOLUME_RANGE: &str = "R-400: Volume must be between 0 and 100.";

const R204_CATEGORY_NOT_FOUND: &str = "R-204: Category not found.";
const R204_FILE_MISSING: &str = "R-204: File does not exist.";
const R204_ADD_TO_ALL_SOUNDS: &str = "R-204: Can't add categories to the all sounds category.";
const R204_REMOVE_ALL_SOUNDS: &str = "R-204: The all sounds category cannot be removed.";
const R409_RECORDING_MIC: &str = "R-409: Already recording the microphone.";
const R409_RECORDING_SPEAKERS: &str = "R-409: Already recording the speakers.";

const CLI_ALLOWED: [&str; 18] = [
    "doplaysound",
    "doplaysoundfromcategory",
    "doplayrandomsound",
    "doplayrandomsoundfromcategory",
    "dotogglepause",
    "dotogglemute",
    "dostopsound",
    "doplayprevioussound",
    "doplaynextsound",
    "doplayselectedsound",
    "doplaycurrentsoundagain",
    "doplaypreviouslyplayedsound",
    "dojumpms",
    "doseekms",
    "dostartrecording",
    "dostartrecordingspeakers",
    "dostartrecordingmicrophone",
    "dostoprecording",
];

const KNOWN_COMMANDS: [&str; 53] = [
    "doplaysound",
    "doplaysoundfromcategory",
    "doplayrandomsound",
    "doplayrandomsoundfromcategory",
    "dotogglepause",
    "dotogglemute",
    "dostopsound",
    "doplayprevioussound",
    "doplaynextsound",
    "doplayselectedsound",
    "doplaycurrentsoundagain",
    "doplaypreviouslyplayedsound",
    "dojumpms",
    "doseekms",
    "dostartrecording",
    "dostartrecordingspeakers",
    "dostartrecordingmicrophone",
    "dostoprecording",
    "dosearch",
    "doresetsearch",
    "doselectprevioushit",
    "doselectnexthit",
    "doselectindex",
    "doselectcategory",
    "doselectpreviouscategory",
    "doselectnextcategory",
    "doscrollby",
    "doscrollto",
    "doundo",
    "doredo",
    "dosavesoundlist",
    "doaddcategory",
    "doaddsound",
    "doremoveselectedentries",
    "doremovecategory",
    "getsoundlist",
    "getsoundfilecount",
    "getcategories",
    "getcategory",
    "getplaybackpositioninms",
    "getplaybackdurationinms",
    "getrecordingpeak",
    "getrecordingpositioninms",
    "gettitletext",
    "getstatusbartext",
    "getplaystatus",
    "getversion",
    "getremotecontrolversion",
    "getvolume",
    "isalive",
    "ismuted",
    "istrial",
    "setvolume",
];

/// Default Soundpad Remote Control endpoint for this platform.
pub fn default_remote_control_endpoint() -> String {
    #[cfg(windows)]
    {
        r"\\.\pipe\sp_remote_control".to_string()
    }
    #[cfg(unix)]
    {
        let dir = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        dir.join("sp_remote_control.sock")
            .to_string_lossy()
            .into_owned()
    }
    #[cfg(not(any(windows, unix)))]
    {
        "sp_remote_control".to_string()
    }
}

/// Parsed request: command name (untrimmed, original case) and arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRequest {
    pub command: String,
    pub args: Vec<String>,
}

/// Parse a complete Remote Control request string per Section 2 of the spec.
pub fn parse_request(request: &str) -> ParsedRequest {
    match request.find('(') {
        None => ParsedRequest {
            command: request.to_string(),
            args: Vec::new(),
        },
        Some(open) => {
            let command = request[..open].to_string();
            let rest = &request[open + 1..];
            let args = match rest.find(')') {
                Some(close) => parse_args(&rest[..close]),
                None => Vec::new(),
            };
            ParsedRequest { command, args }
        }
    }
}

fn trim_control_chars(value: &str) -> &str {
    value.trim_matches(|ch: char| ch <= '\u{20}')
}

/// Parse the argument list between `(` and `)`. At most 20 arguments are kept.
pub fn parse_args(raw: &str) -> Vec<String> {
    let inner = trim_control_chars(raw);
    if inner.is_empty() {
        return Vec::new();
    }

    let mut args = Vec::new();
    let mut pos = 0usize;
    while args.len() < 20 && pos <= inner.len() {
        let rest = &inner[pos..];
        let comma = rest.find(',');
        let quote = rest.find('"');
        let quoted = match (quote, comma) {
            (Some(q), Some(c)) => q < c,
            (Some(_), None) => true,
            _ => false,
        };

        if quoted {
            let open = quote.expect("quoted branch has a quote");
            let after_open = &rest[open + 1..];
            let Some(close) = after_open.find('"') else {
                return Vec::new();
            };
            args.push(after_open[..close].to_string());
            let after_close = &after_open[close + 1..];
            match after_close.find(',') {
                Some(next_comma) => {
                    pos += open + 1 + close + 1 + next_comma + 1;
                }
                None => break,
            }
        } else {
            let segment = match comma {
                Some(c) => &rest[..c],
                None => rest,
            };
            let trimmed = trim_control_chars(segment);
            if trimmed.is_empty() {
                // An empty unquoted argument discards the entire argument list.
                return Vec::new();
            }
            args.push(trimmed.to_string());
            match comma {
                Some(c) => pos += c + 1,
                None => break,
            }
        }
    }
    args
}

/// Remote Control boolean: true only for `"true"` or `"1"` (ASCII case-insensitive).
pub fn parse_bool(raw: &str) -> bool {
    raw.eq_ignore_ascii_case("true") || raw == "1"
}

/// Delphi `Val`-style 32-bit decimal parser: optional sign and digit prefix,
/// trailing text ignored, `0` when no digits are present.
pub fn parse_integer(raw: &str) -> i32 {
    let bytes = raw.as_bytes();
    let mut index = 0usize;
    let mut negative = false;
    if index < bytes.len() && (bytes[index] == b'+' || bytes[index] == b'-') {
        negative = bytes[index] == b'-';
        index += 1;
    }
    let digits_start = index;
    let mut value: i128 = 0;
    while index < bytes.len() && bytes[index].is_ascii_digit() {
        value = (value * 10 + i128::from(bytes[index] - b'0'))
            .min(i128::from(i32::MAX) + 1);
        index += 1;
    }
    if index == digits_start {
        return 0;
    }
    let signed = if negative { -value } else { value };
    signed.clamp(i128::from(i32::MIN), i128::from(i32::MAX)) as i32
}

/// Strict integer syntax check `[+-]?[0-9]+` used by `DoSeekMs`.
pub fn parse_strict_integer(raw: &str) -> Option<i32> {
    let bytes = raw.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let start = usize::from(bytes[0] == b'+' || bytes[0] == b'-');
    if start >= bytes.len() || !bytes[start..].iter().all(u8::is_ascii_digit) {
        return None;
    }
    raw.parse::<i32>().ok()
}

/// Decode raw pipe request bytes: truncate at the first NUL and convert from
/// the process ANSI code page (CP_ACP) to UTF-8 on Windows.
pub fn decode_request_bytes(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&byte| byte == 0).unwrap_or(bytes.len());
    let truncated = &bytes[..end];
    #[cfg(windows)]
    {
        if let Some(utf16) = ansi_to_utf16(truncated) {
            return String::from_utf16_lossy(&utf16);
        }
    }
    String::from_utf8_lossy(truncated).into_owned()
}

#[cfg(windows)]
fn ansi_to_utf16(bytes: &[u8]) -> Option<Vec<u16>> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MultiByteToWideChar(
            code_page: u32,
            flags: u32,
            multi_byte_str: *const u8,
            cb_multi_byte: i32,
            wide_char_str: *mut u16,
            cch_wide_char: i32,
        ) -> i32;
    }
    if bytes.is_empty() {
        return Some(Vec::new());
    }
    let len = bytes.len().try_into().ok()?;
    let required = unsafe { MultiByteToWideChar(0, 0, bytes.as_ptr(), len, std::ptr::null_mut(), 0) };
    if required <= 0 {
        return None;
    }
    let mut buffer = vec![0u16; required as usize];
    let written = unsafe {
        MultiByteToWideChar(
            0,
            0,
            bytes.as_ptr(),
            len,
            buffer.as_mut_ptr(),
            required,
        )
    };
    if written <= 0 {
        return None;
    }
    buffer.truncate(written as usize);
    Some(buffer)
}

/// Handle one raw UTF-8/ANSI pipe message and produce the UTF-8 response bytes.
pub fn handle_request_bytes(state: &mut DaemonState, request: &[u8]) -> Vec<u8> {
    let decoded = decode_request_bytes(request);
    handle_request(state, &decoded).into_bytes()
}

/// Handle one Remote Control request from the normal pipe path.
pub fn handle_request(state: &mut DaemonState, request: &str) -> String {
    handle_request_mode(state, request, false)
}

/// Handle one request through the `-rc` CLI path (applies CLI gating).
pub fn handle_cli_request(state: &mut DaemonState, request: &str) -> String {
    handle_request_mode(state, request, true)
}

fn handle_request_mode(state: &mut DaemonState, request: &str, from_cli: bool) -> String {
    let parsed = parse_request(request);
    let command = parsed.command.to_ascii_lowercase();
    let args = parsed.args;

    if !KNOWN_COMMANDS.contains(&command.as_str()) {
        return R404_COMMAND_NOT_FOUND.to_string();
    }
    if from_cli && !CLI_ALLOWED.contains(&command.as_str()) {
        return R403_CLI.to_string();
    }

    match command.as_str() {
        // --- Playback and recording ----------------------------------------------------
        "doplaysound" => {
            if args.len() != 1 && args.len() != 3 {
                return R400_EXPECTS_1_OR_3.to_string();
            }
            let routing = if args.len() == 3 {
                match parse_routing_pair(&args[1], &args[2]) {
                    Some(routing) => routing,
                    None => return R400.to_string(),
                }
            } else {
                RoutingTarget::MicAndSpeakers
            };
            let index = parse_integer(&args[0]);
            if state.play_sound_index(index, Some(routing)) {
                R200.to_string()
            } else {
                "R-204".to_string()
            }
        }
        "doplaysoundfromcategory" => {
            if args.len() != 2 && args.len() != 4 {
                return R400_EXPECTS_2_OR_4.to_string();
            }
            let routing = if args.len() == 4 {
                match parse_routing_pair(&args[2], &args[3]) {
                    Some(routing) => routing,
                    None => return R400.to_string(),
                }
            } else {
                RoutingTarget::MicAndSpeakers
            };
            let category_index = parse_integer(&args[0]);
            let sound_index = parse_integer(&args[1]);
            match state.play_from_category(category_index, sound_index, Some(routing)) {
                Ok(()) => R200.to_string(),
                Err(PlayError::CategoryNotFound) => R204_CATEGORY_NOT_FOUND.to_string(),
                Err(PlayError::OutOfRange | PlayError::Empty) => "R-204".to_string(),
            }
        }
        "doplayrandomsound" => {
            if !args.is_empty() && args.len() != 2 {
                return R400_EXPECTS_0_OR_2.to_string();
            }
            let routing = if args.len() == 2 {
                match parse_routing_pair(&args[0], &args[1]) {
                    Some(routing) => routing,
                    None => return R400.to_string(),
                }
            } else {
                RoutingTarget::MicAndSpeakers
            };
            match state.play_random(None, Some(routing)) {
                Ok(()) => R200.to_string(),
                Err(PlayError::CategoryNotFound) => R204_CATEGORY_NOT_FOUND.to_string(),
                Err(PlayError::OutOfRange | PlayError::Empty) => "R-204".to_string(),
            }
        }
        "doplayrandomsoundfromcategory" => {
            if args.len() != 1 && args.len() != 3 {
                return R400_EXPECTS_1_OR_3.to_string();
            }
            let routing = if args.len() == 3 {
                match parse_routing_pair(&args[1], &args[2]) {
                    Some(routing) => routing,
                    None => return R400.to_string(),
                }
            } else {
                RoutingTarget::MicAndSpeakers
            };
            let category_index = parse_integer(&args[0]);
            match state.play_random(Some(category_index), Some(routing)) {
                Ok(()) => R200.to_string(),
                Err(PlayError::CategoryNotFound) => R204_CATEGORY_NOT_FOUND.to_string(),
                Err(PlayError::OutOfRange | PlayError::Empty) => "R-204".to_string(),
            }
        }
        "dotogglepause" => {
            state.toggle_pause();
            R200.to_string()
        }
        "dotogglemute" => {
            let muted = !state.mic_muted;
            state.set_mic_muted(muted);
            R200.to_string()
        }
        "dostopsound" => {
            state.stop_playback();
            R200.to_string()
        }
        "doplayprevioussound" => {
            state.play_relative(-1);
            R200.to_string()
        }
        "doplaynextsound" => {
            state.play_relative(1);
            R200.to_string()
        }
        "doplayselectedsound" => {
            state.play_selected();
            R200.to_string()
        }
        "doplaycurrentsoundagain" => {
            state.play_current_again();
            R200.to_string()
        }
        "doplaypreviouslyplayedsound" => {
            state.play_previously_played();
            R200.to_string()
        }
        "dojumpms" => {
            if args.len() != 1 {
                return R400_EXPECTS_1.to_string();
            }
            let delta = parse_integer(&args[0]);
            if delta != 0 {
                state.jump_by_ms(delta);
            }
            R200.to_string()
        }
        "doseekms" => {
            if args.len() != 1 {
                return R400_EXPECTS_1.to_string();
            }
            let Some(ms) = parse_strict_integer(&args[0]) else {
                return R400_NOT_A_NUMBER.to_string();
            };
            state.seek_to_ms(ms);
            R200.to_string()
        }
        "dostartrecording" => {
            if !state.recorder.is_recording() {
                let _ = state.start_recording(RecordingSource::Microphone, None);
            }
            R200.to_string()
        }
        "dostartrecordingspeakers" => match state.recorder.active_source() {
            Some(RecordingSource::Speakers) => R200.to_string(),
            Some(RecordingSource::Microphone | RecordingSource::Both) => {
                R409_RECORDING_MIC.to_string()
            }
            None => match state.start_recording(RecordingSource::Speakers, None) {
                Ok(()) => R200.to_string(),
                Err(_) => R500.to_string(),
            },
        },
        "dostartrecordingmicrophone" => match state.recorder.active_source() {
            Some(RecordingSource::Microphone) => R200.to_string(),
            Some(RecordingSource::Speakers | RecordingSource::Both) => {
                R409_RECORDING_SPEAKERS.to_string()
            }
            None => match state.start_recording(RecordingSource::Microphone, None) {
                Ok(()) => R200.to_string(),
                Err(_) => R500.to_string(),
            },
        },
        "dostoprecording" => {
            if state.recorder.is_recording() {
                let _ = state.stop_recording(None, None, false, None);
            }
            R200.to_string()
        }

        // --- Search, selection, navigation, and editing --------------------------------
        "dosearch" => {
            if args.len() != 1 {
                return R400_EXPECTS_1.to_string();
            }
            if args[0].is_empty() {
                state.search_query.clear();
            } else {
                state.search_query = args[0].clone();
            }
            R200.to_string()
        }
        "doresetsearch" => {
            state.search_query.clear();
            R200.to_string()
        }
        "doselectprevioushit" => {
            state.select_relative_hit(-1);
            R200.to_string()
        }
        "doselectnexthit" => {
            state.select_relative_hit(1);
            R200.to_string()
        }
        "doselectindex" => {
            if args.len() != 1 {
                return R400_EXPECTS_1.to_string();
            }
            let index = parse_integer(&args[0]);
            if state.select_sound_index(index) {
                R200.to_string()
            } else {
                "R-204".to_string()
            }
        }
        "doselectcategory" => {
            if args.len() != 1 {
                return R400_EXPECTS_1.to_string();
            }
            let index = parse_integer(&args[0]);
            if state.select_category(index) {
                R200.to_string()
            } else {
                R204_CATEGORY_NOT_FOUND.to_string()
            }
        }
        "doselectpreviouscategory" => {
            state.select_relative_category(-1);
            R200.to_string()
        }
        "doselectnextcategory" => {
            state.select_relative_category(1);
            R200.to_string()
        }
        "doscrollby" | "doscrollto" => {
            if args.len() != 1 {
                return R400_EXPECTS_1.to_string();
            }
            // Dispatches a UI scroll action only; parsed for validation parity.
            let _ = parse_integer(&args[0]);
            R200.to_string()
        }
        "doundo" | "doredo" | "dosavesoundlist" => R200.to_string(),
        "doaddcategory" => {
            if args.len() != 2 {
                return R400_EXPECTS_2.to_string();
            }
            let name = args[0].clone();
            if name.is_empty() {
                return R400_EMPTY_CATEGORY.to_string();
            }
            let parent_index = parse_integer(&args[1]);
            match state.add_category(name, parent_index) {
                Ok(_) => R200.to_string(),
                Err(AddCategoryError::AllSounds) => R204_ADD_TO_ALL_SOUNDS.to_string(),
            }
        }
        "doaddsound" => {
            if args.is_empty() {
                return R400_EXPECTS_1_2_OR_3.to_string();
            }
            if state.is_trial {
                return R403_TRIAL.to_string();
            }
            let path = PathBuf::from(&args[0]);
            if !path.is_file() {
                return R204_FILE_MISSING.to_string();
            }
            let (category_index, position) = match args.len() {
                1 => (state.selected_category, None),
                2 => (state.selected_category, Some(parse_integer(&args[1]))),
                3 => {
                    let category_index = parse_integer(&args[1]);
                    if state.resolve_category(category_index).is_none() {
                        return R204_CATEGORY_NOT_FOUND.to_string();
                    }
                    let position = parse_integer(&args[2]);
                    (category_index, Some(position))
                }
                // Spec quirk: 4+ arguments fall through to the 1-arg append path.
                _ => (state.selected_category, None),
            };
            match state.insert_sound(path, category_index, position) {
                Ok(_) => R200.to_string(),
                Err(AddSoundError::CategoryNotFound) => R204_CATEGORY_NOT_FOUND.to_string(),
            }
        }
        "doremoveselectedentries" => {
            if args.len() > 1 {
                return R400_EXPECTS_0_OR_1.to_string();
            }
            if state.is_trial {
                return R403_TRIAL.to_string();
            }
            let _flag = args.first().is_some_and(|arg| parse_bool(arg));
            state.remove_selected_sound();
            R200.to_string()
        }
        "doremovecategory" => {
            if args.len() != 1 {
                return R400_EXPECTS_1.to_string();
            }
            let index = parse_integer(&args[0]);
            match state.remove_category(index) {
                Ok(()) => R200.to_string(),
                Err(RemoveCategoryError::NotFound) => R204_CATEGORY_NOT_FOUND.to_string(),
                Err(RemoveCategoryError::AllSounds) => R204_REMOVE_ALL_SOUNDS.to_string(),
            }
        }

        // --- Getters -------------------------------------------------------------------
        "getsoundlist" => {
            if args.len() > 2 {
                return R400_EXPECTS_0_1_OR_2.to_string();
            }
            let start = args.first().map_or(0, |arg| parse_integer(arg));
            let end = args.get(1).map_or(i32::MAX, |arg| parse_integer(arg));
            if end < start || end == 0 {
                return "R-204".to_string();
            }
            let count = state.sounds.len() as i32;
            let lower = start.max(1);
            let upper = end.min(count);
            let selected: Vec<&SoundEntry> = if lower > upper {
                Vec::new()
            } else {
                (lower..=upper)
                    .filter_map(|index| state.sounds.get((index - 1) as usize))
                    .collect()
            };
            build_soundlist_document(&selected)
        }
        "getsoundfilecount" => state.sounds.len().to_string(),
        "getcategories" => {
            if args.len() != 2 {
                return R400_EXPECTS_2.to_string();
            }
            let include_sounds = parse_bool(&args[0]);
            let include_meta = parse_bool(&args[1]);
            let mut roots = vec![ALL_SOUNDS_CATEGORY_INDEX];
            roots.extend(state.top_level_category_indices());
            build_categories_document(state, &roots, include_sounds, include_meta)
        }
        "getcategory" => {
            if args.len() != 3 {
                return R400_EXPECTS_3.to_string();
            }
            let index = parse_integer(&args[0]);
            if state.resolve_category(index).is_none() {
                return R204_CATEGORY_NOT_FOUND.to_string();
            }
            let include_sounds = parse_bool(&args[1]);
            let include_meta = parse_bool(&args[2]);
            build_categories_document(state, &[index], include_sounds, include_meta)
        }
        "getplaybackpositioninms" => state.playback.position_ms.to_string(),
        "getplaybackdurationinms" => state.playback.duration_ms.to_string(),
        "getrecordingpeak" => state.recording_peak_soundpad().to_string(),
        "getrecordingpositioninms" => state.recording_position_ms().to_string(),
        "gettitletext" => "DeckPad".to_string(),
        "getstatusbartext" => " ".to_string(),
        "getplaystatus" => state.playback.status.as_str().to_string(),
        "getversion" => "4.0.35".to_string(),
        "getremotecontrolversion" => "1.1.2".to_string(),
        "getvolume" => state.master_volume.to_string(),
        "isalive" => R200.to_string(),
        "ismuted" => {
            if state.mic_muted {
                "1".to_string()
            } else {
                "0".to_string()
            }
        }
        "istrial" => {
            if state.is_trial {
                "1".to_string()
            } else {
                "0".to_string()
            }
        }
        "setvolume" => {
            if args.len() != 1 {
                return R400_EXPECTS_1.to_string();
            }
            let volume = parse_integer(&args[0]);
            if !(0..=100).contains(&volume) {
                return R400_VOLUME_RANGE.to_string();
            }
            state.set_master_volume_percent(volume);
            R200.to_string()
        }
        _ => R404_COMMAND_NOT_FOUND.to_string(),
    }
}

fn parse_routing_pair(speakers: &str, mic: &str) -> Option<RoutingTarget> {
    let speakers = parse_bool(speakers);
    let mic = parse_bool(mic);
    if !speakers && !mic {
        return None;
    }
    Some(match (speakers, mic) {
        (true, true) => RoutingTarget::MicAndSpeakers,
        (true, false) => RoutingTarget::SpeakersOnly,
        (false, true) => RoutingTarget::MicOnly,
        (false, false) => unreachable!("both-false rejected above"),
    })
}

// --- XML serialization ------------------------------------------------------------------

const XML_DECLARATION: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n";

fn escape_attr(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\r' => escaped.push_str("&#xD;"),
            '\t' => escaped.push_str("&#x9;"),
            '\n' => escaped.push_str("&#xA;"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn push_attr(attrs: &mut String, name: &str, value: &str) {
    attrs.push(' ');
    attrs.push_str(name);
    attrs.push_str("=\"");
    attrs.push_str(&escape_attr(value));
    attrs.push('"');
}

fn format_duration(duration_ms: Option<u64>) -> String {
    let total_seconds = duration_ms.unwrap_or(0) / 1000;
    format!("{}:{:02}", total_seconds / 60, total_seconds % 60)
}

fn hotkey_num_code(hotkey: &str) -> i32 {
    match hotkey.chars().last() {
        Some(ch) if ch.is_ascii_alphabetic() => i32::from(ch.to_ascii_uppercase() as u8),
        Some(ch) if ch.is_ascii_digit() => i32::from(ch as u8),
        _ => 0,
    }
}

fn render_sound(sound: &SoundEntry, depth: usize) -> String {
    let mut attrs = String::new();
    push_attr(&mut attrs, "index", &sound.index.to_string());
    push_attr(&mut attrs, "url", &sound.path.to_string_lossy());
    push_attr(&mut attrs, "artist", "");
    push_attr(&mut attrs, "title", &sound.title);
    push_attr(&mut attrs, "duration", &format_duration(sound.duration_ms));
    push_attr(&mut attrs, "addedOn", "");
    push_attr(&mut attrs, "lastPlayedOn", "");
    push_attr(&mut attrs, "playCount", "0");
    if let Some(hotkey) = sound.hotkey.as_deref().filter(|value| !value.is_empty()) {
        push_attr(&mut attrs, "hotkeyNumCode", &hotkey_num_code(hotkey).to_string());
        push_attr(&mut attrs, "hotkey", hotkey);
    }
    push_attr(&mut attrs, "tag", "");
    format!("{}<Sound{}/>\n", "  ".repeat(depth), attrs)
}

fn build_soundlist_document(sounds: &[&SoundEntry]) -> String {
    let mut out = String::from(XML_DECLARATION);
    if sounds.is_empty() {
        out.push_str("<Soundlist/>\n");
        return out;
    }
    out.push_str("<Soundlist>\n");
    for sound in sounds {
        out.push_str(&render_sound(sound, 1));
    }
    out.push_str("</Soundlist>\n");
    out
}

fn render_category(
    state: &DaemonState,
    index: i32,
    depth: usize,
    include_sounds: bool,
    include_meta: bool,
    out: &mut String,
) {
    let indent = "  ".repeat(depth);
    let is_all_sounds = index == ALL_SOUNDS_CATEGORY_INDEX;
    let category = if is_all_sounds {
        None
    } else {
        match state.category_at_index(index) {
            Some(category) => Some(category),
            None => return,
        }
    };

    let name = match category {
        Some(category) => category.name.clone(),
        None => "All sounds".to_string(),
    };
    let mut attrs = String::new();
    push_attr(&mut attrs, "index", &index.to_string());
    if is_all_sounds {
        push_attr(&mut attrs, "type", "1");
    }
    push_attr(&mut attrs, "name", &name);
    if include_meta {
        // Fallback per spec for non-built-in categories: the category ID string.
        push_attr(&mut attrs, "icon", &index.to_string());
    }
    if is_all_sounds {
        push_attr(&mut attrs, "hidden", "true");
    }

    let sound_positions: Vec<usize> = if include_sounds && !is_all_sounds {
        state.sounds_in_category(index).unwrap_or_default()
    } else {
        Vec::new()
    };
    let child_indices: Vec<i32> = match category {
        Some(category) => state.child_category_indices(category.id),
        None => Vec::new(),
    };

    if sound_positions.is_empty() && child_indices.is_empty() {
        out.push_str(&format!("{indent}<Category{attrs}/>\n"));
        return;
    }

    out.push_str(&format!("{indent}<Category{attrs}>\n"));
    for position in sound_positions {
        if let Some(sound) = state.sounds.get(position) {
            out.push_str(&render_sound(sound, depth + 1));
        }
    }
    for child_index in child_indices {
        render_category(
            state,
            child_index,
            depth + 1,
            include_sounds,
            include_meta,
            out,
        );
    }
    out.push_str(&format!("{indent}</Category>\n"));
}

fn build_categories_document(
    state: &DaemonState,
    root_indices: &[i32],
    include_sounds: bool,
    include_meta: bool,
) -> String {
    let mut out = String::from(XML_DECLARATION);
    if root_indices.is_empty() {
        out.push_str("<Categories/>\n");
        return out;
    }
    out.push_str("<Categories>\n");
    for &index in root_indices {
        render_category(state, index, 1, include_sounds, include_meta, &mut out);
    }
    out.push_str("</Categories>\n");
    out
}

// --- Connection loops -------------------------------------------------------------------

/// Serve persistent Remote Control requests over an already-connected stream.
///
/// On Windows the message-mode named pipe returns one message per `read`, which
/// maps directly to one request/response exchange.
pub fn handle_remote_control_connection<S: Read + Write>(
    state: &mut DaemonState,
    mut stream: S,
) -> io::Result<()> {
    let mut buffer = vec![0u8; MAX_MESSAGE_SIZE];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(len) => {
                let response = handle_request_bytes(state, &buffer[..len]);
                stream.write_all(&response)?;
                stream.flush()?;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

/// Same as [`handle_remote_control_connection`], locking shared state per request.
pub fn handle_remote_control_connection_shared<S: Read + Write>(
    state: &Mutex<DaemonState>,
    mut stream: S,
) -> io::Result<()> {
    let mut buffer = vec![0u8; MAX_MESSAGE_SIZE];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(len) => {
                let response = {
                    let mut guard = state.lock().unwrap_or_else(|poison| poison.into_inner());
                    handle_request_bytes(&mut guard, &buffer[..len])
                };
                stream.write_all(&response)?;
                stream.flush()?;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{DaemonState, PlayStatus};
    use deckpad_core::config::AppConfig;
    use deckpad_core::sound::{Category, CategoryId, SoundEdit, SoundEntry, SoundId};
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn category(name: &str, parent_id: Option<CategoryId>) -> Category {
        Category {
            id: CategoryId::new(),
            name: name.to_string(),
            parent_id,
        }
    }

    fn sound(
        index: u32,
        title: &str,
        category_id: Option<CategoryId>,
        hotkey: Option<&str>,
    ) -> SoundEntry {
        SoundEntry {
            id: SoundId::new(),
            index,
            title: title.to_string(),
            path: PathBuf::from(format!(r"C:\Sounds\{title}.mp3")),
            duration_ms: Some(221_000),
            hotkey: hotkey.map(str::to_string),
            category_id,
            edit: SoundEdit::default(),
        }
    }

    fn fixture() -> DaemonState {
        let cat = category("Example Category", None);
        let cat_id = cat.id;
        DaemonState::with_library(
            AppConfig::default(),
            vec![
                sound(1, "Airhorn", Some(cat_id), Some("A")),
                sound(2, "Ding & <Bell>", None, None),
            ],
            vec![cat],
        )
    }

    fn request(state: &mut DaemonState, raw: &str) -> String {
        handle_request(state, raw)
    }

    fn temp_file(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "deckpad-daemon-{name}-{}-{nanos}.wav",
            std::process::id()
        ));
        std::fs::write(&path, b"RIFF").unwrap();
        path
    }

    #[test]
    fn parser_handles_whitespace_quotes_and_missing_parens() {
        let req = parse_request("GetCategories( true , false )");
        assert_eq!(req.command, "GetCategories");
        assert_eq!(req.args, vec!["true", "false"]);

        let req = parse_request("GetCategories(\" true \",false)");
        assert_eq!(req.args, vec![" true ", "false"]);

        let req = parse_request("GetCategories(\"false,true\",false)");
        assert_eq!(req.args, vec!["false,true", "false"]);

        let req = parse_request("GetCategories(\"\",false)");
        assert_eq!(req.args, vec!["", "false"]);

        let req = parse_request("GetCategories(,)");
        assert!(req.args.is_empty());
        let req = parse_request("GetCategories(,false)");
        assert!(req.args.is_empty());
        let req = parse_request("GetCategories(true,false,)");
        assert!(req.args.is_empty());
        let req = parse_request("GetCategories(false,false");
        assert!(req.args.is_empty());
        let req = parse_request("GetCategories(\"false,false)");
        assert!(req.args.is_empty());

        let req = parse_request("GetSoundlist(1,1)junk");
        assert_eq!(req.args, vec!["1", "1"]);
        let req = parse_request("GetSoundlist (1,1)");
        assert_eq!(req.command, "GetSoundlist ");
        let req = parse_request("IsAlive");
        assert_eq!(req.command, "IsAlive");
        assert!(req.args.is_empty());

        let req = parse_request("GetCategories(x\"false\",false)");
        assert_eq!(req.args, vec!["false", "false"]);
        let req = parse_request("GetCategories(\"a\"junk,b)");
        assert_eq!(req.args, vec!["a", "b"]);
    }

    #[test]
    fn parser_caps_arguments_at_twenty() {
        let raw = (0..25).map(|i| i.to_string()).collect::<Vec<_>>().join(",");
        let req = parse_request(&format!("Cmd({raw})"));
        assert_eq!(req.args.len(), 20);
        assert_eq!(req.args[19], "19");
    }

    #[test]
    fn argument_scalar_parsers_match_spec() {
        assert!(parse_bool("true"));
        assert!(parse_bool("TRUE"));
        assert!(parse_bool("True"));
        assert!(parse_bool("1"));
        assert!(!parse_bool("false"));
        assert!(!parse_bool("0"));
        assert!(!parse_bool("yes"));
        assert!(!parse_bool(" true "));

        assert_eq!(parse_integer("1.5x"), 1);
        assert_eq!(parse_integer("101abc"), 101);
        assert_eq!(parse_integer("abc"), 0);
        assert_eq!(parse_integer("-12xyz"), -12);
        assert_eq!(parse_integer("+7"), 7);
        assert_eq!(parse_integer("-"), 0);
        assert_eq!(parse_integer(" 5"), 0);
        assert_eq!(parse_integer("99999999999999999999"), i32::MAX);

        assert_eq!(parse_strict_integer("+5"), Some(5));
        assert_eq!(parse_strict_integer("-12"), Some(-12));
        assert_eq!(parse_strict_integer("0"), Some(0));
        assert_eq!(parse_strict_integer(" 5"), None);
        assert_eq!(parse_strict_integer("1a"), None);
        assert_eq!(parse_strict_integer("+"), None);
        assert_eq!(parse_strict_integer("1.5"), None);
        assert_eq!(parse_strict_integer("999999999999"), None);
    }

    #[test]
    fn simple_getters_and_alive_match_live_probes() {
        let mut state = fixture();
        for raw in ["IsAlive()", "isalive()", "IsAlive(1)", "IsAlive(\"x,y\")"] {
            assert_eq!(request(&mut state, raw), "R-200");
        }
        assert_eq!(request(&mut state, "GetVersion()"), "4.0.35");
        assert_eq!(request(&mut state, "GetVersion"), "4.0.35");
        assert_eq!(request(&mut state, "GetRemoteControlVersion()"), "1.1.2");
        assert_eq!(request(&mut state, "GetPlayStatus()"), "STOPPED");
        assert_eq!(request(&mut state, "GetSoundFileCount()"), "2");
        assert_eq!(request(&mut state, "GetVolume()"), "100");
        assert_eq!(request(&mut state, "IsMuted()"), "0");
        assert_eq!(request(&mut state, "IsTrial()"), "0");
        assert_eq!(request(&mut state, "GetPlaybackPositionInMs()"), "0");
        assert_eq!(request(&mut state, "GetPlaybackDurationInMs()"), "0");
        assert_eq!(request(&mut state, "GetRecordingPositionInMs()"), "0");
        assert_eq!(request(&mut state, "GetRecordingPeak()"), "0");
        assert_eq!(request(&mut state, "GetTitleText()"), "DeckPad");
        assert_eq!(request(&mut state, "GetStatusBarText()"), " ");

        for raw in ["Nope()", "Nope", "()", "GetSoundlist (1,1)"] {
            assert_eq!(request(&mut state, raw), "R-404: Command not found.");
        }
    }

    #[test]
    fn cli_mode_gates_non_cli_commands_only() {
        let mut state = fixture();
        assert_eq!(handle_cli_request(&mut state, "IsAlive()"), R403_CLI);
        assert_eq!(handle_cli_request(&mut state, "Nope()"), R404_COMMAND_NOT_FOUND);
        assert_eq!(handle_cli_request(&mut state, "DoStopSound()"), "R-200");
        assert_eq!(
            handle_cli_request(&mut state, "DoPlaySound(1)"),
            "R-200"
        );
        assert_eq!(state.playback.status, PlayStatus::Playing);
    }

    #[test]
    fn soundlist_serialization_and_ranges() {
        let mut state = fixture();
        let xml = request(&mut state, "GetSoundlist(1,1)");
        let expected = concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<Soundlist>\n",
            "  <Sound index=\"1\" url=\"C:\\Sounds\\Airhorn.mp3\" artist=\"\" title=\"Airhorn\" duration=\"3:41\" addedOn=\"\" lastPlayedOn=\"\" playCount=\"0\" hotkeyNumCode=\"65\" hotkey=\"A\" tag=\"\"/>\n",
            "</Soundlist>\n"
        );
        assert_eq!(xml, expected);

        let escaped = request(&mut state, "GetSoundlist(2,2)");
        assert!(escaped.contains("title=\"Ding &amp; &lt;Bell&gt;\""));
        assert!(escaped.contains("url=\"C:\\Sounds\\Ding &amp; &lt;Bell&gt;.mp3\""));

        let all = request(&mut state, "GetSoundlist()");
        assert_eq!(all.matches("<Sound ").count(), 2);

        let empty_range = request(&mut state, "GetSoundlist(389,389)");
        assert_eq!(
            empty_range,
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Soundlist/>\n"
        );
        assert_eq!(request(&mut state, "GetSoundlist(0,0)"), "R-204");
        assert_eq!(request(&mut state, "GetSoundlist(2,1)"), "R-204");
        assert_eq!(
            request(&mut state, "GetSoundlist(1,1,1)"),
            "R-400: Expects 0, 1 or 2 params."
        );
    }

    #[test]
    fn categories_xml_matches_schema_and_flags() {
        let cat = category("Parent", None);
        let parent_id = cat.id;
        let child = category("Child & <Nested>", Some(parent_id));
        let state_cat_id = parent_id;
        let mut state = DaemonState::with_library(
            AppConfig::default(),
            vec![
                sound(1, "Airhorn", Some(state_cat_id), Some("A")),
                sound(2, "Other", None, None),
            ],
            vec![cat, child],
        );

        let plain = request(&mut state, "GetCategories(false,false)");
        let expected = concat!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
            "<Categories>\n",
            "  <Category index=\"1\" type=\"1\" name=\"All sounds\" hidden=\"true\"/>\n",
            "  <Category index=\"2\" name=\"Parent\">\n",
            "    <Category index=\"3\" name=\"Child &amp; &lt;Nested&gt;\"/>\n",
            "  </Category>\n",
            "</Categories>\n"
        );
        assert_eq!(plain, expected);

        let quoted = request(&mut state, "GetCategories(\" true \",false)");
        assert_eq!(quoted, plain);

        let meta = request(&mut state, "GetCategories(false,true)");
        assert!(meta.contains(
            "<Category index=\"1\" type=\"1\" name=\"All sounds\" icon=\"1\" hidden=\"true\"/>"
        ));
        assert!(meta.contains("<Category index=\"2\" name=\"Parent\" icon=\"2\">"));

        let with_sounds = request(&mut state, "GetCategories(true,false)");
        assert!(with_sounds.contains("    <Sound index=\"1\""));
        // All-sounds never emits sound children; uncategorized "Other" is not in a normal category.
        assert_eq!(with_sounds.matches("<Sound ").count(), 1);

        let one = request(&mut state, "GetCategory(2,true,false)");
        assert!(one.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Categories>\n"));
        assert!(one.contains("  <Category index=\"2\" name=\"Parent\">\n"));
        assert!(one.contains("    <Sound index=\"1\""));
        assert!(one.contains("    <Category index=\"3\" name=\"Child &amp; &lt;Nested&gt;\"/>"));
        assert!(one.ends_with("  </Category>\n</Categories>\n"));

        let all_only = request(&mut state, "GetCategory(1,false,false)");
        assert_eq!(
            all_only,
            concat!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n",
                "<Categories>\n",
                "  <Category index=\"1\" type=\"1\" name=\"All sounds\" hidden=\"true\"/>\n",
                "</Categories>\n"
            )
        );

        assert_eq!(
            request(&mut state, "GetCategories(false)"),
            "R-400: Expects 2 params."
        );
        assert_eq!(
            request(&mut state, "GetCategories()"),
            "R-400: Expects 2 params."
        );
        assert_eq!(
            request(&mut state, "GetCategories(false,false,false)"),
            "R-400: Expects 2 params."
        );
        assert_eq!(
            request(&mut state, "GetCategory(1,false,false,0)"),
            "R-400: Expects 3 params."
        );
        assert_eq!(
            request(&mut state, "GetCategory(999,false,false)"),
            "R-204: Category not found."
        );
    }

    #[test]
    fn playback_commands_and_errors() {
        let mut state = fixture();
        assert_eq!(request(&mut state, "DoPlaySound(99999)"), "R-204");
        assert_eq!(request(&mut state, "DoPlaySound(0)"), "R-204");
        assert_eq!(request(&mut state, "DoPlaySound(abc)"), "R-204");
        assert_eq!(request(&mut state, "DoPlaySound(1,false,false)"), "R-400");
        assert_eq!(
            request(&mut state, "DoPlaySound(99999,true)"),
            "R-400: Expects 1 or 3 params."
        );
        assert_eq!(request(&mut state, "DoPlaySound(1.5x)"), "R-200");
        assert_eq!(request(&mut state, "GetPlayStatus()"), "PLAYING");
        assert_eq!(request(&mut state, "GetPlaybackDurationInMs()"), "221000");

        assert_eq!(request(&mut state, "DoTogglePause()"), "R-200");
        assert_eq!(request(&mut state, "GetPlayStatus()"), "PAUSED");
        assert_eq!(request(&mut state, "DoTogglePause(ignored,args)"), "R-200");
        assert_eq!(request(&mut state, "GetPlayStatus()"), "PLAYING");

        assert_eq!(request(&mut state, "DoSeekMs(5000)"), "R-200");
        assert_eq!(request(&mut state, "GetPlaybackPositionInMs()"), "5000");
        assert_eq!(request(&mut state, "DoJumpMs(-1000)"), "R-200");
        assert_eq!(request(&mut state, "GetPlaybackPositionInMs()"), "4000");
        assert_eq!(request(&mut state, "DoJumpMs(0)"), "R-200");
        assert_eq!(request(&mut state, "DoJumpMs(abc)"), "R-200");
        assert_eq!(request(&mut state, "GetPlaybackPositionInMs()"), "4000");

        for raw in [
            "DoSeekMs(abc)",
            "DoSeekMs(\" 5\")",
            "DoSeekMs(1a)",
            "DoSeekMs(+)",
        ] {
            assert_eq!(request(&mut state, raw), "R-400: Expects param to be a number.");
        }
        assert_eq!(request(&mut state, "DoSeekMs()"), "R-400: Expects 1 param.");
        assert_eq!(request(&mut state, "DoJumpMs()"), "R-400: Expects 1 param.");

        assert_eq!(request(&mut state, "DoStopSound()"), "R-200");
        assert_eq!(request(&mut state, "GetPlayStatus()"), "STOPPED");
        assert_eq!(request(&mut state, "GetPlaybackPositionInMs()"), "0");

        assert_eq!(request(&mut state, "DoPlaySoundFromCategory(2,1)"), "R-200");
        assert_eq!(request(&mut state, "DoPlaySoundFromCategory(2,999)"), "R-204");
        assert_eq!(
            request(&mut state, "DoPlaySoundFromCategory(999,1)"),
            "R-204: Category not found."
        );
        assert_eq!(
            request(&mut state, "DoPlaySoundFromCategory(1)"),
            "R-400: Expects 2 or 4 params."
        );
        assert_eq!(
            request(&mut state, "DoPlaySoundFromCategory(999,1,true)"),
            "R-400: Expects 2 or 4 params."
        );
        assert_eq!(
            request(&mut state, "DoPlaySoundFromCategory(2,1,false,false)"),
            "R-400"
        );

        // -1 resolves the currently selected category.
        assert_eq!(request(&mut state, "DoSelectCategory(2)"), "R-200");
        assert_eq!(request(&mut state, "DoPlaySoundFromCategory(-1,1)"), "R-200");
        assert_eq!(request(&mut state, "DoPlayRandomSoundFromCategory(-1)"), "R-200");
        assert_eq!(request(&mut state, "DoPlayRandomSound()"), "R-200");
        assert_eq!(request(&mut state, "DoPlayRandomSound(true,false)"), "R-200");
        assert_eq!(request(&mut state, "DoPlayRandomSound(true)"), "R-400: Expects 0 or 2 params.");
        assert_eq!(request(&mut state, "DoPlayRandomSound(false,false)"), "R-400");
        assert_eq!(
            request(&mut state, "DoPlayRandomSoundFromCategory(999,true)"),
            "R-400: Expects 1 or 3 params."
        );
        assert_eq!(request(&mut state, "DoPlayRandomSoundFromCategory(999)"), "R-204: Category not found.");
    }

    #[test]
    fn volume_and_mute_commands() {
        let mut state = fixture();
        for raw in [
            "SetVolume(101)",
            "SetVolume(-1)",
            "SetVolume(101.5)",
            "SetVolume(\"101abc\")",
        ] {
            assert_eq!(request(&mut state, raw), "R-400: Volume must be between 0 and 100.");
        }
        assert_eq!(request(&mut state, "SetVolume()"), "R-400: Expects 1 param.");
        assert_eq!(request(&mut state, "SetVolume(42)"), "R-200");
        assert_eq!(request(&mut state, "GetVolume()"), "42");
        assert_eq!(request(&mut state, "SetVolume(0)"), "R-200");
        assert_eq!(request(&mut state, "GetVolume()"), "0");

        assert_eq!(request(&mut state, "DoToggleMute()"), "R-200");
        assert_eq!(request(&mut state, "IsMuted()"), "1");
        assert_eq!(request(&mut state, "DoToggleMute(anything)"), "R-200");
        assert_eq!(request(&mut state, "IsMuted()"), "0");
    }

    #[test]
    fn search_selection_and_navigation_commands() {
        let mut state = fixture();
        assert_eq!(request(&mut state, "DoSearch()"), "R-400: Expects 1 param.");
        assert_eq!(request(&mut state, "DoSearch(\"hello world\")"), "R-200");
        assert_eq!(state.search_query, "hello world");
        assert_eq!(request(&mut state, "DoSearch(\"\")"), "R-200");
        assert_eq!(state.search_query, "");
        assert_eq!(request(&mut state, "DoResetSearch()"), "R-200");

        assert_eq!(request(&mut state, "DoSelectIndex(0)"), "R-200");
        assert_eq!(state.selected_sound_index, Some(0));
        assert_eq!(request(&mut state, "DoSelectIndex(1)"), "R-200");
        assert_eq!(state.selected_sound_index, Some(1));
        assert_eq!(request(&mut state, "DoSelectIndex(2)"), "R-204");
        assert_eq!(request(&mut state, "DoSelectIndex(-1)"), "R-204");
        assert_eq!(request(&mut state, "DoSelectIndex()"), "R-400: Expects 1 param.");
        assert_eq!(request(&mut state, "DoSelectNextHit()"), "R-200");
        assert_eq!(state.selected_sound_index, Some(1));
        assert_eq!(request(&mut state, "DoSelectPreviousHit()"), "R-200");
        assert_eq!(state.selected_sound_index, Some(0));

        assert_eq!(request(&mut state, "DoSelectCategory(2)"), "R-200");
        assert_eq!(state.selected_category, 2);
        assert_eq!(request(&mut state, "DoSelectCategory(999)"), "R-204: Category not found.");
        assert_eq!(request(&mut state, "DoSelectCategory(-1)"), "R-204: Category not found.");
        assert_eq!(request(&mut state, "DoSelectCategory()"), "R-400: Expects 1 param.");
        assert_eq!(request(&mut state, "DoSelectPreviousCategory()"), "R-200");
        assert_eq!(state.selected_category, 1);
        assert_eq!(request(&mut state, "DoSelectNextCategory()"), "R-200");
        assert_eq!(state.selected_category, 2);

        assert_eq!(request(&mut state, "DoScrollBy()"), "R-400: Expects 1 param.");
        assert_eq!(request(&mut state, "DoScrollBy(-3)"), "R-200");
        assert_eq!(request(&mut state, "DoScrollTo()"), "R-400: Expects 1 param.");
        assert_eq!(request(&mut state, "DoScrollTo(0)"), "R-200");
        assert_eq!(request(&mut state, "DoScrollTo(5)"), "R-200");
        assert_eq!(request(&mut state, "DoUndo()"), "R-200");
        assert_eq!(request(&mut state, "DoRedo(junk)"), "R-200");
        assert_eq!(request(&mut state, "DoSaveSoundlist()"), "R-200");
    }

    #[test]
    fn category_add_and_remove_commands() {
        let mut state = fixture();
        assert_eq!(
            request(&mut state, "DoAddCategory(\"\",1)"),
            "R-400: Category name must not be empty."
        );
        assert_eq!(
            request(&mut state, "DoAddCategory(a)"),
            "R-400: Expects 2 params."
        );
        assert_eq!(
            request(&mut state, "DoAddCategory(\"x\",1,2)"),
            "R-400: Expects 2 params."
        );
        assert_eq!(
            request(&mut state, "DoAddCategory(\"x\",1)"),
            "R-204: Can't add categories to the all sounds category."
        );
        // Unknown parent still returns R-200 on the observed code path.
        assert_eq!(request(&mut state, "DoAddCategory(\"Top\",999)"), "R-200");
        assert_eq!(state.categories.len(), 2);
        assert_eq!(
            request(&mut state, "DoAddCategory(\"Child\",2)"),
            "R-200"
        );
        let child = state.categories.last().unwrap();
        let parent = &state.categories[0];
        assert_eq!(child.parent_id, Some(parent.id));

        assert_eq!(
            request(&mut state, "DoSelectCategory(999)"),
            "R-204: Category not found."
        );
        assert_eq!(
            request(&mut state, "DoRemoveCategory(999)"),
            "R-204: Category not found."
        );
        assert_eq!(
            request(&mut state, "DoRemoveCategory()"),
            "R-400: Expects 1 param."
        );
        assert_eq!(
            request(&mut state, "DoRemoveCategory(1)"),
            "R-204: The all sounds category cannot be removed."
        );
        assert_eq!(request(&mut state, "DoRemoveCategory(2)"), "R-200");
        assert_eq!(state.categories.len(), 2);
        assert!(state.categories.iter().all(|category| category.parent_id.is_none()));
    }

    #[test]
    fn add_and_remove_sounds() {
        let mut state = fixture();
        assert_eq!(
            request(&mut state, "DoAddSound()"),
            "R-400: Expects 1, 2 or 3 params."
        );
        let missing = std::env::temp_dir().join("deckpad-daemon-definitely-missing.wav");
        let missing_str = missing.to_string_lossy().replace('\\', "/");
        assert_eq!(
            request(&mut state, &format!("DoAddSound(\"{missing_str}\")")),
            "R-204: File does not exist."
        );
        assert_eq!(
            request(
                &mut state,
                &format!("DoAddSound(\"{missing_str}\",1,2,3)")
            ),
            "R-204: File does not exist."
        );

        let path = temp_file("add");
        let path_str = path.to_string_lossy().replace('\\', "/");
        assert_eq!(
            request(
                &mut state,
                &format!("DoAddSound(\"{path_str}\",999,1)")
            ),
            "R-204: Category not found."
        );
        assert_eq!(
            request(&mut state, &format!("DoAddSound(\"{path_str}\")")),
            "R-200"
        );
        assert_eq!(state.sounds.len(), 3);
        assert_eq!(request(&mut state, "GetSoundFileCount()"), "3");

        assert_eq!(
            request(&mut state, &format!("DoAddSound(\"{path_str}\",2,1,2,3)")),
            "R-200"
        );
        assert_eq!(state.sounds.len(), 4);

        assert_eq!(
            request(&mut state, "DoRemoveSelectedEntries(true,false)"),
            "R-400: Expects 0 or 1 param."
        );
        assert_eq!(request(&mut state, "DoSelectIndex(0)"), "R-200");
        assert_eq!(request(&mut state, "DoRemoveSelectedEntries()"), "R-200");
        assert_eq!(state.sounds.len(), 3);

        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn trial_gating_applies_to_editing_commands() {
        let mut state = fixture();
        state.is_trial = true;
        let path = temp_file("trial");
        let path_str = path.to_string_lossy().replace('\\', "/");
        assert_eq!(
            request(&mut state, &format!("DoAddSound(\"{path_str}\")")),
            "R-403: Command not available in trial version."
        );
        assert_eq!(
            request(&mut state, "DoRemoveSelectedEntries()"),
            "R-403: Command not available in trial version."
        );
        assert_eq!(request(&mut state, "IsTrial()"), "1");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn recording_conflict_commands() {
        let mut state = fixture();
        assert_eq!(request(&mut state, "DoStartRecordingSpeakers()"), "R-200");
        assert_eq!(request(&mut state, "DoStartRecordingSpeakers()"), "R-200");
        assert_eq!(
            request(&mut state, "DoStartRecordingMicrophone()"),
            "R-409: Already recording the speakers."
        );
        assert_eq!(request(&mut state, "DoStopRecording()"), "R-200");
        assert_eq!(request(&mut state, "DoStartRecordingMicrophone()"), "R-200");
        assert_eq!(
            request(&mut state, "DoStartRecordingSpeakers()"),
            "R-409: Already recording the microphone."
        );
        assert_eq!(request(&mut state, "DoStopRecording()"), "R-200");
        assert_eq!(request(&mut state, "DoStartRecording()"), "R-200");
        assert_eq!(state.recording, Some(RecordingSource::Microphone));
    }

    #[test]
    fn recording_peak_and_position_track_live_capture() {
        let mut state = fixture();
        assert_eq!(request(&mut state, "GetRecordingPeak()"), "0");
        assert_eq!(request(&mut state, "GetRecordingPositionInMs()"), "0");

        assert_eq!(request(&mut state, "DoStartRecordingMicrophone()"), "R-200");
        // Push 250 ms of 48 kHz stereo PCM at amplitude 0.5 -> 12,000 frames.
        let samples = vec![0.5f32; 12_000 * 2];
        state
            .recorder
            .push_mic_pcm(&samples, 48_000, 2)
            .expect("push synthetic mic samples");

        let peak: i32 = request(&mut state, "GetRecordingPeak()")
            .parse()
            .expect("numeric peak");
        assert_eq!(peak, 55, "0.5 * 111.0 truncated should be 55");
        assert_eq!(request(&mut state, "GetRecordingPositionInMs()"), "250");

        assert_eq!(request(&mut state, "DoStopRecording()"), "R-200");
        assert_eq!(request(&mut state, "GetRecordingPeak()"), "0");
        assert_eq!(request(&mut state, "GetRecordingPositionInMs()"), "0");
        assert_eq!(state.recording, None);
    }

    #[test]
    fn raw_message_truncates_at_nul_and_encodes_utf8() {
        let mut state = fixture();
        let response = handle_request_bytes(&mut state, b"GetVersion()\0trailing");
        assert_eq!(response, b"4.0.35");

        let response = handle_request_bytes(&mut state, b"DoSearch(\"hello\")\0x");
        assert_eq!(response, b"R-200");
        assert_eq!(state.search_query, "hello");
        let response = handle_request_bytes(&mut state, b"IsAlive()");
        assert_eq!(String::from_utf8(response).unwrap(), "R-200");

        let mut unicode_state = DaemonState::with_library(
            AppConfig::default(),
            vec![sound(1, "Über", None, None)],
            Vec::new(),
        );
        let xml = handle_request_bytes(&mut unicode_state, b"GetSoundlist(1,1)");
        let xml = String::from_utf8(xml).expect("response is UTF-8");
        assert!(xml.contains("title=\"Über\""));
    }

    #[test]
    fn persistent_connection_processes_sequential_requests() {
        let mut state = fixture();
        struct ChunkStream {
            chunks: Vec<Vec<u8>>,
            written: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
        }
        impl Read for ChunkStream {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if self.chunks.is_empty() {
                    return Ok(0);
                }
                let chunk = self.chunks.remove(0);
                buf[..chunk.len()].copy_from_slice(&chunk);
                Ok(chunk.len())
            }
        }
        impl Write for ChunkStream {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.written.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let written = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let stream = ChunkStream {
            chunks: vec![
                b"IsAlive()".to_vec(),
                b"GetVersion()".to_vec(),
                b"GetRemoteControlVersion()".to_vec(),
            ],
            written: std::sync::Arc::clone(&written),
        };
        handle_remote_control_connection(&mut state, stream).unwrap();
        assert_eq!(written.lock().unwrap().as_slice(), b"R-2004.0.351.1.2");
    }
}
