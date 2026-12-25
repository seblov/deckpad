# Soundpad `.spl` Soundlist Format (Clean-Room Specification)

This document specifies the `.spl` soundlist XML format used by Soundpad `4.0.35` (Windows x64, PE `Soundpad.exe`, SHA-256 `7c3249269bd6f33f6826a002b41b93c9f0fdb69b1c32b3d0f47aa039feadab4b`).

It was derived from the binary's serializer/deserializer routines and verified against the XML shape of `.spl` files written by that version. No proprietary files, installed sound data, or binary material are included here or in `tests/fixtures/`; all fixtures are synthetic.

## Evidence anchors

All RVAs are relative to the PE image base `0x140000000`. No version field exists in the XML; the version below is the PE file version (`4.0.35`).

| Area | Routine / constant |
|---|---|
| Whole soundlist loader | RVA `0x1e67b0` |
| Category loader | RVA `0x1e8ed0` |
| Hotbar item loader | RVA `0x1ea010` |
| Whole soundlist writer | RVA `0x1ea2c0` |
| Category writer | RVA `0x1eb4c0` |
| Sound writer | RVA `0x1ec930` |
| Stats loader / writer | RVA `0x205b20` / `0x206110` |
| Hotkey value model | RVA `0x12c1b0` constructor; setters `0x12c410`, `0x12c480`, `0x12c500`; display/name resolution `0x12c580`, `0x12ca70`, `0x12c770` |
| Date parse/format | `%Y-%m-%d` (`0x8aa110`); parser `0xff7d0`; formatting helpers `0xffaf0`, `0x1bf370`, `0x1c0540` |
| Hash format | `%u-%u-%u` (`0x8c3458`); NTFS/file-id computation `0x1bf510` |
| XML parser / writer | Expat-backed wxXmlDocument; loader forces `UTF-8` (`0x8c6a08`) |

## 1. Container and encoding

- XML 1.0 document, UTF-8 encoded. Observed writer output has **no BOM**, LF line endings (`\n`), a trailing newline, two-space indentation, and self-closing empty elements (`<.../>`).
- Canonical declaration:
  ```xml
  <?xml version="1.0" encoding="UTF-8"?>
  ```
- The root element name is matched **case-sensitively** and must be `Soundlist`.
- The writer emits XML attribute escaping for `&`, `"`, `<`, `>` as produced by wxXmlDocument (observed `&amp;` and `&quot;`; `'` remains unescaped in double-quoted attributes). Non-ASCII characters are written directly as UTF-8.
- The format is attribute-only: no text content is stored on any element. Unknown elements, unknown attributes, comments, and processing instructions are ignored by the loader. The writer emits only the known attributes described below, so unknown data is not preserved on re-save.
- Child order emitted by the writer is: all top-level `<Sound>` elements, then `<Categories>`, then `<Hotbar>`. The loader dispatches each root child by tag name and tolerates other orders (and repeated containers), but canonical fixtures use the writer order.
- The loader skips malformed/empty sound entries and ignores invalid references rather than aborting the whole document once the root is valid.

## 2. Root element `<Soundlist>`

Attributes are optional and normally omitted by the canonical writer unless one of the modes below applies.

| Attribute | Type / canonical encoding | Meaning and loader/writer behavior |
|---|---|---|
| `url` | string | Optional metadata URL/path. Written only when writer metadata mode is enabled and a non-empty source URL is present; `saved` is written only in that case and only when `url` is also written. On load, `url` is consumed only when the loader's metadata mode is enabled; otherwise ignored. If non-empty and the path-existence check fails, the stored value is cleared. |
| `saved` | integer base-10 (`"0"` / `"1"` from writer) | Paired with root `url`. On load it is parsed only when root `url` is non-empty; a non-zero value records the saved state only if the URL path check succeeds. Any parseable base-10 integer is accepted; the writer emits the boolean as `0`/`1`. |
| `rel` | string directory prefix, including trailing path separator when emitted | Enables relative sound URLs. On save the writer computes the soundlist file's directory (`GetPath` with separator); if **every** top-level sound's URL directory equals that directory (and relative mode is selected), it writes `rel="<dir>\"`/`rel="<dir>/"` and emits each sound's bare filename as `url`. If any sound lives elsewhere, `rel` is omitted and absolute URLs are written. See §3 resolution order. |

`url`/`saved` and `rel` are alternative canonical modes; `rel=""` or whitespace-only values are treated as absent by the loader.

