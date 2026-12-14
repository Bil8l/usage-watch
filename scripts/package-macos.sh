#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(awk -F'"' '/^\[package\]/{p=1;next} /^\[/{p=0} p && /^version[[:space:]]*=/{print $2; exit}' Cargo.toml)"
if [[ -z "$VERSION" ]]; then
  echo "Could not read [package] version from Cargo.toml" >&2
  exit 1
fi

ARM_BIN="target/aarch64-apple-darwin/release/UsageWatch"
X64_BIN="target/x86_64-apple-darwin/release/UsageWatch"
DEFAULT_BIN="target/release/UsageWatch"

mkdir -p dist
APP_DIR="dist/UsageWatch.app"
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/Contents/MacOS" "$APP_DIR/Contents/Resources"

if [[ -f "$ARM_BIN" && -f "$X64_BIN" ]]; then
  echo "Creating Universal 2 binary (arm64 + x86_64)..."
  lipo -create "$ARM_BIN" "$X64_BIN" -output "$APP_DIR/Contents/MacOS/UsageWatch"
elif [[ -f "$DEFAULT_BIN" ]]; then
  echo "Packaging single-arch binary from $DEFAULT_BIN..."
  cp "$DEFAULT_BIN" "$APP_DIR/Contents/MacOS/UsageWatch"
else
  echo "No built macOS binary found. Run cargo build --release first." >&2
  exit 1
fi
chmod 755 "$APP_DIR/Contents/MacOS/UsageWatch"

# Generate multi-resolution AppIcon.icns directly using our built-in Glass Burn renderer
ICONSET_DIR="$(mktemp -d)/AppIcon.iconset"
mkdir -p "$ICONSET_DIR"
BIN="$APP_DIR/Contents/MacOS/UsageWatch"
"$BIN" --render-icon 16   "$ICONSET_DIR/icon_16x16.png"
"$BIN" --render-icon 32   "$ICONSET_DIR/icon_16x16@2x.png"
"$BIN" --render-icon 32   "$ICONSET_DIR/icon_32x32.png"
"$BIN" --render-icon 64   "$ICONSET_DIR/icon_32x32@2x.png"
"$BIN" --render-icon 128  "$ICONSET_DIR/icon_128x128.png"
"$BIN" --render-icon 256  "$ICONSET_DIR/icon_128x128@2x.png"
"$BIN" --render-icon 256  "$ICONSET_DIR/icon_256x256.png"
"$BIN" --render-icon 512  "$ICONSET_DIR/icon_256x256@2x.png"
"$BIN" --render-icon 512  "$ICONSET_DIR/icon_512x512.png"
"$BIN" --render-icon 1024 "$ICONSET_DIR/icon_512x512@2x.png"
iconutil -c icns "$ICONSET_DIR" -o "$APP_DIR/Contents/Resources/AppIcon.icns"
rm -rf "$(dirname "$ICONSET_DIR")"

cat > "$APP_DIR/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>Usage Watch</string>
  <key>CFBundleExecutable</key>
  <string>UsageWatch</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIdentifier</key>
  <string>com.usagewatch.app</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Usage Watch</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>${VERSION}</string>
  <key>CFBundleVersion</key>
  <string>${VERSION}</string>
  <key>LSMinimumSystemVersion</key>
  <string>11.0</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSPrincipalClass</key>
  <string>NSApplication</string>
</dict>
</plist>
EOF

# Ad-hoc sign so Apple Silicon runs the Universal bundle cleanly
codesign --force --deep --sign - "$APP_DIR"

# 1. Create app.zip for in-app auto-updater
rm -f dist/UsageWatch-macOS-app.zip
ditto -c -k --sequesterRsrc --keepParent "$APP_DIR" dist/UsageWatch-macOS-app.zip

# 2. Create drag-to-Applications DMG installer
DMG_STAGE="$(mktemp -d)"
cp -R "$APP_DIR" "$DMG_STAGE/UsageWatch.app"
ln -s /Applications "$DMG_STAGE/Applications"
rm -f dist/UsageWatch-macOS.dmg
hdiutil create \
  -volname "Usage Watch" \
  -srcfolder "$DMG_STAGE" \
  -ov \
  -format UDZO \
  dist/UsageWatch-macOS.dmg
rm -rf "$DMG_STAGE"

ls -lh dist/UsageWatch-macOS.dmg dist/UsageWatch-macOS-app.zip
