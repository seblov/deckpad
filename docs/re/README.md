# Clean-Room Reverse-Engineering Specifications

This directory holds clean-room technical specifications produced during Phase 1 (see [docs/re-plan.md](../re-plan.md)).

Planned documents:
- `spl-format.md` — Soundpad `.spl` soundlist schema and encoding rules
- `remote-control-api.md` — Soundpad Remote Control Named Pipe protocol & command reference
- `win-apo.md` — Windows APO COM interface, FX registry registration, and shared-memory audio transport
- `dsp-normalization.md` — Loudness normalization, mixing, clipping protection, and playback state machine
- `elgato-streamdeck.md` — Elgato Stream Deck 7.x HID models, `.streamDeckProfile` v2/v3 schema, folder navigation, and built-in action catalog

**Do not commit proprietary binaries, DLLs, or raw disassembly dumps here.**
