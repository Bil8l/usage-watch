//! On-Demand Minimal Ping ("Send Request") & Dual Post-Ping 5h Timer Verification.
//!
//! Allows the user to trigger a minimal 1-token request for any specific account on
//! rolling 5-hour window providers (`codex`, `claude`, `antigravity`) without logging out
//! or disturbing the active CLI/IDE session, then verifies via live usage polling whether
//! the provider's 5-hour countdown timer actually started.

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::core::account_auth::{
    ensure_fresh_token, find_cli_binary, parse_claude_credentials_json, parse_codex_auth_json,
    writeback_auth_file_if_matching, AuthError, WritebackOutcome,
};
use crate::core::session_vault::{SessionRecord, SessionVault};
use crate::json::Json;
use crate::json_obj;
use crate::platform::crypto::random_uuid_v4;
use crate::platform::http::{json_request, request, HttpRequest, HttpResponse};
use crate::platform::process::spawn_in_job;
use crate::time::{format_duration_ms, format_iso_utc, now_ms, to_timestamp_ms_json};
use crate::utils::{read_json_safe, write_json_safe};

const PING_COOLDOWN_MS: i64 = 10_000;
const PENDING_DELAY_COOLDOWN_MS: i64 = 60_000;
const MAX_FIVE_HOUR_REMAINING_MS: i64 = 18_900_000; // 5h 15m tolerance
const CLI_PING_TIMEOUT_MS: u64 = 25_000;
const POST_PING_POLL_DELAYS_MS: [u64; 3] = [0, 1500, 3000];
const CLOUDCODE_HOST: &str = "daily-cloudcode-pa.googleapis.com";

static PING_COOLDOWN_MAP: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();

pub fn supports_ping(provider_type: &str) -> bool {
    matches!(provider_type, "codex" | "claude" | "antigravity")
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimerProbe {
    pub bucket_id: Option<String>,
    pub reset_at_ms: Option<i64>,
    pub remaining_pct: Option<f64>,
    pub timer_active: bool,
}

impl TimerProbe {
    pub fn to_json(&self) -> Json {
        let reset_at_iso = self.reset_at_ms.map(format_iso_utc);
        json_obj! {
            "bucketId" => self.bucket_id.clone(),
            "resetAt" => reset_at_iso,
            "resetAtMs" => self.reset_at_ms,
            "remainingPct" => self.remaining_pct,
            "timerActive" => self.timer_active,
        }
    }
}

fn is_weekly_like(id_lower: &str, label_lower: &str) -> bool {
    id_lower.contains("weekly")
        || id_lower.contains("week")
        || id_lower.contains("7d")
        || label_lower.contains("weekly")
}

fn score_five_hour_bucket(bucket: &Json) -> u8 {
    let id = bucket.get_str("id").unwrap_or("").trim().to_ascii_lowercase();
    let label = bucket
        .get_str("label")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let win_sec = bucket.get_f64("windowSeconds").map(|v| v.round() as i64);

    if is_weekly_like(&id, &label) {
        return 0;
    }
    if matches!(id.as_str(), "codex-primary" | "claude-5h" | "gemini-5h") {
        // Guard against Codex cards whose primary_window is weekly-only.
        if let Some(ws) = win_sec {
            if ws > 21_600 {
                return 0;
            }
        }
        return 3;
    }
    if win_sec.is_some_and(|ws| (17_400..=18_600).contains(&ws)) {
        return 2;
    }
    if id.contains("5h") || label.contains("5h") || label.contains("five hour") {
        return 1;
    }
    0
}

/// Extracts the 5-hour rolling window timer probe from a normalized provider card.
pub fn extract_timer_probe(card: &Json, now: i64) -> TimerProbe {
    let Some(sections) = card.get("sections").and_then(Json::as_array) else {
        return TimerProbe::default();
    };

    let mut best: Option<(u8, &Json)> = None;
    for sec in sections {
        let Some(buckets) = sec.get("buckets").and_then(Json::as_array) else {
            continue;
        };
        for bucket in buckets {
            let score = score_five_hour_bucket(bucket);
            if score == 0 {
                continue;
            }
            if best.map_or(true, |(best_score, _)| score > best_score) {
                best = Some((score, bucket));
            }
        }
    }

    let Some((_, bucket)) = best else {
        return TimerProbe::default();
    };

    let bucket_id = bucket
        .get_str("id")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let reset_at_ms = bucket.get("resetAt").and_then(to_timestamp_ms_json);
    let remaining_pct = bucket.get_f64("remainingPct");
    let pending_sync = bucket.get_bool("pendingSync") == Some(true);
    let timer_active = reset_at_ms
        .is_some_and(|t| t > now && (t - now) <= MAX_FIVE_HOUR_REMAINING_MS)
        && !pending_sync;

    TimerProbe {
        bucket_id,
        reset_at_ms,
        remaining_pct,
        timer_active,
    }
}

fn is_future_five_hour_reset(t: i64, now: i64) -> bool {
    t > now && t - now <= MAX_FIVE_HOUR_REMAINING_MS
}

fn is_exhausted_pct(rem: Option<f64>) -> bool {
    rem.is_some_and(|v| v.is_finite() && (v <= 0.0 || v.round() <= 0.0))
}

/// A live card with a 5h bucket whose reset is missing or already past explicitly shows
/// that no timer is running, which overrides any persisted `last_ping` snapshot.
fn card_shows_reset_window(before: &TimerProbe, now: i64) -> bool {
    before.bucket_id.is_some() && before.reset_at_ms.map_or(true, |t| t <= now)
}

/// Returns the active 5h timer already running for this account, if any, based on the
/// live `before` probe (including carried/cached `pendingSync` readings with an unexpired
/// future reset or exhausted 0% balance) or the persisted `last_ping.after` snapshot.
fn active_five_hour_timer(
    vault: &SessionVault,
    provider_type: &str,
    account_key: &str,
    before: &TimerProbe,
    now: i64,
) -> Option<TimerProbe> {
    if before.timer_active {
        return Some(before.clone());
    }
    if before
        .reset_at_ms
        .is_some_and(|t| is_future_five_hour_reset(t, now))
    {
        return Some(TimerProbe {
            timer_active: true,
            ..before.clone()
        });
    }
    if is_exhausted_pct(before.remaining_pct) && before.reset_at_ms.map_or(true, |t| t > now) {
        return Some(TimerProbe {
            timer_active: true,
            ..before.clone()
        });
    }
    if card_shows_reset_window(before, now) {
        return None;
    }
    let meta = vault.get_meta(provider_type, account_key)?;
    let after = meta.last_ping?.get("after")?.clone();
    let reset_at_ms = after
        .get("resetAtMs")
        .and_then(to_timestamp_ms_json)
        .or_else(|| after.get("resetAt").and_then(to_timestamp_ms_json))?;
    if !is_future_five_hour_reset(reset_at_ms, now) {
        return None;
    }
    Some(TimerProbe {
        bucket_id: after.get_str("bucketId").map(String::from),
        reset_at_ms: Some(reset_at_ms),
        remaining_pct: after.get_f64("remainingPct"),
        timer_active: true,
    })
}

#[derive(Clone, Debug)]
struct PingSendOutcome {
    method: &'static str,
    request_sent: bool,
    request_succeeded: bool,
    needs_auth: bool,
    error: Option<String>,
}

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn create(prefix: &str) -> Result<Self, String> {
        let dir = std::env::temp_dir().join(format!(
            "uw_{}_{}_{}",
            prefix,
            std::process::id(),
            random_uuid_v4()
        ));
        fs::create_dir_all(&dir)
            .map_err(|e| format!("Failed to create ephemeral ping temp dir: {}", e))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn build_hidden_cli_cmd(bin: &Path, args: &[&str], env_pair: (&str, &Path)) -> Command {
    let is_cmd_script = bin
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"));

    let mut cmd = if cfg!(windows) && is_cmd_script {
        let mut c = Command::new("cmd.exe");
        c.arg("/d").arg("/c").arg(bin);
        c.args(args);
        c
    } else {
        let mut c = Command::new(bin);
        c.args(args);
        c
    };

    cmd.env(env_pair.0, env_pair.1)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

struct CliRunResult {
    spawn_error: Option<String>,
    ok: bool,
    timed_out: bool,
    stdout: String,
    stderr: String,
}

fn run_hidden_cli_in_job(
    bin: &Path,
    args: &[&str],
    env_pair: (&str, &Path),
    timeout_ms: u64,
) -> CliRunResult {
    let mut cmd = build_hidden_cli_cmd(bin, args, env_pair);
    cmd.current_dir(env_pair.1);
    let (mut child, mut job) = match spawn_in_job(&mut cmd) {
        Ok(pair) => pair,
        Err(e) => {
            return CliRunResult {
                spawn_error: Some(format!("Failed to launch CLI: {}", e)),
                ok: false,
                timed_out: false,
                stdout: String::new(),
                stderr: String::new(),
            };
        }
    };

    let out_handle = child.stdout.take().map(|mut s| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = s.read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        })
    });
    let err_handle = child.stderr.take().map(|mut s| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = s.read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        })
    });

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut timed_out = false;
    let mut exit_ok = false;

    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_ok = status.success();
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
            Err(_) => {
                break;
            }
        }
    }

    job.terminate();
    let _ = child.kill();
    let _ = child.wait();

    let stdout = out_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    let stderr = err_handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    CliRunResult {
        spawn_error: None,
        ok: exit_ok && !timed_out,
        timed_out,
        stdout,
        stderr,
    }
}

