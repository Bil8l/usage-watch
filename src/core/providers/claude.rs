//! Claude Pro / Max / Team & Claude Code Provider
//!
//! Improvements (informed by live diagnostics & pingdotgg/t3code):
//! - Primary path uses the local Claude Code CLI stream-json `get_usage` control request
//!   (succeeds reliably even when direct HTTP `/api/oauth/usage` is rate-limited).
//! - Native Windows DPAPI + AES-256-GCM decryption of Claude Desktop `config.json`
//!   (`oauth:tokenCache`, `oauth:tokenCacheV2`) + `Local State` (`os_crypt.encrypted_key`)
//!   with ZERO PowerShell subprocess.
//! - Caps linear 429 backoff cleanly at 4 minutes (4 attempts), honoring Retry-After up to 10m.
//! - Parses `five_hour`, `seven_day` + `seven_day_breakdown`, `seven_day_sonnet/opus/cowork`,
//!   `model_scoped`, `extra_usage`, `cedar_ember` reset credits (Fable/Claude), and subscription
//!   state (past_due, trialing, canceling, active with monthly anniversary clamping, free/unbilled).
//! - Promotes stale cached snapshots (>20m) honestly and wipes stale cache on Free plans.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::core::account_registry::AccountRegistry;
use crate::core::providers::DiscoveredLocalAccount;
use crate::core::subscription::compute_monthly_anniversary_window;
use crate::json::Json;
use crate::json_obj;
use crate::time::{
    format_duration_ms, now_ms, to_iso_string_json, to_timestamp_ms_json, to_timestamp_ms_str,
};
use crate::utils::{
    clamp_pct, clear_backoff, format_account_handle, home_dir, is_jwt_expired, parse_retry_after,
    read_backoff, read_json_safe, sanitize_https_url, slugify, write_json_safe, BackoffState,
};
use crate::platform::crypto::{
    aes_128_cbc_decrypt, aes_256_gcm_decrypt, base64_decode, pbkdf2_hmac_sha1,
    read_macos_keychain_password,
};
use crate::platform::http::{json_request, HttpResponse};
use crate::platform::process::{run_hidden_cmd, spawn_in_job};

const PROFILE_CACHE_MS: i64 = 15 * 60 * 1000;
const CLAUDE_BACKOFF_MIN_MS: i64 = 60 * 1000;
const CLAUDE_BACKOFF_MAX_MS: i64 = 4 * 60 * 1000;
const CLAUDE_BACKOFF_RETRY_CAP_MS: i64 = 10 * 60 * 1000;
const CLI_CONTROL_COOLDOWN_MS: i64 = 8 * 60 * 1000;
const CLI_REFRESH_COOLDOWN_MS: i64 = 5 * 60 * 1000;
const STALE_AFTER_MS: i64 = 20 * 60 * 1000;
const CLAUDE_USAGE_URL: &str = "https://claude.ai/settings/usage";
const CLAUDE_BILLING_URL: &str = "https://claude.ai/settings/billing";

static CACHED_CLI_VERSION: OnceLock<String> = OnceLock::new();
static LAST_CLI_REFRESH_MS: AtomicI64 = AtomicI64::new(0);
static LAST_CLI_CONTROL_MS: AtomicI64 = AtomicI64::new(0);
static DESKTOP_TOKEN_CACHE: OnceLock<Mutex<HashMap<PathBuf, (u128, u64, Option<AuthCredential>)>>> =
    OnceLock::new();
static CREDS_FILE_CACHE: OnceLock<Mutex<HashMap<PathBuf, (u128, u64, Option<AuthCredential>)>>> =
    OnceLock::new();

fn file_mtime_size(path: &Path) -> Option<(u128, u64)> {
    let meta = fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((mtime, meta.len()))
}

#[derive(Clone, Debug)]
struct AuthCredential {
    token: String,
    plan: String,
    #[allow(dead_code)]
    expired: bool,
}

#[derive(Clone, Debug)]
struct CliUsageResult {
    data: Json,
    plan: String,
}

fn non_empty_str(val: Option<&str>) -> Option<&str> {
    val.map(str::trim).filter(|s| !s.is_empty())
}

fn json_to_f64(val: &Json) -> Option<f64> {
    match val {
        Json::Num(n) if n.is_finite() => Some(*n),
        Json::Str(s) => s.trim().parse::<f64>().ok().filter(|n| n.is_finite()),
        _ => None,
    }
}

fn format_json_scalar(val: &Json) -> String {
    match val {
        Json::Num(n) => {
            if n.is_finite() && n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
                (*n as i64).to_string()
            } else {
                format!("{}", n)
            }
        }
        Json::Str(s) => s.clone(),
        Json::Bool(b) => b.to_string(),
        Json::Null => String::new(),
        other => other.to_string_compact(),
    }
}

pub fn format_plan_name(sub_type: Option<&str>) -> String {
    let Some(raw) = non_empty_str(sub_type) else {
        return "Claude".to_string();
    };
    let s = raw.to_ascii_lowercase();
    if s.contains("max") {
        "Max".to_string()
    } else if s.contains("team") {
        "Team".to_string()
    } else if s.contains("enterprise") {
        "Enterprise".to_string()
    } else if s.contains("pro") {
        "Pro".to_string()
    } else {
        let mut chars = raw.chars();
        match chars.next() {
            Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
            None => "Claude".to_string(),
        }
    }
}

/// Custom linear 429 backoff for Claude (capped at 4 attempts / 4 minutes,
/// honoring Retry-After up to 10 minutes).
pub fn record_claude_backoff(file_path: &Path, retry_after_seconds: f64, now: i64) -> BackoffState {
    let prev = read_backoff(file_path);
    let attempts = (prev.attempts + 1).min(4);
    let mut delay_ms = (CLAUDE_BACKOFF_MIN_MS * attempts as i64).min(CLAUDE_BACKOFF_MAX_MS);
    if retry_after_seconds.is_finite() && retry_after_seconds > 0.0 {
        let retry_ms = (retry_after_seconds * 1000.0).round() as i64;
        delay_ms = delay_ms.max(retry_ms).min(CLAUDE_BACKOFF_RETRY_CAP_MS);
    }
    let state = BackoffState {
        until: now + delay_ms,
        attempts,
        delay_ms,
    };
    let obj = json_obj! {
        "until" => state.until,
        "attempts" => state.attempts as i64,
        "delayMs" => state.delay_ms,
    };
    write_json_safe(file_path, &obj);
    state
}

fn extract_semver(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            let mut dots = 0u32;
            let mut prev_dot = false;
            while i < bytes.len() {
                let b = bytes[i];
                if b.is_ascii_digit() {
                    prev_dot = false;
                    i += 1;
                } else if b == b'.' && !prev_dot && dots < 2 {
                    dots += 1;
                    prev_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            if dots == 2 && !prev_dot {
                return Some(text[start..i].to_string());
            }
        } else {
            i += 1;
        }
    }
    None
}

pub fn parse_cedar_ember_credits(data: &Json, now: i64) -> Json {
    let Some(ce) = data.get("cedar_ember").filter(|v| v.is_object()) else {
        return Json::Null;
    };
    if ce.get_bool("eligible") != Some(true) {
        return Json::Null;
    }
    let Some(grants) = ce.get("grants").and_then(|g| g.as_array()) else {
        return Json::Null;
    };

    let usable: Vec<&Json> = grants
        .iter()
        .filter(|g| {
            if !g.is_object() {
                return false;
            }
            if g.get_bool("paused") == Some(true) {
                return false;
            }
            let left = g.get("resets_left").and_then(json_to_f64).unwrap_or(0.0);
            if left <= 0.0 {
                return false;
            }
            if let Some(ends_ms) = g.get("ends_at").and_then(to_timestamp_ms_json) {
                if ends_ms <= now {
                    return false;
                }
            }
            true
        })
        .collect();

    if usable.is_empty() {
        return Json::Null;
    }

    let total_left: f64 = usable
        .iter()
        .map(|g| g.get("resets_left").and_then(json_to_f64).unwrap_or(0.0))
        .sum();
    let ready_count: f64 = usable
        .iter()
        .filter(|g| g.get_bool("usable_now") == Some(true))
        .map(|g| g.get("resets_left").and_then(json_to_f64).unwrap_or(0.0))
        .sum();

    let mut by_expiry = usable;
    by_expiry.sort_by_key(|g| {
        g.get("ends_at")
            .and_then(to_timestamp_ms_json)
            .unwrap_or(i64::MAX)
    });

    let first = by_expiry
        .iter()
        .copied()
        .find(|g| g.get_bool("usable_now") == Some(true))
        .unwrap_or(by_expiry[0]);

    let soonest_expiry = by_expiry
        .iter()
        .find_map(|g| g.get("ends_at").and_then(to_iso_string_json))
        .or_else(|| first.get("ends_at").and_then(to_iso_string_json));

    let title = if first.get_bool("gives_back_weekly") == Some(true) {
        "Fable reset"
    } else {
        "Claude usage reset"
    };

    json_obj! {
        "available" => total_left,
        "applicable" => ready_count,
        "creditId" => first.get_str("id"),
        "title" => title,
        "description" => "",
        "expiresAt" => soonest_expiry,
        "claimUrl" => CLAUDE_USAGE_URL,
    }
}

