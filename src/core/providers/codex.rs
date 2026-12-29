//! ChatGPT / OpenAI Codex Provider (Multi-Account)
//!
//! - Discovers ALL local Codex / ChatGPT / T3 Code accounts and monitors each account
//!   as a separate entity with isolated per-account caches and backoff files.
//! - Remembers previously seen accounts via `AccountRegistry` so switching CLI accounts
//!   immediately updates the active account while keeping other accounts visible & polled.
//! - Fixes stale reset credit tickets: caches are keyed per account, legacy unkeyed
//!   `codex_reset_credits.json` is cleaned up, reset credit cache is explicitly deleted
//!   when `/wham/usage` reports 0 available credits, and expired/stale credits are never
//!   resurrected across account switches.
//! - Auto-detects subscription renewal / cancellation dates from entitlement data.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use crate::core::account_auth::{self, parse_codex_auth_json};
use crate::core::account_registry::AccountRegistry;
use crate::core::providers::DiscoveredLocalAccount;
use crate::core::session_vault::{
    CredentialSourceKind, SessionMeta, SessionRecord, SessionSecret, SessionVault,
};
use crate::json::Json;
use crate::json_obj;
use crate::time::{
    format_duration_ms, format_iso_utc, format_window_label, now_ms, to_iso_string_json,
    to_timestamp_ms_json, to_timestamp_ms_str,
};
use crate::utils::{
    clamp_pct, clear_backoff, decode_jwt_payload, format_account_handle, home_dir, is_jwt_expired,
    make_account_card_id, parse_retry_after, percent_encode_component, read_backoff,
    read_json_safe, record_backoff, short_hash, slugify, write_json_safe,
};
use crate::platform::crypto::random_uuid_v4;
use crate::platform::http::json_request;
use crate::platform::paths::{user_config_root, user_local_data_root};

const SHORT_CACHE_MS: i64 = 45 * 1000;
const AUTH_ERROR_BACKOFF_MS: i64 = 15 * 60 * 1000;
const RESET_CREDITS_CACHE_MS: i64 = 5 * 60 * 1000;
const SUBSCRIPTION_CACHE_MS: i64 = 15 * 60 * 1000;
const CODEX_USAGE_URL: &str = "https://chatgpt.com/codex/settings/usage";
const CODEX_BILLING_URL: &str = "https://chatgpt.com/#settings/Subscription";

static LEGACY_CLEANED: OnceLock<()> = OnceLock::new();
static AUTH_FILE_CACHE: OnceLock<Mutex<HashMap<PathBuf, (u128, u64, Option<CodexCredential>)>>> =
    OnceLock::new();
// Per-(account_key, token_hash) 401/403 cooldown so expired tokens stop hammering 3 HTTPS endpoints every poll,
// while automatically resetting immediately when a new token is saved.
static AUTH_FAILURE_BACKOFF: OnceLock<Mutex<HashMap<String, (String, i64)>>> = OnceLock::new();

fn is_truthy(val: Option<&Json>) -> bool {
    match val {
        None | Some(Json::Null) => false,
        Some(Json::Bool(b)) => *b,
        Some(Json::Num(n)) => *n != 0.0 && n.is_finite(),
        Some(Json::Str(s)) => !s.is_empty(),
        Some(Json::Arr(_)) | Some(Json::Obj(_)) => true,
    }
}

fn non_empty_str(val: Option<&str>) -> Option<&str> {
    val.map(str::trim).filter(|s| !s.is_empty())
}

fn json_to_num(val: Option<&Json>) -> Option<f64> {
    match val? {
        Json::Num(n) if n.is_finite() => Some(*n),
        Json::Str(s) => s.trim().parse::<f64>().ok().filter(|n| n.is_finite()),
        _ => None,
    }
}

fn json_to_display_str(val: &Json) -> String {
    match val {
        Json::Str(s) => s.clone(),
        Json::Num(n) => {
            if n.is_finite() && n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
                (*n as i64).to_string()
            } else {
                format!("{}", n)
            }
        }
        Json::Bool(b) => b.to_string(),
        Json::Null => String::new(),
        other => other.to_string_compact(),
    }
}

fn first_iso(candidates: &[Option<&Json>]) -> Option<String> {
    for c in candidates {
        if let Some(v) = c {
            if let Some(iso) = to_iso_string_json(v) {
                return Some(iso);
            }
        }
    }
    None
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

fn cache_matches_account(cached: &Json, account_id: Option<&str>) -> bool {
    let Some(req_acct) = account_id.filter(|s| !s.is_empty()) else {
        return true;
    };
    match non_empty_str(cached.get_str("accountId")) {
        None => true,
        Some(cached_acct) => cached_acct == req_acct,
    }
}

pub fn format_plan_type(plan_type: Option<&str>) -> String {
    let p = plan_type.unwrap_or("").trim().to_ascii_lowercase();
    match p.as_str() {
        "go" => "Go".to_string(),
        "plus" => "Plus".to_string(),
        "pro" => "Pro".to_string(),
        "team" => "Team".to_string(),
        "enterprise" => "Enterprise".to_string(),
        "free" => "Free".to_string(),
        "" => "Codex".to_string(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                None => "Codex".to_string(),
            }
        }
    }
}

#[derive(Clone, Debug)]
pub struct CodexCredential {
    pub token: String,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    pub client_id: Option<String>,
    pub token_uri: Option<String>,
    pub expires_at: Option<i64>,
    pub updated_at: Option<i64>,
    pub account_id: Option<String>,
    pub account_key: String,
    pub email: Option<String>,
    pub name: Option<String>,
    pub alias: String,
    pub source_label: String,
    pub source_kind: CredentialSourceKind,
    pub source_path: Option<PathBuf>,
    pub is_active_account: bool,
    pub last_snapshot: Option<Json>,
    pub has_persistent_session: bool,
    pub session_auth_error: Option<String>,
}