fn sync_rotated_record(
    vault: &SessionVault,
    provider: &str,
    account_key: &str,
    prev: &SessionRecord,
    rotated: &SessionRecord,
    now: i64,
) {
    let changed = rotated.secret.access_token != prev.secret.access_token
        || (rotated.secret.has_refresh_token()
            && rotated.secret.refresh_token != prev.secret.refresh_token);
    if !changed {
        return;
    }

    let mut updated = prev.clone();
    updated.secret.access_token = rotated.secret.access_token.clone();
    if rotated.secret.has_refresh_token() {
        updated.secret.refresh_token = rotated.secret.refresh_token.clone();
    }
    if rotated.secret.id_token.is_some() {
        updated.secret.id_token = rotated.secret.id_token.clone();
    }
    if rotated.secret.expires_at.is_some() {
        updated.secret.expires_at = rotated.secret.expires_at;
    }
    if rotated.secret.refresh_expires_at.is_some() {
        updated.secret.refresh_expires_at = rotated.secret.refresh_expires_at;
    }
    updated.meta.has_refresh_token = updated.secret.has_refresh_token();
    updated.meta.expires_at = updated.secret.expires_at;
    updated.meta.updated_at = now;
    updated.meta.last_refresh_at = Some(now);
    updated.meta.auth_error = None;

    let _ = vault.upsert(updated.clone());

    if let Some(ref source_path) = updated.meta.source_path {
        if writeback_auth_file_if_matching(
            provider,
            source_path,
            account_key,
            &updated.secret,
            now,
        ) == WritebackOutcome::AccountSwitched
        {
            let _ = vault.detach_source_path(provider, account_key);
        }
    }
}

// ---------------------------------------------------------------------------
// Codex Ping (Direct Responses SSE + Hidden Isolated CLI Fallback)
// ---------------------------------------------------------------------------

fn codex_http_once(record: &SessionRecord, model: &str) -> HttpResponse {
    let mut headers = vec![
        (
            "Authorization".to_string(),
            format!("Bearer {}", record.secret.access_token),
        ),
        ("Content-Type".to_string(), "application/json".to_string()),
        ("Accept".to_string(), "text/event-stream".to_string()),
        ("User-Agent".to_string(), "codex-cli/0.1".to_string()),
    ];
    if let Some(ref aid) = record.secret.account_id.as_deref().filter(|s| !s.is_empty()) {
        headers.push(("ChatGPT-Account-ID".to_string(), (*aid).to_string()));
    }
    let body = json_obj! {
        "model" => model,
        "instructions" => "Reply with ok.",
        "input" => vec![json_obj! {
            "type" => "message",
            "role" => "user",
            "content" => vec![json_obj! {
                "type" => "input_text",
                "text" => "ok",
            }],
        }],
        "stream" => true,
        "store" => false,
    };
    let req = HttpRequest {
        method: "POST".to_string(),
        url: "https://chatgpt.com/backend-api/codex/responses".to_string(),
        headers,
        body: Some(body.to_string_compact().into_bytes()),
        timeout_ms: 15_000,
        reject_unauthorized: true,
        max_redirects: 2,
        max_bytes: 131_072,
    };
    request(&req)
}

fn is_valid_codex_sse_response(res: &HttpResponse) -> bool {
    if res.status != 200 {
        return false;
    }
    let text = res.text();
    let lower = text.to_ascii_lowercase();
    if lower.contains("<!doctype html") || lower.contains("<html") {
        return false;
    }
    text.contains("data:") || text.contains("response.")
}

fn write_ephemeral_codex_auth(dir: &Path, record: &SessionRecord, now: i64) -> Result<PathBuf, String> {
    let auth_path = dir.join("auth.json");
    let mut tokens = json_obj! {
        "access_token" => record.secret.access_token.clone(),
    };
    if let Some(ref rt) = record.secret.refresh_token {
        tokens.set("refresh_token", Json::Str(rt.clone()));
    }
    if let Some(ref idt) = record.secret.id_token {
        tokens.set("id_token", Json::Str(idt.clone()));
    }
    if let Some(ref aid) = record.secret.account_id {
        tokens.set("account_id", Json::Str(aid.clone()));
    }
    if let Some(ref cid) = record.secret.client_id {
        tokens.set(
            "oauth_provenance",
            json_obj! {
                "client_id" => cid.clone(),
                "issuer" => "https://auth.openai.com",
            },
        );
    }
    let doc = json_obj! {
        "auth_mode" => "chatgpt",
        "OPENAI_API_KEY" => Json::Null,
        "tokens" => tokens,
        "last_refresh" => format_iso_utc(now),
    };
    if !write_json_safe(&auth_path, &doc) {
        return Err("Failed to write ephemeral Codex auth.json".to_string());
    }
    Ok(auth_path)
}

fn push_unique_model(models: &mut Vec<String>, s: &str) {
    let trimmed = s.trim();
    if !trimmed.is_empty() && !models.iter().any(|m| m.eq_ignore_ascii_case(trimmed)) {
        models.push(trimmed.to_string());
    }
}

fn discover_codex_ping_models() -> Vec<String> {
    let mut models: Vec<String> = Vec::new();
    let codex_dir = crate::utils::home_dir().join(".codex");
    if let Ok(cfg) = fs::read_to_string(codex_dir.join("config.toml")) {
        for line in cfg.lines() {
            let l = line.trim();
            if l.starts_with('[') {
                break;
            }
            if let Some(rest) = l.strip_prefix("model") {
                let rest = rest.trim_start();
                if let Some(val) = rest.strip_prefix('=') {
                    let val = val.trim().trim_matches('"').trim_matches('\'');
                    push_unique_model(&mut models, val);
                    break;
                }
            }
        }
    }
    if let Some(cache) = read_json_safe(&codex_dir.join("models_cache.json")) {
        if let Some(arr) = cache.get("models").and_then(Json::as_array) {
            for item in arr {
                if let Some(slug) = item.get_str("slug") {
                    if !slug.to_ascii_lowercase().contains("reserve") {
                        push_unique_model(&mut models, slug);
                    }
                    if models.len() >= 4 {
                        break;
                    }
                }
            }
        }
    }
    for fallback in ["gpt-6.3-astra", "gpt-5.1-codex-mini", "gpt-5-codex"] {
        push_unique_model(&mut models, fallback);
    }
    models
}

fn extract_codex_cli_error(stderr: &str, stdout: &str) -> String {
    let is_noise = |line: &str| -> bool {
        let lower = line.to_ascii_lowercase();
        line.is_empty()
            || lower.starts_with("reading additional input from stdin")
            || lower.starts_with("openai codex")
            || lower.starts_with("--------")
            || lower.starts_with("workdir:")
            || lower.starts_with("model:")
            || lower.starts_with("provider:")
            || lower.starts_with("approval:")
            || lower.starts_with("sandbox:")
            || lower.starts_with("reasoning ")
            || lower.starts_with("session id:")
    };
    for src in [stderr, stdout] {
        if let Some(line) = src
            .lines()
            .map(str::trim)
            .rev()
            .find(|l| !is_noise(l) && (l.starts_with("Error:") || l.starts_with("ERROR") || l.to_ascii_lowercase().contains("error:")))
        {
            let clean = line.strip_prefix("Error:").or_else(|| line.strip_prefix("ERROR:")).unwrap_or(line).trim();
            return format!("Codex CLI error: {}", clean);
        }
    }
    stderr
        .lines()
        .map(str::trim)
        .rev()
        .find(|l| !is_noise(l))
        .map(|l| format!("Codex CLI error: {}", l))
        .unwrap_or_else(|| "Codex CLI request failed".to_string())
}