pub fn parse_subscription(profile: Option<&Json>, now: i64) -> Json {
    let Some(org) = profile
        .and_then(|p| p.get("organization"))
        .filter(|v| v.is_object())
    else {
        return Json::Null;
    };

    let raw_status = org
        .get_str("subscription_status")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let org_type = org
        .get_str("organization_type")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let billing_type = org
        .get_str("billing_type")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();

    let invoice_url = sanitize_https_url(org.get_str("payment_auth_hosted_invoice_url"));
    let trial_ends_at = org
        .get("claude_code_trial_ends_at")
        .and_then(to_iso_string_json);
    let created_at = org
        .get("subscription_created_at")
        .and_then(to_iso_string_json);
    let explicit_end = [
        org.get("current_period_end"),
        org.get("subscription_ends_at"),
        org.get("cancel_at"),
        org.get("renews_at"),
        org.get("ends_at"),
    ]
    .into_iter()
    .flatten()
    .find_map(to_iso_string_json);

    if matches!(
        raw_status.as_str(),
        "past_due" | "unpaid" | "incomplete" | "incomplete_expired"
    ) {
        return json_obj! {
            "status" => "past_due",
            "endsAt" => explicit_end,
            "periodStart" => created_at,
            "billingPeriod" => Json::Null,
            "willRenew" => true,
            "estimated" => false,
            "source" => "api",
            "actionUrl" => invoice_url.unwrap_or_else(|| CLAUDE_BILLING_URL.to_string()),
        };
    }

    let trial_active = trial_ends_at
        .as_deref()
        .and_then(to_timestamp_ms_str)
        .map_or(false, |ms| ms > now);
    if raw_status == "trialing" || trial_active {
        return json_obj! {
            "status" => "trialing",
            "endsAt" => trial_ends_at.or(explicit_end),
            "periodStart" => created_at,
            "billingPeriod" => Json::Null,
            "willRenew" => true,
            "estimated" => false,
            "source" => "api",
            "actionUrl" => CLAUDE_BILLING_URL,
        };
    }

    // Free / unbilled accounts with a historical 'canceled' status do NOT have an active subscription
    if org_type == "claude_free" || billing_type == "none" {
        return Json::Null;
    }

    if raw_status == "canceled" || raw_status == "cancelled" {
        let win: Option<(Option<String>, Option<String>)> = if explicit_end.is_some() {
            Some((created_at.clone(), explicit_end.clone()))
        } else {
            created_at.as_deref().and_then(|c| {
                compute_monthly_anniversary_window(c, now)
                    .map(|(ps, ea)| (Some(ps), Some(ea)))
            })
        };
        let has_win = win.is_some();
        let (period_start, ends_at) = match win {
            Some((ps, ea)) => (ps, ea),
            None => (created_at, None),
        };
        return json_obj! {
            "status" => "canceling",
            "endsAt" => ends_at,
            "periodStart" => period_start,
            "billingPeriod" => if has_win { Some("monthly") } else { None },
            "willRenew" => false,
            "estimated" => explicit_end.is_none() && has_win,
            "source" => "api",
            "actionUrl" => CLAUDE_BILLING_URL,
        };
    }

    if raw_status == "active" && (billing_type == "stripe_subscription" || explicit_end.is_some()) {
        let win: Option<(Option<String>, String)> = if let Some(ref ee) = explicit_end {
            Some((created_at.clone(), ee.clone()))
        } else {
            created_at.as_deref().and_then(|c| {
                compute_monthly_anniversary_window(c, now).map(|(ps, ea)| (Some(ps), ea))
            })
        };
        if let Some((period_start, ends_at)) = win {
            return json_obj! {
                "status" => "active",
                "endsAt" => ends_at,
                "periodStart" => period_start,
                "billingPeriod" => "monthly",
                "willRenew" => true,
                "estimated" => explicit_end.is_none(),
                "source" => "api",
                "actionUrl" => CLAUDE_BILLING_URL,
            };
        }
    }

    Json::Null
}

pub fn is_free_plan_profile(profile: Option<&Json>) -> bool {
    let Some(p) = profile.filter(|v| v.is_object()) else {
        return false;
    };
    let acct = p.get("account");
    let org = p.get("organization");
    let has_paid_flag = acct.and_then(|a| a.get_bool("has_claude_pro")) == Some(true)
        || acct.and_then(|a| a.get_bool("has_claude_max")) == Some(true);
    if has_paid_flag {
        return false;
    }
    let org_type = org
        .and_then(|o| o.get_str("organization_type"))
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if org_type == "claude_free" {
        return true;
    }
    let billing_type = org
        .and_then(|o| o.get_str("billing_type"))
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let sub_status = org
        .and_then(|o| o.get_str("subscription_status"))
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if billing_type == "none"
        && (sub_status.is_empty() || sub_status == "canceled" || sub_status == "cancelled")
    {
        return true;
    }
    false
}

/// Cross-platform Electron `safeStorage` decryption:
/// - Windows: `v10` + `Local State` DPAPI master key + AES-256-GCM
/// - macOS: `v10` + Keychain `"Claude Safe Storage"` -> PBKDF2-HMAC-SHA1 (1003 iters) + AES-128-CBC
/// - Linux: `v10`/`v11` + Secret Service / `"peanuts"` -> PBKDF2-HMAC-SHA1 (1 iter) + AES-128-CBC
pub fn decrypt_electron_safe_storage(enc_base64: &str, desktop_dir: &Path) -> Option<String> {
    if enc_base64.is_empty() {
        return None;
    }
    let buf = base64_decode(enc_base64)?;
    #[cfg(windows)]
    {
        if buf.len() <= 31 || &buf[0..3] != b"v10" {
            return None;
        }
        let local_state = read_json_safe(&desktop_dir.join("Local State"))?;
        let enc_key_b64 = local_state
            .get("os_crypt")
            .and_then(|c| c.get_str("encrypted_key"))?;
        let key_buf = base64_decode(enc_key_b64)?;
        if key_buf.len() <= 5 || &key_buf[0..5] != b"DPAPI" {
            return None;
        }
        let master_key = crate::platform::crypto::dpapi_unprotect(&key_buf[5..])?;
        if master_key.len() != 32 {
            return None;
        }
        let iv = &buf[3..15];
        let ciphertext = &buf[15..buf.len() - 16];
        let tag = &buf[buf.len() - 16..];
        let plaintext = aes_256_gcm_decrypt(&master_key, iv, ciphertext, tag)?;
        let _ = (&aes_128_cbc_decrypt, &pbkdf2_hmac_sha1, &read_macos_keychain_password);
        String::from_utf8(plaintext).ok()
    }
    #[cfg(target_os = "macos")]
    {
        let _ = (desktop_dir, &aes_256_gcm_decrypt);
        if buf.len() <= 19 || &buf[0..3] != b"v10" {
            return None;
        }
        let secret = read_macos_keychain_password("Claude Safe Storage", None)?;
        let key = pbkdf2_hmac_sha1(secret.as_bytes(), b"saltysalt", 1003, 16);
        let iv = [b' '; 16];
        let plain = aes_128_cbc_decrypt(&key, &iv, &buf[3..])?;
        String::from_utf8(plain).ok()
    }
    #[cfg(target_os = "linux")]
    {
        let _ = (desktop_dir, &aes_256_gcm_decrypt, &read_macos_keychain_password);
        if buf.len() <= 19 || (&buf[0..3] != b"v10" && &buf[0..3] != b"v11") {
            return None;
        }
        let mut passwords: Vec<String> = Vec::new();
        if &buf[0..3] == b"v11" {
            if let Some(s) = crate::platform::crypto::read_linux_secret("application", "Claude") {
                passwords.push(s);
            }
            if let Some(s) = crate::platform::crypto::read_linux_secret("application", "claude") {
                passwords.push(s);
            }
        }
        passwords.push("peanuts".to_string());
        let iv = [b' '; 16];
        for pw in passwords {
            let key = pbkdf2_hmac_sha1(pw.as_bytes(), b"saltysalt", 1, 16);
            if let Some(plain) = aes_128_cbc_decrypt(&key, &iv, &buf[3..]) {
                if let Ok(s) = String::from_utf8(plain) {
                    return Some(s);
                }
            }
        }
        None
    }
}

