#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(awk -F'"' '/^\[package\]/{p=1;next} /^\[/{p=0} p && /^version[[:space:]]*=/{print $2; exit}' Cargo.toml)"
if [[ -z "$VERSION" ]]; then
  echo "Could not read [package] version from Cargo.toml" >&2
  exit 1
fi

ARCH="$(uname -m)"
case "$ARCH" in
  x86_64|amd64)
    RUST_ARCH="x86_64"
    DEB_ARCH="amd64"
    ;;
  aarch64|arm64)
    RUST_ARCH="aarch64"
    DEB_ARCH="arm64"
    ;;
  *)
    RUST_ARCH="$ARCH"
    DEB_ARCH="$ARCH"
    ;;
esac

SRC_BIN="${1:-target/release/UsageWatch}"
if [[ ! -f "$SRC_BIN" ]]; then
  echo "Built Linux binary not found at $SRC_BIN. Run cargo build --release first." >&2
  exit 1
fi

mkdir -p dist

# 1. Standalone portable binary (also the target for in-app auto-updates)
PORTABLE="dist/UsageWatch-linux-${RUST_ARCH}"
cp "$SRC_BIN" "$PORTABLE"
chmod 755 "$PORTABLE"

# Render 256px Glass Burn icon using our own binary
ICON_PNG="$(mktemp -d)/usage-watch.png"
"$PORTABLE" --render-icon 256 "$ICON_PNG"

# 2. Portable .tar.gz with desktop entry + icon + user-level install.sh
TAR_STAGE="$(mktemp -d)"
BUNDLE_DIR="$TAR_STAGE/UsageWatch-linux-${RUST_ARCH}"
mkdir -p "$BUNDLE_DIR"
cp "$PORTABLE" "$BUNDLE_DIR/UsageWatch"
cp "$ICON_PNG" "$BUNDLE_DIR/usage-watch.png"

cat > "$BUNDLE_DIR/usage-watch.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Usage Watch
Comment=Track AI usage limits and reset times across accounts
Exec=UsageWatch
Icon=usage-watch
Terminal=false
Categories=Utility;Development;
StartupWMClass=UsageWatch
EOF

cat > "$BUNDLE_DIR/install.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
mkdir -p "$HOME/.local/bin" "$HOME/.local/share/applications" "$HOME/.local/share/icons/hicolor/256x256/apps"
install -m 755 "$HERE/UsageWatch" "$HOME/.local/bin/UsageWatch"
install -m 644 "$HERE/usage-watch.png" "$HOME/.local/share/icons/hicolor/256x256/apps/usage-watch.png"
sed "s|^Exec=.*|Exec=$HOME/.local/bin/UsageWatch|" "$HERE/usage-watch.desktop" > "$HOME/.local/share/applications/usage-watch.desktop"
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$HOME/.local/share/applications" || true
echo "Installed Usage Watch to $HOME/.local/bin/UsageWatch"
EOF
chmod 755 "$BUNDLE_DIR/install.sh"

tar -C "$TAR_STAGE" -czf "dist/UsageWatch-linux-${RUST_ARCH}.tar.gz" "UsageWatch-linux-${RUST_ARCH}"
rm -rf "$TAR_STAGE"

# 3. Native .deb package (when dpkg-deb is available)
if command -v dpkg-deb >/dev/null 2>&1; then
  DEB_ROOT="$(mktemp -d)"
  mkdir -p \
    "$DEB_ROOT/DEBIAN" \
    "$DEB_ROOT/usr/bin" \
    "$DEB_ROOT/usr/share/applications" \
    "$DEB_ROOT/usr/share/icons/hicolor/256x256/apps"

  install -m 755 "$PORTABLE" "$DEB_ROOT/usr/bin/UsageWatch"
  install -m 644 "$ICON_PNG" "$DEB_ROOT/usr/share/icons/hicolor/256x256/apps/usage-watch.png"
  cat > "$DEB_ROOT/usr/share/applications/usage-watch.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Usage Watch
Comment=Track AI usage limits and reset times across accounts
Exec=/usr/bin/UsageWatch
Icon=usage-watch
Terminal=false
Categories=Utility;Development;
StartupWMClass=UsageWatch
EOF

  INSTALLED_KB="$(du -sk "$DEB_ROOT/usr" | awk '{print $1}')"
  cat > "$DEB_ROOT/DEBIAN/control" <<EOF
Package: usage-watch
Version: ${VERSION}
Section: utils
Priority: optional
Architecture: ${DEB_ARCH}
Installed-Size: ${INSTALLED_KB}
Depends: libgtk-3-0, libwebkit2gtk-4.1-0 | libwebkit2gtk-4.0-37, libcurl4, libsqlite3-0
Recommends: libayatana-appindicator3-1 | libappindicator3-1, libnotify-bin, libsecret-tools
Maintainer: Bil8l <https://github.com/Bil8l/usage-watch>
Homepage: https://github.com/Bil8l/usage-watch
Description: Lightweight native desktop widget for tracking AI usage limits
 See how much AI usage you have left and when your limits reset across
 Antigravity, ChatGPT / Codex, Claude, GitHub Copilot, Cursor, and ACP agents.
EOF

  dpkg-deb --build --root-owner-group "$DEB_ROOT" "dist/UsageWatch-linux-${DEB_ARCH}.deb"
  rm -rf "$DEB_ROOT"
fi

rm -rf "$(dirname "$ICON_PNG")"
ls -lh dist/UsageWatch-linux-*
