use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::assets::{app_repo, app_version, support_url};
#[cfg(not(uw_sparkle_lab))]
use crate::core::account_auth;
use crate::core::account_watcher::AccountWatcher;
use crate::core::cli::run_cli_probe;
use crate::core::config::{
    app_config_dir, default_config_path, renderer_config, ui_alert_threshold,
    ui_auto_check_updates, ui_auto_fit, ui_launch_at_login, ui_opacity, ui_pinned,
    ui_poll_seconds, ui_show_antigravity_claude_gpt, ui_theme, update_config,
};
use crate::core::engine::{PollOpts, QuotaEngine};
use crate::core::quota_alerts::QuotaAlerts;
use crate::core::updater::{run_apply_update_helper, AppUpdater};
use crate::json::Json;
use crate::json_obj;
use crate::time::now_ms;
use crate::utils::format_account_handle;
use crate::platform::process::{
    acquire_single_instance_lock, attach_parent_console, notify_existing_instance,
    open_external_url, set_launch_at_login,
};
use crate::platform::window::{
    get_window_bounds_for_config, post_ui_task, show_error_box, AppWindow, DipRect, TrayCommand,
    TrayMenuState, WebViewEvent, WindowCallbacks, WM_APP_ACTIVATE,
};

const ACTIVITY_POLL_IDLE_MS: u64 = 4_000;
const ACTIVITY_POLL_ACTIVE_MS: u64 = 2_000;
const ACTIVITY_HINT_DEBOUNCE_MS: i64 = 500;
const HIDDEN_ALERT_POLL_MIN_SECS: u64 = 300;
const POST_WORK_DEBOUNCE_MS: u64 = 1_200;
const POST_WORK_COOLDOWN_MS: i64 = 5_000;
const UPDATE_STARTUP_DELAY_MS: u64 = 4_000;
const UPDATE_INTERVAL_MS: u64 = 6 * 60 * 60 * 1000;
const RUNTIME_LOG_MAX_BYTES: u64 = 128 * 1024;
const RENDERER_RECOVERY_COOLDOWN_MS: i64 = 30_000;

#[cfg(windows)]
fn trim_working_set() {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn SetProcessWorkingSetSize(h_process: isize, min: usize, max: usize) -> i32;
    }
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

#[cfg(not(windows))]
fn trim_working_set() {}

fn providers_for_watch_reason(reason: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push_unique = |id: &str| {
        if !out.iter().any(|x| x == id) {
            out.push(id.to_string());
        }
    };
    for part in reason.split(',') {
        match part.trim() {
            "codex:auth" | "t3:codex" => push_unique("codex"),
            "claude:auth" => push_unique("claude"),
            "antigravity:hub" | "antigravity:scope" | "antigravity:cli" | "t3:antigravity" => {
                push_unique("antigravity");
            }
            "t3:settings" => {
                push_unique("antigravity");
                push_unique("codex");
            }
            _ => {}
        }
    }
    out
}

fn snapshot_content_fingerprint(vis: &Json) -> String {
    let mut out = String::new();
    if let Some(p) = vis.get("providers") {
        out.push_str(&p.to_string_compact());
    }
    out.push('|');
    if let Some(a) = vis.get("accounts") {
        out.push_str(&a.to_string_compact());
    }
    out.push('|');
    if let Some(r) = vis.get("removedAccounts") {
        out.push_str(&r.to_string_compact());
    }
    out
}

fn runtime_log_path() -> PathBuf {
    app_config_dir().join("runtime.log")
}

fn log_event(event: &str, details: Json) {
    let path = runtime_log_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let truncate = fs::metadata(&path)
        .map(|m| m.len() > RUNTIME_LOG_MAX_BYTES)
        .unwrap_or(false);
    let mut obj = match details {
        Json::Obj(entries) => {
            let mut out = vec![
                ("at".to_string(), Json::Str(crate::time::format_iso_utc(now_ms()))),
                ("pid".to_string(), Json::Num(std::process::id() as f64)),
                ("event".to_string(), Json::Str(event.to_string())),
            ];
            out.extend(entries);
            Json::Obj(out)
        }
        _ => json_obj! {
            "at" => crate::time::format_iso_utc(now_ms()),
            "pid" => std::process::id() as i64,
            "event" => event,
        },
    };
    let line = format!("{}\n", obj.to_string_compact());
    let mut opts = OpenOptions::new();
    opts.create(true).write(true);
    if truncate {
        opts.truncate(true);
    } else {
        opts.append(true);
    }
    if let Ok(mut f) = opts.open(&path) {
        let _ = f.write_all(line.as_bytes());
    }
    let _ = &mut obj;
}

fn get_lowest_remaining_pct(snapshot: &Json) -> Option<f64> {
    let providers = snapshot.get("providers")?.as_array()?;
    let mut lowest: Option<f64> = None;
    for p in providers {
        let Some(sections) = p.get("sections").and_then(|s| s.as_array()) else {
            continue;
        };
        for s in sections {
            let Some(buckets) = s.get("buckets").and_then(|b| b.as_array()) else {
                continue;
            };
            for b in buckets {
                if b.get("blockedBy")
                    .and_then(|v| v.as_str())
                    .map(|s| !s.is_empty())
                    .unwrap_or(false)
                {
                    continue;
                }
                if let Some(rem) = b.get_f64("remainingPct") {
                    lowest = Some(match lowest {
                        Some(cur) => cur.min(rem),
                        None => rem,
                    });
                }
            }
        }
    }
    lowest
}

fn get_past_due_count(snapshot: &Json) -> usize {
    snapshot
        .get("providers")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter(|p| {
                    p.get("subscription")
                        .and_then(|s| s.get_str("status"))
                        == Some("past_due")
                })
                .count()
        })
        .unwrap_or(0)
}

fn compute_tray_appearance(snapshot: Option<&Json>) -> (&'static str, String) {
    let Some(snap) = snapshot else {
        return ("#70EBC0", "Usage Watch".to_string());
    };
    let lowest = get_lowest_remaining_pct(snap);
    let past_due = get_past_due_count(snap);
    let accent = if past_due > 0 || lowest.map(|v| v < 20.0).unwrap_or(false) {
        "#FF828C"
    } else if lowest.map(|v| v < 50.0).unwrap_or(false) {
        "#FFC471"
    } else {
        "#70EBC0"
    };

    let count = snap
        .get("providers")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let mut parts: Vec<String> = Vec::new();
    if let Some(low) = lowest {
        parts.push(format!(
            "{} provider{} (lowest {}% left)",
            count,
            if count == 1 { "" } else { "s" },
            low.round() as i64
        ));
    } else if count > 0 {
        parts.push(format!(
            "{} provider{}",
            count,
            if count == 1 { "" } else { "s" }
        ));
    }
    if past_due > 0 {
        parts.push(format!("{} payment due", past_due));
    }
    let tooltip = if parts.is_empty() {
        "Usage Watch".to_string()
    } else {
        format!("Usage Watch: {}", parts.join(" Â· "))
    };
    (accent, tooltip)
}

#[cfg(windows)]
fn play_refill_chime() {
    #[link(name = "winmm")]
    extern "system" {
        fn PlaySoundW(sound: *const u16, module: isize, flags: u32) -> i32;
    }
    const SND_ASYNC: u32 = 1;
    const SND_MEMORY: u32 = 4;
    const SND_SYSTEM: u32 = 0x0020_0000;
    // The embedded WAV remains valid until asynchronous playback finishes.
    let sound = include_bytes!("../assets/refill.wav");
    unsafe {
        PlaySoundW(sound.as_ptr().cast(), 0, SND_ASYNC | SND_MEMORY | SND_SYSTEM);
    }
}

#[derive(Default)]
struct UnlockTracker {
    // Provider, stable account key, and the exhausted bucket within the primary section.
    pending: HashMap<(String, String), (String, i64, Json)>,
}

impl UnlockTracker {
    fn observe(&mut self, snapshot: &Json, now: i64) -> Vec<Json> {
        let mut due = Vec::new();
        for p in snapshot.get("providers").and_then(Json::as_array).unwrap_or_default() {
            if p.get_str("status") != Some("live") { continue; }
            let Some(fetched) = p.get_i64("fetchedAt") else { continue };
            let Some(account) = p.get_str("accountKey").or_else(|| p.get_str("id")) else { continue };
            let provider = p.get_str("providerType").unwrap_or_default();
            let key = (provider.to_owned(), account.to_owned());
            if p.get("subscription").and_then(|s| s.get_str("status")) == Some("expired") {
                self.pending.remove(&key);
                continue;
            }
            let Some(rows) = p.get("sections").and_then(Json::as_array)
                .and_then(|s| s.first()).and_then(|s| s.get("buckets")).and_then(Json::as_array)
            else { continue };
            let deadline = |b: &Json| b.get("resetAt").and_then(crate::time::to_timestamp_ms_json);
            let spent = |b: &Json| {
                b.get_bool("unlimited") != Some(true) && (b.get_bool("weeklyPaused") == Some(true)
                    || (b.get_bool("pendingSync") != Some(true) &&
                        (b.get_f64("remainingPct").is_some_and(|r| r.round() == 0.0)
                        || b.get_str("blockedBy").is_some_and(|v| !v.is_empty()))))
            };
            if let Some(b) = rows.iter().filter(|b| spent(b)).max_by_key(|b| deadline(b)) {
                if let (Some(id), Some(at)) = (b.get_str("id"), deadline(b)) {
                    if at > fetched {
                        let mut event = refill_event(p, b);
                        event.set("unlocked", Json::from(true));
                        event.set("account", Json::from(p.get_str("accountLabel")
                            .or_else(|| p.get_str("name")).unwrap_or("Account")));
                        self.pending.insert(key, (id.to_owned(), at, event));
                    }
                }
                continue;
            }
            let Some((id, at, event)) = self.pending.get(&key) else { continue };
            if now < *at || fetched < *at { continue; }
            let Some(row) = rows.iter().find(|b| b.get_str("id") == Some(id.as_str())) else { continue };
            if row.get_bool("pendingSync") == Some(true) || row.get_bool("estimatedReset") == Some(true)
                || deadline(row).is_some_and(|t| t <= *at)
                || !row.get_f64("remainingPct").is_some_and(|r| r >= 1.0) { continue; }
            due.push(event.clone());
            self.pending.remove(&key);
        }
        due
    }
}

#[cfg(test)]
#[test]
fn only_confirmed_unlocks_celebrate_once() {
    let mut tracker = UnlockTracker::default();
    let end = 1797715200000i64;
    let sample = |t: i64, rem: f64, reset: i64, status: &str| json_obj! {
        "providers" => vec![json_obj! {
            "providerType" => "antigravity", "accountKey" => "a", "status" => status,
            "fetchedAt" => t, "sections" => vec![json_obj! {
                "buckets" => vec![json_obj! {
                    "id" => "gemini-5h", "remainingPct" => rem, "resetAt" => reset,
                    "windowSeconds" => 18000,
                }],
            }],
        }],
    };
    let next = end + 18000000;
    let full = sample(end + 1, 100.0, next, "live");
    for rem in [86.0, 8.0, 1.0] {
        assert!(tracker.observe(&sample(end - 1, rem, end, "live"), end - 1).is_empty());
        assert!(tracker.observe(&full, end + 1).is_empty());
    }
    assert!(tracker.observe(&sample(end - 1, 0.1, end, "live"), end - 1).is_empty());
    assert!(tracker.observe(&sample(end + 1, 100.0, next, "cached"), end + 1).is_empty());
    assert!(tracker.observe(&sample(end + 1, 0.0, end, "live"), end + 1).is_empty());
    assert_eq!(tracker.observe(&full, end + 1).len(), 1);
    assert!(tracker.observe(&full, end + 2).is_empty());
}

