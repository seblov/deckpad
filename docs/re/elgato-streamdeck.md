# Elgato Stream Deck Clean-Room Specification

Clean-room behavioral and format specification derived from offline inspection of a local Elgato Stream Deck 7.1 Windows installation (`StreamDeck.exe`, built-in plugin manifests, and exported `.streamDeckProfile` archives). No proprietary binaries, DLLs, icons, or disassembly dumps are included.

---

## 1. Architecture Overview

Elgato Stream Deck is a native Qt6 desktop application (`StreamDeck.exe`) with four core subsystems:

1. **USB HID Device Layer:** Enumerates Elgato USB HID devices (VID `0x0FD9`), polls key/dial/touch input reports, pushes JPEG/BMP key images and touch-strip slices, and controls brightness/sleep/reset via HID Feature Reports.
2. **Profile & Page/Folder Store (`ProfilesV2` / `ProfilesV3`):** Persists per-device profiles on disk as `<UUID>.sdProfile/` bundles with root `manifest.json` + per-page/folder `Profiles/<UUID>/manifest.json` + `Images/`.
3. **Action & Multi-Action Runtime:** Executes built-in system actions (hotkeys, text typing, app open/close, URLs, multimedia, brightness, sleep, timers, soundboard, page/folder/profile navigation, multi-actions/delays/switches/random).
4. **Plugin WebSocket Host:** Spawns `.sdPlugin` executables/Node scripts with `-port`, `-pluginUUID`, `-registerEvent`, `-info` and bridges key/dial events and image/title updates over localhost WebSocket JSON.

---

## 2. Supported Hardware Models & HID Capabilities

| Model | Model Code | USB PID (VID `0x0FD9`) | Grid (Rows × Cols) | Key Icon Size | Image Format | Extra Controls |
|---|---|---|---:|---:|---|---|
| Stream Deck Original (v1) | `20GAA9901` | `0x0060` | 3 × 5 (15) | 72 × 72 | BMP (rotated 180°, BGR) | — |
| Stream Deck Mini | `20GAI9901` | `0x0063` / `0x0090` | 2 × 3 (6) | 80 × 80 | BMP (rotated 90° CCW) | — |
| Stream Deck XL (v1 / v2) | `20GAT9901` | `0x006C` / `0x008F` | 4 × 8 (32) | 96 × 96 | JPEG (rotated 180°) | — |
| Stream Deck MK.2 | `20GBA9901` | `0x0080` | 3 × 5 (15) | 72 × 72 | JPEG (rotated 180°) | — |
| Stream Deck Pedal | `20GBF9901` | `0x0086` | 1 × 3 (3) | — | None | 3 foot pedals |
| Stream Deck+ | `20GBD9901` | `0x0084` | 2 × 4 (8) | 120 × 120 | JPEG (no flip) | 4 rotary dials + 800×100 touch strip |
| Stream Deck Neo | `20GBJ9901` | `0x009A` | 2 × 4 (8) | 96 × 96 | JPEG (rotated 180°) | 2 touch points + 248×58 infobar |

### HID Protocol Rules
- **Key image packets (v2 / MK.2 / XL / Plus / Neo):** Report ID `0x02`, command `0x07`, key index, final-chunk flag (`0`/`1`), payload length (u16 LE), chunk index (u16 LE), up to 1016 bytes of JPEG payload per 1024-byte HID output report.
- **Brightness (v2+):** Feature report `0x03`, `0x08`, `percent (0..=100)`.
- **Reset / Sleep (v2+):** Feature report `0x03`, `0x02` resets LCDs to boot logo; setting brightness `0` or sending blank black JPEG frames blanks unused key slots when switching pages/folders.
- **Key state input report (v2+):** Report ID `0x01`, command `0x00`, key count (u16 LE), followed by 1 byte per key (`0x00` released, `0x01` pressed).

---

## 3. `.streamDeckProfile` Archive & `.sdProfile` Schema (v2.0 & v3.0)

### Exported `.streamDeckProfile` ZIP Layout
Stream Deck 6.5+ / 7.x exports profiles as standard Deflate ZIP archives:
```text
package.json
Profiles/
  <PROFILE-UUID>.sdProfile/
    manifest.json
    Images/
    Profiles/
      <PAGE-OR-FOLDER-UUID>/
        manifest.json
        Images/
          <HASH>.png
```
Earlier exports omit `package.json` and place `<PROFILE-UUID>.sdProfile/manifest.json` directly at archive root.

