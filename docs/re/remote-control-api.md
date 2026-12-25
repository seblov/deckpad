# Soundpad Remote Control Named Pipe API

Clean-room behavioral specification of Soundpad's Remote Control interface.

- **Target analysed**: `Soundpad.exe` 4.0.35 (Windows x64, SHA-256 `7c3249269bd6f33f6826a002b41b93c9f0fdb69b1c32b3d0f47aa039feadab4b`)
- **Remote Control version**: `1.1.2`
- **Method**: static analysis of the local installation plus live probes against a running Soundpad 4.0.35 instance.
- **Clean-room note**: this document contains only protocol/behavior descriptions, schemas and synthetic examples. No disassembly, addresses, binary data, or user soundlist contents are included.

---

## 1. Transport

### 1.1 Pipe endpoint

| Property | Value |
|---|---|
| Pipe name | `\\.\pipe\sp_remote_control` |
| Direction | Duplex |
| Open mode | `PIPE_ACCESS_DUPLEX \| FILE_FLAG_OVERLAPPED` (`0x40000003`) |
| Pipe mode | `PIPE_TYPE_MESSAGE \| PIPE_READMODE_MESSAGE \| PIPE_WAIT` (`6`) |
| Max instances | `255` (`PIPE_UNLIMITED_INSTANCES`) |
| Out buffer size | `262144` bytes (`0x40000`) |
| In buffer size | `262144` bytes (`0x40000`) |
| Default timeout | `0` (Win32 default, 50,000 ms) |
| Security attributes | Pointer to a zero-initialised 24-byte `SECURITY_ATTRIBUTES` block (`lpSecurityDescriptor = NULL`, `bInheritHandle = FALSE`); no custom DACL is set, so default Windows pipe security applies |

There is a single pipe name. The server creates pipe instances in a loop (up to 255) and spawns one worker thread per accepted client, so multiple clients can be connected concurrently.

### 1.2 Connection lifecycle

- Each pipe connection is **persistent** and supports multiple sequential request/response exchanges.
- After writing a response the server clears its receive buffer and issues the next overlapped read on the same connection.
- The server ends the connection when the client disconnects (`ERROR_BROKEN_PIPE`, 109), the server shuts down, or a read/write error occurs. On exit it calls `FlushFileBuffers`, `DisconnectNamedPipe` and `CloseHandle`.
- Requests are processed synchronously on the client's worker thread. UI-affecting commands (`Do*`, `SetVolume`) dispatch a `wxWidgets` event to the GUI thread; the `R-200` reply confirms dispatch, not necessarily completion of the GUI action.

### 1.3 Framing and buffers