fn send_codex_cli_ping(
    vault: &SessionVault,
    account_key: &str,
    codex_bin: &Path,
) -> PingSendOutcome {
    vault.with_account_lock("codex", account_key, || {
        let Some(current) = vault.get("codex", account_key) else {
            return PingSendOutcome {
                method: "codex_cli",
                request_sent: false,
                request_succeeded: false,
                needs_auth: true,
                error: Some("Sign in to this account in Usage Watch first.".to_string()),
            };
        };
        let tmp = match TempDirGuard::create("codex_ping") {
            Ok(t) => t,
            Err(e) => {
                return PingSendOutcome {
                    method: "codex_cli",
                    request_sent: false,
                    request_succeeded: false,
                    needs_auth: false,
                    error: Some(e),
                };
            }
        };
        let now = now_ms();
        let auth_path = match write_ephemeral_codex_auth(tmp.path(), &current, now) {
            Ok(p) => p,
            Err(e) => {
                return PingSendOutcome {
                    method: "codex_cli",
                    request_sent: false,
                    request_succeeded: false,
                    needs_auth: false,
                    error: Some(e),
                };
            }
        };

        let mut run = run_hidden_cli_in_job(
            codex_bin,
            &[
                "exec",
                "--ephemeral",
                "--ignore-user-config",
                "--ignore-rules",
                "--no-read-memories",
                "--no-subagents",
                "--effort",
                "low",
                "--skip-git-repo-check",
                "Reply with ok",
            ],
            ("CODEX_HOME", tmp.path()),
            CLI_PING_TIMEOUT_MS,
        );
        // Older codex-cli versions may not support --ephemeral/--ignore-user-config/--effort.
        if !run.ok && run.spawn_error.is_none() && !run.timed_out {
            let err_l = run.stderr.to_ascii_lowercase();
            if err_l.contains("unexpected argument") || err_l.contains("unrecognized") {
                run = run_hidden_cli_in_job(
                    codex_bin,
                    &["exec", "--skip-git-repo-check", "Reply with ok"],
                    ("CODEX_HOME", tmp.path()),
                    CLI_PING_TIMEOUT_MS,
                );
            }
        }

        // Always read back ephemeral auth.json to capture any rotated single-use refresh token.
        if let Some(after_json) = read_json_safe(&auth_path) {
            if let Some(rotated) = parse_codex_auth_json(
                &after_json,
                None,
                current.meta.source_kind,
                &current.meta.source_label,
                now_ms(),
            ) {
                sync_rotated_record(vault, "codex", account_key, &current, &rotated, now_ms());
            }
        }

        if let Some(err) = run.spawn_error {
            return PingSendOutcome {
                method: "codex_cli",
                request_sent: false,
                request_succeeded: false,
                needs_auth: false,
                error: Some(err),
            };
        }
        if run.ok {
            return PingSendOutcome {
                method: "codex_cli",
                request_sent: true,
                request_succeeded: true,
                needs_auth: false,
                error: None,
            };
        }

        let combined = format!("{}\n{}", run.stderr, run.stdout).to_ascii_lowercase();
        let is_auth = combined.contains("401")
            || combined.contains("unauthorized")
            || combined.contains("invalid_grant")
            || combined.contains("sign in")
            || combined.contains("not logged in");
        let msg = if run.timed_out {
            "Codex CLI ping timed out".to_string()
        } else if is_auth {
            "Session expired · sign in again".to_string()
        } else {
            extract_codex_cli_error(&run.stderr, &run.stdout)
        };
        PingSendOutcome {
            method: "codex_cli",
            request_sent: true,
            request_succeeded: false,
            needs_auth: is_auth,
            error: Some(msg),
        }
    })
}

fn send_codex_ping(
    vault: &SessionVault,
    account_key: &str,
    mut record: SessionRecord,
) -> PingSendOutcome {
    let models = discover_codex_ping_models();
    let primary_model = models
        .first()
        .map(String::as_str)
        .unwrap_or("gpt-6.3-astra");
    let mut res = codex_http_once(&record, primary_model);

    if res.status == 401 {
        match ensure_fresh_token(vault, "codex", account_key, true, now_ms()) {
            Ok(fresh) => {
                record = fresh;
                res = codex_http_once(&record, primary_model);
            }
            Err(e) => {
                return PingSendOutcome {
                    method: "codex_http",
                    request_sent: true,
                    request_succeeded: false,
                    needs_auth: e.needs_reauth(),
                    error: Some(e.message().to_string()),
                };
            }
        }
    }

    if res.status == 400 || res.status == 404 {
        let lower = res.text().to_ascii_lowercase();
        if lower.contains("model") || lower.contains("unsupported") || lower.contains("not found") {
            for alt in models.iter().skip(1) {
                res = codex_http_once(&record, alt);
                if is_valid_codex_sse_response(&res) || (res.status != 400 && res.status != 404) {
                    break;
                }
            }
        }
    }

    if is_valid_codex_sse_response(&res) {
        return PingSendOutcome {
            method: "codex_http",
            request_sent: true,
            request_succeeded: true,
            needs_auth: false,
            error: None,
        };
    }

    if res.status == 401 {
        return PingSendOutcome {
            method: "codex_http",
            request_sent: true,
            request_succeeded: false,
            needs_auth: true,
            error: Some("Session expired · sign in again".to_string()),
        };
    }

    // On Cloudflare 403 or persistent non-401 HTTP failure, fall back to hidden isolated Codex CLI.
    if let Some(codex_bin) = find_cli_binary("codex") {
        return send_codex_cli_ping(vault, account_key, &codex_bin);
    }

    let err = res
        .error
        .clone()
        .unwrap_or_else(|| format!("Codex request failed (HTTP {})", res.status));
    PingSendOutcome {
        method: "codex_http",
        request_sent: true,
        request_succeeded: false,
        needs_auth: res.status == 401,
        error: Some(err),
    }
}

// ---------------------------------------------------------------------------
// Claude Ping (Hidden Isolated CLI Primary + Direct HTTP Fallback)
// ---------------------------------------------------------------------------

fn write_ephemeral_claude_creds(dir: &Path, record: &SessionRecord) -> Result<PathBuf, String> {
    let creds_path = dir.join(".credentials.json");
    let scopes: Vec<Json> = if record.secret.scopes.is_empty() {
        vec![
            Json::from("user:profile"),
            Json::from("user:inference"),
        ]
    } else {
        record.secret.scopes.iter().cloned().map(Json::Str).collect()
    };
    let mut oauth = json_obj! {
        "accessToken" => record.secret.access_token.clone(),
        "scopes" => Json::Arr(scopes),
    };
    if let Some(ref rt) = record.secret.refresh_token {
        oauth.set("refreshToken", Json::Str(rt.clone()));
    }
    if let Some(exp) = record.secret.expires_at {
        oauth.set("expiresAt", Json::from(exp));
    }
    if let Some(rexp) = record.secret.refresh_expires_at {
        oauth.set("refreshTokenExpiresAt", Json::from(rexp));
    }
    if let Some(ref sub) = record.secret.subscription_type {
        oauth.set("subscriptionType", Json::Str(sub.clone()));
    }
    if let Some(ref aid) = record.secret.account_id {
        oauth.set("accountUuid", Json::Str(aid.clone()));
    }
    if let Some(ref oid) = record.secret.organization_id {
        oauth.set("organizationUuid", Json::Str(oid.clone()));
    }
    let doc = json_obj! { "claudeAiOauth" => oauth };
    if !write_json_safe(&creds_path, &doc) {
        return Err("Failed to write ephemeral Claude .credentials.json".to_string());
    }
    Ok(creds_path)
}

fn parse_claude_cli_json_output(stdout: &str) -> Option<Json> {
    let trimmed = stdout.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(j) = Json::parse(trimmed) {
        return Some(j);
    }
    for line in trimmed.lines().rev() {
        let l = line.trim();
        if l.starts_with('{') {
            if let Ok(j) = Json::parse(l) {
                return Some(j);
            }
        }
    }
    None
}

fn claude_cli_attempt(
    vault: &SessionVault,
    account_key: &str,
    claude_bin: &Path,
) -> (PingSendOutcome, bool) {
    // Returns `(outcome, spawn_failed)`
    vault.with_account_lock("claude", account_key, || {
        let Some(current) = vault.get("claude", account_key) else {
            return (
                PingSendOutcome {
                    method: "claude_cli",
                    request_sent: false,
                    request_succeeded: false,
                    needs_auth: true,
                    error: Some("Sign in to this account in Usage Watch first.".to_string()),
                },
                false,
            );
        };
        let tmp = match TempDirGuard::create("claude_ping") {
            Ok(t) => t,
            Err(e) => {
                return (
                    PingSendOutcome {
                        method: "claude_cli",
                        request_sent: false,
                        request_succeeded: false,
                        needs_auth: false,
                        error: Some(e),
                    },
                    true,
                );
            }
        };
        let creds_path = match write_ephemeral_claude_creds(tmp.path(), &current) {
            Ok(p) => p,
            Err(e) => {
                return (
                    PingSendOutcome {
                        method: "claude_cli",
                        request_sent: false,
                        request_succeeded: false,
                        needs_auth: false,
                        error: Some(e),
                    },
                    true,
                );
            }
        };

        let run = run_hidden_cli_in_job(
            claude_bin,
            &[
                "-p",
                "ok",
                "--model",
                "haiku",
                "--max-turns",
                "1",
                "--output-format",
                "json",
                "--no-session-persistence",
                "--strict-mcp-config",
                "--mcp-config",
                r#"{"mcpServers":{}}"#,
                "--disable-slash-commands",
            ],
            ("CLAUDE_CONFIG_DIR", tmp.path()),
            CLI_PING_TIMEOUT_MS,
        );

        // Always read back ephemeral .credentials.json to capture any rotated refreshToken.
        if let Some(after_json) = read_json_safe(&creds_path) {
            if let Some(rotated) = parse_claude_credentials_json(
                &after_json,
                None,
                None,
                current.meta.source_kind,
                &current.meta.source_label,
                now_ms(),
            ) {
                sync_rotated_record(vault, "claude", account_key, &current, &rotated, now_ms());
            }
        }

        if let Some(err) = run.spawn_error {
            return (
                PingSendOutcome {
                    method: "claude_cli",
                    request_sent: false,
                    request_succeeded: false,
                    needs_auth: false,
                    error: Some(err),
                },
                true,
            );
        }

        let parsed = parse_claude_cli_json_output(&run.stdout);
        let is_error = parsed
            .as_ref()
            .and_then(|j| j.get_bool("is_error"))
            .unwrap_or(false);

        if run.ok && !is_error {
            return (
                PingSendOutcome {
                    method: "claude_cli",
                    request_sent: true,
                    request_succeeded: true,
                    needs_auth: false,
                    error: None,
                },
                false,
            );
        }

        let result_msg = parsed
            .as_ref()
            .and_then(|j| j.get_str("result").or_else(|| j.get_str("error")))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let combined = format!(
            "{}\n{}\n{}",
            result_msg.as_deref().unwrap_or(""),
            run.stderr,
            run.stdout
        )
        .to_ascii_lowercase();
        let is_auth = combined.contains("authentication_error")
            || combined.contains("oauth token")
            || combined.contains("401")
            || combined.contains("not logged in")
            || combined.contains("invalid_grant");

        let msg = if run.timed_out {
            "Claude CLI ping timed out".to_string()
        } else if is_auth {
            "Session expired · sign in again".to_string()
        } else {
            result_msg
                .or_else(|| {
                    run.stderr
                        .lines()
                        .find(|l| !l.trim().is_empty())
                        .map(|l| l.trim().to_string())
                })
                .unwrap_or_else(|| "Claude CLI request failed".to_string())
        };

        (
            PingSendOutcome {
                method: "claude_cli",
                request_sent: true,
                request_succeeded: false,
                needs_auth: is_auth,
                error: Some(msg),
            },
            false,
        )
    })
}

