# Soundpad Reverse-Engineering Playbook (`rea` & `rust-anything`)

This playbook outlines how to analyze a local copy of Soundpad on Windows using the `rea` and `rust-anything` MCP toolchains and translate findings into clean-room specifications under `docs/re/`.

> **Clean-Room Rule**: Never commit Soundpad binaries, DLLs, installers, disassembly dumps, or proprietary assets to git. Place local copies inside `re-inputs/` (which is gitignored) and commit only clean-room behavioral specifications, schemas, and synthetic test fixtures in `docs/re/`.

---

## 1. Setup on Windows

1. Pull this repository on your Windows machine.
2. Copy your local Soundpad installation files into `re-inputs/soundpad/` (e.g., `Soundpad.exe`, APO DLLs, helper executables, and a few sample `.spl` soundlists).
3. Verify `git status` shows `re-inputs/` is completely ignored.

---

## 2. Target Analysis Workstreams

### Workstream A: `.spl` Soundlist Format (`docs/re/spl-format.md`)
**Goal**: 100% lossless import and export of Soundpad `.spl` files.
- **With `rea`**:
  - Search strings and procedures in `Soundpad.exe` referencing `.spl`, XML/binary tags, category serialization, hotkey encoding, dB gain, trim points, and timestamps.
  - Inspect sample `.spl` files alongside the serializer/deserializer procedures.
- **Deliverable**:
  - Schema specification in `docs/re/spl-format.md`
  - Synthetic `.spl` fixtures in `tests/fixtures/`
  - Round-trip unit tests in `deckpad-core`

### Workstream B: Remote Control Named Pipe Protocol (`docs/re/remote-control-api.md`)
**Goal**: Drop-in compatibility with existing Soundpad Remote Control clients (OBS scripts, Stream Deck plugins, bots).
- **With `rea`**:
  - Locate pipe creation (`\\.\pipe\sp_remote_control` or similar) via `search_strings` / `xrefs`.
  - Decompile the command dispatcher and response formatter.
  - Enumerate every command name, argument format, return code (`R-200`, etc.), XML/text payload format, and error code.
- **With `rust-anything`**:
  - Optionally record golden request/response traces against the running Soundpad instance and verify behavioral parity against `deckpad-daemon`'s compatibility layer.
- **Deliverable**:
  - Complete command & wire protocol spec in `docs/re/remote-control-api.md`
  - Parity test suite in `deckpad-daemon`

### Workstream C: Windows APO Mic Injection (`docs/re/win-apo.md`)
**Goal**: Understand how Soundpad injects audio directly into an existing physical microphone without requiring a separate virtual audio cable.
- **With `rea`**:
  - Open the Soundpad APO DLL(s) (`open_binary`, `binary_overview`, `inspect_pe_exports`, `inspect_pe_imports`).
  - Inspect COM exports (`DllGetClassObject`, `DllRegisterServer`, CLSIDs) and `IAudioProcessingObject` / `IAudioProcessingObjectRT::APOProcess` implementation.
  - Inspect how `Soundpad.exe` registers the APO in `HKEY_LOCAL_MACHINE\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture\{GUID}\FxProperties` (SFX/MFX/EFX keys, `PKEY_FX_*`).
  - Identify the IPC/shared-memory transport (named file mapping, ring buffer struct, sample format, lock-free read/write indices, mic-mute flag, volume scaling) between `Soundpad.exe` and the APO DLL inside `audiodg.exe`.
- **Deliverable**:
  - Clean-room architecture & registration spec in `docs/re/win-apo.md`
  - Independent Rust implementation in `crates/deckpad-win-apo/`

### Workstream D: DSP, Normalization & Playback State Machine (`docs/re/dsp-normalization.md`)
**Goal**: Match Soundpad's perceived loudness normalization, mixing behavior, and playback state transitions.
- **With `rea` & `rust-anything`**:
  - Inspect volume normalization calculation (RMS vs LUFS vs peak, target dB, clipping limiter/soft-clip behavior).
  - Inspect voice-mixing math (additive mix vs ducking/muting mic, clipping protection).
  - Inspect playback state machine (Playing, Paused, Seeking, Overlap vs StopPrevious, PTT trigger/release timing).
- **Deliverable**:
  - DSP & state-machine spec in `docs/re/dsp-normalization.md`
  - Pure-Rust implementation and numeric tests in `crates/deckpad-audio/`

---

## 3. Recommended Tool Sequence per Binary

1. `rea::binary_overview` + `rea::inspect_pe_imports` + `rea::inspect_pe_exports`
2. `rea::search_strings` for format/pipe/registry/COM anchors
3. `rea::xrefs` -> `rea::analyze_function` / `rea::procedure_pseudo_code`
4. Capture behavioral obligations & parity checks with `rust-anything` (`obligations`, `record`, `diff`, `spec_check`) where applicable
5. Write clean-room specification to `docs/re/<topic>.md`, then implement in Rust crates with unit/integration tests
