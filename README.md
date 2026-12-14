# Usage Watch

See how much AI usage you have left and when your limits reset. Usage Watch is a lightweight (~1.2 MB), portable native Windows widget built in Rust + Win32 + WebView2 for Antigravity, ChatGPT / Codex, Claude, GitHub Copilot, and Cursor.

**[Download for Windows (x64)](https://github.com/Bil8l/usage-watch/releases/latest/download/UsageWatch.exe)** · [Release notes](https://github.com/Bil8l/usage-watch/releases/latest)

<p align="center">
  <img src="assets/usage-watch.png" width="400" alt="Usage Watch showing five-hour and weekly limits for sample Antigravity and Codex accounts">
</p>

## Get started

1. Open `UsageWatch.exe`. No installation is required (uses the built-in Microsoft Edge WebView2 runtime on Windows 10/11).
2. Sign in to your AI tools on this computer, then press `Ctrl+R` to refresh.
3. Open **Settings → Accounts** to choose providers, rename accounts, and track renewal dates.

Press `Ctrl+P` to keep the widget on top. Double-click any account or provider name on the main screen to rename it, or double-click the title bar to fit the window to its contents.

## Privacy

Usage Watch reads local sessions and contacts enabled providers for usage data. It stores settings and encrypted account data in `%USERPROFILE%\.config\LiveUsageWatch`. Keep that folder private.

## Development

Requires Rust (stable) on Windows. Zero external crate dependencies.

```sh
cargo test
cargo run --release
```

Build and stage the portable executable:

```sh
cargo build --release
powershell -ExecutionPolicy Bypass -File scripts/stage.ps1
```

[MIT License](LICENSE)
