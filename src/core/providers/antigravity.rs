//! Google Antigravity IDE Provider
//!
//! Accuracy improvements over upstream:
//! - Filters daemon `hub_*.json` files by LIVE PID (`is_pid_alive`) before any network call
//!   so stale hub files never waste timeout budgets or hide active sessions.
//! - Probes live hubs in parallel (HTTP first, then HTTPS) instead of sequential 1.5s timeouts.
//! - Preserves 0.1% fractional precision (no premature rounding to 100% when 98.6%).
//! - Never defaults missing `remainingFraction` to 100% (reports `null` honestly).
//! - Flags 5h buckets that are effectively gated when the matching Weekly bucket is exhausted (0%).
//! - Exposes authoritative ISO reset timestamps and AI Credits availability.
//! - Supports T3 Code isolated per-account OAuth tokens, switch-safety, direct Cloud Code API,
//!   `agy` CLI double-verified weekly checks, running `language_server` fallback, headless
//!   `language_server` fallback, verified weekly carry-forward, and remembered accounts.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::core::account_registry::AccountRegistry;
use crate::json::Json;
use crate::json_obj;
use crate::time::{now_ms, to_iso_string_json, to_timestamp_ms_json, to_timestamp_ms_str};
use crate::utils::{
    clamp_pct, format_account_handle, format_int_commas, make_account_card_id,
    percent_encode_component, read_json_safe, short_hash, slugify, write_json_safe,
};
use crate::platform::http::json_request;
use crate::platform::paths::{user_config_root, user_local_data_root};
use crate::platform::process::{
    find_processes_matching, get_listening_tcp_port_pids, is_pid_alive, run_hidden_cmd,
    spawn_hidden_command,
};

const T3_OAUTH_CACHE_MS: i64 = 45 * 1000;
const CLOUDCODE_HOST: &str = "daily-cloudcode-pa.googleapis.com";
const RPC_SUMMARY_PATH: &str =
    "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary";
const RPC_USER_STATUS_PATH: &str =
    "/exa.language_server_pb.LanguageServerService/GetUserStatus";

#[derive(Clone, Debug, Default)]
pub struct AntigravityFetchOpts {
    pub force: bool,
    pub refresh_antigravity: bool,
}

#[derive(Clone, Debug)]
struct T3Account {
    email: String,
    profiles: Vec<String>,
    access_token: String,
    exp_ms: i64,
}

#[derive(Clone, Debug)]
struct DaemonHub {
    #[allow(dead_code)]
    pid: u32,
    csrf_token: String,
    http_port: Option<u16>,
    https_port: Option<u16>,
    mtime_ms: i64,
}

#[derive(Clone, Debug)]
struct FetchHit {
    summary: Json,
    user: Json,
    source: String,
    fetched_at: Option<i64>,
}

fn default_rpc_body() -> Json {
    json_obj! {
        "metadata" => json_obj! {
            "ideName" => "antigravity",
            "extensionName" => "live-usage-watch",
            "locale" => "en",
        }
    }
}

fn non_empty_str(val: Option<&str>) -> Option<&str> {
    val.map(str::trim).filter(|s| !s.is_empty())
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    haystack
        .to_ascii_lowercase()
        .contains(&needle.to_ascii_lowercase())
}

