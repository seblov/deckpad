# Soundpad DSP, Loudness Normalization, Mixing & Playback State Machine

Clean-room behavioural specification derived from the local **Soundpad 4.0.35** installation
(`Soundpad.exe`, `UniteFx.dll` v1.8.0, `SoundpadService.exe`, `TTS.dll`, language catalogues,
and the current user's `HKCU\Software\Leppsoft\Soundpad\MainFrame` preferences).

Nothing here is copied from Soundpad source or binaries. Addresses/functions are cited only as
provenance anchors (image-relative RVAs in `Soundpad.exe` unless stated otherwise).

---

## 1. Evidence Summary & Confidence

| Area | Evidence | Confidence |
|------|----------|-----------|
| Preference keys, defaults, clamps | `Config` load routine (RVA `0x95890`), registry snapshot | High |
| Loudness measurement (BS.1770-style) | K-weighting biquad coefficients, 400 ms/100 ms block loop, gating logic (`0x26ff60`, `0x26ed60`, `0x26e4e0`, `0x26f260`) | High |
| Normalization gain maths | Gain paths in playback (`0x28cdc0`), shared buffer normalizer (`0x26fa30`), recording finalize (`0x273e40`) | High for mic route; medium for the speakers-only target |
| APO voice + sound mixing | `UniteFx.dll` `APOProcess` (`0x67000`), config readers (`0x5430`, `0x5970`), Soundpad upload strings | High |
| Windows ducking | Registry path/read-write code (`0xcfa20`, `0x90f00`), UI help text | High |
| Playback states & end-of-sound rules | Status formatter (`0x1a1df0`), end-of-playback handler (`0x16bad0`..`0x16bb75`), RC command list | High |
| Auto Keys / PTT timing | `SoundpadService.exe` key-injection routine (`0x6370`), PTT delay wait (`0x262b60`), UI texts | Medium-high |
| Pause / seek internals, exact Auto Keys dispatch | Not fully decompiled | Low / unproven |

---

## 2. Audio Pipeline & Internal Sample Format

### 2.1 Decoding

- **Media Foundation** (`MFCreateSourceReaderFromURL`, `MFCreateSourceReaderFromByteStream`,
  `MFCreateSourceResolver`) is the general decoder/transcoder path for container formats such as
  MP3, M4A/AAC and WAV.
- Extension-routed special decoders (checked in `0x2716a0`): `.flac` → bundled
  `reference libFLAC 1.3.4`, `.ogg/.oga/.ogv/.ogx` → bundled Vorbis, `.opus` → bundled Opus.
- All decoded audio entering the DSP/analysis routines is **32-bit float PCM** (mono or stereo).
  Analysis helpers read/write `float` samples (`movss`/`mulss`/`addps`) and accumulate into
  `double`.

### 2.2 Two output paths

Soundpad renders one decoded stream to up to two independent sinks:

1. **Speakers (local monitor)** — per-playback WASAPI render thread created by `0x27a070`
   (`CoCreateInstance`, `AvSetMmThreadCharacteristicsW("Playback")`). PCM chunks are exchanged
   with it through a mutex-protected shared vector (`local_ufx_capture_vector_mutex`,
   per-playback named mutex `local_audio_mutex_<pid>_<thread>`).
2. **Microphone (virtual injection)** — `UniteFxControl` uploads PCM to every registered
   `UniteFx.dll` APO instance through shared memory:
   - Conversion: the PCM is converted by a Media Foundation *AudioFormatter* to the APO's
     capture format ("Convert N bytes (D ms) of sound data to target format (Channels,
     Samplerate, Bits per sample)").
   - Transfer: `Global\UniteFxTransferMutex1.8.0`, chunks up to **0x40000 bytes (256 KiB)**;
     per-APO transfer timeout starts at **50 ms**, or `0.5 * duration_ms / apo_count` when more
     than one APO instance is registered.
   - Sync objects: `Global\UniteFxMappingObject1.8.0`, `Global\UniteFxCallback1.8.0`,
     `Global\UniteFxControlCallback1.8.0`, `Global\UniteFxStopCallback1.8.0`,
     `Global\UniteFxUploadActiveMutex1.8.0`, `Global\UniteFxRegisterMappingObject1.8.0`.
   - The APO (`UniteFx.dll`) wraps the device's original APO and mixes the uploaded sound into
     the capture buffer (section 4).

**Note:** the DSP, loudness analysis and gain stages all operate at the decoded stream's native
sample rate and channel count. No resampling occurs before loudness analysis; conversion happens
only when uploading to the APO.

---

## 3. Loudness Measurement (Loudness Normalization Input)

Soundpad uses an **ITU-R BS.1770 style K-weighted, gated loudness** measure per channel.

### 3.1 K-weighting

A two-stage biquad is applied per channel using the standard BS.1770 48 kHz coefficients,
hard-coded in the analyser constructor (`0x26e4e0`, float32, direct-form-II state):

| Stage | b0 | b1 | b2 | a1 | a2 |
|-------|----|----|----|----|----|
| 1 (high shelf) | `1.5351249` | `-2.6916962` | `1.1983928` | `-1.6906593` | `0.7324808` |
| 2 (high-pass)  | `1.0` | `-2.0` | `1.0` | `-1.9900475` | `0.9900723` |

The coefficients are constant (`26e4e0`), independent of sample rate. (Whether the decode path
always resamples to 48 kHz before analysis is unproven; at other rates the filters are applied
with a frequency-axis error.)

### 3.2 Blocking, gating and result

- Block size: `0.4 × sample_rate` (400 ms), hop `0.1 × sample_rate` (100 ms) — 75 % overlap
  (derived from sample rate in `0x26e4e0`, constants 0.4 / 0.1).
- Per block, per channel: `ms = (1/N) Σ x²` over the K-weighted float samples (`0x26ff60`).
- Block loudness: `L = 10·log10(ms) − 0.691` (`0.691` is the BS.1770 offset; see
  `0x270160`/`0x26fb*`); blocks at or below zero mean-square are treated as `−112.0`.
- **Gate 1 (absolute):** blocks with `L > −70.0` are accumulated.
- **Gate 2 (relative):** threshold = `(10·log10(mean_ms_of_kept) − 0.691) − 10.0`; blocks above
  the threshold are averaged and converted with the same formula (`0x26ed60`).
- Silence / no valid blocks → `−112.0`. Per-channel results are stored at analyser `+0x48`
  (ch 0) and `+0x50` (ch 1).
- A second result computed over only the last 8 blocks is stored at `+0x38`/`+0x40` (not used
  for playback gain in the paths examined).
- A variant finalizer (`0x26efc0`, invoked from the recording pipeline `0x273e40`) gates first
  at `max(L) − 20 LU` and then at `mean − 10 LU`. Treat this as the recording-analysis variant.
- A *second* “volume” number is also computed without K-weighting as the plain dB of the raw
  block/channel mean-square (`10·log10(ms) − 0.691`, same floor).

### 3.3 The “Soundpad dB” display scale

All user-facing “dB” values are offset by **+112**:

```
soundpad_db = lufs_like_db + 112.0        (lufs_like_db ∈ [-112, …], floor -112 shown as 0)
lufs_like_db = soundpad_db - 112.0
```

Examples: `normalizeTargetDecibel 83` = **−29 LUFS**, `recordingTargetDecibel 89` = **−23 LUFS**,
`averageSoundfileDecibel 96` = **−16 LUFS**.

Stereo measured level shown/used outside the per-channel gain loop = arithmetic mean of left and
right channel dB (`(L+R)/2`, `0x6f559`, `0x270040`).

---

## 4. Normalization, Gain & Clipping Protection

### 4.1 Settings (HKCU\Software\Leppsoft\Soundpad\MainFrame)

| Key | Default | Range / notes |
|-----|---------|---------------|
| `normalizeVolume` | `1` | master switch for volume normalization |
| `normalizeTargetDecibel` | `83.0` | “Voice volume”; clamped **[59, 109]** → −53…−3 LUFS |
| `fixedVolumeAdjustmentDecibel` | `-15.0` | fixed gain; clamped **[−30, 30]** dB |
| `averageSoundfileDecibel` | `96.0` | cached average of analysed sounds (used for fixed-gain calculator) |
| `reduceOtherVolume` | `0` | enable Windows ducking of other apps |
| `windowsDuckingPreference` | `0x7fffffff` | 0..3 or unset (`INT_MAX`) |
| `delayPlaybackInMs` | `0` | PTT delay; **0..5000 ms** (negative → 0) |
| `captureLineDelayInMs` | `0` | Karaoke; **[−1000, 1000] ms** |
| `filterBlockVoice` | `0` | written to UniteFx APO registry (mutes mic while sound plays) |
| `autoNormalizeRecordings` | `1` | normalize recordings after capture |
| `recordingTargetDecibel` | `89.0` | clamped **[59, 109]** → −23 LUFS default |
| `playVolume` | `0..100` | speaker monitor volume only |
| `linearVolumeSlider` | `1` | linear vs logistic slider mapping |
| `continuePlayback`, `repeatFilePlayback`, `repeatListPlayback` | `0` | end-of-sound policy (section 7) |
| `autoStopByHotkey` | `1` | hotkey-triggered playback ignores repeat/continue |
| `playMode`, `playModeSwitchType`, `resumeInAnotherPlayMode` | `0` / `1` / `0` | routing presets |
| `autoKeysEnabled` | `1` | Auto Keys master switch |
| `allowDangerousAutoKeys` | — | allows modifiers/Ctrl/Alt/Shift/Win |

### 4.2 Dynamic mode (`normalizeVolume = 1`)

For each playback chunk, per channel `ch ∈ {0,1}`:

1. Base loudness `L_ch` = stored per-channel K-weighted loudness (section 3.2). If `L_ch ≤ −112`
   (unknown/silent), no gain is applied on that channel.
2. Target loudness `T` (LUFS):
   - **Microphone route active** (mic-only or mic+speakers): `T = normalizeTargetDecibel − 112`
     (default **−29 LUFS**).
   - **Speakers-only** (mic route not active): `T = 89.0 − 112 = −23 LUFS` (hard-coded constant
     `0x42b20000` placed in the play-request struct at offset `+0x6c`).
3. Slew-limited loudness tracking (per channel, initial value `−112` in the analyser object at
   `+0x180/+0x188`):
   ```
   delta = chunk_duration_ms * 0.5 / 200.0            // = duration_ms / 400, i.e. 2.5 LU per second
   if |T - prev| <= delta: new = T
   elif T < prev:          new = prev - delta
   else:                   new = prev + delta
   ```
4. Amplitude gain: `g_ch = 10 ^ ((T − new) / 20)` (computed as `pow(10, (T − new)/20)`).
5. Multiply every sample of channel `ch` in the working chunk by `g_ch` (in place, float32, no
   hard limiter).

Fixed-gain calculator (preferences “calculate”): `fixedVolumeAdjustmentDecibel =
clamp(voice − average_soundfile, −30, 30)`.

### 4.3 Fixed mode (`normalizeVolume = 0`)

`gain = 10 ^ (fixedVolumeAdjustmentDecibel / 20)` (constant for all samples/channels, default
−15 dB → ×0.1778). Implemented as a per-sample multiply; no channel dependence.

### 4.4 Recording normalization

After capture, if `autoNormalizeRecordings = 1`, the recording buffer is normalized to
`recordingTargetDecibel − 112` (default −23 LUFS) using the same per-channel buffer normalizer
(`0x26fa30`, slew `duration_ms/400`). Optional beginning/end silence trimming is separate
(`trimRecordingSilence`).

### 4.5 Clipping / limiting protection

- **No limiter, soft-clip or saturation stage** was found in playback gain application, the APO,
  or the recorder normalizer: gains are plain multiplicative scale factors on float32 samples;
  positive adjustments can exceed ±1.0 and are carried in float until the output device/APO
  conversion.
- The APO mixing stage likewise performs plain float addition (no clamp).
- For DeckPad: a true-peak/ceiling stage is our own addition and should be documented as a
  deliberate divergence (Soundpad relies on Windows/format conversion to clip).

### 4.6 Speaker monitor volume

`playVolume` (0..100 integer) controls only local speakers:
- `linearVolumeSlider = 1`: volume fraction `v = playVolume / 100` directly.
- `linearVolumeSlider = 0`: the slider value is treated as a logistic curve; on read the stored
  fraction is mapped by `(ln(v / (1 − v)) + 5) / 10` (equivalent to a logistic / dB-tapered
  slider). Volume changes are applied via the local playback audio session, not the mic path.
- `DoToggleMute` / `IsMuted` toggle the local speaker output only.

---

## 5. Voice Mixing & Dual Routing (UniteFx APO)

`UniteFx.dll` (v1.8.0) is an in-process COM APO loaded by `audiodg.exe` on selected capture
devices. It wraps the original device APO (`Original-Apo` registry value), calls the original
`APOProcess`, then mixes the uploaded Soundpad stream into the capture buffer
(`UniteFx::APOProcess`, RVA `0x67000` in `UniteFx.dll`).

### 5.1 Mixing equation (per frame, samples)

Let `mic[n]` be the output of the original APO (post-processing microphone signal) and `snd[n]`
the queued uploaded sound sample (already at device format, mono/stereo up to 2 channels):

```
micAmp = 10 ^ (min(MicAmpInDb, 30) / 20)         // linear; default 1.0 when registry absent

if sound buffer has samples:
    if blockVoice:
        out[n] = snd[n]                           // microphone voice fully replaced by sound
    else:
        out[n] = mic[n] * micAmp + snd[n]
else:
    out[n] = mic[n] * micAmp
```

- `MicAmpInDb` (`HKLM\SOFTWARE\Leppsoft\UniteFx\<device>,1\MicAmpInDb`) is a non-negative integer
  clamped to 30 dB, default 0 dB. Logged as “Changed mic amp to %.2f”.
- `FilterBlockVoice` (`HKLM\SOFTWARE\Leppsoft\UniteFx\<device>,1\FilterBlockVoice`, DWORD / “on”:
  “off”) enables the `blockVoice` branch for the whole APO instance. It is a global per-device
  registry value, not a per-sound property.
- When the sound buffer runs empty, output returns to `mic × micAmp`.
- No explicit clipping is applied in the APO.
- If a block is silent/invalid (APO buffer flag not valid) the mix is skipped and normal
  pass-through/format handling applies.

### 5.2 Routing semantics

A play request carries independent route flags (derived from `DoPlaySound(index, speakers, mic)`
or the active play-mode preset):

| Request flag | Meaning (verified from code paths) |
|---|---|
| bit 0 (`params[+0x38]`) | route to **microphone** (APO upload; triggers PTT delay and dynamic target 83) |
| bit 1 (`params[+0x1c]`) | route to **speakers** (local WASAPI monitor) |

- **Default play mode** = both routes when neither override is given. `DoPlaySound(i, true,
  false)` = speakers only, `DoPlaySound(i,false,true)` = mic only.
- `playMode` (0..2+) is a routing preset toggling which route is active; `playModeSwitchType`
  controls whether the hotkey cycles among all/default+mic/default+speakers/speakers+mic.
  (`resumeInAnotherPlayMode` lets a paused sound resume through a different route set.)
- **Mode switch hotkeys** / `Set play mode to …` change the route flags; `autoStopByHotkey`
  overrides repeat/continue for hotkey-triggered sounds.
- **Voice-activation pre-sound** (`playVoiceActivationSound`, file `voiceActivationSoundFile`,
  default `\sounds\white_noise.mp3`; UI: “Triggers other application's voice activation by
  playing the below selected sound to others before the real sound”): when enabled, the
  configured file is loaded and played first through the mic route (and through speakers if the
  main sound does), with +0x62 off → **not** dynamically normalized (gain 1.0). The real sound
  starts afterwards.
- **Karaoke / capture-line delay** (`captureLineDelayInMs`, ±1000 ms, default 0): applied only to
  the microphone route when both routes are active; positive values start sound on the mic later
  than on speakers, negative values (recommended −500 ms with Windows ducking) start it earlier
  to hide the surrounding 1 s ducking fade. The code uses the absolute value `|delay|` in the
  route timing check.

### 5.3 Reducing other applications' volume (ducking)

- `reduceOtherVolume = 1` makes Soundpad write `windowsDuckingPreference` to
  `HKCU\Software\Microsoft\Multimedia\Audio\UserDuckingPreference` (DWORD 0..3):
  - `0` = mute all other sounds
  - `1` = reduce other sounds by 80 % (Windows default when value missing)
  - `2` = reduce other sounds by 50 %
  - `3` = do nothing (restored when the option is disabled or preference unset)
- This is the standard Windows communication-ducking mechanism: the OS applies a 1 s fade-out /
  1 s fade-in to other applications; it does not alter Soundpad's own mixer. It applies while a
  sound is playing (the local playback object receives `reduceOtherVolume` at `+0xd4`).

---

## 6. Owner's Format & Loudness Quick Reference

| Quantity | Value |
|----------|-------|
| Internal PCM | float32, native rate/channels |
| APO upload format | capture device format (channels, sample rate, bits per sample), converted via MF AudioFormatter |
| Chunk size cap | 0x40000 bytes; transfer timeout 50 ms (or 0.5·duration/APOs) |
| Loudness | BS.1770 K-weighting + 400 ms/100 ms blocks, −70 abs gate, −10 rel gate, floor −112 |
| Loudness → display dB | +112 |
| Dynamic target (mic) | `normalizeTargetDecibel − 112` (default −29 LUFS) |
| Dynamic target (speakers-only) | `89 − 112 = −23 LUFS` (hard-coded) |
| Fixed gain | `10^(fixedVolumeAdjustmentDecibel/20)`, clamp ±30 dB, default −15 dB |
| Dynamic slew | `|Δ| ≤ duration_ms/400` LU per chunk (2.5 LU/s), per channel |
| Recording target | `recordingTargetDecibel − 112` (default −23 LUFS) |
| Mic amp (APO) | `10^(min(MicAmpInDb,30)/20)` |
| PTT delay | 0..5000 ms, mic route only, 20 ms cancellable sleep slices |
| Karaoke delay | ±1000 ms on mic route |
| Ducking | UserDuckingPreference 0/1/2/3 (mute / −80 % / −50 % / off) |

---

## 7. Playback State Machine

### 7.1 States (API `GetPlayStatus`)

`GetPlayStatus` maps internal state `[+0x30]` (`0x1a1df0`):

| Value | Status string | Meaning |
|-------|---------------|---------|
| 0 | `STOPPED` | idle / no active playback |
| 1 | `PLAYING` | audio streaming |
| 2 | `PAUSED` | paused (resumable; can resume in another play mode if `resumeInAnotherPlayMode`) |
| 3 | `SEEKING` | transient state during seek/jump |

Persisted in `HKCU\...\MainFrame\session`: `playStatus` (0), `positionInMs` (−1), `playedRow`,
`selectedRow`, `control` (23), `scrollPos`, `selectedCategory` (`preserveSession` restores).

### 7.2 Commands & transitions

Remote Control / hotkeys / GUI expose:
`DoPlaySound(i[,speakers,mic])`, `DoPlaySoundFromCategory`, `DoPlayRandomSound[FromCategory]`,
`DoPlayNextSound`, `DoPlayPreviousSound`, `DoPlaySelectedSound`, `DoPlayCurrentSoundAgain`,
`DoPlayPreviouslyPlayedSound`, `DoStopSound`, `DoTogglePause`, `DoJumpMs(Δ)`, `DoSeekMs(pos)`,
plus recording commands (`DoStartRecording[Speakers|Microphone]`, `DoStopRecording`).

- **Play**: builds a play-request (decode + format, routing flags, normalization/fixed gain,
  voice-activation pre-sound, PTT delay, karaoke delay) and starts the stream.
- **Stop-previous (default)**: Any playback routed to the **microphone** first calls the APO
  control's `StopInternal` (“Stop all playback”: signals `UniteFxStopCallback`, stops upload
  threads and waits for them). Speaker playback is replaced as well. Therefore **Soundpad
  supports one active playback stream per output; overlapping concurrent sounds are not
  supported** in the default player (DeckPad's `PlaybackMode::Overlap` is a DeckPad extension).
- **Loop** = `repeatFilePlayback = 1`: at natural end, the same sound restarts.
- **Queue / continue** = `continuePlayback = 1`: at natural end, the next sound in the list (or
  random when the trigger requested random) is started. `repeatListPlayback = 1` wraps at the
  end of the list.
- **Auto stop by hotkey** = `autoStopByHotkey = 1` (default): if the sound was triggered by a
  hotkey, repeat/continue settings are ignored and playback stops at end (confirmed at
  `0x16bad7`..`0x16bc8d`).
- End-of-sound decision order observed (`0x16bad0`+): (1) hotkey && autoStop → stop;
  (2) `repeatFilePlayback` → replay same; (3) else if (trigger was hotkey/random or
  `continuePlayback`) → next/random sound (respecting `repeatListPlayback` wrap); (4) else stop.
- **Pause/Resume**: `DoTogglePause` (status 1↔2). Resuming in another route is permitted only
  when `resumeInAnotherPlayMode = 1` (UI: “A paused sound can be resumed on speakers and
  microphone although it was originally played on speakers only.”).
- **Seek/Jump**: `DoSeekMs` (absolute) / `DoJumpMs` (relative) → transient `SEEKING`; playback
  position is reported in ms (`GetPlaybackPositionInMs`, duration via `GetPlaybackDurationInMs`).
  Slider refresh rate `seekSliderFps` (default 60).
- **Trim / Fade**: the normal player applies no trim or fade envelope. The Sound Editor
  (AudioEditFrame) provides non-destructive-until-saved edits (`Fade-in`, `Fade-out`, cut, crop,
  reverse, gain/normalize target, `targetDecibel`); recordings optionally trim leading/trailing
  silence and auto-normalize.
- **Mute speakers**: toggles local monitor only; soundboard injection to the mic is unaffected.

---

## 8. Hotkeys, Auto Keys & Push-to-Talk Timing

### 8.1 Push-to-Talk delay (`delayPlaybackInMs`, 0..5000 ms)

- Purpose (UI): “Delays the playback of sounds so you have time to press your voice application's
  Push-to-Talk hotkey.” UI note: “Playback on speakers only is not affected by the delay.”
- Verified: applied in the play-request builder only when the microphone route flag is set and the
  value > 0; implemented as a cancellable wait loop (`0x262b60`): sleeps in **20 ms** slices while
  checking a live/cancel byte, until `delayPlaybackInMs` has elapsed. Speaker output is started
  without waiting. The wait happens before microphone upload/streaming starts.

### 8.2 Auto Keys (automatic key simulation via `SoundpadService.exe`)

Soundpad's PTT-style key injection is the **Auto Keys** feature, executed in the helper process
`SoundpadService.exe` (shared memory `Local\SoundpadServiceMem`, callbacks
`Local\SoundpadServiceCallback[2]`, single instance `Global\SoundpadServiceSingleInstanceMutex`).
Key injection uses `SendInput` with a low-level keyboard hook and raw-input tracking for
relative keys; every injected key press is state-tracked and released on stop/cancel.

Configuration per key (`/MainFrame/AutoKeys`, `enabled`, `onlyByHotkey`, `type`, `condition`,
`apps`):
- **How to press** (`type`):
  - `type = 0` — **“Press and hold”**: key-down when the sound starts playing, held for the whole
    playback, key-up on stop/end (`0x6370(dl=1)` on start, `0x6370(dl=0)` on release from
    `0x6250`).
  - `type = 1` — **“Press before and after”**: a tap on start and a tap at end; each tap is
    `key-down → Sleep(20 ms) → key-up` (`0x6469`-`0x66cf`). A final 20 ms settle occurs after the
    sequence.
- **Conditions**: always; only if sound is played by hotkey; only if play mode is not default;
  only when sounds are played on microphone; only while a configured application is running /
  is the foreground application / foreground is fullscreen. Failure reasons are logged (e.g.
  “Wrong play mode. Press only if sounds are played on microphone.”, “Auto Keys are disabled.”).
- **Safety**: `allowDangerousAutoKeys` gates Ctrl/Alt/Shift/Win modifiers; default forbids them
  (system shortcut injection). `passThroughHotkey` lets trigger hotkeys reach other apps.
- **Enable/disable hotkeys**: `Auto Keys enabled/disabled`, `Hotkeys enabled/disabled` toasts;
  `autoKeysEnabled` / `hotkeysEnabled` persisted; `rememberHotkeysEnabled` restores across runs.
- **Serialization**: a busy byte flag is set with `xchg` while keys are injected (`0x6370`);
  repeated trigger events are queued rather than interleaved.

**Unproven:** exact latency between Soundpad deciding to play and SoundpadService injecting the
key-down (shared-memory notification path), and the release ordering when `blockVoice` or pause
is used. Observed constants: 20 ms tap pulse, 20 ms post-sequence settle.

### 8.3 Relation to DeckPad automatic PTT

DeckPad's `ptt_key` should emulate the **Press-and-hold** Auto Key:
1. On starting a sound routed to the mic: key-down (unless already held by a previous mic sound),
   then wait any configured PTT delay (default: press key first, then start audio; or start
   immediately if the key is already physically held).
2. Keep the key down while any sound is actively routed to the microphone (including karaoke
   delay and queue/repeat continuations).
3. Key-up when the last mic-routed playback reaches STOPPED (natural end, stop, error, or route
   change to speakers-only). For "press before and after" style, send a 20 ms tap before and
   after instead.
4. Respect the same conditions (only-by-hotkey, app-running/foreground/fullscreen, play mode)
   and never inject Ctrl/Alt/Shift/Win unless explicitly allowed.

---

## 9. Clean-Room Implementation Guidance (`crates/deckpad-audio`)

### 9.1 Keep / extend what exists

- Keep `db_to_linear`, `linear_to_db`; `db_to_linear` matches `10^(dB/20)`.
- Jitter/limiter: replace `mix_frame_soft_clip`'s `tanh` with linear float sum + separate
  optional ceiling (Soundpad has no tanh; tanh changes timbre even below 0 dBFS).
- `AudioConfig.auto_normalize_db` default should be aligned with the Soundpad scale: if used as
  LUFS, default target = `-29.0` (equiv. Soundpad 83 dB) for mic, `-23.0` for speakers-only; if
  kept as a Soundpad dB value, subtract 112 before use.

### 9.2 Suggested pure-Rust modules (numeric tests)

1. **`loudness` (BS.1770 meter)**
   - `struct KWeight { s1: Biquad, s2: Biquad }` per channel; design at *actual* sample rate
     (recommended improvement over Soundpad's fixed 48 kHz coefficients; document divergence).
   - `LoudnessMeter::push(&[f32])` in blocks of `0.4·sr` with hop `0.1·sr`; store `(ms, L)`.
   - `fn gated_loudness(blocks) -> f64`: abs gate `−70`, rel gate `mean − 10`, offset `−0.691`,
     floor `−112`; test with synthetic 1 kHz sine: `0 dBFS sine → ≈ −3.01 LUFS`.
   - `struct Analyzer { per_channel_db: [f64;2], smoothed_db: [f64;2] }`.
2. **`normalize`**
   - `fn dynamic_gain(target_db: f64, smoothed_db: &mut f64, delta: f64) -> f32` with slew
     `delta = duration_ms / 400.0`, gain `10^((target − smoothed)/20)`.
   - `fn fixed_gain(db: f32) -> f32`; `fn apply_gain(buf: &mut [f32], channels: u16, gains: &[f32])`.
   - Constants: `DB_OFFSET = 112.0`, `SPEAKERS_ONLY_TARGET_LUFS = -23.0`,
     `FLOOR_LUFS = -112.0`, clamps `TARGET_DB [59,109]`, `FIXED_DB [-30,30]`, `PTT_DELAY_MS
     [0,5000]`, `KARAOKE_MS [-1000,1000]`.
   - Tests: 1 kHz sine at −20 dBFS with target −29 → gain ≈ +9 dB; stereo channels tracked
     independently; slew never exceeds `duration_ms/400`; fixed −15 dB → ×0.17783.
3. **`mixer` (APO equivalent)**
   - Per frame: `out = (block_voice && sound_available) ? snd : mic * mic_amp + snd`.
   - `mic_amp = 10^(min(db, 30)/20)`.
   - Unit test: `mic_amp` 0 dB, mic 0.2 + sound 0.3 → 0.5; `block_voice` → 0.3 only when sound
     remains; no saturation.
4. **`state` (playback state machine)**
   - `enum PlayState { Stopped=0, Playing=1, Paused=2, Seeking=3 }`.
   - `enum Route { Mic, Speakers }` bitset (`bit0=Mic, bit1=Speakers`), default both.
   - `enum EndPolicy { Stop, LoopFile, ContinueQueue, LoopList }` resolved with priority:
     hotkey && auto_stop_by_hotkey → Stop; repeat_file → LoopFile; continue → next/random;
     repeat_list → wrap; else Stop.
   - Stop-previous on new play; DeckPad's `Overlap`/`Queue` are extensions: implement overlap as a
     second voice in the mixer with per-voice gain; document as additive to Soundpad parity.
   - Pause/resume preserves position; resume respects `resume_in_another_play_mode`.
5. **`ptt` / auto-keys**
   - Hold: keydown on mic-routed start, keyup on last mic-routed stop; tap: 20 ms down/up with
     20 ms post-settle; serialized with an atomic busy flag; PTT delay wait in 20 ms slices and
     cancellable (store a generation/atomic flag per sound).
   - Never block the audio callback thread; the delay runs on the play-request task.
6. **`ducking`**
   - Windows: write/restore `UserDuckingPreference` (0/1/2/3) only when enabled; Linux/macOS:
     optional native duck of other sinks (application-level), not required for parity.
7. **`formats`**
   - Decode to `f32` at native rate/channels; K-weight/analyze at native rate; resample with
     `rubato` only at the device boundary (APO/WASAPI format conversion), matching Soundpad's
     "convert at upload" behaviour. Chunk upload buffer 256 KiB, 50 ms timeout per transfer.

### 9.3 Divergences to call out in code/docs

- Real-time true-peak limiter (Soundpad has none; add if preventing digital overs is desired).
- Sample-rate-aware K-weighting (Soundpad hard-codes 48 kHz coefficients).
- Overlap/Queue modes are DeckPad extensions beyond Soundpad's single-stream default.
- Config keys: DeckPad keeps its own TOML schema; map compatibility values in a separate
  adapter (`normalizeTargetDecibel ↔ auto_normalize_db` with the −112 offset).

---

## 10. Open Questions / Unproven Details

1. Pause/seek implementation details (ring-buffer position handling, exact `SEEKING` duration).
2. Exact `playMode` numeric → route matrix for all values and `playModeSwitchType` combinations.
3. Whether `averageSoundfileDecibel` is updated automatically after analysis or only via the
   "calculate" button (UI text says calculation analyses the whole sound list).
4. Whether the `26efc0` gating variant (max−20 LU, then −10 LU) is also used for some file
   analyses or only for recordings; the file-playback path observed uses `26ed60`
   (−70 abs / −10 rel).
5. APO byte layout of the shared-memory upload blocks and exact chunking cadence (Workstream C /
   win-apo scope).
6. Auto Keys dispatch latency from the GUI process to `SoundpadService.exe` and exact ordering
   of key-up vs last audio frame.
7. Low-sample-rate / >64 kHz behaviour: `nSamplesPerSec` is read as a 16-bit word in the
   normalizer delta formula (fine for 44.1/48 kHz; higher rates need verification).