### Relative URL resolution on load

When root `rel` is non-empty:

1. Let `currentDir` be the directory of the `.spl` file on disk.
2. If `rel` equals `currentDir` (string compare), each sound's `url` is resolved as `rel + url`.
3. Otherwise, the loader first tries `currentDir + url`; if that path exists, it is used. If it does not exist, it falls back to `rel + url`.

If root `rel` is absent/empty, each sound's `url` is used as-is (absolute path or whatever the application can open). Concatenation is direct string concatenation, which is why `rel` carries the trailing separator.

## 3. `<Sound>` and legacy `<SoundFile>` elements

### 3.1 Element names and placement

- Top-level child elements of `<Soundlist>`. The writer emits `<Sound>`.
- The loader accepts both `<Sound>` and its legacy alias `<SoundFile>` as a top-level sound entry.
- A `<Sound>` entry is ignored if its `url` attribute is missing or empty. Each successfully loaded top-level sound receives a zero-based internal index in document order; `<Categories>/<Category>/<Sound id="N"/>` references that index.
- `<Sound>` has no child elements in the writer output; any child elements are ignored by the loader.

### 3.2 Attributes

| Attribute | Type / canonical encoding | Required | Writer behavior | Loader behavior |
|---|---|---|---|---|
| `hash` | string; canonical form `%u-%u-%u` | No (writer always emits) | Always written from the sound's stats/ID object. | If present and non-empty, used verbatim. If missing/empty, computed from the file path (see §3.3). |
| `url` | string path | Yes | Absolute full path, or bare filename when root `rel` is emitted. | Stored as the sound path (not trimmed), then parsed into full path, directory, and filename components. Missing/empty -> skip entry. |
| `artist` | string | No; writer emits even when empty | Always written (empty string if unset). | Leading/trailing whitespace trimmed; default empty. |
| `title` | string | No; writer emits even when empty | Always written (empty string if unset). | Leading/trailing whitespace trimmed; default empty. |
| `duration` | string `M:SS` | No; writer emits even when empty | Always written from stored duration string. | Stored verbatim and also parsed into integer seconds: `minutes * 60 + seconds` (the canonical strings observed are `M:SS`, e.g. `0:13`, `5:13`); missing/malformed yields 0. |
| `addedOn` | date string `YYYY-MM-DD` | No; writer emits even when empty | Always written from stored date string. | Parsed with `%Y-%m-%d`; valid date is canonicalized to `YYYY-MM-DD`; invalid/missing clears it to empty. |
| `lastPlayedOn` | date string `YYYY-MM-DD` | No | **Not emitted** (stats live in `stats.spl`; see §7). | Accepted on input as a legacy/compat attribute. If non-empty, parsed with the same date parser and stored in the sound's stats object. Ignored if invalid. |
| `playCount` | integer base-10 | No | **Not emitted** (stats live in `stats.spl`). | Accepted on input as a legacy/compat attribute. Parsed base-10; stored only if parsing succeeds and value is non-zero. |
| `keyModifiers` | integer bitmask (§4) | No | Emitted together with `key` iff no `numCode` is set and `key != 0`. | Parsed base-10; on success stored as hotkey modifiers. |
| `key` | integer Win32 virtual-key code (`VK_*`) | No | Emitted together with `keyModifiers` iff no `numCode` is set and `key != 0`. | Parsed base-10; on success stored as hotkey key. Setting a non-zero key clears `numCode` to `-1`. |
| `numCode` | integer >= 0 (numpad/numeric hotkey code) | No | Emitted alone (without `keyModifiers`/`key`) iff set (`!= -1`). | Parsed base-10 and applied only if the hotkey's `numCode` is still unset (`< 0`). Setting it clears `key` to `0`. |
| `altCode` | integer >= 0 | No | **Not emitted** (legacy alias). | Parsed base-10 and applied as `numCode` before `numCode` is read. If both are present, `altCode` wins because `numCode` is then no longer unset. |
| `color` | 6-digit hex string `RRGGBB` (`%06X` uppercase, no `#`) | No | Emitted iff a color is set (`!= -1`), formatted uppercase with zero padding. | Parsed base-16; accepted when value is in `0..0xFFFFFF` (and the sentinel `-1` means unset). Invalid/out-of-range values are ignored. |
| `customTag` | string | No | Emitted iff non-empty and different from the generated label (`artist - title`, or the single non-empty one of artist/title). | Trimmed at both ends; if equal to the generated label it is cleared; empty stays unset. |

