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
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::core::account_auth::{
    ensure_fresh_token, is_token_expiring, parse_antigravity_oauth_json,
    writeback_auth_file_if_matching,
};
use crate::core::account_registry::AccountRegistry;
use crate::core::providers::DiscoveredLocalAccount;
use crate::core::session_vault::{
    CredentialSourceKind, SessionMeta, SessionRecord, SessionSecret, SessionVault,
};
use crate::json::Json;
use crate::json_obj;
use crate::time::{now_ms, to_iso_string_json, to_timestamp_ms_json, to_timestamp_ms_str};
use crate::utils::{
    clamp_pct, format_account_handle, format_int_commas, make_account_card_id,
    percent_encode_component, read_json_safe, short_hash, slugify, write_json_safe,
};
use crate::platform::crypto::read_os_generic_secret;
use crate::platform::http::json_request;
use crate::platform::paths::{user_config_root, user_local_data_root};
use crate::platform::process::{
    find_processes_matching, get_listening_tcp_port_pids, is_pid_alive, run_hidden_cmd,
    spawn_hidden_command, JobProcessGuard,
};

const T3_OAUTH_CACHE_MS: i64 = 45 * 1000;
const LOAD_ASSIST_CACHE_MS: i64 = 45 * 60 * 1000;
const CLI_WEEKLY_CACHE_MS: i64 = 20 * 60 * 1000;
const CLI_FAIL_BACKOFF_MS: [i64; 3] = [5 * 60 * 1000, 15 * 60 * 1000, 60 * 60 * 1000];
const HEADLESS_COOLDOWN_MS: i64 = 15 * 60 * 1000;
const CRED_CACHE_MS: i64 = 30 * 1000;
const CLOUDCODE_HOST: &str = "daily-cloudcode-pa.googleapis.com";
const RPC_SUMMARY_PATH: &str =
    "/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary";
const RPC_USER_STATUS_PATH: &str =
    "/exa.language_server_pb.LanguageServerService/GetUserStatus";

#[derive(Clone, Debug)]
struct CachedLoadAssist {
    fetched_at: i64,
    tier: LoadAssistTier,
    project: String,
}

#[derive(Clone, Debug)]
struct CachedCliWeekly {
    checked_at: i64,
    bucket: Option<Json>,
    failures: u32,
    backoff_until: i64,
}

#[derive(Clone, Debug)]
struct CachedUnifiedCred {
    fetched_at: i64,
    account: Option<T3Account>,
}

static LOAD_ASSIST_CACHE: OnceLock<Mutex<HashMap<String, CachedLoadAssist>>> = OnceLock::new();
static CLI_WEEKLY_CACHE: OnceLock<Mutex<HashMap<String, CachedCliWeekly>>> = OnceLock::new();
static CLI_FETCH_BACKOFF: OnceLock<Mutex<HashMap<String, (u32, i64)>>> = OnceLock::new();
static UNIFIED_CRED_CACHE: OnceLock<Mutex<Option<CachedUnifiedCred>>> = OnceLock::new();
static LAST_HEADLESS_ATTEMPT_MS: AtomicI64 = AtomicI64::new(0);
static PRUNED_STALE_HUBS: OnceLock<()> = OnceLock::new();

pub(crate) fn parse_hub_filename_port(name: &str) -> Option<u16> {
    let inner = name.strip_prefix("hub_")?.strip_suffix(".json")?;
    if inner.is_empty() || !inner.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    inner.parse::<u16>().ok().filter(|&p| p > 0)
}

pub(crate) fn hub_port_might_be_listening(port: u16, listening: &HashMap<u16, Vec<u32>>) -> bool {
    listening.contains_key(&port)
        || (port > 1 && listening.contains_key(&(port - 1)))
        || (port > 2 && listening.contains_key(&(port - 2)))
}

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
    refresh_token: Option<String>,
    exp_ms: i64,
    client_id: Option<String>,
    client_secret: Option<String>,
    source_path: Option<PathBuf>,
    source_kind: CredentialSourceKind,
    source_label: String,
}

impl T3Account {
    fn from_session_record(
        rec: SessionRecord,
        profiles: Vec<String>,
    ) -> Self {
        let exp_ms = rec.secret.expires_at.or(rec.meta.expires_at).unwrap_or(0);
        Self {
            email: rec.meta.account_key,
            profiles,
            access_token: rec.secret.access_token,
            refresh_token: rec.secret.refresh_token,
            exp_ms,
            client_id: rec.secret.client_id,
            client_secret: rec.secret.client_secret,
            source_path: rec.meta.source_path,
            source_kind: rec.meta.source_kind,
            source_label: rec.meta.source_label,
        }
    }

    fn to_session_record(&self, now: i64) -> SessionRecord {
        let expires_at = (self.exp_ms > 0).then_some(self.exp_ms);
        let has_refresh_token = self
            .refresh_token
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        SessionRecord {
            meta: SessionMeta {
                provider_type: "antigravity".to_string(),
                account_key: self.email.clone(),
                email: Some(self.email.clone()),
                name: None,
                source_kind: self.source_kind,
                source_path: self.source_path.clone(),
                source_label: self.source_label.clone(),
                has_refresh_token,
                expires_at,
                updated_at: now,
                last_refresh_at: None,
                auth_error: None,
                last_ping: None,
            },
            secret: SessionSecret {
                access_token: self.access_token.clone(),
                refresh_token: self.refresh_token.clone(),
                id_token: None,
                expires_at,
                refresh_expires_at: None,
                client_id: self.client_id.clone(),
                client_secret: self.client_secret.clone(),
                token_uri: None,
                account_id: None,
                organization_id: None,
                project_id: None,
                scopes: Vec::new(),
                subscription_type: None,
                raw_extra: None,
            },
        }
    }
}