fn claude_http_once(access_token: &str) -> HttpResponse {
    let auth_hdr = format!("Bearer {}", access_token);
    let body = json_obj! {
        "model" => "claude-haiku-4-5-20251001",
        "max_tokens" => 1i64,
        "system" => vec![json_obj! {
            "type" => "text",
            "text" => "You are Claude Code, Anthropic's official CLI for Claude.",
        }],
        "messages" => vec![json_obj! {
            "role" => "user",
            "content" => "ok",
        }],
    };
    json_request(
        "POST",
        "https://api.anthropic.com/v1/messages",
        &[
            ("Authorization", auth_hdr.as_str()),
            ("anthropic-beta", "oauth-2025-04-20,claude-code-20250219"),
            ("anthropic-version", "2023-06-01"),
            ("x-app", "cli"),
            ("User-Agent", "claude-cli/2.1.114 (external, cli)"),
        ],
        Some(&body),
        15_000,
        true,
    )
}

fn send_claude_http_ping(
    vault: &SessionVault,
    account_key: &str,
    mut record: SessionRecord,
) -> PingSendOutcome {
    let mut res = claude_http_once(&record.secret.access_token);
    if res.status == 401 {
        match ensure_fresh_token(vault, "claude", account_key, true, now_ms()) {
            Ok(fresh) => {
                record = fresh;
                res = claude_http_once(&record.secret.access_token);
            }
            Err(e) => {
                return PingSendOutcome {
                    method: "claude_http",
                    request_sent: true,
                    request_succeeded: false,
                    needs_auth: e.needs_reauth(),
                    error: Some(e.message().to_string()),
                };
            }
        }
    }

    if res.ok {
        return PingSendOutcome {
            method: "claude_http",
            request_sent: true,
            request_succeeded: true,
            needs_auth: false,
            error: None,
        };
    }

    let is_auth = res.status == 401;
    let err = if is_auth {
        "Session expired · sign in again".to_string()
    } else {
        res.json()
            .and_then(|j| {
                j.get("error")
                    .and_then(|e| e.get_str("message"))
                    .map(String::from)
            })
            .or_else(|| res.error.clone())
            .unwrap_or_else(|| format!("Claude request failed (HTTP {})", res.status))
    };
    PingSendOutcome {
        method: "claude_http",
        request_sent: true,
        request_succeeded: false,
        needs_auth: is_auth,
        error: Some(err),
    }
}

fn send_claude_ping(
    vault: &SessionVault,
    account_key: &str,
    record: SessionRecord,
) -> PingSendOutcome {
    // On macOS, `claude` CLI reads Keychain instead of CLAUDE_CONFIG_DIR/.credentials.json,
    // so prefer direct HTTP with the targeted account's vaulted OAuth token.
    #[cfg(target_os = "macos")]
    {
        return send_claude_http_ping(vault, account_key, record);
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some(claude_bin) = find_cli_binary("claude") {
            let (first, spawn_failed) = claude_cli_attempt(vault, account_key, &claude_bin);
            if first.request_succeeded {
                return first;
            }
            if spawn_failed {
                return send_claude_http_ping(vault, account_key, record);
            }
            if first.needs_auth {
                if ensure_fresh_token(vault, "claude", account_key, true, now_ms()).is_ok() {
                    let (retry, _) = claude_cli_attempt(vault, account_key, &claude_bin);
                    if retry.request_succeeded || retry.needs_auth {
                        return retry;
                    }
                }
            }
            // Fall back to direct HTTP on non-auth CLI failure / timeout.
            if !first.needs_auth {
                let http_res = send_claude_http_ping(vault, account_key, record);
                if http_res.request_succeeded {
                    return http_res;
                }
            }
            return first;
        }
        send_claude_http_ping(vault, account_key, record)
    }
}

// ---------------------------------------------------------------------------
// Antigravity Ping (Direct Cloud Code `v1internal:generateContent`)
// ---------------------------------------------------------------------------

fn ag_load_code_assist(access_token: &str) -> HttpResponse {
    let auth_hdr = format!("Bearer {}", access_token);
    let url = format!("https://{}/v1internal:loadCodeAssist", CLOUDCODE_HOST);
    let body = json_obj! {
        "metadata" => json_obj! { "ideType" => "ANTIGRAVITY" }
    };
    json_request(
        "POST",
        &url,
        &[
            ("Authorization", auth_hdr.as_str()),
            ("User-Agent", "antigravity/1.5.30"),
        ],
        Some(&body),
        8_000,
        true,
    )
}

fn ag_generate_content(access_token: &str, project_id: &str, model: &str) -> HttpResponse {
    let auth_hdr = format!("Bearer {}", access_token);
    let url = format!("https://{}/v1internal:generateContent", CLOUDCODE_HOST);
    let body = json_obj! {
        "project" => project_id,
        "model" => model,
        "request" => json_obj! {
            "contents" => vec![json_obj! {
                "role" => "user",
                "parts" => vec![json_obj! { "text" => "ok" }],
            }],
            "generationConfig" => json_obj! {
                "maxOutputTokens" => 1i64,
            },
        },
    };
    json_request(
        "POST",
        &url,
        &[
            ("Authorization", auth_hdr.as_str()),
            ("User-Agent", "antigravity/1.5.30"),
        ],
        Some(&body),
        15_000,
        true,
    )
}

fn pick_fallback_gemini_model(access_token: &str, project_id: &str) -> Option<String> {
    let auth_hdr = format!("Bearer {}", access_token);
    let url = format!("https://{}/v1internal:fetchAvailableModels", CLOUDCODE_HOST);
    let body = json_obj! { "project" => project_id };
    let res = json_request(
        "POST",
        &url,
        &[
            ("Authorization", auth_hdr.as_str()),
            ("User-Agent", "antigravity/1.5.30"),
        ],
        Some(&body),
        6_000,
        true,
    );
    if !res.ok {
        return None;
    }
    let json = res.json()?;
    let models = json.get("models").and_then(Json::as_object)?;

    let mut flash_candidates: Vec<String> = Vec::new();
    let mut gemini_candidates: Vec<String> = Vec::new();
    for (id, meta) in models {
        let lower = id.to_ascii_lowercase();
        if lower.ends_with("-disabled") || lower.contains("claude") || lower.contains("gpt") {
            continue;
        }
        let has_quota = meta
            .get("quotaInfo")
            .and_then(|q| q.get_f64("remainingFraction"))
            .is_some();
        if !has_quota {
            continue;
        }
        if lower.contains("gemini") && lower.contains("flash") {
            flash_candidates.push(id.clone());
        } else if lower.contains("gemini") {
            gemini_candidates.push(id.clone());
        }
    }
    flash_candidates.sort();
    gemini_candidates.sort();
    flash_candidates
        .into_iter()
        .next()
        .or_else(|| gemini_candidates.into_iter().next())
}

fn has_gemini_candidates(res: &HttpResponse) -> bool {
    if res.status != 200 {
        return false;
    }
    let Some(json) = res.json() else {
        return false;
    };
    let top = json
        .get("candidates")
        .and_then(Json::as_array)
        .is_some_and(|a| !a.is_empty());
    let nested = json
        .get("response")
        .and_then(|r| r.get("candidates"))
        .and_then(Json::as_array)
        .is_some_and(|a| !a.is_empty());
    top || nested
}