Notes:
- `artist`/`title` trimming happens before the generated label is computed. The generated label is `artist + " - " + title` when both are non-empty, otherwise the non-empty one, otherwise empty.
- `hash` format (`0x1bf510`): for files on an NTFS volume it is `<volumeSerialNumber>-<fileIndexHigh>-<fileIndexLow>` using unsigned decimal 32-bit values (`%u-%u-%u`), obtained from `GetVolumeInformationW` + `CreateFileW`/`GetFileInformationByHandle`. If the file cannot be opened or the volume is not NTFS, the hash falls back to a path string. Readers must treat the value as an opaque string and should preserve it verbatim; they are not required to recompute it.
- The omitted `lastPlayedOn`/`playCount` on write do not mean the data is discarded by Soundpad: they are persisted in the companion `stats.spl`. They are accepted on `<Sound>` for backwards compatibility/import only.

## 4. Hotkey encoding

Sound and Category hotkeys use the same integer encoding. The in-memory hotkey object stores three 32-bit fields and a packed comparison key:

- `keyModifiers` (field at hotkey+0x10)
- `key` (field at hotkey+0x14)
- `numCode` (field at hotkey+0x18; default `-1`)
- packed ID at hotkey+0x8:
  - normal hotkey: `(keyModifiers << 16) | key`
  - numcode hotkey: `0x100000000 + numCode`

Defaults: `keyModifiers = 0`, `key = 0`, `numCode = -1` (no hotkey).

### 4.1 `keyModifiers` bits

`0x12ca70` maps the bitmask to modifier labels; each bit corresponds to:

| Bit | Modifier |
|---|---|
| `0x0001` | Alt (left/general) |
| `0x0002` | Ctrl (left/general) |
| `0x0004` | Shift (left/general) |
| `0x0008` | Win (left/general) |
| `0x0010` | Right Ctrl |
| `0x0020` | Right Shift |
| `0x0040` | Right Win |
| `0x0080` | Right Alt |

Other bits are not assigned in the label routine. Values are serialized in decimal.

### 4.2 `key`

A Win32 virtual-key code (`VK_*`, e.g. `65` = `0x41` = `A`, `0x70` = `F1`). Display resolution uses `MapVirtualKeyW(vk, MAPVK_VK_TO_VSC)` followed by `GetKeyNameTextW`. `0` means no key and prevents the normal hotkey attributes from being emitted. Serialized in decimal.

### 4.3 `numCode` / `altCode`

A numeric hotkey code stored as a non-negative integer; `-1` is the unset sentinel. At most one of the two hotkey forms is written:

- If `numCode != -1`: emit `numCode="<n>"` only (`key` is forced to `0`; `keyModifiers` is not written by the writer).
- Else if `key != 0`: emit `keyModifiers="<mask>" key="<vk>"`.
- Else: emit no hotkey attributes.

Loader nuance: `altCode` is read first and calls the numCode setter; `numCode` is then read only if the hotkey's numCode field is still negative. Therefore `altCode` is a legacy synonym for `numCode`, and if both attributes are present `altCode` takes precedence. The writer never emits `altCode`. Negative `numCode`/`altCode` values other than the `-1` sentinel are not produced by the writer and have undefined/unvalidated behavior on load.

## 5. `<Categories>` and `<Category>`

`<Categories>` is a container with no attributes and a flat list of `<Category>` children (the format has no nested `<Category>` hierarchy; a `<Category>` only contains `<Sound id="..."/>` references). If `<Categories>` is missing, the loader's fallback path synthesizes the built-in categories (not written by the serializer in that case).

### 5.1 `<Category>` attributes