fn refill_event(p: &Json, b: &Json) -> Json {
    let id = p.get_str("id").unwrap_or_default();
    let window = match b.get_i64("windowSeconds") {
        Some(604800) => "Weekly".to_owned(),
        Some(86400) => "Daily".to_owned(),
        Some(n) if n > 0 && n % 3600 == 0 => format!("{}h", n / 3600),
        _ => match b.get_str("label").unwrap_or_default().to_ascii_lowercase().as_str() {
            "weekly" | "weekly limit" => "Weekly",
            "monthly" | "monthly limit" => "Monthly",
            "5h" | "5h window" => "5h",
            _ => "",
        }.to_owned(),
    };
    json_obj! {
        "provider" => p.get_str("providerType").unwrap_or(id),
        "window" => window,
    }
}

fn notify_refill(st: &Arc<SharedState>, wh: &Arc<UiWindowHandle>, due: Vec<Json>, preview: bool) {
    if due.is_empty() { return; }
    let mut messages = Vec::new();
    for event in &due {
        let mut message = match event.get_str("window").unwrap_or_default() {
            "" => "Reset – 100%".to_owned(),
            window => format!("{window} reset – 100%"),
        };
        if event.get_bool("unlocked") == Some(true) {
            let account = event.get_str("account").unwrap_or("Account");
            let period = event.get_str("window").unwrap_or("Usage");
            message = format!("{account} is ready again! {period} limit reset.");
        }
        if !messages.contains(&message) { messages.push(message); }
    }
    let content = messages.join("\n");
    let title = if preview { "Usage Watch · Preview" } else { "Usage Watch" };
    push_event_async(st, wh, "quota:refill", Json::Arr(due));
    let handle = wh.clone();
    st.post_ui(move || handle.with_window(|w| {
        w.borrow().show_balloon(title, &content);
        #[cfg(windows)]
        play_refill_chime();
    }));
}

struct SharedState {
    unlocks: Mutex<UnlockTracker>,
    analytics: Arc<crate::core::analytics::Analytics>,
    engine: Arc<QuotaEngine>,
    updater: Arc<AppUpdater>,
    alerts: Mutex<QuotaAlerts>,
    latest_snapshot: Mutex<Option<Json>>,
    latest_activity: Mutex<Json>,
    last_activity_json: Mutex<String>,
    last_snapshot_fp: Mutex<(String, i64)>,
    last_tray_appearance: Mutex<(&'static str, String)>,
    prev_working_counts: Mutex<HashMap<String, i64>>,
    prev_ag_active_accounts: Mutex<HashSet<String>>,
    pending_post_work_providers: Mutex<HashSet<String>>,
    last_post_work_refresh: Mutex<HashMap<String, i64>>,
    deferred_account_providers: Mutex<HashSet<String>>,
    hwnd: AtomicI64,
    is_visible: Arc<AtomicBool>,
    ui_dirty: Arc<AtomicBool>,
    did_initial_ready: AtomicBool,
    any_working: AtomicBool,
    activity_hint_deadline: AtomicI64,
    last_poll_at: AtomicI64,
    is_quitting: AtomicBool,
    reset_index: Mutex<Json>,
    reset_poll_lock: Mutex<()>,
    poll_in_flight: AtomicBool,
    quit_reason: Mutex<&'static str>,
    last_renderer_recovery: AtomicI64,
    poll_wake: (Mutex<u64>, Condvar),
    update_wake: (Mutex<u64>, Condvar),
    activity_wake: (Mutex<u64>, Condvar),
    reset_wake: (Mutex<u64>, Condvar),
    post_work_gen: AtomicU64,
    account_watcher: Mutex<AccountWatcher>,
    sign_in_cancel: Arc<AtomicBool>,
    #[cfg_attr(uw_sparkle_lab, allow(dead_code))]
    sign_in_in_flight: Mutex<Option<String>>,
}

impl SharedState {
    fn post_ui(&self, f: impl FnOnce() + Send + 'static) {
        let h = self.hwnd.load(Ordering::Acquire) as isize;
        if h != 0 && !self.is_quitting.load(Ordering::Acquire) {
            post_ui_task(h, f);
        }
    }

    fn send_event(&self, win: &Rc<RefCell<AppWindow>>, channel: &str, data: Json) {
        let msg = json_obj! {
            "type" => "event",
            "channel" => channel,
            "data" => data,
        };
        win.borrow().post_web_json(&msg);
    }

    fn send_reply(
        &self,
        win: &Rc<RefCell<AppWindow>>,
        id: u64,
        ok: bool,
        data: Json,
        error: Option<String>,
    ) {
        let msg = json_obj! {
            "type" => "response",
            "id" => id as f64,
            "ok" => ok,
            "result" => data,
            "error" => error.map(Json::Str).unwrap_or(Json::Null),
        };
        win.borrow().post_web_json(&msg);
    }
}

#[cfg(not(uw_sparkle_lab))]
fn poll_reset_index_now(
    st: &Arc<SharedState>,
    wh: &Arc<UiWindowHandle>,
    min_gap_ms: i64,
) -> Json {
    let _guard = st.reset_poll_lock.lock().unwrap();
    let mut cache = st.reset_index.lock().unwrap().clone();
    let now = now_ms();
    let checked_at = cache.get_i64("checkedAt").unwrap_or(0);
    if min_gap_ms > 0 && checked_at > 0 && now.saturating_sub(checked_at) < min_gap_ms {
        return cache;
    }
    let alerts = crate::core::reset_index::poll(&mut cache);
    *st.reset_index.lock().unwrap() = cache.clone();
    push_event_async(st, wh, "reset:index", cache.clone());
    if let Some((title, body)) = crate::core::reset_index::format_notification(&alerts) {
        let handle = wh.clone();
        st.post_ui(move || handle.with_window(|w| {
            w.borrow().show_balloon(title, &body);
            #[cfg(windows)]
            play_refill_chime();
        }));
    }
    cache
}

fn push_event_async(state: &Arc<SharedState>, win_holder: &Arc<UiWindowHandle>, channel: &'static str, data: Json) {
    if !state.is_visible.load(Ordering::Acquire) {
        if channel != "quota:loading" {
            state.ui_dirty.store(true, Ordering::Release);
        }
        return;
    }
    let win_ptr = win_holder.clone();
    state.post_ui(move || {
        win_ptr.with_window(|w| {
            let msg = json_obj! {
                "type" => "event",
                "channel" => channel,
                "data" => data,
            };
            w.borrow().post_web_json(&msg);
        });
    });
}

fn push_reply_async(
    state: &Arc<SharedState>,
    win_holder: &Arc<UiWindowHandle>,
    id: u64,
    ok: bool,
    data: Json,
    error: Option<String>,
) {
    let win_ptr = win_holder.clone();
    state.post_ui(move || {
        win_ptr.with_window(|w| {
            let msg = json_obj! {
                "type" => "response",
                "id" => id as f64,
                "ok" => ok,
                "result" => data,
                "error" => error.map(Json::Str).unwrap_or(Json::Null),
            };
            w.borrow().post_web_json(&msg);
        });
    });
}

// Thread-local holder so UI-thread closures posted via `post_ui_task` can access `Rc<RefCell<AppWindow>>`
// safely without sending `!Send` `Rc` across threads!
thread_local! {
    static UI_WINDOW: RefCell<Option<Rc<RefCell<AppWindow>>>> = const { RefCell::new(None) };
}

#[derive(Clone, Default)]
struct UiWindowHandle;

impl UiWindowHandle {
    fn set(&self, win: Rc<RefCell<AppWindow>>) {
        UI_WINDOW.with(|slot| {
            *slot.borrow_mut() = Some(win);
        });
    }

    fn clear(&self) {
        UI_WINDOW.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }

    fn with_window(&self, f: impl FnOnce(&Rc<RefCell<AppWindow>>)) {
        UI_WINDOW.with(|slot| {
            let cloned = slot.borrow().clone();
            if let Some(w) = cloned {
                f(&w);
            }
        });
    }
}

fn publish_snapshot(
    state: &Arc<SharedState>,
    win_handle: &Arc<UiWindowHandle>,
    snapshot: Option<Json>,
) -> Option<Json> {
    if let Some(s) = snapshot {
        *state.latest_snapshot.lock().unwrap() = Some(s);
    }
    let raw = state.latest_snapshot.lock().unwrap().clone()?;
    let cfg = state.engine.get_config();
    let visible = state.engine.visible_snapshot(&raw, Some(&cfg));
    let due = state.unlocks.lock().unwrap().observe(&visible, now_ms());
    notify_refill(state, win_handle, due, false);
    let (accent, tooltip) = compute_tray_appearance(Some(&visible));

    let tray_changed = {
        let mut prev_tray = state.last_tray_appearance.lock().unwrap();
        if prev_tray.0 != accent || prev_tray.1 != tooltip {
            *prev_tray = (accent, tooltip.clone());
            true
        } else {
            false
        }
    };

    let is_vis = state.is_visible.load(Ordering::Acquire);
    let push_to_web = if !is_vis {
        state.ui_dirty.store(true, Ordering::Release);
        false
    } else {
        let fp = snapshot_content_fingerprint(&visible);
        let now = now_ms();
        let mut prev = state.last_snapshot_fp.lock().unwrap();
        if prev.0 != fp || (now - prev.1) >= 55_000 {
            *prev = (fp, now);
            true
        } else {
            false
        }
    };

    if tray_changed || push_to_web {
        let vis_for_ui = if push_to_web {
            Some(visible.clone())
        } else {
            None
        };
        let wh = win_handle.clone();
        state.post_ui(move || {
            wh.with_window(|w| {
                if tray_changed {
                    w.borrow().update_tray(accent, &tooltip);
                }
                if let Some(vis_data) = vis_for_ui {
                    let msg = json_obj! {
                        "type" => "event",
                        "channel" => "quota:update",
                        "data" => vis_data,
                    };
                    w.borrow().post_web_json(&msg);
                }
            });
        });
    }
    Some(visible)
}

fn publish_snapshot_sync(
    state: &Arc<SharedState>,
    win: &Rc<RefCell<AppWindow>>,
) -> Option<Json> {
    let raw = state.latest_snapshot.lock().unwrap().clone()?;
    let cfg = state.engine.get_config();
    let visible = state.engine.visible_snapshot(&raw, Some(&cfg));
    let (accent, tooltip) = compute_tray_appearance(Some(&visible));
    {
        let mut prev_tray = state.last_tray_appearance.lock().unwrap();
        if prev_tray.0 != accent || prev_tray.1 != tooltip {
            *prev_tray = (accent, tooltip.clone());
            win.borrow().update_tray(accent, &tooltip);
        }
    }
    if state.is_visible.load(Ordering::Acquire) {
        let fp = snapshot_content_fingerprint(&visible);
        *state.last_snapshot_fp.lock().unwrap() = (fp, now_ms());
        state.send_event(win, "quota:update", visible.clone());
    } else {
        state.ui_dirty.store(true, Ordering::Release);
    }
    Some(visible)
}

struct PollFlightGuard<'a>(&'a AtomicBool);
impl Drop for PollFlightGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

