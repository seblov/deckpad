#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
VERSION="${1:-$(grep -m1 '^version = ' "$ROOT_DIR/Cargo.toml" | sed -E 's/.*"([^"]+)".*/\1/')}"
VERSION="${VERSION#v}"
ARCH="$(dpkg --print-architecture 2>/dev/null || echo amd64)"
BIN_DIR="${BIN_DIR:-$ROOT_DIR/target/release}"
OUT_DIR="${OUT_DIR:-$ROOT_DIR/dist}"

STAGE="$ROOT_DIR/target/packaging/deb/deckpad_${VERSION}_${ARCH}"
OUT_DEB="$OUT_DIR/deckpad-${VERSION}-linux-${ARCH}.deb"

rm -rf "$STAGE"
mkdir -p \
  "$OUT_DIR" \
  "$STAGE/DEBIAN" \
  "$STAGE/usr/bin" \
  "$STAGE/usr/share/applications" \
  "$STAGE/usr/share/icons/hicolor/scalable/apps" \
  "$STAGE/usr/lib/systemd/user" \
  "$STAGE/usr/lib/udev/rules.d" \
  "$STAGE/usr/share/doc/deckpad"

for bin in deckpad-gui deckpad-daemon deckpad-cli; do
  install -m 0755 "$BIN_DIR/$bin" "$STAGE/usr/bin/$bin"
  if command -v strip >/dev/null 2>&1; then
    strip --strip-unneeded "$STAGE/usr/bin/$bin"
  fi
done

install -m 0644 "$ROOT_DIR/packaging/assets/deckpad.desktop" "$STAGE/usr/share/applications/deckpad.desktop"
install -m 0644 "$ROOT_DIR/packaging/assets/deckpad.svg" "$STAGE/usr/share/icons/hicolor/scalable/apps/deckpad.svg"
install -m 0644 "$ROOT_DIR/packaging/assets/deckpad-daemon.service" "$STAGE/usr/lib/systemd/user/deckpad-daemon.service"
install -m 0644 "$ROOT_DIR/packaging/assets/70-deckpad-streamdeck.rules" "$STAGE/usr/lib/udev/rules.d/70-deckpad-streamdeck.rules"
install -m 0644 "$ROOT_DIR/LICENSE-MIT" "$STAGE/usr/share/doc/deckpad/LICENSE-MIT"
install -m 0644 "$ROOT_DIR/LICENSE-APACHE" "$STAGE/usr/share/doc/deckpad/LICENSE-APACHE"

INSTALLED_SIZE="$(du -sk "$STAGE" | awk '{print $1}')"

cat > "$STAGE/DEBIAN/control" <<EOF
Package: deckpad
Version: ${VERSION}
Section: sound
Priority: optional
Architecture: ${ARCH}
Installed-Size: ${INSTALLED_SIZE}
Depends: libc6, libgcc-s1, libudev1, libasound2t64 | libasound2
Maintainer: DeckPad Developers <https://github.com/seblov/deckpad>
Homepage: https://github.com/seblov/deckpad
Description: Cross-platform Rust soundboard and Elgato Stream Deck controller
 DeckPad is a clean-room Rust soundboard and native Elgato Stream Deck
 controller with Soundpad .spl soundlist and Remote Control API compatibility.
 Includes deckpad-gui, deckpad-daemon, and deckpad-cli.
EOF

dpkg-deb --build --root-owner-group "$STAGE" "$OUT_DEB"
echo "Built $OUT_DEB"