fn contains_five_hour(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if &bytes[i..i + 4] == b"five" {
            let mut j = i + 4;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if bytes[j..].starts_with(b"hour") {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn contains_word_free(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if &bytes[i..i + 4] == b"free" {
            let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let after_ok = i + 4 == bytes.len() || !bytes[i + 4].is_ascii_alphanumeric();
            if before_ok && after_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn strip_trailing_ci<'a>(s: &'a str, suffix: &str) -> Option<&'a str> {
    if s.len() < suffix.len() {
        return None;
    }
    let split = s.len() - suffix.len();
    if !s.is_char_boundary(split) {
        return None;
    }
    if s[split..].eq_ignore_ascii_case(suffix) {
        Some(&s[..split])
    } else {
        None
    }
}

pub fn shorten_bucket_name(display_name: &str, bucket_id: &str) -> String {
    let id = bucket_id.to_ascii_lowercase();
    let raw = display_name.trim();
    if id.contains("5h") || contains_five_hour(raw) {
        return "5h Window".to_string();
    }
    if id.contains("weekly") || contains_ascii_ci(raw, "weekly") {
        if contains_ascii_ci(raw, "argon") {
            return "Argon Weekly".to_string();
        }
        return "Weekly".to_string();
    }
    let mut cleaned = raw;
    if let Some(before) = strip_trailing_ci(cleaned, "remaining") {
        let trimmed = before.trim_end();
        if let Some(before_limit) = strip_trailing_ci(trimmed, "limit") {
            cleaned = before_limit.trim_end();
        } else {
            cleaned = trimmed;
        }
    }
    if cleaned.is_empty() {
        "Quota".to_string()
    } else {
        cleaned.to_string()
    }
}

pub fn extract_csrf_token(cmd_line: &str) -> Option<String> {
    if cmd_line.is_empty() {
        return None;
    }
    let lower = cmd_line.to_ascii_lowercase();
    let bytes = cmd_line.as_bytes();
    for flag in ["--csrf_token", "--csrf-token"] {
        let mut search = 0usize;
        while let Some(rel) = lower[search..].find(flag) {
            let mut idx = search + rel + flag.len();
            if idx >= bytes.len() {
                break;
            }
            if bytes[idx] == b'=' {
                idx += 1;
            } else if bytes[idx].is_ascii_whitespace() {
                while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
                    idx += 1;
                }
            } else {
                search = idx;
                continue;
            }
            if idx < bytes.len() && (bytes[idx] == b'"' || bytes[idx] == b'\'') {
                idx += 1;
            }
            let start = idx;
            while idx < bytes.len()
                && (bytes[idx].is_ascii_alphanumeric() || bytes[idx] == b'_' || bytes[idx] == b'-')
            {
                idx += 1;
            }
            if idx - start >= 8 {
                return Some(cmd_line[start..idx].to_string());
            }
            search = idx;
        }
    }
    None
}

fn extract_port_arg(cmd_line: &str) -> Option<u16> {
    if cmd_line.is_empty() {
        return None;
    }
    let lower = cmd_line.to_ascii_lowercase();
    let bytes = cmd_line.as_bytes();
    for flag in [
        "--hub_port",
        "--hub-port",
        "--extension_server_port",
        "--extension_server-port",
        "--http_port",
        "--http-port",
    ] {
        let mut search = 0usize;
        while let Some(rel) = lower[search..].find(flag) {
            let mut idx = search + rel + flag.len();
            if idx >= bytes.len() {
                break;
            }
            if bytes[idx] == b'=' {
                idx += 1;
            } else if bytes[idx].is_ascii_whitespace() {
                while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
                    idx += 1;
                }
            } else {
                search = idx;
                continue;
            }
            if idx < bytes.len() && (bytes[idx] == b'"' || bytes[idx] == b'\'') {
                idx += 1;
            }
            let start = idx;
            while idx < bytes.len() && bytes[idx].is_ascii_digit() {
                idx += 1;
            }
            let len = idx - start;
            if (2..=5).contains(&len) {
                if let Ok(p) = cmd_line[start..idx].parse::<u16>() {
                    return Some(p);
                }
            }
            search = idx;
        }
    }
    None
}

fn parse_random_port_line(line: &str) -> (Option<u16>, Option<u16>) {
    let lower = line.to_ascii_lowercase();
    let needle = "listening on random port at ";
    let mut http_port = None;
    let mut https_port = None;
    let mut search = 0usize;
    while let Some(rel) = lower[search..].find(needle) {
        let mut idx = search + rel + needle.len();
        let bytes = lower.as_bytes();
        let num_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx > num_start {
            if let Ok(port) = lower[num_start..idx].parse::<u16>() {
                let rest = &lower[idx..];
                if rest.starts_with(" for https") {
                    let after = &rest[" for https".len()..];
                    if after.is_empty() || !after.as_bytes()[0].is_ascii_alphanumeric() {
                        https_port = Some(port);
                    }
                } else if rest.starts_with(" for http") {
                    let after = &rest[" for http".len()..];
                    if after.is_empty() || !after.as_bytes()[0].is_ascii_alphanumeric() {
                        http_port = Some(port);
                    }
                }
            }
        }
        search = idx.max(search + 1);
    }
    (http_port, https_port)
}

fn matches_cli_login(status: &str, email: &str) -> bool {
    let target = email.trim().to_ascii_lowercase();
    if target.is_empty() {
        return false;
    }
    let lower = status.to_ascii_lowercase();
    let needle = "signed in as";
    let Some(pos) = lower.find(needle) else {
        return false;
    };
    let rest = &lower[pos + needle.len()..];
    if !rest.starts_with(char::is_whitespace) {
        return false;
    }
    let token = rest.split_whitespace().next().unwrap_or("");
    token.contains('@') && token == target
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn parse_int_lossy(val: Option<&Json>) -> i64 {
    match val {
        Some(Json::Num(n)) if n.is_finite() => *n as i64,
        Some(Json::Str(s)) => {
            let trimmed = s.trim();
            let mut end = 0usize;
            for (i, b) in trimmed.bytes().enumerate() {
                if (i == 0 && (b == b'-' || b == b'+')) || b.is_ascii_digit() {
                    end = i + 1;
                } else {
                    break;
                }
            }
            trimmed[..end].parse::<i64>().unwrap_or(0)
        }
        _ => 0,
    }
}

fn format_section_id(display_name: &str) -> String {
    let base = if display_name.is_empty() {
        "antigravity"
    } else {
        display_name
    };
    let s = slugify(base);
    if s.is_empty() {
        "antigravity".to_string()
    } else {
        s
    }
}

pub fn extract_subscription_from_user_status(user_status: &Json, now: i64) -> Json {
    if !user_status.is_object() {
        return Json::Null;
    }
    let plan_status = user_status.get("planStatus");
    let plan_info = plan_status.and_then(|p| p.get("planInfo"));
    let tier = user_status.get("userTier");

    let ends_at = [
        plan_status.and_then(|p| p.get("nextBillingDate")),
        plan_status.and_then(|p| p.get("renewalDate")),
        plan_status.and_then(|p| p.get("currentPeriodEnd")),
        plan_status.and_then(|p| p.get("subscriptionEndTime")),
        plan_status.and_then(|p| p.get("expiresAt")),
        plan_info.and_then(|p| p.get("nextBillingDate")),
        plan_info.and_then(|p| p.get("subscriptionEndTime")),
        tier.and_then(|t| t.get("renewalDate")),
        tier.and_then(|t| t.get("expiresAt")),
    ]
    .into_iter()
    .flatten()
    .find_map(to_iso_string_json);

    let Some(ends_at) = ends_at else {
        return Json::Null;
    };
    let ends_ms = to_timestamp_ms_str(&ends_at);
    let status = if ends_ms.map_or(false, |ms| ms <= now) {
        "expired"
    } else {
        "active"
    };
    let period_start = plan_status
        .and_then(|p| p.get("currentPeriodStart").or_else(|| p.get("billingCycleStart")))
        .and_then(to_iso_string_json);
    let will_renew = plan_status.and_then(|p| p.get_bool("willRenew"));

    json_obj! {
        "status" => status,
        "endsAt" => ends_at,
        "periodStart" => period_start,
        "billingPeriod" => Json::Null,
        "willRenew" => will_renew,
        "estimated" => false,
        "source" => "api",
        "actionUrl" => "https://one.google.com/settings",
    }
}

/// Applies the same verified, unexpired weekly carry-forward rule as JS `fetchAll`:
/// only verified readings from the same account (`accountKey` + `accountEmail`) with
/// an unexpired `resetAt` and `checkedAt` within 7 days can fill a `pendingSync` weekly row.
pub(crate) fn apply_verified_weekly_carry_forward(
    card: &mut Json,
    key: &str,
    previous: Option<&Json>,
    source: &str,
    fetched_at: Option<i64>,
    now: i64,
) {
    if let Some(prev) = previous {
        let prev_key_ok = prev.get_str("accountKey") == Some(key);
        let prev_email_ok = prev
            .get_str("accountEmail")
            .map(|e| e.to_ascii_lowercase() == key)
            .unwrap_or(false);

        if prev_key_ok && prev_email_ok {
            let old_weekly = prev
                .get("sections")
                .and_then(|s| s.as_array())
                .and_then(|secs| secs.iter().find(|s| s.get_str("id") == Some("gemini-models")))
                .and_then(|s| s.get("buckets"))
                .and_then(|b| b.as_array())
                .and_then(|bks| bks.iter().find(|b| b.get_str("id") == Some("gemini-weekly")));

            if let Some(old) = old_weekly {
                let checked_at = old.get_i64("lastVerifiedAt").or_else(|| {
                    if prev.get_str("source") == Some("local_rpc") {
                        prev.get_i64("fetchedAt")
                    } else {
                        None
                    }
                });
                let old_rem = old.get_f64("remainingPct");
                let old_reset_ms = old.get("resetAt").and_then(to_timestamp_ms_json);

                if let (Some(checked), Some(rem), Some(reset_ms)) =
                    (checked_at, old_rem, old_reset_ms)
                {
                    if checked <= now && reset_ms > now && (now - checked) < 7 * 86_400_000 {
                        let old_used = old.get("usedPct").cloned().unwrap_or(Json::Null);
                        let old_reset = old.get("resetAt").cloned().unwrap_or(Json::Null);
                        if let Some(secs) = card.get_mut("sections").and_then(|s| s.as_array_mut())
                        {
                            if let Some(sec) = secs
                                .iter_mut()
                                .find(|s| s.get_str("id") == Some("gemini-models"))
                            {
                                if let Some(bks) =
                                    sec.get_mut("buckets").and_then(|b| b.as_array_mut())
                                {
                                    if let Some(weekly) = bks
                                        .iter_mut()
                                        .find(|b| b.get_bool("pendingSync") == Some(true))
                                    {
                                        weekly.set("remainingPct", Json::from(rem));
                                        weekly.set("usedPct", old_used);
                                        weekly.set("resetAt", old_reset);
                                        weekly.set("lastVerifiedAt", Json::from(checked));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if source != "t3_oauth_cache" {
        if let Some(secs) = card.get_mut("sections").and_then(|s| s.as_array_mut()) {
            if let Some(sec) = secs
                .iter_mut()
                .find(|s| s.get_str("id") == Some("gemini-models"))
            {
                if let Some(bks) = sec.get_mut("buckets").and_then(|b| b.as_array_mut()) {
                    if let Some(weekly) = bks
                        .iter_mut()
                        .find(|b| b.get_str("id") == Some("gemini-weekly"))
                    {
                        let is_pending = weekly.get_bool("pendingSync") == Some(true);
                        if !is_pending && weekly.get_f64("remainingPct").is_some() {
                            weekly.set("lastVerifiedAt", Json::from(fetched_at.unwrap_or(now)));
                        }
                    }
                }
            }
        }
    }
}

pub struct AntigravityProvider {
    pub cache_dir: PathBuf,
    pub home_dir: PathBuf,
    pub t3_root: PathBuf,
}

impl AntigravityProvider {
    pub fn new(cache_dir: PathBuf, home_dir: Option<PathBuf>) -> Self {
        let home = home_dir.unwrap_or_else(crate::utils::home_dir);
        let t3_root = home
            .join(".t3")
            .join("userdata")
            .join("providers")
            .join("antigravity");
        Self {
            cache_dir,
            home_dir: home,
            t3_root,
        }
    }

    fn discover_t3_antigravity_tokens(&self) -> Vec<T3Account> {
        let mut accounts: Vec<T3Account> = Vec::new();
        let mut by_email: HashMap<String, usize> = HashMap::new();
        if !self.t3_root.exists() {
            return accounts;
        }
        let Ok(entries) = fs::read_dir(&self.t3_root) else {
            return accounts;
        };
        let mut subs: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        subs.sort();

        for sub in subs {
            let sub_dir = self.t3_root.join(&sub);
            let mut profile_email: Option<String> = None;
            let tok_candidates = [
                sub_dir
                    .join("antigravity-acp")
                    .join("antigravity-oauth-token"),
                sub_dir
                    .join("usage-home")
                    .join(".gemini")
                    .join("antigravity-cli")
                    .join("antigravity-oauth-token"),
            ];

            for tf in tok_candidates {
                let Some(parsed) = read_json_safe(&tf) else {
                    continue;
                };
                let email = parsed
                    .get_str("id_token_email")
                    .or_else(|| parsed.get_str("email"));
                let access_token = parsed
                    .get("token")
                    .and_then(|t| t.get_str("access_token"))
                    .or_else(|| parsed.get_str("access_token"));
                let (Some(email), Some(access_token)) = (email, access_token) else {
                    continue;
                };
                if !email.contains('@') || access_token.trim().is_empty() {
                    continue;
                }
                let norm_email = email.trim().to_ascii_lowercase();
                // The ACP identity owns the chat. A stale usage profile may still
                // describe the previous account after a switch.
                if let Some(ref pe) = profile_email {
                    if pe != &norm_email {
                        continue;
                    }
                }
                profile_email = Some(norm_email.clone());

                let exp_ms = parsed
                    .get("token")
                    .and_then(|t| t.get("expiry").or_else(|| t.get("expiry_date")))
                    .and_then(to_timestamp_ms_json)
                    .unwrap_or(0);

                if let Some(&idx) = by_email.get(&norm_email) {
                    let prev = &mut accounts[idx];
                    if !prev.profiles.iter().any(|p| p == &sub) {
                        prev.profiles.push(sub.clone());
                    }
                    if exp_ms > prev.exp_ms {
                        prev.access_token = access_token.trim().to_string();
                        prev.exp_ms = exp_ms;
                    }
                } else {
                    let idx = accounts.len();
                    accounts.push(T3Account {
                        email: norm_email.clone(),
                        profiles: vec![sub.clone()],
                        access_token: access_token.trim().to_string(),
                        exp_ms,
                    });
                    by_email.insert(norm_email, idx);
                }
            }
        }
        accounts
    }

    /// Pure cross-validation of an `agy` CLI weekly reading:
    /// verifies the CLI login matches `email` both BEFORE and AFTER reading `usage --json`,
    /// checks the weekly fraction is in `[0, 1]` and unexpired, and cross-checks the CLI
    /// `gemini-5h` reading against the live OAuth `five_hour_rem` (±0.02) and `five_hour_reset_ms` (±60s).
    pub fn verified_cli_weekly_check(
        email: &str,
        five_hour_rem: f64,
        five_hour_reset_ms: i64,
        before_status: &str,
        usage_json: &Json,
        after_status: &str,
        now: i64,
    ) -> Option<(f64, Option<String>)> {
        if !matches_cli_login(before_status, email) {
            return None;
        }
        if usage_json.get_str("status") != Some("SUCCESS") {
            return None;
        }
        let command = usage_json.get("command")?;
        if command.get_str("name") != Some("usage") {
            return None;
        }
        let groups = command
            .get("data")
            .and_then(|d| d.get("groups"))
            .and_then(|g| g.as_array())?;
        let buckets = groups
            .iter()
            .find(|g| {
                g.get_str("name")
                    .map(|n| n.eq_ignore_ascii_case("gemini models"))
                    .unwrap_or(false)
            })
            .and_then(|g| g.get("buckets"))
            .and_then(|b| b.as_array())?;

        let weekly = buckets
            .iter()
            .find(|b| b.get_str("id") == Some("gemini-weekly"))?;
        let session = buckets
            .iter()
            .find(|b| b.get_str("id") == Some("gemini-5h"))?;

        if !five_hour_rem.is_finite() {
            return None;
        }
        let weekly_rem = weekly.get_f64("remaining_fraction")?;
        if !(0.0..=1.0).contains(&weekly_rem) {
            return None;
        }
        let session_rem = session.get_f64("remaining_fraction")?;

        let weekly_reset = weekly
            .get_str("reset_time")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(rt) = weekly_reset {
            let rt_ms = to_timestamp_ms_str(rt)?;
            if rt_ms <= now {
                return None;
            }
        }

        if five_hour_reset_ms > 0 {
            let session_rt = session.get_str("reset_time")?;
            let session_rt_ms = to_timestamp_ms_str(session_rt)?;
            if (session_rt_ms - five_hour_reset_ms).abs() > 60_000 {
                return None;
            }
        }

        if (session_rem - five_hour_rem).abs() > 0.02 {
            return None;
        }
        if !matches_cli_login(after_status, email) {
            return None;
        }

        Some((weekly_rem, weekly_reset.map(|s| s.to_string())))
    }

    fn run_agy_command(home: &Path, args: &[&str], timeout_ms: u32) -> Option<String> {
        let bin = if cfg!(windows) { "agy.exe" } else { "agy" };
        let home_str = home.to_string_lossy().into_owned();
        let envs = [
            ("HOME", home_str.as_str()),
            ("USERPROFILE", home_str.as_str()),
            ("AGY_CLI_DISABLE_AUTO_UPDATE", "true"),
        ];
        let out = run_hidden_cmd(Path::new(bin), args, Some(home), &envs, timeout_ms, false);
        if out.ok && !out.timed_out {
            Some(out.stdout)
        } else {
            None
        }
    }

    fn read_cli_weekly(&self, acct: &T3Account, five_hour: &Json, now: i64) -> Option<Json> {
        let profile = acct.profiles.iter().find(|id| is_hex64(id))?;
        let home = self.t3_root.join(profile).join("usage-home");
        if !home.exists() {
            return None;
        }
        let five_hour_rem = five_hour.get_f64("remainingFraction")?;
        let five_hour_reset_ms = five_hour
            .get("resetTime")
            .and_then(to_timestamp_ms_json)
            .unwrap_or(0);

        let before_status = Self::run_agy_command(&home, &["login", "--status"], 5000)?;
        if !matches_cli_login(&before_status, &acct.email) {
            return None;
        }
        let usage_raw = Self::run_agy_command(&home, &["usage", "--json"], 5000)?;
        let usage_json = Json::parse(&usage_raw).ok()?;
        let after_status = Self::run_agy_command(&home, &["login", "--status"], 5000)?;

        let (weekly_rem, weekly_reset) = Self::verified_cli_weekly_check(
            &acct.email,
            five_hour_rem,
            five_hour_reset_ms,
            &before_status,
            &usage_json,
            &after_status,
            now,
        )?;

        Some(json_obj! {
            "bucketId" => "gemini-weekly",
            "displayName" => "Weekly Limit Remaining",
            "remainingFraction" => weekly_rem,
            "resetTime" => weekly_reset,
        })
    }

    fn fetch_t3_account_direct_oauth(
        &self,
        acct: &T3Account,
        force: bool,
        now: i64,
    ) -> Option<FetchHit> {
        if acct.email.is_empty() || acct.access_token.is_empty() {
            return None;
        }
        let cache_file = self
            .cache_dir
            .join(format!("ag_oauth_{}.json", short_hash(&acct.email, 10)));

        if !force {
            if let Some(cached) = read_json_safe(&cache_file) {
                if let (Some(fetched_at), Some(summary)) =
                    (cached.get_i64("fetchedAt"), cached.get("summary"))
                {
                    if fetched_at > 0 && (now - fetched_at) < T3_OAUTH_CACHE_MS {
                        return Some(FetchHit {
                            summary: summary.clone(),
                            user: cached.get("user").cloned().unwrap_or_else(Json::object),
                            source: "t3_oauth".to_string(),
                            fetched_at: Some(fetched_at),
                        });
                    }
                }
            }
        }

        let auth_header = format!("Bearer {}", acct.access_token);
        let headers = [
            ("Authorization", auth_header.as_str()),
            ("Content-Type", "application/json"),
            ("User-Agent", "antigravity/1.5.30"),
        ];

        let load_body = json_obj! {
            "metadata" => json_obj! {
                "ideType" => "ANTIGRAVITY",
            }
        };
        let load_url = format!("https://{}/v1internal:loadCodeAssist", CLOUDCODE_HOST);
        let load_res = json_request("POST", &load_url, &headers, Some(&load_body), 4500, true);
        let load_json_opt = if load_res.ok { load_res.json() } else { None };

        let Some(load_json) = load_json_opt else {
            if let Some(stale) = read_json_safe(&cache_file) {
                if let Some(summary) = stale.get("summary") {
                    return Some(FetchHit {
                        summary: summary.clone(),
                        user: stale.get("user").cloned().unwrap_or_else(Json::object),
                        source: "t3_oauth_cache".to_string(),
                        fetched_at: None,
                    });
                }
            }
            return None;
        };

        let project = non_empty_str(load_json.get_str("cloudaicompanionProject"))
            .unwrap_or("aicode-consumers")
            .to_string();
        let proj_body = json_obj! { "project" => project };

        let models_url = format!("https://{}/v1internal:fetchAvailableModels", CLOUDCODE_HOST);
        let summary_url = format!(
            "https://{}/v1internal:retrieveUserQuotaSummary",
            CLOUDCODE_HOST
        );
        let quota_url = format!("https://{}/v1internal:retrieveUserQuota", CLOUDCODE_HOST);

        let (models_res, summary_res, quota_res) = thread::scope(|s| {
            let t_models = s.spawn(|| {
                json_request("POST", &models_url, &headers, Some(&proj_body), 4500, true)
            });
            let t_summary = s.spawn(|| {
                json_request("POST", &summary_url, &headers, Some(&proj_body), 4500, true)
            });
            let t_quota = s.spawn(|| {
                json_request("POST", &quota_url, &headers, Some(&proj_body), 4500, true)
            });
            (
                t_models.join().ok(),
                t_summary.join().ok(),
                t_quota.join().ok(),
            )
        });

        let models_json = models_res
            .as_ref()
            .filter(|r| r.ok)
            .and_then(|r| r.json());
        let summary_json = summary_res.as_ref().and_then(|r| r.json());
        let quota_json = quota_res.as_ref().and_then(|r| r.json());

        let mut groups: Vec<Json> = Vec::new();

        // Check retrieveUserQuota buckets for any Gemini weekly entry
        let gemini_quota_weekly = quota_json
            .as_ref()
            .and_then(|j| j.get("buckets"))
            .and_then(|b| b.as_array())
            .and_then(|buckets| {
                buckets.iter().find(|b| {
                    let model_bucket = format!(
                        "{} {}",
                        b.get_str("modelId").unwrap_or(""),
                        b.get_str("bucketId").unwrap_or("")
                    )
                    .to_ascii_lowercase();
                    let window_id = format!(
                        "{} {} {}",
                        b.get_str("tokenType").unwrap_or(""),
                        b.get_str("window").unwrap_or(""),
                        b.get_str("bucketId").unwrap_or("")
                    )
                    .to_ascii_lowercase();
                    model_bucket.contains("gemini")
                        && (window_id.contains("week") || window_id.contains("7d"))
                        && b.get_f64("remainingFraction").is_some()
                })
            });

        // 1. Gemini Models group from fetchAvailableModels
        if let Some(models_obj) = models_json
            .as_ref()
            .and_then(|j| j.get("models"))
            .and_then(|m| m.as_object())
        {
            let mut gemini_entries: Vec<(f64, &Json)> = models_obj
                .iter()
                .filter_map(|(id, m)| {
                    if !id.to_ascii_lowercase().starts_with("gemini") {
                        return None;
                    }
                    let qi = m.get("quotaInfo")?;
                    let rem = qi.get_f64("remainingFraction")?;
                    Some((rem, qi))
                })
                .collect();

            if !gemini_entries.is_empty() {
                gemini_entries
                    .sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
                let (rem, picked) = gemini_entries[0];
                let mut gemini_buckets = vec![json_obj! {
                    "bucketId" => "gemini-5h",
                    "displayName" => "Five Hour Limit Remaining",
                    "remainingFraction" => rem,
                    "resetTime" => picked.get("resetTime").cloned().unwrap_or(Json::Null),
                }];
                if let Some(gq) = gemini_quota_weekly {
                    if let Some(w_rem) = gq.get_f64("remainingFraction") {
                        gemini_buckets.push(json_obj! {
                            "bucketId" => "gemini-weekly",
                            "displayName" => "Weekly Limit Remaining",
                            "remainingFraction" => w_rem,
                            "resetTime" => gq.get("resetTime").cloned().unwrap_or(Json::Null),
                        });
                    }
                }
                groups.push(json_obj! {
                    "displayName" => "Gemini Models",
                    "buckets" => gemini_buckets,
                });
            }
        }

        // 2. Claude and GPT models group (or additional groups) from retrieveUserQuotaSummary
        if let Some(api_groups) = summary_json
            .as_ref()
            .and_then(|j| j.get("groups"))
            .and_then(|g| g.as_array())
        {
            for g in api_groups {
                let Some(g_buckets) = g.get("buckets").and_then(|b| b.as_array()) else {
                    continue;
                };
                if g_buckets.is_empty() {
                    continue;
                }
                let g_name = g.get_str("displayName").unwrap_or("");
                if let Some(existing) = groups.iter_mut().find(|x| {
                    x.get_str("displayName")
                        .map(|n| n.eq_ignore_ascii_case(g_name))
                        .unwrap_or(false)
                }) {
                    if let Some(ex_buckets) = existing
                        .get_mut("buckets")
                        .and_then(|b| b.as_array_mut())
                    {
                        // A partial summary must not erase a window from the other quota source.
                        for bucket in g_buckets {
                            let bid = bucket.get_str("bucketId");
                            if let Some(pos) =
                                ex_buckets.iter().position(|b| b.get_str("bucketId") == bid)
                            {
                                if bucket.get_f64("remainingFraction").is_some() {
                                    ex_buckets[pos] = bucket.clone();
                                }
                            } else {
                                ex_buckets.push(bucket.clone());
                            }
                        }
                    }
                } else {
                    groups.push(g.clone());
                }
            }
        }

        if groups.is_empty() {
            return None;
        }

        // Fill missing Gemini weekly via double-verified `agy` CLI check
        if let Some(gemini) = groups.iter_mut().find(|g| {
            g.get_str("displayName")
                .map(|n| n.eq_ignore_ascii_case("gemini models"))
                .unwrap_or(false)
        }) {
            let five_hour = gemini
                .get("buckets")
                .and_then(|b| b.as_array())
                .and_then(|bks| bks.iter().find(|b| b.get_str("bucketId") == Some("gemini-5h")))
                .cloned();
            let has_weekly = gemini
                .get("buckets")
                .and_then(|b| b.as_array())
                .map(|bks| {
                    bks.iter().any(|b| {
                        contains_ascii_ci(b.get_str("bucketId").unwrap_or(""), "week")
                            && b.get_f64("remainingFraction").is_some()
                    })
                })
                .unwrap_or(false);

            if let Some(fh) = five_hour {
                if !has_weekly {
                    if let Some(weekly) = self.read_cli_weekly(acct, &fh, now) {
                        let w_id = weekly.get_str("bucketId").map(|s| s.to_string());
                        if let Some(bks) =
                            gemini.get_mut("buckets").and_then(|b| b.as_array_mut())
                        {
                            bks.retain(|b| b.get_str("bucketId") != w_id.as_deref());
                            bks.push(weekly);
                        }
                    }
                }
            }
        }

        let paid_tier = load_json.get("paidTier");
        let cur_tier = load_json.get("currentTier");
        let raw_tier_name = paid_tier
            .and_then(|t| t.get_str("name"))
            .or_else(|| cur_tier.and_then(|t| t.get_str("name")))
            .unwrap_or("Pro");
        let tier_id_raw = paid_tier
            .and_then(|t| t.get_str("id"))
            .or_else(|| cur_tier.and_then(|t| t.get_str("id")))
            .unwrap_or("");

        let plan_name = if contains_ascii_ci(raw_tier_name, "ultra") {
            "Ultra".to_string()
        } else if contains_ascii_ci(raw_tier_name, "pro") {
            "Pro".to_string()
        } else if contains_ascii_ci(tier_id_raw, "free") {
            "Free".to_string()
        } else {
            raw_tier_name.to_string()
        };

        let summary = json_obj! { "groups" => groups };
        let user = json_obj! {
            "userStatus" => json_obj! {
                "email" => acct.email.clone(),
                "planStatus" => json_obj! {
                    "planInfo" => json_obj! {
                        "planName" => plan_name,
                    }
                },
                "userTier" => json_obj! {
                    "id" => tier_id_raw,
                }
            }
        };

        let cache_obj = json_obj! {
            "fetchedAt" => now,
            "summary" => summary.clone(),
            "user" => user.clone(),
        };
        write_json_safe(&cache_file, &cache_obj);

        Some(FetchHit {
            summary,
            user,
            source: "t3_oauth".to_string(),
            fetched_at: None,
        })
    }

    pub fn get_daemon_dirs(&self) -> Vec<PathBuf> {
        let user_profile = std::env::var("USERPROFILE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.home_dir.clone());
        let local_app = user_local_data_root(None);
        let app_data = user_config_root(None);

        let candidates = [
            self.home_dir
                .join(".gemini")
                .join("antigravity")
                .join("daemon"),
            user_profile
                .join(".gemini")
                .join("antigravity")
                .join("daemon"),
            local_app.join("Antigravity").join("daemon"),
            local_app.join("antigravity").join("daemon"),
            app_data.join("Antigravity").join("daemon"),
            app_data.join("antigravity").join("daemon"),
            self.home_dir.join(".antigravity").join("daemon"),
        ];

        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for dir in candidates {
            let key = if cfg!(target_os = "linux") {
                dir.to_string_lossy().into_owned()
            } else {
                dir.to_string_lossy().to_ascii_lowercase()
            };
            if seen.insert(key) && dir.exists() {
                out.push(dir);
            }
        }
        out
    }

    fn find_live_daemon_hubs(&self) -> Vec<DaemonHub> {
        let listening = get_listening_tcp_port_pids();
        let port_owned_by = |port: u16, pid: u32| -> bool {
            match &listening {
                Some(map) => map.get(&port).map(|pids| pids.contains(&pid)).unwrap_or(false),
                None => true,
            }
        };
        let mut live = Vec::new();
        for dir in self.get_daemon_dirs() {
            let Ok(rd) = fs::read_dir(&dir) else {
                continue;
            };
            let mut entries = Vec::new();
            for item in rd.flatten() {
                let name = item.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
                if !name_str.starts_with("hub_") || !name_str.ends_with(".json") {
                    continue;
                }
                let full = item.path();
                let Ok(meta) = fs::metadata(&full) else {
                    continue;
                };
                let mtime_ms = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                let Some(data) = read_json_safe(&full) else {
                    continue;
                };
                let Some(csrf) = non_empty_str(data.get_str("csrfToken")) else {
                    continue;
                };
                let Some(pid) = data.get_i64("pid").and_then(|p| u32::try_from(p).ok()) else {
                    continue;
                };
                if pid == 0 || !is_pid_alive(pid) {
                    continue;
                }
                let http_port = data
                    .get_i64("httpPort")
                    .and_then(|p| u16::try_from(p).ok())
                    .filter(|&p| p > 0 && port_owned_by(p, pid));
                let https_port = data
                    .get_i64("httpsPort")
                    .and_then(|p| u16::try_from(p).ok())
                    .filter(|&p| p > 0 && port_owned_by(p, pid));
                if http_port.is_none() && https_port.is_none() {
                    continue;
                }
                entries.push(DaemonHub {
                    pid,
                    csrf_token: csrf.to_string(),
                    http_port,
                    https_port,
                    mtime_ms,
                });
            }
            entries.sort_by(|a, b| b.mtime_ms.cmp(&a.mtime_ms));
            live.extend(entries);
        }
        live
    }

    fn rpc_call(
        port: u16,
        token: &str,
        rpc_path: &str,
        use_https: bool,
    ) -> crate::platform::http::HttpResponse {
        let scheme = if use_https { "https" } else { "http" };
        let url = format!("{}://127.0.0.1:{}{}", scheme, port, rpc_path);
        let headers = [
            ("Content-Type", "application/json"),
            ("x-codeium-csrf-token", token),
        ];
        let body = default_rpc_body();
        json_request("POST", &url, &headers, Some(&body), 1800, false)
    }

    fn query_hub(hub: &DaemonHub) -> Option<FetchHit> {
        let mut attempts: Vec<(u16, bool)> = Vec::new();
        if let Some(p) = hub.http_port {
            attempts.push((p, false));
        }
        if let Some(p) = hub.https_port {
            attempts.push((p, true));
        }

        for (port, is_https) in attempts {
            let (sum_res, user_res) = thread::scope(|s| {
                let t1 = s.spawn(|| Self::rpc_call(port, &hub.csrf_token, RPC_SUMMARY_PATH, is_https));
                let t2 = s.spawn(|| {
                    Self::rpc_call(port, &hub.csrf_token, RPC_USER_STATUS_PATH, is_https)
                });
                (t1.join().ok(), t2.join().ok())
            });
            if let Some(sum) = sum_res {
                if sum.ok {
                    if let Some(summary) = sum.json() {
                        let user = user_res
                            .and_then(|u| if u.ok { u.json() } else { None })
                            .unwrap_or_else(Json::object);
                        return Some(FetchHit {
                            summary,
                            user,
                            source: "local_rpc".to_string(),
                            fetched_at: None,
                        });
                    }
                }
            }
        }
        None
    }

    fn find_language_server_binary(&self) -> Option<PathBuf> {
        let user_profile = std::env::var("USERPROFILE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.home_dir.clone());
        let local_app = std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| user_profile.join("AppData").join("Local"));
        let prog_files = std::env::var("ProgramFiles")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));

        let candidates = [
            local_app
                .join("Programs")
                .join("antigravity")
                .join("resources")
                .join("bin")
                .join("language_server.exe"),
            local_app
                .join("Programs")
                .join("Antigravity")
                .join("resources")
                .join("app")
                .join("bin")
                .join("language_server_windows_x64.exe"),
            local_app
                .join("Programs")
                .join("Antigravity")
                .join("resources")
                .join("bin")
                .join("language_server_windows_x64.exe"),
            local_app
                .join("Programs")
                .join("Antigravity")
                .join("bin")
                .join("language_server_windows_x64.exe"),
            prog_files
                .join("Antigravity")
                .join("resources")
                .join("app")
                .join("bin")
                .join("language_server_windows_x64.exe"),
            self.home_dir
                .join(".gemini")
                .join("antigravity")
                .join("bin")
                .join("language_server_windows_x64.exe"),
            PathBuf::from("/Applications/Antigravity.app/Contents/Resources/app/bin/language_server_macos_arm64"),
            PathBuf::from("/Applications/Antigravity.app/Contents/Resources/app/bin/language_server_macos_x64"),
            PathBuf::from("/Applications/Antigravity.app/Contents/Resources/bin/language_server_macos_arm64"),
            PathBuf::from("/Applications/Antigravity.app/Contents/Resources/bin/language_server_macos_x64"),
            self.home_dir.join("Applications/Antigravity.app/Contents/Resources/app/bin/language_server_macos_arm64"),
            self.home_dir.join("Applications/Antigravity.app/Contents/Resources/app/bin/language_server_macos_x64"),
            self.home_dir.join(".gemini/antigravity/bin/language_server_macos_arm64"),
            self.home_dir.join(".gemini/antigravity/bin/language_server_macos_x64"),
            self.home_dir.join(".gemini/antigravity/bin/language_server_linux_x64"),
            self.home_dir.join(".gemini/antigravity/bin/language_server_linux_arm64"),
            self.home_dir.join(".local/share/antigravity/bin/language_server_linux_x64"),
            self.home_dir.join(".local/share/antigravity/bin/language_server_linux_arm64"),
            self.home_dir
                .join(".local")
                .join("share")
                .join("antigravity")
                .join("bin")
                .join("language_server"),
            PathBuf::from("/usr/share/antigravity/resources/app/bin/language_server_linux_x64"),
            PathBuf::from("/usr/share/antigravity/resources/app/bin/language_server_linux_arm64"),
            PathBuf::from("/opt/Antigravity/resources/app/bin/language_server_linux_x64"),
            PathBuf::from("/opt/Antigravity/resources/app/bin/language_server_linux_arm64"),
        ];

        candidates.into_iter().find(|p| p.exists())
    }

    fn find_running_process_fallback(&self) -> Vec<DaemonHub> {
        let mut procs = Vec::new();
        for (pid, cmd_line) in find_processes_matching("language_server") {
            let Some(csrf) = extract_csrf_token(&cmd_line) else {
                continue;
            };
            if pid == 0 {
                continue;
            }
            procs.push(DaemonHub {
                pid,
                csrf_token: csrf,
                http_port: extract_port_arg(&cmd_line),
                https_port: None,
                mtime_ms: 0,
            });
        }
        procs
    }

    fn fetch_headless(&self) -> Option<FetchHit> {
        let bin_path = self.find_language_server_binary()?;
        let token = format!(
            "luw-{}",
            short_hash(&format!("{}-{}", now_ms(), std::process::id()), 10)
        );
        let args = [
            "--standalone",
            "--override_ide_name",
            "antigravity",
            "--subclient_type",
            "hub",
            "--app_data_dir",
            "antigravity",
            "--api_server_url",
            "https://generativelanguage.googleapis.com",
            "--cloud_code_endpoint",
            "https://daily-cloudcode-pa.googleapis.com",
            "--https_server_port",
            "0",
            "--csrf_token",
            &token,
        ];

        let mut child = spawn_hidden_command(&bin_path, &args, None, &[], false).ok()?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let done = Arc::new(AtomicBool::new(false));
        let seen = Arc::new(Mutex::new(HashSet::<(u16, bool)>::new()));
        let (tx, rx) = mpsc::channel::<FetchHit>();

        let spawn_reader = |stream: Box<dyn std::io::Read + Send>,
                            done_flag: Arc<AtomicBool>,
                            seen_set: Arc<Mutex<HashSet<(u16, bool)>>>,
                            tok: String,
                            hit_tx: mpsc::Sender<FetchHit>| {
            thread::spawn(move || {
                let reader = BufReader::new(stream);
                for line in reader.lines().map_while(Result::ok) {
                    if done_flag.load(Ordering::Relaxed) {
                        break;
                    }
                    let (p_http, p_https) = parse_random_port_line(&line);
                    for (port_opt, is_https) in [(p_http, false), (p_https, true)] {
                        let Some(port) = port_opt else {
                            continue;
                        };
                        let inserted = seen_set
                            .lock()
                            .map(|mut s| s.insert((port, is_https)))
                            .unwrap_or(false);
                        if !inserted {
                            continue;
                        }
                        let done_probe = Arc::clone(&done_flag);
                        let tok_probe = tok.clone();
                        let tx_probe = hit_tx.clone();
                        thread::spawn(move || {
                            for _ in 0..6 {
                                thread::sleep(Duration::from_millis(300));
                                if done_probe.load(Ordering::Relaxed) {
                                    return;
                                }
                                let (sum_res, user_res) = thread::scope(|s| {
                                    let t1 = s.spawn(|| {
                                        Self::rpc_call(port, &tok_probe, RPC_SUMMARY_PATH, is_https)
                                    });
                                    let t2 = s.spawn(|| {
                                        Self::rpc_call(
                                            port,
                                            &tok_probe,
                                            RPC_USER_STATUS_PATH,
                                            is_https,
                                        )
                                    });
                                    (t1.join().ok(), t2.join().ok())
                                });
                                if let Some(sum) = sum_res {
                                    if sum.ok {
                                        if let Some(summary) = sum.json() {
                                            let user = user_res
                                                .and_then(|u| u.json())
                                                .unwrap_or_else(Json::object);
                                            done_probe.store(true, Ordering::Relaxed);
                                            let _ = tx_probe.send(FetchHit {
                                                summary,
                                                user,
                                                source: "headless_rpc".to_string(),
                                                fetched_at: None,
                                            });
                                            return;
                                        }
                                    }
                                }
                            }
                        });
                    }
                }
            });
        };

        if let Some(out) = stdout {
            spawn_reader(
                Box::new(out),
                Arc::clone(&done),
                Arc::clone(&seen),
                token.clone(),
                tx.clone(),
            );
        }
        if let Some(err) = stderr {
            spawn_reader(
                Box::new(err),
                Arc::clone(&done),
                Arc::clone(&seen),
                token,
                tx,
            );
        }

        let deadline = Instant::now() + Duration::from_millis(7000);
        let mut result = None;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            match rx.recv_timeout(remaining.min(Duration::from_millis(100))) {
                Ok(hit) => {
                    result = Some(hit);
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Ok(Some(_)) = child.try_wait() {
                        // Drain any hit sent right before process exit
                        if let Ok(hit) = rx.try_recv() {
                            result = Some(hit);
                        }
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }

        done.store(true, Ordering::Relaxed);
        let _ = child.kill();
        let _ = child.wait();
        result
    }

    pub fn normalize(
        summary: &Json,
        user_status: &Json,
        source: &str,
        meta: &Json,
        now: i64,
    ) -> Option<Json> {
        let user_status_obj = user_status
            .get("userStatus")
            .filter(|v| v.is_object())
            .unwrap_or(user_status);
        let plan_info = user_status_obj
            .get("planStatus")
            .and_then(|p| p.get("planInfo"));

        let raw_credits = user_status_obj
            .get("userTier")
            .and_then(|t| t.get("availableCredits"))
            .and_then(|c| c.as_array());
        let ai_credit_entry = raw_credits.and_then(|arr| {
            arr.iter()
                .find(|c| c.get_str("creditType") == Some("GOOGLE_ONE_AI"))
                .or_else(|| arr.first())
        });
        let ai_credits = ai_credit_entry
            .map(|c| parse_int_lossy(c.get("creditAmount")))
            .unwrap_or(0);

        let payload = summary
            .get("response")
            .filter(|v| v.is_object())
            .unwrap_or(summary);
        let raw_groups = payload.get("groups").and_then(|g| g.as_array())?;

        let mut sections: Vec<Json> = Vec::new();
        for g in raw_groups {
            let Some(raw_buckets) = g.get("buckets").and_then(|b| b.as_array()) else {
                continue;
            };
            if raw_buckets.is_empty() {
                continue;
            }
            let group_display = g.get_str("displayName").unwrap_or("");

            let weekly_exhausted = raw_buckets
                .iter()
                .find(|b| {
                    contains_ascii_ci(b.get_str("bucketId").unwrap_or(""), "weekly")
                        || contains_ascii_ci(b.get_str("displayName").unwrap_or(""), "weekly")
                })
                .and_then(|b| b.get_f64("remainingFraction"))
                .map_or(false, |f| f <= 0.0);

            let mut buckets: Vec<Json> = raw_buckets
                .iter()
                .map(|b| {
                    let b_id_raw = b.get_str("bucketId").unwrap_or("");
                    let b_display = b.get_str("displayName").unwrap_or("");
                    let remaining_pct = b
                        .get_f64("remainingFraction")
                        .and_then(|f| clamp_pct(f * 100.0));
                    let used_pct = remaining_pct.and_then(|r| clamp_pct(100.0 - r));
                    let reset_at = b.get("resetTime").and_then(to_iso_string_json);

                    let is_5h =
                        contains_ascii_ci(b_id_raw, "5h") || contains_five_hour(b_display);
                    let is_weekly = contains_ascii_ci(b_id_raw, "weekly")
                        || contains_ascii_ci(b_display, "weekly");
                    let window_seconds: Option<i64> = if is_5h {
                        Some(5 * 3600)
                    } else if is_weekly {
                        Some(7 * 86_400)
                    } else {
                        None
                    };

                    let mut detail = String::new();
                    let mut blocked_by: Option<&str> = None;
                    if is_5h && weekly_exhausted && remaining_pct.map_or(false, |r| r > 0.0) {
                        blocked_by = Some("Gated by weekly limit");
                        detail =
                            "Weekly quota exhausted; 5h window unusable until weekly reset"
                                .to_string();
                    } else if remaining_pct == Some(0.0) && ai_credits > 0 {
                        detail = format!("{} AI credits available", format_int_commas(ai_credits));
                    }

                    let id = if !b_id_raw.is_empty() {
                        b_id_raw.to_string()
                    } else {
                        format!("{}-{}", group_display, b_display)
                    };

                    json_obj! {
                        "id" => id,
                        "label" => shorten_bucket_name(b_display, b_id_raw),
                        "remainingPct" => remaining_pct,
                        "usedPct" => used_pct,
                        "unlimited" => false,
                        "resetAt" => reset_at,
                        "windowSeconds" => window_seconds,
                        "detail" => detail,
                        "blockedBy" => blocked_by,
                    }
                })
                .collect();

            // If Gemini Models only received a 5h bucket (e.g., OAuth summary omitted weekly),
            // include an honest Weekly row so the UI stays balanced instead of silently dropping it.
            let has_5h = buckets.iter().any(|b| {
                b.get_str("id").unwrap_or("").contains("5h")
                    || b.get_str("label") == Some("5h Window")
            });
            let has_weekly = buckets.iter().any(|b| {
                b.get_str("id").unwrap_or("").contains("weekly")
                    || contains_ascii_ci(b.get_str("label").unwrap_or(""), "weekly")
            });
            if contains_ascii_ci(group_display, "gemini") && has_5h && !has_weekly {
                buckets.push(json_obj! {
                    "id" => "gemini-weekly",
                    "label" => "Weekly",
                    "remainingPct" => Json::Null,
                    "usedPct" => Json::Null,
                    "unlimited" => false,
                    "pendingSync" => true,
                    "resetAt" => Json::Null,
                    "windowSeconds" => 7 * 86_400,
                    "detail" => "Open Antigravity with this account, then refresh.",
                    "blockedBy" => Json::Null,
                });
            }

            // Put shorter rolling window (5h) before weekly so most urgent quota appears first
            buckets.sort_by_key(|b| {
                if b.get_str("id").unwrap_or("").contains("5h") {
                    0u8
                } else {
                    1u8
                }
            });

            sections.push(json_obj! {
                "id" => format_section_id(group_display),
                "label" => if group_display.is_empty() { "Antigravity" } else { group_display },
                "buckets" => buckets,
            });
        }

        if sections.is_empty() {
            return None;
        }

        let plan_info_name = plan_info.and_then(|p| non_empty_str(p.get_str("planName")));
        let plan_name = plan_info_name
            .unwrap_or(if source == "headless_rpc" {
                "Headless"
            } else {
                "IDE"
            });
        let tier_id = user_status_obj
            .get("userTier")
            .and_then(|t| t.get_str("id"))
            .unwrap_or("")
            .to_ascii_lowercase();
        let paid_plan = plan_info_name.map_or(false, |n| !contains_word_free(n))
            || tier_id.contains("pro")
            || tier_id.contains("ultra")
            || tier_id.contains("team")
            || tier_id.contains("enterprise");

        let account_email = non_empty_str(user_status_obj.get_str("email"))
            .or_else(|| non_empty_str(meta.get_str("email")));
        let account_name = non_empty_str(user_status_obj.get_str("name"))
            .or_else(|| non_empty_str(meta.get_str("name")));
        let account_key = non_empty_str(meta.get_str("accountKey"))
            .map(|s| s.to_string())
            .or_else(|| account_email.map(|e| e.to_ascii_lowercase()))
            .unwrap_or_else(|| "default".to_string());
        let account_label = non_empty_str(meta.get_str("alias"))
            .map(|s| s.to_string())
            .unwrap_or_else(|| format_account_handle(account_email, account_name, "Google"));

        let subscription = extract_subscription_from_user_status(user_status_obj, now);
        let billing_url = if let Some(email) = account_email {
            format!(
                "https://accounts.google.com/AccountChooser?Email={}&continue={}",
                percent_encode_component(email),
                percent_encode_component("https://one.google.com/settings")
            )
        } else {
            "https://one.google.com/settings".to_string()
        };

        let card_id = non_empty_str(meta.get_str("cardId")).unwrap_or("antigravity");
        let account_source = non_empty_str(meta.get_str("sourceLabel")).unwrap_or(
            if source == "headless_rpc" {
                "Headless"
            } else {
                "IDE"
            },
        );
        let is_active_account = meta.get_bool("isActiveAccount").unwrap_or(true);
        let status = non_empty_str(meta.get_str("status")).unwrap_or("live");
        let status_detail = meta.get_str("statusDetail").unwrap_or("");
        let fetched_at = meta.get_i64("fetchedAt").filter(|&t| t > 0).unwrap_or(now);

        Some(json_obj! {
            "id" => card_id,
            "providerType" => "antigravity",
            "name" => "Antigravity",
            "plan" => plan_name,
            "paidPlan" => paid_plan,
            "accountId" => account_email.map(|e| e.to_ascii_lowercase()),
            "accountKey" => account_key,
            "accountEmail" => account_email,
            "accountLabel" => account_label,
            "accountSource" => account_source,
            "billingUrl" => billing_url,
            "isActiveAccount" => is_active_account,
            "status" => status,
            "statusDetail" => status_detail,
            "fetchedAt" => fetched_at,
            "source" => source,
            "subscription" => subscription,
            "sections" => sections,
        })
    }

    fn record_hit(
        hit: FetchHit,
        explicit_source_label: Option<&str>,
        t3_emails: &HashSet<String>,
        live_order: &mut Vec<String>,
        live_cards_by_key: &mut HashMap<String, Json>,
        reg: &mut AccountRegistry,
        now: i64,
    ) {
        let raw_email = hit
            .user
            .get("userStatus")
            .and_then(|u| u.get_str("email"))
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let key = raw_email
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_else(|| "default".to_string());
        if live_cards_by_key.contains_key(&key) {
            return;
        }
        let in_t3 = key != "default" && t3_emails.contains(&key);
        let reg_entry = reg.get("antigravity", &key);
        let alias = reg_entry
            .as_ref()
            .and_then(|e| e.get_str("alias"))
            .unwrap_or("");
        let source_label = explicit_source_label.unwrap_or(if in_t3 {
            "IDE + T3"
        } else if hit.source == "headless_rpc" {
            "Headless"
        } else {
            "IDE"
        });

        let meta = json_obj! {
            "accountKey" => key.clone(),
            "alias" => alias,
            "sourceLabel" => source_label,
            "isActiveAccount" => hit.source != "t3_oauth" && hit.source != "t3_oauth_cache",
        };

        let Some(mut card) = Self::normalize(&hit.summary, &hit.user, &hit.source, &meta, now)
        else {
            return;
        };

        let previous = reg_entry.as_ref().and_then(|e| e.get("lastSnapshot"));
        apply_verified_weekly_carry_forward(
            &mut card,
            &key,
            previous,
            &hit.source,
            hit.fetched_at,
            now,
        );

        live_order.push(key.clone());
        live_cards_by_key.insert(key, card);
    }

    pub fn fetch_all(
        &self,
        registry: &mut AccountRegistry,
        opts: &AntigravityFetchOpts,
    ) -> (Vec<Json>, HashMap<String, String>) {
        let now = now_ms();
        let force = opts.force || opts.refresh_antigravity;
        let t3_accounts = self.discover_t3_antigravity_tokens();
        let t3_emails: HashSet<String> = t3_accounts.iter().map(|a| a.email.clone()).collect();

        let mut t3_profiles_map: HashMap<String, String> = HashMap::new();
        for acct in &t3_accounts {
            let dismissed = registry
                .get("antigravity", &acct.email)
                .and_then(|e| e.get_bool("dismissed"))
                .unwrap_or(false);
            if dismissed {
                continue;
            }
            for profile in &acct.profiles {
                t3_profiles_map.insert(profile.clone(), acct.email.clone());
            }
        }

        let mut live_order: Vec<String> = Vec::new();
        let mut live_cards_by_key: HashMap<String, Json> = HashMap::new();

        // 1. Fast path: probe ALL live PID-verified IDE daemon hubs in parallel (up to 8)
        let live_hubs = self.find_live_daemon_hubs();
        if !live_hubs.is_empty() {
            let hubs_slice = &live_hubs[..live_hubs.len().min(8)];
            let results: Vec<Option<FetchHit>> = thread::scope(|s| {
                let handles: Vec<_> = hubs_slice
                    .iter()
                    .map(|h| s.spawn(move || Self::query_hub(h)))
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| handle.join().ok().flatten())
                    .collect()
            });
            for hit in results.into_iter().flatten() {
                Self::record_hit(
                    hit,
                    None,
                    &t3_emails,
                    &mut live_order,
                    &mut live_cards_by_key,
                    registry,
                    now,
                );
            }
        }

        // 2. Fetch ALL additional T3 Code Antigravity accounts directly via Google Cloud Code OAuth API
        let missing_t3: Vec<&T3Account> = t3_accounts
            .iter()
            .filter(|a| {
                !live_cards_by_key.contains_key(&a.email)
                    && !registry
                        .get("antigravity", &a.email)
                        .and_then(|e| e.get_bool("dismissed"))
                        .unwrap_or(false)
            })
            .take(6)
            .collect();

        if !missing_t3.is_empty() {
            let t3_hits: Vec<Option<FetchHit>> = thread::scope(|s| {
                let handles: Vec<_> = missing_t3
                    .iter()
                    .map(|acct| {
                        s.spawn(move || self.fetch_t3_account_direct_oauth(acct, force, now))
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| handle.join().ok().flatten())
                    .collect()
            });
            for hit in t3_hits.into_iter().flatten() {
                Self::record_hit(
                    hit,
                    Some("T3 Code"),
                    &t3_emails,
                    &mut live_order,
                    &mut live_cards_by_key,
                    registry,
                    now,
                );
            }
        }

        // 3. Fallback: running process inspection if no daemon hubs or T3 accounts responded
        if live_cards_by_key.is_empty() {
            let procs = self.find_running_process_fallback();
            for p in procs {
                if p.http_port.is_some() {
                    if let Some(hit) = Self::query_hub(&p) {
                        Self::record_hit(
                            hit,
                            None,
                            &t3_emails,
                            &mut live_order,
                            &mut live_cards_by_key,
                            registry,
                            now,
                        );
                    }
                }
            }
        }

        // 4. Fallback: headless language server ONLY if daemon dir or binary exists
        if live_cards_by_key.is_empty()
            && (!self.get_daemon_dirs().is_empty() || self.find_language_server_binary().is_some())
        {
            if let Some(headless) = self.fetch_headless() {
                Self::record_hit(
                    headless,
                    None,
                    &t3_emails,
                    &mut live_order,
                    &mut live_cards_by_key,
                    registry,
                    now,
                );
            }
        }

        let mut cards: Vec<Json> = Vec::new();
        let mut idx = 0usize;
        for key in &live_order {
            let dismissed = registry
                .get("antigravity", key)
                .and_then(|e| e.get_bool("dismissed"))
                .unwrap_or(false);
            if dismissed {
                continue;
            }
            let Some(mut final_card) = live_cards_by_key.get(key).cloned() else {
                continue;
            };
            let card_id = make_account_card_id("antigravity", key, idx == 0);
            final_card.set("id", Json::from(card_id));

            let patch = json_obj! {
                "accountId" => final_card.get("accountId").cloned().unwrap_or(Json::Null),
                "email" => final_card.get("accountEmail").cloned().unwrap_or(Json::Null),
                "sourceLabel" => final_card.get("accountSource").cloned().unwrap_or(Json::Null),
                "isActiveNow" => true,
                "lastSnapshot" => final_card.clone(),
            };
            registry.upsert("antigravity", key, patch, now);
            cards.push(final_card);
            idx += 1;
        }

        // Merge remembered Google accounts that were previously signed in
        let remembered = registry.list_by_provider("antigravity", false);
        for entry in remembered {
            let Some(acct_key) = entry.get_str("accountKey").map(|s| s.to_string()) else {
                continue;
            };
            if acct_key.is_empty() || live_cards_by_key.contains_key(&acct_key) {
                continue;
            }
            let Some(snap) = entry.get("lastSnapshot") else {
                continue;
            };
            let has_sections = snap
                .get("sections")
                .and_then(|s| s.as_array())
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            if !has_sections {
                continue;
            }

            let mut card = snap.clone();
            let card_id = make_account_card_id("antigravity", &acct_key, cards.is_empty());
            let entry_email = non_empty_str(entry.get_str("email"))
                .or_else(|| non_empty_str(snap.get_str("accountEmail")));
            let label = non_empty_str(entry.get_str("alias"))
                .map(|s| s.to_string())
                .or_else(|| non_empty_str(snap.get_str("accountLabel")).map(|s| s.to_string()))
                .unwrap_or_else(|| format_account_handle(entry_email, None, "Google"));

            card.set("id", Json::from(card_id));
            card.set("providerType", Json::from("antigravity"));
            card.set("accountKey", Json::from(acct_key));
            card.set("accountEmail", Json::from(entry_email));
            card.set("accountLabel", Json::from(label));
            card.set("isActiveAccount", Json::from(false));
            card.set("status", Json::from("cached"));
            card.set(
                "statusDetail",
                Json::from("Inactive · switch account in IDE to refresh"),
            );
            cards.push(card);
        }

        (cards, t3_profiles_map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::{format_iso_utc, parse_date_ms};

    #[test]
    fn preserves_precision_sorts_5h_before_weekly_and_flags_gated_5h() {
        let summary = json_obj! {
            "response" => json_obj! {
                "groups" => vec![
                    json_obj! {
                        "displayName" => "Gemini Models",
                        "buckets" => vec![
                            json_obj! {
                                "bucketId" => "gemini-weekly",
                                "displayName" => "Weekly Limit Remaining",
                                "remainingFraction" => 0.98618,
                                "resetTime" => "2026-12-08T10:00:00Z",
                            },
                            json_obj! {
                                "bucketId" => "gemini-5h",
                                "displayName" => "Five Hour Limit Remaining",
                                "remainingFraction" => 0.94473,
                                "resetTime" => "2026-12-01T15:00:00Z",
                            },
                        ],
                    },
                    json_obj! {
                        "displayName" => "Claude and GPT models",
                        "buckets" => vec![
                            json_obj! {
                                "bucketId" => "3p-weekly",
                                "displayName" => "Weekly Limit Remaining",
                                "remainingFraction" => 0.0,
                                "resetTime" => "2026-12-06T18:00:00Z",
                            },
                            json_obj! {
                                "bucketId" => "3p-5h",
                                "displayName" => "Five Hour Limit Remaining",
                                "remainingFraction" => 1.0,
                            },
                        ],
                    },
                ],
            }
        };
        let user = json_obj! {
            "userStatus" => json_obj! {
                "planStatus" => json_obj! {
                    "planInfo" => json_obj! {
                        "planName" => "Pro",
                    }
                }
            }
        };

        let payload = AntigravityProvider::normalize(
            &summary,
            &user,
            "local_rpc",
            &Json::object(),
            1000,
        )
        .expect("normalized payload");

        assert_eq!(payload.get_str("plan"), Some("Pro"));
        assert_eq!(payload.get_bool("paidPlan"), Some(true));
        let secs = payload.get("sections").unwrap().as_array().unwrap();
        assert_eq!(secs.len(), 2);

        let g_buckets = secs[0].get("buckets").unwrap().as_array().unwrap();
        assert_eq!(g_buckets[0].get_str("id"), Some("gemini-5h"));
        assert_eq!(g_buckets[0].get_f64("remainingPct"), Some(94.5));
        assert_eq!(g_buckets[1].get_f64("remainingPct"), Some(98.6));

        let tp_buckets = secs[1].get("buckets").unwrap().as_array().unwrap();
        assert_eq!(
            tp_buckets[0].get_str("blockedBy"),
            Some("Gated by weekly limit")
        );
        assert_eq!(tp_buckets[1].get_f64("remainingPct"), Some(0.0));
    }

    #[test]
    fn never_fabricates_100_when_remaining_fraction_missing() {
        let summary = json_obj! {
            "groups" => vec![json_obj! {
                "displayName" => "Test",
                "buckets" => vec![json_obj! {
                    "bucketId" => "b1",
                    "displayName" => "Limit",
                }],
            }]
        };
        let payload = AntigravityProvider::normalize(
            &summary,
            &Json::object(),
            "local_rpc",
            &Json::object(),
            1000,
        )
        .expect("normalized payload");

        let b0 = &payload.get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets")
            .unwrap()
            .as_array()
            .unwrap()[0];
        assert!(b0.get("remainingPct").unwrap().is_null());
        assert_eq!(payload.get_bool("paidPlan"), Some(false));
    }

    #[test]
    fn synthesizes_pending_sync_weekly_and_shows_ai_credits_at_zero() {
        let summary = json_obj! {
            "groups" => vec![json_obj! {
                "displayName" => "Gemini Models",
                "buckets" => vec![json_obj! {
                    "bucketId" => "gemini-5h",
                    "displayName" => "Five Hour Limit Remaining",
                    "remainingFraction" => 0.0,
                }],
            }]
        };
        let user = json_obj! {
            "userStatus" => json_obj! {
                "userTier" => json_obj! {
                    "availableCredits" => vec![json_obj! {
                        "creditType" => "GOOGLE_ONE_AI",
                        "creditAmount" => "1500",
                    }],
                }
            }
        };
        let payload = AntigravityProvider::normalize(
            &summary,
            &user,
            "t3_oauth",
            &Json::object(),
            1000,
        )
        .expect("normalized");
        let bks = payload.get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(bks.len(), 2);
        assert_eq!(bks[0].get_str("detail"), Some("1,500 AI credits available"));
        assert_eq!(bks[1].get_str("id"), Some("gemini-weekly"));
        assert_eq!(bks[1].get_bool("pendingSync"), Some(true));
        assert!(bks[1].get("remainingPct").unwrap().is_null());
    }

    #[test]
    fn verified_cli_weekly_checks_before_after_account_and_5h_window() {
        let account = "second@example.com";
        let signed_in = "Signed in as SECOND@example.com (Google OAuth).";
        let wrong = "Signed in as first@example.com (Google OAuth).";
        let five_reset_iso = "2031-02-01T00:00:00Z";
        let five_reset_ms = parse_date_ms(five_reset_iso).unwrap();
        let now = parse_date_ms("2026-12-01T00:00:00Z").unwrap();

        let usage_json = json_obj! {
            "status" => "SUCCESS",
            "command" => json_obj! {
                "name" => "usage",
                "data" => json_obj! {
                    "groups" => vec![json_obj! {
                        "name" => "Gemini Models",
                        "buckets" => vec![
                            json_obj! {
                                "id" => "gemini-weekly",
                                "remaining_fraction" => 0.0,
                            },
                            json_obj! {
                                "id" => "gemini-5h",
                                "remaining_fraction" => 0.9,
                                "reset_time" => five_reset_iso,
                            },
                        ],
                    }],
                }
            }
        };

        let ok = AntigravityProvider::verified_cli_weekly_check(
            account,
            0.9,
            five_reset_ms,
            signed_in,
            &usage_json,
            signed_in,
            now,
        );
        assert_eq!(ok, Some((0.0, None)));

        // Wrong login before
        assert!(AntigravityProvider::verified_cli_weekly_check(
            account,
            0.9,
            five_reset_ms,
            wrong,
            &usage_json,
            signed_in,
            now,
        )
        .is_none());

        // Wrong login after
        assert!(AntigravityProvider::verified_cli_weekly_check(
            account,
            0.9,
            five_reset_ms,
            signed_in,
            &usage_json,
            wrong,
            now,
        )
        .is_none());

        // Mismatched 5h remaining fraction
        assert!(AntigravityProvider::verified_cli_weekly_check(
            account,
            0.5,
            five_reset_ms,
            signed_in,
            &usage_json,
            signed_in,
            now,
        )
        .is_none());

        // Mismatched 5h reset timestamp
        let wrong_reset_ms = parse_date_ms("2031-02-02T00:00:00Z").unwrap();
        assert!(AntigravityProvider::verified_cli_weekly_check(
            account,
            0.9,
            wrong_reset_ms,
            signed_in,
            &usage_json,
            signed_in,
            now,
        )
        .is_none());
    }

    #[test]
    fn only_verified_unexpired_same_account_readings_fill_missing_weekly() {
        let email = "second@example.com";
        let now = parse_date_ms("2026-12-13T12:00:00Z").unwrap();
        let future_reset = format_iso_utc(now + 3_600_000);
        let past_reset = format_iso_utc(now - 5_000);

        let make_card = || {
            let summary = json_obj! {
                "groups" => vec![json_obj! {
                    "displayName" => "Gemini Models",
                    "buckets" => vec![json_obj! {
                        "bucketId" => "gemini-5h",
                        "displayName" => "Five Hour Limit Remaining",
                        "remainingFraction" => 0.76,
                    }],
                }]
            };
            let user = json_obj! {
                "userStatus" => json_obj! { "email" => email }
            };
            let meta = json_obj! { "accountKey" => email };
            AntigravityProvider::normalize(&summary, &user, "t3_oauth", &meta, now).unwrap()
        };

        let make_prev = |source: &str, acct_email: &str, reset_at: &str| {
            json_obj! {
                "source" => source,
                "accountEmail" => acct_email,
                "accountKey" => email,
                "fetchedAt" => now - 15_000,
                "sections" => vec![json_obj! {
                    "id" => "gemini-models",
                    "buckets" => vec![json_obj! {
                        "id" => "gemini-weekly",
                        "remainingPct" => 63.0,
                        "usedPct" => 37.0,
                        "resetAt" => reset_at,
                    }],
                }],
            }
        };

        // 1. Valid verified local_rpc reading for same account & future reset
        let mut card1 = make_card();
        let prev_ok = make_prev("local_rpc", email, &future_reset);
        apply_verified_weekly_carry_forward(&mut card1, email, Some(&prev_ok), "t3_oauth", None, now);
        let w1 = &card1.get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets")
            .unwrap()
            .as_array()
            .unwrap()[1];
        assert_eq!(w1.get_bool("pendingSync"), Some(true));
        assert_eq!(w1.get_f64("remainingPct"), Some(63.0));
        assert_eq!(w1.get_i64("lastVerifiedAt"), Some(now - 15_000));

        // 2. Legacy unverified t3_cli source rejected
        let mut card2 = make_card();
        let prev_cli = make_prev("t3_cli", email, &future_reset);
        apply_verified_weekly_carry_forward(&mut card2, email, Some(&prev_cli), "t3_oauth", None, now);
        let w2 = &card2.get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets")
            .unwrap()
            .as_array()
            .unwrap()[1];
        assert!(w2.get("remainingPct").unwrap().is_null());

        // 3. Different accountEmail rejected
        let mut card3 = make_card();
        let prev_other = make_prev("local_rpc", "first@example.com", &future_reset);
        apply_verified_weekly_carry_forward(&mut card3, email, Some(&prev_other), "t3_oauth", None, now);
        let w3 = &card3.get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets")
            .unwrap()
            .as_array()
            .unwrap()[1];
        assert!(w3.get("remainingPct").unwrap().is_null());

        // 4. Expired resetAt rejected
        let mut card4 = make_card();
        let prev_exp = make_prev("local_rpc", email, &past_reset);
        apply_verified_weekly_carry_forward(&mut card4, email, Some(&prev_exp), "t3_oauth", None, now);
        let w4 = &card4.get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets")
            .unwrap()
            .as_array()
            .unwrap()[1];
        assert!(w4.get("remainingPct").unwrap().is_null());
    }

    #[test]
    fn csrf_token_and_random_port_parsing() {
        assert_eq!(
            extract_csrf_token(r#"language_server.exe --csrf_token="abcDEF12345" --http_port=41234"#),
            Some("abcDEF12345".to_string())
        );
        assert_eq!(
            extract_port_arg(r#"language_server.exe --http_port=41234"#),
            Some(41234)
        );
        assert_eq!(
            parse_random_port_line("server listening on random port at 51234 for HTTP"),
            (Some(51234), None)
        );
        assert_eq!(
            parse_random_port_line("server listening on random port at 51235 for HTTPS"),
            (None, Some(51235))
        );
    }
}
