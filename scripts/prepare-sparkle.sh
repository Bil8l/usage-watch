#!/usr/bin/env bash
set -euo pipefail
sdk="$(mktemp -d)"
curl --fail --silent --show-error --location --retry 3 --proto '=https' --proto-redir '=https' \
  https://github.com/sparkle-project/Sparkle/releases/download/2.11.0/Sparkle-2.11.0.tar.xz -o "$sdk/sdk.tar.xz"
(
  cd "$sdk"
  echo '34940e60a4f8a0b1c3bcbb8a6ecc15a0708b55d0b667e9a3bfc732df354bb89e  sdk.tar.xz' | shasum -a 256 -c -
  tar -xf sdk.tar.xz
  test -x Sparkle.framework/Sparkle
  test -s LICENSE
  lipo Sparkle.framework/Sparkle -verify_arch arm64 x86_64
)
if [[ -n "${GITHUB_ENV:-}" ]]; then
  echo "UW_SPARKLE_FRAMEWORKS=$sdk" >> "$GITHUB_ENV"
else
  printf 'export UW_SPARKLE_FRAMEWORKS=%q\n' "$sdk"
fi
