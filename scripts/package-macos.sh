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

# The standalone icon renderer also loads the embedded framework.
: "${UW_SPARKLE_FRAMEWORKS:?Run scripts/prepare-sparkle.sh before building the Mac binaries}"
mkdir -p "$APP_DIR/Contents/Frameworks"
ditto "$UW_SPARKLE_FRAMEWORKS/Sparkle.framework" "$APP_DIR/Contents/Frameworks/Sparkle.framework"
cp "$UW_SPARKLE_FRAMEWORKS/LICENSE" "$APP_DIR/Contents/Resources/Sparkle-LICENSE.txt"
PUBLIC_KEY="$(tr -d '[:space:]' < assets/sparkle-public-key.txt)"
[[ "$PUBLIC_KEY" =~ ^[A-Za-z0-9+/]{43}=$ ]]
otool -L "$APP_DIR/Contents/MacOS/UsageWatch" | grep -F '@rpath/Sparkle.framework/' >/dev/null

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
  <key>SUFeedURL</key>
  <string>https://github.com/Bil8l/usage-watch/releases/latest/download/appcast.xml</string>
  <key>SUPublicEDKey</key>
  <string>${PUBLIC_KEY}</string>
  <key>SURequireSignedFeed</key><true/>
  <key>SURequireFeedBundleIdentifier</key><true/>
  <key>SUVerifyUpdateBeforeExtraction</key><true/>
  <key>SUEnableAutomaticChecks</key><true/>
  <key>SUAutomaticallyUpdate</key><true/>
  <key>SUScheduledCheckInterval</key><integer>21600</integer>
  <key>SUSendProfileInfo</key><false/>
  <key>LSUIElement</key>
  <true/>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSPrincipalClass</key>
  <string>NSApplication</string>
</dict>
</plist>
EOF

if [[ "${SIGN_MACOS:-false}" == true ]]; then
  : "${MACOS_CERTIFICATE_BASE64:?Missing Developer ID Application certificate}"
  : "${MACOS_CERTIFICATE_PASSWORD:?Missing certificate password}"
  : "${APPLE_ID:?}" "${APPLE_TEAM_ID:?}" "${APPLE_APP_PASSWORD:?}"
  work="$(mktemp -d)"
  keychain="$work/signing.keychain-db"
  trap 'security delete-keychain "$keychain" || true; rm -rf "$work"' EXIT
  password="$(openssl rand -hex 32)"
  security create-keychain -p "$password" "$keychain"
  security unlock-keychain -p "$password" "$keychain"
  printf '%s' "$MACOS_CERTIFICATE_BASE64" | base64 -D > "$work/cert.p12"
  security import "$work/cert.p12" -k "$keychain" -P "$MACOS_CERTIFICATE_PASSWORD" -T /usr/bin/codesign
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$password" "$keychain" >/dev/null
  identity="$(security find-identity -v -p codesigning "$keychain" | awk -v team="($APPLE_TEAM_ID)" '/Developer ID Application:/ && index($0,team) {print $2; exit}')"
  : "${identity:?No matching Developer ID Application identity}"
  sign() {
    codesign --force --keychain "$keychain" --timestamp --options runtime --sign "$identity" "$1"
    codesign --verify --strict "$1"
  }
  notarize() {
    xcrun notarytool submit "$1" --apple-id "$APPLE_ID" --team-id "$APPLE_TEAM_ID" --password "$APPLE_APP_PASSWORD" --wait
    xcrun stapler staple "$2"
    xcrun stapler validate "$2"
  }
  sign "$APP_DIR/Contents/Frameworks/Sparkle.framework"
  sign "$APP_DIR"
  ditto -c -k --keepParent "$APP_DIR" "$work/app.zip"
  notarize "$work/app.zip" "$APP_DIR"
  spctl --assess --type execute --verbose "$APP_DIR"
else
  codesign --force --sign - "$APP_DIR"
fi

# 1. Create app.zip for in-app auto-updater
rm -f dist/UsageWatch-macOS-app.zip
ditto -c -k --sequesterRsrc --keepParent "$APP_DIR" dist/UsageWatch-macOS-app.zip

# Test the actual updater payload using the same extraction command as the app.
check_dir="$(mktemp -d)"
/usr/bin/ditto -xk dist/UsageWatch-macOS-app.zip "$check_dir"
updated="$check_dir/UsageWatch.app"
codesign --verify --deep --strict "$updated"
[[ "$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$updated/Contents/Info.plist")" == "$VERSION" ]]
cmp "$BIN" "$updated/Contents/MacOS/UsageWatch"
if [[ "${SIGN_MACOS:-false}" == true ]]; then
  xcrun stapler validate "$updated"
  spctl --assess --type execute --verbose "$updated"
fi
rm -rf "$check_dir"

# 2. Create drag-to-Applications DMG installer
(
  stage="$(mktemp -d)"
  trap 'rm -rf "$stage"' EXIT
  python3 -m venv "$stage/env"
  "$stage/env/bin/python" -m pip install --quiet 'dmgbuild==1.6.7' 'Pillow==12.0.0'
  "$stage/env/bin/python" scripts/macos-dmg.py "$stage/art.png" 1
  "$stage/env/bin/python" scripts/macos-dmg.py "$stage/art@2x.png" 2
  tiffutil -cathidpicheck "$stage/art.png" "$stage/art@2x.png" -out "$stage/art.tiff"
  "$stage/env/bin/dmgbuild" -s scripts/macos-dmg.py -D art="$stage/art.tiff" \
    "Usage Watch $VERSION Installer" "$stage/installer.dmg"
  hdiutil verify "$stage/installer.dmg"
  mv -f "$stage/installer.dmg" dist/UsageWatch-macOS.dmg
)

if [[ "${SIGN_MACOS:-false}" == true ]]; then
  dmg=dist/UsageWatch-macOS.dmg
  sign "$dmg"
  notarize "$dmg" "$dmg"
  spctl --assess --type open --context context:primary-signature --verbose "$dmg"
fi

ls -lh dist/UsageWatch-macOS.dmg dist/UsageWatch-macOS-app.zip