fn run_poll(
    state: &Arc<SharedState>,
    win_handle: &Arc<UiWindowHandle>,
    opts: PollOpts,
) -> Option<Json> {
    // Coalesce redundant non-force background polls while a poll is already in flight
    // (matches Node's `if (this.inFlight && !opts.force) return this.inFlight`).
    if !opts.force && state.poll_in_flight.load(Ordering::Acquire) {
        return state
            .latest_snapshot
            .lock()
            .unwrap()
            .as_ref()
            .map(|s| state.engine.visible_snapshot(s, None));
    }
    let was_busy = state.poll_in_flight.swap(true, Ordering::AcqRel);
    let _guard = if !was_busy {
        Some(PollFlightGuard(&state.poll_in_flight))
    } else {
        None
    };

    push_event_async(state, win_handle, "quota:loading", Json::Bool(true));

    let include_activity = state.is_visible.load(Ordering::Acquire);
    let snap = state.engine.poll_with_activity(opts, include_activity);
    state.last_poll_at.store(now_ms(), Ordering::Release);
    if let Some(act) = snap.get("activity").filter(|v| v.is_object()) {
        let act_json = act.to_string_compact();
        let mut last = state.last_activity_json.lock().unwrap();
        if *last != act_json {
            *last = act_json;
            *state.latest_activity.lock().unwrap() = act.clone();
            drop(last);
            push_event_async(state, win_handle, "activity:update", act.clone());
        }
    }

    let visible = publish_snapshot(state, win_handle, Some(snap));

    if let Some(ref vis) = visible {
        let cfg = state.engine.get_config();
        let threshold = ui_alert_threshold(&cfg);
        let provs = vis
            .get("providers")
            .and_then(|v| v.as_array())
            .unwrap_or(&[]);
        let alert_msg = state.alerts.lock().unwrap().collect(provs, threshold);
        if let Some(content) = alert_msg {
            push_event_async(
                state,
                win_handle,
                "quota:alert",
                json_obj! {
                    "message" => content.clone(),
                    "threshold" => threshold,
                },
            );
            let wh = win_handle.clone();
            state.post_ui(move || {
                wh.with_window(|w| {
                    w.borrow().show_balloon("Low quota", &content);
                });
            });
        }
    }

    push_event_async(state, win_handle, "quota:loading", Json::Bool(false));
    visible
}

fn is_quota_provider_id(id: &str) -> bool {
    matches!(id, "antigravity" | "claude" | "codex" | "copilot" | "cursor")
}

fn run_subset_refresh(
    state: &Arc<SharedState>,
    win_handle: &Arc<UiWindowHandle>,
    provider_ids: &[String],
    opts: PollOpts,
) {
    if provider_ids.is_empty() {
        return;
    }
    if state.latest_snapshot.lock().unwrap().is_none() {
        let _ = run_poll(state, win_handle, opts);
        return;
    }

    push_event_async(state, win_handle, "quota:loading", Json::Bool(true));
    let new_cards = state.engine.poll_subset(provider_ids, opts);
    if !new_cards.is_empty() {
        let mut by_type: HashMap<String, Vec<Json>> = HashMap::new();
        for card in new_cards {
            let pt = card
                .get_str("providerType")
                .or_else(|| card.get_str("id"))
                .unwrap_or("")
                .to_string();
            if !pt.is_empty() {
                by_type.entry(pt).or_default().push(card);
            }
        }
        if !by_type.is_empty() {
            let mut guard = state.latest_snapshot.lock().unwrap();
            if let Some(ref mut snap) = *guard {
                if let Some(provs) = snap.get_mut("providers").and_then(|v| v.as_array_mut()) {
                    let mut merged: Vec<Json> = Vec::with_capacity(provs.len() + by_type.len());
                    let mut inserted: HashSet<String> = HashSet::new();
                    for existing in provs.drain(..) {
                        let pt = existing
                            .get_str("providerType")
                            .or_else(|| existing.get_str("id"))
                            .unwrap_or("")
                            .to_string();
                        if let Some(replacements) = by_type.get(&pt) {
                            if inserted.insert(pt) {
                                merged.extend(replacements.iter().cloned());
                            }
                        } else {
                            merged.push(existing);
                        }
                    }
                    for (pt, cards) in by_type {
                        if inserted.insert(pt) {
                            merged.extend(cards);
                        }
                    }
                    *provs = merged;
                }
                snap.set("updatedAt", Json::from(now_ms()));
            }
        }
        if let Some(vis) = publish_snapshot(state, win_handle, None) {
            let cfg = state.engine.get_config();
            let threshold = ui_alert_threshold(&cfg);
            let provs = vis
                .get("providers")
                .and_then(|v| v.as_array())
                .unwrap_or(&[]);
            let alert_msg = state.alerts.lock().unwrap().collect(provs, threshold);
            if let Some(content) = alert_msg {
                let wh = win_handle.clone();
                state.post_ui(move || {
                    wh.with_window(|w| {
                        w.borrow().show_balloon("Low quota", &content);
                    });
                });
            }
        }
    }
    push_event_async(state, win_handle, "quota:loading", Json::Bool(false));
}

