#!/usr/bin/env bash
set -euo pipefail
cd "${1:?Pass the assembled release directory}"
assets=(
  UsageWatch.exe
  UsageWatch-macOS.dmg UsageWatch-macOS-app.zip
  UsageWatch-linux-{amd64,arm64}.deb
  UsageWatch-linux-{x86_64,aarch64}{,.tar.gz,.pkg.tar.zst,.rpm,.AppImage}
)
for file in "${assets[@]}"; do
  [[ -s "$file" ]] || { echo "Missing release asset: $file" >&2; exit 1; }
done
sed -i 's/\r$//' UsageWatch.exe.sha256
sha256sum -c UsageWatch.exe.sha256
sha256sum "${assets[@]}" > SHA256SUMS
sha256sum -c SHA256SUMS