| Attribute | Type / canonical encoding | Writer behavior | Loader behavior |
|---|---|---|---|
| `type` | integer; loader recognizes `1` and `2` | Emitted **only** when internal type is `1` (value `"1"`). Internal type `2` and normal type `0` are written without a `type` attribute. | Parsed base-10. `1` = built-in "All sounds" category: loader binds the pre-created singleton ("All sounds", default icon `stock_icon_cat_list`), does not read `name`, and does not read child `<Sound id>` refs. `2` = built-in "My Sounds" category: loader constructs the default category ("My Sounds", default icon `stock_icon_cat_home`) and does not read `name`; children are read. Any other/absent value creates a normal category and reads `name`. |
| `name` | string | Emitted for every category whose type is not `1` (i.e. normal and type-2). | Read and passed to category construction for normal categories; default display name if missing/empty is `New Category`. Ignored for `type="1"`/`type="2"`. |
| `icon` | string token/path | Always emitted (even if empty). | Stored verbatim; default empty if absent. Common stock tokens observed: `stock_icon_cat_list`, `stock_icon_cat_home`, `stock_icon_cat_dir`. |
| `hidden` | string boolean, exact lowercase `"true"` | Emitted as `hidden="true"` iff internal hidden flag is set. | Compare is case-sensitive exact `"true"`. When equal, the loader sets `hidden = (category type == 1)`; in 4.0.35 this flag is therefore only effective for the built-in All sounds category (non-type-1 categories become/remain not hidden). Absent or any other value leaves it false. |
| `recordings` | string boolean, exact lowercase `"true"` | Emitted as `recordings="true"` iff internal recordings flag is set. | Exact `"true"` sets the recordings flag; absent/other values leave false. |
| `color` | 6-digit hex `RRGGBB` (`%06X` uppercase) | Emitted iff set (`!= -1`). | Parsed base-16; accepted in `0..0xFFFFFF`; `-1` sentinel = unset; invalid ignored. Category color is independent of sound color. |
| `index` | numeric string, normalized to at most 2 digits | Emitted iff the internal index string is non-empty and type != 1. | Read only for type != 1. Must be an all-digit string; the category index setter validates it and stores at most the first 2 digits; when the two-digit-index setting is enabled a 1-digit value is left-padded with `0` (type `1` uses `"0"`/`"00"`). Non-numeric values are ignored. Used for index-based hotkeys (e.g. category index `5`). |
| `keyModifiers` | integer bitmask (§4) | Emitted together with `key` iff no `numCode` and `key != 0`. | Parsed base-10 and applied to the category's hotkey. |
| `key` | integer Win32 VK code (§4) | Emitted together with `keyModifiers` iff no `numCode` and `key != 0`. | Parsed base-10. Setting non-zero clears `numCode`. |
| `numCode` | integer >= 0 (§4) | Emitted alone iff set (`!= -1`). | Parsed base-10 and applied only if the hotkey numCode is still negative; setting it clears `key`. Category loader has no `altCode` alias. |

### 5.2 `<Category>/<Sound id="N"/>` references

- Element name `Sound`, single attribute `id` in base-10.
- `id` is the zero-based index of a top-level `<Sound>`/`<SoundFile>` entry in document order.
- The loader validates that the parsed index is within `[0, soundCount)`. Out-of-range or non-numeric ids are ignored.
- The loader tracks referenced ids in an ordered set for the load (RVA `0x1e7495`/`0x1e8b1f`); an id already referenced is ignored on subsequent occurrences, including across categories. The writer emits one `<Sound id="N"/>` per sound in the category's stored sound vector, in vector order, using that sound's top-level index.
- Type `1` (All sounds) categories do not serialize or load child references.

## 6. `<Hotbar>`, `<HotbarPage>`, `<HotbarItem>`

- `<Hotbar>`: root child container, no attributes.
- Canonical writer output is a sequence of `<HotbarPage>` children, one per hotbar page, in page order:
  ```xml
  <Hotbar>
    <HotbarPage>
      <HotbarItem id="0" soundId="0"/>
    </HotbarPage>
  </Hotbar>
  ```
- `<HotbarPage>`: no attributes; contains zero or more `<HotbarItem>` children (an empty page is written as `<HotbarPage/>`).
- `<HotbarItem>`:
  - `id`: integer base-10, must be `>= 0` (values `<= -1` or parse failures skip the item). It is a non-negative hotbar item identifier; the loader does not require uniqueness or an upper bound.
  - `soundId`: integer base-10, zero-based index into the top-level sound list. The loader requires `0 <= soundId < soundCount`; otherwise the item is skipped. The writer emits the sound's top-level index (equivalently its internal sound index) as `soundId`.
  - Both attributes are written by the serializer for every stored item.
- Legacy compatibility: if `<Hotbar>` has direct `<HotbarItem>` children instead of `<HotbarPage>` wrappers, the loader collects all direct `<HotbarItem>` children of `<Hotbar>` into one page. The writer always emits `<HotbarPage>` wrappers.

## 7. Companion file `stats.spl`