fn send_antigravity_ping(
    vault: &SessionVault,
    account_key: &str,
    mut record: SessionRecord,
) -> PingSendOutcome {
    let mut refreshed_once = false;

    let project_id = if let Some(pid) = record
        .secret
        .project_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        pid.to_string()
    } else {
        let mut la_res = ag_load_code_assist(&record.secret.access_token);
        if la_res.status == 401 {
            match ensure_fresh_token(vault, "antigravity", account_key, true, now_ms()) {
                Ok(fresh) => {
                    refreshed_once = true;
                    record = fresh;
                    la_res = ag_load_code_assist(&record.secret.access_token);
                }
                Err(e) => {
                    return PingSendOutcome {
                        method: "antigravity_http",
                        request_sent: true,
                        request_succeeded: false,
                        needs_auth: e.needs_reauth(),
                        error: Some(e.message().to_string()),
                    };
                }
            }
        }
        let resolved = la_res
            .json()
            .and_then(|j| {
                j.get_str("cloudaicompanionProject")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
            })
            .unwrap_or_else(|| "aicode-consumers".to_string());
        if resolved != "aicode-consumers" {
            record.secret.project_id = Some(resolved.clone());
            let _ = vault.upsert(record.clone());
        }
        resolved
    };

    let mut res = ag_generate_content(&record.secret.access_token, &project_id, "gemini-2.5-flash");

    if res.status == 401 && !refreshed_once {
        match ensure_fresh_token(vault, "antigravity", account_key, true, now_ms()) {
            Ok(fresh) => {
                record = fresh;
                res = ag_generate_content(
                    &record.secret.access_token,
                    &project_id,
                    "gemini-2.5-flash",
                );
            }
            Err(e) => {
                return PingSendOutcome {
                    method: "antigravity_http",
                    request_sent: true,
                    request_succeeded: false,
                    needs_auth: e.needs_reauth(),
                    error: Some(e.message().to_string()),
                };
            }
        }
    }

    if matches!(res.status, 400 | 403 | 404) {
        if let Some(alt_model) = pick_fallback_gemini_model(&record.secret.access_token, &project_id)
        {
            if alt_model != "gemini-2.5-flash" {
                res = ag_generate_content(&record.secret.access_token, &project_id, &alt_model);
            }
        }
    }

    if has_gemini_candidates(&res) {
        return PingSendOutcome {
            method: "antigravity_http",
            request_sent: true,
            request_succeeded: true,
            needs_auth: false,
            error: None,
        };
    }

    let is_auth = res.status == 401;
    let err = if is_auth {
        "Session expired · sign in again".to_string()
    } else if res.status == 200 {
        "Antigravity returned empty response (no candidates)".to_string()
    } else {
        res.json()
            .and_then(|j| {
                j.get("error")
                    .and_then(|e| e.get_str("message"))
                    .map(String::from)
            })
            .or_else(|| res.error.clone())
            .unwrap_or_else(|| format!("Antigravity request failed (HTTP {})", res.status))
    };

    PingSendOutcome {
        method: "antigravity_http",
        request_sent: true,
        request_succeeded: false,
        needs_auth: is_auth,
        error: Some(err),
    }
}

fn dispatch_real_ping(
    vault: &SessionVault,
    provider_type: &str,
    account_key: &str,
    record: SessionRecord,
) -> PingSendOutcome {
    match provider_type {
        "codex" => send_codex_ping(vault, account_key, record),
        "claude" => send_claude_ping(vault, account_key, record),
        "antigravity" => send_antigravity_ping(vault, account_key, record),
        _ => PingSendOutcome {
            method: "none",
            request_sent: false,
            request_succeeded: false,
            needs_auth: false,
            error: Some(format!("Provider '{}' does not support Send Request.", provider_type)),
        },
    }
}

// ---------------------------------------------------------------------------
// Orchestration & Dual Verification
// ---------------------------------------------------------------------------

fn build_ping_result_json(
    provider_type: &str,
    account_key: &str,
    method: &str,
    request_sent: bool,
    request_succeeded: bool,
    timer_verified: bool,
    verification_state: &str,
    before: &TimerProbe,
    after: &TimerProbe,
    message: &str,
    error: Option<&str>,
    needs_auth: bool,
    checked_at: i64,
) -> Json {
    json_obj! {
        "ok" => request_succeeded,
        "providerType" => provider_type,
        "accountKey" => account_key,
        "method" => method,
        "requestSent" => request_sent,
        "requestSucceeded" => request_succeeded,
        "timerVerified" => timer_verified,
        "verificationState" => verification_state,
        "before" => before.to_json(),
        "after" => after.to_json(),
        "message" => message,
        "error" => error.map(String::from),
        "needsAuth" => needs_auth,
        "checkedAt" => checked_at,
    }
}

fn ping_account_and_verify_inner<H, R, S, F>(
    vault: &SessionVault,
    provider_type: &str,
    account_key: &str,
    before_card: Option<&Json>,
    now: i64,
    cooldown_map: &Mutex<HashMap<String, i64>>,
    poll_delays_ms: &[u64],
    harvest_local: H,
    ensure_token: R,
    sender: S,
    fetch_live: F,
) -> (Json, Option<Json>)
where
    H: FnOnce(),
    R: FnOnce(&SessionVault, &str, &str, i64) -> Result<SessionRecord, AuthError>,
    S: FnOnce(&SessionVault, &str, &str, SessionRecord) -> PingSendOutcome,
    F: Fn() -> Option<Json>,
{
    let before = before_card
        .map(|c| extract_timer_probe(c, now))
        .unwrap_or_default();

    if !supports_ping(provider_type) {
        let msg = format!(
            "Send Request is not supported for '{}' (only rolling 5h providers).",
            provider_type
        );
        return (
            build_ping_result_json(
                provider_type,
                account_key,
                "none",
                false,
                false,
                false,
                "failed",
                &before,
                &before,
                &msg,
                Some(&msg),
                false,
                now,
            ),
            None,
        );
    }

    if account_key.trim().is_empty() {
        let msg = "Missing account identifier.".to_string();
        return (
            build_ping_result_json(
                provider_type,
                account_key,
                "none",
                false,
                false,
                false,
                "failed",
                &before,
                &before,
                &msg,
                Some(&msg),
                false,
                now,
            ),
            None,
        );
    }

    // Per-account 10s cooldown check
    let cooldown_key = SessionVault::make_key(provider_type, account_key);
    {
        let mut map = cooldown_map.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&last_ms) = map.get(&cooldown_key) {
            let elapsed = now.saturating_sub(last_ms);
            if elapsed < PING_COOLDOWN_MS {
                let wait_sec = ((PING_COOLDOWN_MS - elapsed + 999) / 1000).max(1);
                let msg = format!(
                    "Please wait {}s before sending another request.",
                    wait_sec
                );
                return (
                    build_ping_result_json(
                        provider_type,
                        account_key,
                        "none",
                        false,
                        false,
                        false,
                        "failed",
                        &before,
                        &before,
                        &msg,
                        Some(&msg),
                        false,
                        now,
                    ),
                    None,
                );
            }
        }
        // Anti-spam guard: never send while a 5h timer is already running. The cooldown
        // stamp is deliberately left untouched so no request budget is consumed.
        if let Some(active) =
            active_five_hour_timer(vault, provider_type, account_key, &before, now)
        {
            let countdown = active
                .reset_at_ms
                .filter(|&t| t > now)
                .map(|t| format_duration_ms((t - now).max(1000)));
            let msg = if is_exhausted_pct(active.remaining_pct) {
                match countdown {
                    Some(c) => format!("5h limit reached ({} left)", c),
                    None => "5h limit reached".to_string(),
                }
            } else {
                format!(
                    "5h timer already running ({} left)",
                    countdown.unwrap_or_else(|| "5h".to_string())
                )
            };
            let mut res = build_ping_result_json(
                provider_type,
                account_key,
                "none",
                false,
                false,
                true,
                "already_active",
                &active,
                &active,
                &msg,
                None,
                false,
                now,
            );
            res.set("ok", Json::Bool(true));
            return (res, None);
        }
        map.insert(cooldown_key.clone(), now);
    }

    // On-demand local harvest if this account isn't in the vault yet or its vaulted
    // record has an auth error / expired token without refresh capability.
    let needs_harvest = match vault.get(provider_type, account_key) {
        None => true,
        Some(rec) => {
            rec.meta.auth_error.is_some()
                || (!rec.meta.has_refresh_token
                    && rec.meta.expires_at.is_some_and(|exp| exp <= now + 60_000))
        }
    };
    if needs_harvest {
        harvest_local();
    }

    let record = match ensure_token(vault, provider_type, account_key, now) {
        Ok(rec) => rec,
        Err(err) => {
            if err.needs_reauth() {
                // Release cooldown so user can immediately click Send after signing in.
                if let Ok(mut map) = cooldown_map.lock() {
                    map.remove(&cooldown_key);
                }
            }
            let needs_auth = err.needs_reauth();
            let err_msg = if matches!(err, AuthError::NotFound(_)) {
                "Sign in to this account in Usage Watch first.".to_string()
            } else {
                err.message().to_string()
            };
            let res_json = build_ping_result_json(
                provider_type,
                account_key,
                "none",
                false,
                false,
                false,
                "failed",
                &before,
                &before,
                &err_msg,
                Some(&err_msg),
                needs_auth,
                now,
            );
            let _ = vault.record_ping_result(provider_type, account_key, res_json.clone());
            return (res_json, None);
        }
    };

    let outcome = sender(vault, provider_type, account_key, record);
    if !outcome.request_succeeded {
        if outcome.needs_auth {
            if let Ok(mut map) = cooldown_map.lock() {
                map.remove(&cooldown_key);
            }
        }
        let err_msg = outcome
            .error
            .unwrap_or_else(|| "Request failed.".to_string());
        let checked_at = now_ms().max(now);
        let res_json = build_ping_result_json(
            provider_type,
            account_key,
            outcome.method,
            outcome.request_sent,
            false,
            false,
            "failed",
            &before,
            &before,
            &err_msg,
            Some(&err_msg),
            outcome.needs_auth,
            checked_at,
        );
        let _ = vault.record_ping_result(provider_type, account_key, res_json.clone());
        return (res_json, None);
    }

    // Dual Post-Ping Live Usage Verification (up to 3 polls, stopping once 5h timer is active)
    let mut updated_card: Option<Json> = None;
    let mut after = before.clone();
    let mut checked_at = now;

    for &delay_ms in poll_delays_ms {
        if delay_ms > 0 {
            thread::sleep(Duration::from_millis(delay_ms));
        }
        if let Some(card) = fetch_live() {
            let poll_now = now_ms().max(now);
            let probe = extract_timer_probe(&card, poll_now);
            checked_at = poll_now;
            updated_card = Some(card);
            after = probe;
            if after.timer_active {
                break;
            }
        }
    }

    let (verification_state, timer_verified, message) = if after.timer_active {
        let countdown = after
            .reset_at_ms
            .map(|t| format_duration_ms((t - checked_at).max(1000)))
            .unwrap_or_else(|| "5h".to_string());
        (
            "started",
            true,
            format!("Request sent · 5h timer started ({})", countdown),
        )
    } else {
        (
            "pending_delay",
            false,
            "Request sent · waiting for provider to start 5h timer".to_string(),
        )
    };

    if verification_state == "pending_delay" {
        // Stamp a future timestamp so the standard `elapsed < PING_COOLDOWN_MS` check holds
        // for PENDING_DELAY_COOLDOWN_MS in total while the provider catches up.
        if let Ok(mut map) = cooldown_map.lock() {
            map.insert(
                cooldown_key.clone(),
                now + (PENDING_DELAY_COOLDOWN_MS - PING_COOLDOWN_MS),
            );
        }
    }

    let res_json = build_ping_result_json(
        provider_type,
        account_key,
        outcome.method,
        outcome.request_sent,
        true,
        timer_verified,
        verification_state,
        &before,
        &after,
        &message,
        None,
        false,
        checked_at,
    );
    let _ = vault.record_ping_result(provider_type, account_key, res_json.clone());
    (res_json, updated_card)
}

