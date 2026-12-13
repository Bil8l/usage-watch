# Usage Watch

See how much AI usage you have left and when your limits reset. Usage Watch is a portable Windows widget for Antigravity, ChatGPT / Codex, Claude, GitHub Copilot, and Cursor.

**[Download for Windows (x64)](https://github.com/Bil8l/usage-watch/releases/latest/download/UsageWatch.exe)** · [Release notes](https://github.com/Bil8l/usage-watch/releases/latest)

<p align="center">
  <img src="assets/usage-watch.png" width="400" alt="Usage Watch showing five-hour and weekly limits for sample Antigravity and Codex accounts">
</p>

## Get started

1. Open `UsageWatch.exe`. No installation is required.
2. Sign in to your AI tools on this computer, then press `Ctrl+R` to refresh.
3. Open **Settings → Accounts** to choose providers, rename accounts, and track renewal dates.

Press `Ctrl+P` to keep the widget on top. Double-click the title bar to fit the window to its contents.

## Privacy

Usage Watch reads local sessions and contacts enabled providers for usage data. It stores settings and cached account data in `%USERPROFILE%\.config\LiveUsageWatch`. Keep that folder private.

## Development

Use Node.js 22 or later on Windows.

```sh
npm ci
npm start
```

Run `npm test` to check the code or `npm run build:exe` to build `dist/UsageWatch.exe`.

[MIT License](LICENSE)
