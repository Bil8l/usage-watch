#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

VERSION="$(awk -F'"' '/^\[package\]/{p=1;next} /^\[/{p=0} p && /^version[[:space:]]*=/{print $2; exit}' Cargo.toml)"
if [[ -z "$VERSION" ]]; then
  echo "Could not read [package] version from Cargo.toml" >&2
  exit 1
fi

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
ARCH="$(uname -m)"
if [[ ${1:-} == --from-bundle ]]; then
  ARCH="${2:?Specify x86_64 or aarch64}"
fi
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
    echo "Unsupported architecture: $ARCH" >&2
    exit 1
    ;;
esac

mkdir -p dist
PORTABLE="dist/UsageWatch-linux-${RUST_ARCH}"
BUNDLE_DIR="$WORK/UsageWatch-linux-${RUST_ARCH}"

if [[ ${1:-} == --from-bundle ]]; then
  # Repackage an existing release without executing a foreign-architecture binary.
  tar -C "$WORK" -xzf "$PORTABLE.tar.gz"
  cmp "$PORTABLE" "$BUNDLE_DIR/UsageWatch"
else
  install -m755 "${1:-target/release/UsageWatch}" "$PORTABLE"
  mkdir -p "$BUNDLE_DIR"
  cp "$PORTABLE" "$BUNDLE_DIR/UsageWatch"
  "$PORTABLE" --render-icon 256 "$BUNDLE_DIR/usage-watch.png"

  cat > "$BUNDLE_DIR/usage-watch.desktop" <<'EOF'
[Desktop Entry]
Type=Application
Name=Usage Watch
Comment=Track AI usage limits and reset times across accounts
Exec=UsageWatch
Icon=usage-watch
Terminal=false
Categories=Utility;Development;
StartupWMClass=usage-watch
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
  tar -C "$WORK" -czf "$PORTABLE.tar.gz" "UsageWatch-linux-${RUST_ARCH}"
fi

# All native packages install the same files.
PAYLOAD="$WORK/payload"
install -Dm755 "$BUNDLE_DIR/UsageWatch" "$PAYLOAD/usr/bin/UsageWatch"
install -Dm644 "$BUNDLE_DIR/usage-watch.png" "$PAYLOAD/usr/share/icons/hicolor/256x256/apps/usage-watch.png"
install -Dm644 "$BUNDLE_DIR/usage-watch.desktop" "$PAYLOAD/usr/share/applications/usage-watch.desktop"
install -Dm644 LICENSE "$PAYLOAD/usr/share/licenses/usage-watch/LICENSE"
ELF="$(readelf -dV "$PAYLOAD/usr/bin/UsageWatch")"
GLIBC="$(grep -oE 'GLIBC_[0-9.]+' <<< "$ELF" | sort -Vu | tail -1)"
GLIBC="${GLIBC#GLIBC_}"
[[ -n "$GLIBC" && "$ELF" == *libwebkit2gtk-4.1.so.0* ]] || {
  echo "Release packages require glibc and WebKitGTK 4.1" >&2
  exit 1
}

if command -v dpkg-deb >/dev/null; then
  DEB_ROOT="$WORK/deb"
  mkdir -p "$DEB_ROOT/DEBIAN"
  cp -a "$PAYLOAD/usr" "$DEB_ROOT/"
  INSTALLED_KB="$(du -sk "$DEB_ROOT/usr" | awk '{print $1}')"
  cat > "$DEB_ROOT/DEBIAN/control" <<EOF
Package: usage-watch
Version: ${VERSION}
Section: utils
Priority: optional
Architecture: ${DEB_ARCH}
Installed-Size: ${INSTALLED_KB}
Depends: libc6 (>= ${GLIBC}), libgtk-3-0, libwebkit2gtk-4.1-0, libcurl4, libsqlite3-0
Recommends: libayatana-appindicator3-1 | libappindicator3-1, libnotify-bin, libsecret-tools
Maintainer: Bil8l <https://github.com/Bil8l/usage-watch>
Homepage: https://github.com/Bil8l/usage-watch
Description: Lightweight native desktop widget for tracking AI usage limits
 See how much AI usage you have left and when your limits reset across
 Antigravity, ChatGPT / Codex, Claude, GitHub Copilot, Cursor, and ACP agents.
EOF

  dpkg-deb --build --root-owner-group "$DEB_ROOT" "dist/UsageWatch-linux-${DEB_ARCH}.deb"
fi

if command -v rpmbuild >/dev/null; then
  # RPM discovers linked libraries automatically. Include dlopen dependencies too.
  cat > "$WORK/usage-watch.spec" <<EOF
%global __os_install_post %{nil}
Name: usage-watch
Version: $VERSION
Release: 1
Summary: Track AI usage limits and reset times
License: MIT
URL: https://github.com/Bil8l/usage-watch
Requires: libcurl.so.4()(64bit), libsqlite3.so.0()(64bit)
Recommends: /usr/bin/secret-tool, /usr/bin/notify-send

%description
Native desktop widget for tracking usage across AI accounts.

%install
mkdir -p "%{buildroot}"
cp -a "$PAYLOAD/usr" "%{buildroot}/"

%files
%defattr(-,root,root,-)
/usr/bin/UsageWatch
/usr/share/applications/usage-watch.desktop
/usr/share/icons/hicolor/256x256/apps/usage-watch.png
/usr/share/licenses/usage-watch
EOF
  rpmbuild -bb --quiet --target "$RUST_ARCH" --define "_topdir $WORK/rpm" "$WORK/usage-watch.spec"
  cp "$WORK/rpm/RPMS/$RUST_ARCH/"*.rpm "$PORTABLE.rpm"
fi

if command -v bsdtar >/dev/null; then
  cat > "$PAYLOAD/.PKGINFO" <<EOF
pkgname = usage-watch
pkgbase = usage-watch
pkgver = $VERSION-1
pkgdesc = Track AI usage limits and reset times
url = https://github.com/Bil8l/usage-watch
builddate = $(date +%s)
packager = Bil8l
size = $(du -sb "$PAYLOAD/usr" | cut -f1)
arch = $RUST_ARCH
license = MIT
depend = glibc>=$GLIBC
depend = gtk3
depend = webkit2gtk-4.1
depend = curl
depend = sqlite
depend = libsecret
optdepend = libnotify: desktop notifications
optdepend = libayatana-appindicator: tray icon
EOF
  (
    cd "$PAYLOAD"
    bsdtar --uid 0 --gid 0 --format=mtree --options='!all,use-set,type,uid,gid,mode,time,size,md5,sha256' \
      -cf - .PKGINFO usr | gzip -n > .MTREE
    bsdtar --uid 0 --gid 0 --uname root --gname root --zstd -cf ../arch.pkg.tar.zst .PKGINFO .MTREE usr
  )
  cp "$WORK/arch.pkg.tar.zst" "$PORTABLE.pkg.tar.zst"
fi

if command -v appimagetool >/dev/null; then
  APPDIR="$WORK/UsageWatch.AppDir"
  mkdir -p "$APPDIR"
  cp -a "$PAYLOAD/usr" "$APPDIR/"
  install -m644 "$BUNDLE_DIR/usage-watch.desktop" "$APPDIR/usage-watch.desktop"
  install -m644 "$BUNDLE_DIR/usage-watch.png" "$APPDIR/usage-watch.png"
  install -m644 "$BUNDLE_DIR/usage-watch.png" "$APPDIR/.DirIcon"
  cat > "$APPDIR/AppRun" <<'EOF'
#!/usr/bin/env sh
set -eu
exec "$(dirname "$(readlink -f "$0")")/usr/bin/UsageWatch" "$@"
EOF
  chmod 755 "$APPDIR/AppRun"
  ARCH="$RUST_ARCH" APPIMAGE_EXTRACT_AND_RUN=1 appimagetool --no-appstream "$APPDIR" "$PORTABLE.AppImage"
  chmod 755 "$PORTABLE.AppImage"
fi

ls -lh dist/UsageWatch-linux-*
