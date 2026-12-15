#!/usr/bin/env bash
set -euo pipefail
cd "${1:?Pass the assembled release directory}"
assets=(
  UsageWatch.exe
  UsageWatch-macOS.dmg
  UsageWatch-linux-{amd64,arm64}.deb
  UsageWatch-linux-{x86_64,aarch64}{,.tar.gz,.pkg.tar.zst,.rpm,.AppImage}
)
if [[ "${SIGN_MACOS:-false}" == true ]]; then
  assets+=(UsageWatch-macOS-app.zip)
fi
for file in "${assets[@]}"; do
  [[ -s "$file" ]] || { echo "Missing release asset: $file" >&2; exit 1; }
done
sha256sum -c UsageWatch.exe.sha256
sha256sum "${assets[@]}" > SHA256SUMS
sha256sum -c SHA256SUMS
