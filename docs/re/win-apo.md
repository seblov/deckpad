# Windows APO Microphone Injection — Clean-Room Specification (Workstream C)

Status: Phase 1 architecture & behavioral specification, derived only from observable
interfaces, metadata, strings, registry contracts, and log behavior of the local
Soundpad installation. This document intentionally contains no disassembly listings,
binary contents, or raw log dumps.

Companion workstreams: [`.spl` format](spl-format.md), [Remote Control API](remote-control-api.md),
[DSP & normalization](dsp-normalization.md).

---

## 1. Evidence Base

| Artifact | Size | Architecture | SHA-256 | Notes |
|---|---:|---|---|---|
| `Soundpad/UniteFx.dll` | 589,552 | PE32+ x64 | `4002fb13f28e0f402f3ea375be22962c36abc46430ac098e97f040b829216570` | FileVersion 1.8.0; RTTI names `UniteFx`, `UniteFxAggregate`, `CBaseAudioProcessingObject`; non-pageable `RT_CODE` section contains real-time processing entry |
| `Soundpad/UniteFx-ARM.dll` | 592,624 | PE32+ ARM64 | `0cf322f1d1e74b338ff15d2163be9ffc3f7639efd17ae07df355b718037eb5ae` | Same 4 exports, same registration/transport strings; Built as `UniteFx.dll` (export directory name) |
| `Soundpad/Soundpad.exe` | 12,245,232 | PE32+ x64 | `7c3249269bd6f33f6826a002b41b93c9f0fdb69b1c32b3d0f47aa039feadab4b` | Client application and APO installation orchestrator |
| `Soundpad/SoundpadService.exe` | 564,976 | PE32+ x64 | `ea1fe386d62420f945e4e7f877d58e68c7a3a15560ddd155b0874e8774df9c80` | "Soundpad Client Service" elevated helper; no PE exports |
| `Soundpad/installscript.vdf` | 631 | Steam install script | — | Runs `Soundpad.exe -r -s` on install, `Soundpad.exe -u -s` on uninstall |
| `Soundpad/logs/UniteFxControl.log` | 995,340 | Log text | — | Historical logs 2020-12-30 .. 2024-03-20; shows log format and common failure modes |

Observed exports of both `UniteFx.dll` and `UniteFx-ARM.dll` (ordinal 1..4):

- `DllCanUnloadNow`
- `DllGetClassObject`
- `DllRegisterServer`
- `DllUnregisterServer`

Observed notable imports of `UniteFx.dll`:
`KERNEL32` (`CreateFileMappingW`, `OpenFileMappingW`, `MapViewOfFile`, `UnmapViewOfFile`,
`CreateEventExW`, `CreateMutexW`, `WaitForSingleObject`, `WaitForSingleObjectEx`, `SetEvent`,
`ResetEvent`, `CreateThread`), `ADVAPI32` (`RegCreateKeyExW`, `RegSetValueExW`,
`RegOpenKeyExW`, `RegQueryValueExW`, `RegDeleteKeyExW`, `RegNotifyChangeKeyValue`,
`InitializeSecurityDescriptor`, `SetSecurityDescriptorDacl`), `ole32` (`CoCreateInstance`,
`CLSIDFromString`, `StringFromGUID2`, `CoTaskMemAlloc`, `PropVariantClear`), `SHELL32`.

Observed notable imports of `Soundpad.exe`:
`ADVAPI32` registry/service/event-log APIs, `SHELL32` `ShellExecuteExW` / `SHGetPropertyStoreFromParsingName`,
`PROPSYS`, `AVRT`, `MF*` media foundation decoders, `ole32` `StringFromGUID2`.

`SoundpadService.exe` is not a Windows SCM service (no Service Control Manager imports, no
`ServiceMain` exports); it is a short-lived elevated companion process with local IPC names
`Local\SoundpadServiceMem`, `Local\SoundpadServiceCallback`, `Local\SoundpadServiceCallback2`,
`Local\SoundpadServiceInit`, and single-instance mutex `Global\SoundpadServiceSingleInstanceMutex`.

---

## 2. Component Architecture

```
+---------------------------+   ShellExecuteExW "runas"     +----------------------------+
| Soundpad.exe (user)       |------------------------------->| SoundpadService.exe        |
|  - UI / playback engine   |  Local\SoundpadService* IPC    |  elevated helper           |
|  - UniteFxControl         |<------------------------------>|  - privileged registry ops |
|  - AudioFormatter         |                                |  - install/uninstall APO   |
|  - APO setup/restore flow |                                |  - restart audio service   |
+-------------+-------------+                                +-------------+--------------+
              |                                                          |
              | named file mappings + events ("Global\UniteFx*1.8.0")    | HKLM registry writes
              v                                                          v
+---------------------------+        COM in-proc load         +----------------------------+
| audiodg.exe (Windows)     |<--------------------------------| UniteFx.dll / UniteFx-ARM |
|  capture endpoint APO     |  CLSID {27384E53-...-0AC3...}  |  UniteFxAggregate + UniteFx|
|  chain per endpoint       |  IAudioProcessingObject / RT / |  - APO registration props   |
|                           |  Configuration / SystemEffects |  - per-instance shared map  |
+-------------+-------------+                                +-------------+--------------+
              | optional cascade (HKLM\...\Leppsoft\UniteFx\Original-Apo)   |
              v                                                              |
+---------------------------+                                              |
| Original / third-party APO| <--------------------------------------------+
| (vendor mic effects)      |   delegates Initialize/Lock/Unlock/APOProcess
+---------------------------+
```

### 2.1 `UniteFx.dll` / `UniteFx-ARM.dll`

- COM in-proc server loaded by `audiodg.exe` when an endpoint's FX chain names its
  APO class CLSID.
- Implements an **aggregating wrapper APO**:
  - Outer object: `UniteFxAggregate` (0x20 bytes: vtable, inner pointer, refcount).
  - Inner object: `UniteFx` (0x150 bytes), derived from `CBaseAudioProcessingObject`.
  - The inner object delegates `IUnknown` calls to the controlling unknown
    (`UniteFxAggregate`), and the outer object exposes the inner object's interface
    sub-objects.
