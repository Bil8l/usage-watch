# Usage Watch

See how much AI usage you have left and when your limits reset. Usage Watch is a lightweight (~1.3 MB), portable native desktop widget built in zero-dependency Rust for **Windows**, **macOS**, and **Linux** — tracking Antigravity, ChatGPT / Codex, Claude, GitHub Copilot, Cursor, and ACP CLI agents.

**[Download for Windows (x64)](https://github.com/Bil8l/usage-watch/releases/latest/download/UsageWatch.exe)** · **[Download for macOS (Apple Silicon & Intel)](https://github.com/Bil8l/usage-watch/releases/latest/download/UsageWatch-macOS.dmg)** · **[Linux packages](#linux)** · [All downloads & release notes](https://github.com/Bil8l/usage-watch/releases/latest)

<p align="center">
  <img src="assets/usage-watch.png" width="400" alt="Usage Watch showing five-hour and weekly limits for sample Antigravity and Codex accounts">
</p>

## Get started

### Windows (10 / 11)
1. Download and open `UsageWatch.exe`. No installation required (uses the built-in Microsoft Edge WebView2 runtime).
2. Sign in to your AI tools on this computer, then press `Ctrl+R` to refresh.

### macOS (11+ · Apple Silicon & Intel Universal)
1. Open `UsageWatch-macOS.dmg` and drag **Usage Watch** to **Applications**.
2. First launch: if macOS Gatekeeper warns about an unsigned developer app, right-click **Usage Watch** → **Open** (or run `xattr -dr com.apple.quarantine /Applications/UsageWatch.app`).
3. Click the menu bar icon anytime to toggle the widget, or right-click for options. Use `⌘R` to refresh and `⌘P` to pin on top.

### Linux

Download the package for your distribution from [Releases](https://github.com/Bil8l/usage-watch/releases/latest). Run the matching command in your downloads folder, then open **Usage Watch** from the applications menu.

| Distribution | Install on Intel or AMD 64-bit |
| --- | --- |
| **CachyOS**, Arch Linux, EndeavourOS, Manjaro | `sudo pacman -U ./UsageWatch-linux-x86_64.pkg.tar.zst` |
| Fedora | `sudo dnf install ./UsageWatch-linux-x86_64.rpm` |
| openSUSE Tumbleweed | `sudo zypper install ./UsageWatch-linux-x86_64.rpm` |
| Debian, Ubuntu, Linux Mint, Pop!_OS | `sudo apt install ./UsageWatch-linux-amd64.deb` |

Run `uname -m` to check your CPU. For ARM64, replace `x86_64` with `aarch64` or `amd64` with `arm64` for Debian packages. To upgrade a system installation, repeat the install command with the newer package.

**AppImage** (any distro, no administrator access)

```sh
chmod +x UsageWatch-linux-x86_64.AppImage
./UsageWatch-linux-x86_64.AppImage
```

**Portable install without administrator access** (X11 or Wayland)

```sh
tar -xzf UsageWatch-linux-x86_64.tar.gz
./UsageWatch-linux-x86_64/install.sh
```

The AppImage and portable builds use system libraries. They require compatible glibc, GTK 3, WebKitGTK 4.1, libcurl and SQLite. Install `secret-tool` and a Secret Service keyring for credential storage. An AppIndicator library enables the tray icon. If launch fails, run `UsageWatch` in a terminal (or `~/.local/bin/UsageWatch` for portable installs) to see missing library errors.

Open **Settings → Accounts** to choose providers, rename accounts, and track renewal dates. Press `Ctrl+P` / `⌘P` to keep the widget on top, double-click any account or provider name on the main screen to rename it, or double-click the title bar to fit the window to its contents.

## Privacy

Usage Watch reads local sessions and contacts enabled providers for usage data. Keep its settings and cache folder private. See [Privacy and connections](PRIVACY.md), [Report a security concern](SECURITY.md) and [Uninstall and remove data](UNINSTALL.md).

## Development

Requires Rust (stable). Zero external Cargo crate dependencies.

```sh
cargo test
cargo run --release
```

### Cross-platform checks

Run `python scripts/test-ui.py` on Windows or `python3 scripts/test-ui.py` on macOS and Linux. The test builds a temporary copy of the native window with sample data. It checks the app and provider icons, settings tabs, keyboard shortcut, quota refresh, and window resizing without reading account sessions.

The [CI workflow](.github/workflows/ci.yml) runs on Windows x64, Apple Silicon, Intel Mac, Linux x86_64, and Linux ARM64. Mac screenshots are saved with the workflow artifacts. Extend the shared checks in `scripts/ui-smoke.js` when adding UI features.

The [release workflow](.github/workflows/release.yml) calls the same build and test jobs for a version tag. Publication requires all five jobs to succeed, a tag matching Cargo.toml, and the complete set of installers and portable downloads. Every release includes a SHA256SUMS file.

### Packaging

- **Windows**:
  ```sh
  cargo build --release
  powershell -ExecutionPolicy Bypass -File scripts/stage.ps1
  ```
- **macOS (Universal)**:
  ```sh
  rustup target add aarch64-apple-darwin x86_64-apple-darwin
  cargo build --release --target aarch64-apple-darwin
  cargo build --release --target x86_64-apple-darwin
  bash scripts/package-macos.sh
  ```
- **Linux** (install `libgtk-3-dev libwebkit2gtk-4.1-dev pkg-config zlib1g-dev` on Debian/Ubuntu, or `gtk3-devel webkit2gtk4.1-devel` on Fedora):
  ```sh
  cargo build --release
  bash scripts/package-linux.sh
  ```

  Packaging creates the standalone executable and portable archive. Install `dpkg`, `rpm`, `libarchive-tools`, and `appimagetool` (plus `squashfs-tools`) on Debian to produce all three native packages and the AppImage. Install `pacman-package-manager` and run `bash scripts/verify-linux.sh` to check the outputs. CI builds on Debian 12 for both CPU architectures.

## Support Usage Watch

Usage Watch is free. If it helps you, you can leave Bil8l a one-time tip.

[![Support Bil8l on Ko-fi](https://ko-fi.com/img/githubbutton_sm.svg)](https://ko-fi.com/X8X41GBE8P)

[MIT License](LICENSE)