#[derive(Clone, Debug)]
enum DirectOAuthOutcome {
    Hit(FetchHit),
    Unauthorized,
    None,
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
    status_detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LoadAssistTier {
    pub plan_name: String,
    pub tier_id: String,
    pub is_paid: bool,
    pub eligible: bool,
    pub status_detail: Option<String>,
}

const MAX_FIVE_HOUR_RESET_AHEAD_MS: i64 = 12 * 3600 * 1000;

fn is_third_party_model_text(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.contains("claude") || lower.contains("gpt") || lower.contains("openai")
}

fn is_gemini_model_text(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    if is_third_party_model_text(&lower) {
        return false;
    }
    lower.contains("gemini")
        || lower.contains("neon")
        || lower.contains("carbon")
        || lower.contains("hydrogen")
        || lower.contains("orchestrator")
}

fn is_gemini_group_name(s: &str) -> bool {
    contains_ascii_ci(s, "gemini")
}

fn is_5h_bucket(b: &Json) -> bool {
    let bid = b.get_str("bucketId").or_else(|| b.get_str("id")).unwrap_or("");
    let disp = b
        .get_str("displayName")
        .or_else(|| b.get_str("name"))
        .unwrap_or("");
    let win = b.get_str("window").unwrap_or("");
    contains_ascii_ci(bid, "5h") || contains_five_hour(disp) || win.eq_ignore_ascii_case("5h")
}

fn is_weekly_bucket(b: &Json) -> bool {
    let bid = b.get_str("bucketId").or_else(|| b.get_str("id")).unwrap_or("");
    let disp = b
        .get_str("displayName")
        .or_else(|| b.get_str("name"))
        .unwrap_or("");
    let win = b.get_str("window").unwrap_or("");
    contains_ascii_ci(bid, "weekly")
        || contains_ascii_ci(bid, "week")
        || contains_ascii_ci(disp, "weekly")
        || win.eq_ignore_ascii_case("weekly")
}

pub(crate) fn classify_load_code_assist_tier(load_json: &Json) -> LoadAssistTier {
    let paid_tier = load_json.get("paidTier").filter(|v| v.is_object());
    let cur_tier = load_json.get("currentTier").filter(|v| v.is_object());
    let project = non_empty_str(load_json.get_str("cloudaicompanionProject"));
    let ineligible_first = load_json
        .get("ineligibleTiers")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .filter(|v| v.is_object());

    if let Some(pt) = paid_tier {
        let raw_name = pt.get_str("name").unwrap_or("").trim();
        let tier_id = pt.get_str("id").unwrap_or("").trim().to_string();
        let plan_name = if contains_ascii_ci(raw_name, "ultra")
            || contains_ascii_ci(&tier_id, "ultra")
        {
            "Ultra".to_string()
        } else if contains_ascii_ci(raw_name, "pro") || contains_ascii_ci(&tier_id, "pro") {
            "Pro".to_string()
        } else if contains_word_free(raw_name) || contains_ascii_ci(&tier_id, "free") {
            "Free".to_string()
        } else if !raw_name.is_empty() {
            raw_name.to_string()
        } else {
            "Paid".to_string()
        };
        let is_paid = !plan_name.eq_ignore_ascii_case("Free");
        return LoadAssistTier {
            plan_name,
            tier_id,
            is_paid,
            eligible: true,
            status_detail: None,
        };
    }

    if let Some(ct) = cur_tier {
        let raw_name = ct.get_str("name").unwrap_or("").trim();
        let tier_id = ct.get_str("id").unwrap_or("").trim().to_string();
        let plan_name = if contains_ascii_ci(raw_name, "ultra")
            || contains_ascii_ci(&tier_id, "ultra")
        {
            "Ultra".to_string()
        } else if contains_ascii_ci(raw_name, "pro") || contains_ascii_ci(&tier_id, "pro") {
            "Pro".to_string()
        } else if contains_word_free(raw_name) || contains_ascii_ci(&tier_id, "free") {
            "Free".to_string()
        } else if contains_ascii_ci(&tier_id, "enterprise")
            || contains_ascii_ci(raw_name, "enterprise")
        {
            "Enterprise".to_string()
        } else if contains_ascii_ci(&tier_id, "team") || contains_ascii_ci(raw_name, "team") {
            "Team".to_string()
        } else if contains_ascii_ci(&tier_id, "standard")
            || contains_ascii_ci(raw_name, "standard")
        {
            "Standard".to_string()
        } else if !raw_name.is_empty() && !raw_name.eq_ignore_ascii_case("antigravity") {
            raw_name.to_string()
        } else {
            "Free".to_string()
        };
        let is_paid = !plan_name.eq_ignore_ascii_case("Free");
        return LoadAssistTier {
            plan_name,
            tier_id,
            is_paid,
            eligible: true,
            status_detail: None,
        };
    }

    // Neither paidTier nor currentTier is active: never fabricate "Pro".
    let tier_id = ineligible_first
        .and_then(|t| t.get_str("tierId"))
        .unwrap_or("")
        .trim()
        .to_string();

    if ineligible_first.is_some() || project.is_none() {
        let detail = if let Some(inel) = ineligible_first {
            if let Some(msg) = non_empty_str(inel.get_str("validationErrorMessage")) {
                format!("Free plan · {}", msg.trim_end_matches('.'))
            } else if inel.get_str("reasonCode") == Some("VALIDATION_REQUIRED") {
                "Free plan · Verify your account to continue".to_string()
            } else {
                // An excluded tier says nothing about the active subscription.
                // Still query quota, including zero remaining at a weekly reset.
                return LoadAssistTier {
                    plan_name: "Unknown".to_string(),
                    tier_id: String::new(),
                    is_paid: false,
                    eligible: true,
                    status_detail: None,
                };
            }
        } else {
            "Free plan · no active usage quota".to_string()
        };
        return LoadAssistTier {
            plan_name: "Free".to_string(),
            tier_id,
            is_paid: false,
            eligible: false,
            status_detail: Some(detail),
        };
    }

    LoadAssistTier {
        plan_name: "Free".to_string(),
        tier_id,
        is_paid: false,
        eligible: true,
        status_detail: None,
    }
}

pub(crate) fn assemble_t3_oauth_groups(
    models_json: Option<&Json>,
    summary_json: Option<&Json>,
    quota_json: Option<&Json>,
    now: i64,
) -> Vec<Json> {
    let mut groups: Vec<Json> = Vec::new();

    // Check retrieveUserQuota buckets for any Gemini weekly entry
    let gemini_quota_weekly = quota_json
        .and_then(|j| j.get("buckets"))
        .and_then(|b| b.as_array())
        .and_then(|buckets| {
            buckets.iter().find(|b| {
                let model_bucket = format!(
                    "{} {}",
                    b.get_str("modelId").unwrap_or(""),
                    b.get_str("bucketId").unwrap_or("")
                );
                let window_id = format!(
                    "{} {} {}",
                    b.get_str("tokenType").unwrap_or(""),
                    b.get_str("window").unwrap_or(""),
                    b.get_str("bucketId").unwrap_or("")
                )
                .to_ascii_lowercase();
                is_gemini_model_text(&model_bucket)
                    && (window_id.contains("week") || window_id.contains("7d"))
                    && b.get_f64("remainingFraction").is_some()
            })
        });

    let mut third_party_disabled = false;

    // 1. Gemini Models group from fetchAvailableModels
    if let Some(models_obj) = models_json
        .and_then(|j| j.get("models"))
        .and_then(|m| m.as_object())
    {
        let mut saw_3p_model = false;
        let mut saw_enabled_3p_model = false;
        for (id, m) in models_obj {
            let label = m
                .get_str("displayName")
                .or_else(|| m.get_str("label"))
                .unwrap_or("");
            let ident = format!("{} {}", id, label);
            if is_third_party_model_text(&ident) {
                saw_3p_model = true;
                if !id.to_ascii_lowercase().ends_with("-disabled")
                    && m.get("quotaInfo")
                        .and_then(|qi| qi.get_f64("remainingFraction"))
                        .is_some()
                {
                    saw_enabled_3p_model = true;
                }
            }
        }
        if saw_3p_model && !saw_enabled_3p_model {
            third_party_disabled = true;
        }

        let mut gemini_entries: Vec<(f64, &Json)> = models_obj
            .iter()
            .filter_map(|(id, m)| {
                let label = m
                    .get_str("displayName")
                    .or_else(|| m.get_str("label"))
                    .unwrap_or("");
                let ident = format!("{} {}", id, label);
                if !is_gemini_model_text(&ident) {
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
            // Select the most restrictive model within each window independently.
            let has_short_reset = gemini_entries.iter().any(|(_, v)| {
                v.get("resetTime")
                    .and_then(to_timestamp_ms_json)
                    .is_some_and(|t| t - now <= MAX_FIVE_HOUR_RESET_AHEAD_MS)
            });
            let mut gemini_buckets = Vec::new();
            for weekly in [false, true] {
                let entry = gemini_entries.iter().find(|(_, info)| {
                    let reset = info.get("resetTime").and_then(to_timestamp_ms_json);
                    let long = reset.is_some_and(|t| t - now > MAX_FIVE_HOUR_RESET_AHEAD_MS);
                    long == weekly && (weekly || reset.is_some() || !has_short_reset)
                });
                let quota = if weekly { gemini_quota_weekly } else { None };
                if let Some(info) = quota.or_else(|| entry.map(|(_, info)| *info)) {
                    gemini_buckets.push(json_obj! {
                        "bucketId" => if weekly { "gemini-weekly" } else { "gemini-5h" },
                        "displayName" => if weekly { "Weekly Limit Remaining" } else { "Five Hour Limit Remaining" },
                        "remainingFraction" => info.get_f64("remainingFraction"),
                        "resetTime" => info.get("resetTime").cloned().unwrap_or(Json::Null),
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
            if third_party_disabled
                && (contains_ascii_ci(g_name, "claude") || contains_ascii_ci(g_name, "gpt"))
                && g_buckets.iter().all(|b| {
                    b.get("resetTime").and_then(to_iso_string_json).is_none()
                        && b.get_f64("remainingFraction")
                            .map_or(true, |f| (f - 1.0).abs() < 1e-6)
                })
            {
                continue;
            }
            if let Some(existing) = groups.iter_mut().find(|x| {
                x.get_str("displayName")
                    .map(|n| {
                        n.eq_ignore_ascii_case(g_name)
                            || (is_gemini_group_name(n) && is_gemini_group_name(g_name))
                    })
                    .unwrap_or(false)
            }) {
                if let Some(ex_buckets) = existing
                    .get_mut("buckets")
                    .and_then(|b| b.as_array_mut())
                {
                    // A partial summary must not erase a window from the other quota source.
                    for bucket in g_buckets {
                        let bid = bucket.get_str("bucketId");
                        let b_is_5h = is_5h_bucket(bucket);
                        let b_is_weekly = is_weekly_bucket(bucket);
                        if let Some(pos) = ex_buckets.iter().position(|b| {
                            b.get_str("bucketId") == bid
                                || (b_is_5h && is_5h_bucket(b))
                                || (b_is_weekly && is_weekly_bucket(b))
                        }) {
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

    groups
}

// A partial summary can contain only Claude/GPT while Gemini is exhausted.
fn restore_gemini_weekly(groups: &mut Vec<Json>, cache: &Json, email: &str, now: i64) {
    let owner = cache.get("user").and_then(|u| u.get("userStatus"))
        .and_then(|s| s.get_str("email"));
    if !owner.is_some_and(|e| e.eq_ignore_ascii_case(email)) {
        return;
    }
    let gemini = |g: &Json| g.get_str("displayName").is_some_and(is_gemini_group_name);
    let Some(old) = cache.get("summary").and_then(|s| s.get("groups"))
        .and_then(|g| g.as_array()).and_then(|gs| gs.iter().find(|g| gemini(g)))
        .and_then(|g| g.get("buckets")).and_then(|b| b.as_array())
        .and_then(|bs| bs.iter().find(|b| is_weekly_bucket(b)
            && b.get_f64("remainingFraction").is_some_and(|v| (0.0..=1.0).contains(&v))
            && b.get("resetTime").and_then(to_timestamp_ms_json)
                .is_some_and(|t| t > now && t - now <= 7 * 86400000)))
    else { return };
    if let Some(group) = groups.iter_mut().find(|g| gemini(g)) {
        if let Some(bs) = group.get_mut("buckets").and_then(|b| b.as_array_mut()) {
            if !bs.iter().any(is_weekly_bucket) {
                bs.push(old.clone());
            }
        }
    } else {
        groups.insert(0, json_obj! {
            "displayName" => "Gemini Models",
            "buckets" => vec![old.clone()],
        });
    }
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

fn parse_cli_login_email(status: &str) -> Option<String> {
    let lower = status.to_ascii_lowercase();
    let needle = "signed in as";
    let pos = lower.find(needle)?;
    let rest = &lower[pos + needle.len()..];
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let token = rest
        .split_whitespace()
        .next()?
        .trim_matches(|c: char| matches!(c, '(' | ')' | '.' | ',' | ';' | ':' | '"' | '\''));
    if token.contains('@') && !token.is_empty() {
        Some(token.to_string())
    } else {
        None
    }
}

fn matches_cli_login(status: &str, email: &str) -> bool {
    let target = email.trim().to_ascii_lowercase();
    if target.is_empty() {
        return false;
    }
    parse_cli_login_email(status).as_deref() == Some(target.as_str())
}

pub(crate) fn convert_agy_cli_usage_to_summary(usage_json: &Json) -> Option<Json> {
    if usage_json.get_str("status") != Some("SUCCESS") {
        return None;
    }
    let command = usage_json.get("command")?;
    if command.get_str("name") != Some("usage") {
        return None;
    }
    let raw_groups = command
        .get("data")
        .and_then(|d| d.get("groups"))
        .and_then(|g| g.as_array())?;
    let mut groups: Vec<Json> = Vec::new();
    for g in raw_groups {
        let Some(raw_buckets) = g.get("buckets").and_then(|b| b.as_array()) else {
            continue;
        };
        if raw_buckets.is_empty() {
            continue;
        }
        let display_name = g
            .get_str("name")
            .or_else(|| g.get_str("displayName"))
            .unwrap_or("");
        let mut buckets: Vec<Json> = Vec::new();
        for b in raw_buckets {
            let Some(rem) = b
                .get_f64("remaining_fraction")
                .or_else(|| b.get_f64("remainingFraction"))
                .filter(|f| f.is_finite() && (0.0..=1.0).contains(f))
            else {
                continue;
            };
            let bucket_id = b
                .get_str("id")
                .or_else(|| b.get_str("bucketId"))
                .unwrap_or("");
            let b_name = b
                .get_str("name")
                .or_else(|| b.get_str("displayName"))
                .unwrap_or("");
            let window = b.get_str("window").unwrap_or("");
            let reset_time = b
                .get("reset_time")
                .or_else(|| b.get("resetTime"))
                .cloned()
                .unwrap_or(Json::Null);
            buckets.push(json_obj! {
                "bucketId" => bucket_id,
                "displayName" => b_name,
                "window" => window,
                "remainingFraction" => rem,
                "resetTime" => reset_time,
            });
        }
        if !buckets.is_empty() {
            groups.push(json_obj! {
                "displayName" => display_name,
                "buckets" => buckets,
            });
        }
    }
    if groups.is_empty() {
        return None;
    }
    Some(json_obj! { "groups" => groups })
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
                .and_then(|secs| {
                    secs.iter().find(|s| {
                        s.get_str("id")
                            .map(|id| contains_ascii_ci(id, "gemini"))
                            .unwrap_or(false)
                    })
                })
                .and_then(|s| s.get("buckets"))
                .and_then(|b| b.as_array())
                .and_then(|bks| {
                    bks.iter().find(|b| {
                        b.get_str("id")
                            .map(|id| contains_ascii_ci(id, "weekly"))
                            .unwrap_or(false)
                    })
                });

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
                            if let Some(sec) = secs.iter_mut().find(|s| {
                                s.get_str("id")
                                    .map(|id| contains_ascii_ci(id, "gemini"))
                                    .unwrap_or(false)
                            }) {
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

    if source != "t3_oauth_cache" && source != "agy_cli_cache" {
        if let Some(secs) = card.get_mut("sections").and_then(|s| s.as_array_mut()) {
            if let Some(sec) = secs.iter_mut().find(|s| {
                s.get_str("id")
                    .map(|id| contains_ascii_ci(id, "gemini"))
                    .unwrap_or(false)
            }) {
                if let Some(bks) = sec.get_mut("buckets").and_then(|b| b.as_array_mut()) {
                    if let Some(weekly) = bks.iter_mut().find(|b| {
                        b.get_str("id")
                            .map(|id| contains_ascii_ci(id, "weekly"))
                            .unwrap_or(false)
                    }) {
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
    custom_home: bool,
}

impl AntigravityProvider {
    pub fn new(cache_dir: PathBuf, home_dir: Option<PathBuf>) -> Self {
        let custom_home = home_dir.is_some();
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
            custom_home,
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
        let now = now_ms();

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
                let mtime_ms = fs::metadata(&tf)
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64)
                    .filter(|&t| t > 0)
                    .unwrap_or(now);
                let Some(rec) = parse_antigravity_oauth_json(
                    &parsed,
                    Some(tf.clone()),
                    CredentialSourceKind::ExternalProfile,
                    "T3 Code",
                    mtime_ms,
                ) else {
                    continue;
                };
                let norm_email = rec.meta.account_key.clone();
                // The ACP identity owns the chat. A stale usage profile may still
                // describe the previous account after a switch.
                if let Some(ref pe) = profile_email {
                    if pe != &norm_email {
                        continue;
                    }
                }
                profile_email = Some(norm_email.clone());

                let exp_ms = rec.secret.expires_at.unwrap_or(0);
                let incoming_has_rt = rec.secret.has_refresh_token();

                if let Some(&idx) = by_email.get(&norm_email) {
                    let prev = &mut accounts[idx];
                    if !prev.profiles.iter().any(|p| p == &sub) {
                        prev.profiles.push(sub.clone());
                    }
                    let prev_has_rt = prev
                        .refresh_token
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|s| !s.is_empty());
                    let should_replace = exp_ms > prev.exp_ms
                        || (!prev_has_rt && incoming_has_rt && exp_ms >= prev.exp_ms);
                    if should_replace {
                        prev.access_token = rec.secret.access_token;
                        if incoming_has_rt {
                            prev.refresh_token = rec.secret.refresh_token;
                        }
                        prev.exp_ms = exp_ms;
                        if rec.secret.client_id.is_some() {
                            prev.client_id = rec.secret.client_id;
                        }
                        if rec.secret.client_secret.is_some() {
                            prev.client_secret = rec.secret.client_secret;
                        }
                        prev.source_path = rec.meta.source_path;
                    } else {
                        if !prev_has_rt && incoming_has_rt {
                            prev.refresh_token = rec.secret.refresh_token;
                        }
                        if prev.client_id.is_none() && rec.secret.client_id.is_some() {
                            prev.client_id = rec.secret.client_id;
                        }
                        if prev.client_secret.is_none() && rec.secret.client_secret.is_some() {
                            prev.client_secret = rec.secret.client_secret;
                        }
                    }
                } else {
                    let idx = accounts.len();
                    accounts.push(T3Account::from_session_record(rec, vec![sub.clone()]));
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
            .find(|g| g.get_str("name").map(is_gemini_group_name).unwrap_or(false))
            .and_then(|g| g.get("buckets"))
            .and_then(|b| b.as_array())?;

        let weekly = buckets.iter().find(|b| is_weekly_bucket(b))?;
        let session = buckets.iter().find(|b| is_5h_bucket(b))?;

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

    fn read_cli_weekly(
        &self,
        acct: &T3Account,
        five_hour: &Json,
        force: bool,
        now: i64,
    ) -> Option<Json> {
        let cache = CLI_WEEKLY_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(guard) = cache.lock() {
            if let Some(entry) = guard.get(&acct.email) {
                if !force && entry.backoff_until > now {
                    return entry.bucket.clone();
                }
                if !force && entry.checked_at > 0 && (now - entry.checked_at) < CLI_WEEKLY_CACHE_MS
                {
                    return entry.bucket.clone();
                }
            }
        }

        if !force {
            return None;
        }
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

        // Verify login from the isolated usage-home token file in <0.1ms instead of spawning
        // 2 extra `agy login --status` processes (cutting 3 heavy CLI spawns down to at most 1).
        let tok_file = home
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token");
        let read_home_email = || -> Option<String> {
            let parsed = read_json_safe(&tok_file)?;
            parsed
                .get_str("id_token_email")
                .or_else(|| parsed.get_str("email"))
                .map(str::trim)
                .filter(|s| s.contains('@'))
                .map(|s| s.to_ascii_lowercase())
        };
        let before_email = read_home_email()?;
        if before_email != acct.email {
            return None;
        }
        let before_status = format!("Signed in as {}", before_email);

        let usage_opt = Self::run_agy_command(&home, &["usage", "--json"], 5000)
            .and_then(|raw| Json::parse(&raw).ok());

        let after_email = read_home_email();
        let verified = usage_opt.and_then(|usage_json| {
            let after_status = format!("Signed in as {}", after_email.as_deref()?);
            Self::verified_cli_weekly_check(
                &acct.email,
                five_hour_rem,
                five_hour_reset_ms,
                &before_status,
                &usage_json,
                &after_status,
                now,
            )
        });

        let bucket_opt = verified.map(|(weekly_rem, weekly_reset)| {
            json_obj! {
                "bucketId" => "gemini-weekly",
                "displayName" => "Weekly Limit Remaining",
                "remainingFraction" => weekly_rem,
                "resetTime" => weekly_reset,
            }
        });

        if let Ok(mut guard) = cache.lock() {
            if let Some(ref b) = bucket_opt {
                guard.insert(
                    acct.email.clone(),
                    CachedCliWeekly {
                        checked_at: now,
                        bucket: Some(b.clone()),
                        failures: 0,
                        backoff_until: 0,
                    },
                );
            } else {
                let prev = guard.get(&acct.email).cloned();
                let failures = prev.as_ref().map(|p| p.failures.saturating_add(1)).unwrap_or(1);
                let idx = (failures as usize).saturating_sub(1).min(CLI_FAIL_BACKOFF_MS.len() - 1);
                let backoff_until = now + CLI_FAIL_BACKOFF_MS[idx];
                guard.insert(
                    acct.email.clone(),
                    CachedCliWeekly {
                        checked_at: now,
                        bucket: prev.and_then(|p| p.bucket),
                        failures,
                        backoff_until,
                    },
                );
            }
        }

        bucket_opt
    }

    /// Reads the standalone Antigravity CLI unified OAuth credential directly from disk or
    /// the OS Credential Manager (`gemini:antigravity-unified`) in <0.2ms with zero subprocesses.
    fn read_unified_cli_credential(&self, force: bool, now: i64) -> Option<T3Account> {
        let tok_path = self
            .home_dir
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token");

        if let Some(parsed) = read_json_safe(&tok_path) {
            let mtime_ms = fs::metadata(&tok_path)
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .filter(|&t| t > 0)
                .unwrap_or(now);
            if let Some(rec) = parse_antigravity_oauth_json(
                &parsed,
                Some(tok_path),
                CredentialSourceKind::ActiveCliFile,
                "CLI",
                mtime_ms,
            ) {
                return Some(T3Account::from_session_record(rec, Vec::new()));
            }
        }

        if self.custom_home {
            return None;
        }

        let cache = UNIFIED_CRED_CACHE.get_or_init(|| Mutex::new(None));
        if !force {
            if let Ok(guard) = cache.lock() {
                if let Some(ref c) = *guard {
                    if now - c.fetched_at < CRED_CACHE_MS {
                        return c.account.clone();
                    }
                }
            }
        }

        let account = read_os_generic_secret("gemini", Some("antigravity-unified"))
            .and_then(|raw| Json::parse(&raw).ok())
            .and_then(|j| {
                parse_antigravity_oauth_json(
                    &j,
                    None,
                    CredentialSourceKind::OsKeyring,
                    "CLI",
                    now,
                )
            })
            .map(|rec| T3Account::from_session_record(rec, Vec::new()));
        if let Ok(mut guard) = cache.lock() {
            *guard = Some(CachedUnifiedCred {
                fetched_at: now,
                account: account.clone(),
            });
        }
        account
    }

    /// Harvests all discovered local Antigravity OAuth sessions (T3 Code isolated profiles
    /// and unified `agy` CLI credentials from disk / OS Credential Manager) into `vault`
    /// using safe non-clobbering `harvest_if_newer`.
    pub fn harvest_local_sessions(&self, vault: &SessionVault) {
        let now = now_ms();
        if self.t3_root.exists() {
            if let Ok(entries) = fs::read_dir(&self.t3_root) {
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
                        let mtime_ms = fs::metadata(&tf)
                            .ok()
                            .and_then(|m| m.modified().ok())
                            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                            .map(|d| d.as_millis() as i64)
                            .filter(|&t| t > 0)
                            .unwrap_or(now);
                        let Some(rec) = parse_antigravity_oauth_json(
                            &parsed,
                            Some(tf),
                            CredentialSourceKind::ExternalProfile,
                            "T3 Code",
                            mtime_ms,
                        ) else {
                            continue;
                        };
                        if let Some(ref pe) = profile_email {
                            if pe != &rec.meta.account_key {
                                continue;
                            }
                        }
                        profile_email = Some(rec.meta.account_key.clone());
                        let _ = vault.harvest_if_newer(rec);
                    }
                }
            }
        }

        if let Some(cli_acct) = self.read_unified_cli_credential(false, now) {
            let rec = cli_acct.to_session_record(now);
            let _ = vault.harvest_if_newer(rec);
        }
    }

    fn fetch_t3_account_direct_oauth_inner(
        &self,
        acct: &T3Account,
        force: bool,
        allow_stale_fallback: bool,
        now: i64,
    ) -> DirectOAuthOutcome {
        if acct.email.is_empty() || acct.access_token.is_empty() {
            return DirectOAuthOutcome::None;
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
                        return DirectOAuthOutcome::Hit(FetchHit {
                            summary: summary.clone(),
                            user: cached.get("user").cloned().unwrap_or_else(Json::object),
                            source: "t3_oauth".to_string(),
                            fetched_at: Some(fetched_at),
                            status_detail: non_empty_str(cached.get_str("statusDetail"))
                                .map(str::to_string),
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

        // Cache `loadCodeAssist` (plan tier + project ID) for 45 minutes per account so we skip
        // 25% of Cloud Code HTTPS requests on routine 45s polls.
        let la_cache = LOAD_ASSIST_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        let cached_la = if !force {
            la_cache.lock().ok().and_then(|g| {
                g.get(&acct.email)
                    .filter(|c| now - c.fetched_at < LOAD_ASSIST_CACHE_MS)
                    .cloned()
            })
        } else {
            None
        };

        let (tier, project) = if let Some(c) = cached_la {
            (c.tier, c.project)
        } else {
            let load_body = json_obj! {
                "metadata" => json_obj! {
                    "ideType" => "ANTIGRAVITY",
                }
            };
            let load_url = format!("https://{}/v1internal:loadCodeAssist", CLOUDCODE_HOST);
            let load_res = json_request("POST", &load_url, &headers, Some(&load_body), 4500, true);
            if load_res.status == 401 && !allow_stale_fallback {
                return DirectOAuthOutcome::Unauthorized;
            }
            let load_json_opt = if load_res.ok { load_res.json() } else { None };

            let Some(load_json) = load_json_opt else {
                if allow_stale_fallback {
                    if let Some(stale) = read_json_safe(&cache_file) {
                        if let Some(summary) = stale.get("summary") {
                            return DirectOAuthOutcome::Hit(FetchHit {
                                summary: summary.clone(),
                                user: stale.get("user").cloned().unwrap_or_else(Json::object),
                                source: "t3_oauth_cache".to_string(),
                                fetched_at: stale.get_i64("fetchedAt"),
                                status_detail: non_empty_str(stale.get_str("statusDetail"))
                                    .map(str::to_string)
                                    .or_else(|| {
                                        Some("Cached · sign in again to refresh".to_string())
                                    }),
                            });
                        }
                    }
                }
                return if load_res.status == 401 {
                    DirectOAuthOutcome::Unauthorized
                } else {
                    DirectOAuthOutcome::None
                };
            };

            let tier = classify_load_code_assist_tier(&load_json);
            let project = non_empty_str(load_json.get_str("cloudaicompanionProject"))
                .unwrap_or("aicode-consumers")
                .to_string();
            if let Ok(mut g) = la_cache.lock() {
                if tier.plan_name == "Unknown" {
                    g.remove(&acct.email);
                } else {
                    g.insert(
                        acct.email.clone(),
                        CachedLoadAssist {
                            fetched_at: now,
                            tier: tier.clone(),
                            project: project.clone(),
                        },
                    );
                }
            }
            (tier, project)
        };

        let user = json_obj! {
            "userStatus" => json_obj! {
                "email" => acct.email.clone(),
                "planStatus" => json_obj! {
                    "planInfo" => json_obj! {
                        "planName" => tier.plan_name.clone(),
                    }
                },
                "userTier" => json_obj! {
                    "id" => tier.tier_id.clone(),
                }
            }
        };

        if !tier.eligible {
            let summary = json_obj! { "groups" => Json::array() };
            let cache_obj = json_obj! {
                "fetchedAt" => now,
                "summary" => summary.clone(),
                "user" => user.clone(),
                "statusDetail" => tier.status_detail.clone(),
            };
            write_json_safe(&cache_file, &cache_obj);
            return DirectOAuthOutcome::Hit(FetchHit {
                summary,
                user,
                source: "t3_oauth".to_string(),
                fetched_at: None,
                status_detail: tier.status_detail,
            });
        }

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

        let any_401 = [&models_res, &summary_res, &quota_res]
            .iter()
            .any(|r| r.as_ref().is_some_and(|res| res.status == 401));

        let models_json = models_res
            .as_ref()
            .filter(|r| r.ok)
            .and_then(|r| r.json());
        let summary_json = summary_res
            .as_ref()
            .filter(|r| r.ok)
            .and_then(|r| r.json());
        let quota_json = quota_res
            .as_ref()
            .filter(|r| r.ok)
            .and_then(|r| r.json());

        if any_401 && models_json.is_none() && summary_json.is_none() && quota_json.is_none() {
            if !allow_stale_fallback {
                return DirectOAuthOutcome::Unauthorized;
            }
            if let Some(stale) = read_json_safe(&cache_file) {
                if let Some(summary) = stale.get("summary") {
                    return DirectOAuthOutcome::Hit(FetchHit {
                        summary: summary.clone(),
                        user: stale.get("user").cloned().unwrap_or_else(Json::object),
                        source: "t3_oauth_cache".to_string(),
                        fetched_at: stale.get_i64("fetchedAt"),
                        status_detail: non_empty_str(stale.get_str("statusDetail"))
                            .map(str::to_string)
                            .or_else(|| Some("Cached · sign in again to refresh".to_string())),
                    });
                }
            }
            return DirectOAuthOutcome::Unauthorized;
        }

        let mut groups = assemble_t3_oauth_groups(
            models_json.as_ref(),
            summary_json.as_ref(),
            quota_json.as_ref(),
            now,
        );

        if groups.is_empty() {
            if tier.plan_name == "Free" {
                let summary = json_obj! { "groups" => Json::array() };
                let detail = Some("Free plan · no active usage quota".to_string());
                let cache_obj = json_obj! {
                    "fetchedAt" => now,
                    "summary" => summary.clone(),
                    "user" => user.clone(),
                    "statusDetail" => detail.clone(),
                };
                write_json_safe(&cache_file, &cache_obj);
                return DirectOAuthOutcome::Hit(FetchHit {
                    summary,
                    user,
                    source: "t3_oauth".to_string(),
                    fetched_at: None,
                    status_detail: detail,
                });
            }
            return DirectOAuthOutcome::None;
        }

        // Fill missing Gemini weekly via double-verified `agy` CLI check
        if let Some(gemini) = groups.iter_mut().find(|g| {
            g.get_str("displayName")
                .map(is_gemini_group_name)
                .unwrap_or(false)
        }) {
            let five_hour = gemini
                .get("buckets")
                .and_then(|b| b.as_array())
                .and_then(|bks| bks.iter().find(|b| is_5h_bucket(b)))
                .cloned();
            let has_weekly = gemini
                .get("buckets")
                .and_then(|b| b.as_array())
                .map(|bks| {
                    bks.iter()
                        .any(|b| is_weekly_bucket(b) && b.get_f64("remainingFraction").is_some())
                })
                .unwrap_or(false);

            if let Some(fh) = five_hour {
                if !has_weekly {
                    if let Some(weekly) = self.read_cli_weekly(acct, &fh, force, now) {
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

        if tier.is_paid {
            if let Some(cache) = read_json_safe(&cache_file) {
                restore_gemini_weekly(&mut groups, &cache, &acct.email, now);
            }
        }
        let summary = json_obj! { "groups" => groups };

        let cache_obj = json_obj! {
            "fetchedAt" => now,
            "summary" => summary.clone(),
            "user" => user.clone(),
        };
        write_json_safe(&cache_file, &cache_obj);

        DirectOAuthOutcome::Hit(FetchHit {
            summary,
            user,
            source: "t3_oauth".to_string(),
            fetched_at: None,
            status_detail: None,
        })
    }

    fn fetch_t3_account_direct_oauth(
        &self,
        acct: &T3Account,
        force: bool,
        now: i64,
    ) -> Option<FetchHit> {
        match self.fetch_t3_account_direct_oauth_inner(acct, force, true, now) {
            DirectOAuthOutcome::Hit(hit) => Some(hit),
            DirectOAuthOutcome::Unauthorized | DirectOAuthOutcome::None => None,
        }
    }

    fn writeback_antigravity_source_if_needed(
        record: &SessionRecord,
        account_key: &str,
        prior_access_token: Option<&str>,
        now: i64,
    ) {
        if prior_access_token.is_some_and(|old| old == record.secret.access_token) {
            return;
        }
        if !matches!(
            record.meta.source_kind,
            CredentialSourceKind::ExternalProfile | CredentialSourceKind::ActiveCliFile
        ) {
            return;
        }
        if let Some(ref source_path) = record.meta.source_path {
            let _ = writeback_auth_file_if_matching(
                "antigravity",
                source_path,
                account_key,
                &record.secret,
                now,
            );
        }
    }

    fn fetch_vaulted_account_direct_oauth(
        &self,
        vault: &SessionVault,
        account_key: &str,
        base_acct: Option<&T3Account>,
        force: bool,
        now: i64,
    ) -> Option<FetchHit> {
        let cache_file = self
            .cache_dir
            .join(format!("ag_oauth_{}.json", short_hash(account_key, 10)));

        // Fast 45s cache hit before acquiring refresh locks or doing network I/O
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
                            status_detail: non_empty_str(cached.get_str("statusDetail"))
                                .map(str::to_string),
                        });
                    }
                }
            }
        }

        let prior_tok = vault
            .get("antigravity", account_key)
            .map(|r| r.secret.access_token);
        let profiles = base_acct
            .map(|a| a.profiles.clone())
            .unwrap_or_default();

        let fresh_rec = match ensure_fresh_token(vault, "antigravity", account_key, false, now) {
            Ok(rec) => {
                Self::writeback_antigravity_source_if_needed(
                    &rec,
                    account_key,
                    prior_tok.as_deref(),
                    now,
                );
                Some(rec)
            }
            Err(_) => vault
                .get("antigravity", account_key)
                .filter(|r| !is_token_expiring(&r.secret, now, 0)),
        };

        let Some(rec) = fresh_rec else {
            if let Some(stale) = read_json_safe(&cache_file) {
                if let Some(summary) = stale.get("summary") {
                    let err_detail = vault
                        .get_meta("antigravity", account_key)
                        .and_then(|m| m.auth_error)
                        .or_else(|| {
                            non_empty_str(stale.get_str("statusDetail")).map(str::to_string)
                        })
                        .or_else(|| Some("Cached · sign in again to refresh".to_string()));
                    return Some(FetchHit {
                        summary: summary.clone(),
                        user: stale.get("user").cloned().unwrap_or_else(Json::object),
                        source: "t3_oauth_cache".to_string(),
                        fetched_at: stale.get_i64("fetchedAt"),
                        status_detail: err_detail,
                    });
                }
            }
            return None;
        };

        let mut acct = T3Account::from_session_record(rec.clone(), profiles.clone());
        match self.fetch_t3_account_direct_oauth_inner(&acct, force, false, now) {
            DirectOAuthOutcome::Hit(hit) => Some(hit),
            DirectOAuthOutcome::Unauthorized => {
                // Retry once with force_refresh = true on HTTP 401!
                let prev_access = acct.access_token.clone();
                if let Ok(refreshed) =
                    ensure_fresh_token(vault, "antigravity", account_key, true, now)
                {
                    Self::writeback_antigravity_source_if_needed(
                        &refreshed,
                        account_key,
                        Some(prev_access.as_str()),
                        now,
                    );
                    acct = T3Account::from_session_record(refreshed, profiles);
                    if let DirectOAuthOutcome::Hit(hit) =
                        self.fetch_t3_account_direct_oauth_inner(&acct, true, true, now)
                    {
                        return Some(hit);
                    }
                }
                if let Some(stale) = read_json_safe(&cache_file) {
                    if let Some(summary) = stale.get("summary") {
                        let err_detail = vault
                            .get_meta("antigravity", account_key)
                            .and_then(|m| m.auth_error)
                            .or_else(|| {
                                non_empty_str(stale.get_str("statusDetail")).map(str::to_string)
                            })
                            .or_else(|| Some("Cached · sign in again to refresh".to_string()));
                        return Some(FetchHit {
                            summary: summary.clone(),
                            user: stale.get("user").cloned().unwrap_or_else(Json::object),
                            source: "t3_oauth_cache".to_string(),
                            fetched_at: stale.get_i64("fetchedAt"),
                            status_detail: err_detail,
                        });
                    }
                }
                None
            }
            DirectOAuthOutcome::None => {
                if let Some(stale) = read_json_safe(&cache_file) {
                    if let Some(summary) = stale.get("summary") {
                        return Some(FetchHit {
                            summary: summary.clone(),
                            user: stale.get("user").cloned().unwrap_or_else(Json::object),
                            source: "t3_oauth_cache".to_string(),
                            fetched_at: stale.get_i64("fetchedAt"),
                            status_detail: non_empty_str(stale.get_str("statusDetail"))
                                .map(str::to_string)
                                .or_else(|| Some("Cached · sign in again to refresh".to_string())),
                        });
                    }
                }
                None
            }
        }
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

    /// Safe one-time startup cleanup of dead `luw-*` hub files previously left behind
    /// by killed headless `language_server` runs. Never removes live hubs or IDE hubs.
    fn prune_stale_luw_hub_files_once(&self, listening: Option<&HashMap<u16, Vec<u32>>>) {
        if self.custom_home {
            return;
        }
        PRUNED_STALE_HUBS.get_or_init(|| {
            let mut checked = 0usize;
            for dir in self.get_daemon_dirs() {
                let Ok(rd) = fs::read_dir(&dir) else {
                    continue;
                };
                for item in rd.flatten() {
                    if checked >= 2000 {
                        return;
                    }
                    let name = item.file_name();
                    let Some(name_str) = name.to_str() else {
                        continue;
                    };
                    let Some(port) = parse_hub_filename_port(name_str) else {
                        continue;
                    };
                    if let Some(map) = listening {
                        if hub_port_might_be_listening(port, map) {
                            continue;
                        }
                    }
                    checked += 1;
                    let full = item.path();
                    let Some(data) = read_json_safe(&full) else {
                        continue;
                    };
                    let is_luw = data
                        .get_str("csrfToken")
                        .map(|t| t.starts_with("luw-"))
                        .unwrap_or(false);
                    if !is_luw {
                        continue;
                    }
                    let pid = data
                        .get_i64("pid")
                        .and_then(|p| u32::try_from(p).ok())
                        .unwrap_or(0);
                    if pid == 0 || !is_pid_alive(pid) {
                        let _ = fs::remove_file(&full);
                    }
                }
            }
        });
    }

    fn find_live_daemon_hubs(&self) -> Vec<DaemonHub> {
        let daemon_dirs = self.get_daemon_dirs();
        if daemon_dirs.is_empty() {
            return Vec::new();
        }
        // Collect candidate hub filenames BEFORE querying listening TCP ports (avoids macOS `lsof`
        // and Linux `/proc` walk completely when no hub files exist).
        let mut dir_candidates: Vec<(PathBuf, Vec<(String, u16, PathBuf)>)> = Vec::new();
        let mut total_candidates = 0usize;
        for dir in daemon_dirs {
            let Ok(rd) = fs::read_dir(&dir) else {
                continue;
            };
            let mut files = Vec::new();
            for item in rd.flatten() {
                let name = item.file_name();
                let Some(name_str) = name.to_str() else {
                    continue;
                };
                if let Some(port) = parse_hub_filename_port(name_str) {
                    files.push((name_str.to_string(), port, item.path()));
                }
            }
            if !files.is_empty() {
                total_candidates += files.len();
                dir_candidates.push((dir, files));
            }
        }
        if total_candidates == 0 {
            return Vec::new();
        }

        let listening = get_listening_tcp_port_pids();
        self.prune_stale_luw_hub_files_once(listening.as_ref());

        let port_owned_by = |port: u16, pid: u32| -> bool {
            match &listening {
                Some(map) => map.get(&port).map(|pids| pids.contains(&pid)).unwrap_or(false),
                None => true,
            }
        };
        let mut live = Vec::new();
        for (_dir, files) in dir_candidates {
            let mut entries = Vec::new();
            for (_name_str, file_port, full) in files {
                // O(1) port pre-filter BEFORE metadata/open/read/JSON-parse/OpenProcess:
                // skips 99.9% of stale hub_*.json files with zero disk I/O!
                if let Some(ref map) = listening {
                    if !hub_port_might_be_listening(file_port, map) {
                        continue;
                    }
                }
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

    // The IDE and CLI can use different accounts, even with unified sessions enabled.
    fn resolve_cli_account_email(&self, now: i64) -> Option<String> {
        self.read_unified_cli_credential(false, now)
            .filter(|acct| {
                acct.exp_ms == 0
                    || acct.exp_ms > now
                    || acct
                        .refresh_token
                        .as_deref()
                        .map(str::trim)
                        .is_some_and(|s| !s.is_empty())
            })
            .map(|acct| acct.email)
    }

    // Recover stale pre-fix IDE labels only when the same account's
    // authenticated OAuth cache explicitly identifies the free tier.
    fn reconcile_saved_plan(&self, card: &mut Json, email: &str) {
        if card.get_str("source") != Some("local_rpc") || card.get_str("plan") != Some("Pro")
            || card.get_str("verifiedTier").is_some_and(|t| !t.is_empty())
        {
            return;
        }
        let file = self.cache_dir.join(format!("ag_oauth_{}.json", short_hash(email, 10)));
        let Some(cache) = read_json_safe(&file) else { return };
        let Some(user) = cache.get("user").and_then(|u| u.get("userStatus")) else { return };
        if user.get_str("email").is_some_and(|e| e.eq_ignore_ascii_case(email))
            && user.get("userTier").and_then(|t| t.get_str("id")).is_some_and(contains_word_free)
        {
            // The records disagree. Do not assert a current subscription from either one.
            card.set("plan", Json::Null);
            card.set("paidPlan", Json::from(false));
            card.set("subscription", Json::Null);
        }
    }

    // A weekly-only OAuth response must not erase a verified CLI session window.
    fn supplement_session(
        &self,
        card: &mut Json,
        email: &str,
        cli_active: bool,
        cli_already_fetched: bool,
        force: bool,
        now: i64,
    ) {
        if card.get_bool("paidPlan") != Some(true) {
            return;
        }
        let card_source_oauth = card.get_str("source") == Some("t3_oauth");
        let Some(buckets) = card.get_mut("sections").and_then(Json::as_array_mut)
            .and_then(|sections| sections.iter_mut().find(|s| s.get_str("id") == Some("gemini-models")))
            .and_then(|section| section.get_mut("buckets")).and_then(Json::as_array_mut)
        else { return };
        if buckets.iter().any(|b| b.get_i64("windowSeconds") == Some(18000)) {
            return;
        }
        if cli_active && !cli_already_fetched && card_source_oauth {
            let _ = self.fetch_agy_cli_account(email, force, now);
        }
        let path = self.cache_dir.join(format!("ag_cli_{}.json", short_hash(email, 10)));
        let saved = read_json_safe(&path).and_then(|cache| {
            let at = cache.get_i64("fetchedAt")?;
            if at > now {
                return None;
            }
            let user = cache.get("user")?;
            if !user.get("userStatus")?.get_str("email")?.eq_ignore_ascii_case(email) {
                return None;
            }
            let old = Self::normalize(cache.get("summary")?, user, "agy_cli", &Json::object(), at)?;
            let rows = old.get("sections")?.as_array()?.iter()
                .find(|s| s.get_str("id") == Some("gemini-models"))?.get("buckets")?.as_array()?;
            let mut row = rows.iter().find(|b| b.get_str("id") == Some("gemini-5h"))?.clone();
            let reset = to_timestamp_ms_json(row.get("resetAt")?)?;
            if reset <= at || reset > at + 5 * 3600 * 1000 + 60000 || row.get_f64("remainingPct").is_none() {
                return None;
            }
            if reset <= now || !cli_active || now - at >= T3_OAUTH_CACHE_MS {
                row.set("pendingSync", Json::from(true));
                row.set("lastVerifiedAt", Json::from(at));
            }
            Some(row)
        });
        // Partial responses can outlive the CLI cache. History has no reset
        // timestamp, so show only a recent observation, explicitly as last seen.
        let saved = saved.or_else(|| {
            if !buckets.iter().any(|b| is_weekly_bucket(b)
                && b.get_f64("remainingPct").is_some_and(|v| v < 1.0)
                && b.get("resetAt").and_then(to_timestamp_ms_json).is_some_and(|t| t > now)) {
                return None;
            }
            let history = read_json_safe(&self.cache_dir.join("usage_history.json"))?;
            let key = format!("antigravity:{}:gemini-5h", short_hash(email, 8));
            let last = history.get("buckets")?.get(&key)?.as_array()?.last()?;
            let at = last.get_i64("t")?;
            let rem = last.get_f64("rem")?;
            if !(0..18000000).contains(&(now - at)) || !(0.0..=100.0).contains(&rem) {
                return None;
            }
            Some(json_obj! {
                "id" => "gemini-5h", "label" => "5h", "remainingPct" => rem,
                "usedPct" => 100.0 - rem, "pendingSync" => true,
                "lastVerifiedAt" => at, "windowSeconds" => 18000,
            })
        });
        buckets.insert(0, saved.unwrap_or_else(|| json_obj! {
            "id" => "gemini-5h",
            "label" => "5h",
            "remainingPct" => Json::Null,
            "usedPct" => Json::Null,
            "pendingSync" => true,
            "windowSeconds" => 18000,
            "detail" => "Open this account in Antigravity to sync its five-hour window.",
        }));
    }

    fn fetch_agy_cli_account(
        &self,
        email: &str,
        force: bool,
        now: i64,
    ) -> Option<FetchHit> {
        self.fetch_agy_cli_account_with_vault(email, None, force, now)
    }

    fn fetch_agy_cli_account_with_vault(
        &self,
        email: &str,
        vault: Option<&SessionVault>,
        force: bool,
        now: i64,
    ) -> Option<FetchHit> {
        let cache_file = self
            .cache_dir
            .join(format!("ag_cli_{}.json", short_hash(email, 10)));
        if !force {
            if let Some(cached) = read_json_safe(&cache_file) {
                if let (Some(fetched_at), Some(summary)) =
                    (cached.get_i64("fetchedAt"), cached.get("summary"))
                {
                    if fetched_at > 0 && (now - fetched_at) < T3_OAUTH_CACHE_MS {
                        return Some(FetchHit {
                            summary: summary.clone(),
                            user: cached.get("user").cloned().unwrap_or_else(Json::object),
                            source: "agy_cli".to_string(),
                            fetched_at: Some(fetched_at),
                            status_detail: None,
                        });
                    }
                }
            }
        }

        // 1. Primary path (ZERO subprocesses!): fetch directly via Cloud Code HTTPS API using
        //    the unified OAuth credential from OS Credential Manager / antigravity-oauth-token
        //    (or refreshed via `SessionVault` when available).
        if let Some(v) = vault {
            let norm_key = email.trim().to_ascii_lowercase();
            let cli_cred = self
                .read_unified_cli_credential(force, now)
                .filter(|c| c.email.eq_ignore_ascii_case(&norm_key));
            if v.get("antigravity", &norm_key).is_some() || cli_cred.is_some() {
                if let Some(ref c) = cli_cred {
                    let _ = v.harvest_if_newer(c.to_session_record(now));
                }
                if let Some(mut hit) = self.fetch_vaulted_account_direct_oauth(
                    v,
                    &norm_key,
                    cli_cred.as_ref(),
                    force,
                    now,
                ) {
                    if hit.source == "t3_oauth" {
                        hit.source = "agy_cli".to_string();
                        hit.fetched_at = Some(now);
                        let cache_obj = json_obj! {
                            "fetchedAt" => now,
                            "summary" => hit.summary.clone(),
                            "user" => hit.user.clone(),
                        };
                        write_json_safe(&cache_file, &cache_obj);
                        return Some(hit);
                    }
                }
            }
        } else if let Some(cred) = self.read_unified_cli_credential(force, now) {
            if cred.email.eq_ignore_ascii_case(email) && (cred.exp_ms == 0 || cred.exp_ms > now) {
                if let Some(mut hit) = self.fetch_t3_account_direct_oauth(&cred, force, now) {
                    if hit.source == "t3_oauth" {
                        hit.source = "agy_cli".to_string();
                        hit.fetched_at = Some(now);
                        let cache_obj = json_obj! {
                            "fetchedAt" => now,
                            "summary" => hit.summary.clone(),
                            "user" => hit.user.clone(),
                        };
                        write_json_safe(&cache_file, &cache_obj);
                        return Some(hit);
                    }
                }
            }
        }

        // 2. Manual-force-only fallback: NEVER spawn `agy.exe` on background polls because
        //    `agy.exe` boots a full Language Server + all user MCP servers (~145 MB RAM).
        let backoff_map = CLI_FETCH_BACKOFF.get_or_init(|| Mutex::new(HashMap::new()));
        let in_backoff = backoff_map
            .lock()
            .ok()
            .and_then(|g| g.get(email).copied())
            .map(|(_, until)| until > now)
            .unwrap_or(false);

        let live_summary = if force && !in_backoff {
            // Single `agy usage --json` call (no pre/post `login --status` spawns), verified
            // against OS Credential Manager email and contained inside a Win32 Job Object.
            let email_matches_now = || {
                self.read_unified_cli_credential(true, now)
                    .is_some_and(|c| c.email.eq_ignore_ascii_case(email) && (c.exp_ms == 0 || c.exp_ms > now))
            };
            let res = if email_matches_now() {
                Self::run_agy_command(&self.home_dir, &["usage", "--json"], 6000)
                    .and_then(|raw| Json::parse(&raw).ok())
                    .and_then(|parsed| convert_agy_cli_usage_to_summary(&parsed))
                    .filter(|_| email_matches_now())
            } else {
                None
            };
            if let Ok(mut g) = backoff_map.lock() {
                if res.is_some() {
                    g.remove(email);
                } else {
                    let fails = g.get(email).map(|(f, _)| f.saturating_add(1)).unwrap_or(1);
                    let idx = (fails as usize).saturating_sub(1).min(CLI_FAIL_BACKOFF_MS.len() - 1);
                    g.insert(email.to_string(), (fails, now + CLI_FAIL_BACKOFF_MS[idx]));
                }
            }
            res
        } else {
            None
        };

        let Some(summary) = live_summary else {
            if let Some(stale) = read_json_safe(&cache_file) {
                if let Some(summary) = stale.get("summary") {
                    return Some(FetchHit {
                        summary: summary.clone(),
                        user: stale.get("user").cloned().unwrap_or_else(Json::object),
                        source: "agy_cli_cache".to_string(),
                        fetched_at: stale.get_i64("fetchedAt"),
                        status_detail: Some("Cached · refresh to sync CLI quota".to_string()),
                    });
                }
            }
            return None;
        };

        // CLI usage alone cannot attest a subscription after a plan change.
        let user_status = json_obj! { "email" => email };
        let user = json_obj! { "userStatus" => user_status };
        let cache_obj = json_obj! {
            "fetchedAt" => now,
            "summary" => summary.clone(),
            "user" => user.clone(),
        };
        write_json_safe(&cache_file, &cache_obj);

        Some(FetchHit {
            summary,
            user,
            source: "agy_cli".to_string(),
            fetched_at: Some(now),
            status_detail: None,
        })
    }

    fn rpc_call(
        port: u16,
        token: &str,
        rpc_path: &str,
        use_https: bool,
    ) -> crate::platform::http::HttpResponse {
        Self::rpc_call_with_body(port, token, rpc_path, use_https, &default_rpc_body(), 1800)
    }

    fn rpc_call_with_body(
        port: u16,
        token: &str,
        rpc_path: &str,
        use_https: bool,
        body: &Json,
        timeout_ms: u32,
    ) -> crate::platform::http::HttpResponse {
        let scheme = if use_https { "https" } else { "http" };
        let url = format!("{}://127.0.0.1:{}{}", scheme, port, rpc_path);
        let headers = [
            ("Content-Type", "application/json"),
            ("x-codeium-csrf-token", token),
        ];
        json_request("POST", &url, &headers, Some(body), timeout_ms, false)
    }

    fn rpc_call_summary(
        port: u16,
        token: &str,
        use_https: bool,
        force_refresh: bool,
    ) -> crate::platform::http::HttpResponse {
        if force_refresh {
            let mut body = default_rpc_body();
            body.set("forceRefresh", Json::Bool(true));
            let res = Self::rpc_call_with_body(
                port,
                token,
                RPC_SUMMARY_PATH,
                use_https,
                &body,
                3500,
            );
            if res.ok {
                return res;
            }
        }
        Self::rpc_call(port, token, RPC_SUMMARY_PATH, use_https)
    }

    fn read_hub_user(port: u16, token: &str, https: bool) -> Option<Json> {
        let response = Self::rpc_call(port, token, RPC_USER_STATUS_PATH, https);
        if !response.ok {
            return None;
        }
        let user = response.json()?;
        non_empty_str(user.get("userStatus")?.get_str("email"))?;
        Some(user)
    }

    // Never pair one login's quota with another login's identity.
    fn verified_summary(port: u16, token: &str, https: bool, refresh: bool) -> Option<FetchHit> {
        let before = Self::read_hub_user(port, token, https)?;
        let response = Self::rpc_call_summary(port, token, https, refresh);
        if !response.ok {
            return None;
        }
        let summary = response.json()?;
        let user = Self::read_hub_user(port, token, https)?;
        if before.get("userStatus")?.get_str("email") != user.get("userStatus")?.get_str("email") {
            return None;
        }
        Some(FetchHit {
            summary,
            user,
            source: "local_rpc".to_string(),
            fetched_at: None,
            status_detail: None,
        })
    }

    fn query_hub(hub: &DaemonHub, fetch_summary: bool, force_refresh: bool) -> Option<FetchHit> {
        let mut attempts: Vec<(u16, bool)> = Vec::new();
        if let Some(p) = hub.http_port {
            attempts.push((p, false));
        }
        if let Some(p) = hub.https_port {
            attempts.push((p, true));
        }

        for (port, is_https) in attempts {
            if fetch_summary {
                if let Some(hit) =
                    Self::verified_summary(port, &hub.csrf_token, is_https, force_refresh)
                {
                    return Some(hit);
                }
            } else if let Some(user) = Self::read_hub_user(port, &hub.csrf_token, is_https) {
                // Discovery only needs identity, even when usage is unavailable.
                return Some(FetchHit {
                    summary: Json::object(),
                    user,
                    source: "local_rpc".to_string(),
                    fetched_at: None,
                    status_detail: None,
                });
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
        let mut job = JobProcessGuard::attach(&child);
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
                                if let Some(mut hit) = Self::verified_summary(port, &tok_probe, is_https, false) {
                                    hit.source = "headless_rpc".to_string();
                                    done_probe.store(true, Ordering::Relaxed);
                                    let _ = tx_probe.send(hit);
                                    return;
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
        // Atomically terminate the entire headless language_server + MCP child tree.
        job.terminate();
        let _ = child.kill();
        let _ = child.wait();

        // Remove any `hub_<port>.json` file created by this headless run so it never leaks
        // into `~/.gemini/antigravity/daemon/` or re-triggers `account_watcher`.
        if let Ok(ports) = seen.lock() {
            let daemon_dirs = self.get_daemon_dirs();
            for &(port, _) in ports.iter() {
                let fname = format!("hub_{}.json", port);
                for dir in &daemon_dirs {
                    let candidate = dir.join(&fname);
                    if candidate.exists() {
                        if let Some(data) = read_json_safe(&candidate) {
                            if data.get_str("csrfToken").map(|t| t.starts_with("luw-")).unwrap_or(false) {
                                let _ = fs::remove_file(&candidate);
                            }
                        }
                    }
                }
            }
        }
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
                .find(|b| is_weekly_bucket(b))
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

                    let is_5h = is_5h_bucket(b);
                    let is_weekly = is_weekly_bucket(b);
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

        let tier_id = user_status_obj
            .get("userTier")
            .and_then(|t| t.get_str("id"))
            .unwrap_or("")
            .to_ascii_lowercase();
        let plan_info_name = plan_info.and_then(|p| non_empty_str(p.get_str("planName")));
        let plan_mentions_paid = plan_info_name.map_or(false, |n| {
            contains_ascii_ci(n, "pro")
                || contains_ascii_ci(n, "ultra")
                || contains_ascii_ci(n, "team")
                || contains_ascii_ci(n, "enterprise")
                || contains_ascii_ci(n, "standard")
        });
        // An IDE switch can leave planStatus from the previous login. Google
        // OAuth's paidTier has already been resolved separately from currentTier.
        let tier_is_free = contains_word_free(&tier_id);
        let plan_name = if tier_is_free || plan_info_name.map_or(false, contains_word_free) {
            "Free"
        } else {
            plan_info_name.unwrap_or(if source == "headless_rpc" {
                "Headless"
            } else if source == "agy_cli" || source == "agy_cli_cache" {
                "CLI"
            } else {
                "IDE"
            })
        };
        let paid_plan = plan_name != "Free"
            && (plan_mentions_paid || plan_name == "Paid"
                || tier_id.contains("pro")
                || tier_id.contains("ultra")
                || tier_id.contains("team")
                || tier_id.contains("enterprise"));
        let status_detail = meta.get_str("statusDetail").unwrap_or("");

        if sections.is_empty() && !(plan_name == "Free" && !status_detail.is_empty()) {
            return None;
        }

        let account_email = non_empty_str(user_status_obj.get_str("email"))
            .or_else(|| non_empty_str(meta.get_str("email")));
        let account_name = non_empty_str(user_status_obj.get_str("name"))
            .or_else(|| non_empty_str(meta.get_str("name")));
        let account_key = non_empty_str(meta.get_str("accountKey"))
            .map(|s| s.to_string())
            .or_else(|| account_email.map(|e| e.to_ascii_lowercase()))
            .unwrap_or_else(|| "default".to_string());
        if account_email.is_some_and(|email| !email.eq_ignore_ascii_case(&account_key)) {
            return None;
        }
        let account_label = non_empty_str(meta.get_str("alias"))
            .map(|s| s.to_string())
            .unwrap_or_else(|| format_account_handle(account_email, account_name, "Google"));

        let subscription = if plan_name == "Free" {
            Json::Null
        } else {
            extract_subscription_from_user_status(user_status_obj, now)
        };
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
        let fetched_at = meta.get_i64("fetchedAt").filter(|&t| t > 0).unwrap_or(now);

        Some(json_obj! {
            "id" => card_id,
            "providerType" => "antigravity",
            "name" => "Antigravity",
            "plan" => plan_name,
            "paidPlan" => paid_plan,
            "aiCreditBalance" => ai_credit_entry.map(|_| ai_credits),
            "verifiedTier" => tier_id,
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
            "supportsPing" => true,
            "hasPersistentSession" => false,
            "sessionAuthError" => Json::Null,
            "subscription" => subscription,
            "sections" => sections,
        })
    }

    fn annotate_card_session_meta(card: &mut Json, vault: Option<&SessionVault>, now: i64) {
        card.set("supportsPing", Json::Bool(true));
        let account_key = card
            .get_str("accountKey")
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "default")
            .map(|s| s.to_ascii_lowercase());
        let (has_persistent, auth_err) = match (vault, account_key.as_deref()) {
            (Some(v), Some(key)) => match v.get("antigravity", key) {
                Some(rec) => {
                    let usable = rec.secret.has_refresh_token()
                        || !is_token_expiring(&rec.secret, now, 0);
                    let has_session = usable && rec.meta.auth_error.is_none();
                    (has_session, rec.meta.auth_error)
                }
                None => (
                    false,
                    v.get_meta("antigravity", key).and_then(|m| m.auth_error),
                ),
            },
            _ => (false, None),
        };
        card.set("hasPersistentSession", Json::Bool(has_persistent));
        card.set(
            "sessionAuthError",
            auth_err.map(Json::Str).unwrap_or(Json::Null),
        );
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
        let Some(email) = raw_email else { return };
        let key = email.to_ascii_lowercase();
        let is_cached_source = hit.source == "t3_oauth_cache" || hit.source == "agy_cli_cache";
        if let Some(existing) = live_cards_by_key.get(&key) {
            let existing_is_cached = existing.get_str("status") == Some("cached");
            if !existing_is_cached || is_cached_source {
                return;
            }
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
        } else if hit.source == "agy_cli" || hit.source == "agy_cli_cache" {
            "CLI"
        } else {
            "IDE"
        });

        let mut meta = json_obj! {
            "accountKey" => key.clone(),
            "alias" => alias,
            "sourceLabel" => source_label,
            "isActiveAccount" => hit.source != "t3_oauth" && hit.source != "t3_oauth_cache" && hit.source != "agy_cli_cache",
            "status" => if is_cached_source { "cached" } else { "live" },
            "statusDetail" => hit.status_detail.unwrap_or_default(),
        };
        if let Some(ts) = hit.fetched_at {
            meta.set("fetchedAt", Json::from(ts));
        }

        let Some(mut card) = Self::normalize(&hit.summary, &hit.user, &hit.source, &meta, now)
        else {
            return;
        };

        let previous = reg_entry.as_ref().and_then(|e| e.get("lastSnapshot"));
        if card.get_str("plan") == Some("Unknown") {
            if let Some(old) = previous.filter(|old| {
                old.get_bool("paidPlan") == Some(true)
                    && old.get_str("accountKey") == Some(key.as_str())
            }) {
                if let Some(plan) = old.get_str("plan") {
                    card.set("plan", Json::from(plan));
                    card.set("paidPlan", Json::from(true));
                }
            }
        }
        apply_verified_weekly_carry_forward(
            &mut card,
            &key,
            previous,
            &hit.source,
            hit.fetched_at,
            now,
        );

        if !live_order.iter().any(|k| k == &key) {
            live_order.push(key.clone());
        }
        live_cards_by_key.insert(key, card);
    }

    /// Discover currently authenticated local Antigravity accounts for manual rescanning.
    /// Inspects live IDE hubs and unexpired T3 Code tokens without reading cached snapshots
    /// or filtering out dismissed accounts.
    pub fn discover_local_accounts(&self, now: i64) -> Vec<DiscoveredLocalAccount> {
        let mut order: Vec<String> = Vec::new();
        let mut by_key: HashMap<String, DiscoveredLocalAccount> = HashMap::new();

        let t3_accounts = self.discover_t3_antigravity_tokens();
        let valid_t3_emails: HashSet<String> = t3_accounts
            .iter()
            .filter(|a| a.exp_ms == 0 || a.exp_ms > now)
            .map(|a| a.email.clone())
            .collect();

        let push_hit = |hit: &FetchHit,
                        order: &mut Vec<String>,
                        by_key: &mut HashMap<String, DiscoveredLocalAccount>| {
            let user_status = hit.user.get("userStatus");
            let raw_email = user_status
                .and_then(|u| non_empty_str(u.get_str("email")))
                .map(|e| e.to_ascii_lowercase());
            let raw_name = user_status.and_then(|u| non_empty_str(u.get_str("name")));
            let key = raw_email.clone().unwrap_or_else(|| "default".to_string());
            if by_key.contains_key(&key) {
                return;
            }
            let in_t3 = key != "default" && valid_t3_emails.contains(&key);
            let source_label = if in_t3 {
                "IDE + T3"
            } else if hit.source == "headless_rpc" {
                "Headless"
            } else {
                "IDE"
            };
            let label = format_account_handle(raw_email.as_deref(), raw_name, "Google");
            order.push(key.clone());
            by_key.insert(
                key.clone(),
                DiscoveredLocalAccount {
                    provider_type: "antigravity".to_string(),
                    account_key: key,
                    email: raw_email,
                    label,
                    source_label: source_label.to_string(),
                },
            );
        };

        if !self.custom_home {
            let live_hubs = self.find_live_daemon_hubs();
            if !live_hubs.is_empty() {
                let hubs_slice = &live_hubs[..live_hubs.len().min(8)];
                let results: Vec<Option<FetchHit>> = thread::scope(|s| {
                    let handles: Vec<_> = hubs_slice
                        .iter()
                        .map(|h| s.spawn(move || Self::query_hub(h, false, false)))
                        .collect();
                    handles
                        .into_iter()
                        .map(|handle| handle.join().ok().flatten())
                        .collect()
                });
                for hit in results.into_iter().flatten() {
                    push_hit(&hit, &mut order, &mut by_key);
                }
            }

            if by_key.is_empty() {
                for p in self.find_running_process_fallback() {
                    if p.http_port.is_some() {
                        if let Some(hit) = Self::query_hub(&p, false, false) {
                            push_hit(&hit, &mut order, &mut by_key);
                        }
                    }
                }
            }
            // Note: never spawn headless `language_server` during account discovery!
        }

        // 3. Also inspect standalone Antigravity CLI OAuth token (file or OS Credential Manager).
        // Note: `discover_local_accounts` strictly skips expired credentials so rescanning
        // does not offer expired local tokens when the user is signed out.
        if let Some(cli_acct) = self.read_unified_cli_credential(false, now) {
            if (cli_acct.exp_ms == 0 || cli_acct.exp_ms > now)
                && !by_key.contains_key(&cli_acct.email)
            {
                let source_label = if valid_t3_emails.contains(&cli_acct.email) {
                    "CLI + T3"
                } else {
                    "CLI"
                };
                let label = format_account_handle(Some(&cli_acct.email), None, "Google");
                order.push(cli_acct.email.clone());
                by_key.insert(
                    cli_acct.email.clone(),
                    DiscoveredLocalAccount {
                        provider_type: "antigravity".to_string(),
                        account_key: cli_acct.email.clone(),
                        email: Some(cli_acct.email),
                        label,
                        source_label: source_label.to_string(),
                    },
                );
            }
        }

        for acct in &t3_accounts {
            if acct.exp_ms > 0 && acct.exp_ms <= now {
                continue;
            }
            if by_key.contains_key(&acct.email) {
                continue;
            }
            let label = format_account_handle(Some(&acct.email), None, "Google");
            order.push(acct.email.clone());
            by_key.insert(
                acct.email.clone(),
                DiscoveredLocalAccount {
                    provider_type: "antigravity".to_string(),
                    account_key: acct.email.clone(),
                    email: Some(acct.email.clone()),
                    label,
                    source_label: "T3 Code".to_string(),
                },
            );
        }

        order
            .into_iter()
            .filter_map(|k| by_key.remove(&k))
            .collect()
    }

    pub fn fetch_all(
        &self,
        registry: &mut AccountRegistry,
        opts: &AntigravityFetchOpts,
    ) -> (Vec<Json>, HashMap<String, String>, Option<String>) {
        self.fetch_all_with_vault(registry, None, opts)
    }

    pub fn fetch_all_with_vault(
        &self,
        registry: &mut AccountRegistry,
        vault: Option<&SessionVault>,
        opts: &AntigravityFetchOpts,
    ) -> (Vec<Json>, HashMap<String, String>, Option<String>) {
        let now = now_ms();
        let force = opts.refresh_antigravity;
        if let Some(v) = vault {
            self.harvest_local_sessions(v);
        }
        let t3_accounts = self.discover_t3_antigravity_tokens();
        let t3_emails: HashSet<String> = t3_accounts.iter().map(|a| a.email.clone()).collect();
        let t3_by_email: HashMap<String, &T3Account> =
            t3_accounts.iter().map(|a| (a.email.clone(), a)).collect();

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

        // 1. Fast path: probe ALL live PID-verified IDE daemon hubs in parallel (up to 8).
        // Only pass forceRefresh=true on explicit user refresh so background polls don't
        // force the IDE's language server to hit Google every 30s.
        if !self.custom_home {
            let live_hubs = self.find_live_daemon_hubs();
            if !live_hubs.is_empty() {
                let hubs_slice = &live_hubs[..live_hubs.len().min(8)];
                let results: Vec<Option<FetchHit>> = thread::scope(|s| {
                    let handles: Vec<_> = hubs_slice
                        .iter()
                        .map(|h| s.spawn(move || Self::query_hub(h, true, force)))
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
        }

        let cli_email = self.resolve_cli_account_email(now);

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
            .take(12)
            .collect();

        if !missing_t3.is_empty() {
            let t3_hits: Vec<Option<FetchHit>> = thread::scope(|s| {
                let handles: Vec<_> = missing_t3
                    .iter()
                    .map(|acct| {
                        s.spawn(move || match vault {
                            Some(v) => self.fetch_vaulted_account_direct_oauth(
                                v,
                                &acct.email,
                                Some(acct),
                                force,
                                now,
                            ),
                            None => self.fetch_t3_account_direct_oauth(acct, force, now),
                        })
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

        // 2b. Standalone Antigravity CLI account: fetch live quota when not already live via IDE hub
        let mut cli_fetched_in_poll = false;
        if let Some(ref email) = cli_email {
            let dismissed = registry
                .get("antigravity", email)
                .and_then(|e| e.get_bool("dismissed"))
                .unwrap_or(false);
            let needs_cli_fetch = !dismissed
                && live_cards_by_key
                    .get(email)
                    .map(|c| c.get_str("status") == Some("cached"))
                    .unwrap_or(true);
            if needs_cli_fetch {
                cli_fetched_in_poll = true;
                if let Some(hit) = self.fetch_agy_cli_account_with_vault(email, vault, force, now) {
                    let label = if t3_emails.contains(email) {
                        Some("CLI + T3")
                    } else {
                        Some("CLI")
                    };
                    Self::record_hit(
                        hit,
                        label,
                        &t3_emails,
                        &mut live_order,
                        &mut live_cards_by_key,
                        registry,
                        now,
                    );
                }
            }
        }

        // 2c. Poll ANY remaining vaulted Antigravity accounts LIVE via Cloud Code OAuth
        //     (instead of letting them drop to static "Inactive · switch account in IDE to refresh" cache!).
        if let Some(v) = vault {
            let vault_records = v.list_by_provider("antigravity");
            let missing_vault: Vec<SessionRecord> = vault_records
                .into_iter()
                .filter(|rec| {
                    let key = rec.meta.account_key.trim().to_ascii_lowercase();
                    if key.is_empty() || key == "default" {
                        return false;
                    }
                    let dismissed = registry
                        .get("antigravity", &key)
                        .and_then(|e| e.get_bool("dismissed"))
                        .unwrap_or(false);
                    if dismissed {
                        return false;
                    }
                    // Skip if already live (allow replacing a cached fallback if we haven't tried vault yet)
                    let already_live = live_cards_by_key
                        .get(&key)
                        .is_some_and(|c| c.get_str("status") == Some("live"));
                    !already_live && !t3_by_email.contains_key(&key)
                })
                .take(16)
                .collect();

            if !missing_vault.is_empty() {
                let vault_hits: Vec<(String, Option<FetchHit>)> = thread::scope(|s| {
                    let handles: Vec<_> = missing_vault
                        .iter()
                        .map(|rec| {
                            let key = rec.meta.account_key.trim().to_ascii_lowercase();
                            let src_label = if !rec.meta.source_label.trim().is_empty() {
                                rec.meta.source_label.clone()
                            } else {
                                "Usage Watch".to_string()
                            };
                            s.spawn(move || {
                                let hit = self.fetch_vaulted_account_direct_oauth(
                                    v, &key, None, force, now,
                                );
                                (src_label, hit)
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .filter_map(|handle| handle.join().ok())
                        .collect()
                });
                for (src_label, hit_opt) in vault_hits {
                    if let Some(hit) = hit_opt {
                        Self::record_hit(
                            hit,
                            Some(src_label.as_str()),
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

        // 3. Fallback: running process inspection if no daemon hubs or T3/CLI/Vault accounts responded
        if !self.custom_home && live_cards_by_key.is_empty() {
            let procs = self.find_running_process_fallback();
            for p in procs {
                if p.http_port.is_some() {
                    if let Some(hit) = Self::query_hub(&p, true, force) {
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

        // 4. Fallback: headless language server ONLY on explicit manual refresh with a 15-min
        //    cooldown (never on background polls, preventing self-triggering hub watcher loops).
        if !self.custom_home
            && force
            && live_cards_by_key.is_empty()
            && (!self.get_daemon_dirs().is_empty() || self.find_language_server_binary().is_some())
        {
            let last_headless = LAST_HEADLESS_ATTEMPT_MS.load(Ordering::Relaxed);
            if last_headless == 0 || (now - last_headless) >= HEADLESS_COOLDOWN_MS {
                LAST_HEADLESS_ATTEMPT_MS.store(now, Ordering::Relaxed);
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
            self.reconcile_saved_plan(&mut final_card, key);
            self.supplement_session(
                &mut final_card,
                key,
                cli_email.as_ref() == Some(key),
                cli_fetched_in_poll,
                force,
                now,
            );
            Self::annotate_card_session_meta(&mut final_card, vault, now);
            if let Some(entry) = registry.get("antigravity", key) {
                if let Some(old) = entry.get("lastSnapshot") {
                    restore_missing_windows(&mut final_card, old, key, now);
                    self.track_weekly_pause(&mut final_card, old, key, now);
                }
            }
            let saved_session = registry.get("antigravity", key)
                .and_then(|entry| entry.get("verifiedSession").cloned());
            reconcile_session(&mut final_card, saved_session.as_ref(), now);
            let card_id = make_account_card_id("antigravity", key, idx == 0);
            final_card.set("id", Json::from(card_id));

            let is_live = final_card.get_str("status") == Some("live");
            if is_live {
                let mut patch = json_obj! {
                    "accountId" => final_card.get("accountId").cloned().unwrap_or(Json::Null),
                    "email" => final_card.get("accountEmail").cloned().unwrap_or(Json::Null),
                    "sourceLabel" => final_card.get("accountSource").cloned().unwrap_or(Json::Null),
                    "isActiveNow" => true,
                    "lastSnapshot" => final_card.clone(),
                };
                if let Some(row) = session_row(&final_card).filter(|r| {
                    r.get_bool("pendingSync") != Some(true) && valid_session(r, now)
                }) {
                    patch.set("verifiedSession", row.clone());
                }
                registry.upsert("antigravity", key, patch, now);
            }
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
            if acct_key == "default" || snap.get_str("accountKey") != Some(acct_key.as_str())
                || snap.get_str("accountEmail").is_some_and(|s| !s.eq_ignore_ascii_case(&acct_key))
            {
                continue;
            }
            let has_sections = snap
                .get("sections")
                .and_then(|s| s.as_array())
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            let is_free_card = snap.get_str("plan") == Some("Free");
            if !has_sections && !is_free_card {
                continue;
            }

            let mut card = snap.clone();
            self.reconcile_saved_plan(&mut card, &acct_key);
            self.supplement_session(&mut card, &acct_key, false, true, false, now);
            let card_id = make_account_card_id("antigravity", &acct_key, cards.is_empty());
            let entry_email = non_empty_str(entry.get_str("email"))
                .or_else(|| non_empty_str(snap.get_str("accountEmail")));
            let label = non_empty_str(entry.get_str("alias"))
                .map(|s| s.to_string())
                .or_else(|| non_empty_str(snap.get_str("accountLabel")).map(|s| s.to_string()))
                .unwrap_or_else(|| format_account_handle(entry_email, None, "Google"));

            card.set("id", Json::from(card_id));
            card.set("providerType", Json::from("antigravity"));
            card.set("accountKey", Json::from(acct_key.as_str()));
            card.set("accountEmail", Json::from(entry_email));
            card.set("accountLabel", Json::from(label));
            card.set("isActiveAccount", Json::from(false));
            card.set("status", Json::from("cached"));
            Self::annotate_card_session_meta(&mut card, vault, now);
            reconcile_session(&mut card, entry.get("verifiedSession"), now);
            self.track_weekly_pause(&mut card, snap, &acct_key, now);
            let detail = card
                .get_str("sessionAuthError")
                .filter(|s| !s.is_empty())
                .unwrap_or("Inactive · switch account in IDE to refresh")
                .to_string();
            card.set("statusDetail", Json::from(detail));
            cards.push(card);
        }

        (cards, t3_profiles_map, cli_email)
    }

    /// Forces a fresh direct Cloud Code OAuth fetch for `account_key` (clearing its
    /// `ag_oauth_<hash>.json` cache file first so stale responses cannot suppress live timer
    /// detection) and applies standard Antigravity card normalization, session reconciliation,
    /// and registry persistence.
    pub fn fetch_single_account_live(
        &self,
        vault: &SessionVault,
        registry: &mut AccountRegistry,
        account_key: &str,
    ) -> Option<Json> {
        let now = now_ms();
        let key = account_key.trim().to_ascii_lowercase();
        if key.is_empty() || key == "default" {
            return None;
        }

        if vault.get("antigravity", &key).is_none() {
            self.harvest_local_sessions(vault);
        }

        let cache_file = self
            .cache_dir
            .join(format!("ag_oauth_{}.json", short_hash(&key, 10)));
        let _ = fs::remove_file(&cache_file);

        let t3_accounts = self.discover_t3_antigravity_tokens();
        let t3_emails: HashSet<String> = t3_accounts.iter().map(|a| a.email.clone()).collect();
        let base_t3 = t3_accounts.iter().find(|a| a.email == key);

        let hit = self.fetch_vaulted_account_direct_oauth(vault, &key, base_t3, true, now)?;
        if hit.source == "t3_oauth_cache" {
            return None;
        }

        let explicit_label = if t3_emails.contains(&key) {
            Some("T3 Code".to_string())
        } else {
            vault
                .get_meta("antigravity", &key)
                .map(|m| m.source_label)
                .filter(|s| !s.trim().is_empty())
                .or_else(|| Some("Usage Watch".to_string()))
        };

        let mut live_order: Vec<String> = Vec::new();
        let mut live_cards_by_key: HashMap<String, Json> = HashMap::new();
        Self::record_hit(
            hit,
            explicit_label.as_deref(),
            &t3_emails,
            &mut live_order,
            &mut live_cards_by_key,
            registry,
            now,
        );

        let mut final_card = live_cards_by_key.remove(&key)?;
        self.reconcile_saved_plan(&mut final_card, &key);
        let cli_email = self.resolve_cli_account_email(now);
        self.supplement_session(
            &mut final_card,
            &key,
            cli_email.as_deref() == Some(key.as_str()),
            false,
            true,
            now,
        );
        Self::annotate_card_session_meta(&mut final_card, Some(vault), now);
        if let Some(entry) = registry.get("antigravity", &key) {
            if let Some(old) = entry.get("lastSnapshot") {
                restore_missing_windows(&mut final_card, old, &key, now);
                self.track_weekly_pause(&mut final_card, old, &key, now);
            }
        }
        let saved_session = registry
            .get("antigravity", &key)
            .and_then(|entry| entry.get("verifiedSession").cloned());
        reconcile_session(&mut final_card, saved_session.as_ref(), now);

        let existing_card_id = registry
            .get("antigravity", &key)
            .and_then(|e| {
                e.get("lastSnapshot")
                    .and_then(|s| s.get_str("id"))
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| {
                let known = registry.list_by_provider("antigravity", false);
                let is_primary = known
                    .first()
                    .and_then(|e| e.get_str("accountKey"))
                    .map(|k| k.eq_ignore_ascii_case(&key))
                    .unwrap_or(known.is_empty());
                make_account_card_id("antigravity", &key, is_primary)
            });
        final_card.set("id", Json::from(existing_card_id));

        if final_card.get_str("status") == Some("live") {
            let mut patch = json_obj! {
                "accountId" => final_card.get("accountId").cloned().unwrap_or(Json::Null),
                "email" => final_card.get("accountEmail").cloned().unwrap_or(Json::Null),
                "sourceLabel" => final_card.get("accountSource").cloned().unwrap_or(Json::Null),
                "isActiveNow" => true,
                "lastSnapshot" => final_card.clone(),
            };
            if let Some(row) = session_row(&final_card)
                .filter(|r| r.get_bool("pendingSync") != Some(true) && valid_session(r, now))
            {
                patch.set("verifiedSession", row.clone());
            }
            registry.upsert("antigravity", &key, patch, now);
        }

        Some(final_card)
    }

    fn track_weekly_pause(&self, card: &mut Json, old: &Json, key: &str, now: i64) {
        if key == "default" || old.get_str("accountKey") != Some(key)
            || card.get_str("accountKey") != Some(key) { return; }
        let Some(previous) = gemini_week(old) else { return };
        let Some(current) = gemini_week(card) else { return };
        let Some(reset) = current.get("resetAt").and_then(to_timestamp_ms_json) else { return };
        if reset <= now || previous.get("resetAt").and_then(to_timestamp_ms_json) != Some(reset) {
            return;
        }
        let Some(rem) = current.get_f64("remainingPct") else { return };
        let prior = previous.get_f64("remainingPct").unwrap_or(100.0);
        let mut paused = previous.get_bool("weeklyPaused").unwrap_or(prior < 1.0);
        // Upgrade older snapshots without treating every account at 1% as exhausted.
        if !paused && previous.get_bool("weeklyPaused").is_none() && rem < 2.0 {
            let id = format!("antigravity:{}:gemini-weekly", short_hash(key, 8));
            paused = read_json_safe(&self.cache_dir.join("usage_history.json"))
                .as_ref().and_then(|h| h.get("buckets")).and_then(|b| b.get(&id))
                .and_then(Json::as_array).is_some_and(|samples| {
                    samples.iter().rev().take_while(|s| {
                        s.get_i64("t").is_some_and(|t| t <= now && t > reset - 604800000)
                            && s.get_f64("rem").is_some_and(|r| r < 2.0)
                    }).any(|s| s.get_f64("rem").is_some_and(|r| r < 1.0))
                });
        }
        let credits_added = card.get_i64("aiCreditBalance").zip(old.get_i64("aiCreditBalance"))
            .is_some_and(|(new, old)| new > old);
        let live_session = card.get("sections").and_then(Json::as_array)
            .and_then(|ss| ss.iter().find(|s| s.get_str("id") == Some("gemini-models")))
            .and_then(|s| s.get("buckets")).and_then(Json::as_array)
            .is_some_and(|rows| rows.iter().any(|b| is_5h_bucket(b)
                && b.get_bool("pendingSync") != Some(true)
                && b.get_f64("remainingPct").is_some_and(|v| v > 0.0)
                && b.get("resetAt").and_then(to_timestamp_ms_json).is_some_and(|t| t > now)));
        let replenished = card.get_str("status") == Some("live")
            && (credits_added || rem == 100.0 || (live_session && rem >= 2.0 && rem > prior));
        // Google sometimes omits the spent weekly window and returns only
        // an idle 5h window. The carried percentage predates that response.
        let missing_week = current.get_bool("pendingSync") == Some(true)
            && rem.round() == 1.0 && !live_session
            && card.get("sections").and_then(Json::as_array)
                .and_then(|ss| ss.iter().find(|s| s.get_str("id") == Some("gemini-models")))
                .and_then(|s| s.get("buckets")).and_then(Json::as_array)
                .is_some_and(|rows| rows.iter().any(|b| is_5h_bucket(b)
                    && b.get_bool("pendingSync") != Some(true)
                    && b.get_f64("remainingPct") == Some(100.0)
                    && b.get("resetAt").and_then(to_timestamp_ms_json).is_none()));
        let hold = !replenished && (paused || missing_week ||
            (rem < 1.0 && (prior >= 1.0 || rem < prior)));
        if let Some(row) = card.get_mut("sections").and_then(Json::as_array_mut)
            .and_then(|ss| ss.iter_mut().find(|s| s.get_str("id") == Some("gemini-models")))
            .and_then(|s| s.get_mut("buckets")).and_then(Json::as_array_mut)
            .and_then(|bs| bs.iter_mut().find(|b| is_weekly_bucket(b))) {
            row.set("weeklyPaused", Json::from(hold));
        }
    }
}

fn gemini_week(card: &Json) -> Option<&Json> {
    card.get("sections")?.as_array()?.iter().find(|s| s.get_str("id") == Some("gemini-models"))?
        .get("buckets")?.as_array()?.iter().find(|b| is_weekly_bucket(b))
}

fn session_row(card: &Json) -> Option<&Json> {
    card.get("sections")?.as_array()?.iter().find(|s| s.get_str("id") == Some("gemini-models"))?
        .get("buckets")?.as_array()?.iter().find(|b| b.get_str("id") == Some("gemini-5h"))
}

fn valid_session(row: &Json, now: i64) -> bool {
    session_deadline(row).is_some_and(|t| t > now && t - now <= MAX_FIVE_HOUR_RESET_AHEAD_MS)
}

fn session_deadline(row: &Json) -> Option<i64> {
    row.get_f64("remainingPct").is_some_and(|v| (0.0..100.0).contains(&v))
        .then(|| row.get("resetAt").and_then(to_timestamp_ms_json)).flatten()
}

fn card_is_inactive_session(card: &Json) -> bool {
    let is_cached = card.get_str("status") == Some("cached");
    if is_cached {
        return true;
    }
    let live_vault_session = card.get_str("status") == Some("live")
        && card.get_bool("hasPersistentSession") == Some(true);
    if live_vault_session {
        return false;
    }
    card.get_bool("isActiveAccount") == Some(false)
}

// The registry scopes verifiedSession to the provider and account. Never let a
// resetless logout response erase it, even before the active flag changes.
fn reconcile_session(card: &mut Json, saved: Option<&Json>, now: i64) {
    let Some(key) = card.get_str("accountKey") else { return };
    if key.is_empty() || key == "default" || card.get_bool("paidPlan") != Some(true)
        || card.get_str("accountEmail").is_some_and(|e| !e.eq_ignore_ascii_case(key)) { return; }
    let inactive = card_is_inactive_session(card);
    let is_live = card.get_str("status") == Some("live");
    let Some(row) = card.get_mut("sections").and_then(Json::as_array_mut)
        .and_then(|ss| ss.iter_mut().find(|s| s.get_str("id") == Some("gemini-models")))
        .and_then(|s| s.get_mut("buckets")).and_then(Json::as_array_mut)
        .and_then(|bs| bs.iter_mut().find(|b| b.get_str("id") == Some("gemini-5h"))) else {return};
    if row.get_bool("unlimited") == Some(true) { return; }
    let pct = row.get_f64("remainingPct");
    let full = pct == Some(100.0);
    let reset = row.get("resetAt").and_then(to_timestamp_ms_json);
    if let Some(prev) = saved.filter(|r| valid_session(r, now)) {
        let prev_reset = prev.get("resetAt").and_then(to_timestamp_ms_json);
        let live_new_window = is_live && reset.is_some() && reset != prev_reset;
        if !live_new_window && (pct.is_none() || (full && (inactive || reset.is_none() || reset == prev_reset))) {
            let existing_exhausted_at = row.get("exhaustedAt").cloned();
            *row = prev.clone();
            if row.get("exhaustedAt").is_none() {
                if let Some(ex) = existing_exhausted_at {
                    row.set("exhaustedAt", ex);
                }
            }
            row.set("pendingSync", Json::from(true));
            return;
        }
    }
    // Preserve the elapsed timestamp for the UI's estimated refill across polls.
    if inactive && reset.is_none() && (full || pct.is_none()) {
        if let Some(prev) = saved.filter(|r| session_deadline(r).is_some_and(|t| t > 0 && t <= now)) {
            *row = prev.clone();
            row.set("pendingSync", Json::from(true));
            return;
        }
    }
    if full && inactive && reset.is_none() {
        row.set("remainingPct", Json::Null);
        row.set("usedPct", Json::Null);
        row.set("pendingSync", Json::from(true));
    }
}

fn restore_missing_windows(card: &mut Json, old: &Json, key: &str, now: i64) {
    if key == "default" || old.get_str("accountKey") != Some(key)
        || old.get_str("accountEmail").is_some_and(|e| !e.eq_ignore_ascii_case(key))
        || card.get_bool("paidPlan") != Some(true) { return; }
    let inactive = card_is_inactive_session(card);
    let Some(previous) = old.get("sections").and_then(Json::as_array) else { return };
    let Some(sections) = card.get_mut("sections").and_then(Json::as_array_mut) else { return };
    for section in sections {
        let Some(rows) = previous.iter().find(|s| s.get_str("id") == section.get_str("id"))
            .and_then(|s| s.get("buckets")).and_then(Json::as_array) else { continue };
        let Some(buckets) = section.get_mut("buckets").and_then(Json::as_array_mut) else { continue };
        for bucket in buckets {
            // An alternate model can report full quota when the signed-in session disappears.
            let fallback_full = (inactive || bucket.get("resetAt").and_then(to_timestamp_ms_json).is_none())
                && bucket.get_i64("windowSeconds") == Some(18000)
                && bucket.get_f64("remainingPct") == Some(100.0);
            let pending = bucket.get_bool("pendingSync") == Some(true);
            if !pending && !fallback_full { continue; }
            let Some(saved) = rows.iter().find(|r| r.get_str("id") == bucket.get_str("id")
                && r.get_f64("remainingPct").is_some()) else { continue };
            let preserve_session = fallback_full
                && saved.get_f64("remainingPct").is_some_and(|pct| pct < 100.0)
                && saved.get("resetAt").and_then(to_timestamp_ms_json).is_some_and(|t| t > now);
            if !pending && !preserve_session { continue; }
            let verified = saved.get_i64("lastVerifiedAt").or_else(|| old.get_i64("fetchedAt"));
            if !preserve_session && bucket.get_f64("remainingPct").is_some() && bucket.get_i64("lastVerifiedAt") >= verified { continue; }
            *bucket = saved.clone();
            bucket.set("pendingSync", Json::from(true));
            if let Some(at) = verified {
                bucket.set("lastVerifiedAt", Json::from(at));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn missing_week_near_one_percent_needs_idle_session() {
        let provider = AntigravityProvider::new(PathBuf::new(), None);
        let now = 1797696000000i64;
        for (pending, session, expected) in [(true, 100, true), (false, 100, false), (true, 70, false)] {
            let mut card = json_obj! {
                "accountKey" => "test", "status" => "live",
                "sections" => vec![json_obj! {
                    "id" => "gemini-models",
                    "buckets" => vec![
                        json_obj! { "id" => "gemini-5h", "remainingPct" => session },
                        json_obj! { "id" => "gemini-weekly", "remainingPct" => 1.1,
                            "resetAt" => now + 60000, "pendingSync" => pending, "weeklyPaused" => false }
                    ],
                }],
            };
            let old = card.clone();
            provider.track_weekly_pause(&mut card, &old, "test", now);
            assert_eq!(gemini_week(&card).unwrap().get_bool("weeklyPaused"), Some(expected));
        }
    }

    #[test]
    fn weekly_pause_survives_noise_but_not_refill_or_new_window() {
        let now = 1797696000000i64;
        let provider = AntigravityProvider::new(PathBuf::new(), None);
        let key = "test@example.org";
        let sample = |rem: f64, reset: i64, credits: i64| json_obj! {
            "accountKey" => key, "status" => "live", "aiCreditBalance" => credits,
            "sections" => vec![json_obj! {
                "id" => "gemini-models",
                "buckets" => vec![json_obj! {
                    "id" => "gemini-weekly", "remainingPct" => rem, "resetAt" => reset,
                }],
            }],
        };
        let reset = now + 60000;
        let mut old = sample(0.3, reset, 0);
        for rem in [0.7, 1.0, 1.1, 0.9, 1.0] {
            let mut card = sample(rem, reset, 0);
            provider.track_weekly_pause(&mut card, &old, key, now);
            let row = gemini_week(&card).unwrap();
            assert_eq!(row.get_bool("weeklyPaused"), Some(true));
            assert_eq!(row.get_f64("remainingPct"), Some(rem));
            old = card;
        }
        for mut card in [sample(1.0, reset, 20), sample(100.0, reset, 0),
                         sample(70.0, reset + 604800000, 0)] {
            provider.track_weekly_pause(&mut card, &old, key, now);
            assert_ne!(gemini_week(&card).unwrap().get_bool("weeklyPaused"), Some(true));
        }
    }

    #[test]
    fn partial_summary_keeps_only_matching_unexpired_weekly() {
        let now = 1797696000000i64;
        let cache = json_obj! {
            "user" => json_obj! { "userStatus" => json_obj! { "email" => "a@example.org" } },
            "summary" => json_obj! { "groups" => vec![json_obj! {
                "displayName" => "Gemini Models",
                "buckets" => vec![json_obj! {
                    "bucketId" => "gemini-weekly", "remainingFraction" => 0.003,
                    "resetTime" => now + 60000,
                }],
            }] },
        };
        let mut groups = vec![json_obj! { "displayName" => "Claude and GPT models" }];
        restore_gemini_weekly(&mut groups, &cache, "b@example.org", now);
        restore_gemini_weekly(&mut groups, &cache, "a@example.org", now + 60000);
        assert_eq!(groups.len(), 1);
        restore_gemini_weekly(&mut groups, &cache, "a@example.org", now);
        restore_gemini_weekly(&mut groups, &cache, "a@example.org", now);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].get("buckets").unwrap().as_array().unwrap().len(), 1);
    }

    #[test]
    fn saved_session_survives_partial_poll_only_for_matching_account() {
        let mut card = json_obj! { "paidPlan" => true, "sections" => vec![json_obj! {
            "id" => "gemini-models", "buckets" => vec![json_obj! {
                "id" => "gemini-5h", "pendingSync" => true
            }]
        }] };
        let old = json_obj! { "accountKey" => "alice", "sections" => vec![json_obj! {
            "id" => "gemini-models", "buckets" => vec![json_obj! {
                "id" => "gemini-5h", "remainingPct" => 42, "resetAt" => "2026-12-18T00:00:00Z"
            }]
        }] };
        let blank = card.clone();
        restore_missing_windows(&mut card, &old, "bob", 0);
        assert_eq!(card, blank);
        restore_missing_windows(&mut card, &old, "alice", 0);
        let row = &card.get("sections").unwrap().as_array().unwrap()[0].get("buckets").unwrap().as_array().unwrap()[0];
        assert_eq!(row.get_i64("remainingPct"), Some(42));
        assert_eq!(row.get_str("resetAt"), Some("2026-12-18T00:00:00Z"));
    }

    #[test]
    fn logout_cannot_refill_an_unexpired_session() {
        let now = 1800000000000_i64;
        let sample = |pct: i64, active: bool| json_obj! {
            "accountKey" => "alice", "paidPlan" => true, "isActiveAccount" => active,
            "sections" => vec![json_obj! { "id" => "gemini-models", "buckets" => vec![
                json_obj! { "id" => "gemini-5h", "windowSeconds" => 18000,
                    "remainingPct" => pct, "resetAt" => format_iso_utc(now + 60000) }
            ] }]
        };
        let old = sample(0, true);
        for (active, key, at, expected) in [(false, "alice", now, 0), (true, "alice", now, 100),
            (false, "bob", now, 100), (false, "alice", now + 60000, 100)] {
            let mut card = sample(100, active);
            restore_missing_windows(&mut card, &old, key, at);
            let row = &card.get("sections").unwrap().as_array().unwrap()[0]
                .get("buckets").unwrap().as_array().unwrap()[0];
            assert_eq!(row.get_i64("remainingPct"), Some(expected));
            assert_eq!(row.get_bool("pendingSync").unwrap_or(false), expected == 0);
        }
    }

    #[test]
    fn logout_active_then_cached_then_missing_keeps_deadline() {
        let now = 1800000000000_i64;
        let saved = json_obj! { "id" => "gemini-5h", "windowSeconds" => 18000,
            "remainingPct" => 0, "resetAt" => format_iso_utc(now + 60000) };
        let sample = |active: bool, pct: Option<i64>| json_obj! {
            "accountKey" => "alice", "paidPlan" => true, "isActiveAccount" => active,
            "sections" => vec![json_obj! { "id" => "gemini-models", "buckets" => vec![
                json_obj! { "id" => "gemini-5h", "windowSeconds" => 18000, "remainingPct" => pct }
            ] }]
        };
        for (active, pct) in [(true, Some(100)), (false, Some(100)), (false, None)] {
            let mut card = sample(active, pct);
            reconcile_session(&mut card, Some(&saved), now);
            let row = session_row(&card).unwrap();
            assert_eq!(row.get_i64("remainingPct"), Some(0));
            assert_eq!(row.get("resetAt"), saved.get("resetAt"));
        }
        let mut expired = sample(false, Some(100));
        reconcile_session(&mut expired, Some(&saved), now + 60000);
        let row = session_row(&expired).unwrap();
        assert_eq!(row.get_str("resetAt"), saved.get_str("resetAt"));
        assert_eq!(row.get_bool("pendingSync"), Some(true));
    }

    #[test]
    fn logout_preserves_near_zero_exhausted_session_and_exhausted_at() {
        let now = 1_800_000_000_000_i64;
        let reset_iso = format_iso_utc(now + (2 * 3_600 + 21 * 60) * 1_000);
        let exhausted_at = now - 30 * 60 * 1_000;
        let saved = json_obj! {
            "id" => "gemini-5h",
            "windowSeconds" => 18000,
            "remainingPct" => 0.3,
            "usedPct" => 99.7,
            "resetAt" => reset_iso.clone(),
        };
        let mut card = json_obj! {
            "accountKey" => "alice@example.com",
            "accountEmail" => "alice@example.com",
            "paidPlan" => true,
            "status" => "live",
            "hasPersistentSession" => true,
            "isActiveAccount" => false,
            "sections" => vec![json_obj! {
                "id" => "gemini-models",
                "buckets" => vec![json_obj! {
                    "id" => "gemini-5h",
                    "windowSeconds" => 18000,
                    "remainingPct" => 100.0,
                    "usedPct" => 0.0,
                    "resetAt" => Json::Null,
                    "exhaustedAt" => exhausted_at,
                }],
            }],
        };
        reconcile_session(&mut card, Some(&saved), now);
        let row = session_row(&card).expect("5h row");
        assert_eq!(row.get_f64("remainingPct"), Some(0.3));
        assert_eq!(row.get_str("resetAt"), Some(reset_iso.as_str()));
        assert_eq!(row.get_i64("exhaustedAt"), Some(exhausted_at));
        assert_eq!(row.get_bool("pendingSync"), Some(true));
    }

    use super::*;
    use crate::time::{format_iso_utc, parse_date_ms};

    #[test]
    fn saved_ide_plan_conflict_requires_same_email_and_preserves_usage() {
        let dir = std::env::temp_dir().join(format!("uw-saved-ag-plan-{}", now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let provider = AntigravityProvider::new(dir.clone(), Some(dir.clone()));
        let key = "test@example.org";
        let path = dir.join(format!("ag_oauth_{}.json", short_hash(key, 10)));
        let mut card = json_obj! {
            "source" => "local_rpc", "plan" => "Pro", "paidPlan" => true,
            "sections" => vec![json_obj! { "id" => "gemini-models" }]
        };
        let sections = card.get("sections").cloned();
        for email in ["different@example.org", key] {
            let evidence = json_obj! { "user" => json_obj! { "userStatus" => json_obj! {
                "email" => email, "userTier" => json_obj! { "id" => "free-tier" }
            }}};
            write_json_safe(&path, &evidence);
            provider.reconcile_saved_plan(&mut card, key);
            assert_eq!(card.get_bool("paidPlan"), Some(email != key));
            assert_eq!(card.get("sections"), sections.as_ref());
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn free_tier_takes_precedence_over_stale_ide_plan_and_mismatched_account_is_rejected() {
        let user = json_obj! { "userStatus" => json_obj! {
            "email" => "free@example.org",
            "userTier" => json_obj! { "id" => "free-tier" },
            "planStatus" => json_obj! { "planInfo" => json_obj! { "planName" => "Pro" } }
        }};
        let summary = json_obj! { "groups" => vec![json_obj! {
            "displayName" => "Gemini Models",
            "buckets" => vec![json_obj! { "bucketId" => "gemini-weekly", "remainingFraction" => 0.8 }]
        }] };
        let card = AntigravityProvider::normalize(&summary, &user, "local_rpc", &Json::object(), 1).unwrap();
        assert_eq!(card.get_str("plan"), Some("Free"));
        assert_eq!(card.get_bool("paidPlan"), Some(false));
        assert!(card.get("subscription").unwrap().is_null());
        let other = json_obj! { "accountKey" => "other@example.org" };
        assert!(AntigravityProvider::normalize(&summary, &user, "local_rpc", &other, 1).is_none());
    }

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

    #[test]
    fn classifies_load_code_assist_tiers_without_defaulting_to_pro() {
        // Ineligible / unverified personal account (no paidTier, no currentTier, no project)
        let ineligible_load = json_obj! {
            "allowedTiers" => vec![json_obj! {
                "id" => "standard-tier",
                "name" => "Antigravity",
                "isDefault" => true,
            }],
            "ineligibleTiers" => vec![json_obj! {
                "reasonCode" => "VALIDATION_REQUIRED",
                "tierId" => "free-tier",
                "tierName" => "Antigravity",
                "validationErrorMessage" => "Verify your account to continue.",
            }],
            "isWorkspaceUser" => false,
        };
        let t_inel = classify_load_code_assist_tier(&ineligible_load);
        assert_eq!(t_inel.plan_name, "Free");
        assert_eq!(t_inel.tier_id, "free-tier");
        assert!(!t_inel.is_paid);
        assert!(!t_inel.eligible);
        assert_eq!(
            t_inel.status_detail.as_deref(),
            Some("Free plan · Verify your account to continue")
        );
        let excluded = classify_load_code_assist_tier(&json_obj! {
            "ineligibleTiers" => vec![json_obj! { "tierId" => "free-tier" }]
        });
        assert!(excluded.eligible);
        assert!(excluded.tier_id.is_empty());
        assert_eq!(excluded.plan_name, "Unknown");

        // Empty loadCodeAssist payload must never default to Pro
        let empty_load = json_obj! { "isWorkspaceUser" => false };
        let t_empty = classify_load_code_assist_tier(&empty_load);
        assert_eq!(t_empty.plan_name, "Free");
        assert!(!t_empty.is_paid);
        assert!(!t_empty.eligible);

        // Eligible Free account
        let free_load = json_obj! {
            "currentTier" => json_obj! { "id" => "free-tier", "name" => "Antigravity" },
            "cloudaicompanionProject" => "aicode-consumers",
        };
        let t_free = classify_load_code_assist_tier(&free_load);
        assert_eq!(t_free.plan_name, "Free");
        assert_eq!(t_free.tier_id, "free-tier");
        assert!(!t_free.is_paid);
        assert!(t_free.eligible);
        assert!(t_free.status_detail.is_none());

        // Pro account (has both currentTier=free-tier and paidTier=g1-pro-tier)
        let pro_load = json_obj! {
            "currentTier" => json_obj! { "id" => "free-tier", "name" => "Antigravity" },
            "paidTier" => json_obj! { "id" => "g1-pro-tier", "name" => "Google AI Pro" },
            "cloudaicompanionProject" => "aicode-consumers",
        };
        let t_pro = classify_load_code_assist_tier(&pro_load);
        assert_eq!(t_pro.plan_name, "Pro");
        assert_eq!(t_pro.tier_id, "g1-pro-tier");
        assert!(t_pro.is_paid);
        assert!(t_pro.eligible);

        // Ultra account
        let ultra_load = json_obj! {
            "paidTier" => json_obj! { "id" => "g1-ultra-tier", "name" => "Google AI Ultra" },
            "cloudaicompanionProject" => "aicode-consumers",
        };
        let t_ultra = classify_load_code_assist_tier(&ultra_load);
        assert_eq!(t_ultra.plan_name, "Ultra");
        assert!(t_ultra.is_paid);
        assert!(t_ultra.eligible);
    }

    #[test]
    fn free_weekly_reset_is_not_mislabeled_as_5h_and_disabled_3p_omitted() {
        let now = parse_date_ms("2026-12-14T18:50:00Z").unwrap();
        let models_json = json_obj! {
            "models" => json_obj! {
                "gemini-3-flash" => json_obj! {
                    "quotaInfo" => json_obj! {
                        "remainingFraction" => 1.0,
                        "resetTime" => "2026-12-21T18:50:25Z",
                    }
                },
                "claude-opus-5-5-disabled" => json_obj! {
                    "quotaInfo" => Json::Null,
                },
                "claude-sonnet-5-5-disabled" => json_obj! {
                    "quotaInfo" => Json::Null,
                },
            }
        };
        let summary_json = json_obj! {
            "groups" => vec![
                json_obj! {
                    "displayName" => "Gemini Models",
                    "buckets" => vec![json_obj! {
                        "bucketId" => "gemini-weekly",
                        "displayName" => "Weekly Limit Remaining",
                        "window" => "weekly",
                        "resetTime" => "2026-12-21T18:50:24Z",
                        "remainingFraction" => 1.0,
                    }],
                },
                json_obj! {
                    "displayName" => "Claude and GPT models",
                    "buckets" => vec![
                        json_obj! {
                            "bucketId" => "3p-weekly",
                            "displayName" => "Weekly Limit Remaining",
                            "remainingFraction" => 1.0,
                        },
                        json_obj! {
                            "bucketId" => "3p-5h",
                            "displayName" => "Five Hour Limit Remaining",
                            "remainingFraction" => 1.0,
                        },
                    ],
                },
            ]
        };

        let groups =
            assemble_t3_oauth_groups(Some(&models_json), Some(&summary_json), None, now);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].get_str("displayName"), Some("Gemini Models"));
        let bks = groups[0].get("buckets").unwrap().as_array().unwrap();
        assert_eq!(bks.len(), 1);
        assert_eq!(bks[0].get_str("bucketId"), Some("gemini-weekly"));
    }

    #[test]
    fn normalize_renders_free_ineligible_card_without_quota_or_paid_flag() {
        let now = parse_date_ms("2026-12-14T18:50:00Z").unwrap();
        let summary = json_obj! { "groups" => Json::array() };
        let user = json_obj! {
            "userStatus" => json_obj! {
                "email" => "freeuser@gmail.com",
                "planStatus" => json_obj! {
                    "planInfo" => json_obj! { "planName" => "Free" }
                },
                "userTier" => json_obj! { "id" => "free-tier" }
            }
        };
        let meta = json_obj! {
            "accountKey" => "freeuser@gmail.com",
            "sourceLabel" => "T3 Code",
            "statusDetail" => "Free plan · Verify your account to continue",
        };
        let card = AntigravityProvider::normalize(&summary, &user, "t3_oauth", &meta, now)
            .expect("free ineligible card");
        assert_eq!(card.get_str("plan"), Some("Free"));
        assert_eq!(card.get_bool("paidPlan"), Some(false));
        assert_eq!(
            card.get_str("statusDetail"),
            Some("Free plan · Verify your account to continue")
        );
        assert!(card.get("sections").unwrap().as_array().unwrap().is_empty());
        assert!(card.get("subscription").unwrap().is_null());

        // Generic "Antigravity" planName with free-tier userTier id must still normalize as Free
        let summary_with_bucket = json_obj! {
            "groups" => vec![json_obj! {
                "displayName" => "Gemini Models",
                "buckets" => vec![json_obj! {
                    "bucketId" => "gemini-weekly",
                    "displayName" => "Weekly Limit Remaining",
                    "remainingFraction" => 0.8,
                }],
            }]
        };
        let user_generic = json_obj! {
            "userStatus" => json_obj! {
                "email" => "freeuser@gmail.com",
                "planStatus" => json_obj! {
                    "planInfo" => json_obj! { "planName" => "Antigravity" }
                },
                "userTier" => json_obj! { "id" => "free-tier" }
            }
        };
        let card2 = AntigravityProvider::normalize(
            &summary_with_bucket,
            &user_generic,
            "local_rpc",
            &Json::object(),
            now,
        )
        .expect("free tier card");
        assert_eq!(card2.get_str("plan"), Some("Free"));
        assert_eq!(card2.get_bool("paidPlan"), Some(false));
    }

    #[test]
    fn gemini_4_model_groups_and_agy_cli_usage_parse_5h_and_weekly_accurately() {
        let now = parse_date_ms("2026-12-16T01:00:00Z").unwrap();
        // fetchAvailableModels returning placeholder IDs with Gemini 4 display names
        let models_json = json_obj! {
            "models" => json_obj! {
                "MODEL_PLACEHOLDER_M532" => json_obj! {
                    "displayName" => "Gemini 4 Neon (High)",
                    "quotaInfo" => json_obj! {
                        "remainingFraction" => 0.44876,
                        "resetTime" => "2026-12-16T03:08:25Z",
                    }
                },
                "MODEL_PLACEHOLDER_M427" => json_obj! {
                    "displayName" => "Gemini 4 Carbon (High)",
                    "quotaInfo" => json_obj! {
                        "remainingFraction" => 0.44876,
                        "resetTime" => "2026-12-16T03:08:25Z",
                    }
                },
                "MODEL_PLACEHOLDER_M525" => json_obj! {
                    "displayName" => "Gemini 4 Hydrogen (High)",
                    "quotaInfo" => json_obj! {
                        "remainingFraction" => 0.44876,
                        "resetTime" => "2026-12-16T03:08:25Z",
                    }
                },
                "MODEL_PLACEHOLDER_M400" => json_obj! {
                    "displayName" => "Claude Opus 5.5 (Low)",
                    "quotaInfo" => json_obj! {
                        "remainingFraction" => 1.0,
                        "resetTime" => "2026-12-16T06:01:15Z",
                    }
                },
            }
        };
        let summary_json = json_obj! {
            "groups" => vec![
                json_obj! {
                    "displayName" => "Gemini Models",
                    "buckets" => vec![
                        json_obj! {
                            "bucketId" => "gemini-weekly",
                            "displayName" => "Weekly Limit Remaining",
                            "window" => "weekly",
                            "remainingFraction" => 0.4551,
                            "resetTime" => "2026-12-20T08:12:26Z",
                        },
                        json_obj! {
                            "bucketId" => "gemini-5h",
                            "displayName" => "Five Hour Limit Remaining",
                            "window" => "5h",
                            "remainingFraction" => 0.44876,
                            "resetTime" => "2026-12-16T03:08:25Z",
                        },
                    ],
                },
            ]
        };

        let groups =
            assemble_t3_oauth_groups(Some(&models_json), Some(&summary_json), None, now);
        assert_eq!(groups.len(), 1);
        let bks = groups[0].get("buckets").unwrap().as_array().unwrap();
        assert_eq!(bks.len(), 2);
        assert!(bks.iter().any(|b| b.get_str("bucketId") == Some("gemini-5h")));
        assert!(bks.iter().any(|b| b.get_str("bucketId") == Some("gemini-weekly")));

        // agy usage --json conversion
        let cli_usage = json_obj! {
            "status" => "SUCCESS",
            "command" => json_obj! {
                "name" => "usage",
                "data" => json_obj! {
                    "groups" => vec![
                        json_obj! {
                            "name" => "Gemini Models",
                            "buckets" => vec![
                                json_obj! {
                                    "id" => "gemini-weekly",
                                    "name" => "Weekly Limit Remaining",
                                    "window" => "weekly",
                                    "remaining_fraction" => 0.4333,
                                    "reset_time" => "2026-12-20T08:12:26Z",
                                },
                                json_obj! {
                                    "id" => "gemini-5h",
                                    "name" => "Five Hour Limit Remaining",
                                    "window" => "5h",
                                    "remaining_fraction" => 0.3715,
                                    "reset_time" => "2026-12-16T03:08:25Z",
                                },
                            ],
                        }
                    ]
                }
            }
        };
        let converted = convert_agy_cli_usage_to_summary(&cli_usage).expect("cli summary");
        let card = AntigravityProvider::normalize(
            &converted,
            &json_obj! { "userStatus" => json_obj! { "email" => "user@example.com" } },
            "agy_cli",
            &json_obj! { "accountKey" => "user@example.com", "sourceLabel" => "CLI" },
            now,
        )
        .expect("normalized cli card");
        assert_eq!(card.get_str("plan"), Some("CLI"));
        assert_eq!(card.get_str("status"), Some("live"));
        let secs = card.get("sections").unwrap().as_array().unwrap();
        let cbks = secs[0].get("buckets").unwrap().as_array().unwrap();
        assert_eq!(cbks[0].get_str("id"), Some("gemini-5h"));
        assert_eq!(cbks[0].get_f64("remainingPct"), Some(37.2));
        assert_eq!(cbks[1].get_str("id"), Some("gemini-weekly"));
        assert_eq!(cbks[1].get_f64("remainingPct"), Some(43.3));
        assert_eq!(
            parse_cli_login_email("Signed in as User@Example.com (Google OAuth)."),
            Some("user@example.com".to_string())
        );
    }

    #[test]
    fn hub_filename_port_prefilter_skips_unlistening_hubs() {
        assert_eq!(parse_hub_filename_port("hub_57305.json"), Some(57305));
        assert_eq!(parse_hub_filename_port("hub_0.json"), None);
        assert_eq!(parse_hub_filename_port("hub_abc.json"), None);
        assert_eq!(parse_hub_filename_port("other_57305.json"), None);

        let mut listening: HashMap<u16, Vec<u32>> = HashMap::new();
        listening.insert(57305, vec![1234]);
        listening.insert(11678, vec![5678]);
        assert!(hub_port_might_be_listening(57305, &listening));
        assert!(hub_port_might_be_listening(11679, &listening)); // httpsPort = httpPort - 1
        assert!(!hub_port_might_be_listening(40000, &listening));
    }

    struct XorTestStorage;
    impl crate::core::account_registry::TokenStorage for XorTestStorage {
        fn is_available(&self) -> bool {
            true
        }
        fn encrypt(&self, plaintext: &str) -> Option<Vec<u8>> {
            Some(plaintext.bytes().map(|b| b ^ 0x5A).collect())
        }
        fn decrypt(&self, ciphertext: &[u8]) -> Option<String> {
            String::from_utf8(ciphertext.iter().map(|b| b ^ 0x5A).collect()).ok()
        }
    }

    #[test]
    fn harvests_t3_and_unified_cli_oauth_sessions_with_refresh_and_client_metadata() {
        let dir = std::env::temp_dir().join(format!(
            "uw-ag-harvest-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let home = dir.join("home");
        let cache = dir.join("cache");
        fs::create_dir_all(&cache).unwrap();

        let acp_tok = home
            .join(".t3")
            .join("userdata")
            .join("providers")
            .join("antigravity")
            .join("profile_1")
            .join("antigravity-acp")
            .join("antigravity-oauth-token");
        write_json_safe(
            &acp_tok,
            &json_obj! {
                "token" => json_obj! {
                    "access_token" => "ya29.t3-access",
                    "refresh_token" => "1//t3-refresh",
                    "expiry" => "2099-05-01T00:00:00Z",
                },
                "client_id" => "t3-client-id",
                "client_secret" => "t3-client-secret",
                "id_token_email" => "T3User@Example.com",
            },
        );

        // Stale usage-home for a different email inside the same T3 profile must NOT be harvested
        let stale_usage_tok = home
            .join(".t3")
            .join("userdata")
            .join("providers")
            .join("antigravity")
            .join("profile_1")
            .join("usage-home")
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token");
        write_json_safe(
            &stale_usage_tok,
            &json_obj! {
                "token" => json_obj! {
                    "access_token" => "ya29.stale-other",
                    "refresh_token" => "1//stale-other",
                    "expiry" => "2099-06-01T00:00:00Z",
                },
                "id_token_email" => "other@example.com",
            },
        );

        let cli_tok = home
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token");
        write_json_safe(
            &cli_tok,
            &json_obj! {
                "token" => json_obj! {
                    "access_token" => "ya29.cli-access",
                    "refresh_token" => "1//cli-refresh",
                    "expiry" => "2099-07-01T00:00:00Z",
                },
                "id_token_email" => "CliUser@Example.com",
            },
        );

        let provider = AntigravityProvider::new(cache.clone(), Some(home.clone()));
        let t3_list = provider.discover_t3_antigravity_tokens();
        assert_eq!(t3_list.len(), 1);
        assert_eq!(t3_list[0].email, "t3user@example.com");
        assert_eq!(t3_list[0].refresh_token.as_deref(), Some("1//t3-refresh"));
        assert_eq!(t3_list[0].client_id.as_deref(), Some("t3-client-id"));
        assert_eq!(t3_list[0].client_secret.as_deref(), Some("t3-client-secret"));
        assert_eq!(t3_list[0].source_path.as_deref(), Some(acp_tok.as_path()));

        let vault = SessionVault::new(cache.clone(), Box::new(XorTestStorage));
        provider.harvest_local_sessions(&vault);

        let rec_t3 = vault
            .get("antigravity", "t3user@example.com")
            .expect("t3 account harvested");
        assert_eq!(rec_t3.secret.access_token, "ya29.t3-access");
        assert_eq!(rec_t3.secret.refresh_token.as_deref(), Some("1//t3-refresh"));
        assert_eq!(rec_t3.secret.client_id.as_deref(), Some("t3-client-id"));
        assert_eq!(
            rec_t3.secret.client_secret.as_deref(),
            Some("t3-client-secret")
        );
        assert_eq!(rec_t3.meta.source_kind, CredentialSourceKind::ExternalProfile);
        assert_eq!(rec_t3.meta.source_path.as_deref(), Some(acp_tok.as_path()));
        assert!(vault.get("antigravity", "other@example.com").is_none());

        let rec_cli = vault
            .get("antigravity", "cliuser@example.com")
            .expect("cli account harvested");
        assert_eq!(rec_cli.secret.access_token, "ya29.cli-access");
        assert_eq!(
            rec_cli.secret.refresh_token.as_deref(),
            Some("1//cli-refresh")
        );
        assert_eq!(rec_cli.meta.source_kind, CredentialSourceKind::ActiveCliFile);
        assert_eq!(rec_cli.meta.source_path.as_deref(), Some(cli_tok.as_path()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn fetch_all_with_vault_merges_vaulted_live_accounts_and_sets_ping_session_flags() {
        let dir = std::env::temp_dir().join(format!(
            "uw-ag-vault-live-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let home = dir.join("home");
        let cache = dir.join("cache");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&cache).unwrap();

        let now = now_ms();
        let vaulted_email = "vaulted@example.com";
        let ide_only_email = "ideonly@example.com";

        let vault = SessionVault::new(cache.clone(), Box::new(XorTestStorage));
        assert!(vault.upsert(SessionRecord {
            meta: SessionMeta {
                provider_type: "antigravity".to_string(),
                account_key: vaulted_email.to_string(),
                email: Some(vaulted_email.to_string()),
                name: Some("Vaulted User".to_string()),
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
                access_token: "ya29.vaulted-live".to_string(),
                refresh_token: Some("1//vaulted-rt".to_string()),
                expires_at: Some(now + 3_600_000),
                ..SessionSecret::default()
            },
        }));

        // Populate fresh ag_oauth_<hash>.json cache for vaulted@example.com so no live Google
        // HTTPS calls are needed during unit tests while exercising the full vaulted live path.
        let oauth_cache = cache.join(format!("ag_oauth_{}.json", short_hash(vaulted_email, 10)));
        let reset_iso = format_iso_utc(now + 4 * 3_600_000);
        let weekly_iso = format_iso_utc(now + 5 * 86_400_000);
        write_json_safe(
            &oauth_cache,
            &json_obj! {
                "fetchedAt" => now - 2_000,
                "summary" => json_obj! {
                    "groups" => vec![json_obj! {
                        "displayName" => "Gemini Models",
                        "buckets" => vec![
                            json_obj! {
                                "bucketId" => "gemini-5h",
                                "displayName" => "Five Hour Limit Remaining",
                                "remainingFraction" => 0.88,
                                "resetTime" => reset_iso.clone(),
                            },
                            json_obj! {
                                "bucketId" => "gemini-weekly",
                                "displayName" => "Weekly Limit Remaining",
                                "remainingFraction" => 0.75,
                                "resetTime" => weekly_iso,
                            },
                        ],
                    }],
                },
                "user" => json_obj! {
                    "userStatus" => json_obj! {
                        "email" => vaulted_email,
                        "planStatus" => json_obj! { "planInfo" => json_obj! { "planName" => "Pro" } },
                        "userTier" => json_obj! { "id" => "g1-pro-tier" },
                    }
                },
            },
        );

        // Remember BOTH accounts in AccountRegistry (simulating previously signed-in IDE sessions).
        let mut reg = AccountRegistry::new(cache.clone(), None);
        let make_remembered_snap = |email: &str| {
            json_obj! {
                "id" => format!("antigravity:{}", short_hash(email, 8)),
                "providerType" => "antigravity",
                "name" => "Antigravity",
                "plan" => "Pro",
                "paidPlan" => true,
                "accountKey" => email,
                "accountEmail" => email,
                "accountLabel" => email,
                "status" => "live",
                "sections" => vec![json_obj! {
                    "id" => "gemini-models",
                    "label" => "Gemini Models",
                    "buckets" => vec![json_obj! {
                        "id" => "gemini-weekly",
                        "label" => "Weekly",
                        "remainingPct" => 50.0,
                        "usedPct" => 50.0,
                    }],
                }],
            }
        };
        reg.upsert(
            "antigravity",
            vaulted_email,
            json_obj! {
                "email" => vaulted_email,
                "lastSnapshot" => make_remembered_snap(vaulted_email),
            },
            now - 60_000,
        );
        reg.upsert(
            "antigravity",
            ide_only_email,
            json_obj! {
                "email" => ide_only_email,
                "lastSnapshot" => make_remembered_snap(ide_only_email),
            },
            now - 60_000,
        );

        let provider = AntigravityProvider::new(cache.clone(), Some(home));
        let (cards, _, _) = provider.fetch_all_with_vault(
            &mut reg,
            Some(&vault),
            &AntigravityFetchOpts::default(),
        );

        assert_eq!(cards.len(), 2);
        let v_card = cards
            .iter()
            .find(|c| c.get_str("accountKey") == Some(vaulted_email))
            .expect("vaulted card");
        assert_eq!(v_card.get_str("status"), Some("live"));
        assert_ne!(
            v_card.get_str("statusDetail"),
            Some("Inactive · switch account in IDE to refresh")
        );
        assert_eq!(v_card.get_bool("supportsPing"), Some(true));
        assert_eq!(v_card.get_bool("hasPersistentSession"), Some(true));
        assert!(v_card.get("sessionAuthError").unwrap().is_null());

        let ide_card = cards
            .iter()
            .find(|c| c.get_str("accountKey") == Some(ide_only_email))
            .expect("ide-only remembered card");
        assert_eq!(ide_card.get_str("status"), Some("cached"));
        assert_eq!(
            ide_card.get_str("statusDetail"),
            Some("Inactive · switch account in IDE to refresh")
        );
        assert_eq!(ide_card.get_bool("supportsPing"), Some(true));
        assert_eq!(ide_card.get_bool("hasPersistentSession"), Some(false));
        assert!(ide_card.get("sessionAuthError").unwrap().is_null());

        // Setting an auth_error on the vault record flips hasPersistentSession -> false and surfaces sessionAuthError
        assert!(vault.set_auth_error(
            "antigravity",
            vaulted_email,
            Some("Session expired · sign in again".to_string())
        ));
        let mut check_card = v_card.clone();
        AntigravityProvider::annotate_card_session_meta(&mut check_card, Some(&vault), now);
        assert_eq!(check_card.get_bool("supportsPing"), Some(true));
        assert_eq!(check_card.get_bool("hasPersistentSession"), Some(false));
        assert_eq!(
            check_card.get_str("sessionAuthError"),
            Some("Session expired · sign in again")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn live_vaulted_card_keeps_idle_100_and_post_ping_new_reset_at_unclobbered() {
        let now = 1_800_000_000_000_i64;
        let email = "vaulted@example.com";

        let dir = std::env::temp_dir().join(format!(
            "uw-ag-vault-reconcile-{}-{}",
            std::process::id(),
            now_ms()
        ));
        let cache = dir.join("cache");
        fs::create_dir_all(&cache).unwrap();

        let vault = SessionVault::new(cache.clone(), Box::new(XorTestStorage));
        assert!(vault.upsert(SessionRecord {
            meta: SessionMeta {
                provider_type: "antigravity".to_string(),
                account_key: email.to_string(),
                email: Some(email.to_string()),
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
                access_token: "ya29.live".to_string(),
                refresh_token: Some("1//rt".to_string()),
                expires_at: Some(now + 3_600_000),
                ..SessionSecret::default()
            },
        }));

        // 1. Idle live vaulted card (`isActiveAccount: false`, `remainingPct: 100.0`, `resetAt: null`)
        //    must NOT be wiped to `null` / `pendingSync: true` by `reconcile_session`.
        let mut idle_card = json_obj! {
            "accountKey" => email,
            "accountEmail" => email,
            "paidPlan" => true,
            "isActiveAccount" => false,
            "status" => "live",
            "sections" => vec![json_obj! {
                "id" => "gemini-models",
                "buckets" => vec![json_obj! {
                    "id" => "gemini-5h",
                    "windowSeconds" => 18000,
                    "remainingPct" => 100.0,
                    "usedPct" => 0.0,
                    "resetAt" => Json::Null,
                }],
            }],
        };
        AntigravityProvider::annotate_card_session_meta(&mut idle_card, Some(&vault), now);
        reconcile_session(&mut idle_card, None, now);
        let idle_row = session_row(&idle_card).expect("5h row");
        assert_eq!(idle_row.get_f64("remainingPct"), Some(100.0));
        assert_ne!(idle_row.get_bool("pendingSync"), Some(true));

        // 2. Post-ping live vaulted card (`remainingPct: 100.0` after a 1-token ping, with a fresh
        //    5h `resetAt` different from an older `verifiedSession` / `lastSnapshot`) must keep
        //    its new `resetAt` and `pendingSync != true` so `extract_timer_probe` verifies `started`!
        let prev_reset = format_iso_utc(now + 120_000);
        let new_reset = format_iso_utc(now + 5 * 3_600_000);
        let saved_session = json_obj! {
            "id" => "gemini-5h",
            "windowSeconds" => 18000,
            "remainingPct" => 65.0,
            "usedPct" => 35.0,
            "resetAt" => prev_reset.clone(),
        };
        let old_snapshot = json_obj! {
            "accountKey" => email,
            "accountEmail" => email,
            "paidPlan" => true,
            "status" => "live",
            "sections" => vec![json_obj! {
                "id" => "gemini-models",
                "buckets" => vec![saved_session.clone()],
            }],
        };
        let mut pinged_card = json_obj! {
            "accountKey" => email,
            "accountEmail" => email,
            "paidPlan" => true,
            "isActiveAccount" => false,
            "status" => "live",
            "sections" => vec![json_obj! {
                "id" => "gemini-models",
                "buckets" => vec![json_obj! {
                    "id" => "gemini-5h",
                    "windowSeconds" => 18000,
                    "remainingPct" => 100.0,
                    "usedPct" => 0.0,
                    "resetAt" => new_reset.clone(),
                }],
            }],
        };
        AntigravityProvider::annotate_card_session_meta(&mut pinged_card, Some(&vault), now);
        restore_missing_windows(&mut pinged_card, &old_snapshot, email, now);
        reconcile_session(&mut pinged_card, Some(&saved_session), now);

        let pinged_row = session_row(&pinged_card).expect("post-ping 5h row");
        assert_eq!(pinged_row.get_f64("remainingPct"), Some(100.0));
        assert_eq!(pinged_row.get_str("resetAt"), Some(new_reset.as_str()));
        assert_ne!(pinged_row.get_bool("pendingSync"), Some(true));

        let probe = crate::core::account_ping::extract_timer_probe(&pinged_card, now);
        assert!(probe.timer_active);
        assert_eq!(probe.bucket_id.as_deref(), Some("gemini-5h"));

        // 3. Contrast: non-vaulted cached/inactive card with resetless 100% STILL preserves saved session.
        let mut cached_card = json_obj! {
            "accountKey" => email,
            "accountEmail" => email,
            "paidPlan" => true,
            "isActiveAccount" => false,
            "status" => "cached",
            "sections" => vec![json_obj! {
                "id" => "gemini-models",
                "buckets" => vec![json_obj! {
                    "id" => "gemini-5h",
                    "windowSeconds" => 18000,
                    "remainingPct" => 100.0,
                }],
            }],
        };
        AntigravityProvider::annotate_card_session_meta(&mut cached_card, None, now);
        reconcile_session(&mut cached_card, Some(&saved_session), now);
        let cached_row = session_row(&cached_card).expect("cached 5h row");
        assert_eq!(cached_row.get_f64("remainingPct"), Some(65.0));
        assert_eq!(cached_row.get_str("resetAt"), Some(prev_reset.as_str()));
        assert_eq!(cached_row.get_bool("pendingSync"), Some(true));

        let _ = fs::remove_dir_all(&dir);
    }
}