- Optionally chains to a previously installed vendor APO ("original APO") whose CLSID
  is read from `HKLM\SOFTWARE\Leppsoft\UniteFx\` value `Original-Apo`.
- Runs two worker threads per APO instance (sound receiver, registry config listener)
  and performs real-time mixing in `IAudioProcessingObjectRT::APOProcess`, placed in a
  dedicated non-pageable `RT_CODE` section.
- Produces its own log `UniteFx.log` (shared format with Soundpad) and reads live config
  values from `HKLM\SOFTWARE\Leppsoft\UniteFx\`.

### 2.2 `Soundpad.exe`

- Registers/unregisters the COM class and APO class, invokes `regsvr32.exe` for
  `DllRegisterServer`/`DllUnregisterServer`, and installs/restores endpoint FX
  configuration under `MMDevices\Audio\Capture\{endpoint}\FxProperties`.
- Backs up original endpoint FX configuration (`Original-Apo`, `AutoMode`,
  `CaptureDevices`, `SetupDate`, driver class/APO class data) so uninstall/setup-restore
  can put devices back as they were.
- Owns the `UniteFxControl` component:
  - Enumerates live APO instances from the global registration mapping.
  - Opens each per-instance mapping/events.
  - Converts decoded sound data to the endpoint's negotiated processing format using
    an internal "AudioFormatter" (PCM / IEEE float conversion, channel count and sample
    rate conversion).
  - Streams converted audio in 256 KiB chunks to every targeted APO instance through the
    shared mapping + event handshake.
  - Supports stop-all-playback (`StopInternal`), which raises an abort flag in every
    instance mapping and waits for APO acknowledgement via a global stop event.
- Reads/writes `HKLM\SOFTWARE\Leppsoft\UniteFx\` config (`FilterBlockVoice`, `MicAmpInDb`,
  `LogLevel`, `LogDir`, `SetupDate`, `AutoMode`, `CaptureDevices`, `Original-Apo`,
  `DisableDrmProtection`, and the audio DRM setting
  `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Audio\DisableProtectedAudioDG`).
- Uses `SoundpadService.exe` (elevated, `runas`) for HKLM modifications and Windows Audio
  service restart; communicates over `Local\SoundpadServiceMem` plus
  `Local\SoundpadServiceInit` / `Local\SoundpadServiceCallback` / `...Callback2` events.

### 2.3 `SoundpadService.exe`

- "Soundpad Client Service" / `SoundpadService.exe`, single instance per machine guarded by
  `Global\SoundpadServiceSingleInstanceMutex`.
- Initialized from `Local\SoundpadServiceInit`; IPC via `Local\SoundpadServiceMem` and two
  callback events. Shares the `Leppsoft\UniteFx` registry config and `UniteFx.log` writer
  (`Global\UniteFxLoggerMutex`, `LogLevel`).
- Contains process-inspection imports (`OpenProcess`, toolhelp snapshot,
  `QueryFullProcessImageNameW`) and registry/file helpers. Its exact command set is not
  needed for APO audio transport and was not fully traced (see Open Questions).

---

## 3. COM Surface & APO Contract

### 3.1 Identifiers

| Purpose | GUID |
|---|---|
| APO class CLSID (registered & accepted by `DllGetClassObject`) | `{27384E53-9860-0AC3-9519-C60EBCAA2C71}` |
| Legacy CLSIDs present in static 1.7.1 compatibility lists only | `{27384E53-9860-0AC1-9519-C60EBCAA2C71}`, `{27384E53-9860-0AC2-9519-C60EBCAA2C71}` |
| `IUnknown` | `{00000000-0000-0000-C000-000000000046}` |
| `IClassFactory` | `{00000001-0000-0000-C000-000000000046}` |
| `IAudioProcessingObject` | `{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}` |
| `IAudioProcessingObjectRT` | `{9E1D6A6D-DDBC-4E95-A4C7-AD64BA37846C}` |
| `IAudioProcessingObjectConfiguration` | `{0E5ED805-ABA6-49C3-8F9A-2B8C889C4FA8}` |
| `IAudioSystemEffects` | `{5FA00F27-ADD6-499A-8A9D-6B98521FA75B}` |
| APO interface entry (`APOInterface0`) | `IAudioProcessingObject` = `{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}` |

The two legacy CLSIDs appear only in static "1.7.1" tables inside `UniteFx.dll` and
`Soundpad.exe`; `DllGetClassObject` rejects them. They are presumably left for cleanup of
older installations (unverified).

### 3.2 Exports

- `DllCanUnloadNow`: returns `S_OK` (0) only when the DLL's live object count and lock count
  are both zero; returns `S_FALSE` (1) otherwise.
- `DllGetClassObject(rclsid, riid, ppv)`:
  - Accepts only CLSID `{27384E53-9860-0AC3-9519-C60EBCAA2C71}`. Any other CLSID returns
    `CLASS_E_CLASSNOTAVAILABLE` (`0x80040111`).
  - Allocates a 16-byte class factory (vtable + refcount), then invokes
    `QueryInterface(riid, ppv)` on it.
  - Factory `QueryInterface` accepts `IUnknown` and `IClassFactory`; other IIDs return
    `E_NOINTERFACE` (`0x80004002`).
  - Factory `CreateInstance(pUnkOuter, riid, ppv)`:
    - Requires `ppv != NULL`.
    - If `pUnkOuter != NULL`, the requested `riid` must be `IUnknown` (aggregation rule);
      otherwise returns `E_NOINTERFACE`.
    - Allocates a 0x20-byte `UniteFxAggregate` and a 0x150-byte `UniteFx` inner object,
      constructs the inner object with the controlling unknown (`pUnkOuter` if supplied,
      else the new aggregate), links them, and returns the interface requested from the
      aggregate's `QueryInterface`.
    - Returns `E_OUTOFMEMORY` if allocation fails.
- `DllRegisterServer`: registers the APO class properties under
  `HKCR\AudioEngine\AudioProcessingObjects\{27384E53-9860-0AC3-9519-C60EBCAA2C71}`
  (see §4.1). On failure it attempts to roll back by deleting the class key and returns the
  failing `HRESULT`. On success it signals any in-process registration-change listeners.
- `DllUnregisterServer`: opens `HKCR\AudioEngine\AudioProcessingObjects` and deletes the
  `{27384E53-...-0AC3...}` subkey. `ERROR_FILE_NOT_FOUND` (2) is mapped to success
  (`S_OK`); other failures map to `HRESULT_FROM_WIN32`.

### 3.3 Interface map & aggregation

`UniteFxAggregate::QueryInterface`:

| Requested IID | Returned interface | Underlying object |
|---|---|---|
| `IUnknown` | outer aggregate (non-delegating) | `UniteFxAggregate` |
| `IAudioProcessingObject` | primary inner interface | `UniteFx` offset 0x00 |
| `IAudioProcessingObjectRT` | RT sub-object | `UniteFx` offset 0x08 |
| `IAudioProcessingObjectConfiguration` | configuration sub-object | `UniteFx` offset 0x10 |
| `IAudioSystemEffects` | marker sub-object (IUnknown only) | `UniteFx` offset 0x60 |
| anything else | `E_NOINTERFACE` | — |

All successful `QueryInterface` results `AddRef` the aggregate. Inner `UniteFx`
`QueryInterface` forwards to the controlling unknown (the aggregate or external outer
unknown), standard COM aggregation.

### 3.4 `APO_REG_PROPERTIES` (returned by `IAudioProcessingObject::GetRegistrationProperties`)

`GetRegistrationProperties(ppRegProps)` allocates `sizeof(APO_REG_PROPERTIES) = 0x444` bytes
with `CoTaskMemAlloc` and copies the descriptor supplied at construction. Fill values:

| Field | Value |
|---|---|
| `clsid` | `{27384E53-9860-0AC3-9519-C60EBCAA2C71}` |
| `Flags` | `0x0000000E` = `APO_FLAG_SAMPLESPERFRAME_MUST_MATCH (0x2) \| APO_FLAG_FRAMESPERSECOND_MUST_MATCH (0x4) \| APO_FLAG_BITSPERSAMPLE_MUST_MATCH (0x8)` = `APO_FLAG_DEFAULT`; **not** INPLACE, **not** MIXER |
| `szFriendlyName` | `"UniteFx"` |
| `szCopyrightInfo` | `"Copyright (C) 2016-2026 Leppsoft"` (ARM build 2025) |
| `u32MajorVersion` | `1` |
| `u32MinorVersion` | `8` |
| `u32MinInputConnections` / `u32MaxInputConnections` | `1` / `1` |
| `u32MinOutputConnections` / `u32MaxOutputConnections` | `1` / `1` |
| `u32MaxInstances` | `0xFFFFFFFF` |
| `u32NumAPOInterfaces` | `1` |
| `iidAPOInterfaceList[0]` | `{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}` (`IID_IAudioProcessingObject`) |

Helper string constants in the DLL report version `UniteFx v1.8.0`; a legacy `"1.7.1"`
string remains only in compatibility/description tables.

### 3.5 `IAudioProcessingObject` methods

| Method | Behavior |
|---|---|
| `Reset` | Returns `S_OK` (no state reset observed beyond base class behavior) |
| `GetLatency(pTime)` | If a cascaded original APO exists, delegates to its `GetLatency`; otherwise returns `S_OK` with `*pTime = 0` |
| `GetRegistrationProperties` | Returns CoTaskMem copy of the static `APO_REG_PROPERTIES` above |
| `Initialize(cbDataSize, pbyData)` | See below |
| `IsInputFormatSupported` | If original APO exists, delegates to its `IsInputFormatSupported`; otherwise uses base `CBaseAudioProcessingObject` format matching (returns `0x887D0009` / format-mismatch style HRESULTs on constraint failures) |
| `IsOutputFormatSupported` | Base format check (same constraints) |
| `GetInputChannelCount` | Fails with `0x887D0002` if not initialized; otherwise writes negotiated channel count |

#### `Initialize`

- Accepts `cbDataSize` of **0x38 (56)** or **0x58 (88)** — `APOInitSystemEffects` and
  `APOInitSystemEffects2` — and rejects null/other sizes with `E_INVALIDARG`.
- Reads property `PKEY_AudioEndpoint_GUID` (`{1da5d803-d492-4edd-8c23-e0c0ffee7f0e}, 4`)
  from `pAPOEndpointProperties` (`APOInitSystemEffects.pAPOEndpointProperties`, at offset
  +0x18) via `IPropertyStore::GetValue` + `PropVariantClear`. The resulting endpoint GUID
  string is stored on the instance and used as the device key published to Soundpad.
- Calls `InitializeOriginalApo`:
  - Reads `HKLM\SOFTWARE\Leppsoft\UniteFx\` value `Original-Apo` (CLSID string).
  - If present/non-empty: `CLSIDFromString` → `CoCreateInstance(..., CLSCTX_INPROC_SERVER,
    IID_IAudioProcessingObject)` → `QueryInterface` for `IAudioProcessingObjectRT` and
    `IAudioProcessingObjectConfiguration` → calls original APO's `Initialize(cbDataSize,
    pbyData)` with the same init data.
  - Logs success/failure (`"Initialize original apo"`,
    `"Successfully created and initialized original APO"`,
    `"Failed to init original apo"`). Absence of `Original-Apo` is normal (standalone
    UniteFx).
- Calls base `CBaseAudioProcessingObject` initialization/validation. Observed behavior:
  after validation failures it logs and still returns `S_OK`; invalid size/null data
  returns `E_INVALIDARG`.

### 3.6 `IAudioProcessingObjectConfiguration`

- `LockForProcess(numIn, ppInDescriptors, numOut, ppOutDescriptors)`:
  - If original APO exists, forwards `LockForProcess` to it first; a failing HRESULT is
    logged and returned.
  - Validates connection counts/descriptors against the `APO_REG_PROPERTIES` limits and
    extracts the output stream's `UNCOMPRESSEDAUDIOFORMAT` via
    `IAudioMediaType::GetUncompressedAudioFormat` (36 bytes: `guidFormatType`,
    `dwSamplesPerFrame`, `dwBytesPerSampleContainer`, `dwValidBitsPerSample`,
    `fFramesPerSecond`, `dwChannelMask`). Stores channels/bytes-per-sample/valid-bits/
    sample-rate on the base object and verifies the input/output format constraints per
    `Flags`.
  - Calls `RegisterApoInstanceInMemMapping` with the 36-byte `UNCOMPRESSEDAUDIOFORMAT` to
    publish the instance to Soundpad and start receiver/config threads (see §5).
  - Logs `"LockForProcess finished successfully"`.
- `UnlockForProcess()`:
  - Calls `UnregisterApoInstanceInMemMapping` (stops threads, stops uploads, unmaps,
    clears registration slot).
  - If original APO exists, forwards `UnlockForProcess` to it.
  - Logs success/failure.

### 3.7 `IAudioProcessingObjectRT`

- `CalcInputFrames(n)` and `CalcOutputFrames(n)` are identity (`return n`).
- `APOProcess(u32NumInputConnections, ppInputConnections, u32NumOutputConnections,
  ppOutputConnections)` — real-time entry; behavior:

1. If cascaded original APO exists, invoke its `APOProcess` **first** with the same
   arguments (vendor mic processing runs before injection).
2. Read input connection 0 `APO_CONNECTION_PROPERTY` (layout: `pBuffer` at +0x00,
   `u32ValidFrameCount` at +0x08, `u32BufferFlags` at +0x0C).
   - `BUFFER_INVALID (0)`: return without touching the output.
   - `BUFFER_VALID (1)` / `BUFFER_SILENT (2)`: proceed.
3. Working buffer selection:
   - Input silent → zero the working buffer (`frames * channels * 4` bytes) and mark
     locally "silent".
   - Otherwise if original APO exists and output `pBuffer != input pBuffer`, use output
     `pBuffer` as working buffer; otherwise work in the input buffer and copy to output at
     the end.
4. If the instance is not registered (no slot / ID == -1): skip injection and go to step 7.
5. On first call with injection active, lazily allocate an internal FIFO of
   `8 * frames * channels` 32-bit samples (`frames`, `channels` from this first block),
   zeroed. Then refill FIFO from the receiver queue when the consume index is `0` or
   `capacity` (see §5.6).
6. If FIFO has unconsumed samples:
   - **Block-voice mode** (`FilterBlockVoice` enabled): copy FIFO samples over the working
     buffer, fully replacing microphone audio; consume samples.
   - **Mix mode** (default): per sample `out[i] = out[i] * micGain + fifo[i]`, with a
     fast path `out[i] += fifo[i]` when `micGain == 1.0f`; consume samples.
   - If FIFO is empty: apply `out[i] *= micGain` when `micGain != 1.0f`; otherwise leave
     microphone audio untouched.
7. If working buffer differs from output `pBuffer`, copy
   `frames * channels * bytesPerSampleContainer` bytes to output.
8. Update output connection property:
   - `u32ValidFrameCount = input.u32ValidFrameCount`.
   - `u32BufferFlags`: `BUFFER_VALID` when input was `BUFFER_SILENT` and injection made
     the block non-silent; otherwise copy input flags.
- Audio samples in the mixing path are interleaved 32-bit IEEE floats (single-precision
  `addss`/`mulss`). This is the effective sample contract even though the 36-byte format
  descriptor supports both PCM and IEEE-float subtype GUIDs.

### 3.8 Live configuration in the APO

`ConfigChangeListenerTask` (per APO instance, started at registration):

- Opens `HKLM\SOFTWARE\Leppsoft\UniteFx\`, registers
  `RegNotifyChangeKeyValue(..., fAsynchronous = TRUE, hEvent = Local\ConfigChangeNotification)`,
  waits on that manual-reset event, and re-reads:
  - `FilterBlockVoice` → boolean block-voice flag (log: `"Changed filter block voice to
    off"` / on). Used in `APOProcess` step 6.
  - `LogLevel` → `trace` / `debug` / `info` / `warn` / `error` / `nolog`.
  - `MicAmpInDb` → integer dB value (values > 30 clamp to 30), converted to linear gain
    `10^(dB/20)` via `pow(10, dB/20)` (default `1.0f` when unset/invalid), stored in a
    single float read by `APOProcess`. Log: `"Changed mic amp to %.2f"`.
