#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
VERSION="${1:-$(grep -m1 '^version = ' "$ROOT_DIR/Cargo.toml" | sed -E 's/.*"([^"]+)".*/\1/')}"
VERSION="${VERSION#v}"
BIN_DIR="${BIN_DIR:-$ROOT_DIR/target/aarch64-apple-darwin/release}"
OUT_DIR="${OUT_DIR:-$ROOT_DIR/dist}"

STAGE="$ROOT_DIR/target/packaging/macos"
APP_BUNDLE="$STAGE/DeckPad.app"
OUT_DMG="$OUT_DIR/deckpad-${VERSION}-macos-arm64.dmg"

rm -rf "$STAGE"
mkdir -p \
  "$OUT_DIR" \
  "$APP_BUNDLE/Contents/MacOS" \
  "$APP_BUNDLE/Contents/Resources"

for bin in deckpad-gui deckpad-daemon deckpad-cli; do
  install -m 0755 "$BIN_DIR/$bin" "$APP_BUNDLE/Contents/MacOS/$bin"
done

cat > "$APP_BUNDLE/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>DeckPad</string>
  <key>CFBundleExecutable</key>
  <string>deckpad-gui</string>
  <key>CFBundleIdentifier</key>
  <string>dev.seblov.deckpad</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>DeckPad</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSMicrophoneUsageDescription</key>
  <string>DeckPad needs microphone access to mix and route soundboard audio.</string>
</dict>
</plist>
EOF

install -m 0644 "$ROOT_DIR/packaging/assets/deckpad.svg" "$APP_BUNDLE/Contents/Resources/deckpad.svg"
install -m 0644 "$ROOT_DIR/LICENSE-MIT" "$APP_BUNDLE/Contents/Resources/LICENSE-MIT"
install -m 0644 "$ROOT_DIR/LICENSE-APACHE" "$APP_BUNDLE/Contents/Resources/LICENSE-APACHE"

# Ad-hoc sign so Apple Silicon Gatekeeper can run the local bundle cleanly.
if command -v codesign >/dev/null 2>&1; then
  codesign --force --deep --sign - "$APP_BUNDLE"
fi

DMG_STAGE="$STAGE/dmg-root"
mkdir -p "$DMG_STAGE"
cp -R "$APP_BUNDLE" "$DMG_STAGE/DeckPad.app"
ln -s /Applications "$DMG_STAGE/Applications"

rm -f "$OUT_DMG"
hdiutil create \
  -volname "DeckPad ${VERSION}" \
  -srcfolder "$DMG_STAGE" \
  -ov \
  -format UDZO \
  "$OUT_DMG"

echo "Built $OUT_DMG"
