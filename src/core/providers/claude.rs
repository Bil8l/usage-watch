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

use crate::core::account_auth::{self, parse_claude_credentials_json};
use crate::core::account_registry::AccountRegistry;
use crate::core::providers::DiscoveredLocalAccount;
use crate::core::session_vault::{
    CredentialSourceKind, SessionMeta, SessionRecord, SessionSecret, SessionVault,
};
use crate::core::subscription::compute_monthly_anniversary_window;
use crate::json::Json;
use crate::json_obj;
use crate::time::{
    format_duration_ms, now_ms, to_iso_string_json, to_timestamp_ms_json, to_timestamp_ms_str,
};
use crate::utils::{
    clamp_pct, clear_backoff, format_account_handle, home_dir, is_jwt_expired,
    make_account_card_id, parse_retry_after, read_backoff, read_json_safe, sanitize_https_url,
    short_hash, slugify, write_json_safe, BackoffState,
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
static CREDS_FILE_CACHE: OnceLock<Mutex<HashMap<PathBuf, (u128, u64, Option<SessionRecord>)>>> =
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

fn normalize_path_key(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let trimmed = s.trim_end_matches('/');
    if cfg!(target_os = "linux") {
        trimmed.to_string()
    } else {
        trimmed.to_ascii_lowercase()
    }
}

#[derive(Clone, Debug)]
struct AuthCredential {
    token: String,
    plan: String,
    expires_at: Option<i64>,
    #[allow(dead_code)]
    expired: bool,
}

#[derive(Clone, Debug)]
pub struct ClaudeCredential {
    pub token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Option<i64>,
    pub refresh_expires_at: Option<i64>,
    pub client_id: Option<String>,
    pub token_uri: Option<String>,
    pub scopes: Vec<String>,
    pub subscription_type: Option<String>,
    pub account_id: Option<String>,
    pub organization_id: Option<String>,
    pub account_key: String,
    pub email: Option<String>,
    pub name: Option<String>,
    pub alias: String,
    pub plan: String,
    pub source_label: String,
    pub source_kind: CredentialSourceKind,
    pub source_path: Option<PathBuf>,
    pub is_active_account: bool,
    pub is_cli_active: bool,
    pub expired: bool,
    pub last_snapshot: Option<Json>,
    pub has_persistent_session: bool,
    pub session_auth_error: Option<String>,
}

impl ClaudeCredential {
    fn has_refresh(&self) -> bool {
        self.refresh_token
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
    }

    fn to_session_record(&self, now: i64) -> SessionRecord {
        let has_refresh_token = self.has_refresh();
        SessionRecord {
            meta: SessionMeta {
                provider_type: "claude".to_string(),
                account_key: self.account_key.clone(),
                email: self.email.clone(),
                name: self.name.clone(),
                source_kind: self.source_kind,
                source_path: self.source_path.clone(),
                source_label: self.source_label.clone(),
                has_refresh_token,
                expires_at: self.expires_at,
                updated_at: now,
                last_refresh_at: None,
                auth_error: None,
                last_ping: None,
            },
            secret: SessionSecret {
                access_token: self.token.clone(),
                refresh_token: self.refresh_token.clone(),
                id_token: None,
                expires_at: self.expires_at,
                refresh_expires_at: self.refresh_expires_at,
                client_id: self
                    .client_id
                    .clone()
                    .or_else(|| Some(account_auth::CLAUDE_OAUTH_CLIENT_ID.to_string())),
                client_secret: None,
                token_uri: self
                    .token_uri
                    .clone()
                    .or_else(|| Some(account_auth::CLAUDE_TOKEN_URI.to_string())),
                account_id: self.account_id.clone(),
                organization_id: self.organization_id.clone(),
                project_id: None,
                scopes: self.scopes.clone(),
                subscription_type: self.subscription_type.clone(),
                raw_extra: None,
            },
        }
    }

    fn from_session_record(
        rec: &SessionRecord,
        is_active_account: bool,
        is_cli_active: bool,
        now: i64,
    ) -> Self {
        let expires_at = rec.secret.expires_at.or(rec.meta.expires_at);
        let expired = expires_at.map(|e| e > 0 && now >= e).unwrap_or(false)
            || is_jwt_expired(&rec.secret.access_token, now);
        let has_persistent = rec.meta.has_refresh_token || !expired;
        let plan = format_plan_name(rec.secret.subscription_type.as_deref());
        Self {
            token: rec.secret.access_token.clone(),
            refresh_token: rec.secret.refresh_token.clone(),
            expires_at,
            refresh_expires_at: rec.secret.refresh_expires_at,
            client_id: rec.secret.client_id.clone(),
            token_uri: rec.secret.token_uri.clone(),
            scopes: rec.secret.scopes.clone(),
            subscription_type: rec.secret.subscription_type.clone(),
            account_id: rec.secret.account_id.clone(),
            organization_id: rec.secret.organization_id.clone(),
            account_key: rec.meta.account_key.clone(),
            email: rec.meta.email.clone(),
            name: rec.meta.name.clone(),
            alias: String::new(),
            plan,
            source_label: if rec.meta.source_label.is_empty() {
                "Usage Watch".to_string()
            } else {
                rec.meta.source_label.clone()
            },
            source_kind: rec.meta.source_kind,
            source_path: rec.meta.source_path.clone(),
            is_active_account,
            is_cli_active,
            expired,
            last_snapshot: None,
            has_persistent_session: has_persistent,
            session_auth_error: rec.meta.auth_error.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ClaudeAccountCachePaths {
    pub usage: PathBuf,
    pub profile: PathBuf,
    pub backoff: PathBuf,
}

struct RegistryUpsert {
    account_key: String,
    patch: Json,
    now: i64,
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

    pub fn get_account_cache_paths(&self, account_key: &str) -> ClaudeAccountCachePaths {
        let key = if account_key.is_empty() {
            "default"
        } else {
            account_key
        };
        let slug = short_hash(key, 10);
        ClaudeAccountCachePaths {
            usage: self.cache_dir.join(format!("claude_usage_{}.json", slug)),
            profile: self.cache_dir.join(format!("claude_profile_{}.json", slug)),
            backoff: self.cache_dir.join(format!("claude_backoff_{}.json", slug)),
        }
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

    fn find_companion_claude_json(credentials_path: &Path) -> Option<Json> {
        let claude_dir = credentials_path.parent()?;
        let same_dir = claude_dir.join(".claude.json");
        if let Some(j) = read_json_safe(&same_dir) {
            return Some(j);
        }
        if claude_dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == ".claude")
        {
            if let Some(parent) = claude_dir.parent() {
                return read_json_safe(&parent.join(".claude.json"));
            }
        }
        None
    }

    fn read_credentials_record_from_file(
        &self,
        file: &Path,
        source_kind: CredentialSourceKind,
        source_label: &str,
        allow_cli_refresh: bool,
        now: i64,
    ) -> Option<SessionRecord> {
        let file_sig = file_mtime_size(file);
        if let Some((mtime, len)) = file_sig {
            let cache = CREDS_FILE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            if let Ok(guard) = cache.lock() {
                if let Some((cm, cl, cached_rec)) = guard.get(file) {
                    if *cm == mtime && *cl == len {
                        if let Some(ref rec) = cached_rec {
                            let is_exp = rec
                                .secret
                                .expires_at
                                .map(|e| e > 0 && now >= e - 60_000)
                                .unwrap_or(false);
                            if !is_exp || !allow_cli_refresh {
                                let mut cloned = rec.clone();
                                cloned.meta.source_kind = source_kind;
                                cloned.meta.source_label = source_label.to_string();
                                return Some(cloned);
                            }
                        } else {
                            return None;
                        }
                    }
                }
            }
        }

        let mut parsed_opt = read_json_safe(file);
        let mut effective_kind = source_kind;
        let mut effective_path = Some(file.to_path_buf());

        if parsed_opt.is_none()
            && allow_cli_refresh
            && cfg!(target_os = "macos")
            && self.home_dir.is_none()
        {
            if let Some(raw) = read_macos_keychain_password("Claude Code-credentials", None) {
                if let Ok(j) = Json::parse(&raw) {
                    parsed_opt = Some(j);
                    effective_kind = CredentialSourceKind::OsKeyring;
                    effective_path = None;
                }
            }
        }

        let Some(mut parsed) = parsed_opt else {
            if let Some((mtime, len)) = file_sig {
                let cache = CREDS_FILE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
                if let Ok(mut guard) = cache.lock() {
                    guard.insert(file.to_path_buf(), (mtime, len, None));
                }
            }
            return None;
        };

        if allow_cli_refresh && self.home_dir.is_none() {
            if let Some(exp) = parsed
                .get("claudeAiOauth")
                .and_then(|o| o.get_i64("expiresAt"))
            {
                if exp > 0 && now >= exp - 60_000 {
                    self.try_cli_token_refresh();
                    if let Some(refreshed) = read_json_safe(file).or_else(|| {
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
        }

        let companion = Self::find_companion_claude_json(file);
        let rec = parse_claude_credentials_json(
            &parsed,
            companion.as_ref(),
            effective_path,
            effective_kind,
            source_label,
            now,
        )?;

        if let Some((mtime, len)) = file_mtime_size(file) {
            let cache = CREDS_FILE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            if let Ok(mut guard) = cache.lock() {
                if guard.len() > 32 {
                    guard.clear();
                }
                guard.insert(file.to_path_buf(), (mtime, len, Some(rec.clone())));
            }
        }
        Some(rec)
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
            let (_, best_exp, best_tok) = candidates.remove(0);
            Some(AuthCredential {
                token: best_tok,
                plan: "Desktop".to_string(),
                expires_at: best_exp,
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

    fn scan_local_credentials(&self, now: i64) -> Vec<ClaudeCredential> {
        let mut found: Vec<ClaudeCredential> = Vec::new();

        let add_cred = |found: &mut Vec<ClaudeCredential>, cred: ClaudeCredential| {
            if cred.token.trim().is_empty() {
                return;
            }
            let matched = found.iter_mut().find(|existing| {
                existing
                    .account_key
                    .eq_ignore_ascii_case(&cred.account_key)
                    || (existing.account_id.is_some() && existing.account_id == cred.account_id)
            });
            if let Some(existing) = matched {
                let should_replace = (cred.is_cli_active && !existing.is_cli_active)
                    || (cred.has_refresh() && !existing.has_refresh())
                    || (cred.is_active_account && !existing.is_active_account);
                if should_replace {
                    let mut next = cred;
                    if next.email.is_none() {
                        next.email = existing.email.clone();
                    }
                    if next.name.is_none() {
                        next.name = existing.name.clone();
                    }
                    if next.account_id.is_none() {
                        next.account_id = existing.account_id.clone();
                    }
                    if !next.has_refresh() && existing.has_refresh() {
                        next.refresh_token = existing.refresh_token.clone();
                        next.refresh_expires_at = existing.refresh_expires_at;
                        next.has_persistent_session = true;
                    }
                    *existing = next;
                } else {
                    let cred_has_refresh = cred.has_refresh();
                    if existing.email.is_none() {
                        existing.email = cred.email;
                    }
                    if existing.name.is_none() {
                        existing.name = cred.name;
                    }
                    if existing.account_id.is_none() {
                        existing.account_id = cred.account_id;
                    }
                    if !existing.has_refresh() && cred_has_refresh {
                        existing.refresh_token = cred.refresh_token;
                        existing.refresh_expires_at = cred.refresh_expires_at;
                        existing.has_persistent_session = true;
                    }
                }
            } else {
                found.push(cred);
            }
        };

        if let Some(ref tok) = self.explicit_token {
            add_cred(
                &mut found,
                ClaudeCredential {
                    token: tok.clone(),
                    refresh_token: None,
                    expires_at: account_auth::jwt_exp_ms(tok),
                    refresh_expires_at: None,
                    client_id: Some(account_auth::CLAUDE_OAUTH_CLIENT_ID.to_string()),
                    token_uri: Some(account_auth::CLAUDE_TOKEN_URI.to_string()),
                    scopes: Vec::new(),
                    subscription_type: None,
                    account_id: None,
                    organization_id: None,
                    account_key: format!("tok-{}", short_hash(tok, 12)),
                    email: None,
                    name: None,
                    alias: String::new(),
                    plan: "Pro".to_string(),
                    source_label: "Config".to_string(),
                    source_kind: CredentialSourceKind::ExternalProfile,
                    source_path: None,
                    is_active_account: true,
                    is_cli_active: false,
                    expired: is_jwt_expired(tok, now),
                    last_snapshot: None,
                    has_persistent_session: false,
                    session_auth_error: None,
                },
            );
            return found;
        }

        let home = self.effective_home();
        let mut seen_files: HashSet<String> = HashSet::new();

        // 1. Active CLI credentials file (~/.claude/.credentials.json or macOS Keychain)
        let active_creds_file = home.join(".claude").join(".credentials.json");
        seen_files.insert(normalize_path_key(&active_creds_file));
        if let Some(rec) = self.read_credentials_record_from_file(
            &active_creds_file,
            CredentialSourceKind::ActiveCliFile,
            "Claude CLI",
            true,
            now,
        ) {
            let mut cred = ClaudeCredential::from_session_record(&rec, true, true, now);
            cred.has_persistent_session = rec.meta.has_refresh_token;
            add_cred(&mut found, cred);
        }

        // 2. ~/.claude-accounts/*/.credentials.json (and */.claude/.credentials.json)
        let mut ext_candidates: Vec<(PathBuf, String)> = Vec::new();
        let claude_accts_dir = home.join(".claude-accounts");
        if let Ok(entries) = fs::read_dir(&claude_accts_dir) {
            let mut dirs: Vec<_> = entries.flatten().collect();
            dirs.sort_by_key(|e| e.path());
            for entry in dirs {
                let sub_dir = entry.path();
                if !sub_dir.is_dir() {
                    continue;
                }
                let sub_name = entry.file_name().to_string_lossy().into_owned();
                ext_candidates.push((sub_dir.join(".credentials.json"), sub_name.clone()));
                ext_candidates.push((sub_dir.join(".claude").join(".credentials.json"), sub_name));
            }
        }

        // 3. ~/.t3/userdata/providers/claude/*/.credentials.json (and */.claude/.credentials.json)
        let t3_claude_dir = home
            .join(".t3")
            .join("userdata")
            .join("providers")
            .join("claude");
        if let Ok(entries) = fs::read_dir(&t3_claude_dir) {
            let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            dirs.sort();
            for sub_dir in dirs {
                if !sub_dir.is_dir() {
                    continue;
                }
                ext_candidates.push((sub_dir.join(".credentials.json"), "T3 Code".to_string()));
                ext_candidates.push((
                    sub_dir.join(".claude").join(".credentials.json"),
                    "T3 Code".to_string(),
                ));
            }
        }

        for (file, label) in ext_candidates {
            let norm = normalize_path_key(&file);
            if !seen_files.insert(norm) {
                continue;
            }
            if let Some(rec) = self.read_credentials_record_from_file(
                &file,
                CredentialSourceKind::ExternalProfile,
                &label,
                false,
                now,
            ) {
                let mut cred = ClaudeCredential::from_session_record(&rec, true, false, now);
                cred.has_persistent_session = rec.meta.has_refresh_token;
                add_cred(&mut found, cred);
            }
        }

        // 4. Claude Desktop config.json fallback (only if no active CLI credentials file was found,
        // avoiding duplicate unkeyed cards when CLI & Desktop share the same account).
        if found.is_empty() {
            if let Some(desktop) = self.read_desktop_token() {
                add_cred(
                    &mut found,
                    ClaudeCredential {
                        account_key: format!("tok-{}", short_hash(&desktop.token, 12)),
                        token: desktop.token,
                        refresh_token: None,
                        expires_at: desktop.expires_at,
                        refresh_expires_at: None,
                        client_id: Some(account_auth::CLAUDE_OAUTH_CLIENT_ID.to_string()),
                        token_uri: Some(account_auth::CLAUDE_TOKEN_URI.to_string()),
                        scopes: Vec::new(),
                        subscription_type: None,
                        account_id: None,
                        organization_id: None,
                        email: None,
                        name: None,
                        alias: String::new(),
                        plan: desktop.plan,
                        source_label: "Claude Desktop".to_string(),
                        source_kind: CredentialSourceKind::ExternalProfile,
                        source_path: None,
                        is_active_account: true,
                        is_cli_active: false,
                        expired: desktop.expired,
                        last_snapshot: None,
                        has_persistent_session: false,
                        session_auth_error: None,
                    },
                );
            }
        }

        found
    }

    /// Harvest all discovered local Claude sessions into `SessionVault` without clobbering
    /// fresher or dedicated `VaultOAuth` refresh tokens.
    pub fn harvest_local_sessions(&self, vault: &SessionVault) {
        let now = now_ms();
        for cred in self.scan_local_credentials(now) {
            let rec = cred.to_session_record(now);
            let _ = vault.harvest_if_newer(rec);
        }
    }

    /// Discover currently authenticated local Claude sessions for manual rescanning.
    /// Requires a live, non-expired (or refreshable) local credential and never mistakes
    /// cached usage or cached profiles alone for an authenticated session.
    pub fn discover_local_accounts(&self, now: i64) -> Vec<DiscoveredLocalAccount> {
        self.scan_local_credentials(now)
            .into_iter()
            .filter(|cred| cred.has_refresh() || (!cred.expired && !is_jwt_expired(&cred.token, now)))
            .map(|cred| {
                let mut email = cred.email.clone();
                let mut name = cred.name.clone();

                let paths = self.get_account_cache_paths(&cred.account_key);
                if let Some(prof) = read_json_safe(&paths.profile) {
                    if let Some(acct) = prof.get("data").and_then(|v| v.get("account")) {
                        if email.is_none() {
                            if let Some(e) = non_empty_str(acct.get_str("email")) {
                                email = Some(e.to_string());
                            }
                        }
                        if name.is_none() {
                            if let Some(n) = non_empty_str(acct.get_str("display_name")) {
                                name = Some(n.to_string());
                            }
                        }
                    }
                }

                // Keep account_key derivation identical to scan_local_credentials / harvest_local_sessions.
                let account_key = cred.account_key;
                let label = format_account_handle(email.as_deref(), name.as_deref(), "Claude");
                DiscoveredLocalAccount {
                    provider_type: "claude".to_string(),
                    account_key,
                    email,
                    label,
                    source_label: cred.source_label,
                }
            })
            .collect()
    }

    pub fn discover_credentials_with_vault(
        &self,
        registry: &mut AccountRegistry,
        vault: Option<&SessionVault>,
    ) -> Vec<ClaudeCredential> {
        let now = now_ms();
        let mut found = self.scan_local_credentials(now);

        if let Some(v) = vault {
            let mut merged_vault_indices: HashSet<usize> = HashSet::new();
            for rec in v.list_by_provider("claude") {
                let rec_expired = rec
                    .secret
                    .expires_at
                    .or(rec.meta.expires_at)
                    .map(|e| e > 0 && now >= e)
                    .unwrap_or(false)
                    || is_jwt_expired(&rec.secret.access_token, now);
                let has_persistent =
                    (rec.meta.has_refresh_token || !rec_expired) && rec.meta.auth_error.is_none();

                let matched_idx = found.iter().position(|existing| {
                    existing
                        .account_key
                        .eq_ignore_ascii_case(&rec.meta.account_key)
                        || (existing.account_id.is_some()
                            && existing.account_id == rec.secret.account_id)
                });

                if let Some(idx) = matched_idx {
                    let already_merged = merged_vault_indices.contains(&idx);
                    let existing = &mut found[idx];

                    let rec_is_healthy_vault_oauth = rec.meta.source_kind
                        == CredentialSourceKind::VaultOAuth
                        && rec.secret.has_refresh_token()
                        && rec.meta.auth_error.is_none();
                    let existing_is_healthy_vault_oauth = existing.source_kind
                        == CredentialSourceKind::VaultOAuth
                        && existing.has_refresh()
                        && existing.session_auth_error.is_none();

                    // When an index was already merged from a newer vault record, never let an
                    // older/lower-priority duplicate `account_id` overwrite `account_key`,
                    // `has_persistent_session`, or `session_auth_error`.
                    let strictly_higher_priority = already_merged
                        && ((rec_is_healthy_vault_oauth && !existing_is_healthy_vault_oauth)
                            || (rec.secret.has_refresh_token() && !existing.has_refresh())
                            || (existing.session_auth_error.is_some()
                                && rec.meta.auth_error.is_none()
                                && (rec.secret.has_refresh_token() || !rec_expired)));

                    if !already_merged || strictly_higher_priority {
                        merged_vault_indices.insert(idx);
                        // Canonicalize account_key to the winning vault record's key so refresh/ping lookup matches.
                        existing.account_key = rec.meta.account_key.clone();
                        let adopt_vault_tokens = strictly_higher_priority
                            || (rec.secret.has_refresh_token() && !existing.has_refresh())
                            || (rec.meta.source_kind == CredentialSourceKind::VaultOAuth
                                && rec.meta.auth_error.is_none())
                            || (existing.expired && !rec_expired);
                        if adopt_vault_tokens {
                            existing.token = rec.secret.access_token.clone();
                            if rec.secret.refresh_token.is_some() {
                                existing.refresh_token = rec.secret.refresh_token.clone();
                            }
                            if rec.secret.expires_at.is_some() {
                                existing.expires_at = rec.secret.expires_at;
                            }
                            if rec.secret.refresh_expires_at.is_some() {
                                existing.refresh_expires_at = rec.secret.refresh_expires_at;
                            }
                            existing.source_kind = rec.meta.source_kind;
                            existing.expired = rec_expired;
                        }
                        existing.has_persistent_session = has_persistent;
                        existing.session_auth_error = rec.meta.auth_error.clone();
                    }

                    if existing.email.is_none() {
                        existing.email = rec.meta.email.clone();
                    }
                    if existing.name.is_none() {
                        existing.name = rec.meta.name.clone();
                    }
                    if existing.account_id.is_none() {
                        existing.account_id = rec.secret.account_id.clone();
                    }
                    if existing.subscription_type.is_none() {
                        existing.subscription_type = rec.secret.subscription_type.clone();
                    }
                } else {
                    let mut cred =
                        ClaudeCredential::from_session_record(&rec, false, false, now);
                    cred.has_persistent_session = has_persistent;
                    if let Some(entry) = registry.get("claude", &cred.account_key) {
                        if let Some(alias) = non_empty_str(entry.get_str("alias")) {
                            cred.alias = alias.to_string();
                        }
                        cred.last_snapshot =
                            entry.get("lastSnapshot").filter(|v| v.is_object()).cloned();
                    }
                    let new_idx = found.len();
                    found.push(cred);
                    merged_vault_indices.insert(new_idx);
                }
            }
        }

        // Enrich alias & lastSnapshot from AccountRegistry for all discovered accounts
        for cred in &mut found {
            if let Some(entry) = registry.get("claude", &cred.account_key) {
                if cred.alias.is_empty() {
                    if let Some(alias) = non_empty_str(entry.get_str("alias")) {
                        cred.alias = alias.to_string();
                    }
                }
                if cred.last_snapshot.is_none() {
                    cred.last_snapshot =
                        entry.get("lastSnapshot").filter(|v| v.is_object()).cloned();
                }
            }
        }

        found
            .into_iter()
            .filter(|cred| {
                !registry
                    .get("claude", &cred.account_key)
                    .and_then(|e| e.get_bool("dismissed"))
                    .unwrap_or(false)
            })
            .collect()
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

    fn fetch_profile_for_account(
        &self,
        token: &str,
        profile_cache_path: &Path,
        force: bool,
        now: i64,
    ) -> Option<Json> {
        let cached = read_json_safe(profile_cache_path);
        if !force {
            if let Some(ref c) = cached {
                if let (Some(data), Some(fetched_at)) = (c.get("data"), c.get_i64("fetchedAt")) {
                    if fetched_at > 0 && (now - fetched_at) < PROFILE_CACHE_MS {
                        return Some(data.clone());
                    }
                }
            }
        }

        let res = self.call_profile_api(token);
        if res.ok {
            if let Some(json) = res.json() {
                let cache_obj = json_obj! {
                    "fetchedAt" => now,
                    "data" => json.clone(),
                };
                write_json_safe(profile_cache_path, &cache_obj);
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
        let account_email = acct
            .and_then(|a| non_empty_str(a.get_str("email")))
            .or_else(|| non_empty_str(meta.get_str("email")));
        let account_name = acct
            .and_then(|a| {
                non_empty_str(a.get_str("display_name"))
                    .or_else(|| non_empty_str(a.get_str("full_name")))
            })
            .or_else(|| non_empty_str(meta.get_str("name")));
        let account_uuid = acct
            .and_then(|a| non_empty_str(a.get_str("uuid")))
            .or_else(|| non_empty_str(meta.get_str("accountId")));
        let account_key = non_empty_str(meta.get_str("accountKey"))
            .filter(|k| *k != "default")
            .map(String::from)
            .or_else(|| account_email.map(|e| e.to_ascii_lowercase()))
            .or_else(|| account_uuid.map(String::from))
            .unwrap_or_else(|| "default".to_string());
        let has_nickname = non_empty_str(meta.get_str("alias")).is_some();
        let account_label = non_empty_str(meta.get_str("alias"))
            .map(|s| s.to_string())
            .unwrap_or_else(|| format_account_handle(account_email, account_name, "Claude"));

        let card_id = non_empty_str(meta.get_str("cardId")).unwrap_or("claude");
        let account_source = non_empty_str(meta.get_str("sourceLabel")).unwrap_or(
            if source == "cli_control" {
                "Claude CLI"
            } else {
                "OAuth"
            },
        );
        let is_active_account = meta.get_bool("isActiveAccount").unwrap_or(true);
        let has_persistent_session = meta.get_bool("hasPersistentSession").unwrap_or(false);
        let session_auth_error =
            non_empty_str(meta.get_str("sessionAuthError")).map(String::from);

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
            "supportsPing" => true,
            "hasPersistentSession" => has_persistent_session,
            "sessionAuthError" => session_auth_error,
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

    fn from_cache_for_account(
        cred: &ClaudeCredential,
        paths: &ClaudeAccountCachePaths,
        card_id: &str,
        status: Option<&str>,
        status_detail: Option<&str>,
        plan: Option<&str>,
        now: i64,
        profile: Option<&Json>,
        has_persistent_session: bool,
        session_auth_error: Option<&str>,
    ) -> Option<Json> {
        let cached = read_json_safe(&paths.usage)?;
        let data = cached.get("data")?;
        let profile_from_disk = if profile.is_none() {
            read_json_safe(&paths.profile).and_then(|p| p.get("data").cloned())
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
        let meta = json_obj! {
            "cardId" => card_id,
            "accountId" => cred.account_id.clone(),
            "accountKey" => cred.account_key.clone(),
            "email" => cred.email.clone(),
            "name" => cred.name.clone(),
            "sourceLabel" => cred.source_label.clone(),
            "isActiveAccount" => cred.is_active_account,
            "hasPersistentSession" => has_persistent_session,
            "sessionAuthError" => session_auth_error.map(String::from),
            "fetchedAt" => if fetched_at > 0 { fetched_at } else { now },
            "status" => effective_status,
            "statusDetail" => effective_detail,
            "plan" => effective_plan,
            "source" => "cache",
            "alias" => cred.alias.clone(),
        };
        Self::normalize(data, effective_profile, &meta, now)
    }

    fn build_free_plan_card_for_account(
        cred: &ClaudeCredential,
        card_id: &str,
        profile: &Json,
        now: i64,
        has_persistent_session: bool,
        session_auth_error: Option<&str>,
    ) -> (Json, Option<RegistryUpsert>) {
        let acct = profile.get("account");
        let account_email = acct
            .and_then(|a| non_empty_str(a.get_str("email")))
            .or(cred.email.as_deref());
        let account_name = acct
            .and_then(|a| {
                non_empty_str(a.get_str("display_name"))
                    .or_else(|| non_empty_str(a.get_str("full_name")))
            })
            .or(cred.name.as_deref());
        let account_uuid = acct
            .and_then(|a| non_empty_str(a.get_str("uuid")))
            .or(cred.account_id.as_deref());
        let account_key = if !cred.account_key.is_empty() && cred.account_key != "default" {
            cred.account_key.clone()
        } else {
            account_email
                .map(|e| e.to_ascii_lowercase())
                .or_else(|| account_uuid.map(String::from))
                .unwrap_or_else(|| "default".to_string())
        };

        let has_nickname = !cred.alias.trim().is_empty();
        let account_label = if has_nickname {
            cred.alias.trim().to_string()
        } else {
            format_account_handle(account_email, account_name, "Claude")
        };

        let card = json_obj! {
            "id" => card_id,
            "providerType" => "claude",
            "name" => "Claude",
            "plan" => "Free",
            "accountId" => account_uuid.or(account_email),
            "accountKey" => account_key.clone(),
            "accountEmail" => account_email,
            "accountLabel" => account_label,
            "hasNickname" => has_nickname,
            "accountSource" => if cred.source_label.is_empty() { "Account".to_string() } else { cred.source_label.clone() },
            "isActiveAccount" => cred.is_active_account,
            "supportsPing" => true,
            "hasPersistentSession" => has_persistent_session,
            "sessionAuthError" => session_auth_error.map(String::from),
            "status" => "live",
            "statusDetail" => "Free plan · no active usage quota",
            "fetchedAt" => now,
            "source" => "oauth_profile",
            "resetCredits" => Json::Null,
            "subscription" => Json::Null,
            "sections" => Json::array(),
        };

        let upsert = if account_key != "default" {
            Some(RegistryUpsert {
                account_key,
                patch: json_obj! {
                    "accountId" => card.get("accountId").cloned().unwrap_or(Json::Null),
                    "email" => account_email,
                    "sourceLabel" => card.get_str("accountSource").unwrap_or("Account"),
                    "isActiveNow" => cred.is_active_account,
                    "lastSnapshot" => card.clone(),
                },
                now,
            })
        } else {
            None
        };

        (card, upsert)
    }

    fn build_live_upsert(cred: &ClaudeCredential, card: &Json, now: i64) -> Option<RegistryUpsert> {
        let account_key = non_empty_str(card.get_str("accountKey"))?;
        if account_key == "default" {
            return None;
        }
        let patch = json_obj! {
            "accountId" => card.get("accountId").cloned().unwrap_or(Json::Null),
            "email" => card.get("accountEmail").cloned().unwrap_or(Json::Null),
            "sourceLabel" => card.get_str("accountSource").unwrap_or("Claude"),
            "isActiveNow" => cred.is_active_account,
            "lastSnapshot" => card.clone(),
        };
        Some(RegistryUpsert {
            account_key: account_key.to_string(),
            patch,
            now,
        })
    }

    fn fetch_account_inner(
        &self,
        cred: &ClaudeCredential,
        card_id: &str,
        vault: Option<&SessionVault>,
        force: bool,
        bypass_min_cache: bool,
        now: i64,
    ) -> (Option<Json>, Option<RegistryUpsert>) {
        let paths = self.get_account_cache_paths(&cred.account_key);
        let mut active_token = cred.token.clone();
        let mut has_persistent_session = cred.has_persistent_session;
        let mut session_auth_error = cred.session_auth_error.clone();
        let mut refresh_needs_reauth = false;

        // Proactively refresh expiring/expired token via SessionVault.
        if let Some(v) = vault {
            if v.get_meta("claude", &cred.account_key).is_some() {
                match account_auth::ensure_fresh_token(v, "claude", &cred.account_key, false, now) {
                    Ok(rec) => {
                        active_token = rec.secret.access_token;
                        let rec_exp = rec
                            .secret
                            .expires_at
                            .or(rec.meta.expires_at)
                            .map(|e| e > 0 && now >= e)
                            .unwrap_or(false)
                            || is_jwt_expired(&active_token, now);
                        session_auth_error = rec.meta.auth_error;
                        has_persistent_session = (rec.meta.has_refresh_token || !rec_exp)
                            && session_auth_error.is_none();
                    }
                    Err(err) => {
                        if err.needs_reauth() {
                            refresh_needs_reauth = true;
                            session_auth_error = Some(err.message().to_string());
                        }
                        if let Some(meta) = v.get_meta("claude", &cred.account_key) {
                            let rec_exp = meta
                                .expires_at
                                .map(|e| e > 0 && now >= e)
                                .unwrap_or(false)
                                || is_jwt_expired(&active_token, now);
                            if session_auth_error.is_none() {
                                session_auth_error = meta.auth_error;
                            }
                            has_persistent_session = (meta.has_refresh_token || !rec_exp)
                                && session_auth_error.is_none()
                                && !refresh_needs_reauth;
                        } else if refresh_needs_reauth {
                            has_persistent_session = false;
                        }
                    }
                }
            }
        }

        // Short-circuit background polls when token refresh already established re-auth is required
        // so expired accounts never hammer /api/oauth/profile + /api/oauth/usage on every poll.
        if refresh_needs_reauth && !force {
            let err_msg = session_auth_error
                .clone()
                .unwrap_or_else(|| "Session expired · sign in again".to_string());
            let cached_status = if cred.is_active_account {
                "error"
            } else {
                "cached"
            };
            if let Some(cached_card) = Self::from_cache_for_account(
                cred,
                &paths,
                card_id,
                Some(cached_status),
                Some(&err_msg),
                Some(&cred.plan),
                now,
                None,
                has_persistent_session,
                session_auth_error.as_deref(),
            ) {
                return (Some(cached_card), None);
            }
            if let Some(ref snap) = cred.last_snapshot {
                let mut fallback = snap.clone();
                fallback.set("id", Json::from(card_id));
                fallback.set("isActiveAccount", Json::from(cred.is_active_account));
                fallback.set("supportsPing", Json::Bool(true));
                fallback.set("hasPersistentSession", Json::Bool(has_persistent_session));
                fallback.set("sessionAuthError", Json::from(session_auth_error.clone()));
                fallback.set("status", Json::from("cached"));
                fallback.set("statusDetail", Json::from(err_msg));
                return (Some(fallback), None);
            }
            let disk_profile =
                read_json_safe(&paths.profile).and_then(|p| p.get("data").cloned());
            let account_label = if !cred.alias.trim().is_empty() {
                cred.alias.trim().to_string()
            } else {
                format_account_handle(cred.email.as_deref(), cred.name.as_deref(), "Claude")
            };
            let error_card = json_obj! {
                "id" => card_id,
                "providerType" => "claude",
                "name" => "Claude",
                "plan" => cred.plan.clone(),
                "accountId" => cred.account_id.clone().or_else(|| cred.email.clone()),
                "accountKey" => cred.account_key.clone(),
                "accountEmail" => cred.email.clone(),
                "accountLabel" => account_label,
                "hasNickname" => !cred.alias.trim().is_empty(),
                "accountSource" => if cred.source_label.is_empty() { "OAuth".to_string() } else { cred.source_label.clone() },
                "isActiveAccount" => cred.is_active_account,
                "supportsPing" => true,
                "hasPersistentSession" => has_persistent_session,
                "sessionAuthError" => session_auth_error,
                "status" => "error",
                "statusDetail" => err_msg,
                "fetchedAt" => now,
                "source" => "oauth_api",
                "subscription" => parse_subscription(disk_profile.as_ref(), now),
                "sections" => Json::array(),
            };
            return (Some(error_card), None);
        }

        let cached = read_json_safe(&paths.usage);
        let cached_age = cached
            .as_ref()
            .and_then(|c| c.get_i64("fetchedAt"))
            .filter(|&t| t > 0)
            .map(|t| now - t)
            .unwrap_or(i64::MAX);

        let profile_early =
            self.fetch_profile_for_account(&active_token, &paths.profile, force, now);

        // If the account is on the Free plan, clear stale Pro usage cache and return a clean Free card
        if is_free_plan_profile(profile_early.as_ref()) {
            let _ = fs::remove_file(&paths.usage);
            clear_backoff(&paths.backoff);
            if let Some(ref prof) = profile_early {
                let (card, upsert) = Self::build_free_plan_card_for_account(
                    cred,
                    card_id,
                    prof,
                    now,
                    has_persistent_session,
                    session_auth_error.as_deref(),
                );
                return (Some(card), upsert);
            }
        }

        // Smart cooldown: 90s on background polls, 10s min gap on manual force refresh
        let min_cache_ms = if bypass_min_cache {
            0
        } else if force {
            10_000
        } else {
            90_000
        };
        if !bypass_min_cache {
            if let Some(ref c) = cached {
                if let Some(data) = c.get("data") {
                    if cached_age < min_cache_ms {
                        let meta = json_obj! {
                            "cardId" => card_id,
                            "accountId" => cred.account_id.clone(),
                            "accountKey" => cred.account_key.clone(),
                            "email" => cred.email.clone(),
                            "name" => cred.name.clone(),
                            "sourceLabel" => cred.source_label.clone(),
                            "isActiveAccount" => cred.is_active_account,
                            "hasPersistentSession" => has_persistent_session,
                            "sessionAuthError" => session_auth_error.clone(),
                            "fetchedAt" => c.get_i64("fetchedAt").unwrap_or(now),
                            "status" => "live",
                            "plan" => non_empty_str(c.get_str("plan")).unwrap_or(&cred.plan),
                            "source" => non_empty_str(c.get_str("source")).unwrap_or("cli_control"),
                            "alias" => cred.alias.clone(),
                        };
                        let card = Self::normalize(data, profile_early.as_ref(), &meta, now);
                        let upsert = card
                            .as_ref()
                            .and_then(|card_j| Self::build_live_upsert(cred, card_j, now));
                        return (card, upsert);
                    }
                }
            }
        }

        // 1. Primary path (ZERO subprocesses!): direct OAuth HTTP endpoint (respecting 429 backoff).
        let backoff = read_backoff(&paths.backoff);
        let can_use_cli_fallback = self.allow_cli_fallbacks
            && cred.is_cli_active
            && self.explicit_token.is_none()
            && cred.plan != "Desktop";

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

        if !bypass_min_cache && backoff.until > now {
            if let Some(cli_res) = try_cli_fallback(now) {
                clear_backoff(&paths.backoff);
                let cache_obj = json_obj! {
                    "fetchedAt" => now,
                    "plan" => cli_res.plan.clone(),
                    "source" => "cli_control",
                    "data" => cli_res.data.clone(),
                };
                write_json_safe(&paths.usage, &cache_obj);
                let meta = json_obj! {
                    "cardId" => card_id,
                    "accountId" => cred.account_id.clone(),
                    "accountKey" => cred.account_key.clone(),
                    "email" => cred.email.clone(),
                    "name" => cred.name.clone(),
                    "sourceLabel" => cred.source_label.clone(),
                    "isActiveAccount" => cred.is_active_account,
                    "hasPersistentSession" => has_persistent_session,
                    "sessionAuthError" => session_auth_error.clone(),
                    "fetchedAt" => now,
                    "status" => "live",
                    "plan" => cli_res.plan,
                    "source" => "cli_control",
                    "alias" => cred.alias.clone(),
                };
                let card = Self::normalize(&cli_res.data, profile_early.as_ref(), &meta, now);
                let upsert = card
                    .as_ref()
                    .and_then(|card_j| Self::build_live_upsert(cred, card_j, now));
                return (card, upsert);
            }
            let wait_str = format_duration_ms(backoff.until - now);
            let detail = format!("Rate limited · retry in {}", wait_str);
            let card = Self::from_cache_for_account(
                cred,
                &paths,
                card_id,
                Some("rate_limited"),
                Some(&detail),
                None,
                now,
                profile_early.as_ref(),
                has_persistent_session,
                session_auth_error.as_deref(),
            );
            return (card, None);
        }

        let mut res = self.call_usage_api(&active_token);

        // On 401/403, force-refresh via SessionVault (if available and initial refresh did not
        // already determine re-auth is required) and retry once.
        if res.status == 401 || res.status == 403 {
            if let Some(v) = vault {
                if !refresh_needs_reauth && v.get_meta("claude", &cred.account_key).is_some() {
                    match account_auth::ensure_fresh_token(v, "claude", &cred.account_key, true, now)
                    {
                        Ok(refreshed) => {
                            active_token = refreshed.secret.access_token;
                            let rec_exp = refreshed
                                .secret
                                .expires_at
                                .or(refreshed.meta.expires_at)
                                .map(|e| e > 0 && now >= e)
                                .unwrap_or(false)
                                || is_jwt_expired(&active_token, now);
                            session_auth_error = refreshed.meta.auth_error;
                            has_persistent_session = (refreshed.meta.has_refresh_token || !rec_exp)
                                && session_auth_error.is_none();
                            res = self.call_usage_api(&active_token);
                        }
                        Err(err) => {
                            if err.needs_reauth() {
                                session_auth_error = Some(err.message().to_string());
                                has_persistent_session = false;
                            }
                        }
                    }
                }
            } else if cred.is_cli_active && self.explicit_token.is_none() {
                self.try_cli_token_refresh();
            }
        }

        if res.status == 429 {
            // Only fall back to spawning `claude.exe` for the active CLI account when direct HTTP
            // is rate-limited (429), with strict MCP-disabled flags, Job Object containment, and
            // an 8-min cooldown.
            if let Some(cli_res) = try_cli_fallback(now) {
                clear_backoff(&paths.backoff);
                let cache_obj = json_obj! {
                    "fetchedAt" => now,
                    "plan" => cli_res.plan.clone(),
                    "source" => "cli_control",
                    "data" => cli_res.data.clone(),
                };
                write_json_safe(&paths.usage, &cache_obj);
                let meta = json_obj! {
                    "cardId" => card_id,
                    "accountId" => cred.account_id.clone(),
                    "accountKey" => cred.account_key.clone(),
                    "email" => cred.email.clone(),
                    "name" => cred.name.clone(),
                    "sourceLabel" => cred.source_label.clone(),
                    "isActiveAccount" => cred.is_active_account,
                    "hasPersistentSession" => has_persistent_session,
                    "sessionAuthError" => session_auth_error.clone(),
                    "fetchedAt" => now,
                    "status" => "live",
                    "plan" => cli_res.plan,
                    "source" => "cli_control",
                    "alias" => cred.alias.clone(),
                };
                let card = Self::normalize(&cli_res.data, profile_early.as_ref(), &meta, now);
                let upsert = card
                    .as_ref()
                    .and_then(|card_j| Self::build_live_upsert(cred, card_j, now));
                return (card, upsert);
            }

            let retry_sec = parse_retry_after(res.header("retry-after"));
            let state = record_claude_backoff(&paths.backoff, retry_sec, now);
            let wait_str = format_duration_ms(state.until - now);
            let detail = format!("Rate limited · retry in {}", wait_str);
            let card = Self::from_cache_for_account(
                cred,
                &paths,
                card_id,
                Some("rate_limited"),
                Some(&detail),
                Some(&cred.plan),
                now,
                profile_early.as_ref(),
                has_persistent_session,
                session_auth_error.as_deref(),
            );
            return (card, None);
        }

        if res.ok {
            if let Some(json) = res.json() {
                clear_backoff(&paths.backoff);
                if let Some(v) = vault {
                    if session_auth_error.is_some() {
                        let _ = v.set_auth_error("claude", &cred.account_key, None);
                    }
                }
                let cache_obj = json_obj! {
                    "fetchedAt" => now,
                    "plan" => cred.plan.clone(),
                    "source" => "oauth_api",
                    "data" => json.clone(),
                };
                write_json_safe(&paths.usage, &cache_obj);
                let meta = json_obj! {
                    "cardId" => card_id,
                    "accountId" => cred.account_id.clone(),
                    "accountKey" => cred.account_key.clone(),
                    "email" => cred.email.clone(),
                    "name" => cred.name.clone(),
                    "sourceLabel" => cred.source_label.clone(),
                    "isActiveAccount" => cred.is_active_account,
                    "hasPersistentSession" => has_persistent_session,
                    "sessionAuthError" => Json::Null,
                    "fetchedAt" => now,
                    "status" => "live",
                    "plan" => cred.plan.clone(),
                    "source" => "oauth_api",
                    "alias" => cred.alias.clone(),
                };
                let card = Self::normalize(&json, profile_early.as_ref(), &meta, now);
                let upsert = card
                    .as_ref()
                    .and_then(|card_j| Self::build_live_upsert(cred, card_j, now));
                return (card, upsert);
            }
        }

        let err_msg = if res.status == 401 || res.status == 403 {
            session_auth_error
                .clone()
                .unwrap_or_else(|| "Auth expired · run \"claude auth login\"".to_string())
        } else if res.status > 0 {
            format!("Unavailable (HTTP {})", res.status)
        } else {
            "Unavailable (HTTP network)".to_string()
        };

        let cached_status = if cred.is_active_account {
            "error"
        } else {
            "cached"
        };
        if let Some(cached_card) = Self::from_cache_for_account(
            cred,
            &paths,
            card_id,
            Some(cached_status),
            Some(&err_msg),
            Some(&cred.plan),
            now,
            profile_early.as_ref(),
            has_persistent_session,
            session_auth_error.as_deref(),
        ) {
            return (Some(cached_card), None);
        }

        if let Some(ref snap) = cred.last_snapshot {
            let mut fallback = snap.clone();
            fallback.set("id", Json::from(card_id));
            fallback.set("isActiveAccount", Json::from(cred.is_active_account));
            fallback.set("supportsPing", Json::Bool(true));
            fallback.set("hasPersistentSession", Json::Bool(has_persistent_session));
            fallback.set("sessionAuthError", Json::from(session_auth_error.clone()));
            fallback.set("status", Json::from("cached"));
            fallback.set("statusDetail", Json::from(err_msg));
            return (Some(fallback), None);
        }

        let account_label = if !cred.alias.trim().is_empty() {
            cred.alias.trim().to_string()
        } else {
            format_account_handle(cred.email.as_deref(), cred.name.as_deref(), "Claude")
        };
        let error_card = json_obj! {
            "id" => card_id,
            "providerType" => "claude",
            "name" => "Claude",
            "plan" => cred.plan.clone(),
            "accountId" => cred.account_id.clone().or_else(|| cred.email.clone()),
            "accountKey" => cred.account_key.clone(),
            "accountEmail" => cred.email.clone(),
            "accountLabel" => account_label,
            "hasNickname" => !cred.alias.trim().is_empty(),
            "accountSource" => if cred.source_label.is_empty() { "OAuth".to_string() } else { cred.source_label.clone() },
            "isActiveAccount" => cred.is_active_account,
            "supportsPing" => true,
            "hasPersistentSession" => has_persistent_session,
            "sessionAuthError" => session_auth_error,
            "status" => "error",
            "statusDetail" => err_msg,
            "fetchedAt" => now,
            "source" => "oauth_api",
            "subscription" => parse_subscription(profile_early.as_ref(), now),
            "sections" => Json::array(),
        };
        (Some(error_card), None)
    }

    pub fn fetch_all_with_vault(
        &self,
        registry: &mut AccountRegistry,
        vault: Option<&SessionVault>,
        force: bool,
    ) -> Vec<Json> {
        if let Some(v) = vault {
            self.harvest_local_sessions(v);
        }
        let mut creds = self.discover_credentials_with_vault(registry, vault);
        if creds.is_empty() {
            return Vec::new();
        }

        // Active CLI account first, then other active local accounts, then vaulted accounts
        creds.sort_by(|a, b| {
            b.is_cli_active
                .cmp(&a.is_cli_active)
                .then_with(|| b.is_active_account.cmp(&a.is_active_account))
                .then_with(|| b.has_persistent_session.cmp(&a.has_persistent_session))
        });

        let now = now_ms();
        let jobs: Vec<(&ClaudeCredential, String)> = creds
            .iter()
            .enumerate()
            .map(|(idx, cred)| {
                let card_id = make_account_card_id("claude", &cred.account_key, idx == 0);
                (cred, card_id)
            })
            .collect();

        let results: Vec<(Option<Json>, Option<RegistryUpsert>)> = std::thread::scope(|s| {
            let handles: Vec<_> = jobs
                .iter()
                .map(|(cred, card_id)| {
                    s.spawn(move || {
                        self.fetch_account_inner(cred, card_id, vault, force, false, now)
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or((None, None)))
                .collect()
        });

        let mut cards = Vec::new();
        for (card, upsert) in results {
            if let Some(u) = upsert {
                registry.upsert("claude", &u.account_key, u.patch, u.now);
            }
            if let Some(c) = card {
                cards.push(c);
            }
        }
        cards
    }

    pub fn fetch(&self, registry: &mut AccountRegistry, force: bool) -> Option<Json> {
        self.fetch_all_with_vault(registry, None, force)
            .into_iter()
            .next()
    }

    /// Clears the target account's usage cache and forces a fresh live `/api/oauth/usage` fetch.
    pub fn fetch_single_account_live(
        &self,
        vault: &SessionVault,
        registry: &mut AccountRegistry,
        account_key: &str,
    ) -> Option<Json> {
        let key = account_key.trim();
        if key.is_empty() {
            return None;
        }
        self.harvest_local_sessions(vault);
        let paths = self.get_account_cache_paths(key);
        let _ = fs::remove_file(&paths.usage);

        let mut creds = self.discover_credentials_with_vault(registry, Some(vault));
        creds.sort_by(|a, b| {
            b.is_cli_active
                .cmp(&a.is_cli_active)
                .then_with(|| b.is_active_account.cmp(&a.is_active_account))
                .then_with(|| b.has_persistent_session.cmp(&a.has_persistent_session))
        });

        let now = now_ms();
        let (cred, card_id) = if let Some((idx, found)) = creds.iter().enumerate().find(|(_, c)| {
            c.account_key.eq_ignore_ascii_case(key)
                || c.account_id
                    .as_deref()
                    .is_some_and(|aid| aid.eq_ignore_ascii_case(key))
        }) {
            let cid = make_account_card_id("claude", &found.account_key, idx == 0);
            (found.clone(), cid)
        } else if let Some(rec) = vault.get("claude", key) {
            let mut c = ClaudeCredential::from_session_record(&rec, false, false, now);
            if let Some(entry) = registry.get("claude", &c.account_key) {
                if let Some(alias) = non_empty_str(entry.get_str("alias")) {
                    c.alias = alias.to_string();
                }
                c.last_snapshot = entry.get("lastSnapshot").filter(|v| v.is_object()).cloned();
            }
            let cid = make_account_card_id("claude", &c.account_key, creds.is_empty());
            (c, cid)
        } else {
            return None;
        };

        let (card, upsert) =
            self.fetch_account_inner(&cred, &card_id, Some(vault), true, true, now);
        if let Some(u) = upsert {
            registry.upsert("claude", &u.account_key, u.patch, u.now);
        }
        card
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
        assert_eq!(live.get_bool("supportsPing"), Some(true));
        assert_eq!(live.get_bool("hasPersistentSession"), Some(false));
        assert!(live.get("sessionAuthError").unwrap().is_null());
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

    struct MockStorage;
    impl crate::core::account_registry::TokenStorage for MockStorage {
        fn is_available(&self) -> bool {
            true
        }
        fn encrypt(&self, plaintext: &str) -> Option<Vec<u8>> {
            Some(plaintext.as_bytes().iter().map(|b| b ^ 0x3C).collect())
        }
        fn decrypt(&self, ciphertext: &[u8]) -> Option<String> {
            let plain: Vec<u8> = ciphertext.iter().map(|b| b ^ 0x3C).collect();
            String::from_utf8(plain).ok()
        }
    }

    #[test]
    fn claude_multi_account_harvest_vault_merge_and_card_ids() {
        let tmp = std::env::temp_dir().join(format!(
            "luw-claude-multi-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);

        let active_dir = tmp.join(".claude");
        let extra_dir = tmp.join(".claude-accounts").join("work");
        let t3_dir = tmp
            .join(".t3")
            .join("userdata")
            .join("providers")
            .join("claude")
            .join("inst-1");
        fs::create_dir_all(&active_dir).unwrap();
        fs::create_dir_all(&extra_dir).unwrap();
        fs::create_dir_all(&t3_dir).unwrap();

        let future_ms = now_ms() + 3_600_000;
        write_json_safe(
            &tmp.join(".claude.json"),
            &json_obj! {
                "oauthAccount" => json_obj! {
                    "emailAddress" => "alice@example.com",
                    "accountUuid" => "uuid-alice",
                    "displayName" => "Alice",
                },
            },
        );
        write_json_safe(
            &active_dir.join(".credentials.json"),
            &json_obj! {
                "claudeAiOauth" => json_obj! {
                    "accessToken" => "sk-ant-oat-alice",
                    "refreshToken" => "sk-ant-ort-alice",
                    "expiresAt" => future_ms,
                    "subscriptionType" => "max",
                    "accountUuid" => "uuid-alice",
                },
            },
        );
        write_json_safe(
            &extra_dir.join(".claude.json"),
            &json_obj! {
                "oauthAccount" => json_obj! {
                    "emailAddress" => "bob@example.com",
                    "accountUuid" => "uuid-bob",
                },
            },
        );
        write_json_safe(
            &extra_dir.join(".credentials.json"),
            &json_obj! {
                "claudeAiOauth" => json_obj! {
                    "accessToken" => "sk-ant-oat-bob",
                    "refreshToken" => "sk-ant-ort-bob",
                    "expiresAt" => future_ms,
                    "subscriptionType" => "pro",
                    "accountUuid" => "uuid-bob",
                },
            },
        );
        write_json_safe(
            &t3_dir.join(".credentials.json"),
            &json_obj! {
                "claudeAiOauth" => json_obj! {
                    "accessToken" => "sk-ant-oat-t3",
                    "refreshToken" => "sk-ant-ort-t3",
                    "expiresAt" => future_ms,
                    "subscriptionType" => "pro",
                    "accountUuid" => "uuid-t3",
                },
            },
        );

        let cache_dir = tmp.join("cache");
        let vault = SessionVault::new(cache_dir.clone(), Box::new(MockStorage));
        let mut reg = AccountRegistry::new(cache_dir.clone(), None);
        let prov = ClaudeProvider::new(cache_dir.clone(), Some(tmp.clone()), None);

        // Harvest local accounts into SessionVault
        prov.harvest_local_sessions(&vault);
        assert!(vault.get("claude", "alice@example.com").is_some());
        assert!(vault.get("claude", "bob@example.com").is_some());
        assert!(vault.get("claude", "uuid-t3").is_some());

        // Add a 4th dedicated VaultOAuth account not present on disk
        let vault_only = SessionRecord {
            meta: SessionMeta {
                provider_type: "claude".to_string(),
                account_key: "carol@example.com".to_string(),
                email: Some("carol@example.com".to_string()),
                name: Some("Carol".to_string()),
                source_kind: CredentialSourceKind::VaultOAuth,
                source_path: None,
                source_label: "Usage Watch".to_string(),
                has_refresh_token: true,
                expires_at: Some(future_ms),
                updated_at: now_ms(),
                last_refresh_at: None,
                auth_error: None,
                last_ping: None,
            },
            secret: SessionSecret {
                access_token: "sk-ant-oat-carol".to_string(),
                refresh_token: Some("sk-ant-ort-carol".to_string()),
                id_token: None,
                expires_at: Some(future_ms),
                refresh_expires_at: None,
                client_id: Some(account_auth::CLAUDE_OAUTH_CLIENT_ID.to_string()),
                client_secret: None,
                token_uri: Some(account_auth::CLAUDE_TOKEN_URI.to_string()),
                account_id: Some("uuid-carol".to_string()),
                organization_id: None,
                project_id: None,
                scopes: Vec::new(),
                subscription_type: Some("pro".to_string()),
                raw_extra: None,
            },
        };
        assert!(vault.upsert(vault_only));

        // Seed fresh per-account usage caches keyed by short_hash(account_key, 10)
        // so fetch_all_with_vault runs offline and returns multi-account cards.
        let now = now_ms();
        for (acct_key, util) in [
            ("alice@example.com", 10.0),
            ("bob@example.com", 25.0),
            ("uuid-t3", 40.0),
            ("carol@example.com", 55.0),
        ] {
            let paths = prov.get_account_cache_paths(acct_key);
            write_json_safe(
                &paths.usage,
                &json_obj! {
                    "fetchedAt" => now,
                    "plan" => "Pro",
                    "source" => "oauth_api",
                    "data" => json_obj! {
                        "five_hour" => json_obj! {
                            "utilization" => util,
                            "resets_at" => "2027-01-01T05:00:00Z",
                        },
                    },
                },
            );
            // Seed profile cache so fetch_profile_for_account avoids network call
            write_json_safe(
                &paths.profile,
                &json_obj! {
                    "fetchedAt" => now,
                    "data" => json_obj! {
                        "account" => json_obj! {
                            "email" => if acct_key.contains('@') { Json::from(acct_key) } else { Json::Null },
                            "uuid" => acct_key,
                        },
                    },
                },
            );
        }

        // Dismiss uuid-t3 to verify non-dismissed filtering
        reg.upsert("claude", "uuid-t3", json_obj! { "sourceLabel" => "T3 Code" }, now);
        reg.dismiss("claude", "uuid-t3");

        let cards = prov.fetch_all_with_vault(&mut reg, Some(&vault), false);
        assert_eq!(cards.len(), 3);
        // Active CLI account is first and gets primary id "claude"
        assert_eq!(cards[0].get_str("accountKey"), Some("alice@example.com"));
        assert_eq!(cards[0].get_str("id"), Some("claude"));
        assert_eq!(cards[0].get_bool("supportsPing"), Some(true));
        assert_eq!(cards[0].get_bool("hasPersistentSession"), Some(true));
        assert_eq!(cards[0].get_bool("isActiveAccount"), Some(true));

        // Subsequent accounts get make_account_card_id("claude", key, false) -> "claude:<slug>"
        assert_eq!(
            cards[1].get_str("id"),
            Some(
                make_account_card_id("claude", cards[1].get_str("accountKey").unwrap(), false)
                    .as_str()
            )
        );
        assert_eq!(
            cards[2].get_str("id"),
            Some(
                make_account_card_id("claude", cards[2].get_str("accountKey").unwrap(), false)
                    .as_str()
            )
        );
        assert!(cards.iter().any(|c| c.get_str("accountKey") == Some("carol@example.com")));
        assert!(cards.iter().all(|c| c.get_str("accountKey") != Some("uuid-t3")));
        assert!(cards.iter().all(|c| c.get_bool("supportsPing") == Some(true)));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn claude_duplicate_account_id_preserves_newer_vault_key_and_local_discovery_matches_scan() {
        let tmp = std::env::temp_dir().join(format!(
            "luw-claude-dup-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);

        let active_dir = tmp.join(".claude");
        fs::create_dir_all(&active_dir).unwrap();

        let now = now_ms();
        let future_ms = now + 3_600_000;

        // Local `.credentials.json` without `.claude.json` (keyed by accountUuid `uuid-shared`).
        write_json_safe(
            &active_dir.join(".credentials.json"),
            &json_obj! {
                "claudeAiOauth" => json_obj! {
                    "accessToken" => "sk-ant-oat-disk",
                    "refreshToken" => "sk-ant-ort-disk",
                    "expiresAt" => future_ms,
                    "subscriptionType" => "pro",
                    "accountUuid" => "uuid-shared",
                },
            },
        );

        let cache_dir = tmp.join("cache");
        let vault = SessionVault::new(cache_dir.clone(), Box::new(MockStorage));
        let mut reg = AccountRegistry::new(cache_dir.clone(), None);
        let prov = ClaudeProvider::new(cache_dir.clone(), Some(tmp.clone()), None);

        // Newer healthy VaultOAuth record under email key sharing account_id `uuid-shared`
        assert!(vault.upsert(SessionRecord {
            meta: SessionMeta {
                provider_type: "claude".to_string(),
                account_key: "work@example.com".to_string(),
                email: Some("work@example.com".to_string()),
                name: Some("Work".to_string()),
                source_kind: CredentialSourceKind::VaultOAuth,
                source_path: None,
                source_label: "Usage Watch".to_string(),
                has_refresh_token: true,
                expires_at: Some(future_ms),
                updated_at: now + 10_000,
                last_refresh_at: None,
                auth_error: None,
                last_ping: None,
            },
            secret: SessionSecret {
                access_token: "sk-ant-oat-vault-newer".to_string(),
                refresh_token: Some("sk-ant-ort-vault-newer".to_string()),
                id_token: None,
                expires_at: Some(future_ms),
                refresh_expires_at: None,
                client_id: Some(account_auth::CLAUDE_OAUTH_CLIENT_ID.to_string()),
                client_secret: None,
                token_uri: Some(account_auth::CLAUDE_TOKEN_URI.to_string()),
                account_id: Some("uuid-shared".to_string()),
                organization_id: None,
                project_id: None,
                scopes: Vec::new(),
                subscription_type: Some("max".to_string()),
                raw_extra: None,
            },
        }));

        // Older broken harvested record under `uuid-shared` with an auth error and no refresh token
        assert!(vault.upsert(SessionRecord {
            meta: SessionMeta {
                provider_type: "claude".to_string(),
                account_key: "uuid-shared".to_string(),
                email: None,
                name: None,
                source_kind: CredentialSourceKind::ActiveCliFile,
                source_path: Some(active_dir.join(".credentials.json")),
                source_label: "Claude CLI".to_string(),
                has_refresh_token: false,
                expires_at: Some(now - 60_000),
                updated_at: now - 10_000,
                last_refresh_at: None,
                auth_error: Some("Session expired · sign in again".to_string()),
                last_ping: None,
            },
            secret: SessionSecret {
                access_token: "sk-ant-oat-old-expired".to_string(),
                refresh_token: None,
                id_token: None,
                expires_at: Some(now - 60_000),
                refresh_expires_at: None,
                client_id: Some(account_auth::CLAUDE_OAUTH_CLIENT_ID.to_string()),
                client_secret: None,
                token_uri: Some(account_auth::CLAUDE_TOKEN_URI.to_string()),
                account_id: Some("uuid-shared".to_string()),
                organization_id: None,
                project_id: None,
                scopes: Vec::new(),
                subscription_type: Some("pro".to_string()),
                raw_extra: None,
            },
        }));

        let creds = prov.discover_credentials_with_vault(&mut reg, Some(&vault));
        assert_eq!(creds.len(), 1);
        assert_eq!(creds[0].account_key, "work@example.com");
        assert_eq!(creds[0].token, "sk-ant-oat-vault-newer");
        assert!(creds[0].has_persistent_session);
        assert!(creds[0].session_auth_error.is_none());

        // Also verify discover_local_accounts preserves tok-* key identical to scan_local_credentials
        // even when a cached profile has an email address.
        let tok_prov = ClaudeProvider::new(
            cache_dir,
            Some(tmp.clone()),
            Some("sk-ant-oat-explicit-only".to_string()),
        );
        let expected_key = format!("tok-{}", short_hash("sk-ant-oat-explicit-only", 12));
        let paths = tok_prov.get_account_cache_paths(&expected_key);
        write_json_safe(
            &paths.profile,
            &json_obj! {
                "fetchedAt" => now,
                "data" => json_obj! {
                    "account" => json_obj! {
                        "email" => "explicit@example.com",
                        "uuid" => "uuid-explicit",
                    },
                },
            },
        );
        let discovered = tok_prov.discover_local_accounts(now);
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].account_key, expected_key);
        assert_eq!(discovered[0].email.as_deref(), Some("explicit@example.com"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn claude_needs_reauth_short_circuits_without_network_calls() {
        let tmp = std::env::temp_dir().join(format!(
            "luw-claude-reauth-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        let cache_dir = tmp.join("cache");
        fs::create_dir_all(&cache_dir).unwrap();

        let now = now_ms();
        let vault = SessionVault::new(cache_dir.clone(), Box::new(MockStorage));
        let mut reg = AccountRegistry::new(cache_dir.clone(), None);
        let prov = ClaudeProvider::new(cache_dir, Some(tmp.clone()), None);

        // Vaulted Claude account with an already-expired access token and NO refresh token:
        // ensure_fresh_token returns AuthError::NoRefreshToken (needs_reauth() == true) locally.
        let acct_key = "expired@example.com";
        assert!(vault.upsert(SessionRecord {
            meta: SessionMeta {
                provider_type: "claude".to_string(),
                account_key: acct_key.to_string(),
                email: Some(acct_key.to_string()),
                name: Some("Expired User".to_string()),
                source_kind: CredentialSourceKind::VaultOAuth,
                source_path: None,
                source_label: "Usage Watch".to_string(),
                has_refresh_token: false,
                expires_at: Some(now - 120_000),
                updated_at: now - 120_000,
                last_refresh_at: None,
                auth_error: None,
                last_ping: None,
            },
            secret: SessionSecret {
                access_token: "sk-ant-oat-expired-no-rt".to_string(),
                refresh_token: None,
                id_token: None,
                expires_at: Some(now - 120_000),
                refresh_expires_at: None,
                client_id: Some(account_auth::CLAUDE_OAUTH_CLIENT_ID.to_string()),
                client_secret: None,
                token_uri: Some(account_auth::CLAUDE_TOKEN_URI.to_string()),
                account_id: Some("uuid-expired".to_string()),
                organization_id: None,
                project_id: None,
                scopes: Vec::new(),
                subscription_type: Some("pro".to_string()),
                raw_extra: None,
            },
        }));

        // Seed an OLD (>10m) cached usage file so normal polling would try to fetch live HTTP,
        // verifying that needs_reauth short-circuits cleanly BEFORE any HTTP calls.
        let paths = prov.get_account_cache_paths(acct_key);
        write_json_safe(
            &paths.usage,
            &json_obj! {
                "fetchedAt" => now - 600_000,
                "plan" => "Pro",
                "source" => "oauth_api",
                "data" => json_obj! {
                    "five_hour" => json_obj! {
                        "utilization" => 30.0,
                        "resets_at" => "2027-01-01T05:00:00Z",
                    },
                },
            },
        );

        let cards = prov.fetch_all_with_vault(&mut reg, Some(&vault), false);
        assert_eq!(cards.len(), 1);
        let card = &cards[0];
        assert_eq!(card.get_str("accountKey"), Some(acct_key));
        assert_eq!(card.get_str("status"), Some("cached"));
        assert_eq!(
            card.get_str("statusDetail"),
            Some("Session expired · sign in again")
        );
        assert_eq!(
            card.get_str("sessionAuthError"),
            Some("Session expired · sign in again")
        );
        assert_eq!(card.get_bool("hasPersistentSession"), Some(false));
        assert_eq!(card.get_bool("supportsPing"), Some(true));

        let _ = fs::remove_dir_all(&tmp);
    }
}