- If the registry key becomes inaccessible, the listener exits.

---

## 4. Registry Lifecycle

### 4.1 APO class registration (written by `UniteFx.dll` `DllRegisterServer`)

Key: `HKEY_CLASSES_ROOT\AudioEngine\AudioProcessingObjects\{27384E53-9860-0AC3-9519-C60EBCAA2C71}`
(effectively `HKLM\SOFTWARE\Classes\AudioEngine\AudioProcessingObjects\{...}`).

On each registration the existing subkey is deleted and recreated, then populated:

| Value name | Type | Data |
|---|---|---|
| `FriendlyName` | `REG_SZ` | `UniteFx` |
| `Copyright` | `REG_SZ` | `Copyright (C) 2016-2026 Leppsoft` |
| `MajorVersion` | `REG_DWORD` | `1` |
| `MinorVersion` | `REG_DWORD` | `8` |
| `Flags` | `REG_DWORD` | `0x0000000E` |
| `MinInputConnections` | `REG_DWORD` | `1` |
| `MaxInputConnections` | `REG_DWORD` | `1` |
| `MinOutputConnections` | `REG_DWORD` | `1` |
| `MaxOutputConnections` | `REG_DWORD` | `1` |
| `MaxInstances` | `REG_DWORD` | `0xFFFFFFFF` |
| `NumAPOInterfaces` | `REG_DWORD` | `1` |
| `APOInterface0` | `REG_SZ` | `{FD7F2B29-24D0-4B5C-B177-592C39F9CA10}` |