### Root `manifest.json`
- `Name`: Profile display name.
- `Device`: `{ "Model": "20GAT9901", "UUID": "<device-id>" }`.
- `Pages`:
  - `Pages`: Ordered list of top-level page UUIDs (**primary visible pages**).
  - `Default`: Internal empty template page UUID (in v3.0 often contains `Actions: null` and must NOT override `Pages.Pages`).
  - `Current`: Last active page UUID (may be all-zeros `00000000-...`).
- **Case sensitivity:** `manifest.json` stores UUIDs in lowercase while ZIP/disk subdirectories under `Profiles/` are uppercase; resolvers must match folder names case-insensitively while rejecting path traversal (`..`, root, prefixes).

### Page / Folder `manifest.json`
- `Controllers`: Array of controller objects (`Type: "Keypad"` or `"Encoder"`).
- `Actions`: Map of `"<col>,<row>"` (0-indexed) to action objects, or `null` on empty pages.
- Linear key index conversion: `index = row * cols + col`.
- Each action object contains:
  - `UUID`: Built-in or plugin action identifier.
  - `Name`: Action display name.
  - `Settings`: JSON object (or `null`) with action-specific parameters.
  - `States`: Array of state visuals (`Title`, `Image`, `TitleColor`, `FontSize`, `ShowTitle`, `TitleAlignment`). `Image` is relative to the page directory (e.g. `Images/<HASH>.png`).

### Folder Navigation Model
Folders are stored as sibling UUID directories inside `<PROFILE-UUID>.sdProfile/Profiles/` alongside top-level pages:
- **Enter folder:** `com.elgato.streamdeck.profile.openchild` with `Settings.ProfileUUID` pointing to the child folder's UUID.
- **Exit folder:** `com.elgato.streamdeck.profile.backtoparent` (typically at `0,0` in every child folder) returns to the parent page/folder on a navigation stack.

---

## 4. Built-In Action Catalog (Stream Deck 7.1)

| Category | Action UUID | Behavior |
|---|---|---|
| Navigation | `com.elgato.streamdeck.profile.openchild` | Open child folder (`Settings.ProfileUUID`) |
| Navigation | `com.elgato.streamdeck.profile.backtoparent` | Pop folder stack back to parent |
| Navigation | `com.elgato.streamdeck.page.next` / `.previous` / `.goto` / `.indicator` | Top-level page cycling, direct jump, and page badge |
| Navigation | `com.elgato.streamdeck.profile.rotate` | Switch active profile on the device |
| Multi-Action | `com.elgato.streamdeck.multiactions.routine` | Run sequential sub-actions (`Actions[0].Actions`) |
| Multi-Action | `com.elgato.streamdeck.multiactions.routine2` | Toggle between two sub-action lists (State 0 / State 1) |
| Multi-Action | `com.elgato.streamdeck.multiactions.random` | Execute one random sub-action |
| Multi-Action | `com.elgato.streamdeck.multiactions.delay` | Sleep `Settings.Delay` milliseconds between steps |
| System | `com.elgato.streamdeck.system.hotkey` / `.hotkeyswitch` | Synthesize OS keyboard chord (or toggle between 2 chords) |
| System | `com.elgato.streamdeck.system.text` | Type UTF-8 text string (+ optional Enter) |
| System | `com.elgato.streamdeck.system.open` / `.openapp` / `.close` | Launch file/app or terminate target app |
| System | `com.elgato.streamdeck.system.website` | Open URL in default browser |
| System | `com.elgato.streamdeck.system.multimedia` | OS media transport & volume keys |
| System | `com.elgato.streamdeck.system.keybrightness` | Set/step hardware LCD brightness |
| System | `com.elgato.streamdeck.system.sleep` | Blank hardware LCDs until next key press |
| System | `com.elgato.streamdeck.system.timer` / `.digitaltime` | Countdown timer / live clock key |
| Soundboard | `com.elgato.streamdeck.soundboard.playaudio` / `.stopaudioplay` | Built-in audio clip play/stop |
| Third-Party (BarRaider Soundpad) | `com.barraider.soundpadplay` / `.soundpadstop` / `.soundpadplayrand` | Trigger Soundpad clip by `Settings.soundIndex` (name in `Settings.sounds`) or stop all |

---

## 5. DeckPad Parity Requirements

