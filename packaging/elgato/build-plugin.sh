#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
VERSION="${1:-$(grep -m1 '^version = ' "$ROOT_DIR/Cargo.toml" | sed -E 's/.*"([^"]+)".*/\1/')}"
VERSION="${VERSION#v}"
OUT_DIR="${OUT_DIR:-$ROOT_DIR/dist}"

PLUGIN_SRC="$ROOT_DIR/plugins/elgato-streamdeck/dev.seblov.deckpad.sdPlugin"
STAGE="$ROOT_DIR/target/packaging/elgato"
OUT_PLUGIN="$OUT_DIR/deckpad-${VERSION}-elgato.streamDeckPlugin"

rm -rf "$STAGE" "$OUT_PLUGIN"
mkdir -p "$OUT_DIR" "$STAGE"
cp -R "$PLUGIN_SRC" "$STAGE/dev.seblov.deckpad.sdPlugin"

# Copy shared vector icons into the plugin bundle if not already present.
mkdir -p "$STAGE/dev.seblov.deckpad.sdPlugin/imgs"
for name in plugin-icon action-play action-stop action-pause action-mic action-volume; do
  if [ ! -f "$STAGE/dev.seblov.deckpad.sdPlugin/imgs/${name}.svg" ]; then
    cp "$ROOT_DIR/packaging/assets/deckpad.svg" "$STAGE/dev.seblov.deckpad.sdPlugin/imgs/${name}.svg"
  fi
done

# Stamp plugin version (Elgato expects 4-part version major.minor.patch.0).
CLEAN_VER="$(echo "$VERSION" | cut -d- -f1)"
python3 -c '
import json, pathlib
p = pathlib.Path("'"$STAGE"'/dev.seblov.deckpad.sdPlugin/manifest.json")
data = json.loads(p.read_text())
data["Version"] = "'"$CLEAN_VER"'.0"
p.write_text(json.dumps(data, indent=2) + "\n")
'

python3 -c '
import os, zipfile
stage = "'"$STAGE"'"
out_path = "'"$OUT_PLUGIN"'"
with zipfile.ZipFile(out_path, "w", zipfile.ZIP_DEFLATED) as zf:
    for root, _, files in os.walk(stage):
        for f in sorted(files):
            full = os.path.join(root, f)
            rel = os.path.relpath(full, stage)
            zf.write(full, rel)
'

echo "Built $OUT_PLUGIN"