- **Request frame**: one pipe message = one request. The server performs one `ReadFile` of up to `0x40000` (262,144) bytes. The receive buffer is force-terminated at offset `0x40000`, then scanned for the first NUL byte, so an embedded NUL truncates the request. A message larger than the receive buffer fails with `ERROR_MORE_DATA` (the server logs `Remote control receive failed: %x` and closes the connection).
- **Response frame**: one pipe message = one response. The server converts the internal UTF-16 response string to UTF-8 and writes the exact byte count in one `WriteFile`.
- No newline, NUL terminator, length prefix or delimiter is added by the transport. Message boundaries are the only framing.
- XML responses produced by the serializer end with `\n` (part of the XML document); all other responses have no trailing newline.
- A response can exceed 64 KiB (observed live: `GetCategories(true,false)` = 80,411 bytes, `GetCategory(2,true,true)` = 81,806 bytes). Clients must read the complete pipe message (or use a buffer at least as large as the pipe's out buffer).
- An empty response string is written as a zero-byte write.

### 1.4 Character encoding

- **Requests**: request bytes are converted to UTF-16 using the process ANSI code page (`CP_ACP`, Delphi `PAnsiChar` conversion), **not** UTF-8. ASCII requests are always safe. Non-ASCII text (e.g. file paths) must be encoded in the Windows ANSI code page of the Soundpad process.
- **Responses**: always encoded as UTF-8 (`WideCharToMultiByte` with code page 65001), including XML payloads. No BOM is emitted.

---

## 2. Request grammar

### 2.1 Command form

```
CommandName
CommandName(arg1,arg2,...)
```

- The command name is the substring before the first `(`. If there is no `(`, the whole request string is the command name and the argument list is empty.
- The command name match is **case-insensitive** (ASCII case folding) and otherwise exact; it is not trimmed (`GetSoundlist (1)` is not found).
- Trailing characters after the first `)` are ignored (`GetSoundlist(1,1)junk` works).
- Parentheses are optional when no arguments are needed (`IsAlive` and `GetVersion` work).
- If a `(` exists but no `)` follows it, or the `)` is not after the `(`, the request is dispatched with **zero arguments** (e.g. `GetCategories(false,false` returns `R-400: Expects 2 params.`).

### 2.2 Argument parsing

1. Take the text between the first `(` and the first following `)`, then trim characters with code point `<= 0x20` from both ends. If the result is empty, there are zero arguments.
2. Split the result on `,`, with support for double-quoted arguments:
   - **Unquoted argument**: text up to the next comma (or end); trimmed of characters `<= 0x20` at both ends. If an unquoted argument is empty, the **entire argument list is discarded** (becomes zero arguments). This is why `GetCategories(,)`, `GetCategories(,false)` and `GetCategories(true,false,)` all return `R-400: Expects 2 params.`.
   - **Quoted argument**: if the next `"` occurs before the next comma (or there is no comma), the quoted content starts at the opening quote and ends at the next `"`. Everything between the quotes is used **verbatim** (not trimmed), commas inside are preserved, and the empty string `""` is a valid argument. A missing closing quote discards the entire argument list. Any text between the previous delimiter and the opening quote is ignored. There is no escape sequence: the next `"` always closes the argument.
   - At most **20 arguments** are collected.
3. Arguments are trimmed only as described above; quoting is the way to preserve leading/trailing spaces or embed commas.

Verified parser examples (live):

| Request | Result |
|---|---|
| `GetCategories( true , false )` | same as `(true,false)` (unquoted args trimmed) |
| `GetCategories(" true ",false)` | same as `(false,false)` (quoted arg kept verbatim, not `"true"`) |
| `GetCategories("false,true",false)` | two args: `false,true` and `false` |
| `GetCategories("",false)` | two args: empty and `false` |
| `GetCategories(,)` | zero args → `R-400: Expects 2 params.` |
| `GetCategories(false,false` | zero args → `R-400: Expects 2 params.` |
| `GetSoundlist(1,1)junk` | same as `GetSoundlist(1,1)` |
| `GetSoundlist (1,1)` | `R-404: Command not found.` |
| `getcategory(1,false,false)` | works (case-insensitive) |

### 2.3 Argument types

- **Boolean**: true only if the argument equals `"true"` or `"1"` **case-insensitively** (`TRUE`, `True`, `1`). Any other value (`"false"`, `"0"`, `"yes"`, quoted spaces, etc.) is false.
- **Integer**: parsed with a Delphi `Val`-style 32-bit decimal parser. It consumes an optional sign and decimal digit prefix and ignores trailing text: live probes showed `"1.5x"` → `1`, `"101abc"` → `101`, `"abc"` → `0`. Commands that require a valid number (`DoSeekMs`) perform an additional strict check.
- **String**: UTF-16 internally, decoded from the ANSI request as described above.
- **Speakers/Mic boolean pairs**: where a command accepts optional `(speakers, mic)` flags, omitting them means both true. If the flags are supplied and **both evaluate to false**, the command returns bare `R-400` (no message) and performs no action.

---

## 3. Response format and status codes

A response is a plain UTF-8 string with no envelope.

- **State-changing commands** return exactly `R-200` on success (5 bytes). No payload is appended.
- **Getter commands** return their raw payload with **no** `R-200` prefix (decimal number, status word, raw UI text, or XML document), except `IsAlive`, which returns `R-200`.
- **Errors** are `R-<code>` optionally followed by `: <message>` (the message strings already start with `": "`, so the combined form is e.g. `R-404: Command not found.`). Some error paths return only the bare code (no colon/message).

| Code | Meaning |
|---|---|
| `R-200` | Success (used by state-changing commands and `IsAlive`) |
| `R-204` | Not found / out of range / no content. Bare `R-204` or `R-204: <message>` |
| `R-400` | Bad request: wrong argument count, bad number/range, or both speaker/mic flags false. With message or bare |
| `R-403` | Forbidden: command not available from CLI, not available in trial version, or playback error (`R-403: <exception text>`) |
| `R-404` | Unknown command: `R-404: Command not found.` |
| `R-409` | Recording conflict: `R-409: Already recording the microphone.` or `R-409: Already recording the speakers.` |
| `R-500` | Internal/UI object unavailable (no main window / no app instance / no status bar object) |

### 3.1 Exact error message catalogue

| Response | Trigger |
|---|---|
| `R-404: Command not found.` | Unknown command name |
| `R-403: Command not available from command line.` | Command invoked through the `-rc` CLI path but not CLI-enabled |
| `R-403: Command not available in trial version.` | `DoAddSound` or `DoRemoveSelectedEntries` on a non-full/trial instance |
| `R-403: <exception text>` | Playback helper failed with an exception (status 1) |
| `R-400: Expects 1 param.` | `DoJumpMs`, `DoSeekMs`, `DoSearch`, `DoSelectIndex`, `DoSelectCategory`, `DoRemoveCategory`, `DoScrollBy`, `DoScrollTo`, `SetVolume` |
| `R-400: Expects 2 params.` | `DoAddCategory`, `GetCategories` |
| `R-400: Expects 3 params.` | `GetCategory` |
| `R-400: Expects 1 or 3 params.` | `DoPlaySound`, `DoPlayRandomSoundFromCategory` |
| `R-400: Expects 2 or 4 params.` | `DoPlaySoundFromCategory` |
| `R-400: Expects 0 or 2 params.` | `DoPlayRandomSound` |
| `R-400: Expects 0 or 1 param.` | `DoRemoveSelectedEntries` |
| `R-400: Expects 1, 2 or 3 params.` | `DoAddSound` (zero arguments only; see command quirk) |
| `R-400: Expects 0, 1 or 2 params.` | `GetSoundlist` |
| `R-400: Expects param to be a number.` | `DoSeekMs` with non-matching numeric text |
| `R-400: Category name must not be empty.` | `DoAddCategory` with empty name |
| `R-400: Volume must be between 0 and 100.` | `SetVolume` with parsed value > 100 or negative (unsigned comparison) |
| `R-400` (bare) | Explicit `(speakers, mic)` flags both false |
| `R-204` (bare) | Out-of-range sound/index, empty selection, invalid `GetSoundlist` range, playback helper status != 0/1 |
| `R-204: Category not found.` | Missing/invalid category in play/select/remove/get/add-sound commands |
| `R-204: File does not exist.` | `DoAddSound` with a path that does not exist |
| `R-204: Can't add categories to the all sounds category.` | `DoAddCategory` targeting the all-sounds category |
| `R-204: Can't add categories to a hidden category.` | `DoAddCategory` targeting a hidden category |
| `R-204: The all sounds category cannot be removed.` | `DoRemoveCategory` targeting the all-sounds category |
| `R-409: Already recording the microphone.` | `DoStartRecordingSpeakers` while microphone recording is active |
| `R-409: Already recording the speakers.` | `DoStartRecordingMicrophone` while speakers recording is active |
| `R-500` | `GetTitleText`, `GetStatusBarText`, `GetVolume`, `IsMuted` when the main window is unavailable; `GetRecordingPositionInMs`, `GetRecordingPeak`, `DoStartRecordingSpeakers`, `DoStartRecordingMicrophone` when the application instance is unavailable |

---

## 4. Command reference

**Legend**

- **CLI**: whether the command is allowed from the `-rc` command-line path. Non-CLI commands return `R-403: Command not available from command line.` there.
- **Args**: accepted argument counts and syntax. Unless noted, extra/missing counts return the listed `R-400` error.
- **Response**: exact success response on the pipe.
- Commands marked **args ignored** do not parse or validate arguments at all (any text inside parentheses is ignored).

### 4.1 Playback and recording commands

| Command | CLI | Args | Success response | Behavior / errors |
|---|---|---|---|---|
| `DoPlaySound` | Yes | `(index)` or `(index, speakers, mic)` — 1 or 3 | `R-200` | `index` is 1-based over all sounds. Plays that sound. Errors: `R-400: Expects 1 or 3 params.`; bare `R-400` if both booleans false; bare `R-204` if index is outside `1..count`; playback helper may return `R-403: <text>` or bare `R-204`. |
| `DoPlaySoundFromCategory` | Yes | `(categoryIndex, soundIndex)` or `(categoryIndex, soundIndex, speakers, mic)` — 2 or 4 | `R-200` | `categoryIndex = -1` selects the currently selected category; otherwise matched against category ID. `soundIndex` is 1-based within that category. Errors: `R-400: Expects 2 or 4 params.`; bare `R-400` if both booleans false; `R-204: Category not found.`; bare `R-204` if sound index out of range/null; playback helper errors. |
| `DoPlayRandomSound` | Yes | `()` or `(speakers, mic)` — 0 or 2 | `R-200` | Picks a random sound from all sounds. Errors: `R-400: Expects 0 or 2 params.`; bare `R-400` if both booleans false; bare `R-204` if no sound available; playback helper errors. |
| `DoPlayRandomSoundFromCategory` | Yes | `(categoryIndex)` or `(categoryIndex, speakers, mic)` — 1 or 3 | `R-200` | `categoryIndex = -1` selects the currently selected category; otherwise matched by ID. Errors: `R-400: Expects 1 or 3 params.`; bare `R-400` if both booleans false; `R-204: Category not found.`; bare `R-204` if category has no sound; playback helper errors. |
| `DoTogglePause` | Yes | args ignored | `R-200` | If `PAUSED`, resumes from current position; if `PLAYING`/`SEEKING`, switches to `PAUSED`; if `STOPPED`, dispatches UI event ID `2` (the same event ID used by `DoSelectNextHit`); the exact UI effect in the stopped case is unverified (see Gaps). |
| `DoToggleMute` | Yes | args ignored | `R-200` | Dispatches the toggle-mute UI action. |
| `DoStopSound` | Yes | args ignored | `R-200` | Stops playback, resets playback state/position. Verified live: subsequent `GetPlayStatus` returns `STOPPED`. |
| `DoPlayPreviousSound` | Yes | args ignored | `R-200` | Dispatches previous-sound UI action. |
| `DoPlayNextSound` | Yes | args ignored | `R-200` | Dispatches next-sound UI action. |
| `DoPlaySelectedSound` | Yes | args ignored | `R-200` | Dispatches play-selected-sound UI action. |
| `DoPlayCurrentSoundAgain` | Yes | args ignored | `R-200` | Dispatches replay-current-sound UI action. |
| `DoPlayPreviouslyPlayedSound` | Yes | args ignored | `R-200` | Dispatches play-previously-played-sound UI action. |
| `DoJumpMs` | Yes | `(timeMillis)` — 1 | `R-200` | Relative seek by signed integer ms. Parsed integer `0` (including non-numeric text) skips dispatch; any non-zero value dispatches relative seek. Only error: `R-400: Expects 1 param.` |
| `DoSeekMs` | Yes | `(timeMillis)` — 1 | `R-200` | Absolute seek to signed integer ms. Argument must strictly match `[+-]?[0-9]+` after parser trimming; otherwise `R-400: Expects param to be a number.`. Missing arg: `R-400: Expects 1 param.` Dispatches absolute seek. |
| `DoStartRecording` | Yes | args ignored | `R-200` | Starts recording with default source/settings. If the application instance is unavailable it is a silent no-op and still returns `R-200`. |
| `DoStartRecordingSpeakers` | Yes | args ignored | `R-200` | If not recording: starts speakers recording. If already recording speakers: `R-200`. If already recording microphone: `R-409: Already recording the microphone.`. If app instance unavailable: `R-500`. |
| `DoStartRecordingMicrophone` | Yes | args ignored | `R-200` | If not recording: starts microphone recording. If already recording microphone: `R-200`. If already recording speakers: `R-409: Already recording the speakers.`. If app instance unavailable: `R-500`. |
| `DoStopRecording` | Yes | args ignored | `R-200` | Stops recording if active; always `R-200` (even if app instance unavailable). |

Playback helper note: after selecting a sound, the internal play routine returns status 0 → `R-200`; status 1 → `R-403: <exception text>`; any other non-zero status → bare `R-204`.

### 4.2 Search, selection, navigation and soundlist editing

| Command | CLI | Args | Success response | Behavior / errors |
|---|---|---|---|---|
| `DoSearch` | No | `(text)` — 1 | `R-200` | If argument length is 0, dispatches reset-search action; otherwise starts a search for the text. Missing arg: `R-400: Expects 1 param.` |
| `DoResetSearch` | No | args ignored | `R-200` | Dispatches reset-search UI action. |
| `DoSelectPreviousHit` | No | args ignored | `R-200` | Dispatches select-previous-hit UI action. |
| `DoSelectNextHit` | No | args ignored | `R-200` | Dispatches select-next-hit UI action. |
| `DoSelectIndex` | No | `(index)` — 1 | `R-200` | `index` is **0-based** over all sounds. Valid range `0 .. count-1`; out-of-range (including negative) → bare `R-204`. Missing arg: `R-400: Expects 1 param.` |
| `DoSelectCategory` | No | `(categoryIndex)` — 1 | `R-200` | Matches category by ID (no `-1` special case; `-1` is not found unless such an ID exists). Missing/invalid category → `R-204: Category not found.`. Missing arg: `R-400: Expects 1 param.` |
| `DoSelectPreviousCategory` | No | args ignored | `R-200` | Dispatches select-previous-category UI action. |
| `DoSelectNextCategory` | No | args ignored | `R-200` | Dispatches select-next-category UI action. |
| `DoScrollBy` | No | `(delta)` — 1 | `R-200` | Dispatches scroll-by for signed integer delta; parsed value `0` skips dispatch. Missing arg: `R-400: Expects 1 param.` |
| `DoScrollTo` | No | `(index)` — 1 | `R-200` | Converts 1-based index to `max(index - 1, 0)` and dispatches scroll-to. Missing arg: `R-400: Expects 1 param.` |
| `DoUndo` | No | args ignored | `R-200` | Dispatches undo UI action. |
| `DoRedo` | No | args ignored | `R-200` | Dispatches redo UI action. |
| `DoSaveSoundlist` | No | args ignored | `R-200` | Dispatches save-soundlist UI action. |
| `DoAddCategory` | No | `(name, parentCategoryIndex)` — 2 | `R-200` | **Argument order is name first, parent category ID second.** Name must be non-empty (`R-400: Category name must not be empty.`). Errors: `R-400: Expects 2 params.`; `R-204: Can't add categories to the all sounds category.`; `R-204: Can't add categories to a hidden category.`. If `parentCategoryIndex` matches no valid category, the observed code path queues the add event and returns `R-200` (no error); whether a category is created is unverified (see Gaps). |
| `DoAddSound` | No | `(path)`, `(path, soundIndex)`, `(path, categoryIndex, soundIndex)` — 1, 2 or 3 | `R-200` | Trial-restricted: returns `R-403: Command not available in trial version.` on a trial instance. Validates file existence first: missing file → `R-204: File does not exist.`. 1 arg: appends to currently selected category. 2 args: inserts at 1-based position in currently selected category. 3 args: `categoryIndex` must exist (`R-204: Category not found.`), `soundIndex` is 1-based position in that category. Position conversion: `n > 0 ? n - 1 : n`. **Quirk**: zero args → `R-400: Expects 1, 2 or 3 params.`; **4 or more args are not rejected** — the implementation falls through to the 1-arg path using only `path` (verified live with a non-existent path: 4 args returned `R-204: File does not exist.`). |
| `DoRemoveSelectedEntries` | No | `()` or `(flag)` — 0 or 1 | `R-200` | Trial-restricted: `R-403: Command not available in trial version.` on trial instance. Boolean flag (default `0` when omitted); dispatches remove-selected with 0/1. Wrong count: `R-400: Expects 0 or 1 param.` |
| `DoRemoveCategory` | No | `(categoryIndex)` — 1 | `R-200` | Matches category by ID. Errors: `R-400: Expects 1 param.`; `R-204: Category not found.`; `R-204: The all sounds category cannot be removed.`. Dispatches remove-category action. |

### 4.3 Getters

| Command | CLI | Args | Success response | Behavior / errors |
|---|---|---|---|---|
| `GetSoundlist` | No | `()` / `(start)` / `(start, end)` — 0, 1 or 2 | XML `<Soundlist>` (UTF-8, trailing `\n`) | 1-based inclusive range over all sounds. Defaults: `start = 0`, `end = 2147483647`. If `end < start` or `end == 0` → bare `R-204`. If `start` is beyond the last sound → empty `<Soundlist/>` document. Wrong count: `R-400: Expects 0, 1 or 2 params.` |
| `GetSoundFileCount` | No | args ignored | decimal integer | Number of sounds in all sounds (e.g. `388`). No `R-200` prefix. |
| `GetCategories` | No | `(includeSounds, includeMeta)` — exactly 2 | XML `<Categories>` | `includeSounds` adds `<Sound>` children to normal categories; `includeMeta` adds `icon` and optional `color` attributes. Both are truthy booleans. Wrong count (including 0/1/3): `R-400: Expects 2 params.` |
| `GetCategory` | No | `(categoryIndex, includeSounds, includeMeta)` — exactly 3 | XML `<Categories>` with one `<Category>` | Same flags as `GetCategories`. Missing/invalid category → `R-204: Category not found.`. Wrong count: `R-400: Expects 3 params.` |
| `GetPlaybackPositionInMs` | No | args ignored | decimal integer | Current playback position in milliseconds (raw number, no `R-200`). |
| `GetPlaybackDurationInMs` | No | args ignored | decimal integer | Current sound duration in milliseconds (raw number). |
| `GetRecordingPeak` | No | args ignored | decimal integer | `trunc(peak / 1000.0 * 111.0)` where `peak` is the internal recording peak float. Returns `R-500` if the application instance is unavailable. |
| `GetRecordingPositionInMs` | No | args ignored | decimal integer | Recording position in milliseconds. Returns `R-500` if app instance unavailable. |
| `GetTitleText` | No | args ignored | raw text | Main window title text (live instance returned `Soundpad`). `R-500` if main window unavailable. |
| `GetStatusBarText` | No | args ignored | raw text | Main window status-bar text (live instance returned a single space). `R-500` if the main window is unavailable; if the status-bar object is missing, returns an empty string. |
| `GetPlayStatus` | No | args ignored | `STOPPED`, `PLAYING`, `PAUSED`, or `SEEKING` | Playback state word; unknown internal states map to `STOPPED`. |
| `GetVersion` | No | args ignored | `4.0.35` | Soundpad version string. |
| `GetRemoteControlVersion` | No | args ignored | `1.1.2` | Remote Control protocol version string. |
| `GetVolume` | No | args ignored | decimal integer `0..100` | Current output volume. `R-500` if main window unavailable. |
| `IsAlive` | No | args ignored | `R-200` | Liveness check; always `R-200`. |
| `IsMuted` | No | args ignored | `1` or `0` | `1` if muted, otherwise `0`. `R-500` if main window unavailable. |
| `IsTrial` | No | args ignored | `1` or `0` | `1` if trial/unlicensed, `0` if full. |
| `SetVolume` | No | `(volume)` — 1 | `R-200` | Integer volume. Parsed value is compared unsigned against 100: values `> 100` (including negative values) → `R-400: Volume must be between 0 and 100.`. Wrong count: `R-400: Expects 1 param.` Dispatches volume-change action. |

---

## 5. XML payload schemas

XML payloads are produced by wxWidgets 3.2.4 `wxXmlDocument` serialization with an indent step of 2 spaces and Unix newlines:

- First line: `<?xml version="1.0" encoding="UTF-8"?>` followed by `\n`.
- Two-space indentation per nesting level; empty elements are self-closing (`<Soundlist/>`, `<Category .../>`).
- A final `\n` follows the root element.
- Attribute values are XML-escaped: `&` → `&amp;`, `<` → `&lt;`, `>` → `&gt;`, `"` → `&quot;`, CR → `&#xD;`, TAB → `&#x9;`, LF → `&#xA;`.
- Responses are UTF-8 and are returned raw (no `R-200` prefix).

### 5.1 `<Soundlist>` (GetSoundlist)

Root: `<Soundlist>` (no attributes). Children: zero or more `<Sound/>` elements, one per sound in the requested 1-based range.

`<Sound>` attributes, in serialization order:

| Attribute | Presence | Format / source |
|---|---|---|
| `index` | Always | Unsigned decimal; 1-based sound index (`storedIndex + 1`) |
| `url` | Always | Sound file path/URL string (may be empty) |
| `artist` | Always | Artist metadata string (may be empty) |
| `title` | Always | Title metadata string |
| `duration` | Always | Duration text as stored, e.g. `3:41` (not recomputed during serialization) |
| `addedOn` | Always | Date string as stored, e.g. `2021-07-28`, or empty |
| `lastPlayedOn` | Always | Date string as stored, e.g. `2026-08-29`, or empty |
| `playCount` | Always | Unsigned decimal play count |
| `hotkeyNumCode` | Conditional | Present when hotkey `numCode != -1`; signed decimal |
| `hotkeyKeyModifiers` | Conditional | Present when hotkey group is active and `numCode == -1`; signed decimal |
| `hotkeyKey` | Conditional | Present with `hotkeyKeyModifiers`; signed decimal |
| `hotkey` | Conditional | Present whenever the hotkey group is active (either branch); stored hotkey text |
| `color` | Conditional | Present when color `!= -1`; uppercase 6-digit hex via `%06X` (e.g. `FF0000`) |
| `tag` | Always | Tag string (may be empty) |

Hotkey group presence: omitted entirely when `keyModifiers == 0` and `key == -1`; otherwise either `hotkeyNumCode` + `hotkey` (if `numCode != -1`) or `hotkeyKeyModifiers` + `hotkeyKey` + `hotkey`.

Synthetic example (values are fictional):

```xml
<?xml version="1.0" encoding="UTF-8"?>
<Soundlist>
  <Sound index="1" url="C:\Sounds\airhorn.mp3" artist="" title="Airhorn" duration="0:02" addedOn="2024-01-01" lastPlayedOn="" playCount="3" hotkeyNumCode="65" hotkey="A" color="FF0000" tag="Airhorn"/>
  <Sound index="2" url="C:\Sounds\ding.wav" artist="Example" title="Ding" duration="0:01" addedOn="2024-02-02" lastPlayedOn="2024-03-03" playCount="0" tag="Example - Ding"/>
</Soundlist>
```

Live observed empty-range form:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<Soundlist/>
```

### 5.2 `<Categories>` and `<Category>` (GetCategories / GetCategory)

`GetCategories` returns root `<Categories>` (no attributes) with one `<Category>` element per top-level category; nested categories are recursive children. `GetCategory` returns a `<Categories>` root containing exactly the matching `<Category>` element.

`<Category>` attributes, in serialization order:

| Attribute | Presence | Format / source |
|---|---|---|
| `index` | Always | Signed decimal category ID |
| `type` | Conditional | `"1"` for the built-in all-sounds category; omitted for normal categories |
| `name` | Always | Category name string |
| `recordings` | Conditional | `"true"` when the category is flagged as a recordings category |
| `icon` | Only when `includeMeta` is true | Category icon string. Live 4.0.35 returns base64-encoded PNG data for built-in categories; the implementation falls back to the category ID string for non-built-in IDs |
| `color` | Only when `includeMeta` is true and color is set | Uppercase 6-digit hex via `%06X` |
| `hidden` | Conditional | `"true"` when the category is hidden |
| `numCode` | Conditional | Present when category hotkey `key != -1`; signed decimal |
| `keyModifiers` | Conditional | Present when hotkey group active and `key == -1`; signed decimal |
| `key` | Conditional | Present with `keyModifiers`; signed decimal |

Category hotkey group: omitted when `keyModifiers == 0` and `key == -1`; otherwise either `numCode` (when `key != -1`) or `keyModifiers` + `key`.

Children of `<Category>`, in order:

1. Zero or more `<Sound/>` elements (same schema as above) **only when** `includeSounds` is true **and** the category is not the all-sounds category (`type="1"` categories never emit their sounds here).
2. Zero or more nested `<Category>` elements, recursively, using the same flags.

Synthetic example (`GetCategories(true,false)`):

```xml
<?xml version="1.0" encoding="UTF-8"?>
<Categories>
  <Category index="1" type="1" name="All sounds" hidden="true"/>
  <Category index="2" name="Example Category">
    <Sound index="1" url="C:\Sounds\airhorn.mp3" artist="" title="Airhorn" duration="0:02" addedOn="2024-01-01" lastPlayedOn="" playCount="3" tag="Airhorn"/>
  </Category>
</Categories>
```

Live structural observations:

- `GetCategories(false,false)` returned two categories: the all-sounds category with `index="1" type="1" name="All sounds" hidden="true"`, and a normal category with `index="2" name="My Sounds"`.
- `GetCategories(false,true)` added an `icon` attribute containing base64 PNG data to both categories.
- `GetCategory(2,true,true)` emitted the category with `icon` and 388 `<Sound>` children; `GetCategory(1,false,false)` emitted the all-sounds category with no children.

---

## 6. Live verification summary

All probes below were sent over `\\.\pipe\sp_remote_control` with one request per pipe message; responses were read as pipe messages. Only non-mutating commands were used except where noted; playback state was restored to `STOPPED`.

| Request | Observed response (abridged) |
|---|---|
| `IsAlive()`, `isalive()`, `IsAlive(1)`, `IsAlive("x,y")` | `R-200` |
| `GetVersion()`, `GetVersion` | `4.0.35` |
| `GetRemoteControlVersion()` | `1.1.2` |
| `GetPlayStatus()` | `STOPPED` |
| `GetSoundFileCount()` | decimal count (388 in the test instance) |
| `GetSoundlist(1,1)` | XML declaration, `<Soundlist>`, one `<Sound .../>` with 2-space indent and trailing newline |
| `GetSoundlist(0,0)`, `GetSoundlist(2,1)`, `GetSoundlist(389,389)` (beyond count) | `R-204`; `R-204`; `<Soundlist/>` XML |
| `GetCategories(false,false)` | XML `<Categories>` with all-sounds (`type="1" hidden="true"`) and one normal category |
| `GetCategories(false,true)` | same with base64 PNG `icon` attributes (2804 bytes) |
| `GetCategories(true,false)` | XML with 388 `<Sound>` children (80,411 bytes) |
| `GetCategory(2,true,true)` | XML with icon and Sound children (81,806 bytes) |
| `GetCategory(1,false,false)` | XML with all-sounds category only |
| `GetVolume()`, `IsMuted()`, `IsTrial()` | `100`, `0`, `0` |
| `GetTitleText()`, `GetStatusBarText()` | `Soundpad`, single space (`0x20`) |
| `GetPlaybackPositionInMs()`, `GetPlaybackDurationInMs()`, `GetRecordingPositionInMs()`, `GetRecordingPeak()` | `0`, `0`, `0`, `0` |
| `Nope()`, `Nope`, `()`, `GetSoundlist (1,1)` | `R-404: Command not found.` |
| `GetCategories(false)`, `GetCategories()`, `GetCategories(false,false,false)` | `R-400: Expects 2 params.` |
| `GetCategory(1,false,false,0)` | `R-400: Expects 3 params.` |
| `GetSoundlist(1,1,1)` | `R-400: Expects 0, 1 or 2 params.` |
| `DoPlaySound(99999)`, `DoPlaySound(0)`, `DoPlaySound(abc)` | `R-204` |
| `DoPlaySound(1,false,false)` | `R-400` |
| `DoPlaySound(1.5x)` | `R-200` (integer prefix `1` parsed; playback started and was stopped afterwards) |
| `DoPlaySoundFromCategory(999,1)`, `DoSelectCategory(999)`, `DoRemoveCategory(999)` | `R-204: Category not found.` |
| `DoPlaySoundFromCategory(2,999)` | `R-204` |
| `DoPlaySoundFromCategory(1)` | `R-400: Expects 2 or 4 params.` |
| `DoPlaySound(99999,true)`, `DoPlaySoundFromCategory(999,1,true)`, `DoPlayRandomSound(true)`, `DoPlayRandomSoundFromCategory(999,true)` | corresponding `R-400: Expects ... params.` |
| `DoRemoveSelectedEntries(true,false)` | `R-400: Expects 0 or 1 param.` |
| `DoAddCategory("",1)` | `R-400: Category name must not be empty.` |
| `DoAddCategory(a)`, `DoAddCategory("x",1,2)` | `R-400: Expects 2 params.` |
| `DoSeekMs(abc)`, `DoSeekMs(" 5")`, `DoSeekMs(1a)`, `DoSeekMs(+)` | `R-400: Expects param to be a number.` |
| `DoSeekMs()`, `DoJumpMs()` | `R-400: Expects 1 param.` |
| `DoJumpMs(abc)`, `DoJumpMs(0)` | `R-200` |
| `SetVolume(101)`, `SetVolume(-1)`, `SetVolume(101.5)`, `SetVolume("101abc")` | `R-400: Volume must be between 0 and 100.` |
| `SetVolume()` | `R-400: Expects 1 param.` |
| `DoAddSound()`, `DoAddSound(path)` (missing file), `DoAddSound(path,1,2,3)` (missing file) | `R-400: Expects 1, 2 or 3 params.`; `R-204: File does not exist.`; `R-204: File does not exist.` |
| `DoAddSound(<existing file>,999,1)` | `R-204: Category not found.` |
| Parser probes (`GetCategories( true , false )`, quoted variants, missing `)`, etc.) | see Section 2.2 |
| Three requests (`IsAlive()`, `GetVersion()`, `GetRemoteControlVersion()`) on one pipe connection | `R-200`, `4.0.35`, `1.1.2` (persistent connection confirmed) |
| `DoStopSound()` then `GetPlayStatus()` | `R-200`, then `STOPPED` |

---

## 7. Verified unknowns and gaps

1. **Asynchronous UI actions**: Most `Do*` and `SetVolume` commands only dispatch a wx event and return `R-200`. Their precise UI/state effects (e.g. undo/redo stack behavior, scroll amount, selection rules for previous/next hit/category, and the stopped-state `DoTogglePause` event) were inferred from command names and call structure, not observed end-to-end on the wire.
2. **`DoAddCategory` with unknown parent category**: the static path skips the all-sounds/hidden checks, queues the add-category event and returns `R-200`. Whether the GUI creates a category, ignores it, or places it elsewhere was not tested (avoiding mutation of the running soundlist).
3. **`DoAddSound` with 4+ arguments**: verified to behave like the 1-argument path (only `path` used, no argument-count error). The side effect after a valid existing file was not tested because it would mutate the soundlist.
4. **Integer overflow**: `Val`-style parsing of integers outside 32-bit range was not tested; large/negative indices were observed to produce bare `R-204` in index commands, and negative volumes are rejected by the unsigned `> 100` check.
5. **Parser edge cases**: more than 20 parameters are not documented by live probes; doubled quotes have no escape mechanism in the observed parser (first following quote closes the argument). Text before an opening quote in the same comma segment is ignored (observed with `GetCategories(x"false",false)` behaving as `false`).
6. **Large responses**: responses above 64 KiB are confirmed (81,806 bytes read successfully). Behavior for a response exceeding the 262,144-byte pipe out buffer was not tested; clients should use a large buffer or loop until the message is complete.
7. **`GetRecordingPeak` units**: the exact scaling formula `trunc(peak / 1000.0 * 111.0)` is verified statically, but the physical meaning/range of the internal `peak` float is not verified.
8. **`icon` attribute for custom categories**: live built-in categories return base64 PNG data; the fallback to the category ID string for non-built-in IDs is verified statically only.
9. **Trial gating**: `DoAddSound` and `DoRemoveSelectedEntries` return `R-403: Command not available in trial version.` when the instance is not full-version (static evidence). The test instance was full-version (`IsTrial() == 0`), so this path was not exercised live.
10. **CLI path**: the `-rc` command-line dispatcher and its CLI-allowed command set (18 `Do*` commands listed in Section 4 with `CLI = Yes`) were verified statically; the CLI path itself was not executed.
11. **Security descriptor**: `CreateNamedPipeW` receives a zero-initialised 24-byte structure pointer; the effective DACL was not enumerated at runtime. Access from other user accounts/sessions was not tested.
12. **Request ANSI code page**: conversion via the process ANSI code page is verified statically; only ASCII requests were exercised live.
13. **`GetTitleText` / `GetStatusBarText` source**: live values were `Soundpad` and a single space; the exact UI control/widget each reads and behavior when empty were not exhaustively tested.
14. **Empty payload framing**: a zero-length response is written as a zero-byte write; clients should tolerate a 0-byte read for a valid request without assuming disconnect.