Soundpad stores per-sound play counts and last-played dates in a separate file (`...\Leppsoft\stats.spl`), which uses the same XML declaration, UTF-8/LF/two-space-indentation style and shares the `.spl` extension.

Root element: `<Stats>` (no attributes). Children: `<Sound>` elements with:

| Attribute | Type | Behavior |
|---|---|---|
| `hash` | string | Required; loader skips entries with missing/empty hash. Matches the sound's `hash` from the soundlist. |
| `playCount` | integer base-10 | Parsed base-10; stored if parse succeeds. Writer emits only entries whose playCount is `> 0` (entries with 0 are omitted). |
| `lastPlayedOn` | date string `YYYY-MM-DD` | Parsed with the soundlist date parser (`%Y-%m-%d`); stored in the stats object. Writer emits it for every emitted entry (attribute present; empty when unset). |

The soundlist loader also accepts `lastPlayedOn` and `playCount` directly on `<Sound>` for compatibility (see §3.2), but the soundlist writer does not emit them.

## 8. Timestamps and date handling

- `addedOn` (sound) and `lastPlayedOn` (stats and legacy sound) use date strings parsed/formatted with `%Y-%m-%d`, i.e. `YYYY-MM-DD` (e.g. `2026-02-01`).
- Invalid date strings clear the stored value rather than aborting the load. The writer emits the stored canonical date string (empty string if unset).
- UI-localized date formats (`%F`/`%x` paths seen in the binary) are for display only and are not stored in `.spl`.

## 9. Explicitly absent fields / clean-room gap notes

The following features were checked for in the `4.0.35` soundlist serializer/deserializer and are **not** attributes or elements of `.spl`:

- **Per-sound dB gain / volume / normalization**: not present in the soundlist XML. Volume processing (voice volume, normalization, fixed/dynamic adjustment) is global configuration outside `.spl`; the audio editor's "Adjust volume to" edits the audio file.
- **Trim points / crop / cut / fade-in / fade-out / reverse**: not present in `.spl`. Strings for these operations belong to the audio editor and its "Save changes to `%s`?" workflow, which writes audio files, not soundlist XML.
- No version/header attribute exists beyond the XML declaration and root element name.
- No category hierarchy element exists (only flat `<Category>` under `<Categories>`); category grouping/order is represented by the `<Category>` order and `index` string.

Remaining low-confidence/edge details to validate against future Soundpad versions:

- The exact higher-level purpose of root `url`/`saved` metadata (the parser behavior and existence check are verified; the download/sync consumer was not analyzed).
- The intended role of internal category `type="2"` beyond its built-in defaults (`My Sounds`/`stock_icon_cat_home`, `name` skipped); the writer never emits `type="2"`.
- The `hidden` loader quirk for non-type-1 categories (code sets `hidden = (type == 1)` only when the attribute equals `"true"`); a future version may fix this.
- Exact fallback string used for `hash` when the file is inaccessible or on a non-NTFS volume; the writer emits the computed/fallback string and readers should preserve it opaquely.
- The loader's acceptance of arbitrary negative/overflowing hotkey integers; canonical writer output stays within the documented domains.

## 10. Synthetic fixtures

`tests/fixtures/` contains clean-room examples covering the schema:

| File | Coverage |
|---|---|
| `minimal.spl` | Smallest canonical soundlist: one sound, built-in All sounds category, normal category with one `<Sound id>`, empty `<HotbarPage/>`. |
| `full-featured.spl` | Multiple sounds, all Sound attributes (`hash`, `url`, `artist`, `title`, `duration`, `addedOn`, `color`, `customTag`), normal (`keyModifiers`+`key`) and `numCode` hotkeys, category `recordings`/`color`/`index`/hotkeys, multiple hotbar pages and items. |
| `relative.spl` | Root `rel` directory prefix and relative filename `url` values. |
| `root-metadata.spl` | Root `url` + `saved` metadata attributes. |
| `legacy-compat.spl` | Loader-only compatibility forms: `<SoundFile>` alias, `altCode` alias, legacy `lastPlayedOn`/`playCount` on Sound, direct `<HotbarItem>` children under `<Hotbar>`. |
| `stats.spl` | Companion `<Stats>` file format with `hash`, `playCount`, `lastPlayedOn`. |

All fixtures are synthetic UTF-8/LF XML and are intended to be validated by the schema parser/tests added in the implementation phase.
