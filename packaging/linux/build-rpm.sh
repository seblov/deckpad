#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
VERSION="${1:-$(grep -m1 '^version = ' "$ROOT_DIR/Cargo.toml" | sed -E 's/.*"([^"]+)".*/\1/')}"
VERSION="${VERSION#v}"
RPM_VERSION="${VERSION//-/_}"
ARCH="$(uname -m)"
BIN_DIR="${BIN_DIR:-$ROOT_DIR/target/release}"
OUT_DIR="${OUT_DIR:-$ROOT_DIR/dist}"

RPMBUILD_DIR="$ROOT_DIR/target/packaging/rpm"
rm -rf "$RPMBUILD_DIR"
mkdir -p \
  "$OUT_DIR" \
  "$RPMBUILD_DIR/BUILD" \
  "$RPMBUILD_DIR/RPMS" \
  "$RPMBUILD_DIR/SOURCES" \
  "$RPMBUILD_DIR/SPECS" \
  "$RPMBUILD_DIR/SRPMS"

SPEC_FILE="$RPMBUILD_DIR/SPECS/deckpad.spec"

cat > "$SPEC_FILE" <<EOF
%global debug_package %{nil}

Name:           deckpad
Version:        ${RPM_VERSION}
Release:        1%{?dist}
Summary:        Cross-platform Rust soundboard and Elgato Stream Deck controller
License:        MIT OR Apache-2.0
URL:            https://github.com/seblov/deckpad
Requires:       alsa-lib, systemd-libs

%description
DeckPad is a clean-room Rust soundboard and native Elgato Stream Deck
controller with Soundpad .spl soundlist and Remote Control API compatibility.
Includes deckpad-gui, deckpad-daemon, and deckpad-cli.

%install
mkdir -p %{buildroot}/usr/bin
mkdir -p %{buildroot}/usr/share/applications
mkdir -p %{buildroot}/usr/share/icons/hicolor/scalable/apps
mkdir -p %{buildroot}/usr/lib/systemd/user
mkdir -p %{buildroot}/usr/lib/udev/rules.d
mkdir -p %{buildroot}/usr/share/doc/deckpad

install -m 0755 "${BIN_DIR}/deckpad-gui" %{buildroot}/usr/bin/deckpad-gui
install -m 0755 "${BIN_DIR}/deckpad-daemon" %{buildroot}/usr/bin/deckpad-daemon
install -m 0755 "${BIN_DIR}/deckpad-cli" %{buildroot}/usr/bin/deckpad-cli
install -m 0644 "${ROOT_DIR}/packaging/assets/deckpad.desktop" %{buildroot}/usr/share/applications/deckpad.desktop
install -m 0644 "${ROOT_DIR}/packaging/assets/deckpad.svg" %{buildroot}/usr/share/icons/hicolor/scalable/apps/deckpad.svg
install -m 0644 "${ROOT_DIR}/packaging/assets/deckpad-daemon.service" %{buildroot}/usr/lib/systemd/user/deckpad-daemon.service
install -m 0644 "${ROOT_DIR}/packaging/assets/70-deckpad-streamdeck.rules" %{buildroot}/usr/lib/udev/rules.d/70-deckpad-streamdeck.rules
install -m 0644 "${ROOT_DIR}/LICENSE-MIT" %{buildroot}/usr/share/doc/deckpad/LICENSE-MIT
install -m 0644 "${ROOT_DIR}/LICENSE-APACHE" %{buildroot}/usr/share/doc/deckpad/LICENSE-APACHE

%files
/usr/bin/deckpad-gui
/usr/bin/deckpad-daemon
/usr/bin/deckpad-cli
/usr/share/applications/deckpad.desktop
/usr/share/icons/hicolor/scalable/apps/deckpad.svg
/usr/lib/systemd/user/deckpad-daemon.service
/usr/lib/udev/rules.d/70-deckpad-streamdeck.rules
%doc /usr/share/doc/deckpad/LICENSE-MIT
%doc /usr/share/doc/deckpad/LICENSE-APACHE
EOF

rpmbuild -bb \
  --define "_topdir ${RPMBUILD_DIR}" \
  --target "${ARCH}" \
  "$SPEC_FILE"

BUILT_RPM="$(find "$RPMBUILD_DIR/RPMS" -name '*.rpm' | head -n 1)"
OUT_RPM="$OUT_DIR/deckpad-${VERSION}-linux-${ARCH}.rpm"
cp "$BUILT_RPM" "$OUT_RPM"
echo "Built $OUT_RPM"
