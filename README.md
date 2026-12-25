# DeckPad

**DeckPad** is a cross-platform Rust soundboard and native Elgato Stream Deck controller—a clean-room re-implementation of Soundpad's capabilities and compatibility surface (`.spl` soundlists, Remote Control IPC, and Windows APO mic injection), informed by binary reverse engineering using `rea` and `rust-anything`.

## Goals

- **Cross-platform microphone audio injection**
  - **Linux**: PipeWire virtual microphone / sink-source graph
  - **Windows**: Native Audio Processing Object (`deckpad-win-apo`) with elevated COM registration helper, plus a virtual-device/WASAPI fallback
  - **macOS**: CoreAudio `AudioServerPlugIn` HAL virtual microphone (`deckpad-macos-hal`)
- **Full Soundpad feature parity**
  - Dual routing (Mic + Speakers, Mic only, Speakers only), mic mute/ducking during playback, overlap/stop/loop/queue modes
  - Pure-Rust decoding (`symphonia`) & resampling (`rubato`), auto-normalization (dB/LUFS), per-sound gain, trim, fade in/out
  - Global hotkeys + automatic Push-to-Talk (PTT) simulation
  - Built-in sound recorder & waveform clip editor
  - `.spl` soundlist import/export and Soundpad Remote Control API compatibility
- **Built-in Elgato Stream Deck support (no Elgato software required)**
  - Direct USB HID support across Mini, Original/MK.2, XL, Plus, Neo, and Pedal
  - Unified Deck / Profile / Page model shared between physical Stream Decks and an in-app virtual button grid
  - Live key rendering (icons/SVG, animated GIFs, text overlays, playback progress, active/mute state)
  - Soundboard actions + folders/pages, system hotkeys, shell commands, media/volume, and OBS WebSocket
- **Headless Daemon + Native GUI**
  - `deckpad-daemon` owns audio, USB HID, hotkeys, and local IPC
  - `deckpad-gui` (`egui`/`eframe`) connects to the daemon with system tray support
  - `deckpad-cli` provides scripting and debugging control

## Workspace Layout

```text
crates/
├── deckpad-core         # Shared domain models, config, .spl model, IPC protocol
├── deckpad-audio        # Audio engine traits, DSP/mixer pipeline, platform backends
├── deckpad-streamdeck   # Unified Deck/Profile/Page model, USB HID driver, key renderer
├── deckpad-daemon       # Headless background service (audio, HID, hotkeys, IPC, RC pipe)
├── deckpad-gui          # Native egui/eframe desktop app + system tray + virtual deck
├── deckpad-cli          # Thin CLI client talking to deckpad-daemon
├── deckpad-win-apo      # Windows Audio Processing Object (COM DLL + registration helper)
└── deckpad-macos-hal    # macOS CoreAudio AudioServerPlugIn (HAL virtual mic)
docs/
├── architecture.md      # Full system architecture & implementation roadmap
├── re-plan.md           # Reverse-engineering playbook for rea / rust-anything
└── re/                  # Clean-room RE specifications (NO proprietary binaries)
```

## Clean-Room Policy

Proprietary binaries, installers, and raw reverse-engineering databases are strictly gitignored (place local copies in `re-inputs/` on your analysis machine). Only clean-room specifications, protocol documentation, and synthetic test fixtures belong in `docs/re/`.

## Quick Start

```bash
cargo check --workspace
cargo test --workspace
```

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