fn run_activity_poll(
    state: &Arc<SharedState>,
    win_handle: &Arc<UiWindowHandle>,
    hint_only: bool,
) {
    if state.is_quitting.load(Ordering::Acquire) || !state.is_visible.load(Ordering::Acquire) {
        return;
    }
    let hinted: Vec<String> = state
        .engine
        .take_activity_hints()
        .into_iter()
        .map(str::to_string)
        .collect();
    if hint_only && hinted.is_empty() {
        return;
    }

    let snapshot_provider_ids: Option<Vec<String>> = {
        let guard = state.latest_snapshot.lock().unwrap();
        guard.as_ref().and_then(|snap| {
            let arr = snap.get("providers")?.as_array()?;
            let mut ids: Vec<String> = Vec::new();
            for p in arr {
                if let Some(id) = p.get_str("providerType").or_else(|| p.get_str("id")) {
                    if !ids.iter().any(|x| x == id) {
                        ids.push(id.to_string());
                    }
                }
            }
            if ids.is_empty() { None } else { Some(ids) }
        })
    };

    let activity = if hint_only {
        // Poll ONLY the hinted provider(s) and merge into the cached activity object!
        let target_ids: Vec<String> = match snapshot_provider_ids.as_ref() {
            Some(known) => hinted
                .into_iter()
                .filter(|h| known.iter().any(|k| k == h))
                .collect(),
            None => hinted,
        };
        if target_ids.is_empty() {
            return;
        }
        let partial = state.engine.poll_activity(Some(&target_ids), now_ms());
        let mut merged = state.latest_activity.lock().unwrap().clone();
        if !merged.is_object() {
            merged = Json::object();
        }
        if let Some(entries) = partial.as_object() {
            for (k, v) in entries {
                merged.set(k.clone(), v.clone());
            }
        }
        merged
    } else {
        state
            .engine
            .poll_activity(snapshot_provider_ids.as_deref(), now_ms())
    };

    let serialized = activity.to_string_compact();
    let changed = {
        let mut last = state.last_activity_json.lock().unwrap();
        if *last != serialized {
            *last = serialized;
            *state.latest_activity.lock().unwrap() = activity.clone();
            true
        } else {
            false
        }
    };
    if changed {
        push_event_async(state, win_handle, "activity:update", activity.clone());
    }

    // Detect working -> idle transitions, concurrent task completions, and finished Antigravity
    // accounts for a debounced, rate-limited targeted refresh of the relevant provider(s).
    let mut cur_counts: HashMap<String, i64> = HashMap::new();
    let mut cur_ag_accounts: HashSet<String> = HashSet::new();
    if let Some(entries) = activity.as_object() {
        for (pid, st) in entries {
            if st.get_bool("working") == Some(true) {
                let count = st.get_i64("activeCount").filter(|&c| c > 0).unwrap_or(1);
                cur_counts.insert(pid.clone(), count);
                if pid == "antigravity" {
                    if let Some(keys) = st.get("activeAccountKeys").and_then(|v| v.as_array()) {
                        for k in keys {
                            if let Some(ks) = k.as_str() {
                                cur_ag_accounts.insert(ks.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    state
        .any_working
        .store(!cur_counts.is_empty(), Ordering::Release);

    let mut finished_providers: HashSet<String> = HashSet::new();
    {
        let mut prev = state.prev_working_counts.lock().unwrap();
        for (pid, prev_cnt) in prev.iter() {
            let cur_cnt = cur_counts.get(pid).copied().unwrap_or(0);
            if cur_cnt < *prev_cnt && is_quota_provider_id(pid) {
                finished_providers.insert(pid.clone());
            }
        }
        *prev = cur_counts;
    }
    {
        let mut prev_ag = state.prev_ag_active_accounts.lock().unwrap();
        if prev_ag.iter().any(|k| !cur_ag_accounts.contains(k)) {
            finished_providers.insert("antigravity".to_string());
        }
        *prev_ag = cur_ag_accounts;
    }

    if !finished_providers.is_empty() {
        {
            let mut pending = state.pending_post_work_providers.lock().unwrap();
            pending.extend(finished_providers);
        }
        let gen = state.post_work_gen.fetch_add(1, Ordering::AcqRel) + 1;
        let st = state.clone();
        let wh = win_handle.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(POST_WORK_DEBOUNCE_MS));
            if st.is_quitting.load(Ordering::Acquire)
                || st.post_work_gen.load(Ordering::Acquire) != gen
            {
                return;
            }
            let wait_ms = {
                let now = now_ms();
                let pending = st.pending_post_work_providers.lock().unwrap();
                let last_map = st.last_post_work_refresh.lock().unwrap();
                pending
                    .iter()
                    .filter_map(|pid| last_map.get(pid))
                    .map(|&last| (last + POST_WORK_COOLDOWN_MS) - now)
                    .max()
                    .unwrap_or(0)
            };
            if wait_ms > 0 {
                std::thread::sleep(Duration::from_millis(wait_ms as u64));
                if st.is_quitting.load(Ordering::Acquire)
                    || st.post_work_gen.load(Ordering::Acquire) != gen
                {
                    return;
                }
            }
            let target_ids: Vec<String> = {
                let mut pending = st.pending_post_work_providers.lock().unwrap();
                let ids: Vec<String> = pending.drain().collect();
                let now = now_ms();
                let mut last_map = st.last_post_work_refresh.lock().unwrap();
                for pid in &ids {
                    last_map.insert(pid.clone(), now);
                }
                ids
            };
            if target_ids.is_empty() {
                return;
            }
            run_subset_refresh(
                &st,
                &wh,
                &target_ids,
                PollOpts {
                    force: true,
                    allow_cli_fallbacks: false,
                },
            );
        });
    }
}

fn apply_window_config(
    win: &Rc<RefCell<AppWindow>>,
    cfg: &Json,
    prev: Option<&Json>,
) {
    let pinned = ui_pinned(cfg);
    let opacity = ui_opacity(cfg);
    let is_light = ui_theme(cfg) == "light";
    let launch_at_login = ui_launch_at_login(cfg);

    let prev_pinned = prev.map(ui_pinned);
    let prev_opacity = prev.map(ui_opacity);
    let prev_light = prev.map(|p| ui_theme(p) == "light");
    let prev_login = prev.map(ui_launch_at_login);

    if prev_pinned != Some(pinned) {
        win.borrow().set_always_on_top(pinned);
    }
    if prev_opacity.map(|o| (o - opacity).abs() > 0.001).unwrap_or(true) {
        win.borrow().set_opacity(opacity);
    }
    if prev_light != Some(is_light) {
        win.borrow().set_theme_bg(is_light);
    }
    if let Some(pl) = prev_login {
        if !cfg!(uw_sparkle_lab) && pl != launch_at_login {
            if let Ok(exe_path) = std::env::current_exe() {
                let _ = set_launch_at_login(launch_at_login, &exe_path);
            }
        }
    }
}

fn trigger_install_update(
    state: &Arc<SharedState>,
    win_handle: &Arc<UiWindowHandle>,
    reply_id: Option<u64>,
) {
    let st = state.clone();
    let wh = win_handle.clone();
    std::thread::spawn(move || {
        let st_quit = st.clone();
        let wh_quit = wh.clone();
        let result = st.updater.download_and_apply(Arc::new(move || {
            // post_ui rejects tasks during shutdown. Let the native on_before_quit
            // callback set is_quitting once the UI thread actually starts quitting.
            let state = st_quit.clone();
            let window = wh_quit.clone();
            st_quit.post_ui(move || {
                window.with_window(|w| {
                    *state.quit_reason.lock().unwrap() = "update";
                    w.borrow().quit();
                });
            });
        }));
        if let Some(id) = reply_id {
            push_reply_async(&st, &wh, id, true, result, None);
        }
    });
}

fn handle_invoke(
    state: &Arc<SharedState>,
    win_handle: &Arc<UiWindowHandle>,
    win: &Rc<RefCell<AppWindow>>,
    id: u64,
    channel: String,
    args: Json,
) {
    match channel.as_str() {
        #[cfg(uw_sparkle_lab)]
        "quota:refresh" | "account:rescan" | "acp:discover" | "acp:probe-agent" => {
            state.send_reply(win, id, true, json_obj! {
                "providers" => Json::array(), "accounts" => Json::array(),
            }, None);
        }
        #[cfg(uw_sparkle_lab)]
        "account:ping" | "account:sign-in" | "account:sign-in-cancel" => {
            state.send_reply(win, id, true, json_obj! { "ok" => false }, None);
        }
        "app:get-state" => {
            let cfg = state.engine.get_config();
            let acp_disc = state.engine.get_acp_discovery();
            if !cfg!(uw_sparkle_lab) && acp_disc.is_none() {
                let st = state.clone();
                let wh = win_handle.clone();
                std::thread::spawn(move || {
                    let disc = st.engine.discover_acp(false);
                    push_event_async(&st, &wh, "acp:updated", disc);
                    if st.latest_snapshot.lock().unwrap().is_some() {
                        let _ = run_poll(&st, &wh, PollOpts::default());
                    }
                });
            }
            let snap = state
                .latest_snapshot
                .lock()
                .unwrap()
                .as_ref()
                .map(|s| state.engine.visible_snapshot(s, Some(&cfg)))
                .unwrap_or(Json::Null);
            if !snap.is_null() {
                let fp = snapshot_content_fingerprint(&snap);
                *state.last_snapshot_fp.lock().unwrap() = (fp, now_ms());
            }
            state.ui_dirty.store(false, Ordering::Release);
            let activity = state.latest_activity.lock().unwrap().clone();
            let updater_state = state.updater.get_state();
            #[cfg(target_os = "macos")]
            let temporary_mac = std::env::current_exe()
                .is_ok_and(|path| crate::platform::unix::process::temporary_mac_copy(&path));
            #[cfg(not(target_os = "macos"))]
            let temporary_mac = false;
            let resp = json_obj! {
                "temporaryMacCopy" => temporary_mac,
                "resetIndex" => state.reset_index.lock().unwrap().clone(),
                "config" => renderer_config(&cfg),
                "supportUrl" => support_url().map(Json::Str).unwrap_or(Json::Null),
                "architecture" => std::env::consts::ARCH,
                "analytics" => state.analytics.settings(),
                "systemInstall" => cfg!(target_os = "linux") && std::env::current_exe()
                    .is_ok_and(|path| path.starts_with("/usr/bin")),
                "snapshot" => snap,
                "acpDiscovery" => acp_disc.unwrap_or(Json::Null),
                "activity" => activity,
                "updater" => updater_state,
            };
            state.send_reply(win, id, true, resp, None);
        }

        #[cfg(uw_sparkle)]
        "updater:check" | "updater:apply" => {
            crate::platform::macos::sparkle::check();
            state.send_reply(win, id, true, state.updater.get_state(), None);
        }
        #[cfg(not(uw_sparkle))]
        "updater:check" => {
            let st = state.clone();
            let wh = win_handle.clone();
            std::thread::spawn(move || {
                let res = st.updater.check_for_updates();
                push_reply_async(&st, &wh, id, true, res, None);
            });
        }

        "analytics:consent" => {
            let saved = state.analytics.consent(args.as_bool() == Some(true));
            state.send_reply(win, id, true, Json::Bool(saved), None);
        }
        "analytics:display" => {
            let visible = state.is_visible.load(Ordering::Acquire);
            if visible {
                state.analytics.display(args.as_str().unwrap_or(""));
            }
            state.send_reply(win, id, true, Json::Bool(visible), None);
        }
        #[cfg(not(uw_sparkle))]
        "updater:apply" => trigger_install_update(state, win_handle, Some(id)),

        "updater:cancel" => {
            let res = state.updater.cancel_download();
            state.send_reply(win, id, true, res, None);
        }

        #[cfg(uw_sparkle_lab)]
        "reset:refresh" => {
            let cur = state.reset_index.lock().unwrap().clone();
            state.send_reply(win, id, true, cur, None);
        }

        #[cfg(not(uw_sparkle_lab))]
        "reset:refresh" => {
            let st = state.clone();
            let wh = win_handle.clone();
            std::thread::spawn(move || {
                let res = poll_reset_index_now(&st, &wh, 10_000);
                push_reply_async(&st, &wh, id, true, res, None);
            });
        }

        #[cfg(not(uw_sparkle_lab))]
        "quota:refresh" => {
            let force = args
                .get("force")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let allow_cli_fallbacks = force && args.get_bool("manual") == Some(true);
            let st = state.clone();
            let wh = win_handle.clone();
            if allow_cli_fallbacks {
                let st_r = state.clone();
                let wh_r = win_handle.clone();
                std::thread::spawn(move || {
                    let _ = poll_reset_index_now(&st_r, &wh_r, 15_000);
                });
            }
            std::thread::spawn(move || {
                let res = run_poll(
                    &st,
                    &wh,
                    PollOpts {
                        force,
                        allow_cli_fallbacks,
                    },
                )
                .unwrap_or(Json::Null);
                push_reply_async(&st, &wh, id, true, res, None);
            });
        }

        #[cfg(not(uw_sparkle_lab))]
        "acp:discover" => {
            let force = args
                .get("force")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let st = state.clone();
            let wh = win_handle.clone();
            std::thread::spawn(move || {
                let disc = st.engine.discover_acp(force);
                push_event_async(&st, &wh, "acp:updated", disc.clone());
                let _ = run_poll(
                    &st,
                    &wh,
                    PollOpts {
                        force: true,
                        allow_cli_fallbacks: false,
                    },
                );
                push_reply_async(&st, &wh, id, true, disc, None);
            });
        }

        #[cfg(not(uw_sparkle_lab))]
        "acp:probe-agent" => {
            let agent_id = args.as_str().unwrap_or("").to_string();
            let st = state.clone();
            let wh = win_handle.clone();
            std::thread::spawn(move || {
                let res = st.engine.probe_acp_agent(&agent_id);
                if let Some(disc) = res.get("discovery") {
                    if disc.is_object() {
                        push_event_async(&st, &wh, "acp:updated", disc.clone());
                    }
                }
                let _ = run_poll(&st, &wh, PollOpts::default());
                push_reply_async(&st, &wh, id, true, res, None);
            });
        }

        "quota:claim-reset" => {
            let provider_id = args.get_str("providerId").unwrap_or("").to_string();
            let credit_id = args.get_str("creditId").map(|s| s.to_string());
            let account_key = args.get_str("accountKey").map(|s| s.to_string());
            let st = state.clone();
            let wh = win_handle.clone();
            std::thread::spawn(move || {
                let res = st.engine.claim_reset(
                    &provider_id,
                    credit_id.as_deref(),
                    account_key.as_deref(),
                );
                if res.get_bool("ok") == Some(true) {
                    let _ = run_poll(
                        &st,
                        &wh,
                        PollOpts {
                            force: true,
                            allow_cli_fallbacks: false,
                        },
                    );
                    let st2 = st.clone();
                    let wh2 = wh.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(1500));
                        if !st2.is_quitting.load(Ordering::Acquire) {
                            let _ = run_poll(
                                &st2,
                                &wh2,
                                PollOpts {
                                    force: true,
                                    allow_cli_fallbacks: false,
                                },
                            );
                        }
                    });
                }
                push_reply_async(&st, &wh, id, true, res, None);
            });
        }

        "account:dismiss" => {
            let ptype = args.get_str("providerType").unwrap_or("").to_string();
            let akey = args.get_str("accountKey").unwrap_or("").to_string();
            let known_in_snap = state
                .latest_snapshot
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|s| s.get("providers"))
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter().any(|p| {
                        p.get_str("providerType") == Some(ptype.as_str())
                            && p.get_str("accountKey") == Some(akey.as_str())
                    })
                })
                .unwrap_or(false);
            let known = known_in_snap || state.engine.has_registry_account(&ptype, &akey);
            if !known || !state.engine.dismiss_account(&ptype, &akey) {
                state.send_reply(win, id, true, json_obj! { "ok" => false }, None);
                return;
            }
            let cur_cfg = state.engine.get_config();
            let mut order_list: Vec<Json> = cur_cfg
                .get("ui")
                .and_then(|u| u.get("accountOrder"))
                .and_then(|o| o.get(&ptype))
                .and_then(|a| a.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter(|x| x.as_str() != Some(akey.as_str()))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let mut acct_order = Json::object();
            acct_order.set(ptype.clone(), Json::Arr(std::mem::take(&mut order_list)));
            let mut acct_subs = Json::object();
            acct_subs.set(format!("{}:{}", ptype, akey), Json::Null);
            let patch = json_obj! {
                "accountSubscriptions" => acct_subs,
                "ui" => json_obj! { "accountOrder" => acct_order },
            };
            let next_cfg = update_config(&patch, Some(&state.engine.config_path));
            state.send_event(win, "config:updated", renderer_config(&next_cfg));

            let filtered_snap = {
                let mut guard = state.latest_snapshot.lock().unwrap();
                if let Some(ref mut snap) = *guard {
                    if let Some(provs) = snap.get_mut("providers").and_then(|v| v.as_array_mut()) {
                        provs.retain(|p| {
                            !(p.get_str("providerType") == Some(ptype.as_str())
                                && p.get_str("accountKey") == Some(akey.as_str()))
                        });
                    }
                    Some(snap.clone())
                } else {
                    None
                }
            };
            if filtered_snap.is_some() {
                let _ = publish_snapshot(state, win_handle, None);
            }
            state.send_reply(win, id, true, json_obj! { "ok" => true }, None);
        }

        #[cfg(not(uw_sparkle_lab))]
        "account:rescan" => {
            let st = state.clone();
            let wh = win_handle.clone();
            std::thread::spawn(move || {
                let snap = st.latest_snapshot.lock().unwrap().clone();
                let res = st.engine.rescan_available_accounts(snap.as_ref());
                push_reply_async(&st, &wh, id, true, res, None);
            });
        }

        "account:add" | "account:restore" => {
            let ptype = args.get_str("providerType").unwrap_or("").to_string();
            let akey = args.get_str("accountKey").unwrap_or("").to_string();
            let Some((next_cfg, cfg_changed)) = state.engine.prepare_add_account(&ptype, &akey) else {
                state.send_reply(win, id, true, json_obj! { "ok" => false }, None);
                return;
            };
            if cfg_changed {
                state.send_event(win, "config:updated", renderer_config(&next_cfg));
            }
            let _ = publish_snapshot(state, win_handle, None);
            let st = state.clone();
            let wh = win_handle.clone();
            std::thread::spawn(move || {
                let has_snap = st.latest_snapshot.lock().unwrap().is_some();
                if has_snap {
                    push_event_async(&st, &wh, "quota:loading", Json::Bool(true));
                    let new_cards = st.engine.poll_subset(
                        &[ptype.clone()],
                        PollOpts {
                            force: true,
                            allow_cli_fallbacks: false,
                        },
                    );
                    {
                        let mut guard = st.latest_snapshot.lock().unwrap();
                        if let Some(ref mut snap) = *guard {
                            if let Some(provs) =
                                snap.get_mut("providers").and_then(|v| v.as_array_mut())
                            {
                                provs.retain(|p| {
                                    let pt = p
                                        .get_str("providerType")
                                        .or_else(|| p.get_str("id"))
                                        .unwrap_or("");
                                    pt != ptype
                                });
                                provs.extend(new_cards);
                            }
                            snap.set("updatedAt", Json::from(now_ms()));
                        }
                    }
                    let _ = publish_snapshot(&st, &wh, None);
                    push_event_async(&st, &wh, "quota:loading", Json::Bool(false));
                } else {
                    let _ = run_poll(
                        &st,
                        &wh,
                        PollOpts {
                            force: true,
                            allow_cli_fallbacks: false,
                        },
                    );
                }
                push_reply_async(&st, &wh, id, true, json_obj! { "ok" => true }, None);
            });
        }

        "account:rename" => {
            let ptype = args.get_str("providerType").unwrap_or("").to_string();
            let akey = args.get_str("accountKey").unwrap_or("").to_string();
            let alias = args.get_str("alias").unwrap_or("").to_string();
            let ok = state.engine.rename_account(&ptype, &akey, &alias);
            if ok {
                let clean: String = alias.trim().chars().take(48).collect();
                let updated = {
                    let mut guard = state.latest_snapshot.lock().unwrap();
                    if let Some(ref mut snap) = *guard {
                        if let Some(provs) = snap.get_mut("providers").and_then(|v| v.as_array_mut()) {
                            for p in provs.iter_mut() {
                                if p.get_str("providerType") == Some(ptype.as_str())
                                    && p.get_str("accountKey") == Some(akey.as_str())
                                {
                                    let label = if !clean.is_empty() {
                                        clean.clone()
                                    } else {
                                        let email = p.get_str("accountEmail");
                                        let fallback = p
                                            .get_str("accountLabel")
                                            .or_else(|| p.get_str("name"))
                                            .unwrap_or("Account");
                                        format_account_handle(email, None, fallback)
                                    };
                                    p.set("accountLabel", Json::Str(label));
                                    p.set("hasNickname", Json::Bool(!clean.is_empty()));
                                }
                            }
                        }
                        snap.set("accounts", Json::Arr(state.engine.get_known_accounts()));
                        true
                    } else {
                        false
                    }
                };
                if updated {
                    let _ = publish_snapshot_sync(state, win);
                }
            }
            state.send_reply(win, id, true, json_obj! { "ok" => ok }, None);
        }

        #[cfg(not(uw_sparkle_lab))]
        "account:ping" => {
            let provider_type = args
                .get_str("providerType")
                .unwrap_or("")
                .trim()
                .to_string();
            let account_key = args
                .get_str("accountKey")
                .unwrap_or("")
                .trim()
                .to_string();
            let st = state.clone();
            let wh = win_handle.clone();
            std::thread::spawn(move || {
                let before_card = {
                    let guard = st.latest_snapshot.lock().unwrap();
                    guard.as_ref().and_then(|snap| {
                        snap.get("providers")
                            .and_then(|v| v.as_array())
                            .and_then(|arr| {
                                arr.iter()
                                    .find(|card| {
                                        let card_pt = card
                                            .get_str("providerType")
                                            .or_else(|| card.get_str("id"))
                                            .unwrap_or("");
                                        if card_pt != provider_type {
                                            return false;
                                        }
                                        match card
                                            .get_str("accountKey")
                                            .filter(|s| !s.is_empty())
                                        {
                                            Some(ak) => ak.eq_ignore_ascii_case(&account_key),
                                            None => {
                                                account_key.is_empty() || account_key == "default"
                                            }
                                        }
                                    })
                                    .cloned()
                            })
                    })
                };

                let (ping_result, updated_card) = st.engine.ping_account(
                    &provider_type,
                    &account_key,
                    before_card.as_ref(),
                );

                if let Some(mut card) = updated_card {
                    let now = now_ms();
                    if card.get_i64("fetchedAt").is_none() {
                        card.set("fetchedAt", Json::from(now));
                    }
                    let card_key = card
                        .get_str("accountKey")
                        .filter(|s| !s.is_empty())
                        .unwrap_or(account_key.as_str())
                        .to_string();
                    {
                        let mut guard = st.latest_snapshot.lock().unwrap();
                        if let Some(ref mut snap) = *guard {
                            if let Some(provs) =
                                snap.get_mut("providers").and_then(|v| v.as_array_mut())
                            {
                                let existing_idx = provs.iter().position(|p| {
                                    let pt = p
                                        .get_str("providerType")
                                        .or_else(|| p.get_str("id"))
                                        .unwrap_or("");
                                    if pt != provider_type {
                                        return false;
                                    }
                                    match p.get_str("accountKey").filter(|s| !s.is_empty()) {
                                        Some(ak) => {
                                            ak.eq_ignore_ascii_case(&account_key)
                                                || ak.eq_ignore_ascii_case(&card_key)
                                        }
                                        None => {
                                            account_key.is_empty() || account_key == "default"
                                        }
                                    }
                                });
                                if let Some(idx) = existing_idx {
                                    if let Some(prev_id) =
                                        provs[idx].get_str("id").map(|s| s.to_string())
                                    {
                                        card.set("id", Json::Str(prev_id));
                                    }
                                    if provs[idx].get_bool("isActiveAccount") == Some(true) {
                                        card.set("isActiveAccount", Json::Bool(true));
                                    }
                                    provs[idx] = card;
                                } else {
                                    provs.push(card);
                                }
                            }
                            snap.set("fetchedAt", Json::from(now));
                            snap.set("updatedAt", Json::from(now));
                        }
                    }
                    let _ = publish_snapshot(&st, &wh, None);
                } else if ping_result.get_bool("needsAuth") == Some(true) {
                    let _ = publish_snapshot(&st, &wh, None);
                }

                push_reply_async(&st, &wh, id, true, ping_result, None);
            });
        }

        #[cfg(not(uw_sparkle_lab))]
        "account:sign-in" => {
            let provider_type = args
                .get_str("providerType")
                .unwrap_or("")
                .trim()
                .to_string();
            {
                let mut in_flight = state.sign_in_in_flight.lock().unwrap();
                if let Some(ref active) = *in_flight {
                    state.send_reply(
                        win,
                        id,
                        true,
                        json_obj! {
                            "ok" => false,
                            "error" => format!("Sign-in for {} is already in progress.", active),
                            "cancelled" => false,
                        },
                        None,
                    );
                    return;
                }
                *in_flight = Some(provider_type.clone());
            }
            state.sign_in_cancel.store(false, Ordering::SeqCst);

            struct SignInFlightGuard(Arc<SharedState>);
            impl Drop for SignInFlightGuard {
                fn drop(&mut self) {
                    if let Ok(mut g) = self.0.sign_in_in_flight.lock() {
                        *g = None;
                    }
                }
            }

            let st = state.clone();
            let wh = win_handle.clone();
            std::thread::spawn(move || {
                let guard = SignInFlightGuard(st.clone());
                let vault = st.engine.session_vault.clone();
                let cancel = st.sign_in_cancel.clone();
                let st_cb = st.clone();
                let wh_cb = wh.clone();
                let pt_cb = provider_type.clone();

                let result = account_auth::sign_in_account(
                    &vault,
                    &provider_type,
                    &cancel,
                    move |status, message| {
                        push_event_async(
                            &st_cb,
                            &wh_cb,
                            "account:auth-state",
                            json_obj! {
                                "providerType" => pt_cb.as_str(),
                                "status" => status,
                                "message" => message,
                            },
                        );
                    },
                );
                drop(guard);

                match result {
                    Ok(record) => {
                        if let Some((next_cfg, true)) =
                            st.engine.register_signed_in_account(&record)
                        {
                            push_event_async(
                                &st,
                                &wh,
                                "config:updated",
                                renderer_config(&next_cfg),
                            );
                        }
                        let email = record.meta.email.clone();
                        let account_key = record.meta.account_key.clone();
                        let label = format_account_handle(
                            email.as_deref(),
                            record.meta.name.as_deref(),
                            &account_key,
                        );
                        push_event_async(
                            &st,
                            &wh,
                            "account:auth-state",
                            json_obj! {
                                "providerType" => provider_type.as_str(),
                                "status" => "done",
                                "message" => format!("Signed in {}", label),
                                "accountKey" => account_key.as_str(),
                                "email" => email.clone().map(Json::Str).unwrap_or(Json::Null),
                            },
                        );
                        let _ = publish_snapshot(&st, &wh, None);
                        run_subset_refresh(
                            &st,
                            &wh,
                            &[provider_type.clone()],
                            PollOpts {
                                force: true,
                                allow_cli_fallbacks: false,
                            },
                        );
                        push_reply_async(
                            &st,
                            &wh,
                            id,
                            true,
                            json_obj! {
                                "ok" => true,
                                "providerType" => provider_type,
                                "accountKey" => account_key,
                                "email" => email.map(Json::Str).unwrap_or(Json::Null),
                                "label" => label,
                            },
                            None,
                        );
                    }
                    Err(err) => {
                        let cancelled = cancel.load(Ordering::SeqCst)
                            || err.to_ascii_lowercase().contains("cancel");
                        push_event_async(
                            &st,
                            &wh,
                            "account:auth-state",
                            json_obj! {
                                "providerType" => provider_type.as_str(),
                                "status" => if cancelled { "cancelled" } else { "error" },
                                "message" => err.as_str(),
                            },
                        );
                        push_reply_async(
                            &st,
                            &wh,
                            id,
                            true,
                            json_obj! {
                                "ok" => false,
                                "error" => err,
                                "cancelled" => cancelled,
                            },
                            None,
                        );
                    }
                }
            });
        }

        #[cfg(not(uw_sparkle_lab))]
        "account:sign-in-cancel" => {
            state.sign_in_cancel.store(true, Ordering::SeqCst);
            state.send_reply(win, id, true, json_obj! { "ok" => true }, None);
        }

        "shell:open-external" => {
            let ok = args
                .as_str()
                .map(open_external_url)
                .unwrap_or(false);
            state.send_reply(win, id, true, Json::Bool(ok), None);
        }

        "config:update" => {
            let prev = state.engine.get_config();
            let next = update_config(&args, Some(&state.engine.config_path));
            apply_window_config(win, &next, Some(&prev));
            let rcfg = renderer_config(&next);
            state.send_event(win, "config:updated", rcfg.clone());

            if ui_poll_seconds(&next) != ui_poll_seconds(&prev) {
                let (lock, cvar) = &state.poll_wake;
                let mut g = lock.lock().unwrap();
                *g = g.wrapping_add(1);
                cvar.notify_all();
            }
            if ui_auto_check_updates(&next) != ui_auto_check_updates(&prev) {
                #[cfg(uw_sparkle)]
                crate::platform::macos::sparkle::set_automatic(ui_auto_check_updates(&next));
                let (lock, cvar) = &state.update_wake;
                let mut g = lock.lock().unwrap();
                *g = g.wrapping_add(1);
                cvar.notify_all();
            }
            if ui_alert_threshold(&next) != ui_alert_threshold(&prev) {
                let _ = state.alerts.lock().unwrap().collect(&[], 0);
                let (lock, cvar) = &state.poll_wake;
                let mut g = lock.lock().unwrap();
                *g = g.wrapping_add(1);
                cvar.notify_all();
            }

            let mut needs_full_poll = false;
            let mut enabled_ids: Vec<String> = Vec::new();
            let mut sub_changed = false;
            let mut disabled_ids: HashSet<String> = HashSet::new();

            if let Some(p_patch) = args.get("providers").and_then(|v| v.as_object()) {
                for (pid, pv) in p_patch {
                    if pv.get("enabled").is_some() || pv.get("token").is_some() {
                        if pv.get_bool("enabled") == Some(false) {
                            disabled_ids.insert(pid.clone());
                        } else if !enabled_ids.iter().any(|x| x == pid) {
                            enabled_ids.push(pid.clone());
                        }
                    }
                    if pv.has_key("subscription") {
                        sub_changed = true;
                    }
                }
            }
            if args.has_key("accountSubscriptions") {
                sub_changed = true;
            }
            let mut acp_changed = false;
            if let Some(acp_en) = args
                .get("acp")
                .and_then(|a| a.get("enabledAgents"))
                .and_then(|v| v.as_object())
            {
                if !acp_en.is_empty() {
                    needs_full_poll = true;
                    acp_changed = true;
                }
            }
            let ag_toggle_changed =
                ui_show_antigravity_claude_gpt(&next) != ui_show_antigravity_claude_gpt(&prev);

            if !disabled_ids.is_empty() {
                let mut guard = state.latest_snapshot.lock().unwrap();
                if let Some(ref mut snap) = *guard {
                    if let Some(provs) = snap.get_mut("providers").and_then(|v| v.as_array_mut()) {
                        provs.retain(|p| {
                            let pt = p
                                .get_str("providerType")
                                .or_else(|| p.get_str("id"))
                                .unwrap_or("");
                            !disabled_ids.contains(pt)
                        });
                    }
                }
            }
            if sub_changed {
                let mut guard = state.latest_snapshot.lock().unwrap();
                if let Some(ref mut snap) = *guard {
                    state.engine.reapply_subscriptions(snap, Some(&next), now_ms());
                }
            }
            if !disabled_ids.is_empty() || sub_changed || ag_toggle_changed || acp_changed {
                let _ = publish_snapshot_sync(state, win);
            }

            if !enabled_ids.is_empty() && !needs_full_poll {
                let has_snap = state.latest_snapshot.lock().unwrap().is_some();
                if has_snap {
                    // Fast targeted poll: fetch ONLY the newly-enabled provider(s) without waiting
                    // for unrelated providers or queueing behind an in-flight background poll.
                    let st = state.clone();
                    let wh = win_handle.clone();
                    std::thread::spawn(move || {
                        push_event_async(&st, &wh, "quota:loading", Json::Bool(true));
                        let new_cards = st.engine.poll_subset(&enabled_ids, PollOpts::default());
                        let id_set: HashSet<&str> =
                            enabled_ids.iter().map(|s| s.as_str()).collect();
                        {
                            let mut guard = st.latest_snapshot.lock().unwrap();
                            if let Some(ref mut snap) = *guard {
                                if let Some(provs) =
                                    snap.get_mut("providers").and_then(|v| v.as_array_mut())
                                {
                                    provs.retain(|p| {
                                        let pt = p
                                            .get_str("providerType")
                                            .or_else(|| p.get_str("id"))
                                            .unwrap_or("");
                                        !id_set.contains(pt)
                                    });
                                    provs.extend(new_cards);
                                }
                                snap.set("updatedAt", Json::from(now_ms()));
                            }
                        }
                        let _ = publish_snapshot(&st, &wh, None);
                        push_event_async(&st, &wh, "quota:loading", Json::Bool(false));
                    });
                } else {
                    needs_full_poll = true;
                }
            }

            if needs_full_poll {
                let st = state.clone();
                let wh = win_handle.clone();
                std::thread::spawn(move || {
                    let _ = run_poll(&st, &wh, PollOpts::default());
                });
            }

            state.send_reply(win, id, true, rcfg, None);
        }

        "window:toggle-pin" => {
            let cur = state.engine.get_config();
            let next_pinned = !ui_pinned(&cur);
            let next = update_config(
                &json_obj! { "ui" => json_obj! { "pinned" => next_pinned } },
                Some(&state.engine.config_path),
            );
            apply_window_config(win, &next, Some(&cur));
            let rcfg = renderer_config(&next);
            state.send_event(win, "config:updated", rcfg.clone());
            state.send_reply(win, id, true, rcfg, None);
        }

        "window:hide" => {
            win.borrow().hide();
            state.send_reply(win, id, true, Json::Null, None);
        }

        "window:snap-corner" => {
            let corner = args.as_str().unwrap_or("top-right");
            win.borrow().snap_to_corner(corner);
            state.send_reply(win, id, true, Json::Null, None);
        }

        #[cfg(windows)]
        "window:fit-height" if args.get_i64("footerHeight").is_some() => {
            let extra = args.get_i64("footerHeight").unwrap_or(0).clamp(0, 64);
            win.borrow().set_footer_height(extra as i32);
            state.send_reply(win, id, true, Json::Null, None);
        }
        "window:fit-height" => {
            let cfg = state.engine.get_config();
            let auto_fit_enabled = ui_auto_fit(&cfg);
            if let Some(h) = args.as_f64() {
                win.borrow()
                    .fit_to_height(h.ceil() as i32, false, false, auto_fit_enabled);
            } else if let Some(h) = args.get_f64("height") {
                #[cfg(windows)]
                if let Some(width) = args.get_i64("width") {
                    win.borrow().fit_view_width(width.clamp(240, 16384) as i32);
                }
                let auto = args.get_bool("auto").unwrap_or(false);
                let instant = args.get_bool("instant").unwrap_or(false);
                win.borrow()
                    .fit_to_height(h.ceil() as i32, auto, instant, auto_fit_enabled);
            }
            state.send_reply(win, id, true, Json::Null, None);
        }

        _ => {
            state.send_reply(
                win,
                id,
                false,
                Json::Null,
                Some(format!("Unknown IPC channel: {}", channel)),
            );
        }
    }
}