/// Sends a minimal request for `(provider_type, account_key)` and verifies via `fetch_live`
/// whether the provider's 5-hour rolling countdown timer started.
///
/// Returns `(ping_result_json, updated_live_card)`.
pub fn ping_account_and_verify<H, F>(
    vault: &SessionVault,
    provider_type: &str,
    account_key: &str,
    before_card: Option<&Json>,
    harvest_local: H,
    fetch_live: F,
) -> (Json, Option<Json>)
where
    H: FnOnce(),
    F: Fn() -> Option<Json>,
{
    let cooldown = PING_COOLDOWN_MAP.get_or_init(|| Mutex::new(HashMap::new()));
    ping_account_and_verify_inner(
        vault,
        provider_type,
        account_key,
        before_card,
        now_ms(),
        cooldown,
        &POST_PING_POLL_DELAYS_MS,
        harvest_local,
        |v, p, ak, n| ensure_fresh_token(v, p, ak, false, n),
        dispatch_real_ping,
        fetch_live,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::account_registry::TokenStorage;
    use crate::core::session_vault::{CredentialSourceKind, SessionMeta, SessionSecret};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    static PING_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(prefix: &str) -> PathBuf {
        let seq = PING_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{}_{}_{}", prefix, std::process::id(), seq));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    struct MockStorage;
    impl TokenStorage for MockStorage {
        fn is_available(&self) -> bool {
            true
        }
        fn encrypt(&self, plaintext: &str) -> Option<Vec<u8>> {
            Some(plaintext.bytes().map(|b| b ^ 0x3C).collect())
        }
        fn decrypt(&self, ciphertext: &[u8]) -> Option<String> {
            String::from_utf8(ciphertext.iter().map(|b| b ^ 0x3C).collect()).ok()
        }
    }

    fn seed_vault_record(vault: &SessionVault, provider: &str, key: &str, now: i64) {
        let rec = SessionRecord {
            meta: SessionMeta {
                provider_type: provider.to_string(),
                account_key: key.to_string(),
                email: Some(format!("{}@example.com", key)),
                name: None,
                source_kind: CredentialSourceKind::VaultOAuth,
                source_path: None,
                source_label: "Usage Watch".to_string(),
                has_refresh_token: true,
                expires_at: Some(now + 3_600_000),
                updated_at: now,
                last_refresh_at: Some(now),
                auth_error: None,
                last_ping: None,
            },
            secret: SessionSecret {
                access_token: "live-access-token".to_string(),
                refresh_token: Some("live-refresh-token".to_string()),
                expires_at: Some(now + 3_600_000),
                ..SessionSecret::default()
            },
        };
        assert!(vault.upsert(rec));
    }

    fn make_card(bucket_id: &str, reset_at_ms: Option<i64>, pending_sync: bool) -> Json {
        let reset_val = match reset_at_ms {
            Some(ms) => Json::Str(format_iso_utc(ms)),
            None => Json::Null,
        };
        json_obj! {
            "providerType" => "claude",
            "accountKey" => "alice@example.com",
            "sections" => vec![json_obj! {
                "id" => "claude-main",
                "buckets" => vec![
                    json_obj! {
                        "id" => bucket_id,
                        "label" => "5h Window",
                        "remainingPct" => 99.0,
                        "windowSeconds" => 18000i64,
                        "resetAt" => reset_val,
                        "pendingSync" => pending_sync,
                    },
                    json_obj! {
                        "id" => "claude-7d",
                        "label" => "Weekly",
                        "remainingPct" => 80.0,
                        "windowSeconds" => 604800i64,
                        "resetAt" => format_iso_utc(1_800_000_000_000i64 + 5 * 86_400_000),
                    },
                ],
            }],
        }
    }

    #[test]
    fn supports_ping_and_extract_timer_probe() {
        assert!(supports_ping("codex"));
        assert!(supports_ping("claude"));
        assert!(supports_ping("antigravity"));
        assert!(!supports_ping("copilot"));
        assert!(!supports_ping("cursor"));

        let now = 1_800_000_000_000i64;
        // Idle card (resetAt = null)
        let idle = make_card("claude-5h", None, false);
        let p_idle = extract_timer_probe(&idle, now);
        assert_eq!(p_idle.bucket_id.as_deref(), Some("claude-5h"));
        assert!(!p_idle.timer_active);

        // Pending sync card must NOT be treated as active
        let pending = make_card("gemini-5h", Some(now + 4 * 3_600_000), true);
        let p_pending = extract_timer_probe(&pending, now);
        assert!(!p_pending.timer_active);

        // Active 5h card within 5h window
        let active = make_card("codex-primary", Some(now + 4 * 3_600_000 + 59 * 60_000), false);
        let p_active = extract_timer_probe(&active, now);
        assert_eq!(p_active.bucket_id.as_deref(), Some("codex-primary"));
        assert!(p_active.timer_active);
        assert_eq!(p_active.remaining_pct, Some(99.0));

        // Reset timestamp way beyond 5h (e.g. 2 days) is NOT an active 5h timer
        let too_far = make_card("codex-primary", Some(now + 2 * 86_400_000), false);
        assert!(!extract_timer_probe(&too_far, now).timer_active);
    }

    #[test]
    fn rejects_unsupported_providers_cleanly() {
        let dir = temp_dir("uw_ping_unsup");
        let vault = SessionVault::new(dir.clone(), Box::new(MockStorage));
        let cd = Mutex::new(HashMap::new());
        let (res, card) = ping_account_and_verify_inner(
            &vault,
            "copilot",
            "gh-user",
            None,
            1_800_000_000_000,
            &cd,
            &[0],
            || {},
            |_, _, _, _| unreachable!(),
            |_, _, _, _| unreachable!(),
            || None,
        );
        assert_eq!(res.get_bool("ok"), Some(false));
        assert_eq!(res.get_str("verificationState"), Some("failed"));
        assert_eq!(res.get_bool("needsAuth"), Some(false));
        assert!(card.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verification_states_started_already_active_pending_delay_and_failed() {
        let dir = temp_dir("uw_ping_states");
        let vault = SessionVault::new(dir.clone(), Box::new(MockStorage));
        let now = now_ms();
        seed_vault_record(&vault, "claude", "alice", now);

        // 1. started: before idle -> poll #1 still idle, poll #2 active (stops early, skips poll #3!)
        let cd1 = Mutex::new(HashMap::new());
        let idle_before = make_card("claude-5h", None, false);
        let polls = AtomicUsize::new(0);
        let (res_started, updated_card) = ping_account_and_verify_inner(
            &vault,
            "claude",
            "alice",
            Some(&idle_before),
            now,
            &cd1,
            &[0, 0, 0],
            || {},
            |v, p, ak, n| ensure_fresh_token(v, p, ak, false, n),
            |_, _, _, _| PingSendOutcome {
                method: "claude_cli",
                request_sent: true,
                request_succeeded: true,
                needs_auth: false,
                error: None,
            },
            || {
                let c = polls.fetch_add(1, Ordering::SeqCst);
                if c == 0 {
                    Some(make_card("claude-5h", None, false))
                } else {
                    Some(make_card("claude-5h", Some(now_ms() + 4 * 3_600_000 + 59 * 60_000), false))
                }
            },
        );
        assert_eq!(polls.load(Ordering::SeqCst), 2, "must stop immediately once timer becomes active");
        assert_eq!(res_started.get_bool("ok"), Some(true));
        assert_eq!(res_started.get_bool("timerVerified"), Some(true));
        assert_eq!(res_started.get_str("verificationState"), Some("started"));
        assert!(res_started.get_str("message").unwrap().contains("5h timer started"));
        assert!(updated_card.is_some());
        assert!(vault.get_meta("claude", "alice").unwrap().last_ping.is_some());

        // 2. already_active: before active -> guard refuses to send at all
        let cd2 = Mutex::new(HashMap::new());
        let active_card = make_card("claude-5h", Some(now + 3 * 3_600_000), false);
        let (res_active, card_active) = ping_account_and_verify_inner(
            &vault,
            "claude",
            "alice",
            Some(&active_card),
            now,
            &cd2,
            &[0, 0, 0],
            || {},
            |_, _, _, _| unreachable!("guard must block before token refresh"),
            |_, _, _, _| unreachable!("guard must block before send"),
            || unreachable!("guard must not poll live usage"),
        );
        assert_eq!(res_active.get_str("verificationState"), Some("already_active"));
        assert_eq!(res_active.get_bool("timerVerified"), Some(true));
        assert_eq!(res_active.get_bool("requestSent"), Some(false));
        assert!(card_active.is_none());

        // 3. pending_delay: request succeeded, all 3 polls still idle (never fabricates a fake timer!)
        let cd3 = Mutex::new(HashMap::new());
        let polls3 = AtomicUsize::new(0);
        let (res_pending, _) = ping_account_and_verify_inner(
            &vault,
            "claude",
            "alice",
            Some(&idle_before),
            now,
            &cd3,
            &[0, 0, 0],
            || {},
            |v, p, ak, n| ensure_fresh_token(v, p, ak, false, n),
            |_, _, _, _| PingSendOutcome {
                method: "claude_cli",
                request_sent: true,
                request_succeeded: true,
                needs_auth: false,
                error: None,
            },
            || {
                polls3.fetch_add(1, Ordering::SeqCst);
                Some(make_card("claude-5h", None, false))
            },
        );
        assert_eq!(polls3.load(Ordering::SeqCst), 3);
        assert_eq!(res_pending.get_bool("ok"), Some(true));
        assert_eq!(res_pending.get_bool("timerVerified"), Some(false));
        assert_eq!(res_pending.get_str("verificationState"), Some("pending_delay"));

        // 4. failed: request send failed
        let cd4 = Mutex::new(HashMap::new());
        let (res_fail, card_fail) = ping_account_and_verify_inner(
            &vault,
            "claude",
            "alice",
            Some(&idle_before),
            now,
            &cd4,
            &[0],
            || {},
            |v, p, ak, n| ensure_fresh_token(v, p, ak, false, n),
            |_, _, _, _| PingSendOutcome {
                method: "claude_http",
                request_sent: true,
                request_succeeded: false,
                needs_auth: false,
                error: Some("Upstream 503".to_string()),
            },
            || unreachable!("must not poll live usage when request failed"),
        );
        assert_eq!(res_fail.get_bool("ok"), Some(false));
        assert_eq!(res_fail.get_str("verificationState"), Some("failed"));
        assert_eq!(res_fail.get_str("error"), Some("Upstream 503"));
        assert!(card_fail.is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_account_triggers_harvest_then_needs_auth_and_enforces_cooldown() {
        let dir = temp_dir("uw_ping_auth_cd");
        let vault = SessionVault::new(dir.clone(), Box::new(MockStorage));
        let now = now_ms();
        let cd = Mutex::new(HashMap::new());

        // Missing from vault -> calls harvest_local once -> still missing -> needsAuth: true & clears cooldown!
        let harvested = AtomicUsize::new(0);
        let (res_missing, _) = ping_account_and_verify_inner(
            &vault,
            "codex",
            "missing-acct",
            None,
            now,
            &cd,
            &[0],
            || {
                harvested.fetch_add(1, Ordering::SeqCst);
            },
            |v, p, ak, n| ensure_fresh_token(v, p, ak, false, n),
            |_, _, _, _| unreachable!(),
            || None,
        );
        assert_eq!(harvested.load(Ordering::SeqCst), 1);
        assert_eq!(res_missing.get_bool("ok"), Some(false));
        assert_eq!(res_missing.get_bool("needsAuth"), Some(true));
        assert_eq!(
            res_missing.get_str("error"),
            Some("Sign in to this account in Usage Watch first.")
        );

        // Now sign in (seed vault) and immediately send -> succeeds because needsAuth cleared cooldown!
        seed_vault_record(&vault, "codex", "missing-acct", now);
        let (res_ok, _) = ping_account_and_verify_inner(
            &vault,
            "codex",
            "missing-acct",
            None,
            now + 1000,
            &cd,
            &[0],
            || {},
            |v, p, ak, n| ensure_fresh_token(v, p, ak, false, n),
            |_, _, _, _| PingSendOutcome {
                method: "codex_http",
                request_sent: true,
                request_succeeded: true,
                needs_auth: false,
                error: None,
            },
            || Some(make_card("codex-primary", Some(now_ms() + 4 * 3_600_000), false)),
        );
        assert_eq!(res_ok.get_bool("ok"), Some(true));

        // Second click 2 seconds later MUST be rejected by 10s cooldown!
        let (res_cd, _) = ping_account_and_verify_inner(
            &vault,
            "codex",
            "missing-acct",
            None,
            now + 3000,
            &cd,
            &[0],
            || {},
            |_, _, _, _| unreachable!("cooldown should reject before token refresh"),
            |_, _, _, _| unreachable!("cooldown should reject before send"),
            || None,
        );
        assert_eq!(res_cd.get_bool("ok"), Some(false));
        assert!(res_cd.get_str("error").unwrap().contains("Please wait"));

        // After 10s cooldown expires, the persisted running 5h timer still blocks sending.
        let (res_after_cd, _) = ping_account_and_verify_inner(
            &vault,
            "codex",
            "missing-acct",
            None,
            now + 12_000,
            &cd,
            &[0],
            || {},
            |_, _, _, _| unreachable!("persisted active timer must block token refresh"),
            |_, _, _, _| unreachable!("persisted active timer must block send"),
            || None,
        );
        assert_eq!(res_after_cd.get_bool("ok"), Some(true));
        assert_eq!(res_after_cd.get_str("verificationState"), Some("already_active"));

        let _ = fs::remove_dir_all(&dir);
    }

    fn ok_outcome() -> PingSendOutcome {
        PingSendOutcome {
            method: "claude_cli",
            request_sent: true,
            request_succeeded: true,
            needs_auth: false,
            error: None,
        }
    }

    #[test]
    fn active_before_card_blocks_sending_without_any_request() {
        let dir = temp_dir("uw_ping_guard_card");
        let vault = SessionVault::new(dir.clone(), Box::new(MockStorage));
        let now = now_ms();
        seed_vault_record(&vault, "claude", "alice", now);
        let cd = Mutex::new(HashMap::new());
        let card = make_card("claude-5h", Some(now + 2 * 3_600_000), false);
        let (res, updated) = ping_account_and_verify_inner(
            &vault,
            "claude",
            "alice",
            Some(&card),
            now,
            &cd,
            &[0],
            || unreachable!("must not harvest"),
            |_, _, _, _| unreachable!("must not refresh token"),
            |_, _, _, _| unreachable!("must not send"),
            || unreachable!("must not fetch live"),
        );
        assert_eq!(res.get_bool("ok"), Some(true));
        assert_eq!(res.get_bool("requestSent"), Some(false));
        assert_eq!(res.get_bool("requestSucceeded"), Some(false));
        assert_eq!(res.get_bool("timerVerified"), Some(true));
        assert_eq!(res.get_str("verificationState"), Some("already_active"));
        assert!(res.get_str("message").unwrap().starts_with("5h timer already running ("));
        assert!(res.get("before").unwrap().get_bool("timerActive") == Some(true));
        assert!(res.get("after").unwrap().get_bool("timerActive") == Some(true));
        assert!(updated.is_none());
        assert!(cd.lock().unwrap().is_empty(), "guard must not consume cooldown");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn persisted_last_ping_blocks_sending_when_before_card_is_none() {
        let dir = temp_dir("uw_ping_guard_persisted");
        let vault = SessionVault::new(dir.clone(), Box::new(MockStorage));
        let now = now_ms();
        seed_vault_record(&vault, "claude", "alice", now);
        let reset = now + 3 * 3_600_000;
        assert!(vault.record_ping_result(
            "claude",
            "alice",
            json_obj! {
                "after" => json_obj! {
                    "bucketId" => "claude-5h",
                    "resetAtMs" => reset,
                    "timerActive" => true,
                },
            },
        ));
        let cd = Mutex::new(HashMap::new());
        let (res, _) = ping_account_and_verify_inner(
            &vault,
            "claude",
            "alice",
            None,
            now,
            &cd,
            &[0],
            || {},
            |_, _, _, _| unreachable!("must not refresh token"),
            |_, _, _, _| unreachable!("must not send"),
            || unreachable!("must not fetch live"),
        );
        assert_eq!(res.get_bool("requestSent"), Some(false));
        assert_eq!(res.get_str("verificationState"), Some("already_active"));
        assert_eq!(
            res.get("before").unwrap().get_str("bucketId"),
            Some("claude-5h")
        );

        // A live card explicitly showing an idle window overrides the persisted snapshot.
        let idle = make_card("claude-5h", None, false);
        let (res_idle, _) = ping_account_and_verify_inner(
            &vault,
            "claude",
            "alice",
            Some(&idle),
            now,
            &cd,
            &[0],
            || {},
            |v, p, ak, n| ensure_fresh_token(v, p, ak, false, n),
            |_, _, _, _| ok_outcome(),
            || Some(make_card("claude-5h", Some(now_ms() + 4 * 3_600_000), false)),
        );
        assert_eq!(res_idle.get_str("verificationState"), Some("started"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn expired_five_hour_timer_allows_sending_again() {
        let dir = temp_dir("uw_ping_guard_expired");
        let vault = SessionVault::new(dir.clone(), Box::new(MockStorage));
        let now = now_ms();
        seed_vault_record(&vault, "claude", "alice", now);
        assert!(vault.record_ping_result(
            "claude",
            "alice",
            json_obj! { "after" => json_obj! { "resetAtMs" => now - 1_000 } },
        ));
        let cd = Mutex::new(HashMap::new());
        let expired = make_card("claude-5h", Some(now - 1_000), false);
        let sent = AtomicUsize::new(0);
        let (res, _) = ping_account_and_verify_inner(
            &vault,
            "claude",
            "alice",
            Some(&expired),
            now,
            &cd,
            &[0],
            || {},
            |v, p, ak, n| ensure_fresh_token(v, p, ak, false, n),
            |_, _, _, _| {
                sent.fetch_add(1, Ordering::SeqCst);
                ok_outcome()
            },
            || Some(make_card("claude-5h", Some(now_ms() + 4 * 3_600_000), false)),
        );
        assert_eq!(sent.load(Ordering::SeqCst), 1);
        assert_eq!(res.get_bool("requestSent"), Some(true));
        assert_eq!(res.get_str("verificationState"), Some("started"));

        // Persisted expired snapshot alone (no card) also allows sending.
        let cd2 = Mutex::new(HashMap::new());
        assert!(vault.record_ping_result(
            "claude",
            "alice",
            json_obj! { "after" => json_obj! { "resetAtMs" => now - 1_000 } },
        ));
        let (res2, _) = ping_account_and_verify_inner(
            &vault,
            "claude",
            "alice",
            None,
            now,
            &cd2,
            &[0],
            || {},
            |v, p, ak, n| ensure_fresh_token(v, p, ak, false, n),
            |_, _, _, _| ok_outcome(),
            || Some(make_card("claude-5h", Some(now_ms() + 4 * 3_600_000), false)),
        );
        assert_eq!(res2.get_bool("requestSent"), Some(true));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_delay_enforces_sixty_second_cooldown() {
        let dir = temp_dir("uw_ping_pending_cd");
        let vault = SessionVault::new(dir.clone(), Box::new(MockStorage));
        let now = now_ms();
        seed_vault_record(&vault, "claude", "alice", now);
        let cd = Mutex::new(HashMap::new());
        let idle = make_card("claude-5h", None, false);
        let run = |at: i64, expect_send: bool| {
            ping_account_and_verify_inner(
                &vault,
                "claude",
                "alice",
                Some(&idle),
                at,
                &cd,
                &[0],
                || {},
                |v, p, ak, n| ensure_fresh_token(v, p, ak, false, n),
                |_, _, _, _| {
                    assert!(expect_send, "cooldown must reject before send");
                    ok_outcome()
                },
                || Some(make_card("claude-5h", None, false)),
            )
            .0
        };

        let first = run(now, true);
        assert_eq!(first.get_str("verificationState"), Some("pending_delay"));

        // Beyond the standard 10s but inside 60s: still rejected.
        let r30 = run(now + 30_000, false);
        assert_eq!(r30.get_bool("ok"), Some(false));
        assert!(r30.get_str("error").unwrap().contains("Please wait"));
        let r59 = run(now + 59_000, false);
        assert!(r59.get_str("error").unwrap().contains("Please wait"));

        // After 60s a retry is allowed again.
        let r61 = run(now + 61_000, true);
        assert_eq!(r61.get_str("verificationState"), Some("pending_delay"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn carried_pending_sync_and_exhausted_five_hour_block_ping_until_reset() {
        let dir = temp_dir("uw_ping_guard_pending_exhausted");
        let vault = SessionVault::new(dir.clone(), Box::new(MockStorage));
        let now = now_ms();
        seed_vault_record(&vault, "antigravity", "loggedout@example.com", now);
        let reset = now + (2 * 3_600 + 21 * 60) * 1_000;

        let make_ag_card = |rem: f64, reset_ms: Option<i64>, pending: bool, status: &str| {
            let reset_val = match reset_ms {
                Some(ms) => Json::Str(format_iso_utc(ms)),
                None => Json::Null,
            };
            json_obj! {
                "providerType" => "antigravity",
                "accountKey" => "loggedout@example.com",
                "status" => status,
                "isActiveAccount" => false,
                "hasPersistentSession" => true,
                "sections" => vec![json_obj! {
                    "id" => "gemini-models",
                    "buckets" => vec![
                        json_obj! {
                            "id" => "gemini-5h",
                            "label" => "5h Window",
                            "remainingPct" => rem,
                            "usedPct" => 100.0 - rem,
                            "windowSeconds" => 18000i64,
                            "resetAt" => reset_val,
                            "pendingSync" => pending,
                        },
                        json_obj! {
                            "id" => "gemini-weekly",
                            "label" => "Weekly",
                            "remainingPct" => 26.9,
                            "usedPct" => 73.1,
                            "windowSeconds" => 604800i64,
                            "resetAt" => format_iso_utc(now + 21 * 3_600_000),
                            "pendingSync" => pending,
                        },
                    ],
                }],
            }
        };

        // 1. Logged-out account with pendingSync=true, 0.3% (rounds to 0%), 2h 21m left:
        //    extract_timer_probe stays strict (timer_active=false for post-ping),
        //    while pre-ping anti-spam guard blocks sending.
        for (rem, status) in [(0.3, "live"), (0.0, "cached"), (65.0, "cached")] {
            let card = make_ag_card(rem, Some(reset), true, status);
            assert!(
                !extract_timer_probe(&card, now).timer_active,
                "post-ping probe must remain strict about !pending_sync"
            );
            let cd = Mutex::new(HashMap::new());
            let (res, updated) = ping_account_and_verify_inner(
                &vault,
                "antigravity",
                "loggedout@example.com",
                Some(&card),
                now,
                &cd,
                &[0],
                || unreachable!("must not harvest"),
                |_, _, _, _| unreachable!("must not refresh token"),
                |_, _, _, _| unreachable!("must not send"),
                || unreachable!("must not poll live"),
            );
            assert_eq!(res.get_bool("ok"), Some(true));
            assert_eq!(res.get_bool("requestSent"), Some(false));
            assert_eq!(res.get_str("verificationState"), Some("already_active"));
            assert!(updated.is_none());
        }

        // 2. Exhausted 0.3% without resetAt also blocks sending.
        let exhausted_no_reset = make_ag_card(0.3, None, true, "cached");
        let cd_no_reset = Mutex::new(HashMap::new());
        let (res_ex, _) = ping_account_and_verify_inner(
            &vault,
            "antigravity",
            "loggedout@example.com",
            Some(&exhausted_no_reset),
            now,
            &cd_no_reset,
            &[0],
            || unreachable!("must not harvest"),
            |_, _, _, _| unreachable!("must not refresh token"),
            |_, _, _, _| unreachable!("must not send"),
            || unreachable!("must not poll live"),
        );
        assert_eq!(res_ex.get_bool("requestSent"), Some(false));
        assert_eq!(res_ex.get_str("verificationState"), Some("already_active"));

        // 3. Once resetAt has passed, sending is allowed again.
        let expired_exhausted = make_ag_card(0.3, Some(now - 1_000), true, "cached");
        let cd_exp = Mutex::new(HashMap::new());
        let (res_exp, _) = ping_account_and_verify_inner(
            &vault,
            "antigravity",
            "loggedout@example.com",
            Some(&expired_exhausted),
            now,
            &cd_exp,
            &[0],
            || {},
            |v, p, ak, n| ensure_fresh_token(v, p, ak, false, n),
            |_, _, _, _| ok_outcome(),
            || Some(make_ag_card(100.0, Some(now_ms() + 4 * 3_600_000), false, "live")),
        );
        assert_eq!(res_exp.get_bool("requestSent"), Some(true));
        assert_eq!(res_exp.get_str("verificationState"), Some("started"));

        let _ = fs::remove_dir_all(&dir);
    }
}
