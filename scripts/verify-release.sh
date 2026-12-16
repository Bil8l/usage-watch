#!/usr/bin/env bash
set -euo pipefail
cd "${1:?Pass the assembled release directory}"
assets=(
  UsageWatch.exe
  UsageWatch-macOS.dmg UsageWatch-Sparkle.zip appcast.xml
  UsageWatch-linux-{amd64,arm64}.deb
  UsageWatch-linux-{x86_64,aarch64}{,.tar.gz,.pkg.tar.zst,.rpm,.AppImage}
)
if [[ "${SIGN_MACOS:-false}" == true ]]; then
  assets+=(UsageWatch-macOS-app.zip)
elif [[ -e UsageWatch-macOS-app.zip ]]; then
  echo "Unexpected unsigned macOS updater archive in release directory: UsageWatch-macOS-app.zip" >&2
  exit 1
fi
# v1.5.7 selects the first macOS ZIP, standalone binary or DMG it sees.
shopt -s nullglob nocaseglob
for candidate in *macos*.zip *.dmg UsageWatch-macOS-{universal,arm64,x86_64}; do
  [[ -e "$candidate" ]] || continue
  [[ "$candidate" == UsageWatch-macOS.dmg ]] && continue
  [[ "$candidate" == UsageWatch-macOS-app.zip && "${SIGN_MACOS:-false}" == true ]] && continue
  echo "Ambiguous legacy Mac updater asset: $candidate" >&2
  exit 1
done
for file in "${assets[@]}"; do
  [[ -s "$file" ]] || { echo "Missing release asset: $file" >&2; exit 1; }
done
sed -i 's/\r$//' UsageWatch.exe.sha256
sha256sum -c UsageWatch.exe.sha256
sha256sum "${assets[@]}" > SHA256SUMS
sha256sum -c SHA256SUMS