pub fn entry() {
    let args: Vec<String> = std::env::args().collect();

    // Hidden native self-updater atomic swap helper mode
    if let Some(pos) = args.iter().position(|a| a == "--apply-update") {
        let handoff = args.get(pos + 1).map(|s| s.as_str()).unwrap_or("");
        let code = run_apply_update_helper(handoff);
        std::process::exit(code);
    }

    // Hidden packaging helper: render the Glass Burn icon PNG at any resolution (`--render-icon <size> <out.png>`)
    if let Some(pos) = args.iter().position(|a| a == "--render-icon") {
        let size = args
            .get(pos + 1)
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(256)
            .clamp(16, 1024);
        let out_path = args.get(pos + 2).map(|s| s.as_str()).unwrap_or("icon.png");
        let rgba = crate::platform::icon::render_glass_burn_rgba("#70EBC0", size);
        let png = crate::platform::icon::encode_rgba_png(&rgba, size, size);
        let code = if fs::write(out_path, png).is_ok() { 0 } else { 1 };
        std::process::exit(code);
    }

    // CLI probe mode (`UsageWatch.exe --probe [--force] [--json]`)
    if args.iter().any(|a| a == "--probe") {
        attach_parent_console();
        let code = run_cli_probe(&args);
        std::process::exit(code);
    }

    #[cfg(all(uw_sparkle, not(uw_sparkle_lab)))]
    if std::env::current_exe()
        .is_ok_and(|path| crate::platform::unix::process::temporary_mac_copy(&path))
    {
        extern "C" {
            fn uw_offer_install();
        }
        unsafe { uw_offer_install() };
        return;
    }

    // Single-instance lock
    #[cfg(uw_sparkle_lab)]
    let single_instance_name = "UsageWatchSparkleLab";
    #[cfg(not(uw_sparkle_lab))]
    let single_instance_name = "Local\\UsageWatchSingleInstance";
    let _single_instance = match acquire_single_instance_lock(single_instance_name) {
        Some(guard) => guard,
        None => {
            #[cfg(windows)]
            let _ = notify_existing_instance(crate::platform::window::WINDOW_CLASS_NAME, WM_APP_ACTIVATE);
            #[cfg(not(windows))]
            let _ = notify_existing_instance(single_instance_name, WM_APP_ACTIVATE);
            return;
        }
    };

    let fresh_install = !default_config_path().exists();
    let engine = Arc::new(QuotaEngine::new(true));
    let win_handle = Arc::new(UiWindowHandle);

    // Updater callback emits `updater:state` to renderer on UI thread (only when visible) and logs transitions
    let updater_hwnd = Arc::new(AtomicI64::new(0));
    let is_visible_flag = Arc::new(AtomicBool::new(false));
    let ui_dirty_flag = Arc::new(AtomicBool::new(false));
    let updater_wh = win_handle.clone();
    let updater_hwnd_cb = updater_hwnd.clone();
    let updater_vis_cb = is_visible_flag.clone();
    let updater_dirty_cb = ui_dirty_flag.clone();
    let last_updater_status = Arc::new(Mutex::new(String::new()));
    let analytics = Arc::new(crate::core::analytics::Analytics::new());
    analytics.capture_panics();
    if fresh_install {
        analytics.enable_default();
    }
    let update_metrics = analytics.clone();
    let updater = Arc::new(AppUpdater::new(
        app_version().to_string(),
        app_repo().to_string(),
        Arc::new(move |st_json| {
            if let Some(st_str) = st_json.get_str("status") {
                let mut last = last_updater_status.lock().unwrap();
                if *last != st_str {
                    update_metrics.update(&last, st_str);
                    #[cfg(uw_sparkle_lab)]
                    if st_str == "error" {
                        log_event("sparkle-error", json_obj! {
                            "reason" => st_json.get_str("error").unwrap_or("Unknown update error")
                        });
                    }
                    *last = st_str.to_string();
                    let ver = st_json.get_str("latestVersion").unwrap_or("");
                    log_event(
                        "updater",
                        json_obj! { "status" => st_str, "version" => ver },
                    );
                }
            }
            if !updater_vis_cb.load(Ordering::Acquire) {
                updater_dirty_cb.store(true, Ordering::Release);
                return;
            }
            let h = updater_hwnd_cb.load(Ordering::Acquire) as isize;
            if h != 0 {
                let wh = updater_wh.clone();
                post_ui_task(h, move || {
                    wh.with_window(|w| {
                        let msg = json_obj! {
                            "type" => "event",
                            "channel" => "updater:state",
                            "data" => st_json,
                        };
                        w.borrow().post_web_json(&msg);
                    });
                });
            }
        }),
    ));

    let state = Arc::new(SharedState {
        unlocks: Mutex::default(),
        analytics,
        engine: engine.clone(),
        updater: updater.clone(),
        alerts: Mutex::new(QuotaAlerts::new()),
        latest_snapshot: Mutex::new(None),
        latest_activity: Mutex::new(Json::object()),
        last_activity_json: Mutex::new(String::new()),
        last_snapshot_fp: Mutex::new((String::new(), 0)),
        last_tray_appearance: Mutex::new(("", String::new())),
        prev_working_counts: Mutex::new(HashMap::new()),
        prev_ag_active_accounts: Mutex::new(HashSet::new()),
        pending_post_work_providers: Mutex::new(HashSet::new()),
        last_post_work_refresh: Mutex::new(HashMap::new()),
        deferred_account_providers: Mutex::new(HashSet::new()),
        hwnd: AtomicI64::new(0),
        is_visible: is_visible_flag,
        ui_dirty: ui_dirty_flag,
        did_initial_ready: AtomicBool::new(false),
        any_working: AtomicBool::new(false),
        activity_hint_deadline: AtomicI64::new(0),
        last_poll_at: AtomicI64::new(0),
        is_quitting: AtomicBool::new(false),
        reset_index: Mutex::new(crate::core::reset_index::load()),
        reset_poll_lock: Mutex::new(()),
        poll_in_flight: AtomicBool::new(false),
        quit_reason: Mutex::new("system"),
        last_renderer_recovery: AtomicI64::new(0),
        poll_wake: (Mutex::new(0), Condvar::new()),
        update_wake: (Mutex::new(0), Condvar::new()),
        activity_wake: (Mutex::new(0), Condvar::new()),
        reset_wake: (Mutex::new(0), Condvar::new()),
        post_work_gen: AtomicU64::new(0),
        account_watcher: Mutex::new(AccountWatcher::new(None)),
        sign_in_cancel: Arc::new(AtomicBool::new(false)),
        sign_in_in_flight: Mutex::new(None),
    });

    let cfg = engine.get_config();
    let saved_bounds = cfg
        .get("ui")
        .and_then(|u| u.get("bounds"))
        .and_then(DipRect::from_json);
    let initial_bounds = get_window_bounds_for_config(saved_bounds);
    let pinned = ui_pinned(&cfg);
    let opacity = ui_opacity(&cfg);
    let is_light = ui_theme(&cfg) == "light";
    let devtools = std::env::var("USAGE_WATCH_DEVTOOLS").ok().as_deref() == Some("1");

    // Wire window callbacks
    let cb_state_wv = state.clone();
    let cb_wh_wv = win_handle.clone();
    let on_webview_event = Box::new(move |ev: WebViewEvent| match ev {
        #[cfg(windows)]
        WebViewEvent::StartupFailed => {
            show_error_box("Usage Watch", crate::win32::webview::RUNTIME_HELP);
            cb_wh_wv.with_window(|w| w.borrow().quit());
        }
        WebViewEvent::Ready => {
            let is_first_ready = !cb_state_wv.did_initial_ready.swap(true, Ordering::AcqRel);
            if is_first_ready {
                cb_wh_wv.with_window(|w| {
                    let cfg_now = cb_state_wv.engine.get_config();
                    w.borrow().set_always_on_top(ui_pinned(&cfg_now));
                    w.borrow().show_and_focus();
                });
                #[cfg(uw_sparkle)]
                crate::platform::macos::sparkle::start(
                    cb_state_wv.updater.clone(),
                    ui_auto_check_updates(&cb_state_wv.engine.get_config()),
                );
                let _ = cb_state_wv.updater.confirm_startup();
                // Refresh a stale login path after the user moves the app to Applications.
                if !cfg!(any(debug_assertions, uw_sparkle_lab))
                    && ui_launch_at_login(&cb_state_wv.engine.get_config())
                {
                    if let Ok(exe) = std::env::current_exe() {
                        let _ = set_launch_at_login(true, &exe);
                    }
                }
                log_event(
                    "window-ready",
                    json_obj! { "version" => app_version() },
                );
            } else {
                // Lazy WebView2 recreation after idle-hidden teardown: hydrate immediately
                // from cached state (frontend also pulls `app:get-state`, and pushing cached
                // snapshot/activity here guarantees zero delay without triggering a live poll).
                *cb_state_wv.last_snapshot_fp.lock().unwrap() = (String::new(), 0);
                cb_state_wv.ui_dirty.store(false, Ordering::Release);
                cb_wh_wv.with_window(|w| {
                    let cfg_now = cb_state_wv.engine.get_config();
                    cb_state_wv.send_event(w, "config:updated", renderer_config(&cfg_now));
                    let _ = publish_snapshot_sync(&cb_state_wv, w);
                    let act = cb_state_wv.latest_activity.lock().unwrap().clone();
                    cb_state_wv.send_event(w, "activity:update", act);
                    cb_state_wv.send_event(w, "updater:state", cb_state_wv.updater.get_state());
                });
            }
        }
        WebViewEvent::Invoke { id, channel, args } => {
            cb_wh_wv.with_window(|w| {
                handle_invoke(&cb_state_wv, &cb_wh_wv, w, id, channel, args);
            });
        }
        WebViewEvent::StartDrag => {
            cb_wh_wv.with_window(|w| w.borrow().start_drag());
        }
        WebViewEvent::StartResize(edge) => {
            cb_wh_wv.with_window(|w| w.borrow().start_resize(&edge));
        }
        WebViewEvent::ProcessFailed(kind) => {
            if cb_state_wv.is_quitting.load(Ordering::Acquire) {
                return;
            }
            let now = now_ms();
            let prev = cb_state_wv.last_renderer_recovery.load(Ordering::Acquire);
            log_event("renderer-exit", json_obj! { "kind" => kind as i64 });
            // BrowserProcessExited invalidates the controller. Recreate it outside
            // the WebView2 callback, even if a renderer was recently reloaded.
            #[cfg(windows)]
            if kind == 0 {
                let wh = cb_wh_wv.clone();
                cb_state_wv.post_ui(move || {
                    wh.with_window(|w| w.borrow().recreate_webview());
                });
                return;
            }
            if now - prev >= RENDERER_RECOVERY_COOLDOWN_MS {
                cb_state_wv
                    .last_renderer_recovery
                    .store(now, Ordering::Release);
                cb_wh_wv.with_window(|w| w.borrow().reload_webview());
            }
        }
    });

    let cb_state_tray = state.clone();
    let cb_wh_tray = win_handle.clone();
    let on_tray_command = Box::new(move |cmd: TrayCommand| match cmd {
        TrayCommand::ToggleWindow => {
            cb_wh_tray.with_window(|w| {
                if w.borrow().is_visible() {
                    w.borrow().hide();
                } else {
                    w.borrow().show_and_focus();
                }
            });
        }
        TrayCommand::TogglePin => {
            let cur = cb_state_tray.engine.get_config();
            let next_pinned = !ui_pinned(&cur);
            let next = update_config(
                &json_obj! { "ui" => json_obj! { "pinned" => next_pinned } },
                Some(&cb_state_tray.engine.config_path),
            );
            cb_wh_tray.with_window(|w| {
                apply_window_config(w, &next, Some(&cur));
                cb_state_tray.send_event(w, "config:updated", renderer_config(&next));
            });
        }
        TrayCommand::SnapCorner(corner) => {
            cb_wh_tray.with_window(|w| w.borrow().snap_to_corner(corner));
        }
        #[cfg(uw_sparkle_lab)]
        TrayCommand::RefreshNow | TrayCommand::DiscoverAcp => {}
        #[cfg(not(uw_sparkle_lab))]
        TrayCommand::RefreshNow => {
            let st = cb_state_tray.clone();
            let wh = cb_wh_tray.clone();
            let st_r = cb_state_tray.clone();
            let wh_r = cb_wh_tray.clone();
            std::thread::spawn(move || {
                let _ = poll_reset_index_now(&st_r, &wh_r, 15_000);
            });
            std::thread::spawn(move || {
                let _ = run_poll(
                    &st,
                    &wh,
                    PollOpts {
                        force: true,
                        allow_cli_fallbacks: true,
                    },
                );
            });
        }
        #[cfg(not(uw_sparkle_lab))]
        TrayCommand::DiscoverAcp => {
            let st = cb_state_tray.clone();
            let wh = cb_wh_tray.clone();
            std::thread::spawn(move || {
                let disc = st.engine.discover_acp(true);
                push_event_async(&st, &wh, "acp:updated", disc);
                let _ = run_poll(
                    &st,
                    &wh,
                    PollOpts {
                        force: true,
                        allow_cli_fallbacks: false,
                    },
                );
            });
        }
        #[cfg(uw_sparkle)]
        TrayCommand::CheckUpdates | TrayCommand::UpdateAction => {
            crate::platform::macos::sparkle::check();
        }
        #[cfg(not(uw_sparkle))]
        TrayCommand::UpdateAction => {
            cb_wh_tray.with_window(|w| w.borrow().show_and_focus());
            let u = cb_state_tray.updater.get_state();
            if u.get_bool("canAutoUpdate") == Some(true) {
                trigger_install_update(&cb_state_tray, &cb_wh_tray, None);
            } else if let Some(url) = u.get_str("releaseUrl").filter(|s| !s.is_empty()) {
                let _ = open_external_url(url);
            }
        }
        #[cfg(not(uw_sparkle))]
        TrayCommand::CheckUpdates => {
            let st = cb_state_tray.clone();
            std::thread::spawn(move || {
                let _ = st.updater.check_for_updates();
            });
        }
        TrayCommand::Quit => {
            *cb_state_tray.quit_reason.lock().unwrap() = "tray";
            cb_state_tray.is_quitting.store(true, Ordering::Release);
            cb_wh_tray.with_window(|w| w.borrow().quit());
        }
    });

    let cb_wh_balloon = win_handle.clone();
    let on_balloon_click = Box::new(move || {
        cb_wh_balloon.with_window(|w| w.borrow().show_and_focus());
    });

    let cfg_path_bounds = default_config_path();
    let last_saved_bounds: Mutex<Option<DipRect>> = Mutex::new(saved_bounds);
    let on_bounds_changed = Box::new(move |rect: DipRect| {
        let mut prev = last_saved_bounds.lock().unwrap();
        if *prev == Some(rect) {
            return;
        }
        *prev = Some(rect);
        drop(prev);
        let _ = update_config(
            &json_obj! { "ui" => json_obj! { "bounds" => rect.to_json() } },
            Some(&cfg_path_bounds),
        );
    });

    let cb_state_vis = state.clone();
    let cb_wh_vis = win_handle.clone();
    let on_visibility_changed = Box::new(move |visible: bool| {
        let prev_visible = cb_state_vis.is_visible.swap(visible, Ordering::AcqRel);
        if cfg!(uw_sparkle_lab) {
            return;
        }
        if visible {
            let st_hint = cb_state_vis.clone();
            cb_state_vis.engine.start_activity_watchers(Arc::new(move || {
                let now = now_ms();
                // Start a single coalesced >=500ms window if one isn't already armed.
                let _ = st_hint.activity_hint_deadline.compare_exchange(
                    0,
                    now + ACTIVITY_HINT_DEBOUNCE_MS,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
                let (lock, cvar) = &st_hint.activity_wake;
                let mut g = lock.lock().unwrap();
                *g = g.wrapping_add(1);
                cvar.notify_all();
            }));
            // Wake activity loop for an immediate catch-up sweep
            {
                let (lock, cvar) = &cb_state_vis.activity_wake;
                let mut g = lock.lock().unwrap();
                *g = g.wrapping_add(1);
                cvar.notify_all();
            }
            // Wake periodic quota poll loop out of hidden hibernation
            {
                let (lock, cvar) = &cb_state_vis.poll_wake;
                let mut g = lock.lock().unwrap();
                *g = g.wrapping_add(1);
                cvar.notify_all();
            }
            // Flush any cached UI state accumulated while hidden
            if cb_state_vis.ui_dirty.swap(false, Ordering::AcqRel) {
                *cb_state_vis.last_snapshot_fp.lock().unwrap() = (String::new(), 0);
                let st_flush = cb_state_vis.clone();
                let wh_flush = cb_wh_vis.clone();
                cb_state_vis.post_ui(move || {
                    wh_flush.with_window(|w| {
                        let _ = publish_snapshot_sync(&st_flush, w);
                        let act = st_flush.latest_activity.lock().unwrap().clone();
                        st_flush.send_event(w, "activity:update", act);
                        st_flush.send_event(w, "reset:index", st_flush.reset_index.lock().unwrap().clone());
                        st_flush.send_event(w, "updater:state", st_flush.updater.get_state());
                    });
                });
            }
            // Run deferred account-watcher refreshes or a stale catch-up poll
            if !prev_visible {
                let deferred: Vec<String> = cb_state_vis
                    .deferred_account_providers
                    .lock()
                    .unwrap()
                    .drain()
                    .collect();
                if !deferred.is_empty() {
                    let st = cb_state_vis.clone();
                    let wh = cb_wh_vis.clone();
                    std::thread::spawn(move || {
                        run_subset_refresh(
                            &st,
                            &wh,
                            &deferred,
                            PollOpts {
                                force: true,
                                allow_cli_fallbacks: false,
                            },
                        );
                    });
                } else {
                    let last_poll = cb_state_vis.last_poll_at.load(Ordering::Acquire);
                    let poll_ms =
                        (ui_poll_seconds(&cb_state_vis.engine.get_config()).max(15) * 1000) as i64;
                    if last_poll > 0 && (now_ms() - last_poll) >= poll_ms {
                        let st = cb_state_vis.clone();
                        let wh = cb_wh_vis.clone();
                        std::thread::spawn(move || {
                            let _ = run_poll(&st, &wh, PollOpts::default());
                        });
                    }
                }
            }
        } else {
            if !cb_state_vis.is_quitting.load(Ordering::Acquire) {
                log_event("hidden", Json::object());
            }
            cb_state_vis.activity_hint_deadline.store(0, Ordering::Release);
            cb_state_vis.engine.stop_activity_watchers();
            // Wake poll loop so it immediately enters hidden hibernation
            {
                let (lock, cvar) = &cb_state_vis.poll_wake;
                let mut g = lock.lock().unwrap();
                *g = g.wrapping_add(1);
                cvar.notify_all();
            }
            trim_working_set();
        }
    });

    let cb_state_menu = state.clone();
    let cb_wh_menu = win_handle.clone();
    let on_query_tray_state = Box::new(move || {
        let mut visible = cb_state_menu.is_visible.load(Ordering::Acquire);
        cb_wh_menu.with_window(|w| {
            visible = w.borrow().is_visible();
        });
        let cfg_now = cb_state_menu.engine.get_config();
        let u = cb_state_menu.updater.get_state();
        TrayMenuState {
            window_visible: visible,
            pinned: ui_pinned(&cfg_now),
            updater_status: u.get_str("status").unwrap_or("idle").to_string(),
            latest_version: u.get_str("latestVersion").map(|s| s.to_string()),
            can_auto_update: u.get_bool("canAutoUpdate").unwrap_or(false),
            release_url: u.get_str("releaseUrl").unwrap_or("").to_string(),
        }
    });

    let cb_state_quit = state.clone();
    let on_before_quit = Box::new(move || {
        let reason = *cb_state_quit.quit_reason.lock().unwrap();
        log_event("quitting", json_obj! { "reason" => reason });
        cb_state_quit.is_quitting.store(true, Ordering::Release);
        cb_state_quit.sign_in_cancel.store(true, Ordering::SeqCst);
        cb_state_quit.engine.stop_activity_watchers();
        cb_state_quit.account_watcher.lock().unwrap().dispose();
        cb_state_quit.engine.flush_caches();
        let _ = cb_state_quit.updater.cancel_download();
        for pair in [
            &cb_state_quit.poll_wake,
            &cb_state_quit.update_wake,
            &cb_state_quit.activity_wake,
            &cb_state_quit.reset_wake,
        ] {
            let mut g = pair.0.lock().unwrap();
            *g = g.wrapping_add(1);
            pair.1.notify_all();
        }
    });

    let callbacks = WindowCallbacks {
        on_webview_event,
        on_tray_command,
        on_balloon_click,
        on_bounds_changed,
        on_visibility_changed,
        on_query_tray_state,
        on_before_quit,
    };

    let window = match AppWindow::create(
        initial_bounds,
        pinned,
        opacity,
        is_light,
        devtools,
        callbacks,
    ) {
        Ok(w) => w,
        Err(err) => {
            log_event("startup-error", json_obj! { "error" => err.clone() });
            show_error_box("Usage Watch", &format!("Failed to start Usage Watch:\n\n{}", err));
            return;
        }
    };

    let hwnd = window.borrow().hwnd();
    state.hwnd.store(hwnd as i64, Ordering::Release);
    updater_hwnd.store(hwnd as i64, Ordering::Release);
    win_handle.set(window.clone());

    #[cfg(not(windows))]
    {
        let st_act = state.clone();
        let wh_act = win_handle.clone();
        crate::platform::process::register_activate_callback(Arc::new(move || {
            let wh_ui = wh_act.clone();
            st_act.post_ui(move || {
                wh_ui.with_window(|w| w.borrow().show_and_focus());
            });
        }));
    }

    // Public announcements continue independently of account polling and tray visibility.
    #[cfg(not(uw_sparkle_lab))]
    {
        let st = state.clone();
        let wh = win_handle.clone();
        std::thread::spawn(move || {
            while !st.is_quitting.load(Ordering::Acquire) {
                let now = now_ms();
                let next_check = {
                    let guard = st.reset_index.lock().unwrap();
                    crate::core::reset_index::effective_next_check(&guard, now)
                };
                let wait = next_check.saturating_sub(now);
                if wait > 0 {
                    // Recheck the wall clock after sleep/hibernation, waking immediately on quit.
                    let (lock, cvar) = &st.reset_wake;
                    let g = lock.lock().unwrap();
                    let _ = cvar.wait_timeout(g, Duration::from_millis(wait.min(30_000) as u64));
                    continue;
                }
                let _ = poll_reset_index_now(&st, &wh, 0);
            }
        });
    }

    // Initial quota poll on background thread
    #[cfg(not(uw_sparkle_lab))]
    {
        let st = state.clone();
        let wh = win_handle.clone();
        std::thread::spawn(move || {
            let _ = run_poll(&st, &wh, PollOpts::default());
        });
    }

    // A one-shot preview never touches the account registry or scheduled deadlines.
    if args.iter().any(|arg| arg == "--test-reset") {
        let st = state.clone();
        let wh = win_handle.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(8));
            for _ in 0..30 {
                let snapshot = st.latest_snapshot.lock().unwrap().clone();
                if let Some(raw) = snapshot.filter(|_| st.is_visible.load(Ordering::Acquire)) {
                    let visible = st.engine.visible_snapshot(&raw, Some(&st.engine.get_config()));
                    if let Some(provider) = visible.get("providers").and_then(Json::as_array).and_then(|ps| ps.first()) {
                        let mut preview = refill_event(provider, &json_obj! { "windowSeconds" => 18000 });
                        preview.set("unlocked", Json::from(true));
                        preview.set("account", Json::from("Preview"));
                        notify_refill(&st, &wh, vec![preview], true);
                        return;
                    }
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        });
    }

    // Periodic quota poll loop:
    // - Visible: polls every `pollSeconds` (min 15s).
    // - Hidden with alerts off (`alertThreshold == 0`, default): parks on Condvar until shown (0% CPU/disk/net).
    // - Hidden with alerts on: throttles to >= 5 min (`HIDDEN_ALERT_POLL_MIN_SECS`).
    #[cfg(not(uw_sparkle_lab))]
    {
        let st = state.clone();
        let wh = win_handle.clone();
        std::thread::spawn(move || {
            loop {
                if st.is_quitting.load(Ordering::Acquire) {
                    break;
                }
                let cfg = st.engine.get_config();
                let (lock, cvar) = &st.poll_wake;
                let g = lock.lock().unwrap();
                // Read after acquiring the wake lock so a show event cannot be lost before wait.
                if st.is_quitting.load(Ordering::Acquire) {
                    break;
                }
                let visible = st.is_visible.load(Ordering::Acquire);
                let gen = *g;
                if !visible && ui_alert_threshold(&cfg) == 0 {
                    // Complete hibernation while hidden and alerts are disabled.
                    drop(cvar.wait(g).unwrap());
                    continue;
                }
                let base_secs = ui_poll_seconds(&cfg).max(15);
                let wait_secs = if visible {
                    base_secs
                } else {
                    base_secs.max(HIDDEN_ALERT_POLL_MIN_SECS)
                };
                let (g2, res) = cvar.wait_timeout(g, Duration::from_secs(wait_secs)).unwrap();
                if st.is_quitting.load(Ordering::Acquire) {
                    break;
                }
                if res.timed_out() && *g2 == gen {
                    drop(g2);
                    let _ = run_poll(&st, &wh, PollOpts::default());
                }
            }
        });
    }

    // Adaptive activity poll loop:
    // - Hidden: parks on Condvar (0% CPU).
    // - Visible: 4s when idle, 2s when a tool is working; coalesces FS watcher hints to >=500ms
    //   and re-polls ONLY the hinted provider(s) with ZERO extra thread spawns!
    #[cfg(not(uw_sparkle_lab))]
    {
        let st = state.clone();
        let wh = win_handle.clone();
        std::thread::spawn(move || {
            loop {
                if st.is_quitting.load(Ordering::Acquire) {
                    break;
                }
                let (lock, cvar) = &st.activity_wake;
                let g = lock.lock().unwrap();
                // Read after acquiring the wake lock so a show event cannot be lost before wait.
                if st.is_quitting.load(Ordering::Acquire) {
                    break;
                }
                let visible = st.is_visible.load(Ordering::Acquire);
                if !visible {
                    drop(cvar.wait(g));
                    continue;
                }

                let hint_dl = st.activity_hint_deadline.load(Ordering::Acquire);
                if hint_dl > 0 {
                    let rem = hint_dl - now_ms();
                    if rem > 0 {
                        let _ = cvar.wait_timeout(g, Duration::from_millis(rem as u64));
                        continue;
                    }
                    drop(g);
                    st.activity_hint_deadline.store(0, Ordering::Release);
                    if st.is_quitting.load(Ordering::Acquire) {
                        break;
                    }
                    if st.is_visible.load(Ordering::Acquire) {
                        run_activity_poll(&st, &wh, true);
                    }
                    continue;
                }

                let interval_ms = if st.any_working.load(Ordering::Acquire) {
                    ACTIVITY_POLL_ACTIVE_MS
                } else {
                    ACTIVITY_POLL_IDLE_MS
                };
                let (_g2, wait_res) = cvar
                    .wait_timeout(g, Duration::from_millis(interval_ms))
                    .unwrap();
                drop(_g2);
                if st.is_quitting.load(Ordering::Acquire) {
                    break;
                }
                // If woken early by an FS hint, loop back to wait out the 500ms coalesce window.
                if !wait_res.timed_out()
                    && st.activity_hint_deadline.load(Ordering::Acquire) > 0
                {
                    continue;
                }
                if st.is_visible.load(Ordering::Acquire) {
                    run_activity_poll(&st, &wh, false);
                }
            }
        });
    }

    // Sparkle owns scheduling in bundled Mac builds.
    #[cfg(not(uw_sparkle))]
    {
        let st = state.clone();
        std::thread::spawn(move || {
            let mut first = true;
            loop {
                if st.is_quitting.load(Ordering::Acquire) {
                    break;
                }
                let enabled = ui_auto_check_updates(&st.engine.get_config());
                let wait_ms = if !enabled {
                    UPDATE_INTERVAL_MS
                } else if first {
                    UPDATE_STARTUP_DELAY_MS
                } else {
                    UPDATE_INTERVAL_MS
                };
                let (lock, cvar) = &st.update_wake;
                let g = lock.lock().unwrap();
                let (_g2, res) = cvar.wait_timeout(g, Duration::from_millis(wait_ms)).unwrap();
                if st.is_quitting.load(Ordering::Acquire) {
                    break;
                }
                if res.timed_out() && ui_auto_check_updates(&st.engine.get_config()) {
                    first = false;
                    let _ = st.updater.check_for_updates();
                } else if !res.timed_out() {
                    first = true;
                }
            }
        });
    }

    // Account file watcher -> targeted provider refresh on local account switch (deferred when hidden)
    #[cfg(not(uw_sparkle_lab))]
    {
        let st = state.clone();
        let wh = win_handle.clone();
        state
            .account_watcher
            .lock()
            .unwrap()
            .start(Arc::new(move |reason| {
                if st.is_quitting.load(Ordering::Acquire) {
                    return;
                }
                let targets = providers_for_watch_reason(reason);
                if targets.is_empty() {
                    return;
                }
                if !st.is_visible.load(Ordering::Acquire) {
                    let mut deferred = st.deferred_account_providers.lock().unwrap();
                    deferred.extend(targets);
                    return;
                }
                let st2 = st.clone();
                let wh2 = wh.clone();
                std::thread::spawn(move || {
                    run_subset_refresh(
                        &st2,
                        &wh2,
                        &targets,
                        PollOpts {
                            force: true,
                            allow_cli_fallbacks: false,
                        },
                    );
                });
            }));
    }

    // Run native UI event loop until quit
    window.borrow().run_message_loop();
    win_handle.clear();
    #[cfg(target_os = "linux")]
    if *state.quit_reason.lock().unwrap() == "update" {
        // GTK and the application's shutdown callbacks have finished. Detached
        // provider workers may still be using native libraries. Avoid racing
        // their process-wide exit handlers during the updater handoff.
        extern "C" {
            fn _exit(status: i32) -> !;
        }
        unsafe { _exit(0) }
    }
}