Strings in the templates are truncated to 256 UTF-16 characters. Registration/unregistration
notifies in-process change listeners via a set of event handles.

### 4.2 COM server registration (written by `Soundpad.exe`)

Soundpad writes the COM in-proc server entry and invokes `regsvr32.exe` to run
`DllRegisterServer` / `DllUnregisterServer`:

- `HKLM\Software\Classes\CLSID\{27384E53-9860-0AC3-9519-C60EBCAA2C71}`
  - Default value: `UniteFx Class`
  - `InprocServer32` subkey: default = full path to architecture-appropriate DLL
    (`UniteFx.dll` on x64, `UniteFx-ARM.dll` on ARM64; template string `UniteFx%s.dll`)
  - `ThreadingModel`: `both` (`Both` value string also present in resources)
- `regsvr32.exe /s "<path>\UniteFx.dll"` on install; `regsvr32.exe /s /u "<path>\UniteFx.dll"`
  on uninstall.
- Helper checks verify `CLSID registered`, `Driver extension file exists`,
  `Driver extension registered`, and `Connectivity to driver extension`.
- It also checks/maintains the driver class side under
  `HKLM\SYSTEM\CurrentControlSet\Control\Class\...` (`\AudioEngine\AudioProcessingObjects\`)
  and backs up/restores per-device `Original-Apo` data.

### 4.3 Endpoint FX properties (`FxProperties`)

Soundpad constructs the path template:

`HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\MMDevices\Audio\Capture\{endpoint-guid}\FxProperties\`

and manages the following property names (confirmed by the 36-entry wide-string template
in `Soundpad.exe`):

**FX CLSID / metadata properties** — namespace `{d04e05a6-594b-4fb6-a80d-01af5eed7d1d}`:

| Suffix | Property |
|---|---|
| `,0` | `PKEY_FX_Association` |
| `,1` | `PKEY_FX_PreMixEffectClsid` |
| `,2` | `PKEY_FX_PostMixEffectClsid` |
| `,3` | `PKEY_FX_UserInterfaceClsid` |
| `,4` | `PKEY_FX_FriendlyName` |
| `,5` | `PKEY_FX_StreamEffectClsid` (SFX) |
| `,6` | `PKEY_FX_ModeEffectClsid` (MFX) |
| `,7` | `PKEY_FX_EndpointEffectClsid` (EFX) |

**Processing-mode support** — namespace `{d3993a3f-99c2-4402-b5ec-a92a0367664b}`, pids
`5..20`: SFX/MFX/EFX and keyword-detector/offload/composite streaming-mode lists
(`PKEY_*_ProcessingModes_Supported_For_Streaming`). Mode GUID values used by the product:

- `{C18E2F7E-933D-4965-B7D1-1EEF228D2AF3}` = `AUDIO_SIGNALPROCESSINGMODE_DEFAULT`
- `{9E90EA20-B493-4FD1-A1A8-7E1361A956CF}` = `AUDIO_SIGNALPROCESSINGMODE_RAW`

**Endpoint/device properties read alongside FxProperties:**

- `{1da5d803-d492-4edd-8c23-e0c0ffee7f0e},5` = `PKEY_AudioEndpoint_Disable_SysFx`
  (must be 0 for system effects to run)
- `{b3f8fa53-0004-438e-9003-51a46e139bfc},2`, `,6`, `,8` (device interface properties)
- `{83da6326-97a6-4088-9453-a1923f573b29},3`
- `{5989fce8-9cd0-467d-8a6a-5419e31529d4}` (`APO_CLASS_UUID` / `GUID_DEVCLASS_AUDIOPROCESSINGOBJECT`)
- `{c876062a-a276-4ed6-b15b-3962e69007f8},2`, `{00D5B26C-4D0F-4A83-BB69-C2F12DC5FB10}`,
  zero-GUID placeholder

**Install/restore behavior (observed from strings and flow):**

1. Installation (default drive `-i`, device-targeted `-apo install`, silent restore
   `-r -s` from `installscript.vdf`):
   - Ensure COM/APO class registration (via `regsvr32` + CLSID key).
   - Enumerate active capture endpoints (`IMMDevice`/MMDevices registry) and read current
     `FxProperties` (diagnostic dump labels: `Current fx configuration`, `Original fx
     configuration`, `Cascaded APO`, `Friendly name`, `Copyright`, `Version`, `File`,
     `Flags`, `Max instances`, `Interfaces`, `Store`).
   - Back up the pre-existing FX configuration (`Original-Apo`, per-device backup tied to
     `Properties\`/driver class entries; old `1.7.1` CLSID lists remain for migration).
   - Configure the endpoint's FX chain to use the UniteFx APO CLSID for the chosen setup
     mode (SFX/MFX/EFX slots), advertise supported processing modes (DEFAULT mode GUID) as
     needed, and maintain `PKEY_AudioEndpoint_Disable_SysFx = {1da5d803-...},5` (must be 0
     for system effects to be active; code reads this value, and writing it is inferred
     from the setup flow rather than instruction-traced). Exact per-setup-mode slot
     selection was not fully traced (see Open Questions).
   - Write configured capture device list `CaptureDevices`, `SetupDate`, `AutoMode`.
2. Uninstall (`-u`, `-u -s`, `-ud`, `-apo uninstall*`):
   - Stop use of the APO, remove UniteFx CLSID entries from endpoint `FxProperties`
     and restore backed-up original FX configuration.
   - Run `regsvr32 /s /u UniteFx.dll` and remove CLSID registration (`DllUnregisterServer`
     removes the AudioProcessingObjects entry).
   - Restore `Original-Apo`/driver class state where applicable.
3. Setup mode / troubleshooting helpers:
   - `-r` (`restore`) / `-ri` (`restore-immediately`) restore saved setup configuration.
   - `-winaudio` restarts Windows Audio service (requires admin).
   - `-drm` / `DisableDrmProtection` toggles
     `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Audio\DisableProtectedAudioDG`;
     Soundpad reports `"DRM Validation disabled"` and warns when DRM validation is enabled
     ("%s doesn't work if DRM validation is enabled.").
   - `-troubleshooting` generates a diagnostic report including setup mode, Fx property
     dumps, registry/fx state, audio errors, log tails, and report checksum.

### 4.4 Product configuration registry

`HKLM\SOFTWARE\Leppsoft\UniteFx\` (accessed by both DLL and Soundpad/Service):

| Value | Meaning / observed use |
|---|---|
| `Original-Apo` | CLSID string of cascaded original APO to wrap (read by `UniteFx::InitializeOriginalApo`); also used by Soundpad backup/restore |
| `FilterBlockVoice` | Block/override microphone with playback (boolean; log prints `off`/on; default off) |
| `MicAmpInDb` | Microphone gain in dB; APO converts to linear gain (default 0 dB → 1.0) |
| `LogLevel` | `trace`, `debug`, `info`, `warn`, `error`, `nolog` (case-insensitive) |
| `LogDir` | Log directory override (default under `C:\ProgramData\Leppsoft\Soundpad`) |
| `SetupDate` | Timestamp of installation/setup |
| `AutoMode` | Automatically chosen setup mode |
| `CaptureDevices` | Configured capture endpoint list |
| `DisableDrmProtection` | Whether Soundpad disabled DRM validation |
| `DisableProtectedAudioDG` | Written under `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Audio\` (DWORD) |

Logging: `UniteFx.log` and `UniteFxControl.log` in `C:\ProgramData\Leppsoft\Soundpad`
(directory created via `SHCreateDirectoryExW`), rotated to `-old`; log line format:

`[# <LEVEL> | YYYY-MM-DD | HH:MM:SS.mmm | PID=%4d | ThreadId=%4d | <function>:<line> | <message> #]`

Levels: TRACE/DEBUG/INFO/WARNING/ERROR/NOLOG. `Global\UniteFxLoggerMutex` serializes writes.

### 4.5 Observed log summary (no raw dumps)

`Soundpad/logs/UniteFxControl.log` covers 2020-12-30 .. 2024-03-20 (5,615 lines):

- 5,613 lines: `WinUtils::CreateMemoryMappingFile:796 | Failed to create memory mapping
  file [Code=5: Access is denied.]`
- 1 line: `ApoRegistry::GetDefaultDevice:378 | Failed to get default device with code
  80070490 (Element not found)`
- 1 line: `ApoRegistry::GetDeviceList:453 | Failed to get device list with code 8002802b
  (Element not found)`

Interpretation: historical non-elevated/older builds hit Access Denied on global objects
(missing or restrictive security descriptors); the current DLL creates its global mutex,
mappings, and events with a `NULL` DACL security descriptor so `audiodg.exe` (LOCAL
SERVICE) and the user-session Soundpad can share them. `ApoRegistry` failures correspond to
missing capture devices / no default endpoint.

---

## 5. Shared-Memory & IPC Transport

### 5.1 Named kernel objects

All names are literal; `1.8.0` is the UniteFx ABI version. `<slot>` is the decimal slot
index `0..19` concatenated with **no separator** (e.g. `...1.8.00`, `...1.8.012`).

| Object | Type | Purpose |
|---|---|---|
| `Global\UniteFxRegisterMappingObject1.8.0` | File mapping, 0x14B4 bytes (5,300) | Global registry of up to 20 live APO instances |
| `Global\UniteFxRegisterMappingMutex1.8.0` | Mutex | Serializes slot allocate/free in register mapping (1,000 ms timeout) |
| `Global\UniteFxMappingObject1.8.0<slot>` | File mapping, 0x40034 bytes (262,196) | Per-instance format header + 256 KiB chunk buffer |
| `Global\UniteFxCallback1.8.0<slot>` | Manual-reset event | "APO needs data" (Soundpad → DLL receiver) / initial startup kick |
| `Global\UniteFxControlCallback1.8.0<slot>` | Manual-reset event | "Chunk consumed / ready for next chunk" (DLL → Soundpad upload thread) |
| `Global\UniteFxTransferMutex1.8.0<slot>` | Mutex | Serializes access to per-instance header/chunk buffer |
| `Global\UniteFxStopCallback1.8.0` | Manual-reset event | Global acknowledgement of stop-all-uploads request |
| `Global\UniteFxUploadActiveMutex1.8.0` | Mutex | Serializes Soundpad playback/stop orchestration |
| `Local\ConfigChangeNotification` | Manual-reset event | `RegNotifyChangeKeyValue` wake-up for APO config thread |
| `Global\UniteFxLoggerMutex` | Mutex | Serializes `UniteFx.log` writes |
| `Global\SoundpadServiceSingleInstanceMutex` | Mutex | Single SoundpadService instance |
| `Local\SoundpadServiceMem` / `Local\SoundpadServiceInit` / `Local\SoundpadServiceCallback{ ,2}` | Mapping + events | Elevated service IPC |
| `Global\UfxGlobalEvent`, `Global\UfxSingleInstanceMutex`, `Local\SoundpadSingleInstanceMemMutex`, `Local\SoundpadSingleInstanceMem` | Events/mutex/mapping | Soundpad single-instance coordination |

Security: global objects/mutexes are created with a security descriptor whose DACL is
`NULL` (everyone full access) and manual-reset events (`CreateEventExW` with
`CREATE_EVENT_MANUAL_RESET`, `EVENT_ALL_ACCESS` = `0x1F0003`). The first instance event
(`Callback`) is created initially signaled; the other two are not.

### 5.2 Global registration mapping — layout (0x14B4 bytes)

| Offset | Size | Field |
|---:|---:|---|
| `0x0000` | 20 bytes | `slotUsed[20]`: 1 = slot occupied, 0 = free (stale values in other arrays are ignored) |
| `0x0014` | 20 × DWORD | `slotReady[20]`: set to `1` on registration |
| `0x0064` | 20 × DWORD | `slotAbiTag[20]`: set to `8` on registration (Soundpad requires exactly `1` and `8`) |
| `0x00B4` | 20 × 128 WCHAR (256 bytes each) | Endpoint GUID string for the slot (from `PKEY_AudioEndpoint_GUID`), zero-padded |

Soundpad enumerates active slots by checking `slotUsed[i] != 0 && slotReady[i] == 1 &&
slotAbiTag[i] == 8`. Registration writes `slotUsed[slot]=1`, `slotReady[slot]=1`,
`slotAbiTag[slot]=8`, and the device string. Unregistration takes the register mutex and
clears only `slotUsed[slot] = 0`.

### 5.3 Per-instance mapping — layout (0x40034 bytes)

| Offset | Size | Field |
|---:|---:|---|
| `0x00` | BYTE | `stopAllUploads`: 0 normal; Soundpad `StopInternal` sets 1 to abort uploads; APO notices it and acknowledges via `Global\UniteFxStopCallback1.8.0`; Soundpad resets to 0 after acknowledgement |
| `0x01` | 3 bytes | padding |
| `0x04` | 36 bytes | `UNCOMPRESSEDAUDIOFORMAT` of the APO output stream (written at `LockForProcess`): `GUID guidFormatType` (0x04..0x13), `DWORD dwSamplesPerFrame` (0x14), `DWORD dwBytesPerSampleContainer` (0x18), `DWORD dwValidBitsPerSample` (0x1C), `FLOAT fFramesPerSecond` (0x20), `DWORD dwChannelMask` (0x24) |
| `0x28` | DWORD | `stopInstance`: 0 normal; APO `UnregisterApoInstanceInMemMapping` sets 1 to stop Soundpad's upload loop; DLL receiver clears to 0 before consuming a chunk; Soundpad aborts if nonzero |
| `0x2C` | DWORD | `dataReady`: 0 empty; Soundpad sets 1 after copying a chunk; DLL receiver clears to 0 after copying chunk out |
| `0x30` | DWORD | `chunkBytes`: number of valid bytes in the data area for this chunk (`<= 0x40000`) |
| `0x34` | 0x40000 bytes | Chunk data buffer (256 KiB) |

On registration the APO copies the 36-byte format descriptor into `0x04..0x27`; other
header fields start zeroed. `dataReady` is the producer/consumer handshake between
Soundpad's `UploadTask` and the DLL's `SoundReceiverTask`.

### 5.4 Audio format

- Descriptor is `UNCOMPRESSEDAUDIOFORMAT`; format type GUID is normally
  `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT` (`{00000003-0000-0010-8000-00aa00389b71}`) or
  `KSDATAFORMAT_SUBTYPE_PCM` (`{00000001-0000-0010-8000-00aa00389b71}`).
- Soundpad's `UploadTask` inspects the GUID and builds an `AudioFormatter` target
  descriptor with format tag, channels, bytes-per-sample (`dwValidBitsPerSample >> 3`),
  sample rate, channel mask; logs:
  `Convert %zu bytes (%dms) of sound data to target format (Channels = %d, Samplerate = %d, Bits per sample = %d)`.
- Audio in the shared buffer is **interleaved little-endian 32-bit float samples** for
  the mixing path (`channels = dwSamplesPerFrame`, `frame = channels samples`). The DLL
  receiver indexes chunks as `chunkBytes / 4` samples; `APOProcess` uses single-precision
  float arithmetic. The header exists so Soundpad can convert to the endpoint's negotiated
  format; in practice APO capture connections use 32-bit float containers.
- Chunk size = `0x40000` bytes (65,536 float samples); final chunk is the remainder.
- Internal buffering: receiver appends samples to a queue (vector<float>) only while
  `queue.samples < fifoCapacity`; `APOProcess` lazily allocates its FIFO with capacity
  `8 * firstBlockFrames * channels` samples (32 bytes per frame-channel) and refills it
  from the queue in FIFO order, signalling the receiver for more data.

### 5.5 Upload / playback handshake (per slot)

```
Soundpad UploadTask                           UniteFx (audiodg.exe)
---------------------                         ---------------------
open mapping + Callback/Control events
wait ControlCallback (maxTimeout)  <---------  [registration: Callback initially signaled ->
reset ControlCallback                           receiver pass sets ControlCallback]
create/open TransferMutex, wait half timeout
check view[0]==0, view+0x28==0, view+0x2C==0
view+0x30 = chunkBytes
copy chunk -> view+0x34
view+0x2C = 1
release TransferMutex
SetEvent(Callback)  ------------------------>  SoundReceiverTask wakes (Callback), resets event
                                               wait TransferMutex (1000 ms)
                                               if view+0x2C==1 and queue<capacity:
                                                 view+0x28 = 0
                                                 copy view+0x34[0..min(chunkBytes,0x40000)]
                                                   as floats into queue
                                                 view+0x2C = 0
                                               release mutex
                            <------------------ SetEvent(ControlCallback)
wait ControlCallback for next chunk ...
```

- Initial state: `Callback` event is created signaled. The receiver's first pass finds no
  data, sets `ControlCallback`, and from then on the upload thread's initial wait succeeds.
- Timeouts: `maxTimeout = 50 ms` for a single-chunk sound; otherwise
  `floor(0.5 * clipDurationMs / chunkCount)` (computed from total bytes, block align, and
  sample rate). Transfer-mutex wait is `maxTimeout / 2`.
- If an APO does not respond in time, Soundpad logs
  `"Up[%d]: APO[%d] did not respond in time, closing upload thread"`, records status
  `0x102` for that slot, and terminates that upload thread.
- `StopInternal`: Soundpad enumerates slots, opens/creates
  `Global\UniteFxStopCallback1.8.0`, sets `view[0] = 1` and signals each slot's
  `ControlCallback`; waits for upload threads via `Global\UniteFxUploadActiveMutex1.8.0`,
  clears `view+0x2C` flags, waits up to 100 ms for the stop event, then clears `view[0]=0`.
  In `APOProcess`'s refill helper, seeing `view[0] != 0` triggers creation/signaling of
  `Global\UniteFxStopCallback1.8.0`, clears the pending queue, resets the FIFO consume
  index, and drops `hasData` so real-time output reverts to mic-only.

### 5.6 DLL threads & FIFO state machine

`RegisterApoInstanceInMemMapping` (called from `LockForProcess`) creates, per instance:

- `SoundReceiverTask` thread:
  - Builds mutex name `Global\UniteFxTransferMutex1.8.0<slot>`.
  - Loop while running flag: wait on `Callback` event (base+0xd0), reset; open/create
    transfer mutex, wait 1,000 ms; if mapping view exists and `view+0x2C == 1` and queue
    size `< fifoCapacity`, move chunk samples into queue, zero `view+0x2C`, log
    `Received %d bytes`; release mutex; `SetEvent(ControlCallback)` (base+0xd8).
  - On missing mutex logs `"Failed to open transfer mutex"`; exits when running flag
    cleared and event signaled.
- `ConfigChangeListenerTask` thread (see §3.8).
- On first `APOProcess`, allocate playback FIFO `buffer` (capacity
  `8 * frames * channels` samples), read index 0, `hasData = false`.
- Refill helper (called at start of every injection-active `APOProcess`):
  - If stop flag (`view[0]`) set: create/set/close stop callback event, clear queue, reset
    read index.
  - If read index is `0` or `== capacity` (empty or fully consumed) and queue non-empty:
    - `hasData = true`; copy up to `capacity` samples from queue into FIFO; if queue had
      more, move remaining samples to queue front; clear queue; reset read index = 0;
      `SetEvent(Callback)` to request more data.
    - If queue shorter than capacity: zero-fill FIFO, copy queue into start, clear queue.
  - If queue empty: `hasData = false`.
- `APOProcess` then mixes/overrides from FIFO at read index and advances read index by
  `frames * channels`; when FIFO is exhausted or `hasData` false, applies only mic gain
  (or block-voice silence? No — block-voice only affects blocks where playback data is
  present; otherwise mic is passed through with gain).

### 5.7 Unregister / teardown

`UnregisterApoInstanceInMemMapping` (from `UnlockForProcess`, destructor,
`DllCanUnloadNow` object release path):

1. If registered, logs start; clears running flags for receiver/config threads, signals
   their wait events, joins/closes threads.
2. If per-instance view exists and control event exists: sets `view+0x28 = 1`, signals
   `ControlCallback` to stop Soundpad upload, then drops the local mapping wrapper.
3. Signals `Local\ConfigChangeNotification`, joins/closes config thread.
4. Takes `Global\UniteFxRegisterMappingMutex1.8.0`, clears `slotUsed[slot] = 0` (if slot
   valid), releases mutex, unmaps register mapping, closes its handle, frees per-instance
   mapping wrappers and handles.
5. Clears local queue/FIFO allocations, logs completion.

---

## 6. Clean-Room Recommendations for `crates/deckpad-win-apo/`

The goal is an independent Rust implementation of the same *role* (direct microphone
injection via a capture APO) without copying Soundpad binaries, CLSIDs, object layouts
byte-for-byte, or proprietary code. Use the behavior above as the contract; define
Deckpad-owned identifiers and a simpler, real-time-safe transport.

### 6.1 COM server

- Build as a `cdylib` (x64 and ARM64) exporting `DllGetClassObject`,
  `DllCanUnloadNow`, `DllRegisterServer`, `DllUnregisterServer` (`stdcall`/Win64 ABI).
- Define **Deckpad-owned CLSID/IID** values (new GUIDs) for the APO class. Do not reuse
  Soundpad's `{27384E53-...}` CLSID, names, or `Leppsoft` registry keys.
- Implement the same minimal interface set:
  - `IAudioProcessingObject`, `IAudioProcessingObjectConfiguration`,
    `IAudioProcessingObjectRT`, optionally `IAudioSystemEffects` (marker).
  - `APO_REG_PROPERTIES`: flags `0x0E` (`APO_FLAG_DEFAULT`, out-of-place, no mixer),
    1 input / 1 output, version 1.0, `APOInterface0 = IID_IAudioProcessingObject`,
    `MaxInstances = 0xFFFFFFFF`.
  - Standard in-proc COM server aggregation pattern (or direct single object if no
    external aggregation needed — aggregation is only required if wrapping another APO;
    a standalone clean-room APO can implement the interfaces directly).
- `Initialize`: accept `APOInitSystemEffects` / `APOInitSystemEffects2` sizes (0x38/0x58),
  read `PKEY_AudioEndpoint_GUID` from `pAPOEndpointProperties` into an instance endpoint
  ID, store init data. Do not require an `Original-Apo` cascade initially; if added later,
  delegate Initialize/Lock/Unlock/APOProcess identically.
- `LockForProcess`: verify 1↔1 connections and matching sample rate/channels/bit depth
  based on `Flags`, extract `UNCOMPRESSEDAUDIOFORMAT` from output `pFormat`, publish the
  instance to the daemon (see §6.2), and allocate real-time state. Keep all allocations
  and lock acquisition out of `APOProcess`.
- `APOProcess`: mirror the observable semantics:
  - Return on `BUFFER_INVALID`.
  - Copy input→output if out-of-place; zero if `BUFFER_SILENT`.
  - Read injected samples from the lock-free ring (below); if none, optionally apply
    `mic_gain` (linear) and leave mic untouched when gain == 1.
  - Mix mode: `out = mic * gain + playback` (clamp/limit optional, see DSP workstream);
    block-voice mode: `out = playback` (replace mic while playback active); if no
    playback data, pass mic with gain.
  - Set output `u32ValidFrameCount = inputFrames`; output flags = `BUFFER_VALID` when
    injected audio makes a silent input non-silent, else copy input flags.
  - Handle frames/channels/rate defensively (samples are 32-bit float; if device format
    is 16-bit/24-bit PCM, either constrain accepted format to 32-bit float in
    `IsInputFormatSupported` or convert in the RT path — simplest is to advertise float32
    mix format through `IsInputFormatSupported`/`LockForProcess`).
- Register/unregister under a dedicated `HKCR\AudioEngine\AudioProcessingObjects\{DeckpadCLSID}`
  key with the standard values from §4.1 and a separate `HKLM\Software\Classes\CLSID\{...}`
  InprocServer32 entry; `DllUnregisterServer` must tolerate absent keys.

### 6.2 Shared-memory transport (preferred over Soundpad's chunk + mutex design)

Existing placeholder in `crates/deckpad-win-apo/src/lib.rs` defines `ApoSharedHeader`
(`magic = "DKPD"`, `version`, `sample_rate`, `channels`, `mute_mic`, `write_pos`, `read_pos`).
That struct is a reasonable base but needs capacity/control fields; when implementation
starts, extend it (coordinate with daemon code) to a layout like:

```text
Header (fixed, cache-line aligned):
  magic: u32 = "DKPD" (0x44504B44 LE)
  version: u32 = 1
  sample_rate: u32
  channels: u16
  flags: u16        // bit0 mute_mic, bit1 playback_active, bit2 reset_requested, bit3 block_voice
  mic_gain: f32     // linear gain, default 1.0
  capacity_frames: u32
  write_frame: u64  // producer monotonic frame counter (Release store)
  read_frame: u64   // consumer monotonic frame counter (Release store)
  epoch: u64        // bumped on stop/reset; APO drops stale data
Data:
  f32[capacity_frames * channels] interleaved little-endian
```

Recommendations:

- Use one named mapping per APO instance with a Deckpad-owned name (e.g.
  `Global\DeckpadApo_<endpoint-guid>_<pid>_<slot>`) plus two named events
  (`DataReady` daemon→APO, `SpaceAvailable` APO→daemon) or poll-free polling in the daemon.
- Transport is a **single-producer / single-consumer lock-free ring** over 32-bit float
  interleaved frames:
  - Producer (daemon) writes frames at `write_frame % capacity`, then stores
    `write_frame` with Release ordering.
  - Consumer (`APOProcess` in `audiodg.exe`) loads `write_frame` with Acquire, reads
    available = `write_frame - read_frame`, clamps to block frames, copies/mixes, stores
    `read_frame` with Release.
  - No mutexes, events, allocation, or logging in `APOProcess`. The daemon can poll
    `read_frame` or wait on `SpaceAvailable` (set by APO when read index advances; signal
    only when crossing low-water threshold).
- Capacity: e.g. 4–8× the maximum APO block size or a fixed ~250 ms at 48 kHz stereo
  (~48,000 frames), rounded to a power of two. Shared mapping total size `header +
  capacity_frames * channels * 4`.
- Control updates via atomic fields (Release/Acquire):
  - `mic_gain` linear from `MicAmpInDb` (`10^(dB/20)`); default 1.0.
  - `mute_mic` / `block_voice`: stop-mic-and-replace-with-playback vs additive mix.
  - `playback_active`: daemon sets 0 when stopped so APO knows not to mark output silent
    as valid.
  - `epoch/reset_requested`: on stop, daemon bumps epoch; APO resets `read_frame` to
    `write_frame` (drops stale audio) without blocking.
- Format: fixed float32 interleaved at the endpoint's negotiated sample rate and channel
  count; the daemon resamples/converts before writing. Reject/decline mismatched formats
  in `LockForProcess` (or expose format in mapping header for daemon).
- Keep a per-instance registration table analogous to Soundpad's global register mapping
  (daemon-owned; can be a file mapping or a simple lock-protected list in daemon; the APO
  only needs its own instance mapping + event names, which can be derived from the
  endpoint GUID and/or a daemon-assigned slot passed via environment/registry config or
  via an init property). Avoid relying on global hard-coded ABI tag values.
- Lifecycle: `LockForProcess` opens/creates the mapping and events, records registration;
  `UnlockForProcess`/destructor clears registration, unmaps, and signals teardown. Handle
  `audiodg` restarts (daemon re-enumerates mappings and recreates them lazily on new
  registration).
- Security: create global objects with an explicit DACL granting `SYSTEM`,
  `LOCAL SERVICE` (`audiodg`), and the interactive user (or `NULL` DACL only if acceptable
  for the product threat model); validate all header fields (magic/version/channels/
  capacity) in the APO before use to avoid OOB reads from a corrupted mapping.

### 6.3 Installation / endpoint association helper

- Implement a separate privileged helper (or integrate with the existing daemon
  installer) to:
  1. Write the APO class registration key and COM InprocServer32 entry.
  2. Enumerate capture endpoints via MMDevice APIs / registry
     `MMDevices\Audio\Capture\{guid}`; back up existing `FxProperties` (serialize to a
     versioned backup blob under a Deckpad key).
  3. Set `PKEY_FX_StreamEffectClsid` / `ModeEffectClsid` / `EndpointEffectClsid`
     (`{d04e05a6-...},5/6/7`) to the Deckpad CLSID as appropriate, ensure
     `Disable_SysFx=0`, set `PKEY_*_ProcessingModes_Supported_For_Streaming` mode lists to
     include `AUDIO_SIGNALPROCESSINGMODE_DEFAULT` (`{C18E2F7E-...}`), and handle
     `DisableProtectedAudioDG` only if DRM-protected playback is required (avoid modifying
     global DRM settings by default).
  4. Support clean uninstall restoring the saved original FxProperties and deleting only
     keys/values owned by Deckpad; never delete third-party APO associations.
- Note Windows APO registration requires matching driver-class side APO entries on some
  systems; validate with the setup-check procedure (class key exists, CLSID registered,
  endpoint FX chain contains the CLSID, connectivity test via a short tone + APO
  handshake).

### 6.4 Testing / verification plan (for the future implementation)

- Unit tests for ring-buffer endpoints (wrap-around, empty/full, epoch reset), mixing math
  (`gain==1` fast path, gain dB→linear, block-voice override), buffer-flag transitions
  (`INVALID`/`VALID`/`SILENT`), and format validation.
- COM integration test: load DLL, `DllGetClassObject` → factory → `CreateInstance`,
  query all four interfaces, verify `GetRegistrationProperties` values, call
  `Initialize` with realistic `APOInitSystemEffects(2)` blobs and a fake
  `IPropertyStore` returning `PKEY_AudioEndpoint_GUID`.
- Loopback/hardware test on a real capture endpoint: install on a microphone, render a
  known tone through the daemon, record via WASAPI and verify correlation/latency; verify
  mic passthrough when idle, mic gain scaling, block-voice replacement, stop/reset, and
  uninstall restoration.
- Registry tests on a disposable key/VM: register/unregister idempotence, backup/restore
  round-trip, cleanup of COM key and FxProperties.

---

## 7. Open Questions & Unproven Gaps

The following were observed or inferred but not fully traced to a behavioral guarantee:

1. **Per-setup-mode FxProperties slot selection**: `Soundpad.exe` contains template
   strings for all `PKEY_FX_*` CLSIDs and processing modes, plus `Setup mode` / `AutoMode`
   strings; the exact rule choosing SFX vs MFX vs EFX (or combinations) per device/setup
   mode was not decoded. The clean-room implementation should choose one documented mode
   (e.g., SFX/MFX) and validate on real endpoints.
2. **Full `SoundpadService.exe` command protocol**: names and general role are confirmed,
   but request/response opcodes and data structures inside `Local\SoundpadServiceMem` were
   not enumerated.
3. **Legacy GUIDs `{...-0AC1...}` / `{...-0AC2...}`**: present in static `1.7.1`
   compatibility tables in `UniteFx.dll` and `Soundpad.exe`; not accepted by
   `DllGetClassObject`. Assumed to be older UniteFx CLSIDs used for migration/cleanup.
4. **PCM vs float format path**: `UploadTask` has conversion/format handling for both
   `KSDATAFORMAT_SUBTYPE_PCM` and `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT`, but the DLL mixing
   loop and receiver index samples as 4-byte floats. Whether non-32-bit container formats
   are ever negotiated in capture APO chains is unverified; treat 32-bit float interleaved
   as the required contract.
5. **`MaxInstances = 0xFFFFFFFF`**: copied literally from the registration descriptor;
   Windows' internal interpretation (e.g., unlimited vs one per stream) was not tested.
6. **Timeouts/limits**: 20 APO slots, 0x14B4 register mapping, 0x40034 per-instance
   mapping, 1,000 ms register/transfer mutex timeouts, 50 ms / duration-derived chunk
   timeout were read from code behavior, but edge-case handling (overflow of byte counts,
   non-multiple-of-4 chunk lengths, multiple simultaneous sessions) was not runtime-tested.
7. **ARM64 binary**: export table, strings, and file structure match x64; instruction-level
   parity (e.g., exact mixing fast paths) was not disassembled. Version string/copyright
   differs slightly (2025 vs 2026).
8. **Log-based failure modes**: `UniteFxControl.log` entries predate the current 1.8.0
   build and only show past access-denied/ApoRegistry failures; no runtime log from a
   working 1.8.0 session was available.
9. **Exact semantics of register-mapping `slotAbiTag = 8`**: both sides require `1` and
   `8`, but the meaning (ABI generation/minor version) is unknown; clean-room code should
   not depend on this magic value.

---

## 8. Confidence

- **High confidence (directly observed in exports, strings, data constants, and control
  flow):** component split, CLSID/IIDs, export behavior, `APO_REG_PROPERTIES` values,
  registration key values, named kernel object names, register mapping and per-instance
  mapping layouts, 36-byte `UNCOMPRESSEDAUDIOFORMAT` header, chunk handshake flags/events,
  APOProcess mixing/block-voice/mic-gain behavior, config registry value names.
- **Medium confidence (inferred from cross-function data flow and string anchors, not
  runtime-verified):** exact endpoint FxProperties write/restore sequence in Soundpad,
  original-APO backup/restore format, `MaxInstances` semantics, full CLI/service protocol,
  PCM path behavior.
- **Unverified:** live `audiodg.exe` loading on Windows 10/11, runtime behavior with
  multiple simultaneous APO instances, ARM64 instruction parity, and every edge case in
  the timeout/overflow handling.
