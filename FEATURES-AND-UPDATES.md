# Usage Watch — Features & Updates Overview

> Comprehensive record of shipped features, UX/UI upgrades, bug fixes, and planned ideas across Usage Watch (currently **v1.6.9**, native Rust + Win32/WebView2, Cocoa/WKWebView, GTK3/WebKit2GTK).

---

## Current Release — v1.6.9 (2026-12-31)

The new update dialog shows Gold Pip moving between sample accounts, starting independent five-hour countdowns, celebrating a reset and switching to Mini View. Selecting a scene or account controls the preview without changing live accounts.

## v1.6.8 (2026-12-29)

### 1. Live Extra Resets Overhaul ([The Reset Index](https://theresetcompany.ai))
- **Live 1-Second Countdowns & Visuals**: Replaced bare link rows with circular SVG countdown rings (reusing Usage Watch's `.reset-ring` design wrapped around each provider mark), smooth `green → yellow → orange` stage colors, and a real-time linear progress bar updated in-place every second with zero DOM rebuilds or hover flicker.
- **Topbar Countdown Pill (`#btn-resets`)**: Displays a compact live ticking countdown (`18:45` / `1h 00m`) right beside the clock icon even when the Extra Resets drawer is closed — styled cleanly for both Full View and Mini View without overlapping adjacent buttons, with a live-updating hover tooltip.
- **Rich Context & Source Links**: Active rows show status badges (`Announced`, `Claim`, `Live`, `Landed`, `Overdue`), exact local clock time (`Today 1:00 AM · Extra refill`), reset type (`Automatic refill` vs `Banked credit`), and an explicit compact `Post ↗` / `Notice ↗` button with host tooltip.
- **Local Early-Reset Detection & Celebrations**: When a provider rolls out an announced reset ahead of its promised deadline (before The Reset Index updates), Usage Watch detects the refill from your live account readings (weekly jump ≥ 20%, ≥ 2 simultaneous 5h refills, or all weekly accounts ≥ 90% with at least one at `100% Ready`), immediately stops the stale countdown, transitions the topbar chip to `Reset!` with a glow, plays a celebratory shimmer sweep + ring completion pop (`Landed · Confirmed on your accounts`), and triggers the mascot celebration.
- **Alerts for All Reset Types**: Desktop notifications (plus Windows chime) now fire for **announced**, **unannounced landed** (automatic or banked), and **claimable** resets — with persistent deduplication (`seen`, `seenLast`, `seenClaim`) and silent cold-start seeding.
- **Per-Row Dismiss & Smart Recency**: Every highlighted reset (`Announced`, `Claim`, `New`, `Landed`) has a `×` dismiss button persisted per reset ID; recent highlights auto-expire after 6 hours instead of lingering for 24 hours.
- **Fast Background Polling & Manual Refresh**: Conditional (`If-None-Match` / `304`) polling caps at **60s** when active and **90s** when idle (instead of sleeping 15 minutes blind), clamps stale pre-upgrade `nextCheck` timestamps on startup, strictly honors `Retry-After` on rate limits, and adds a dedicated spinning refresh button in the Extra Resets header (plus waking on main Refresh `↻` and panel open).

### 2. Pixel Mascot System (5 Characters, 5 Palettes, 3 Vibes)
- **Lightweight Canvas Overlay (`ui/mascot.js`, `ui/mascot.css`)**: Zero-layout-impact `#mascot-stage` overlay (`40×40px` full view, `20px` mini view) with strict exclusion zones so it never overlaps timers, percentages, reset summaries, `.weekly-notice` overlays, handles, or controls — suspending to 0% CPU when hidden to tray and hiding automatically in Settings/modals.
- **5 Playable Characters (70 poses / 138 frames + props)**:
  - **Pip** — Meter Sprite with 3 live logo pips
  - **Spark** — Quota Cat with a live 4-segment battery tail
  - **Bloop** — Morphing jelly slime
  - **Tick** — CRT stopwatch-bot
  - **Swoop** — Flying pixel owl
- **5 Palettes & 3 Vibes**: **Chameleon** (default — dynamically tints to the visited/active provider card color), **Mint**, **Sunset**, **Gold**, **Retro**; **Chill**, **Lively** (default), **Chaos** — configurable in **Settings → Preferences → Display → Mascot** or quick-cycled with `Shift+Right-Click` / `Alt+Right-Click`.
- **Widget-Reactive Behaviors & Toybox**:
  - Active `.is-working` bar-pumping frenzy (`pump`) targeting exact `providerType:accountKey` rows + post-run `GG!` celebration.
  - Extra Reset rocket launch + confetti (`reset:index`), Refill Unlock gift parachute (`quota:refill`), Low-Quota Alert extinguisher/bar-push (`quota:alert`), late-night coffee mug (`22:00–05:00`), and cozy `zzz...` idle sleep.
  - 6 hype phrase animations with custom pixel hats, props, orbiting mini-drones/zerglings, and redrawn facial expressions (`Start cooking`, `Cook`, `MegaCook`, `Swarm it`, `Zerg it`, `Mega Swarm it`).
  - Interactive mouse toybox: click (poke/hype), double-click (backflip), triple-click (Chaos Party), drag & flick-toss (wall bounce), right-click (drop Battery/Donut treat).

### 3. T3 Code, Orca & Multi-Account Activity Tracking
- **Unified T3 Code Tracking (`src/core/activity_tracker.rs`)**: Live T3 Code turns and runs (`statev2.sqlite` `orchestration_v2_projection_provider_turns` & `orchestration_v2_projection_runs`, suppressing `waiting` approval prompts) now light up cards across **Codex, Antigravity, Claude, Copilot, and OpenCode**, with filesystem watchers on `~/.t3/userdata` and `~/.codex` and NTFS in-place WAL cache fixes.
- **Accurate Resumed Codex Thread Attribution**: When a Codex thread created by an exhausted account is resumed after switching `~/.codex/auth.json` to a healthy account, Usage Watch matches live `token_count.rate_limits.primary.resets_at` and Codex account hints (`providers/codex.rs::extract_account_hints`) + isolated T3 `CODEX_HOME` (`environment` & `config.codexHome`) + `active_chat_turns.account_id` instead of blaming the immutable `threads.creator_account_id`.
- **Exhausted Account Working-Dot Suppression**: Exhausted / limit-reached accounts across **all providers** (Codex, Antigravity, Claude, etc.) never display the green working indicator.
- **Codex Tail Classification & Windows Paths**: Continues scanning backward past >20s assistant messages / >45s bookkeeping lines to find open `task_started` turns, decodes JWT `chatgpt_account_id` fallback, and normalizes Windows path casing.

### 4. Send Request & 5-Hour Reset Reliability
- **Dynamic Codex Model Discovery (`src/core/account_ping.rs`)**: `codex_http_once` reads the active model from `~/.codex/config.toml` and `~/.codex/models_cache.json` (e.g. `gpt-6.3-astra`) instead of deprecated hardcoded models.
- **Fast Isolated Codex CLI Fallback**: Runs `codex exec` with `--ephemeral --ignore-user-config --ignore-rules --no-read-memories --no-subagents --effort low --skip-git-repo-check` (with legacy flag fallback), sets `current_dir` to the temp dir, and filters out the harmless `"Reading additional input from stdin..."` stderr banner so real errors surface cleanly.
- **No Phantom `100% 5h 00m` Locks (`src/core/providers/codex.rs`)**: Idle Codex windows returning `used_percent: 0` with `reset_after_seconds == limit_window_seconds` no longer synthesize a rolling `now + 5h` `resetAt` that falsely locked Send Request.
- **60-Second `pending_delay` Sync & Antigravity 5h Preservation**: UI `pingPendingUntil` matches the backend's 60s cooldown, `applyPingAfterToSnapshot` overwrites expired `resetAt` values, Antigravity `assemble_t3_oauth_groups` preserves `gemini-5h` when 5h resets to `resetTime: null` while weekly still has a deadline, Claude ping falls back to direct HTTP on CLI failures/macOS, and stale/errored vault records re-harvest local CLI tokens on demand.

---

## Recent Major Release — v1.6.7 (2026-12-28)

- **Encrypted Multi-Account Session Vault (`src/core/session_vault.rs`)**: Stores per-account OAuth tokens encrypted via OS DPAPI / macOS Keychain + AES-256-GCM (refusing plaintext writes), with per-account locks and `AccountRegistry` cap raised from `8` → `24` per provider.
- **Isolated In-App OAuth Sign-In (`src/core/account_auth.rs`)**: `+ Sign in` per provider (**Codex**, **Claude**, **Antigravity**) in **Settings → Accounts** using isolated PKCE loopback / ephemeral CLI homes without overwriting active `~/.codex`, `~/.claude`, or OS keyring sessions; TOCTOU-safe rotating refresh token writeback.
- **Multi-Account Harvesting & Live Polling**: Auto-harvests **Orca** (`%APPDATA%\orca\codex-accounts`), T3 Code `shadow/auth.json`, `~/.claude-accounts`, and `agy` CLI refresh tokens; upgraded Claude to full parallel multi-account polling and Antigravity vaulted accounts to live Cloud Code OAuth polling.
- **Per-Account Send Request (`account:ping`)**: 1-token warm-up request with 3-attempt dual post-ping verification (`started` / `already_active` / `pending_delay` / `failed`), compact `#zap-filled` (ready) vs `#zap` (locked) icon states, and automatic unlock when the 5h timer expires.
- **Mini View (`#btn-mini`)**: Ultra-compact `<= 288px` single-row layout with inline `5h`, Send Request bolt, `Wk`, per-account working dots, and live limit-reached countdowns.
- **Limit-Reached Red Tint & Post-Logout Preservation (`3122aec`, `c1ddeab`)**: Tints only the paused account's name and provider logo red; preserves `.weekly-paused` and Send Request locks after logging out of a near-0% (`0.3%` / `pendingSync`) Antigravity account.

---

## Earlier Milestones (v1.0.0 → v1.6.6)

| Version | Highlights |
|---|---|
| **v1.6.6** | **Limit countdown rings** (`.reset-ring` SVG showing fraction left on exhausted 5h/weekly limits, hover to reveal underlying usage), confirmed reset alerts waiting for fresh readings, Antigravity partial-response preservation, activity indicator preservation during quota polls. |
| **v1.6.3–1.6.4** | **Reset celebration tickets** (`.refill-footer` confetti ticket + Windows chime `assets/refill.wav` & notification without leaking account names), **saved countdowns** (`Reset ~` estimated refills across account switches), aligned account layout & hover billing dates, Mac drag-to-Applications installer flow. |
| **v1.6.1–1.6.2** | **Sparkle macOS auto-updates** (signed feeds on protected release tags), **performance & attribution overhaul** (Win32 Job Objects, `CredReadW`, multiplexed single-thread watchers, WebView2 `TrySuspend`/teardown & recovery), blurred account emails with hover/click reveal, silent Windows update cleanup. |
| **v1.6.0** | **Dedicated What's New page** (categorized `New`, `Fix`, `Overall improvements`), returning-account prompts, Mac DMG recovery flow, shorter low-quota alerts, `Cached` label removal + hover hints. |
| **v1.5.9** | **Account Rediscovery & Manual Rescan** (`Settings → Accounts → Rescan` + collapsible `Available accounts`), **Antigravity CLI + Gemini 4** (`Neon`/`Carbon`/`Hydrogen`/`Orchestrator`) quota & activity tracking, Universal macOS Intel cross-compile, privacy-respecting PostHog analytics. |
| **v1.5.0–1.5.8** | **Native macOS (Universal) & Linux (`x86_64`/`aarch64`, thin `.AppImage`) builds** with zero external Cargo crates, Developer ID signing/notarization support, Ko-fi checkout integration, in-app feedback & diagnostics, About tab updates, persistent dismissed notices. |
| **v1.4.0** | **Native Rust + Win32 + WebView2 rewrite** (replacing Electron), multi-account `AccountRegistry` & `AccountWatcher`, live subscription due-date tracking & renewal badges (`↻ Renews` / `⊘ Ends`), Codex reset claim ticket expiry countdowns, drag-and-drop card & grid/stack reordering, horizontal tab Settings redesign. |
| **v1.0.0–1.3.2** | Core floating HUD, auto-fit height & multi-column reflow, Codex Reset Claim Tickets, per-provider tints, **ACP Registry** & sanitized icon cache, Claude 5h `stream-json` `get_usage`, **Perfect Rate** (equal divisions + pace needles + local burn-rate estimates), live working dot + downward bar light sweep, 1-click GitHub Releases self-updater. |

---

## Discussed / Planned (Not Yet Shipped)

- **Instant Webhook Relay on `usagewatch.de`**: Registering a single webhook on `https://theresetcompany.ai/api/v1/webhooks` via a Cloudflare Worker so Extra Resets push to all clients in <1s with zero direct polling load on The Reset Index.
- **Grok in Reset Checker**: Intentionally skipped for now (`resets.json` already exposes `grok` if ever needed).
- **Antigravity OAuth Client Secret Auto-Discovery (`6dde0af`)**: Hardcoded `GOCSPX-...` secrets stay out of source; at runtime `account_auth.rs` auto-discovers the installed Antigravity IDE OAuth `client_secret` from `resources/app/out/main.js` (with `UW_ANTIGRAVITY_CLIENT_SECRET` env fallback).
- **Arch AUR (`usage-watch-bin`) & Commercial/Launch Docs**: Deferred (`PRO-PLAN.md`, `FREE-LAUNCH.md`, and `tickets/` remain local untracked planning notes).