impl CodexCredential {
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
                provider_type: "codex".to_string(),
                account_key: self.account_key.clone(),
                email: self.email.clone(),
                name: self.name.clone(),
                source_kind: self.source_kind,
                source_path: self.source_path.clone(),
                source_label: self.source_label.clone(),
                has_refresh_token,
                expires_at: self.expires_at,
                updated_at: self.updated_at.unwrap_or(now),
                last_refresh_at: self.updated_at,
                auth_error: None,
                last_ping: None,
            },
            secret: SessionSecret {
                access_token: self.token.clone(),
                refresh_token: self.refresh_token.clone(),
                id_token: self.id_token.clone(),
                expires_at: self.expires_at,
                refresh_expires_at: None,
                client_id: self.client_id.clone(),
                client_secret: None,
                token_uri: self.token_uri.clone(),
                account_id: self.account_id.clone(),
                organization_id: None,
                project_id: None,
                scopes: Vec::new(),
                subscription_type: None,
                raw_extra: None,
            },
        }
    }

    fn from_session_record(rec: &SessionRecord, is_active_account: bool, now: i64) -> Self {
        let has_persistent =
            rec.meta.has_refresh_token || !is_jwt_expired(&rec.secret.access_token, now);
        Self {
            token: rec.secret.access_token.clone(),
            refresh_token: rec.secret.refresh_token.clone(),
            id_token: rec.secret.id_token.clone(),
            client_id: rec.secret.client_id.clone(),
            token_uri: rec.secret.token_uri.clone(),
            expires_at: rec.secret.expires_at.or(rec.meta.expires_at),
            updated_at: Some(rec.meta.updated_at),
            account_id: rec.secret.account_id.clone(),
            account_key: rec.meta.account_key.clone(),
            email: rec.meta.email.clone(),
            name: rec.meta.name.clone(),
            alias: String::new(),
            source_label: if rec.meta.source_label.is_empty() {
                "Usage Watch".to_string()
            } else {
                rec.meta.source_label.clone()
            },
            source_kind: rec.meta.source_kind,
            source_path: rec.meta.source_path.clone(),
            is_active_account,
            last_snapshot: None,
            has_persistent_session: has_persistent,
            session_auth_error: rec.meta.auth_error.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct AccountCachePaths {
    pub usage: PathBuf,
    pub reset_credits: PathBuf,
    pub subscription: PathBuf,
    pub backoff: PathBuf,
}

struct RegistryUpsert {
    account_key: String,
    patch: Json,
    now: i64,
}

pub fn parse_codex_auth_file(file_path: &Path, source_label: &str) -> Option<CodexCredential> {
    parse_codex_auth_file_with_kind(file_path, source_label, CredentialSourceKind::ActiveCliFile)
}

fn parse_codex_auth_file_with_kind(
    file_path: &Path,
    source_label: &str,
    source_kind: CredentialSourceKind,
) -> Option<CodexCredential> {
    let sig = fs::metadata(file_path).ok().map(|m| {
        let mtime = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        (mtime, m.len())
    });

    if let Some((mtime, len)) = sig {
        let cache = AUTH_FILE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(guard) = cache.lock() {
            if let Some((cm, cl, cached)) = guard.get(file_path) {
                if *cm == mtime && *cl == len {
                    return cached.clone().map(|mut c| {
                        c.source_label = source_label.to_string();
                        c.source_kind = source_kind;
                        c
                    });
                }
            }
        }
    }

    let parsed = read_json_safe(file_path)?;
    let now = now_ms();
    let rec = parse_codex_auth_json(
        &parsed,
        Some(file_path.to_path_buf()),
        source_kind,
        source_label,
        now,
    )?;

    let mut cred = CodexCredential::from_session_record(&rec, true, now);
    cred.has_persistent_session = rec.meta.has_refresh_token;

    if let Some((mtime, len)) = sig {
        let cache = AUTH_FILE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(mut guard) = cache.lock() {
            if guard.len() > 32 {
                guard.clear();
            }
            guard.insert(file_path.to_path_buf(), (mtime, len, Some(cred.clone())));
        }
    }

    Some(cred)
}

pub struct CodexProvider {
    pub id: &'static str,
    pub cache_dir: PathBuf,
    pub home_dir: Option<PathBuf>,
    pub explicit_token: Option<String>,
    pub extra_accounts: Vec<Json>,
    pub cache_path: PathBuf,
    pub reset_credits_cache_path: PathBuf,
    pub subscription_cache_path: PathBuf,
    pub backoff_path: PathBuf,
}

impl CodexProvider {
    pub fn new(
        cache_dir: PathBuf,
        home_dir: Option<PathBuf>,
        explicit_token: Option<String>,
        extra_accounts: Vec<Json>,
    ) -> Self {
        let cleaned_token = explicit_token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let cache_path = cache_dir.join("codex_usage.json");
        let reset_credits_cache_path = cache_dir.join("codex_reset_credits.json");
        let subscription_cache_path = cache_dir.join("codex_subscription.json");
        let backoff_path = cache_dir.join("codex_backoff.json");
        Self {
            id: "codex",
            cache_dir,
            home_dir,
            explicit_token: cleaned_token,
            extra_accounts,
            cache_path,
            reset_credits_cache_path,
            subscription_cache_path,
            backoff_path,
        }
    }

    pub fn get_account_cache_paths(&self, account_key: &str) -> AccountCachePaths {
        let key = if account_key.is_empty() {
            "default"
        } else {
            account_key
        };
        let slug = short_hash(key, 10);
        AccountCachePaths {
            usage: self.cache_dir.join(format!("codex_usage_{}.json", slug)),
            reset_credits: self
                .cache_dir
                .join(format!("codex_reset_credits_{}.json", slug)),
            subscription: self
                .cache_dir
                .join(format!("codex_subscription_{}.json", slug)),
            backoff: self.cache_dir.join(format!("codex_backoff_{}.json", slug)),
        }
    }

    pub fn cleanup_legacy_unkeyed_caches(&self) {
        let _ = fs::remove_file(&self.reset_credits_cache_path);
    }

    fn build_headers(
        token: &str,
        account_id: Option<&str>,
        extra: &[(&str, &str)],
    ) -> Vec<(String, String)> {
        let mut headers = vec![
            ("Authorization".to_string(), format!("Bearer {}", token)),
            ("Accept".to_string(), "application/json".to_string()),
            ("User-Agent".to_string(), "codex-cli/0.1".to_string()),
        ];
        if let Some(acct) = account_id.filter(|s| !s.is_empty()) {
            headers.push(("ChatGPT-Account-ID".to_string(), acct.to_string()));
        }
        for &(k, v) in extra {
            headers.push((k.to_string(), v.to_string()));
        }
        headers
    }

    fn fetch_reset_credit_details(
        &self,
        token: &str,
        account_id: Option<&str>,
        force: bool,
        now: i64,
        cache_file: &Path,
    ) -> Option<Json> {
        if !force {
            if let Some(cached) = read_json_safe(cache_file) {
                if let (Some(fetched_at), Some(data)) =
                    (cached.get_i64("fetchedAt"), cached.get("data"))
                {
                    if fetched_at > 0
                        && (now - fetched_at) < RESET_CREDITS_CACHE_MS
                        && !data.is_null()
                        && cache_matches_account(&cached, account_id)
                    {
                        return Some(data.clone());
                    }
                }
            }
        }

        let headers_owned = Self::build_headers(token, account_id, &[]);
        let header_refs: Vec<(&str, &str)> = headers_owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();

        let res = json_request(
            "GET",
            "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits",
            &header_refs,
            None,
            4500,
            true,
        );

        if res.ok {
            if let Some(json) = res.json() {
                let cache_obj = json_obj! {
                    "fetchedAt" => now,
                    "accountId" => account_id.map(String::from),
                    "data" => json.clone(),
                };
                write_json_safe(cache_file, &cache_obj);
                return Some(json);
            }
        }

        if let Some(fallback) = read_json_safe(cache_file) {
            if cache_matches_account(&fallback, account_id) {
                if let Some(data) = fallback.get("data") {
                    if !data.is_null() {
                        return Some(data.clone());
                    }
                }
            }
        }
        None
    }

    fn fetch_subscription_details(
        &self,
        token: &str,
        account_id: Option<&str>,
        force: bool,
        now: i64,
        cache_file: &Path,
    ) -> Option<Json> {
        let cached = read_json_safe(cache_file);
        if !force {
            if let Some(ref c) = cached {
                if let (Some(fetched_at), Some(data)) = (c.get_i64("fetchedAt"), c.get("data")) {
                    if fetched_at > 0
                        && (now - fetched_at) < SUBSCRIPTION_CACHE_MS
                        && !data.is_null()
                        && cache_matches_account(c, account_id)
                    {
                        return Some(data.clone());
                    }
                }
            }
        }

        let headers_owned = Self::build_headers(token, account_id, &[]);
        let header_refs: Vec<(&str, &str)> = headers_owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();

        if let Some(acct) = account_id.filter(|s| !s.is_empty()) {
            let url = format!(
                "https://chatgpt.com/backend-api/subscriptions?account_id={}",
                percent_encode_component(acct)
            );
            let res = json_request("GET", &url, &header_refs, None, 4500, true);
            if res.status == 401 || res.status == 403 {
                // Short-circuit immediately on auth failure instead of hitting a second endpoint.
                return cached
                    .as_ref()
                    .filter(|c| cache_matches_account(c, account_id))
                    .and_then(|c| c.get("data").filter(|d| !d.is_null()).cloned());
            }
            if res.ok {
                if let Some(json) = res.json() {
                    let cache_obj = json_obj! {
                        "fetchedAt" => now,
                        "accountId" => acct,
                        "data" => json.clone(),
                    };
                    write_json_safe(cache_file, &cache_obj);
                    return Some(json);
                }
            }
        }

        let acct_res = json_request(
            "GET",
            "https://chatgpt.com/backend-api/accounts/check/v4-2023-04-27",
            &header_refs,
            None,
            4500,
            true,
        );
        if acct_res.ok {
            let acct_json = acct_res.json();
            if let Some(accts) = acct_json
                .as_ref()
                .and_then(|j| j.get("accounts"))
                .filter(|a| a.is_object())
            {
                let picked = account_id
                    .and_then(|id| accts.get(id))
                    .or_else(|| accts.get("default"))
                    .or_else(|| accts.as_object().and_then(|m| m.first().map(|(_, v)| v)));
                if let Some(p) = picked {
                    if is_truthy(p.get("entitlement"))
                        || is_truthy(p.get("last_active_subscription"))
                    {
                        let synthesized = json_obj! {
                            "entitlement" => p.get("entitlement").cloned().unwrap_or(Json::Null),
                            "last_active_subscription" => p.get("last_active_subscription").cloned().unwrap_or(Json::Null),
                            "plan_type" => p.get("account").and_then(|a| a.get_str("plan_type")).map(String::from),
                        };
                        let cache_obj = json_obj! {
                            "fetchedAt" => now,
                            "accountId" => account_id.map(String::from),
                            "data" => synthesized.clone(),
                        };
                        write_json_safe(cache_file, &cache_obj);
                        return Some(synthesized);
                    }
                }
            }
            // Cache negative/empty subscription result for SUBSCRIPTION_CACHE_MS so free/unbilled
            // accounts don't repeat 2 HTTPS requests on every 45s poll.
            let cache_obj = json_obj! {
                "fetchedAt" => now,
                "accountId" => account_id.map(String::from),
                "data" => Json::object(),
            };
            write_json_safe(cache_file, &cache_obj);
        }

        if let Some(ref c) = cached {
            if cache_matches_account(c, account_id) {
                if let Some(data) = c.get("data") {
                    if !data.is_null() {
                        return Some(data.clone());
                    }
                }
            }
        }
        None
    }

    pub fn parse_subscription(data: &Json, sub_details: Option<&Json>, now: i64) -> Option<Json> {
        let sub = sub_details.filter(|v| v.is_object())?;
        let empty = Json::object();
        let ent = sub
            .get("entitlement")
            .filter(|v| v.is_object())
            .unwrap_or(&empty);

        let is_delinquent =
            is_truthy(sub.get("is_delinquent")) || is_truthy(ent.get("is_delinquent"));
        let has_active =
            is_truthy(sub.get("is_active")) || is_truthy(ent.get("has_active_subscription"));
        let plan_type = sub
            .get_str("plan_type")
            .or_else(|| data.get_str("plan_type"))
            .unwrap_or("")
            .to_ascii_lowercase();

        let period_start = first_iso(&[sub.get("active_start"), ent.get("active_start")]);
        let ends_at = first_iso(&[
            sub.get("active_until"),
            ent.get("cancels_at"),
            ent.get("renews_at"),
            ent.get("expires_at"),
        ]);
        let grace_period_end = first_iso(&[
            sub.get("grace_period_end_timestamp"),
            ent.get("grace_period_end_timestamp"),
        ]);

        if !has_active && !is_delinquent && (plan_type == "free" || ends_at.is_none()) {
            return None;
        }

        let will_renew: Option<bool> = if let Some(b) = sub.get_bool("will_renew") {
            Some(b)
        } else if let Some(b) = sub
            .get("last_active_subscription")
            .and_then(|s| s.get_bool("will_renew"))
        {
            Some(b)
        } else if let Some(b) = ent.get_bool("will_renew") {
            Some(b)
        } else if is_truthy(ent.get("cancels_at"))
            || ent
                .get("discount")
                .and_then(|d| d.get_str("cancellation_policy"))
                == Some("term_end")
        {
            Some(false)
        } else if is_truthy(ent.get("renews_at")) && !is_truthy(ent.get("cancels_at")) {
            Some(true)
        } else {
            None
        };

        let raw_period = sub
            .get_str("billing_period")
            .or_else(|| ent.get_str("billing_period"))
            .unwrap_or("")
            .to_ascii_lowercase();
        let billing_period: Option<&str> =
            if raw_period.contains("year") || raw_period.contains("annual") {
                Some("yearly")
            } else if raw_period.contains("month") {
                Some("monthly")
            } else {
                None
            };

        let status = if is_delinquent {
            Some("past_due")
        } else if is_truthy(ent.get("trial")) {
            Some("trialing")
        } else if ends_at
            .as_deref()
            .and_then(to_timestamp_ms_str)
            .map_or(false, |ms| ms <= now)
        {
            Some("expired")
        } else if will_renew == Some(false) || is_truthy(ent.get("cancels_at")) {
            Some("canceling")
        } else if has_active || ends_at.is_some() {
            Some("active")
        } else {
            None
        }?;

        Some(json_obj! {
            "status" => status,
            "endsAt" => ends_at,
            "periodStart" => period_start,
            "gracePeriodEnd" => grace_period_end,
            "billingPeriod" => billing_period,
            "willRenew" => will_renew,
            "estimated" => false,
            "source" => "api",
            "actionUrl" => CODEX_BILLING_URL,
        })
    }

    pub fn build_window_bucket(
        id: &str,
        win: &Json,
        label_override: Option<&str>,
        now: i64,
    ) -> Option<Json> {
        if !win.is_object() {
            return None;
        }
        let used_pct = if let Some(v) = win.get("used_percent").filter(|v| !v.is_null()) {
            json_to_num(Some(v)).and_then(clamp_pct)
        } else if let Some(v) = win.get("utilization").filter(|v| !v.is_null()) {
            json_to_num(Some(v)).and_then(|u| clamp_pct(if u > 1.0 { u } else { u * 100.0 }))
        } else {
            None
        }?;

        let limit_sec = win.get_f64("limit_window_seconds");
        let remaining_pct = clamp_pct(100.0 - used_pct)?;
        // OpenAI /wham/usage reports `used_percent: 0` with `reset_after_seconds == limit_window_seconds`
        // (and a rolling `reset_at = now + window`) when no 5h/monthly window has started yet.
        // Leave `resetAt` null for unstarted idle windows so we don't show a phantom `5h 00m`
        // timer or falsely lock out Send Request.
        let unstarted_idle_window = used_pct <= 0.0
            && limit_sec.is_some_and(|lim| {
                lim > 0.0
                    && win
                        .get_f64("reset_after_seconds")
                        .is_some_and(|rem| rem >= lim - 2.0)
            });
        let mut reset_at = if unstarted_idle_window {
            None
        } else {
            win.get("reset_at")
                .and_then(to_iso_string_json)
                .or_else(|| win.get("resets_at").and_then(to_iso_string_json))
        };
        if !unstarted_idle_window && reset_at.is_none() {
            if let Some(sec) = win.get_f64("reset_after_seconds").filter(|&s| s > 0.0) {
                reset_at = Some(format_iso_utc(now + (sec * 1000.0).round() as i64));
            }
        }

        let label = match label_override {
            Some(l) => l.to_string(),
            None => format_window_label(limit_sec.unwrap_or(0.0)),
        };
        let window_seconds = limit_sec.filter(|&s| s > 0.0);

        Some(json_obj! {
            "id" => id,
            "label" => label,
            "remainingPct" => remaining_pct,
            "usedPct" => used_pct,
            "unlimited" => false,
            "resetAt" => reset_at,
            "windowSeconds" => window_seconds,
            "detail" => "",
            "blockedBy" => Json::Null,
        })
    }

    pub fn normalize(
        data: &Json,
        reset_credits_data: Option<&Json>,
        sub_data: Option<&Json>,
        meta: &Json,
        now: i64,
    ) -> Option<Json> {
        if !data.is_object() {
            return None;
        }

        let fetched_at = meta.get_i64("fetchedAt").filter(|&t| t > 0).unwrap_or(now);
        let plan = format_plan_type(data.get_str("plan_type"));
        let mut buckets: Vec<Json> = Vec::new();

        if let Some(rl) = data.get("rate_limit").filter(|v| v.is_object()) {
            if let Some(pw) = rl.get("primary_window") {
                if let Some(mut primary) =
                    Self::build_window_bucket("codex-primary", pw, None, fetched_at)
                {
                    if is_truthy(rl.get("limit_reached")) {
                        primary.set("blockedBy", Json::from("Limit reached"));
                    }
                    buckets.push(primary);
                }
            }
            if let Some(sw) = rl.get("secondary_window") {
                if let Some(secondary) = Self::build_window_bucket("codex-secondary", sw, None, fetched_at)
                {
                    buckets.push(secondary);
                }
            }
        }

        if let Some(cr_pw) = data
            .get("code_review_rate_limit")
            .and_then(|c| c.get("primary_window"))
        {
            if let Some(cr) =
                Self::build_window_bucket("codex-review", cr_pw, Some("Code Review"), fetched_at)
            {
                buckets.push(cr);
            }
        }

        if let Some(extras) = data
            .get("additional_rate_limits")
            .and_then(|v| v.as_array())
        {
            for extra in extras {
                let Some(pw) = extra
                    .get("rate_limit")
                    .and_then(|rl| rl.get("primary_window"))
                else {
                    continue;
                };
                let name = non_empty_str(extra.get_str("limit_name"))
                    .or_else(|| non_empty_str(extra.get_str("metered_feature")))
                    .unwrap_or("Additional Limit");
                let extra_id = format!("codex-extra-{}", slugify(name));
                if let Some(b) = Self::build_window_bucket(&extra_id, pw, Some(name), fetched_at) {
                    buckets.push(b);
                }
            }
        }

        if let Some(credits) = data.get("credits").filter(|v| v.is_object()) {
            if is_truthy(credits.get("has_credits")) {
                if let Some(balance) = credits.get("balance").filter(|v| !v.is_null()) {
                    let unlimited = is_truthy(credits.get("unlimited"));
                    let detail = if unlimited {
                        "Unlimited".to_string()
                    } else {
                        format!("Balance: {}", json_to_display_str(balance))
                    };
                    let blocked_by = if is_truthy(credits.get("overage_limit_reached")) {
                        Some("Overage limit reached")
                    } else {
                        None
                    };
                    buckets.push(json_obj! {
                        "id" => "codex-credits",
                        "label" => "Credits",
                        "remainingPct" => Json::Null,
                        "usedPct" => Json::Null,
                        "unlimited" => unlimited,
                        "resetAt" => Json::Null,
                        "detail" => detail,
                        "blockedBy" => blocked_by,
                    });
                }
            }
        }

        if buckets.is_empty() {
            return None;
        }

        // Reset credits: strictly respect what the live usage response says for THIS account.
        // Never resurrect stale credits when `rate_limit_reset_credits` explicitly reports 0!
        let mut reset_credits = Json::Null;
        let rc = data
            .get("rate_limit_reset_credits")
            .filter(|v| v.is_object());
        let rc_avail = rc
            .and_then(|r| json_to_num(r.get("available_count")))
            .unwrap_or(0.0);
        let rc_applicable = rc
            .and_then(|r| json_to_num(r.get("applicable_available_count")))
            .unwrap_or(0.0);
        let rc_has_explicit_zero = rc.is_some() && rc_avail <= 0.0 && rc_applicable <= 0.0;

        if !rc_has_explicit_zero {
            let rc_details = reset_credits_data.or_else(|| meta.get("resetCreditDetails"));
            let mut available_list: Vec<&Json> = rc_details
                .and_then(|d| d.get("credits"))
                .and_then(|c| c.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter(|c| {
                            if !c.is_object() || c.get_str("status") != Some("available") {
                                return false;
                            }
                            match c.get("expires_at").and_then(to_timestamp_ms_json) {
                                Some(exp_ms) => exp_ms > now,
                                None => true,
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();

            available_list.sort_by_key(|c| {
                c.get("expires_at")
                    .and_then(to_timestamp_ms_json)
                    .unwrap_or(i64::MAX)
            });

            let first_credit = available_list.first().copied();
            if rc.is_some() || first_credit.is_some() {
                let available = rc_avail
                    .max(rc_applicable)
                    .max(available_list.len() as f64) as i64;
                let applicable = rc_applicable as i64;
                if available > 0 {
                    let credit_id = first_credit
                        .and_then(|c| non_empty_str(c.get_str("id")))
                        .map(String::from);
                    let title = first_credit
                        .and_then(|c| non_empty_str(c.get_str("title")))
                        .unwrap_or("Usage reset credit");
                    let description = first_credit
                        .and_then(|c| c.get_str("description"))
                        .unwrap_or("");
                    let expires_at = first_credit
                        .and_then(|c| c.get("expires_at"))
                        .and_then(to_iso_string_json);

                    reset_credits = json_obj! {
                        "available" => available,
                        "applicable" => applicable,
                        "creditId" => credit_id,
                        "title" => title,
                        "description" => description,
                        "expiresAt" => expires_at,
                        "claimUrl" => CODEX_USAGE_URL,
                    };
                }
            }
        }

        let sub_details = sub_data.or_else(|| meta.get("subscriptionDetails"));
        let subscription = Self::parse_subscription(data, sub_details, now);

        let account_email = non_empty_str(data.get_str("email"))
            .or_else(|| non_empty_str(meta.get_str("email")));
        let account_id = non_empty_str(data.get_str("account_id"))
            .or_else(|| non_empty_str(meta.get_str("accountId")));
        let account_key = non_empty_str(meta.get_str("accountKey"))
            .or(account_id)
            .or(account_email)
            .unwrap_or("default");
        let account_label = non_empty_str(meta.get_str("alias"))
            .map(String::from)
            .unwrap_or_else(|| {
                format_account_handle(account_email, meta.get_str("name"), "Codex")
            });

        let card_id = non_empty_str(meta.get_str("cardId")).unwrap_or("codex");
        let account_source = non_empty_str(meta.get_str("sourceLabel")).unwrap_or("Codex CLI");
        let is_active = meta.get_bool("isActiveAccount") != Some(false);
        let status = non_empty_str(meta.get_str("status")).unwrap_or("live");
        let status_detail = meta.get_str("statusDetail").unwrap_or("");
        let source = non_empty_str(meta.get_str("source")).unwrap_or("oauth_api");
        let has_persistent_session = meta.get_bool("hasPersistentSession").unwrap_or(false);
        let session_auth_error =
            non_empty_str(meta.get_str("sessionAuthError")).map(String::from);

        Some(json_obj! {
            "id" => card_id,
            "providerType" => "codex",
            "name" => "ChatGPT / Codex",
            "plan" => plan,
            "accountId" => account_id,
            "accountKey" => account_key,
            "accountEmail" => account_email,
            "accountLabel" => account_label,
            "accountSource" => account_source,
            "isActiveAccount" => is_active,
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
                "id" => "codex-main",
                "label" => Json::Null,
                "buckets" => buckets,
            }],
        })
    }

    /// Scan local credential sources only (auth files, config, Orca Codex, T3 Code instances, and env).
    /// Does not include remembered `AccountRegistry` tokens and does not filter dismissed accounts.
    fn scan_local_credentials(&self) -> Vec<(String, CodexCredential)> {
        let mut found: Vec<(String, CodexCredential)> = Vec::new();
        let add_cred = |found: &mut Vec<(String, CodexCredential)>, mut cred: CodexCredential| {
            if cred.token.trim().is_empty() {
                return;
            }
            let key = if !cred.account_key.is_empty() {
                cred.account_key.clone()
            } else if let Some(ref aid) = cred.account_id {
                aid.clone()
            } else {
                format!("tok-{}", short_hash(&cred.token, 12))
            };
            cred.account_key = key.clone();

            if let Some((_, existing)) = found.iter_mut().find(|(k, _)| *k == key) {
                let should_replace = (cred.is_active_account && !existing.is_active_account)
                    || (cred.has_refresh() && !existing.has_refresh())
                    || (cred.source_kind == CredentialSourceKind::ActiveCliFile
                        && existing.source_kind != CredentialSourceKind::ActiveCliFile);
                if should_replace {
                    if cred.alias.is_empty() && !existing.alias.is_empty() {
                        cred.alias = existing.alias.clone();
                    }
                    if cred.email.is_none() {
                        cred.email = existing.email.clone();
                    }
                    if cred.name.is_none() {
                        cred.name = existing.name.clone();
                    }
                    if !cred.has_refresh() && existing.has_refresh() {
                        cred.refresh_token = existing.refresh_token.clone();
                        cred.client_id = cred.client_id.or_else(|| existing.client_id.clone());
                        cred.token_uri = cred.token_uri.or_else(|| existing.token_uri.clone());
                    }
                    *existing = cred;
                } else {
                    let cred_has_refresh = cred.has_refresh();
                    if existing.email.is_none() {
                        existing.email = cred.email;
                    }
                    if existing.name.is_none() {
                        existing.name = cred.name;
                    }
                    if !existing.has_refresh() && cred_has_refresh {
                        existing.refresh_token = cred.refresh_token;
                        existing.has_persistent_session = true;
                    }
                }
            } else {
                found.push((key, cred));
            }
        };

        if let Some(ref tok) = self.explicit_token {
            let jwt = decode_jwt_payload(tok);
            add_cred(
                &mut found,
                CodexCredential {
                    token: tok.clone(),
                    refresh_token: None,
                    id_token: None,
                    client_id: None,
                    token_uri: None,
                    expires_at: account_auth::jwt_exp_ms(tok),
                    updated_at: None,
                    account_id: None,
                    account_key: format!("tok-{}", short_hash(tok, 12)),
                    email: jwt
                        .as_ref()
                        .and_then(|j| non_empty_str(j.get_str("email")))
                        .map(String::from),
                    name: jwt
                        .as_ref()
                        .and_then(|j| non_empty_str(j.get_str("name")))
                        .map(String::from),
                    alias: String::new(),
                    source_label: "Config".to_string(),
                    source_kind: CredentialSourceKind::ExternalProfile,
                    source_path: None,
                    is_active_account: true,
                    last_snapshot: None,
                    has_persistent_session: false,
                    session_auth_error: None,
                },
            );
        }

        for acc in &self.extra_accounts {
            if !acc.is_object() {
                continue;
            }
            let label = non_empty_str(acc.get_str("label")).unwrap_or("Custom");
            if let Some(auth_path) = non_empty_str(acc.get_str("authPath")) {
                if let Some(parsed) = parse_codex_auth_file_with_kind(
                    Path::new(auth_path),
                    label,
                    CredentialSourceKind::ExternalProfile,
                ) {
                    add_cred(&mut found, parsed);
                }
            } else if let Some(tok) = non_empty_str(acc.get_str("token")) {
                let jwt = decode_jwt_payload(tok);
                let acct_id = non_empty_str(acc.get_str("accountId")).map(String::from);
                let acct_key = acct_id
                    .clone()
                    .unwrap_or_else(|| format!("tok-{}", short_hash(tok, 12)));
                add_cred(
                    &mut found,
                    CodexCredential {
                        token: tok.to_string(),
                        refresh_token: None,
                        id_token: None,
                        client_id: None,
                        token_uri: None,
                        expires_at: account_auth::jwt_exp_ms(tok),
                        updated_at: None,
                        account_id: acct_id,
                        account_key: acct_key,
                        email: non_empty_str(acc.get_str("email"))
                            .or_else(|| {
                                jwt.as_ref()
                                    .and_then(|j| non_empty_str(j.get_str("email")))
                            })
                            .map(String::from),
                        name: non_empty_str(acc.get_str("label"))
                            .or_else(|| {
                                jwt.as_ref().and_then(|j| non_empty_str(j.get_str("name")))
                            })
                            .map(String::from),
                        alias: String::new(),
                        source_label: label.to_string(),
                        source_kind: CredentialSourceKind::ExternalProfile,
                        source_path: None,
                        is_active_account: true,
                        last_snapshot: None,
                        has_persistent_session: false,
                        session_auth_error: None,
                    },
                );
            }
        }

        let (home, user_profile, app_data, local_app) = if let Some(ref custom_home) = self.home_dir
        {
            (
                custom_home.clone(),
                custom_home.clone(),
                user_config_root(Some(custom_home)),
                user_local_data_root(Some(custom_home)),
            )
        } else {
            let h = home_dir();
            let up = std::env::var("USERPROFILE")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| h.clone());
            let ad = user_config_root(None);
            let la = user_local_data_root(None);
            (h, up, ad, la)
        };

        let mut file_candidates: Vec<(PathBuf, String, CredentialSourceKind)> = Vec::new();
        if self.home_dir.is_none() {
            if let Ok(codex_home) = std::env::var("CODEX_HOME") {
                let trimmed = codex_home.trim();
                if !trimmed.is_empty() {
                    file_candidates.push((
                        PathBuf::from(trimmed).join("auth.json"),
                        "Codex CLI".to_string(),
                        CredentialSourceKind::ActiveCliFile,
                    ));
                }
            }
        }
        file_candidates.extend([
            (
                home.join(".codex").join("auth.json"),
                "Codex CLI".to_string(),
                CredentialSourceKind::ActiveCliFile,
            ),
            (
                user_profile.join(".codex").join("auth.json"),
                "Codex CLI".to_string(),
                CredentialSourceKind::ActiveCliFile,
            ),
            (
                app_data.join("ChatGPT").join("auth.json"),
                "ChatGPT".to_string(),
                CredentialSourceKind::ExternalProfile,
            ),
            (
                local_app.join("ChatGPT").join("auth.json"),
                "ChatGPT".to_string(),
                CredentialSourceKind::ExternalProfile,
            ),
            (
                app_data.join("com.openai.chat").join("auth.json"),
                "ChatGPT".to_string(),
                CredentialSourceKind::ExternalProfile,
            ),
        ]);

        // Scan Orca Codex multi-account profiles:
        // Windows: %APPDATA%\orca\codex-accounts\*\home\auth.json
        // macOS:   ~/Library/Application Support/orca/codex-accounts/*/home/auth.json
        // Linux:   ~/.config/orca/codex-accounts/*/home/auth.json
        let orca_codex_dir = app_data.join("orca").join("codex-accounts");
        if let Ok(entries) = fs::read_dir(&orca_codex_dir) {
            let mut orca_dirs: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            orca_dirs.sort();
            for sub_dir in orca_dirs {
                file_candidates.push((
                    sub_dir.join("home").join("auth.json"),
                    "Orca".to_string(),
                    CredentialSourceKind::ExternalProfile,
                ));
            }
        }

        // Scan T3 Code provider instances for custom CODEX_HOME or isolated codex provider dirs
        let t3_userdata = home.join(".t3").join("userdata");
        if let Some(t3_settings) = read_json_safe(&t3_userdata.join("settings.json")) {
            if let Some(instances) = t3_settings
                .get("providerInstances")
                .and_then(|v| v.as_object())
            {
                for (_, inst) in instances {
                    if !inst.is_object() {
                        continue;
                    }
                    if inst.get_str("driver") != Some("codex")
                        || inst.get_bool("enabled") == Some(false)
                    {
                        continue;
                    }
                    let label = non_empty_str(inst.get_str("displayName"))
                        .map(|d| format!("T3 · {}", d))
                        .unwrap_or_else(|| "T3 Code".to_string());

                    if let Some(envs) = inst.get("environment").and_then(|e| e.as_array()) {
                        for env_var in envs {
                            if env_var.get_str("name") == Some("CODEX_HOME") {
                                if let Some(val) = non_empty_str(env_var.get_str("value")) {
                                    file_candidates.push((
                                        PathBuf::from(val).join("auth.json"),
                                        label.clone(),
                                        CredentialSourceKind::ExternalProfile,
                                    ));
                                }
                            }
                        }
                    }

                    if let Some(codex_home) = inst
                        .get("config")
                        .and_then(|c| non_empty_str(c.get_str("codexHome")))
                    {
                        file_candidates.push((
                            PathBuf::from(codex_home).join("auth.json"),
                            label.clone(),
                            CredentialSourceKind::ExternalProfile,
                        ));
                    }
                }
            }
        }

        // Scan ~/.t3/userdata/providers/codex/*/{auth.json, .codex/auth.json, shadow/auth.json}
        let t3_codex_dir = t3_userdata.join("providers").join("codex");
        if let Ok(entries) = fs::read_dir(&t3_codex_dir) {
            let mut t3_dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
            t3_dirs.sort();
            for sub_dir in t3_dirs {
                file_candidates.push((
                    sub_dir.join("auth.json"),
                    "T3 Code".to_string(),
                    CredentialSourceKind::ExternalProfile,
                ));
                file_candidates.push((
                    sub_dir.join(".codex").join("auth.json"),
                    "T3 Code".to_string(),
                    CredentialSourceKind::ExternalProfile,
                ));
                file_candidates.push((
                    sub_dir.join("shadow").join("auth.json"),
                    "T3 Code".to_string(),
                    CredentialSourceKind::ExternalProfile,
                ));
            }
        }

        // Scan ~/.codex-accounts/*/auth.json (and */.codex/auth.json)
        let codex_accts_dir = home.join(".codex-accounts");
        if let Ok(entries) = fs::read_dir(&codex_accts_dir) {
            let mut acct_entries: Vec<_> = entries.flatten().collect();
            acct_entries.sort_by_key(|e| e.path());
            for entry in acct_entries {
                let sub_dir = entry.path();
                let sub_name = entry.file_name().to_string_lossy().into_owned();
                file_candidates.push((
                    sub_dir.join("auth.json"),
                    sub_name.clone(),
                    CredentialSourceKind::ExternalProfile,
                ));
                file_candidates.push((
                    sub_dir.join(".codex").join("auth.json"),
                    sub_name,
                    CredentialSourceKind::ExternalProfile,
                ));
            }
        }

        let mut seen_files: HashSet<String> = HashSet::new();
        for (file, source, kind) in file_candidates {
            let norm = normalize_path_key(&file);
            if !seen_files.insert(norm) {
                continue;
            }
            if let Some(parsed) = parse_codex_auth_file_with_kind(&file, &source, kind) {
                add_cred(&mut found, parsed);
            }
        }

        // Environment variable tokens
        if self.home_dir.is_none() {
            let env_token = std::env::var("CHATGPT_ACCESS_TOKEN")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    std::env::var("CHATGPT_SESSION_TOKEN")
                        .ok()
                        .filter(|s| !s.trim().is_empty())
                });
            if let Some(raw_tok) = env_token {
                let t = raw_tok.trim().to_string();
                let jwt = decode_jwt_payload(&t);
                add_cred(
                    &mut found,
                    CodexCredential {
                        account_key: format!("tok-{}", short_hash(&t, 12)),
                        token: t.clone(),
                        refresh_token: None,
                        id_token: None,
                        client_id: None,
                        token_uri: None,
                        expires_at: account_auth::jwt_exp_ms(&t),
                        updated_at: None,
                        account_id: None,
                        email: jwt
                            .as_ref()
                            .and_then(|j| non_empty_str(j.get_str("email")))
                            .map(String::from),
                        name: jwt
                            .as_ref()
                            .and_then(|j| non_empty_str(j.get_str("name")))
                            .map(String::from),
                        alias: String::new(),
                        source_label: "Env".to_string(),
                        source_kind: CredentialSourceKind::ExternalProfile,
                        source_path: None,
                        is_active_account: true,
                        last_snapshot: None,
                        has_persistent_session: false,
                        session_auth_error: None,
                    },
                );
            }
        }

        found
    }

    /// Harvest all discovered local Codex credentials into `SessionVault` without clobbering
    /// fresher or dedicated `VaultOAuth` refresh tokens.
    pub fn harvest_local_sessions(&self, vault: &SessionVault) {
        let now = now_ms();
        for (_, cred) in self.scan_local_credentials() {
            let rec = cred.to_session_record(now);
            let _ = vault.harvest_if_newer(rec);
        }
    }

    /// Discover currently authenticated local Codex accounts for manual rescanning.
    /// Excludes expired JWT tokens unless a refresh token is present, and never relies on
    /// cached snapshots or saved registry tokens.
    pub fn discover_local_accounts(&self, now: i64) -> Vec<DiscoveredLocalAccount> {
        self.scan_local_credentials()
            .into_iter()
            .filter(|(_, cred)| cred.has_refresh() || !is_jwt_expired(&cred.token, now))
            .map(|(_, cred)| {
                let label = format_account_handle(
                    cred.email.as_deref(),
                    cred.name.as_deref(),
                    "Codex",
                );
                DiscoveredLocalAccount {
                    provider_type: "codex".to_string(),
                    account_key: cred.account_key,
                    email: cred.email,
                    label,
                    source_label: cred.source_label,
                }
            })
            .collect()
    }

    /// Scan ALL local credential sources for Codex / ChatGPT / Orca / T3 Code accounts.
    /// Deduplicates by accountId (or token hash) so every distinct account is returned.
    pub fn discover_credentials(&self, registry: &mut AccountRegistry) -> Vec<CodexCredential> {
        self.discover_credentials_with_vault(registry, None)
    }

    pub fn discover_credentials_with_vault(
        &self,
        registry: &mut AccountRegistry,
        vault: Option<&SessionVault>,
    ) -> Vec<CodexCredential> {
        let now = now_ms();
        let mut found = self.scan_local_credentials();

        // Merge persistent sessions from SessionVault so vaulted accounts stay live even if
        // the user logs out or switches CLI accounts.
        if let Some(v) = vault {
            for rec in v.list_by_provider("codex") {
                let account_key = rec.meta.account_key.clone();
                let has_persistent =
                    rec.meta.has_refresh_token || !is_jwt_expired(&rec.secret.access_token, now);
                if let Some((_, existing)) = found.iter_mut().find(|(k, _)| *k == account_key) {
                    let adopt_vault_tokens = (rec.secret.has_refresh_token()
                        && !existing.has_refresh())
                        || (rec.meta.source_kind == CredentialSourceKind::VaultOAuth
                            && rec.meta.auth_error.is_none())
                        || (is_jwt_expired(&existing.token, now)
                            && !is_jwt_expired(&rec.secret.access_token, now));
                    if adopt_vault_tokens {
                        existing.token = rec.secret.access_token.clone();
                        if rec.secret.refresh_token.is_some() {
                            existing.refresh_token = rec.secret.refresh_token.clone();
                        }
                        if rec.secret.id_token.is_some() {
                            existing.id_token = rec.secret.id_token.clone();
                        }
                        if rec.secret.expires_at.is_some() {
                            existing.expires_at = rec.secret.expires_at;
                        }
                        if rec.secret.client_id.is_some() {
                            existing.client_id = rec.secret.client_id.clone();
                        }
                        if rec.secret.token_uri.is_some() {
                            existing.token_uri = rec.secret.token_uri.clone();
                        }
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
                    existing.has_persistent_session = has_persistent;
                    existing.session_auth_error = rec.meta.auth_error.clone();
                } else {
                    let mut cred = CodexCredential::from_session_record(&rec, false, now);
                    if let Some(entry) = registry.get("codex", &account_key) {
                        if let Some(alias) = non_empty_str(entry.get_str("alias")) {
                            cred.alias = alias.to_string();
                        }
                        cred.last_snapshot =
                            entry.get("lastSnapshot").filter(|v| v.is_object()).cloned();
                    }
                    found.push((account_key, cred));
                }
            }
        }

        // Merge remembered accounts from AccountRegistry
        let remembered = registry.list_by_provider("codex", false);
        for entry in remembered {
            let Some(account_key) = non_empty_str(entry.get_str("accountKey")).map(String::from)
            else {
                continue;
            };
            if let Some((_, existing)) = found.iter_mut().find(|(k, _)| *k == account_key) {
                if let Some(alias) = non_empty_str(entry.get_str("alias")) {
                    existing.alias = alias.to_string();
                }
                if existing.last_snapshot.is_none() {
                    existing.last_snapshot =
                        entry.get("lastSnapshot").filter(|v| v.is_object()).cloned();
                }
                continue;
            }
            if let Some(tok) = non_empty_str(entry.get_str("token")) {
                found.push((
                    account_key.clone(),
                    CodexCredential {
                        token: tok.to_string(),
                        refresh_token: None,
                        id_token: None,
                        client_id: None,
                        token_uri: None,
                        expires_at: account_auth::jwt_exp_ms(tok),
                        updated_at: None,
                        account_id: non_empty_str(entry.get_str("accountId")).map(String::from),
                        account_key,
                        email: non_empty_str(entry.get_str("email")).map(String::from),
                        name: non_empty_str(entry.get_str("name")).map(String::from),
                        alias: entry.get_str("alias").unwrap_or("").to_string(),
                        source_label: non_empty_str(entry.get_str("sourceLabel"))
                            .unwrap_or("Saved")
                            .to_string(),
                        source_kind: CredentialSourceKind::ExternalProfile,
                        source_path: None,
                        is_active_account: false,
                        last_snapshot: entry.get("lastSnapshot").filter(|v| v.is_object()).cloned(),
                        has_persistent_session: false,
                        session_auth_error: None,
                    },
                ));
            }
        }

        found
            .into_iter()
            .map(|(_, cred)| cred)
            .filter(|cred| {
                !registry
                    .get("codex", &cred.account_key)
                    .and_then(|e| e.get_bool("dismissed"))
                    .unwrap_or(false)
            })
            .collect()
    }

    fn from_cache_for_account(
        cred: &CodexCredential,
        paths: &AccountCachePaths,
        card_id: &str,
        status: &str,
        status_detail: &str,
        now: i64,
        subscription_details: Option<&Json>,
        has_persistent_session: bool,
        session_auth_error: Option<&str>,
    ) -> Option<Json> {
        let cached = read_json_safe(&paths.usage)?;
        let data = cached.get("data")?;
        let avail_in_cached = data
            .get("rate_limit_reset_credits")
            .and_then(|r| json_to_num(r.get("available_count")))
            .unwrap_or(0.0);
        let rc_cache = if avail_in_cached > 0.0 {
            read_json_safe(&paths.reset_credits)
        } else {
            None
        };
        let sub_disk = if subscription_details.is_none() {
            read_json_safe(&paths.subscription).and_then(|j| j.get("data").cloned())
        } else {
            None
        };
        let sub_ref = subscription_details.or(sub_disk.as_ref());
        let rc_ref = rc_cache.as_ref().and_then(|r| r.get("data"));

        let fetched_at = cached.get_i64("fetchedAt").filter(|&t| t > 0).unwrap_or(now);
        let meta = json_obj! {
            "cardId" => card_id,
            "accountId" => cred.account_id.clone(),
            "accountKey" => cred.account_key.clone(),
            "email" => cred.email.clone(),
            "name" => cred.name.clone(),
            "alias" => cred.alias.clone(),
            "sourceLabel" => cred.source_label.clone(),
            "isActiveAccount" => cred.is_active_account,
            "hasPersistentSession" => has_persistent_session,
            "sessionAuthError" => session_auth_error.map(String::from),
            "fetchedAt" => fetched_at,
            "status" => status,
            "statusDetail" => status_detail,
            "source" => "cache",
        };
        Self::normalize(data, rc_ref, sub_ref, &meta, now)
    }

    fn fetch_account_inner(
        &self,
        cred: &CodexCredential,
        card_id: &str,
        vault: Option<&SessionVault>,
        force: bool,
        now: i64,
    ) -> (Option<Json>, Option<RegistryUpsert>) {
        let paths = self.get_account_cache_paths(&cred.account_key);
        let mut active_token = cred.token.clone();
        let mut active_account_id = cred.account_id.clone();
        let mut has_persistent_session = cred.has_persistent_session;
        let mut session_auth_error = cred.session_auth_error.clone();

        // Proactively refresh expiring/expired tokens from SessionVault before skipping or hitting network.
        if let Some(v) = vault {
            if v.get_meta("codex", &cred.account_key).is_some() {
                match account_auth::ensure_fresh_token(v, "codex", &cred.account_key, false, now) {
                    Ok(rec) => {
                        active_token = rec.secret.access_token;
                        if rec.secret.account_id.is_some() {
                            active_account_id = rec.secret.account_id;
                        }
                        has_persistent_session =
                            rec.meta.has_refresh_token || !is_jwt_expired(&active_token, now);
                        session_auth_error = rec.meta.auth_error;
                    }
                    Err(err) => {
                        if err.needs_reauth() {
                            session_auth_error = Some(err.message().to_string());
                        }
                        if let Some(meta) = v.get_meta("codex", &cred.account_key) {
                            has_persistent_session =
                                meta.has_refresh_token || !is_jwt_expired(&active_token, now);
                            if session_auth_error.is_none() {
                                session_auth_error = meta.auth_error;
                            }
                        }
                    }
                }
            }
        }

        let mut tok_hash = short_hash(&active_token, 12);

        // Skip network calls completely for expired unrefreshable JWTs or accounts in 401/403 backoff.
        let jwt_expired = is_jwt_expired(&active_token, now)
            && (!cred.is_active_account || session_auth_error.is_some());
        let in_auth_backoff = !force
            && AUTH_FAILURE_BACKOFF
                .get_or_init(|| Mutex::new(HashMap::new()))
                .lock()
                .ok()
                .and_then(|g| g.get(&cred.account_key).cloned())
                .map(|(h, until)| h == tok_hash && until > now)
                .unwrap_or(false);

        if jwt_expired || in_auth_backoff {
            let err_msg = session_auth_error
                .as_deref()
                .unwrap_or(if cred.is_active_account {
                    "Session expired · sign in to Codex"
                } else {
                    "Session expired · switch back to refresh"
                });
            let status = if cred.is_active_account { "error" } else { "cached" };
            if let Some(cached_card) = Self::from_cache_for_account(
                cred,
                &paths,
                card_id,
                status,
                err_msg,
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
            if !cred.is_active_account && cred.source_kind != CredentialSourceKind::VaultOAuth {
                return (None, None);
            }
        }

        let backoff = read_backoff(&paths.backoff);
        if backoff.until > now {
            let detail = format!(
                "Rate limited · retry in {}",
                format_duration_ms(backoff.until - now)
            );
            let card = Self::from_cache_for_account(
                cred,
                &paths,
                card_id,
                "rate_limited",
                &detail,
                now,
                None,
                has_persistent_session,
                session_auth_error.as_deref(),
            );
            return (card, None);
        }

        if !force {
            if let Some(cached) = read_json_safe(&paths.usage) {
                if let (Some(data), Some(fetched_at)) =
                    (cached.get("data"), cached.get_i64("fetchedAt"))
                {
                    if fetched_at > 0 && (now - fetched_at) < SHORT_CACHE_MS {
                        let avail_in_cached = data
                            .get("rate_limit_reset_credits")
                            .and_then(|r| json_to_num(r.get("available_count")))
                            .unwrap_or(0.0);
                        let rc_cache = if avail_in_cached > 0.0 {
                            read_json_safe(&paths.reset_credits)
                        } else {
                            None
                        };
                        let sub_details = if !active_token.is_empty() {
                            self.fetch_subscription_details(
                                &active_token,
                                active_account_id.as_deref(),
                                false,
                                now,
                                &paths.subscription,
                            )
                        } else {
                            read_json_safe(&paths.subscription)
                                .and_then(|j| j.get("data").cloned())
                        };
                        let meta = json_obj! {
                            "cardId" => card_id,
                            "accountId" => active_account_id.clone(),
                            "accountKey" => cred.account_key.clone(),
                            "email" => cred.email.clone(),
                            "name" => cred.name.clone(),
                            "alias" => cred.alias.clone(),
                            "sourceLabel" => cred.source_label.clone(),
                            "isActiveAccount" => cred.is_active_account,
                            "hasPersistentSession" => has_persistent_session,
                            "sessionAuthError" => session_auth_error.clone(),
                            "fetchedAt" => fetched_at,
                            "status" => "live",
                            "source" => "oauth_api",
                        };
                        let card = Self::normalize(
                            data,
                            rc_cache.as_ref().and_then(|r| r.get("data")),
                            sub_details.as_ref(),
                            &meta,
                            now,
                        );
                        return (card, None);
                    }
                }
            }
        }

        let call_usage_and_sub = |tok: &str, acct_id: Option<&str>| {
            std::thread::scope(|s| {
                let sub_handle = s.spawn(|| {
                    self.fetch_subscription_details(tok, acct_id, force, now, &paths.subscription)
                });

                let headers_owned = Self::build_headers(tok, acct_id, &[]);
                let header_refs: Vec<(&str, &str)> = headers_owned
                    .iter()
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect();
                let usage_res = json_request(
                    "GET",
                    "https://chatgpt.com/backend-api/wham/usage",
                    &header_refs,
                    None,
                    5000,
                    true,
                );
                let sub_res = sub_handle.join().ok().flatten();
                (usage_res, sub_res)
            })
        };

        // Fetch usage + subscription concurrently for this account
        let (mut res, mut subscription_details) =
            call_usage_and_sub(&active_token, active_account_id.as_deref());

        // On 401/403 with a vault session, force-refresh once and retry.
        if (res.status == 401 || res.status == 403) && vault.is_some() {
            if let Some(v) = vault {
                if v.get_meta("codex", &cred.account_key).is_some() {
                    match account_auth::ensure_fresh_token(v, "codex", &cred.account_key, true, now)
                    {
                        Ok(refreshed) => {
                            active_token = refreshed.secret.access_token;
                            if refreshed.secret.account_id.is_some() {
                                active_account_id = refreshed.secret.account_id;
                            }
                            tok_hash = short_hash(&active_token, 12);
                            has_persistent_session = refreshed.meta.has_refresh_token
                                || !is_jwt_expired(&active_token, now);
                            session_auth_error = refreshed.meta.auth_error;
                            let (retry_res, retry_sub) =
                                call_usage_and_sub(&active_token, active_account_id.as_deref());
                            res = retry_res;
                            if retry_sub.is_some() {
                                subscription_details = retry_sub;
                            }
                        }
                        Err(err) => {
                            if err.needs_reauth() {
                                session_auth_error = Some(err.message().to_string());
                            }
                        }
                    }
                }
            }
        }

        if res.status == 429 {
            let retry_sec = parse_retry_after(res.header("retry-after"));
            let state = record_backoff(&paths.backoff, retry_sec, now);
            let detail = format!(
                "Rate limited · retry in {}",
                format_duration_ms(state.until - now)
            );
            let card = Self::from_cache_for_account(
                cred,
                &paths,
                card_id,
                "rate_limited",
                &detail,
                now,
                subscription_details.as_ref(),
                has_persistent_session,
                session_auth_error.as_deref(),
            );
            return (card, None);
        }

        if res.ok {
            if let Some(json) = res.json() {
                clear_backoff(&paths.backoff);
                if let Some(ab) = AUTH_FAILURE_BACKOFF.get() {
                    if let Ok(mut g) = ab.lock() {
                        g.remove(&cred.account_key);
                    }
                }
                if let Some(v) = vault {
                    if session_auth_error.is_some() {
                        let _ = v.set_auth_error("codex", &cred.account_key, None);
                    }
                }

                let cache_obj = json_obj! {
                    "fetchedAt" => now,
                    "accountId" => active_account_id.clone(),
                    "data" => json.clone(),
                };
                write_json_safe(&paths.usage, &cache_obj);

                let avail = json
                    .get("rate_limit_reset_credits")
                    .and_then(|r| json_to_num(r.get("available_count")))
                    .unwrap_or(0.0);
                let applicable = json
                    .get("rate_limit_reset_credits")
                    .and_then(|r| json_to_num(r.get("applicable_available_count")))
                    .unwrap_or(0.0);

                let reset_credit_details = if avail > 0.0 || applicable > 0.0 {
                    self.fetch_reset_credit_details(
                        &active_token,
                        active_account_id.as_deref(),
                        force,
                        now,
                        &paths.reset_credits,
                    )
                } else {
                    // Explicitly clear stale reset credit cache when account has 0 credits
                    let _ = fs::remove_file(&paths.reset_credits);
                    None
                };

                let meta = json_obj! {
                    "cardId" => card_id,
                    "accountId" => active_account_id.clone(),
                    "accountKey" => cred.account_key.clone(),
                    "email" => cred.email.clone(),
                    "name" => cred.name.clone(),
                    "alias" => cred.alias.clone(),
                    "sourceLabel" => cred.source_label.clone(),
                    "isActiveAccount" => cred.is_active_account,
                    "hasPersistentSession" => has_persistent_session,
                    "sessionAuthError" => Json::Null,
                    "fetchedAt" => now,
                    "status" => "live",
                    "source" => "oauth_api",
                };
                let card = Self::normalize(
                    &json,
                    reset_credit_details.as_ref(),
                    subscription_details.as_ref(),
                    &meta,
                    now,
                );

                let upsert = card.as_ref().and_then(|c| {
                    let ak = non_empty_str(c.get_str("accountKey"))?.to_string();
                    let patch = json_obj! {
                        "accountId" => c.get_str("accountId").map(String::from),
                        "email" => c.get_str("accountEmail").map(String::from),
                        "name" => cred.name.clone(),
                        "sourceLabel" => cred.source_label.clone(),
                        "token" => active_token.clone(),
                        "isActiveNow" => cred.is_active_account,
                        "lastSnapshot" => c.clone(),
                    };
                    Some(RegistryUpsert {
                        account_key: ak,
                        patch,
                        now,
                    })
                });

                return (card, upsert);
            }
        }

        if res.status == 401 || res.status == 403 {
            let ab = AUTH_FAILURE_BACKOFF.get_or_init(|| Mutex::new(HashMap::new()));
            if let Ok(mut g) = ab.lock() {
                g.insert(
                    cred.account_key.clone(),
                    (tok_hash, now + AUTH_ERROR_BACKOFF_MS),
                );
            }
        }

        let err_msg = if res.status == 401 || res.status == 403 {
            if let Some(ref auth_err) = session_auth_error {
                auth_err.clone()
            } else if cred.is_active_account {
                "Session expired · sign in to Codex".to_string()
            } else {
                "Session expired · switch back to refresh".to_string()
            }
        } else {
            let status_label = if res.status > 0 {
                res.status.to_string()
            } else {
                "network".to_string()
            };
            format!("Unavailable (HTTP {})", status_label)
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
            cached_status,
            &err_msg,
            now,
            subscription_details.as_ref(),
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

        if !cred.is_active_account && cred.source_kind != CredentialSourceKind::VaultOAuth {
            return (None, None);
        }

        let account_label = if !cred.alias.trim().is_empty() {
            cred.alias.trim().to_string()
        } else {
            format_account_handle(cred.email.as_deref(), cred.name.as_deref(), "Codex")
        };
        let subscription =
            Self::parse_subscription(&Json::object(), subscription_details.as_ref(), now);
        let error_card = json_obj! {
            "id" => card_id,
            "providerType" => "codex",
            "name" => "ChatGPT / Codex",
            "plan" => "Codex",
            "accountId" => active_account_id,
            "accountKey" => cred.account_key.clone(),
            "accountEmail" => cred.email.clone(),
            "accountLabel" => account_label,
            "accountSource" => if cred.source_label.is_empty() { "Codex CLI".to_string() } else { cred.source_label.clone() },
            "isActiveAccount" => cred.is_active_account,
            "supportsPing" => true,
            "hasPersistentSession" => has_persistent_session,
            "sessionAuthError" => session_auth_error,
            "status" => "error",
            "statusDetail" => err_msg,
            "fetchedAt" => now,
            "source" => "oauth_api",
            "subscription" => subscription,
            "sections" => Vec::<Json>::new(),
        };
        (Some(error_card), None)
    }

    pub fn fetch_all(&self, registry: &mut AccountRegistry, force: bool) -> Vec<Json> {
        self.fetch_all_with_vault(registry, None, force)
    }

    pub fn fetch_all_with_vault(
        &self,
        registry: &mut AccountRegistry,
        vault: Option<&SessionVault>,
        force: bool,
    ) -> Vec<Json> {
        LEGACY_CLEANED.get_or_init(|| {
            self.cleanup_legacy_unkeyed_caches();
        });
        if let Some(v) = vault {
            self.harvest_local_sessions(v);
        }
        let mut creds = self.discover_credentials_with_vault(registry, vault);
        if creds.is_empty() {
            return Vec::new();
        }

        // Active accounts first, then persistent vaulted accounts, then remembered accounts
        creds.sort_by(|a, b| {
            b.is_active_account
                .cmp(&a.is_active_account)
                .then_with(|| b.has_persistent_session.cmp(&a.has_persistent_session))
        });

        let now = now_ms();
        let jobs: Vec<(&CodexCredential, String)> = creds
            .iter()
            .enumerate()
            .map(|(idx, cred)| {
                let card_id = make_account_card_id("codex", &cred.account_key, idx == 0);
                (cred, card_id)
            })
            .collect();

        let results: Vec<(Option<Json>, Option<RegistryUpsert>)> = std::thread::scope(|s| {
            let handles: Vec<_> = jobs
                .iter()
                .map(|(cred, card_id)| {
                    s.spawn(move || self.fetch_account_inner(cred, card_id, vault, force, now))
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
                registry.upsert("codex", &u.account_key, u.patch, u.now);
            }
            if let Some(c) = card {
                cards.push(c);
            }
        }
        cards
    }

    /// Clears the target account's usage cache and forces a fresh live `/wham/usage` fetch.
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
        if let Some(ab) = AUTH_FAILURE_BACKOFF.get() {
            if let Ok(mut g) = ab.lock() {
                g.remove(key);
            }
        }

        let mut creds = self.discover_credentials_with_vault(registry, Some(vault));
        creds.sort_by(|a, b| {
            b.is_active_account
                .cmp(&a.is_active_account)
                .then_with(|| b.has_persistent_session.cmp(&a.has_persistent_session))
        });

        let now = now_ms();
        let (cred, card_id) = if let Some((idx, found)) = creds
            .iter()
            .enumerate()
            .find(|(_, c)| c.account_key == key || c.account_id.as_deref() == Some(key))
        {
            let cid = make_account_card_id("codex", &found.account_key, idx == 0);
            (found.clone(), cid)
        } else if let Some(rec) = vault.get("codex", key) {
            let mut c = CodexCredential::from_session_record(&rec, false, now);
            if let Some(entry) = registry.get("codex", &c.account_key) {
                if let Some(alias) = non_empty_str(entry.get_str("alias")) {
                    c.alias = alias.to_string();
                }
                c.last_snapshot = entry.get("lastSnapshot").filter(|v| v.is_object()).cloned();
            }
            let cid = make_account_card_id("codex", &c.account_key, creds.is_empty());
            (c, cid)
        } else {
            return None;
        };

        let (card, upsert) = self.fetch_account_inner(&cred, &card_id, Some(vault), true, now);
        if let Some(u) = upsert {
            registry.upsert("codex", &u.account_key, u.patch, u.now);
        }
        card
    }

    pub fn fetch(&self, registry: &mut AccountRegistry, force: bool) -> Option<Json> {
        self.fetch_all(registry, force).into_iter().next()
    }

    pub fn claim_reset_credit(
        &self,
        registry: &mut AccountRegistry,
        credit_id: Option<&str>,
        account_key: Option<&str>,
        idempotency_key: &str,
    ) -> Json {
        let all_creds = self.discover_credentials(registry);
        let picked = if let Some(ak) = non_empty_str(account_key) {
            all_creds
                .iter()
                .find(|c| c.account_key == ak || c.account_id.as_deref() == Some(ak))
                .or_else(|| all_creds.first())
        } else {
            all_creds.first()
        };

        let Some(picked) = picked else {
            return json_obj! {
                "ok" => false,
                "error" => "No active Codex session found.",
                "fallbackUrl" => CODEX_USAGE_URL,
            };
        };

        let paths = self.get_account_cache_paths(&picked.account_key);

        let mut target_id = non_empty_str(credit_id).map(String::from);
        if target_id.is_none() {
            let details = self.fetch_reset_credit_details(
                &picked.token,
                picked.account_id.as_deref(),
                true,
                now_ms(),
                &paths.reset_credits,
            );
            target_id = details
                .as_ref()
                .and_then(|d| d.get("credits"))
                .and_then(|c| c.as_array())
                .and_then(|arr| {
                    arr.iter()
                        .find(|c| c.is_object() && c.get_str("status") == Some("available"))
                })
                .and_then(|c| non_empty_str(c.get_str("id")))
                .map(String::from);
        }

        let Some(target_id) = target_id else {
            return json_obj! {
                "ok" => false,
                "error" => "No available reset credit found on account.",
                "fallbackUrl" => CODEX_USAGE_URL,
            };
        };

        let idem = if !idempotency_key.trim().is_empty() {
            idempotency_key.trim().to_string()
        } else {
            random_uuid_v4()
        };

        let body = json_obj! {
            "credit_id" => target_id,
            "idempotency_key" => idem.clone(),
        };

        let headers_owned = Self::build_headers(
            &picked.token,
            picked.account_id.as_deref(),
            &[
                ("Content-Type", "application/json"),
                ("Idempotency-Key", idem.as_str()),
            ],
        );
        let header_refs: Vec<(&str, &str)> = headers_owned
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();

        let res = json_request(
            "POST",
            "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume",
            &header_refs,
            Some(&body),
            6000,
            true,
        );

        if res.ok {
            let _ = fs::remove_file(&paths.usage);
            let _ = fs::remove_file(&paths.reset_credits);
            self.cleanup_legacy_unkeyed_caches();
            return json_obj! {
                "ok" => true,
                "message" => "Usage reset claimed.",
            };
        }

        let res_json = res.json();
        let detail = res_json
            .as_ref()
            .and_then(|j| {
                j.get("detail")
                    .and_then(|d| d.get_str("message"))
                    .or_else(|| j.get_str("detail"))
                    .or_else(|| j.get("error").and_then(|e| e.get_str("message")))
                    .or_else(|| j.get_str("message"))
            })
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let msg = match detail {
            Some(d) => d.to_string(),
            None => {
                let status_label = if res.status > 0 {
                    res.status.to_string()
                } else {
                    "network".to_string()
                };
                format!("Could not claim directly (HTTP {}).", status_label)
            }
        };

        json_obj! {
            "ok" => false,
            "status" => res.status as i64,
            "error" => msg,
            "fallbackUrl" => CODEX_USAGE_URL,
        }
    }
}

pub fn extract_account_hints(
    cards: &[Json],
    now: i64,
) -> Vec<crate::core::activity_tracker::CodexAccountHint> {
    let mut out = Vec::new();
    for card in cards {
        let Some(ak) = card
            .get_str("accountKey")
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let mut reset_at_sec: Option<i64> = None;
        let mut exhausted = false;
        if let Some(sections) = card.get("sections").and_then(Json::as_array) {
            for sec in sections {
                let Some(buckets) = sec.get("buckets").and_then(Json::as_array) else {
                    continue;
                };
                for b in buckets {
                    let id = b.get_str("id").unwrap_or("");
                    let ws = b.get_f64("windowSeconds");
                    let reset_ms = b.get("resetAt").and_then(to_timestamp_ms_json);
                    let is_primary = id == "codex-primary"
                        || ws.is_some_and(|s| (17400.0..=18600.0).contains(&s));
                    if is_primary && reset_at_sec.is_none() {
                        if let Some(ms) = reset_ms.filter(|&t| t > now) {
                            reset_at_sec = Some(ms / 1000);
                        }
                    }
                    let unexpired = reset_ms.map_or(true, |t| t > now);
                    if unexpired {
                        let rem_zero = b
                            .get_f64("remainingPct")
                            .is_some_and(|v| v.is_finite() && (v <= 0.0 || v.round() <= 0.0));
                        let used_full = b
                            .get_f64("usedPct")
                            .is_some_and(|v| v.is_finite() && v >= 100.0);
                        let blocked = b
                            .get_str("blockedBy")
                            .is_some_and(|s| !s.trim().is_empty());
                        let weekly_paused = b.get_bool("weeklyPaused") == Some(true);
                        if rem_zero || used_full || blocked || weekly_paused {
                            exhausted = true;
                        }
                    }
                }
            }
        }
        out.push(crate::core::activity_tracker::CodexAccountHint {
            account_key: ak.to_ascii_lowercase(),
            reset_at_sec,
            exhausted,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::parse_date_ms;

    #[test]
    fn codex_dynamic_window_labels_reset_credits_and_no_null_secondary() {
        let now = parse_date_ms("2026-12-10T00:00:00Z").unwrap();
        let data = json_obj! {
            "plan_type" => "go",
            "rate_limit" => json_obj! {
                "allowed" => true,
                "limit_reached" => false,
                "primary_window" => json_obj! {
                    "used_percent" => 51,
                    "limit_window_seconds" => 2_592_000,
                    "reset_after_seconds" => 1_943_997,
                    "reset_at" => 1_798_066_290,
                },
                "secondary_window" => Json::Null,
            },
            "rate_limit_reset_credits" => json_obj! {
                "available_count" => 1,
                "applicable_available_count" => 0,
            },
        };

        let payload = CodexProvider::normalize(&data, None, None, &Json::object(), now).unwrap();
        assert_eq!(payload.get_str("plan"), Some("Go"));
        assert_eq!(payload.get_bool("supportsPing"), Some(true));
        assert_eq!(payload.get_bool("hasPersistentSession"), Some(false));
        assert!(payload.get("sessionAuthError").unwrap().is_null());
        let buckets = payload.get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(buckets.len(), 1);
        assert_eq!(buckets[0].get_str("label"), Some("Monthly Limit"));
        assert_eq!(buckets[0].get_f64("remainingPct"), Some(49.0));
        assert_eq!(buckets[0].get_f64("usedPct"), Some(51.0));

        let rc = payload.get("resetCredits").unwrap();
        assert_eq!(rc.get_i64("available"), Some(1));
        assert_eq!(rc.get_i64("applicable"), Some(0));
        assert_eq!(rc.get_str("claimUrl"), Some(CODEX_USAGE_URL));

        // Multiple reset credits: picks soonest unexpired expiry and drops already-expired credits
        let multi_data = json_obj! {
            "plan_type" => "plus",
            "rate_limit" => json_obj! {
                "primary_window" => json_obj! {
                    "used_percent" => 10,
                    "limit_window_seconds" => 18_000,
                    "reset_at" => 1_798_066_290,
                },
            },
            "rate_limit_reset_credits" => json_obj! {
                "available_count" => 2,
                "applicable_available_count" => 1,
            },
        };
        let multi_rc = json_obj! {
            "credits" => vec![
                json_obj! {
                    "id" => "c-old",
                    "status" => "available",
                    "expires_at" => "2026-12-09T00:00:00Z",
                    "title" => "Expired",
                },
                json_obj! {
                    "id" => "c-later",
                    "status" => "available",
                    "expires_at" => "2026-12-26T00:00:00Z",
                    "title" => "Later",
                },
                json_obj! {
                    "id" => "c-soon",
                    "status" => "available",
                    "expires_at" => "2026-12-10T18:00:00Z",
                    "title" => "Soonest",
                },
            ],
        };
        let multi =
            CodexProvider::normalize(&multi_data, Some(&multi_rc), None, &Json::object(), now)
                .unwrap();
        let multi_rc_out = multi.get("resetCredits").unwrap();
        assert_eq!(multi_rc_out.get_str("creditId"), Some("c-soon"));
        assert_eq!(
            multi_rc_out.get_str("expiresAt"),
            Some("2026-12-10T18:00:00.000Z")
        );
    }

    #[test]
    fn codex_never_resurrects_stale_reset_credits_and_infers_cancellation() {
        let now = parse_date_ms("2026-12-13T12:00:00Z").unwrap();
        let data = json_obj! {
            "email" => "acct-b@example.com",
            "account_id" => "acct-b",
            "plan_type" => "plus",
            "rate_limit" => json_obj! {
                "primary_window" => json_obj! {
                    "used_percent" => 12,
                    "limit_window_seconds" => 18_000,
                    "reset_after_seconds" => 12_000,
                },
            },
            "rate_limit_reset_credits" => json_obj! {
                "available_count" => 0,
                "applicable_available_count" => 0,
            },
        };
        let stale_rc = json_obj! {
            "credits" => vec![json_obj! {
                "id" => "stale-credit-from-acct-a",
                "status" => "available",
                "expires_at" => "2026-12-26T00:00:00Z",
                "title" => "Full reset",
            }],
        };
        let sub = json_obj! {
            "entitlement" => json_obj! {
                "has_active_subscription" => true,
                "renews_at" => "2027-01-10T15:59:53+00:00",
                "cancels_at" => Json::Null,
                "billing_period" => "monthly",
                "discount" => json_obj! {
                    "cancellation_policy" => "term_end",
                },
            },
        };

        let card =
            CodexProvider::normalize(&data, Some(&stale_rc), Some(&sub), &Json::object(), now)
                .unwrap();
        assert!(card.get("resetCredits").unwrap().is_null());
        assert_eq!(card.get_str("accountLabel"), Some("acct-b"));

        let parsed_sub = card.get("subscription").unwrap();
        assert_eq!(parsed_sub.get_str("status"), Some("canceling"));
        assert_eq!(parsed_sub.get_bool("willRenew"), Some(false));
        assert_eq!(
            parsed_sub.get_str("endsAt"),
            Some("2027-01-10T15:59:53.000Z")
        );
    }

    #[test]
    fn codex_parses_canceling_and_delinquent_subscriptions_and_extra_buckets() {
        let now = parse_date_ms("2026-12-09T22:00:00Z").unwrap();

        let canceling_sub = json_obj! {
            "plan_type" => "go",
            "is_active" => true,
            "active_start" => "2026-11-23T22:51:23Z",
            "active_until" => "2026-12-23T22:51:23Z",
            "billing_period" => "monthly",
            "will_renew" => false,
            "is_delinquent" => false,
            "entitlement" => json_obj! {
                "has_active_subscription" => true,
                "renews_at" => "2026-12-23T22:51:23+00:00",
            },
        };
        let parsed_cancel =
            CodexProvider::parse_subscription(&json_obj! { "plan_type" => "go" }, Some(&canceling_sub), now)
                .unwrap();
        assert_eq!(parsed_cancel.get_str("status"), Some("canceling"));
        assert_eq!(parsed_cancel.get_bool("willRenew"), Some(false));

        let delinquent_sub = json_obj! {
            "is_active" => true,
            "is_delinquent" => true,
            "grace_period_end_timestamp" => "2026-12-12T00:00:00Z",
        };
        let parsed_delinq = CodexProvider::parse_subscription(
            &json_obj! { "plan_type" => "plus" },
            Some(&delinquent_sub),
            now,
        )
        .unwrap();
        assert_eq!(parsed_delinq.get_str("status"), Some("past_due"));
        assert_eq!(
            parsed_delinq.get_str("gracePeriodEnd"),
            Some("2026-12-12T00:00:00.000Z")
        );

        // Full bucket coverage: primary, secondary, code_review, additional, credits
        let rich = json_obj! {
            "plan_type" => "pro",
            "rate_limit" => json_obj! {
                "limit_reached" => true,
                "primary_window" => json_obj! { "used_percent" => 100, "limit_window_seconds" => 18_000 },
                "secondary_window" => json_obj! { "used_percent" => 40, "limit_window_seconds" => 604_800 },
            },
            "code_review_rate_limit" => json_obj! {
                "primary_window" => json_obj! { "used_percent" => 25, "limit_window_seconds" => 604_800 },
            },
            "additional_rate_limits" => vec![json_obj! {
                "limit_name" => "Codex Spark",
                "rate_limit" => json_obj! {
                    "primary_window" => json_obj! { "used_percent" => 15, "limit_window_seconds" => 18_000 },
                },
            }],
            "credits" => json_obj! {
                "has_credits" => true,
                "unlimited" => false,
                "balance" => 42.5,
                "overage_limit_reached" => false,
            },
        };
        let rich_card = CodexProvider::normalize(&rich, None, None, &Json::object(), now).unwrap();
        let buckets = rich_card.get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(buckets.len(), 5);
        assert_eq!(buckets[0].get_str("id"), Some("codex-primary"));
        assert_eq!(buckets[0].get_str("blockedBy"), Some("Limit reached"));
        assert_eq!(buckets[1].get_str("id"), Some("codex-secondary"));
        assert_eq!(buckets[1].get_str("label"), Some("Weekly Limit"));
        assert_eq!(buckets[2].get_str("id"), Some("codex-review"));
        assert_eq!(buckets[2].get_str("label"), Some("Code Review"));
        assert_eq!(buckets[3].get_str("id"), Some("codex-extra-codex-spark"));
        assert_eq!(buckets[4].get_str("id"), Some("codex-credits"));
        assert_eq!(buckets[4].get_str("detail"), Some("Balance: 42.5"));
    }

    #[test]
    fn codex_discovers_auth_files_and_t3_settings() {
        let tmp = std::env::temp_dir().join(format!("luw-codex-disc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let codex_dir = tmp.join(".codex");
        let t3_custom = tmp.join("t3-custom-codex");
        let t3_userdata = tmp.join(".t3").join("userdata");
        fs::create_dir_all(&codex_dir).unwrap();
        fs::create_dir_all(&t3_custom).unwrap();
        fs::create_dir_all(&t3_userdata).unwrap();

        let auth_a = json_obj! {
            "tokens" => json_obj! {
                "access_token" => "tok-a-secret",
                "account_id" => "acct-a",
            },
        };
        write_json_safe(&codex_dir.join("auth.json"), &auth_a);

        let auth_b = json_obj! {
            "tokens" => json_obj! {
                "access_token" => "tok-b-secret",
                "account_id" => "acct-b",
            },
        };
        write_json_safe(&t3_custom.join("auth.json"), &auth_b);

        let settings = json_obj! {
            "providerInstances" => json_obj! {
                "codex-work" => json_obj! {
                    "driver" => "codex",
                    "enabled" => true,
                    "displayName" => "Work",
                    "environment" => vec![json_obj! {
                        "name" => "CODEX_HOME",
                        "value" => t3_custom.to_string_lossy().into_owned(),
                    }],
                },
            },
        };
        write_json_safe(&t3_userdata.join("settings.json"), &settings);

        let parsed = parse_codex_auth_file(&codex_dir.join("auth.json"), "Codex CLI").unwrap();
        assert_eq!(parsed.account_id.as_deref(), Some("acct-a"));
        assert_eq!(parsed.account_key, "acct-a");
        assert_eq!(parsed.token, "tok-a-secret");

        let cache_dir = tmp.join("cache");
        let mut reg = AccountRegistry::new(cache_dir.clone(), None);
        reg.upsert(
            "codex",
            "acct-c",
            json_obj! {
                "token" => "tok-c-remembered",
                "accountId" => "acct-c",
                "email" => "c@example.com",
                "sourceLabel" => "Saved",
            },
            1_700_000_000_000,
        );
        reg.upsert(
            "codex",
            "acct-b",
            json_obj! {
                "email" => "b@example.com",
                "sourceLabel" => "T3 · Work",
            },
            1_700_000_000_000,
        );
        reg.rename("codex", "acct-b", "Work T3");

        let prov = CodexProvider::new(cache_dir.clone(), Some(tmp.clone()), None, Vec::new());
        let discovered = prov.discover_credentials(&mut reg);
        let a = discovered.iter().find(|c| c.account_key == "acct-a").unwrap();
        let b = discovered.iter().find(|c| c.account_key == "acct-b").unwrap();
        let c = discovered.iter().find(|c| c.account_key == "acct-c").unwrap();
        assert!(a.is_active_account);
        assert!(b.is_active_account);
        assert_eq!(b.alias, "Work T3");
        assert_eq!(b.source_label, "T3 · Work");
        assert!(!c.is_active_account);

        // Dismissing acct-a hides it from discovery
        reg.dismiss("codex", "acct-a");
        let after_dismiss = prov.discover_credentials(&mut reg);
        assert!(!after_dismiss.iter().any(|x| x.account_key == "acct-a"));

        // Legacy unkeyed reset credits cleanup
        write_json_safe(&prov.reset_credits_cache_path, &json_obj! { "stale" => true });
        assert!(prov.reset_credits_cache_path.exists());
        prov.cleanup_legacy_unkeyed_caches();
        assert!(!prov.reset_credits_cache_path.exists());

        let _ = fs::remove_dir_all(&tmp);
    }

    struct MockStorage;
    impl crate::core::account_registry::TokenStorage for MockStorage {
        fn is_available(&self) -> bool {
            true
        }
        fn encrypt(&self, plaintext: &str) -> Option<Vec<u8>> {
            Some(plaintext.as_bytes().iter().map(|b| b ^ 0x5A).collect())
        }
        fn decrypt(&self, ciphertext: &[u8]) -> Option<String> {
            let plain: Vec<u8> = ciphertext.iter().map(|b| b ^ 0x5A).collect();
            String::from_utf8(plain).ok()
        }
    }

    fn make_test_jwt(payload: &Json) -> String {
        let hdr = account_auth::base64url_encode(b"{\"alg\":\"RS256\",\"typ\":\"JWT\"}");
        let body = account_auth::base64url_encode(payload.to_string_compact().as_bytes());
        format!("{}.{}.sig", hdr, body)
    }

    #[test]
    fn codex_discovers_orca_t3_shadow_and_harvests_into_session_vault() {
        let tmp = std::env::temp_dir().join(format!(
            "luw-codex-orca-vault-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);

        let orca_acct1 = user_config_root(Some(&tmp))
            .join("orca")
            .join("codex-accounts")
            .join("uuid-1111")
            .join("home");
        let t3_shadow = tmp
            .join(".t3")
            .join("userdata")
            .join("providers")
            .join("codex")
            .join("inst-1")
            .join("shadow");
        fs::create_dir_all(&orca_acct1).unwrap();
        fs::create_dir_all(&t3_shadow).unwrap();

        let future_exp = (now_ms() / 1000) + 7200;
        let orca_access = make_test_jwt(&json_obj! {
            "email" => "orca1@example.com",
            "exp" => future_exp,
        });
        let orca_id = make_test_jwt(&json_obj! {
            "email" => "orca1@example.com",
            "name" => "Orca One",
        });
        let orca_auth = json_obj! {
            "auth_mode" => "chatgpt",
            "tokens" => json_obj! {
                "access_token" => orca_access.clone(),
                "refresh_token" => "rt-orca-1",
                "id_token" => orca_id.clone(),
                "account_id" => "acct-orca-1",
                "oauth_provenance" => json_obj! {
                    "issuer" => "https://auth.openai.com",
                    "client_id" => "app_custom_client",
                },
            },
            "last_refresh" => "2026-12-10T00:00:00Z",
        };
        write_json_safe(&orca_acct1.join("auth.json"), &orca_auth);

        let shadow_access = make_test_jwt(&json_obj! {
            "email" => "shadow@example.com",
            "exp" => future_exp,
        });
        let shadow_auth = json_obj! {
            "tokens" => json_obj! {
                "access_token" => shadow_access,
                "refresh_token" => "rt-shadow-1",
                "account_id" => "acct-shadow-1",
            },
        };
        write_json_safe(&t3_shadow.join("auth.json"), &shadow_auth);

        let cache_dir = tmp.join("cache");
        let vault = SessionVault::new(cache_dir.clone(), Box::new(MockStorage));
        let mut reg = AccountRegistry::new(cache_dir.clone(), None);
        let prov = CodexProvider::new(cache_dir, Some(tmp.clone()), None, Vec::new());

        // Harvest into vault
        prov.harvest_local_sessions(&vault);
        let orca_rec = vault.get("codex", "acct-orca-1").expect("orca harvested");
        assert_eq!(orca_rec.meta.source_label, "Orca");
        assert_eq!(orca_rec.meta.source_kind, CredentialSourceKind::ExternalProfile);
        assert_eq!(orca_rec.meta.email.as_deref(), Some("orca1@example.com"));
        assert_eq!(orca_rec.secret.refresh_token.as_deref(), Some("rt-orca-1"));
        assert_eq!(orca_rec.secret.id_token.as_deref(), Some(orca_id.as_str()));
        assert_eq!(orca_rec.secret.client_id.as_deref(), Some("app_custom_client"));
        assert_eq!(
            orca_rec.secret.token_uri.as_deref(),
            Some("https://auth.openai.com/oauth/token")
        );
        assert_eq!(orca_rec.secret.expires_at, Some(future_exp * 1000));

        let shadow_rec = vault
            .get("codex", "acct-shadow-1")
            .expect("t3 shadow harvested");
        assert_eq!(shadow_rec.meta.source_label, "T3 Code");
        assert_eq!(shadow_rec.meta.source_kind, CredentialSourceKind::ExternalProfile);

        // Remove local Orca file to simulate user logout/switch — vaulted session stays discovered!
        let _ = fs::remove_file(orca_acct1.join("auth.json"));
        let discovered = prov.discover_credentials_with_vault(&mut reg, Some(&vault));
        let orca_cred = discovered
            .iter()
            .find(|c| c.account_key == "acct-orca-1")
            .expect("vaulted orca account stays live after local logout");
        assert!(!orca_cred.is_active_account);
        assert!(orca_cred.has_persistent_session);
        assert_eq!(orca_cred.refresh_token.as_deref(), Some("rt-orca-1"));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn unstarted_idle_five_hour_window_clears_phantom_reset_at() {
        let now = 1798500000000i64;
        let idle = json_obj! {
            "used_percent" => 0,
            "limit_window_seconds" => 18000,
            "reset_after_seconds" => 18000,
            "reset_at" => (now / 1000) + 18000,
        };
        let b_idle = CodexProvider::build_window_bucket("codex-primary", &idle, Some("5h Window"), now)
            .expect("idle bucket");
        assert_eq!(b_idle.get_f64("remainingPct"), Some(100.0));
        assert!(
            b_idle.get("resetAt").is_none_or(Json::is_null),
            "unstarted 100% 5h 00m window should not carry a phantom resetAt"
        );

        let started = json_obj! {
            "used_percent" => 1,
            "limit_window_seconds" => 18000,
            "reset_after_seconds" => 17982,
            "reset_at" => (now / 1000) + 17982,
        };
        let b_started = CodexProvider::build_window_bucket("codex-primary", &started, Some("5h Window"), now)
            .expect("started bucket");
        assert_eq!(b_started.get_f64("remainingPct"), Some(99.0));
        assert!(b_started.get_str("resetAt").is_some(), "active window preserves resetAt");
    }
}
