<div align="center">

# Usage Watch

**A minimal, space-aware desktop HUD for live AI quota monitoring and ACP agent discovery.**

Tuck it into the corner of any monitor or stretch it into a slim top bar. No telemetry, no fake 100% fallbacks, no clutter.

[![Latest Release](https://img.shields.io/github/v/release/Bil8l/usage-watch?style=flat-square&color=22C55E)](https://github.com/Bil8l/usage-watch/releases/latest)
[![Download Windows EXE](https://img.shields.io/badge/Download-UsageWatch.exe-3B82F6?style=flat-square&logo=windows&logoColor=white)](https://github.com/Bil8l/usage-watch/releases/latest/download/UsageWatch.exe)
[![License: MIT](https://img.shields.io/badge/License-MIT-64748B?style=flat-square)](LICENSE)
[![Zero Telemetry](https://img.shields.io/badge/Telemetry-None-15803D?style=flat-square)](#privacy--local-storage)

<br />

<img src="assets/preview-hero.png" alt="Usage Watch Desktop HUD: Claim Reset overlay, Dark Corner HUD, and Light Theme" width="100%" />

<sub>Illustrative preview data shown. Actual metrics are read live from your local AI sessions.</sub>

</div>

---

## Why Usage Watch?

Most quota widgets either eat half your monitor, poll endpoints so aggressively they trigger rate limits, or quietly fabricate `100%` when an auth token expires. **Usage Watch** is built around four rules:

1. **Honest numbers only** — Reads real local RPCs, CLI control channels, and official quota endpoints. Never fabricates `100%` or invents non-existent windows when a provider is offline or rate-limited.
2. **Space-aware at every window size** — Automatically reflows horizontally (`1` to `4` columns), switches cleanly between Standard and Compact density with pixel-aligned bars, auto-fits height without ever shrinking text, and scrolls gracefully when a window is too short.
3. **Zero-config detection + ACP Registry** — Detects installed AI tools automatically, syncs with the official Agent Client Protocol (ACP) Registry, auto-fetches sanitized monochrome SVG logos, and supports live ACP JSON-RPC `stdio` capability probing.
4. **100% local & private** — Zero analytics, zero update phone-home, zero promotional banners, zero third-party branding. Credentials never leave your machine except to authenticate with their own official provider API.

---

## Space-Aware Layouts

Drag any edge or corner to fit your workflow — a slim vertical widget tucked beside your editor, a compact `2×2` corner grid on a second display, or a wide horizontal strip along the top or bottom edge:

<p align="center">
  <img src="assets/preview-layouts.png" alt="Usage Watch adapting between a wide horizontal monitor bar and a 2x2 corner grid" width="100%" />
</p>

- **Horizontal reflow**: Automatically adapts column count from `1` column up to `4` columns side-by-side.
- **Aligned compact meters**: Uniform 4-column grid (`label | progress bar | countdown | percentage`) so every bar starts and ends on the exact same vertical lines across every provider.
- **Readable auto-fit**: Auto-fit adjusts the window height to its content (with a deadband so it never jitters) but never scales text below 100% — when the window is too short, the list scrolls behind a "N more below" overflow bar instead of shrinking. Remembers multi-monitor position/size, snaps to any corner (`TL`, `TR`, `BL`, `BR`), and clamps strictly inside the active display's `workArea` so it never hides behind the taskbar or gets lost if a monitor disconnects.

---

## Supported Providers & Live Data Sources

| Provider | How It Connects | Tracked Quotas & Capabilities |
| :--- | :--- | :--- |
| **Google Antigravity IDE** | Live PID-verified local daemon hub RPC (`RetrieveUserQuotaSummary`) with headless fallback | 5-hour & weekly windows across model groups (`0.1%` precision), weekly-gating detection, AI credits |
| **Claude Code / Pro / Max** | Native `claude` CLI `stream-json` `get_usage` control channel (OAuth HTTP fallback) | 5-hour & 7-day rolling limits, model-scoped weekly windows, usage breakdown, `cedar_ember` reset credits |
| **ChatGPT / OpenAI Codex** | Local Codex/ChatGPT session (`~/.codex/auth.json` → `/backend-api/wham/usage`) | Real plan tier (`Free` / `Go` / `Plus` / `Pro` / `Team`), dynamic window labels (`3h` / `5h` / `Weekly` / `Monthly`), **banked reset ticket badge & direct Claim Reset** |
| **GitHub Copilot** | Local Copilot config or `gh auth token` → `/copilot_internal/user` | Real `quota_snapshots` (`chat`, `completions`, `premium_interactions`) with exact `remaining / entitlement` counts and reset date |
| **Cursor IDE** | Local `state.vscdb` via Node's built-in `node:sqlite` → `/api/usage` | Fast requests remaining and real `startOfMonth` billing cycle reset |
| **Capy** | Official Capy API (`/api/v1/usage/balance` + `/api/v1/usage`) with an org API key; auto-detects the Capy desktop install (`%LOCALAPPDATA%\Programs\Capy\Capy.exe` on Windows) | Spendable credit balance (`unlimited` plans flagged), billed LLM / image / machine totals for the subscription period, and input / output token counts with period reset countdown |
| **ACP Registry Harnesses** | Official [ACP Registry](https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json) + local `PATH`/home scan + JSON-RPC `stdio` probe | Detects newly installed CLIs/harnesses (e.g., OpenCode, Kiro CLI, Gemini CLI, Goose, Cline), auto-fetches logos, probes ACP capabilities |

**Capy setup**: mint an org API key in Capy's **Settings → API**, then set it as `providers.capy.token` in `~/.config/LiveUsageWatch/config.json` or as the `CAPY_API_KEY` environment variable. The Capy desktop app is detected automatically for install status; its local device credentials are never read, and the card stays hidden until a real key is configured.

### Perfect Rate & Workload Pacing
Every timed usage bar includes subtle **equal-part divisions** and a live **Perfect Rate pace marker** so you can read your workload at a glance without doing mental math:
- **Equal window divisions**: Weekly bars divide cleanly into **7 parts** (1 day per segment), 5-hour windows into **5 parts** (1 hour per segment), 3-hour windows into **3 parts**, and Monthly limits into **4 parts**.
- **Perfect consumption rate marker**: A subtle monochrome vertical line glides across each bar to mark where your usage should be if consumed evenly across the window, paired with whisper-light division ticks so the bar colors stay clean.
- **Burn-rate & depletion estimates**: Timed bars calculate pace multiplier, projected remaining quota at reset, and early-exhaustion ETA; bars without a time limit or with custom limits track live local consumption samples to estimate when the quota will run out.
- Toggle **Perfect rate** (`On` / `Off`) anytime in Settings.

### Reset Ticket & Direct Claim
When an account has banked rate-limit reset credits available (such as ChatGPT / Codex `rate_limit_reset_credits` or Claude `cedar_ember`), a minimal **ticket icon** appears in the provider header. Clicking it opens a zero-jitter overlay showing the grant title, available count, and expiry date, with an idempotent **Claim Reset** action (reusing the same idempotency key across transient retries) and a one-click fallback link to the provider's usage page.

### Per-Provider Tints & Themes
Each provider card supports an individual subtle surface, border, and title tint (customizable via preset swatches, custom color picker, or `None`), verified for contrast in both **Dark** and **Light** modes. Every setting saves automatically the moment you change it.

---

## Quick Start

### Windows Portable `.exe` (No Install Required)

1. Download **[`UsageWatch.exe`](https://github.com/Bil8l/usage-watch/releases/latest/download/UsageWatch.exe)** from the [Latest Release](https://github.com/Bil8l/usage-watch/releases/latest).
2. Double-click to launch. Right-click the System Tray icon to hide/show, toggle Pin on Top, snap to a corner, or run ACP Discovery.

### Run from Source

Requires **Node.js 22+** (uses built-in `node:sqlite` and `node:test`).

```bash
git clone https://github.com/Bil8l/usage-watch.git
cd usage-watch
npm install
npm start
```

On Windows, you can also double-click `Launch-UsageWatch.vbs` to start silently without a terminal window.

### Build Standalone Windows `.exe`

```bash
npm run build:exe
```

Outputs:
- `dist/UsageWatch.exe` — portable single-file executable
- `dist/win-unpacked/Usage Watch.exe` — unpacked instant-start executable

---

## CLI Diagnostics & Tests

Inspect live provider readings directly from your terminal without opening the UI:

```bash
npm run probe            # Print live readings from all detected providers
npm run probe -- --force # Bypass short local caches
npm run probe -- --json  # Output normalized JSON snapshot
npm test                 # Run unit test suite (node:test)
```

---

## Keyboard Shortcuts

| Shortcut | Action |
| :--- | :--- |
| `Ctrl+P` | Toggle **Pin on Top** |
| `Ctrl+R` | Force **Refresh** all providers |
| `Ctrl+,` | Open / close **Settings** |
| `Double-click top bar` | Fit window height to content |
| `Esc` | Close Settings or Claim Reset overlay |

---

## Project Structure

```text
src/
├── core/
│   ├── engine.js              # Parallel quota orchestration & transient blip grace cache
│   ├── config.js              # Local config store & hex tint sanitization
│   ├── acp_registry.js        # ACP Registry client, strict schema validation & local CLI scan
│   ├── acp_probe.js           # ACP JSON-RPC 2.0 stdio `initialize` capability prober
│   ├── icon_cache.js          # HTTPS-only SVG logo fetcher, sanitizer & local cache
│   ├── reset_coordinator.js   # Per-account serialized idempotent reset credit coordinator
│   ├── cli.js                 # Terminal diagnostic probe (`npm run probe`)
│   └── providers/
│       ├── antigravity.js
│       ├── claude.js
│       ├── codex.js
│       ├── copilot.js
│       └── cursor.js
├── main/
│   ├── index.js               # Electron window, multi-monitor clamping, tray & IPC
│   ├── preload.js             # Strict contextBridge API (sandboxed, no nodeIntegration)
│   └── tray-icon.js           # Pure-JS dynamic status-tinted tray PNG generator
└── renderer/
    ├── index.html
    ├── styles.css
    └── app.js
```

---

## Privacy & Local Storage

- **No telemetry or tracking**: The app never sends analytics, device IDs, or update pings to any third-party server.
- **Local storage only**: Preferences, sanitized SVG icon caches, and short response caches live exclusively in `~/.config/LiveUsageWatch/`.
- **Strict Electron isolation**: Runs with `contextIsolation: true`, `nodeIntegration: false`, `sandbox: true`, and strict Content Security Policy (`default-src 'self'`).

---

## License

[MIT](LICENSE)
