#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
VERSION="${1:-$(grep -m1 '^version = ' "$ROOT_DIR/Cargo.toml" | sed -E 's/.*"([^"]+)".*/\1/')}"
VERSION="${VERSION#v}"
ARCH="$(uname -m)"
BIN_DIR="${BIN_DIR:-$ROOT_DIR/target/release}"
OUT_DIR="${OUT_DIR:-$ROOT_DIR/dist}"

APPDIR="$ROOT_DIR/target/packaging/appimage/DeckPad.AppDir"
OUT_APPIMAGE="$OUT_DIR/deckpad-${VERSION}-linux-${ARCH}.AppImage"

rm -rf "$APPDIR"
mkdir -p \
  "$OUT_DIR" \
  "$APPDIR/usr/bin" \
  "$APPDIR/usr/share/applications" \
  "$APPDIR/usr/share/icons/hicolor/256x256/apps" \
  "$APPDIR/usr/share/icons/hicolor/scalable/apps" \
  "$APPDIR/usr/share/metainfo"

for bin in deckpad-gui deckpad-daemon deckpad-cli; do
  install -m 0755 "$BIN_DIR/$bin" "$APPDIR/usr/bin/$bin"
  if command -v strip >/dev/null 2>&1; then
    strip --strip-unneeded "$APPDIR/usr/bin/$bin"
  fi
done

install -m 0644 "$ROOT_DIR/packaging/assets/deckpad.desktop" "$APPDIR/dev.seblov.deckpad.desktop"
install -m 0644 "$ROOT_DIR/packaging/assets/deckpad.desktop" "$APPDIR/usr/share/applications/dev.seblov.deckpad.desktop"
install -m 0644 "$ROOT_DIR/packaging/assets/deckpad.png" "$APPDIR/deckpad.png"
install -m 0644 "$ROOT_DIR/packaging/assets/deckpad.png" "$APPDIR/.DirIcon"
install -m 0644 "$ROOT_DIR/packaging/assets/deckpad.png" "$APPDIR/usr/share/icons/hicolor/256x256/apps/deckpad.png"
install -m 0644 "$ROOT_DIR/packaging/assets/deckpad.svg" "$APPDIR/usr/share/icons/hicolor/scalable/apps/deckpad.svg"
install -m 0644 "$ROOT_DIR/packaging/assets/deckpad.appdata.xml" "$APPDIR/usr/share/metainfo/dev.seblov.deckpad.appdata.xml"

cat > "$APPDIR/AppRun" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
HERE="$(dirname "$(readlink -f "$0")")"
export PATH="${HERE}/usr/bin:${PATH}"

case "${1:-}" in
  --daemon|daemon)
    shift
    exec "${HERE}/usr/bin/deckpad-daemon" "$@"
    ;;
  --cli|cli)
    shift
    exec "${HERE}/usr/bin/deckpad-cli" "$@"
    ;;
  *)
    exec "${HERE}/usr/bin/deckpad-gui" "$@"
    ;;
esac
EOF
chmod +x "$APPDIR/AppRun"

APPIMAGETOOL="${APPIMAGETOOL:-$(command -v appimagetool || true)}"
if [ -z "$APPIMAGETOOL" ]; then
  TOOLS_DIR="$ROOT_DIR/target/packaging/tools"
  mkdir -p "$TOOLS_DIR"
  APPIMAGETOOL="$TOOLS_DIR/appimagetool-${ARCH}.AppImage"
  if [ ! -x "$APPIMAGETOOL" ]; then
    curl -fsSL -o "$APPIMAGETOOL" \
      "https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-${ARCH}.AppImage"
    chmod +x "$APPIMAGETOOL"
  fi
fi

ARCH="$ARCH" APPIMAGE_EXTRACT_AND_RUN=1 "$APPIMAGETOOL" "$APPDIR" "$OUT_APPIMAGE"
chmod +x "$OUT_APPIMAGE"
echo "Built $OUT_APPIMAGE"