To provide native, full-featured Stream Deck control without requiring Elgato's software:
1. **Single Unified Profile Model:** Physical USB Stream Decks and the Virtual Deck share the same `DeckProfile` (multi-page + folders + icons + full `DeckAction` set), persisted per device serial/model in `decks.json` and synced to `deckpad-daemon`.
2. **Hardware Page & Folder Execution:** Pressing a folder (`SwitchPage` / `OpenFolder`) or `Back` (`NavigateBack` / `SwitchPage`) key on physical hardware updates the active page in `deckpad-daemon` and immediately re-uploads all key LCD images (blanking empty slots so stale icons never ghost).
3. **Visual Key Icons & Folder UX:** Both the GUI grid and physical LCDs render each key's icon (`icon_path`) + label + active/mute state; folders open via clicking/breadcrumbs instead of cramming all child folders into a flat tab bar.
4. **Direct Soundboard-to-Deck Binding:** Right-clicking any sound in the Soundboard list allows selecting target Stream Deck, target page/folder, and visual key slot to bind and immediately upload to hardware.

---

## 6. Plugin Runtime & WebSocket Host Protocol (SDK v2 / v3)

Derived from clean-room REA inspection of `StreamDeck.exe` (7.1) and local `.sdPlugin` manifests.

### Plugin Bundle Layout & Discovery
- **Directories:** Built-in plugins live in `<InstallDir>/Plugins/*.sdPlugin`; user plugins live in `%APPDATA%/Elgato/StreamDeck/Plugins/*.sdPlugin` (Windows) or `~/Library/Application Support/com.elgato.StreamDeck/Plugins/*.sdPlugin` (macOS). Distributable archives use `.streamDeckPlugin` (ZIP containing one `<reverse.dns>.sdPlugin/` root folder).
- **Manifest (`manifest.json`):** Standard SDK v2/v3 bundles contain plain UTF-8 JSON with `UUID`, `Name`, `Author`, `Version`, `Description`, `Category`, `Icon`, `CodePath`, `CodePathWin`, `CodePathMac`, `Nodejs` (`{ "Version": "20" }`), `SDKVersion` (`2` or `3`), `PropertyInspectorPath`, and `Actions[]` (`UUID`, `Name`, `Tooltip`, `Icon`, `Controllers`, `States`, `Encoder`, `SupportedInMultiActions`).
- **Marketplace Encryption Note:** Stream Deck 7.x Marketplace-installed plugins may wrap `manifest.json` with an `ELGATO` binary header; clean-room hosts must detect this header gracefully and report Marketplace-encrypted bundles rather than failing to scan open `.sdPlugin` bundles.

### Process Launch Contract
The host binds a localhost WebSocket server (`ws://127.0.0.1:<port>`) and spawns each plugin's `CodePathWin`/`CodePathMac`/`CodePath` (or `node <CodePath>` for `.js`/`.mjs`/`.cjs` SDK v3 bundles) with CLI arguments:
```text
-port <port> -pluginUUID <uuid> -registerEvent registerPlugin -info <json>
```
The `-info` JSON supplies `application` (platform, version, language), `plugin` (uuid, version), `devicePixelRatio`, `colors`, and `devices[]` (`id`, `name`, `size: { columns, rows }`, `type`).

### WebSocket JSON Event Protocol
- **Registration:** Plugin sends `{ "event": "registerPlugin", "uuid": "<pluginUUID>" }` (or `registerPropertyInspector` for Property Inspector views).
- **Host → Plugin Events:** `willAppear`, `willDisappear`, `keyDown`, `keyUp`, `dialDown`, `dialUp`, `dialRotate`, `touchTap`, `titleParametersDidChange`, `didReceiveSettings`, `didReceiveGlobalSettings`, `deviceDidConnect`, `deviceDidDisconnect`, `applicationDidLaunch`, `applicationDidTerminate`, `systemDidWakeUp`, `propertyInspectorDidAppear`, `propertyInspectorDidDisappear`, `sendToPlugin`.
- **Plugin → Host Commands:** `setTitle`, `setImage` (base64 data URI), `setState`, `setSettings`, `getSettings`, `setGlobalSettings`, `getGlobalSettings`, `showAlert`, `showOk`, `openUrl`, `logMessage`, `switchToProfile`, `setFeedback`, `setFeedbackLayout`, `setTriggerDescription`, `sendToPropertyInspector`.
