<h1 align="center">Usage Watch</h1>

<p align="center">Track AI usage limits and reset times in one desktop widget.</p>

<p align="center">
  <a href="https://usagewatch.de">
    <img src="assets/usage-watch.webp" width="412" alt="Usage Watch refreshing quotas and reset times for Antigravity, two ChatGPT / Codex accounts, Claude, GitHub Copilot, and Cursor.">
  </a>
</p>

<p align="center">
  <a href="https://github.com/Bil8l/usage-watch/releases/latest"><strong>Download</strong></a> ·
  <a href="https://usagewatch.de">Website</a> ·
  <a href="https://github.com/Bil8l/usage-watch/issues/new/choose">Report a bug</a>
</p>

Usage Watch is free and works with Antigravity, ChatGPT / Codex, Claude, GitHub Copilot, and Cursor. It uses your existing sign-ins and keeps each account’s readings separate.

## Install

| Platform | Download | Get started |
| --- | --- | --- |
| Windows x64 | [UsageWatch.exe](https://github.com/Bil8l/usage-watch/releases/latest/download/UsageWatch.exe) | Open the portable executable. Requires Microsoft Edge WebView2. |
| macOS 11+ · Intel and Apple Silicon | [Universal disk image](https://github.com/Bil8l/usage-watch/releases/latest/download/UsageWatch-macOS.dmg) | Drag UsageWatch into Applications and open it there. |
| Linux · x86_64 and ARM64 | [Packages and portable builds](https://github.com/Bil8l/usage-watch/releases/latest) | Choose a DEB, RPM, Arch package, AppImage, or portable archive for your system. |

**Updating on Mac?** Quit Usage Watch from the menu bar, replace the copy in Applications, and reopen it. If Apple cannot verify the developer, open **System Settings → Privacy & Security** and look under **Security**. Review [Apple’s guidance](https://support.apple.com/en-us/102445) before approving a download.

<details>
<summary>Linux installation commands</summary>

Run the command for your distribution from the download directory. For ARM64, substitute `arm64` for `amd64` or `aarch64` for `x86_64`.

| Distribution | Command |
| --- | --- |
| Debian, Ubuntu, Mint | `sudo apt install ./UsageWatch-linux-amd64.deb` |
| Fedora | `sudo dnf install ./UsageWatch-linux-x86_64.rpm` |
| openSUSE | `sudo zypper install ./UsageWatch-linux-x86_64.rpm` |
| Arch, Manjaro, CachyOS | `sudo pacman -U ./UsageWatch-linux-x86_64.pkg.tar.zst` |

For AppImage, run `chmod +x UsageWatch-linux-x86_64.AppImage` and open the file. Portable builds require GTK 3, WebKitGTK 4.1, libcurl, SQLite, and compatible glibc. Credential storage requires `secret-tool` and a Secret Service keyring.

</details>

## Use the widget

1. Sign in to your AI tools on this computer, then open Usage Watch.
2. In **Settings → Accounts**, select a provider to show or hide it. Select its dot to change the color. Use **Rescan** to find a missing account.
3. In **Preferences**, choose used or remaining quota, set a refresh interval, and turn on low-quota alerts.
4. Open **Reset checker** with the clock button to see extra provider-wide resets for Codex, Claude and Antigravity. Usage Watch checks [The Reset Index](https://theresetcompany.ai) in the background, including in the tray. Announced, landed, and claimable resets trigger a desktop notification and live countdown, while estimates stay silent. When an announced reset lands early on your accounts, Usage Watch stops the countdown and marks it landed.

### [New in v1.6.6](https://github.com/Bil8l/usage-watch/releases/tag/v1.6.6)


- See whether your five-hour or weekly limit ran out. The ring shows the fraction of that window left. Hover to reveal the underlying usage.
- Antigravity preserves recent readings when Google omits quota details. Whole percentages and remaining time are easier to compare.
- Reset celebrations now wait for a fresh reading showing restored usage after exhaustion. Routine renewals stay quiet.
- The activity indicator keeps its latest state during quota refreshes.

Press **Ctrl+R** to refresh or **Ctrl+P** to pin the widget. On Mac, use **⌘R** and **⌘P**. Find updates and release history in **Settings → About**. On v1.5.7, updates are under **Preferences**.

## Privacy

Usage Watch reads local sessions and contacts providers for usage data. Builds with analytics configured enable it by default on new installations. Turn off **Help improve Usage Watch** in **Settings → About**.

[Privacy and connections](PRIVACY.md) · [Security reports](SECURITY.md) · [Uninstall and remove data](UNINSTALL.md)

## Build from source

Use stable Rust and the [platform dependencies listed in CI](.github/workflows/ci.yml).

```sh
cargo test --locked
cargo run --locked
```

## Support Usage Watch

[![Support Usage Watch on Ko-fi](https://ko-fi.com/img/githubbutton_sm.svg)](https://ko-fi.com/X8X41GBE8P)

[MIT license](LICENSE)