pub struct ClaudeProvider {
    pub(crate) allow_cli_fallbacks: bool,
    pub cache_dir: PathBuf,
    pub home_dir: Option<PathBuf>,
    pub explicit_token: Option<String>,
    pub cache_path: PathBuf,
    pub profile_cache_path: PathBuf,
    pub backoff_path: PathBuf,
}

impl ClaudeProvider {
    pub fn new(
        cache_dir: PathBuf,
        home_dir: Option<PathBuf>,
        explicit_token: Option<String>,
    ) -> Self {
        let cleaned_token = explicit_token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let cache_path = cache_dir.join("claude_usage.json");
        let profile_cache_path = cache_dir.join("claude_profile.json");
        let backoff_path = cache_dir.join("claude_backoff.json");
        Self {
            cache_dir,
            home_dir,
            explicit_token: cleaned_token,
            allow_cli_fallbacks: false,
            cache_path,
            profile_cache_path,
            backoff_path,
        }
    }

    fn effective_home(&self) -> PathBuf {
        self.home_dir.clone().unwrap_or_else(home_dir)
    }

    fn find_claude_binary(&self) -> Option<PathBuf> {
        let home = self.effective_home();
        let mut candidates: Vec<PathBuf> = if cfg!(windows) {
            let local_app = if self.home_dir.is_some() {
                home.join("AppData").join("Local")
            } else {
                std::env::var("LOCALAPPDATA")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join("AppData").join("Local"))
            };
            vec![
                home.join(".local").join("bin").join("claude.exe"),
                local_app.join("Programs").join("claude").join("claude.exe"),
            ]
        } else {
            vec![
                home.join(".local").join("bin").join("claude"),
                PathBuf::from("/usr/local/bin/claude"),
                PathBuf::from("/opt/homebrew/bin/claude"),
                home.join(".npm-global").join("bin").join("claude"),
            ]
        };
        if let Some(path_os) = std::env::var_os("PATH") {
            let bin_name = if cfg!(windows) { "claude.exe" } else { "claude" };
            for dir in std::env::split_paths(&path_os) {
                candidates.push(dir.join(bin_name));
            }
        }
        candidates.into_iter().find(|p| p.is_file())
    }

    fn try_cli_token_refresh(&self) {
        if !self.allow_cli_fallbacks { return; }
        let now = now_ms();
        let prev = LAST_CLI_REFRESH_MS.load(Ordering::Relaxed);
        if prev > 0 && (now - prev) < CLI_REFRESH_COOLDOWN_MS {
            return;
        }
        LAST_CLI_REFRESH_MS.store(now, Ordering::Relaxed);
        if let Some(bin) = self.find_claude_binary() {
            let _ = run_hidden_cmd(&bin, &["auth", "status"], None, &[], 6000, false);
        }
    }

    fn read_credentials_file(&self) -> Option<AuthCredential> {
        let now = now_ms();
        let file = self.effective_home().join(".claude").join(".credentials.json");
        let file_sig = file_mtime_size(&file);
        if let Some((mtime, len)) = file_sig {
            let cache = CREDS_FILE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            if let Ok(guard) = cache.lock() {
                if let Some((cm, cl, cached_cred)) = guard.get(&file) {
                    if *cm == mtime && *cl == len {
                        if let Some(ref c) = cached_cred {
                            if !c.expired {
                                return Some(c.clone());
                            }
                        } else {
                            return None;
                        }
                    }
                }
            }
        }

        let parsed_opt = read_json_safe(&file).or_else(|| {
            if cfg!(target_os = "macos") && self.home_dir.is_none() {
                let raw = read_macos_keychain_password("Claude Code-credentials", None)?;
                Json::parse(&raw).ok()
            } else {
                None
            }
        });
        let Some(mut parsed) = parsed_opt else {
            if let Some((mtime, len)) = file_sig {
                let cache = CREDS_FILE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
                if let Ok(mut guard) = cache.lock() {
                    guard.insert(file, (mtime, len, None));
                }
            }
            return None;
        };
        let oauth = parsed.get("claudeAiOauth").filter(|v| v.is_object())?;
        if let Some(exp) = oauth.get_i64("expiresAt") {
            if exp > 0 && now >= exp - 60_000 && self.home_dir.is_none() {
                self.try_cli_token_refresh();
                if let Some(refreshed) = read_json_safe(&file).or_else(|| {
                    if cfg!(target_os = "macos") {
                        read_macos_keychain_password("Claude Code-credentials", None)
                            .and_then(|raw| Json::parse(&raw).ok())
                    } else {
                        None
                    }
                }) {
                    parsed = refreshed;
                }
            }
        }
        let updated = parsed.get("claudeAiOauth").filter(|v| v.is_object())?;
        let token = non_empty_str(updated.get_str("accessToken"))?.to_string();
        let plan = format_plan_name(updated.get_str("subscriptionType"));
        let expired = updated
            .get_i64("expiresAt")
            .map(|e| e > 0 && now >= e)
            .unwrap_or(false);
        let cred = AuthCredential {
            token,
            plan,
            expired,
        };
        if let Some((mtime, len)) = file_mtime_size(&file) {
            let cache = CREDS_FILE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            if let Ok(mut guard) = cache.lock() {
                if guard.len() > 16 {
                    guard.clear();
                }
                guard.insert(file, (mtime, len, Some(cred.clone())));
            }
        }
        Some(cred)
    }

    fn read_desktop_token(&self) -> Option<AuthCredential> {
        let now = now_ms();
        let home = self.effective_home();
        let desktop_dir = if cfg!(windows) {
            let app_data = if self.home_dir.is_some() {
                home.join("AppData").join("Roaming")
            } else {
                std::env::var("APPDATA")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .map(PathBuf::from)
                    .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            };
            app_data.join("Claude")
        } else if cfg!(target_os = "macos") {
            home.join("Library")
                .join("Application Support")
                .join("Claude")
        } else {
            home.join(".config").join("Claude")
        };

        let cfg_path = desktop_dir.join("config.json");
        let cfg_sig = file_mtime_size(&cfg_path)?;
        let cache = DESKTOP_TOKEN_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(guard) = cache.lock() {
            if let Some((cm, cl, cached_cred)) = guard.get(&cfg_path) {
                if *cm == cfg_sig.0 && *cl == cfg_sig.1 {
                    return cached_cred.clone();
                }
            }
        }

        let cfg = read_json_safe(&cfg_path)?;
        let mut candidates: Vec<(bool, Option<i64>, String)> = Vec::new();

        for key in ["oauth:tokenCache", "oauth:tokenCacheV2"] {
            let Some(enc) = cfg.get_str(key) else {
                continue;
            };
            let Some(dec) = decrypt_electron_safe_storage(enc, &desktop_dir) else {
                continue;
            };
            let Ok(obj) = Json::parse(&dec) else {
                continue;
            };
            let Some(entries) = obj.as_object() else {
                continue;
            };
            for (entry_key, entry) in entries {
                let tok = entry
                    .get_str("token")
                    .or_else(|| entry.get_str("accessToken"))
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let Some(tok) = tok else {
                    continue;
                };
                let exp = entry.get_i64("expiresAt");
                if let Some(e) = exp {
                    if e <= now + 60_000 {
                        continue;
                    }
                }
                candidates.push((
                    entry_key.contains("user:profile"),
                    exp,
                    tok.to_string(),
                ));
            }
        }

        let result = if candidates.is_empty() {
            None
        } else {
            candidates.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| b.1.unwrap_or(0).cmp(&a.1.unwrap_or(0)))
            });
            let (_, _, best_tok) = candidates.remove(0);
            Some(AuthCredential {
                token: best_tok,
                plan: "Desktop".to_string(),
                expired: false,
            })
        };

        if let Ok(mut guard) = cache.lock() {
            if guard.len() > 16 {
                guard.clear();
            }
            guard.insert(cfg_path, (cfg_sig.0, cfg_sig.1, result.clone()));
        }
        result
    }

    fn read_local_oauth_account(&self) -> Option<(Option<String>, Option<String>, Option<String>)> {
        let cfg = read_json_safe(&self.effective_home().join(".claude.json"))?;
        let acct = cfg.get("oauthAccount").filter(|v| v.is_object())?;
        let email = non_empty_str(acct.get_str("emailAddress"))
            .or_else(|| non_empty_str(acct.get_str("email")))
            .map(String::from);
        let uuid = non_empty_str(acct.get_str("accountUuid"))
            .or_else(|| non_empty_str(acct.get_str("uuid")))
            .map(String::from);
        let name = non_empty_str(acct.get_str("displayName"))
            .or_else(|| non_empty_str(acct.get_str("fullName")))
            .map(String::from);
        if email.is_none() && uuid.is_none() && name.is_none() {
            return None;
        }
        Some((email, uuid, name))
    }

    /// Discover currently authenticated local Claude session for manual rescanning.
    /// Requires a live, non-expired local credential and never mistakes cached usage
    /// or cached profiles alone for an authenticated session.
    pub fn discover_local_accounts(&self, now: i64) -> Vec<DiscoveredLocalAccount> {
        let Some(auth) = self.resolve_auth() else {
            return Vec::new();
        };
        if auth.expired || is_jwt_expired(&auth.token, now) {
            return Vec::new();
        }

        let local = if self.explicit_token.is_none() && auth.plan != "Desktop" {
            self.read_local_oauth_account()
        } else {
            None
        };
        let (mut email, mut uuid, mut name) = local.unwrap_or_default();
        let scoped = self.for_session(&auth.token);
        if let Some(prof) = read_json_safe(&scoped.profile_cache_path) {
            if let Some(acct) = prof.get("data").and_then(|v| v.get("account")) {
                email = non_empty_str(acct.get_str("email")).map(String::from);
                uuid = non_empty_str(acct.get_str("uuid")).map(String::from);
                name = non_empty_str(acct.get_str("display_name")).map(String::from);
            }
        }

        let account_key = email
            .as_deref()
            .map(|e| e.to_ascii_lowercase())
            .or_else(|| uuid.clone())
            .unwrap_or_else(|| crate::utils::short_hash(&auth.token, 32));
        let label = format_account_handle(email.as_deref(), name.as_deref(), "Claude");
        let source_label = if self.explicit_token.is_some() {
            "Config"
        } else if auth.plan == "Desktop" {
            "Claude Desktop"
        } else {
            "Claude CLI"
        };

        vec![DiscoveredLocalAccount {
            provider_type: "claude".to_string(),
            account_key,
            email,
            label,
            source_label: source_label.to_string(),
        }]
    }

    fn resolve_auth(&self) -> Option<AuthCredential> {
        if let Some(ref tok) = self.explicit_token {
            return Some(AuthCredential {
                token: tok.clone(),
                plan: "Pro".to_string(),
                expired: false,
            });
        }
        self.read_credentials_file()
            .or_else(|| self.read_desktop_token())
    }

    fn get_claude_cli_version(&self) -> String {
        if !self.allow_cli_fallbacks {
            return CACHED_CLI_VERSION.get().cloned().unwrap_or_else(|| "2.1.114".to_string());
        }
        CACHED_CLI_VERSION
            .get_or_init(|| {
                if let Some(bin) = self.find_claude_binary() {
                    let out = run_hidden_cmd(&bin, &["--version"], None, &[], 2000, false);
                    if out.ok {
                        if let Some(ver) = extract_semver(&out.stdout) {
                            return ver;
                        }
                    }
                }
                "2.1.114".to_string()
            })
            .clone()
    }

    fn call_usage_api(&self, token: &str) -> HttpResponse {
        let ver = self.get_claude_cli_version();
        let auth_hdr = format!("Bearer {}", token);
        let ua_hdr = format!("claude-cli/{} (external, cli)", ver);
        let headers = [
            ("Authorization", auth_hdr.as_str()),
            ("anthropic-beta", "oauth-2025-04-20"),
            ("Accept", "application/json"),
            ("User-Agent", ua_hdr.as_str()),
        ];
        json_request(
            "GET",
            "https://api.anthropic.com/api/oauth/usage?cedar_ember=1",
            &headers,
            None,
            5500,
            true,
        )
    }

    fn call_profile_api(&self, token: &str) -> HttpResponse {
        let ver = self.get_claude_cli_version();
        let auth_hdr = format!("Bearer {}", token);
        let ua_hdr = format!("claude-cli/{} (external, cli)", ver);
        let headers = [
            ("Authorization", auth_hdr.as_str()),
            ("anthropic-beta", "oauth-2025-04-20"),
            ("Accept", "application/json"),
            ("User-Agent", ua_hdr.as_str()),
        ];
        json_request(
            "GET",
            "https://api.anthropic.com/api/oauth/profile",
            &headers,
            None,
            4500,
            true,
        )
    }

    fn for_session(&self, token: &str) -> Self {
        let mut scoped = Self::new(self.cache_dir.clone(), self.home_dir.clone(), self.explicit_token.clone());
        scoped.allow_cli_fallbacks = self.allow_cli_fallbacks;
        let key = crate::utils::short_hash(token, 32);
        scoped.profile_cache_path = self.cache_dir.join(format!("claude_profile_{key}.json"));
        scoped.cache_path = self.cache_dir.join(format!("claude_usage_{key}.json"));
        scoped.backoff_path = self.cache_dir.join(format!("claude_backoff_{key}.json"));
        scoped
    }

    fn fetch_profile(&self, force: bool, now: i64, auth: &AuthCredential) -> Option<Json> {
        let cached = read_json_safe(&self.profile_cache_path);
        if !force {
            if let Some(ref c) = cached {
                if let (Some(data), Some(fetched_at)) = (c.get("data"), c.get_i64("fetchedAt")) {
                    if fetched_at > 0 && (now - fetched_at) < PROFILE_CACHE_MS {
                        return Some(data.clone());
                    }
                }
            }
        }

        let res = self.call_profile_api(&auth.token);
        if res.ok {
            if let Some(json) = res.json() {
                let cache_obj = json_obj! {
                    "fetchedAt" => now,
                    "data" => json.clone(),
                };
                write_json_safe(&self.profile_cache_path, &cache_obj);
                return Some(json);
            }
        }
        cached.and_then(|c| c.get("data").cloned())
    }

    /// Fetches live Claude usage via the local Claude Code CLI's stream-json `get_usage`
    /// control request (`initialize` -> `get_usage`, 9500ms timeout), ONLY as a rate-limited
    /// 429 fallback. Explicitly disables user MCP servers, slash commands, and session persistence,
    /// and binds the child to a Win32 Job Object / Unix process group so zero orphans survive.
    fn fetch_via_cli_control(&self, timeout_ms: u64) -> Option<CliUsageResult> {
        let bin = self.find_claude_binary()?;
        let mut cmd = Command::new(&bin);
        cmd.args([
            "--output-format",
            "stream-json",
            "--input-format",
            "stream-json",
            "--verbose",
            "--permission-mode",
            "default",
            "--strict-mcp-config",
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
            "--no-session-persistence",
            "--disable-slash-commands",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

        let (mut child, mut job) = spawn_in_job(&mut cmd).ok()?;
        let mut stdin = child.stdin.take()?;
        let stdout = child.stdout.take()?;

        let (tx, rx) = mpsc::channel::<Option<CliUsageResult>>();
        thread::spawn(move || {
            let init_msg = json_obj! {
                "type" => "control_request",
                "request_id" => "luw-init",
                "request" => json_obj! { "subtype" => "initialize" },
            };
            let init_line = format!("{}\n", init_msg.to_string_compact());
            if stdin.write_all(init_line.as_bytes()).is_err() || stdin.flush().is_err() {
                let _ = tx.send(None);
                return;
            }

            let reader = BufReader::new(stdout);
            for line in reader.lines().map_while(Result::ok) {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = Json::parse(trimmed) else {
                    continue;
                };
                if msg.get_str("type") != Some("control_response") {
                    continue;
                }
                let Some(resp) = msg.get("response") else {
                    continue;
                };
                match resp.get_str("request_id") {
                    Some("luw-init") => {
                        let usage_msg = json_obj! {
                            "type" => "control_request",
                            "request_id" => "luw-usage",
                            "request" => json_obj! {
                                "subtype" => "get_usage",
                                "skip_behaviors" => true,
                            },
                        };
                        let usage_line = format!("{}\n", usage_msg.to_string_compact());
                        if stdin.write_all(usage_line.as_bytes()).is_err() || stdin.flush().is_err()
                        {
                            let _ = tx.send(None);
                            return;
                        }
                    }
                    Some("luw-usage") => {
                        let payload = resp.get("response");
                        if resp.get_str("subtype") == Some("success") {
                            if let Some(p) = payload {
                                if p.get_bool("rate_limits_available") == Some(true) {
                                    if let Some(limits) = p.get("rate_limits") {
                                        let _ = tx.send(Some(CliUsageResult {
                                            data: limits.clone(),
                                            plan: format_plan_name(
                                                p.get_str("subscription_type"),
                                            ),
                                        }));
                                        return;
                                    }
                                }
                            }
                        }
                        let _ = tx.send(None);
                        return;
                    }
                    _ => {}
                }
            }
            let _ = tx.send(None);
        });

        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let result = loop {
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                break None;
            }
            match rx.recv_timeout(rem.min(Duration::from_millis(100))) {
                Ok(val) => break val,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Ok(Some(_)) = child.try_wait() {
                        break rx.try_recv().ok().flatten();
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break None,
            }
        };

        job.terminate();
        let _ = child.kill();
        let _ = child.wait();
        result
    }

    pub fn normalize(
        data: &Json,
        profile: Option<&Json>,
        meta: &Json,
        now: i64,
    ) -> Option<Json> {
        if !data.is_object() {
            return None;
        }

        let effective_profile = profile.or_else(|| meta.get("profile").filter(|v| v.is_object()));

        let mut buckets: Vec<Json> = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();

        let mut add_window = |id: &str,
                              label: &str,
                              win: Option<&Json>,
                              detail_extra: &str,
                              window_seconds: Option<i64>| {
            if seen_ids.contains(id) {
                return;
            }
            let Some(win) = win.filter(|v| v.is_object()) else {
                return;
            };
            let raw_util = win
                .get("utilization")
                .filter(|v| !v.is_null())
                .or_else(|| win.get("percent").filter(|v| !v.is_null()));
            let Some(num) = raw_util.and_then(json_to_f64) else {
                return;
            };
            let Some(used_pct) = clamp_pct(num) else {
                return;
            };
            let Some(remaining_pct) = clamp_pct(100.0 - used_pct) else {
                return;
            };
            let reset_at = win.get("resets_at").and_then(to_iso_string_json);
            let blocked_by = non_empty_str(win.get_str("locked_reason"));

            seen_ids.insert(id.to_string());
            buckets.push(json_obj! {
                "id" => id,
                "label" => label,
                "remainingPct" => remaining_pct,
                "usedPct" => used_pct,
                "unlimited" => false,
                "resetAt" => reset_at,
                "windowSeconds" => window_seconds,
                "detail" => detail_extra,
                "blockedBy" => blocked_by,
            });
        };

        // Concise breakdown note for 7d window if Anthropic returned active rows
        let mut weekly_breakdown = String::new();
        if let Some(rows) = data
            .get("seven_day_breakdown")
            .and_then(|b| b.get("rows"))
            .and_then(|r| r.as_array())
        {
            let parts: Vec<String> = rows
                .iter()
                .filter(|r| {
                    let pol = r
                        .get("percent_of_limit")
                        .and_then(json_to_f64)
                        .unwrap_or(0.0);
                    let pct = r.get("percent").and_then(json_to_f64).unwrap_or(0.0);
                    pol > 0.0 || pct > 0.0
                })
                .map(|r| {
                    let name = r.get_str("display_name").unwrap_or("");
                    let pct = r
                        .get("percent")
                        .map(format_json_scalar)
                        .unwrap_or_else(|| "0".to_string());
                    format!("{} {}%", name, pct)
                })
                .collect();
            if !parts.is_empty() {
                weekly_breakdown = parts.join(" · ");
            }
        }

        // Primary 5h and 7d windows: prefer five_hour/seven_day, fall back to limits[]
        let limits = data.get("limits").and_then(|l| l.as_array());
        let session_limit = limits.and_then(|arr| {
            arr.iter().find(|l| {
                l.get_str("kind") == Some("session") || l.get_str("group") == Some("session")
            })
        });
        let weekly_limit = limits.and_then(|arr| {
            arr.iter().find(|l| {
                l.get_str("kind") == Some("weekly_all") || l.get_str("group") == Some("weekly")
            })
        });

        let five_hour_win = data
            .get("five_hour")
            .filter(|v| v.is_object())
            .or(session_limit);
        let seven_day_win = data
            .get("seven_day")
            .filter(|v| v.is_object())
            .or(weekly_limit);

        add_window("claude-5h", "5h Window", five_hour_win, "", Some(5 * 3600));
        add_window(
            "claude-7d",
            "Weekly",
            seven_day_win,
            &weekly_breakdown,
            Some(7 * 86_400),
        );
        add_window(
            "claude-7d-sonnet",
            "Sonnet Weekly",
            data.get("seven_day_sonnet"),
            "",
            Some(7 * 86_400),
        );
        add_window(
            "claude-7d-opus",
            "Opus Weekly",
            data.get("seven_day_opus"),
            "",
            Some(7 * 86_400),
        );
        add_window(
            "claude-7d-cowork",
            "Cowork Weekly",
            data.get("seven_day_cowork"),
            "",
            Some(7 * 86_400),
        );

        // Support model_scoped windows
        if let Some(scoped) = data.get("model_scoped").and_then(|m| m.as_array()) {
            for m in scoped {
                let Some(display_name) = m.get_str("display_name") else {
                    continue;
                };
                if m.get("utilization").map_or(true, |v| v.is_null()) {
                    continue;
                }
                let id = format!("claude-scoped-{}", slugify(display_name));
                add_window(&id, display_name, Some(m), "", Some(7 * 86_400));
            }
        }

        // Extra usage
        if let Some(eu) = data.get("extra_usage").filter(|v| v.is_object()) {
            if eu.get_bool("is_enabled") == Some(true)
                && eu.get("utilization").map_or(false, |v| !v.is_null())
            {
                let used = eu
                    .get("utilization")
                    .and_then(json_to_f64)
                    .and_then(clamp_pct);
                let rem = used.and_then(|u| clamp_pct(100.0 - u));
                let spent = eu.get("used_credits").filter(|v| !v.is_null());
                let limit = eu.get("monthly_limit").filter(|v| !v.is_null());
                let currency = non_empty_str(eu.get_str("currency")).unwrap_or("USD");
                let detail = match (spent, limit) {
                    (Some(s), Some(l)) => {
                        format!(
                            "{} / {} {}",
                            format_json_scalar(s),
                            format_json_scalar(l),
                            currency
                        )
                    }
                    _ => "Extra usage enabled".to_string(),
                };
                let blocked_by = if eu.get_bool("spend_limit_reached") == Some(true) {
                    Some("Spend limit reached")
                } else {
                    None
                };
                buckets.push(json_obj! {
                    "id" => "claude-extra",
                    "label" => "Extra Usage",
                    "remainingPct" => rem,
                    "usedPct" => used,
                    "unlimited" => false,
                    "resetAt" => Json::Null,
                    "detail" => detail,
                    "blockedBy" => blocked_by,
                });
            }
        }

        if buckets.is_empty() {
            return None;
        }

        let fetched_at = meta.get_i64("fetchedAt").filter(|&t| t > 0).unwrap_or(now);
        let status = non_empty_str(meta.get_str("status")).unwrap_or("live");
        let status_detail = meta.get_str("statusDetail").unwrap_or("");
        let source = non_empty_str(meta.get_str("source")).unwrap_or("oauth_api");
        let reset_credits = parse_cedar_ember_credits(data, now);
        let subscription = parse_subscription(effective_profile, now);

        let profile_plan = effective_profile
            .and_then(|p| p.get("organization"))
            .and_then(|o| non_empty_str(o.get_str("organization_type")))
            .map(|ot| format_plan_name(Some(ot)));
        let meta_plan = non_empty_str(meta.get_str("plan"));
        let plan = match meta_plan {
            Some(mp) if mp != "Desktop" => mp.to_string(),
            Some(mp) => profile_plan.unwrap_or_else(|| mp.to_string()),
            None => profile_plan.unwrap_or_else(|| "Pro".to_string()),
        };

        let acct = effective_profile.and_then(|p| p.get("account"));
        let account_email = acct.and_then(|a| non_empty_str(a.get_str("email")));
        let account_name = acct.and_then(|a| {
            non_empty_str(a.get_str("display_name"))
                .or_else(|| non_empty_str(a.get_str("full_name")))
        });
        let account_uuid = acct.and_then(|a| non_empty_str(a.get_str("uuid")));
        let account_key = account_email
            .map(|e| e.to_ascii_lowercase())
            .or_else(|| account_uuid.map(|u| u.to_string()))
            .unwrap_or_else(|| "default".to_string());
        let has_nickname = non_empty_str(meta.get_str("alias")).is_some();
        let account_label = non_empty_str(meta.get_str("alias"))
            .map(|s| s.to_string())
            .unwrap_or_else(|| format_account_handle(account_email, account_name, "Claude"));

        let card_id = non_empty_str(meta.get_str("cardId")).unwrap_or("claude");
        let account_source = if source == "cli_control" {
            "Claude CLI"
        } else {
            "OAuth"
        };
        let is_active_account = meta.get_bool("isActiveAccount").unwrap_or(true);

        Some(json_obj! {
            "id" => card_id,
            "providerType" => "claude",
            "name" => "Claude",
            "plan" => plan,
            "accountId" => account_uuid.or(account_email),
            "accountKey" => account_key,
            "accountEmail" => account_email,
            "accountLabel" => account_label,
            "hasNickname" => has_nickname,
            "accountSource" => account_source,
            "isActiveAccount" => is_active_account,
            "status" => status,
            "statusDetail" => status_detail,
            "fetchedAt" => fetched_at,
            "source" => source,
            "resetCredits" => reset_credits,
            "subscription" => subscription,
            "sections" => vec![json_obj! {
                "id" => "claude-main",
                "label" => Json::Null,
                "buckets" => buckets,
            }],
        })
    }

    fn lookup_alias(registry: &mut AccountRegistry, profile: Option<&Json>) -> String {
        let acct = profile.and_then(|p| p.get("account"));
        let key = acct
            .and_then(|a| non_empty_str(a.get_str("email")).map(|e| e.to_ascii_lowercase()))
            .or_else(|| acct.and_then(|a| non_empty_str(a.get_str("uuid")).map(|u| u.to_string())));
        let Some(k) = key else {
            return String::new();
        };
        registry
            .get("claude", &k)
            .and_then(|e| e.get_str("alias").map(|s| s.to_string()))
            .unwrap_or_default()
    }

    fn from_cache(
        &self,
        registry: &mut AccountRegistry,
        status: Option<&str>,
        status_detail: Option<&str>,
        plan: Option<&str>,
        now: i64,
        profile: Option<&Json>,
    ) -> Option<Json> {
        let cached = read_json_safe(&self.cache_path)?;
        let data = cached.get("data")?;
        let profile_from_disk = if profile.is_none() {
            read_json_safe(&self.profile_cache_path).and_then(|p| p.get("data").cloned())
        } else {
            None
        };
        let effective_profile = profile.or(profile_from_disk.as_ref());
        let fetched_at = cached.get_i64("fetchedAt").unwrap_or(0);
        let age = now - fetched_at;
        let effective_status = status.unwrap_or(if age > STALE_AFTER_MS {
            "error"
        } else {
            "cached"
        });
        let effective_detail = status_detail.unwrap_or(if age > STALE_AFTER_MS {
            "Stale cache · re-sign in to Claude"
        } else {
            "Cached"
        });
        let effective_plan = non_empty_str(cached.get_str("plan"))
            .or(plan)
            .unwrap_or("Pro");
        let alias = Self::lookup_alias(registry, effective_profile);
        let meta = json_obj! {
            "fetchedAt" => if fetched_at > 0 { fetched_at } else { now },
            "status" => effective_status,
            "statusDetail" => effective_detail,
            "plan" => effective_plan,
            "source" => "cache",
            "alias" => alias,
        };
        Self::normalize(data, effective_profile, &meta, now)
    }

    fn build_free_plan_card(
        &self,
        registry: &mut AccountRegistry,
        profile: &Json,
        now: i64,
    ) -> Json {
        let acct = profile.get("account");
        let account_email = acct.and_then(|a| non_empty_str(a.get_str("email")));
        let account_name = acct.and_then(|a| {
            non_empty_str(a.get_str("display_name"))
                .or_else(|| non_empty_str(a.get_str("full_name")))
        });
        let account_uuid = acct.and_then(|a| non_empty_str(a.get_str("uuid")));
        let account_key = account_email
            .map(|e| e.to_ascii_lowercase())
            .or_else(|| account_uuid.map(|u| u.to_string()))
            .unwrap_or_else(|| "default".to_string());

        let reg_alias = if account_key != "default" {
            registry
                .get("claude", &account_key)
                .and_then(|e| non_empty_str(e.get_str("alias")).map(|s| s.to_string()))
        } else {
            None
        };
        let has_nickname = reg_alias.is_some();
        let account_label = reg_alias
            .unwrap_or_else(|| format_account_handle(account_email, account_name, "Claude"));

        let card = json_obj! {
            "id" => "claude",
            "providerType" => "claude",
            "name" => "Claude",
            "plan" => "Free",
            "accountId" => account_uuid.or(account_email),
            "accountKey" => account_key.clone(),
            "accountEmail" => account_email,
            "accountLabel" => account_label,
            "hasNickname" => has_nickname,
            "accountSource" => "Account",
            "isActiveAccount" => true,
            "status" => "live",
            "statusDetail" => "Free plan · no active usage quota",
            "fetchedAt" => now,
            "source" => "oauth_profile",
            "resetCredits" => Json::Null,
            "subscription" => Json::Null,
            "sections" => Json::array(),
        };

        if account_key != "default" {
            let patch = json_obj! {
                "accountId" => card.get("accountId").cloned().unwrap_or(Json::Null),
                "email" => account_email,
                "sourceLabel" => "Account",
                "isActiveNow" => true,
                "lastSnapshot" => card.clone(),
            };
            registry.upsert("claude", &account_key, patch, now);
        }

        card
    }

    fn remember_live_account(registry: &mut AccountRegistry, card: &Json, now: i64) {
        let Some(account_key) = non_empty_str(card.get_str("accountKey")) else {
            return;
        };
        if account_key == "default" {
            return;
        }
        let patch = json_obj! {
            "accountId" => card.get("accountId").cloned().unwrap_or(Json::Null),
            "email" => card.get("accountEmail").cloned().unwrap_or(Json::Null),
            "sourceLabel" => card.get_str("accountSource").unwrap_or("Claude"),
            "isActiveNow" => true,
        };
        registry.upsert("claude", account_key, patch, now);
    }

    pub fn fetch(&self, registry: &mut AccountRegistry, force: bool) -> Option<Json> {
        let auth = self.resolve_auth()?;
        let scoped = self.for_session(&auth.token);
        let mut card = scoped.fetch_session(registry, force, &auth)?;
        if self.resolve_auth()?.token != auth.token {
            return None;
        }
        if matches!(card.get_str("accountKey"), None | Some("default")) {
            let item = self.discover_local_accounts(now_ms()).pop()?;
            card.set("accountKey", Json::from(item.account_key));
            card.set("accountLabel", Json::from(item.label));
            card.set("accountEmail", Json::from(item.email));
        }
        Some(card)
    }

    fn fetch_session(&self, registry: &mut AccountRegistry, force: bool, auth: &AuthCredential) -> Option<Json> {
        let now = now_ms();
        let cached = read_json_safe(&self.cache_path);
        let cached_age = cached
            .as_ref()
            .and_then(|c| c.get_i64("fetchedAt"))
            .filter(|&t| t > 0)
            .map(|t| now - t)
            .unwrap_or(i64::MAX);

        let profile_early = self.fetch_profile(force, now, auth);

        // If the account is on the Free plan, clear stale Pro usage cache and return a clean Free card
        if is_free_plan_profile(profile_early.as_ref()) {
            let _ = fs::remove_file(&self.cache_path);
            clear_backoff(&self.backoff_path);
            if let Some(ref prof) = profile_early {
                return Some(self.build_free_plan_card(registry, prof, now));
            }
        }

        // Smart cooldown: 90s on background polls, 10s min gap on manual force refresh
        let min_cache_ms = if force { 10_000 } else { 90_000 };
        if let Some(ref c) = cached {
            if let Some(data) = c.get("data") {
                if cached_age < min_cache_ms {
                    let alias = Self::lookup_alias(registry, profile_early.as_ref());
                    let meta = json_obj! {
                        "fetchedAt" => c.get_i64("fetchedAt").unwrap_or(now),
                        "status" => "live",
                        "plan" => non_empty_str(c.get_str("plan")).unwrap_or("Pro"),
                        "source" => non_empty_str(c.get_str("source")).unwrap_or("cli_control"),
                        "alias" => alias,
                    };
                    let card = Self::normalize(data, profile_early.as_ref(), &meta, now);
                    if let Some(ref c) = card {
                        Self::remember_live_account(registry, c, now);
                    }
                    return card;
                }
            }
        }

        // 1. Primary path (ZERO subprocesses!): direct OAuth HTTP endpoint (respecting 429 backoff).
        let backoff = read_backoff(&self.backoff_path);
        let can_use_cli_fallback = self.allow_cli_fallbacks
            && self.explicit_token.is_none()
            && auth.plan != "Desktop";

        let try_cli_fallback = |now_ts: i64| -> Option<CliUsageResult> {
            if !can_use_cli_fallback {
                return None;
            }
            let last = LAST_CLI_CONTROL_MS.load(Ordering::Relaxed);
            if last > 0 && (now_ts - last) < CLI_CONTROL_COOLDOWN_MS {
                return None;
            }
            LAST_CLI_CONTROL_MS.store(now_ts, Ordering::Relaxed);
            self.fetch_via_cli_control(9500)
        };

        if backoff.until > now {
            if let Some(cli_res) = try_cli_fallback(now) {
                if self.resolve_auth()?.token != auth.token {
                    return None;
                }
                clear_backoff(&self.backoff_path);
                let cache_obj = json_obj! {
                    "fetchedAt" => now,
                    "plan" => cli_res.plan.clone(),
                    "source" => "cli_control",
                    "data" => cli_res.data.clone(),
                };
                write_json_safe(&self.cache_path, &cache_obj);
                let alias = Self::lookup_alias(registry, profile_early.as_ref());
                let meta = json_obj! {
                    "fetchedAt" => now,
                    "status" => "live",
                    "plan" => cli_res.plan,
                    "source" => "cli_control",
                    "alias" => alias,
                };
                let card = Self::normalize(&cli_res.data, profile_early.as_ref(), &meta, now);
                if let Some(ref c) = card {
                    Self::remember_live_account(registry, c, now);
                }
                return card;
            }
            let wait_str = format_duration_ms(backoff.until - now);
            let detail = format!("Rate limited · retry in {}", wait_str);
            return self.from_cache(
                registry,
                Some("rate_limited"),
                Some(&detail),
                None,
                now,
                profile_early.as_ref(),
            );
        }

        let res = self.call_usage_api(&auth.token);
        if (res.status == 401 || res.status == 403) && self.explicit_token.is_none() {
            self.try_cli_token_refresh();
            // A refreshed credential must resolve its own profile before fetching usage.
            if self.resolve_auth()?.token != auth.token {
                return None;
            }
        }

        if res.status == 429 {
            // Only fall back to spawning `claude.exe` when direct HTTP is rate-limited (429),
            // with strict MCP-disabled flags, Job Object containment, and an 8-min cooldown.
            if let Some(cli_res) = try_cli_fallback(now) {
                if self.resolve_auth()?.token != auth.token {
                    return None;
                }
                clear_backoff(&self.backoff_path);
                let cache_obj = json_obj! {
                    "fetchedAt" => now,
                    "plan" => cli_res.plan.clone(),
                    "source" => "cli_control",
                    "data" => cli_res.data.clone(),
                };
                write_json_safe(&self.cache_path, &cache_obj);
                let alias = Self::lookup_alias(registry, profile_early.as_ref());
                let meta = json_obj! {
                    "fetchedAt" => now,
                    "status" => "live",
                    "plan" => cli_res.plan,
                    "source" => "cli_control",
                    "alias" => alias,
                };
                let card = Self::normalize(&cli_res.data, profile_early.as_ref(), &meta, now);
                if let Some(ref c) = card {
                    Self::remember_live_account(registry, c, now);
                }
                return card;
            }

            let retry_sec = parse_retry_after(res.header("retry-after"));
            let state = record_claude_backoff(&self.backoff_path, retry_sec, now);
            let wait_str = format_duration_ms(state.until - now);
            let detail = format!("Rate limited · retry in {}", wait_str);
            return self.from_cache(
                registry,
                Some("rate_limited"),
                Some(&detail),
                Some(&auth.plan),
                now,
                profile_early.as_ref(),
            );
        }

        if res.ok {
            if let Some(json) = res.json() {
                clear_backoff(&self.backoff_path);
                let cache_obj = json_obj! {
                    "fetchedAt" => now,
                    "plan" => auth.plan.clone(),
                    "source" => "oauth_api",
                    "data" => json.clone(),
                };
                write_json_safe(&self.cache_path, &cache_obj);
                let alias = Self::lookup_alias(registry, profile_early.as_ref());
                let meta = json_obj! {
                    "fetchedAt" => now,
                    "status" => "live",
                    "plan" => auth.plan.clone(),
                    "source" => "oauth_api",
                    "alias" => alias,
                };
                let card = Self::normalize(&json, profile_early.as_ref(), &meta, now);
                if let Some(ref c) = card {
                    Self::remember_live_account(registry, c, now);
                }
                return card;
            }
        }

        let err_msg = if res.status == 401 || res.status == 403 {
            "Auth expired · run \"claude auth login\"".to_string()
        } else if res.status > 0 {
            format!("Unavailable (HTTP {})", res.status)
        } else {
            "Unavailable (HTTP network)".to_string()
        };

        self.from_cache(
            registry,
            Some("error"),
            Some(&err_msg),
            Some(&auth.plan),
            now,
            profile_early.as_ref(),
        )
        .or_else(|| {
            Some(json_obj! {
                "id" => "claude",
                "name" => "Claude",
                "plan" => auth.plan.clone(),
                "status" => "error",
                "statusDetail" => err_msg,
                "fetchedAt" => now,
                "source" => "oauth_api",
                "subscription" => parse_subscription(profile_early.as_ref(), now),
                "sections" => Json::array(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::parse_date_ms;

    #[test]
    fn parses_5h_7d_breakdown_model_specific_and_retains_cached_5h() {
        let now_live = parse_date_ms("2026-12-01T11:00:00Z").unwrap();
        let data = json_obj! {
            "five_hour" => json_obj! { "utilization" => 12.5, "resets_at" => "2026-12-01T15:30:00Z" },
            "seven_day" => json_obj! { "utilization" => 29.0, "resets_at" => "2026-12-07T12:00:00Z" },
            "seven_day_sonnet" => json_obj! { "utilization" => 10.0, "resets_at" => "2026-12-07T12:00:00Z" },
            "seven_day_breakdown" => json_obj! {
                "rows" => vec![
                    json_obj! { "display_name" => "Claude Code", "percent" => 80, "percent_of_limit" => 23 },
                    json_obj! { "display_name" => "Chats", "percent" => 0, "percent_of_limit" => 0 },
                    json_obj! { "display_name" => "Cowork", "percent" => 20, "percent_of_limit" => 6 },
                ],
            },
        };
        let meta = json_obj! { "plan" => "Pro", "status" => "live" };
        let live = ClaudeProvider::normalize(&data, None, &meta, now_live).unwrap();
        let bks = live.get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(bks.len(), 3);
        assert_eq!(bks[0].get_f64("remainingPct"), Some(87.5));
        assert_eq!(bks[1].get_f64("remainingPct"), Some(71.0));
        assert_eq!(bks[1].get_str("detail"), Some("Claude Code 80% · Cowork 20%"));
        assert_eq!(bks[2].get_str("label"), Some("Sonnet Weekly"));

        let now_cached = parse_date_ms("2026-12-01T12:00:00Z").unwrap();
        let cached_data = json_obj! {
            "five_hour" => json_obj! { "utilization" => 40.0, "resets_at" => "2026-12-01T10:00:00Z" },
            "seven_day" => json_obj! { "utilization" => 29.0, "resets_at" => "2026-12-07T12:00:00Z" },
        };
        let cached_meta = json_obj! { "plan" => "Pro", "status" => "cached" };
        let cached = ClaudeProvider::normalize(&cached_data, None, &cached_meta, now_cached).unwrap();
        let c_bks = cached.get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(c_bks[0].get_f64("remainingPct"), Some(60.0));
    }

    #[test]
    fn parses_model_scoped_extra_usage_and_fable_reset_credits() {
        let now = parse_date_ms("2026-12-01T11:00:00Z").unwrap();
        let data = json_obj! {
            "five_hour" => json_obj! { "utilization" => 50.0, "resets_at" => "2026-12-01T15:00:00Z" },
            "seven_day_opus" => json_obj! { "utilization" => 25.0, "resets_at" => "2026-12-07T12:00:00Z" },
            "seven_day_cowork" => json_obj! { "utilization" => 15.0, "resets_at" => "2026-12-07T12:00:00Z" },
            "model_scoped" => vec![
                json_obj! { "display_name" => "Claude Sonnet 4", "utilization" => 30.0, "resets_at" => "2026-12-07T12:00:00Z" },
            ],
            "extra_usage" => json_obj! {
                "is_enabled" => true,
                "utilization" => 65.0,
                "used_credits" => 13,
                "monthly_limit" => 20,
                "currency" => "USD",
                "spend_limit_reached" => false,
            },
            "cedar_ember" => json_obj! {
                "eligible" => true,
                "grants" => vec![
                    json_obj! {
                        "id" => "g-expired",
                        "resets_left" => 1,
                        "usable_now" => true,
                        "ends_at" => "2026-11-30T00:00:00Z",
                    },
                    json_obj! {
                        "id" => "g-fable",
                        "resets_left" => 2,
                        "usable_now" => true,
                        "gives_back_weekly" => true,
                        "ends_at" => "2026-12-10T00:00:00Z",
                    },
                ],
            },
        };
        let card = ClaudeProvider::normalize(&data, None, &Json::object(), now).unwrap();
        let bks = card.get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(bks.len(), 5);
        assert_eq!(bks[3].get_str("id"), Some("claude-scoped-claude-sonnet-4"));
        assert_eq!(bks[4].get_str("id"), Some("claude-extra"));
        assert_eq!(bks[4].get_str("detail"), Some("13 / 20 USD"));
        assert_eq!(bks[4].get_f64("remainingPct"), Some(35.0));

        let rc = card.get("resetCredits").unwrap();
        assert_eq!(rc.get_f64("available"), Some(2.0));
        assert_eq!(rc.get_f64("applicable"), Some(2.0));
        assert_eq!(rc.get_str("creditId"), Some("g-fable"));
        assert_eq!(rc.get_str("title"), Some("Fable reset"));
        assert_eq!(rc.get_str("expiresAt"), Some("2026-12-10T00:00:00.000Z"));
    }

    #[test]
    fn parses_subscriptions_including_past_due_active_anniversary_and_free_canceled() {
        let now = parse_date_ms("2026-12-09T22:00:00Z").unwrap();

        // 1. past_due with hosted invoice URL
        let past_due_profile = json_obj! {
            "organization" => json_obj! {
                "organization_type" => "claude_pro",
                "billing_type" => "stripe_subscription",
                "subscription_status" => "past_due",
                "subscription_created_at" => "2026-11-09T19:36:03Z",
                "payment_auth_hosted_invoice_url" => "https://claude.ai/settings/billing/inv-123?action=pay_overdue_invoice",
            }
        };
        let sub_pd = parse_subscription(Some(&past_due_profile), now);
        assert_eq!(sub_pd.get_str("status"), Some("past_due"));
        assert_eq!(
            sub_pd.get_str("actionUrl"),
            Some("https://claude.ai/settings/billing/inv-123?action=pay_overdue_invoice")
        );

        // 2. active stripe_subscription estimates monthly anniversary
        let active_profile = json_obj! {
            "organization" => json_obj! {
                "billing_type" => "stripe_subscription",
                "subscription_status" => "active",
                "subscription_created_at" => "2026-11-15T12:00:00Z",
            }
        };
        let sub_act = parse_subscription(Some(&active_profile), now);
        assert_eq!(sub_act.get_str("status"), Some("active"));
        assert_eq!(sub_act.get_bool("estimated"), Some(true));
        assert_eq!(sub_act.get_str("endsAt"), Some("2026-12-15T12:00:00.000Z"));

        // 3. free/unbilled account with historical canceled status returns null
        let free_canceled = json_obj! {
            "account" => json_obj! {
                "email" => "user@example.com",
                "has_claude_pro" => false,
                "has_claude_max" => false,
            },
            "organization" => json_obj! {
                "organization_type" => "claude_free",
                "billing_type" => "none",
                "subscription_status" => "canceled",
                "subscription_created_at" => "2026-11-09T19:36:03Z",
            }
        };
        assert!(parse_subscription(Some(&free_canceled), now).is_null());
        assert!(is_free_plan_profile(Some(&free_canceled)));
    }

    #[test]
    fn custom_linear_backoff_caps_at_4m_and_retry_after_at_10m() {
        let tmp = std::env::temp_dir().join(format!(
            "luw-claude-bo-{}-{}.json",
            std::process::id(),
            now_ms()
        ));
        let now = 1_000_000;
        let s1 = record_claude_backoff(&tmp, 0.0, now);
        assert_eq!(s1.attempts, 1);
        assert_eq!(s1.delay_ms, 60_000);
        let s2 = record_claude_backoff(&tmp, 0.0, now);
        assert_eq!(s2.attempts, 2);
        assert_eq!(s2.delay_ms, 120_000);
        let s3 = record_claude_backoff(&tmp, 0.0, now);
        assert_eq!(s3.attempts, 3);
        assert_eq!(s3.delay_ms, 180_000);
        let s4 = record_claude_backoff(&tmp, 0.0, now);
        assert_eq!(s4.attempts, 4);
        assert_eq!(s4.delay_ms, 240_000);
        let s5 = record_claude_backoff(&tmp, 0.0, now);
        assert_eq!(s5.attempts, 4);
        assert_eq!(s5.delay_ms, 240_000);
        let s6 = record_claude_backoff(&tmp, 9999.0, now);
        assert_eq!(s6.delay_ms, 600_000);
        clear_backoff(&tmp);
    }
}
