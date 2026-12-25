# DeckPad Architecture

This document captures the baseline architecture, crate boundaries, data models, and phased delivery plan for **DeckPad**.

---

## 1. High-Level Process Model

```text
┌───────────────────────────┐       ┌──────────────────────────┐
│  deckpad-gui (egui)       │       │  deckpad-cli             │
│  - Sound list & search    │       │  - Scripting / debugging │
│  - Waveform clip editor   │       └────────────┬─────────────┘
│  - Virtual Stream Deck    │                    │
│  - System tray            │                    │ Local IPC
└─────────────┬─────────────┘                    │ (Unix socket / Named Pipe)
              │                                  │
              └──────────────────┬───────────────┘
                                 ▼
┌─────────────────────────────────────────────────────────────────────────┐
│                            deckpad-daemon                               │
│                                                                         │
│  ┌─────────────────────┐  ┌──────────────────────┐  ┌────────────────┐  │
│  │ deckpad-audio       │  │ deckpad-streamdeck   │  │ Integrations   │  │
│  │ - symphonia decoder │  │ - USB HID manager    │  │ - Global hotk. │  │
│  │ - rubato resampler  │  │ - Deck/Profile/Page  │  │ - PTT injector │  │
│  │ - Lock-free mixer   │  │ - Key image renderer │  │ - OBS WS       │  │
│  │ - DSP (norm/trim)   │  │ - Action executor    │  │ - Soundpad RC  │  │
│  │ - Recorder          │  └──────────────────────┘  │   Named Pipe   │  │
│  └──────────┬──────────┘                            └────────────────┘  │
└─────────────┼───────────────────────────────────────────────────────────┘
              │
     ┌────────┴────────┬──────────────────────────┐
     ▼                 ▼                          ▼
 [Linux]           [Windows]                  [macOS]
 PipeWire          deckpad-win-apo (COM)      deckpad-macos-hal
 virtual mic       + WASAPI/virtual fallback  (CoreAudio HAL)
```

### Why Headless Daemon + Thin GUI?
- Audio injection, global hotkeys, Push-to-Talk, and physical Stream Deck USB HID stay active when the GUI window is closed to the tray or restarted.
- Multiple clients (`deckpad-gui`, `deckpad-cli`, and external tools using the Soundpad Remote Control pipe) can observe state and issue commands simultaneously.

---

## 2. Crate Responsibilities

