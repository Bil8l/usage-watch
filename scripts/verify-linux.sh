#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
arch="${1:-$(uname -m)}"
case "$arch" in
  x86_64) deb_arch=amd64 ;;
  aarch64) deb_arch=arm64 ;;
  *) exit 1 ;;
esac
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
bin="dist/UsageWatch-linux-$arch"
deb="dist/UsageWatch-linux-$deb_arch.deb"

[[ "$(dpkg-deb -f "$deb" Architecture)" == "$deb_arch" ]]
dpkg-deb -x "$deb" "$work/deb"
[[ "$(rpm -qp --qf '%{ARCH}' "$bin.rpm")" == "$arch" ]]
rpm -qpR "$bin.rpm" | grep -F 'libwebkit2gtk-4.1.so.0'
mkdir "$work/rpm" "$work/arch" "$work/db"
rpm2cpio "$bin.rpm" | bsdtar -xf - -C "$work/rpm"
pacman --dbpath "$work/db" -Qip "$bin.pkg.tar.zst"
bsdtar -xf "$bin.pkg.tar.zst" -C "$work/arch"
grep -Fx "arch = $arch" "$work/arch/.PKGINFO"
tar -xzf "$bin.tar.gz" -C "$work"
cmp "$bin" "$work/UsageWatch-linux-$arch/UsageWatch"
appimage="$PWD/$bin.AppImage"
test -s "$appimage"
test -x "$appimage"
[[ "$(od -An -tx1 -N4 "$appimage" | tr -d ' \n')" == "7f454c46" ]]
readelf -h "$appimage" >/dev/null
mkdir "$work/appimage"
(cd "$work/appimage" && APPIMAGE_EXTRACT_AND_RUN=1 "$appimage" --appimage-extract >/dev/null)
appdir="$work/appimage/squashfs-root"
test -x "$appdir/AppRun"
test -s "$appdir/usage-watch.desktop"
test -s "$appdir/usage-watch.png"
test -s "$appdir/.DirIcon"
for pkg in deb rpm arch appimage/squashfs-root; do
  usr="$work/$pkg/usr"
  cmp "$bin" "$usr/bin/UsageWatch"
  test -x "$usr/bin/UsageWatch"
  test -s "$usr/share/applications/usage-watch.desktop"
  test -s "$usr/share/icons/hicolor/256x256/apps/usage-watch.png"
  cmp LICENSE "$usr/share/licenses/usage-watch/LICENSE"
done