### `deckpad-core`
Pure, dependency-light shared library (zero OS-specific audio/GUI deps):
- **Library & Sound models**: `SoundId`, `SoundEntry`, `Category`, `PlaybackMode` (`Overlap`, `StopPrevious`, `Loop`, `Queue`), `RoutingTarget` (`MicAndSpeakers`, `MicOnly`, `SpeakersOnly`), `SoundEdit` (gain dB, auto-normalize target, trim start/end, fade in/out).
- **Soundlist `.spl` codec**: clean-room parser and writer matching Soundpad's `.spl` format (informed by `docs/re/spl-format.md`).
- **Deck / Profile / Page models**: `DeckDeviceKind` (Mini, Original/MK.2, XL, Plus, Neo, Pedal, Virtual), `DeckLayout`, `DeckProfile`, `DeckPage`, `DeckKey`, `DeckAction`, `KeyVisual`.
- **Config persistence**: TOML/JSON load & save (`~/.config/deckpad/` on Linux, `%APPDATA%\DeckPad\` on Windows, `~/Library/Application Support/DeckPad/` on macOS).
- **Daemon IPC protocol**: typed request/response & event stream messages (JSON-RPC / length-prefixed JSON over Unix socket or Windows Named Pipe).

### `deckpad-audio`
Cross-platform real-time audio engine:
- **Backend trait (`AudioBackend`)**:
  - Device enumeration (input mics, output speakers, virtual sinks)
  - Real-time PCM injection stream into the microphone path
  - Local monitor playback stream to speakers/headphones
  - Mic capture stream for ducking/muting and built-in clip recording
- **DSP & Playback Pipeline**:
  - Decoding: `symphonia` (MP3, WAV, FLAC, OGG/Vorbis, Opus, AAC/M4A)
  - Resampling: `rubato` (matching target device sample rate, e.g. 48 kHz)
  - Normalization: loudness (LUFS / RMS / peak dB, calibrated against Soundpad's normalization findings in `docs/re/dsp-normalization.md`)
  - Real-time mixing: lock-free ring buffers between decode threads and real-time audio callbacks (zero allocations on audio thread)
  - Trim + fade-in/fade-out envelopes + waveform peak cache for the GUI editor
  - Live level metering (mic peak/RMS, soundboard peak/RMS)
  - Recorder: capture from mic or system loopback into WAV/FLAC clips
- **Platform backends**:
  - `linux_pipewire`: Creates a PipeWire virtual microphone node (`DeckPad Mic`) and links the selected physical mic + DeckPad playback stream into it.
  - `windows_apo`: Communicates with `deckpad-win-apo` over shared memory (ring buffer + control atomics), with a WASAPI/virtual-cable fallback backend for development without APO registration.
  - `macos_hal`: Communicates with `deckpad-macos-hal` over Mach/POSIX shared memory.

### `deckpad-streamdeck`
Direct native Elgato Stream Deck engine:
- **Hardware support**: Mini (3×2), Original/MK.2 (5×3), XL (8×4), Plus (4×2 + 4 dials + touchstrip), Neo (4×2 + info bar), Pedal (3 pedals) via `hidapi` / `elgato-streamdeck`.
- **Virtual decks**: Any custom `rows × cols` grid uses the exact same `DeckProfile` / `DeckPage` / `DeckKey` model, so the in-app grid can mirror a connected physical Stream Deck or act as an independent deck.
- **Key Renderer**:
  - Composites background color/image (PNG/JPEG/SVG/animated GIF frames), text overlay (font, size, alignment, outline), active/mute badge, and playback progress bar/ring.
  - Encodes to the exact pixel format/rotation/JPEG/BMP required by each hardware model.
- **Action Engine**:
  - Soundboard actions: Play/Toggle/Stop sound, Stop All, Pause/Resume, Switch Category, Volume Up/Down/Mute, Toggle Mic Mute, Routing Switch.
  - General actions: Folder/Page navigation, System Hotkey/Macro, Shell Command, Media Controls, OBS WebSocket (scene switch, source toggle, mute, record/stream).

### `deckpad-daemon`
Headless runtime orchestrating:
- `deckpad-audio` engine + device hot-plug handling
- `deckpad-streamdeck` USB hot-plug & event loop
- Global hotkeys + automatic PTT key simulation (holds configured PTT key while a sound is routed to mic)
- DeckPad native IPC server (Unix domain socket / Windows Named Pipe)
- Soundpad Remote Control compatibility endpoint (`\\.\pipe\sp_remote_control` on Windows, optional Unix socket on Linux/macOS)

### `deckpad-gui`
Native `egui` (`eframe`) desktop client:
- System tray icon (minimize to tray, quick stop-all, quit)
- Main workspace:
  - Left: Categories sidebar + `.spl` import/export
  - Center: Searchable sound list with hotkeys, duration, dB, drag-and-drop onto Stream Deck keys, and live level meters
  - Right / Tab: Visual Stream Deck editor & interactive virtual button grid (click to trigger, drag to rearrange, inspect/edit key visuals & actions)
  - Bottom / Modal: Waveform clip editor (trim handles, fade curves, normalize, gain) & built-in audio recorder

### `deckpad-cli`
Thin command-line client for controlling `deckpad-daemon` (`deckpad play`, `deckpad stop`, `deckpad list`, `deckpad deck`, `deckpad status`).

### `deckpad-win-apo`
Windows `cdylib` implementing `IAudioProcessingObject`, `IAudioProcessingObjectRT`, and `IAudioProcessingObjectConfiguration` (in-process COM server loaded by `audiodg.exe`), plus an elevated CLI helper to register/unregister the APO on target capture endpoints. Exact COM/FX registration and shared-memory layout are refined during the Windows RE phase (`docs/re/win-apo.md`).

### `deckpad-macos-hal`
macOS `AudioServerPlugIn` (`cdylib` packaged as `.driver` bundle in `/Library/Audio/Plug-Ins/HAL/`) exposing a `DeckPad Virtual Mic` device backed by shared memory from `deckpad-daemon`.

---

## 3. Phased Roadmap

1. **Phase 0 — Baseline & Scaffolding (Current)**
   - Architecture & RE playbook (`docs/architecture.md`, `docs/re-plan.md`)
   - Compiling multi-crate Cargo workspace with shared models, traits, IPC protocol, and unit tests
2. **Phase 1 — Windows Reverse Engineering (`rea` / `rust-anything`)**
   - Pull repo on Windows machine with local Soundpad copy in `re-inputs/`
   - Produce clean-room specs in `docs/re/` for `.spl`, Remote Control IPC, Windows APO, and DSP/normalization
3. **Phase 2 — Core Audio Engine & Linux/Windows Backends**
   - Implement `symphonia` + `rubato` + lock-free mixer + DSP normalization/trim/fade + recorder
   - Implement Linux PipeWire backend & Windows APO (+ WASAPI fallback)
   - Implement `.spl` parser/writer and Soundpad Remote Control pipe compatibility
4. **Phase 3 — Built-in Stream Deck Engine**
   - Implement USB HID hot-plug & key renderer for Mini, MK.2, XL, Plus, Neo, Pedal
   - Implement unified Deck/Profile/Page state, GIF/progress rendering, and actions (Soundboard, Hotkeys, Shell, Media, OBS)
5. **Phase 4 — Native `egui` GUI, Global Hotkeys & PTT**
   - Build `deckpad-gui` (library, waveform editor, recorder, virtual Stream Deck grid, drag-and-drop, tray)
   - Wire cross-platform global hotkeys and automatic PTT simulation
6. **Phase 5 — macOS CoreAudio HAL & Packaging**
   - Implement `deckpad-macos-hal`
   - Cross-platform installers/packages (Linux `.deb`/AppImage, Windows MSI/installer with APO helper, macOS `.pkg`/`.dmg`)
