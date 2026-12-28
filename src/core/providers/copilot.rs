//! GitHub Copilot Provider
//!
//! Queries the live quota endpoint `https://api.github.com/copilot_internal/user`
//! which returns `quota_snapshots` (`premium_interactions`, `chat`, `completions`)
//! with exact `remaining`, `entitlement`, `percent_remaining`, `unlimited`, and
//! `quota_reset_date_utc`.
//!
//! - Skips snapshots with `has_quota === false` and `unlimited !== true`.
//! - Zero fake 100% fallback when unauthenticated or without a Copilot subscription.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use crate::core::providers::DiscoveredLocalAccount;
use crate::json::Json;
use crate::json_obj;
use crate::time::{
    add_utc_months_clamped, format_duration_ms, format_iso_utc, now_ms, to_iso_string_json,
    to_timestamp_ms_str,
};
use crate::utils::{
    clamp_pct, clear_backoff, format_int_commas, home_dir, is_jwt_expired, parse_retry_after,
    read_backoff, read_json_safe, record_backoff, write_json_safe,
};
use crate::platform::crypto::read_os_generic_secret;
use crate::platform::http::json_request;
use crate::platform::paths::{user_config_root, user_local_data_root};
use crate::platform::process::run_hidden_cmd;

const SHORT_CACHE_MS: i64 = 180 * 1000;
const GH_TOKEN_CACHE_MS: i64 = 15 * 60 * 1000;
const NEGATIVE_NO_SUB_CACHE_MS: i64 = 30 * 60 * 1000;
const COPILOT_BILLING_URL: &str = "https://github.com/settings/billing";

static GH_CLI_TOKEN_CACHE: OnceLock<Mutex<Option<(i64, Option<(String, Option<String>)>)>>> =
    OnceLock::new();
static NO_SUB_NEGATIVE_CACHE: OnceLock<Mutex<HashMap<PathBuf, i64>>> = OnceLock::new();

/// Reads `gh` CLI credentials directly from `hosts.yml` and/or OS Credential Manager
/// (`gh:github.com:<user>`) in <0.2ms with zero `gh.exe` subprocess spawns.
fn read_gh_token_direct() -> Option<(String, Option<String>)> {
    let mut yml_candidates = Vec::new();
    if let Ok(gh_cfg) = std::env::var("GH_CONFIG_DIR") {
        let trimmed = gh_cfg.trim();
        if !trimmed.is_empty() {
            yml_candidates.push(PathBuf::from(trimmed).join("hosts.yml"));
        }
    }
    yml_candidates.push(user_config_root(None).join("GitHub CLI").join("hosts.yml"));
    yml_candidates.push(home_dir().join(".config").join("gh").join("hosts.yml"));

    let mut active_user: Option<String> = None;
    for path in yml_candidates {
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        let mut in_github = false;
        let mut found_tok: Option<String> = None;
        for raw_line in content.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if !raw_line.starts_with(' ') && !raw_line.starts_with('\t') {
                in_github = trimmed.eq_ignore_ascii_case("github.com:");
                continue;
            }
            if !in_github {
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("oauth_token:") {
                let tok = rest.trim().trim_matches(|c| c == '"' || c == '\'');
                if !tok.is_empty() {
                    found_tok = Some(tok.to_string());
                }
            } else if let Some(rest) = trimmed.strip_prefix("user:") {
                let u = rest.trim().trim_matches(|c| c == '"' || c == '\'');
                if !u.is_empty() {
                    active_user = Some(u.to_string());
                }
            }
        }
        if let Some(tok) = found_tok {
            return Some((tok, active_user));
        }
        if active_user.is_some() {
            break;
        }
    }

    // Native OS Credential Manager lookup (`gh:github.com:<user>` / `gh:github.com:`).
    if let Some(ref user) = active_user {
        if let Some(tok) = read_os_generic_secret("gh:github.com", Some(user)) {
            let cleaned = tok.trim();
            if cleaned.starts_with("gh") {
                return Some((cleaned.to_string(), Some(user.clone())));
            }
        }
    }
    if let Some(tok) = read_os_generic_secret("gh:github.com", Some("")) {
        let cleaned = tok.trim();
        if cleaned.starts_with("gh") {
            return Some((cleaned.to_string(), active_user));
        }
    }
    if let Some(tok) = read_os_generic_secret("gh:github.com", None) {
        let cleaned = tok.trim();
        if cleaned.starts_with("gh") {
            return Some((cleaned.to_string(), active_user));
        }
    }
    None
}

const SNAPSHOT_ORDER: [(&str, &str); 3] = [
    ("premium_interactions", "Premium Requests"),
    ("chat", "Chat"),
    ("completions", "Completions"),
];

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

fn format_count_en_us(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 9_007_199_254_740_992.0 {
        format_int_commas(n as i64)
    } else {
        let int_part = n.trunc() as i64;
        let formatted = format!("{}", n);
        if let Some(dot) = formatted.find('.') {
            format!("{}{}", format_int_commas(int_part), &formatted[dot..])
        } else {
            format_int_commas(n.round() as i64)
        }
    }
}

pub fn format_copilot_plan(plan: Option<&str>, sku: Option<&str>) -> String {
    let raw = non_empty_str(plan)
        .or_else(|| non_empty_str(sku))
        .unwrap_or("")
        .to_ascii_lowercase();
    if raw.contains("enterprise") {
        "Enterprise".to_string()
    } else if raw.contains("business") {
        "Business".to_string()
    } else if raw.contains("pro_plus") || raw.contains("pro+") {
        "Pro+".to_string()
    } else if raw.contains("free") {
        "Free".to_string()
    } else if raw.contains("individual") || raw.contains("pro") {
        "Individual".to_string()
    } else {
        "Copilot".to_string()
    }
}

pub struct CopilotProvider {
    pub id: &'static str,
    pub cache_dir: PathBuf,
    pub home_dir: Option<PathBuf>,
    pub explicit_token: Option<String>,
    pub cache_path: PathBuf,
    pub backoff_path: PathBuf,
}

impl CopilotProvider {
    pub fn new(
        cache_dir: PathBuf,
        home_dir: Option<PathBuf>,
        explicit_token: Option<String>,
    ) -> Self {
        let cleaned_token = explicit_token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let cache_path = cache_dir.join("copilot_usage.json");
        let backoff_path = cache_dir.join("copilot_backoff.json");
        Self {
            id: "copilot",
            cache_dir,
            home_dir,
            explicit_token: cleaned_token,
            cache_path,
            backoff_path,
        }
    }

    pub fn discover_local_accounts(&self, now: i64) -> Vec<DiscoveredLocalAccount> {
        self.session(now).map(|(_, item)| item).into_iter().collect()
    }

    fn session(&self, now: i64) -> Option<(String, DiscoveredLocalAccount)> {
        let mut found: Option<(String, Option<String>, &'static str)> = None;

        if let Some(ref tok) = self.explicit_token {
            found = Some((tok.clone(), None, "Config"));
        }

        if found.is_none() && self.home_dir.is_none() {
            for var in ["GITHUB_COPILOT_TOKEN", "GITHUB_TOKEN", "GH_TOKEN"] {
                if let Ok(v) = std::env::var(var) {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        found = Some((trimmed.to_string(), None, "Env"));
                        break;
                    }
                }
            }
        }

        if found.is_none() {
            let mut dirs: Vec<PathBuf> = Vec::new();
            if let Some(ref custom_home) = self.home_dir {
                dirs.push(user_local_data_root(Some(custom_home)).join("github-copilot"));
                dirs.push(user_config_root(Some(custom_home)).join("github-copilot"));
                dirs.push(custom_home.join(".config").join("github-copilot"));
            } else {
                let home = home_dir();
                dirs.push(user_local_data_root(None).join("github-copilot"));
                dirs.push(user_config_root(None).join("github-copilot"));
                dirs.push(home.join(".config").join("github-copilot"));
            }

            'outer: for dir in dirs {
                for file in ["hosts.json", "apps.json"] {
                    let Some(parsed) = read_json_safe(&dir.join(file)) else {
                        continue;
                    };
                    let Some(entries) = parsed.as_object() else {
                        continue;
                    };
                    for (_, entry) in entries {
                        if let Some(tok) = entry
                            .get_str("oauth_token")
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            let user = non_empty_str(entry.get_str("user")).map(String::from);
                            found = Some((tok.to_string(), user, "GitHub Copilot"));
                            break 'outer;
                        }
                    }
                }
            }
        }

        if found.is_none() && self.home_dir.is_none() {
            // 1. Direct zero-subprocess read from `hosts.yml` + OS Credential Manager.
            if let Some((gh_tok, gh_user)) = read_gh_token_direct() {
                found = Some((gh_tok, gh_user, "GitHub CLI"));
            } else {
                // 2. Cached fallback to `gh auth token` (15-min TTL for both hits and misses).
                let cache = GH_CLI_TOKEN_CACHE.get_or_init(|| Mutex::new(None));
                let cached_hit = cache
                    .lock()
                    .ok()
                    .and_then(|g| {
                        g.as_ref()
                            .filter(|(ts, _)| now - *ts < GH_TOKEN_CACHE_MS)
                            .map(|(_, val)| val.clone())
                    });
                let resolved = match cached_hit {
                    Some(v) => v,
                    None => {
                        let out =
                            run_hidden_cmd(Path::new("gh"), &["auth", "token"], None, &[], 2000, false);
                        let v = if out.ok {
                            let gh_tok = out.stdout.trim();
                            if gh_tok.starts_with("gh") {
                                Some((gh_tok.to_string(), None))
                            } else {
                                None
                            }
                        } else {
                            None
                        };
                        if let Ok(mut g) = cache.lock() {
                            *g = Some((now, v.clone()));
                        }
                        v
                    }
                };
                if let Some((gh_tok, gh_user)) = resolved {
                    found = Some((gh_tok, gh_user, "GitHub CLI"));
                }
            }
        }

        let Some((token, user, source)) = found else {
            return None;
        };
        if is_jwt_expired(&token, now) {
            return None;
        }
        let account_key = user.as_ref().map(|login| login.to_ascii_lowercase())
            .unwrap_or_else(|| crate::utils::short_hash(&token, 32));
        let label = user.unwrap_or_else(|| "GitHub Copilot".to_string());
        Some((token, DiscoveredLocalAccount {
            provider_type: "copilot".to_string(),
            account_key,
            email: None,
            label,
            source_label: source.to_string(),
        }))
    }

    #[cfg(test)]
    fn resolve_token(&self) -> Option<String> {
        self.session(now_ms()).map(|(token, _)| token)
    }

    pub fn normalize(data: &Json, meta: &Json, now: i64) -> Option<Json> {
        if !data.is_object() {
            return None;
        }
        let snapshots = data.get("quota_snapshots").filter(|v| v.is_object())?;

        let reset_at = data
            .get("quota_reset_date_utc")
            .and_then(to_iso_string_json)
            .or_else(|| data.get("quota_reset_date").and_then(to_iso_string_json));

        let mut period_start: Option<String> = None;
        let mut window_seconds: i64 = 30 * 86_400;
        if let Some(ref reset_iso) = reset_at {
            if let Some(end_ms) = to_timestamp_ms_str(reset_iso) {
                let start_ms = add_utc_months_clamped(end_ms, -1, None);
                period_start = Some(format_iso_utc(start_ms));
                let diff_sec = ((end_ms - start_ms) as f64 / 1000.0).round() as i64;
                if diff_sec > 0 {
                    window_seconds = diff_sec;
                }
            }
        }

        let mut buckets: Vec<Json> = Vec::new();

        for (key, label) in SNAPSHOT_ORDER {
            let Some(snap) = snapshots.get(key).filter(|v| v.is_object()) else {
                continue;
            };

            if snap.get_bool("unlimited") == Some(true) {
                buckets.push(json_obj! {
                    "id" => format!("copilot-{}", key),
                    "label" => label,
                    "remainingPct" => Json::Null,
                    "usedPct" => Json::Null,
                    "unlimited" => true,
                    "resetAt" => reset_at.clone(),
                    "detail" => "Unlimited on plan",
                    "blockedBy" => Json::Null,
                });
                continue;
            }

            if snap.get_bool("has_quota") == Some(false) {
                continue;
            }

            let remaining_pct = if let Some(p) = snap.get_f64("percent_remaining") {
                clamp_pct(p)
            } else if let (Some(rem), Some(ent)) = (snap.get_f64("remaining"), snap.get_f64("entitlement")) {
                if ent > 0.0 {
                    clamp_pct((rem / ent) * 100.0)
                } else {
                    None
                }
            } else {
                None
            };

            let Some(remaining_pct) = remaining_pct else {
                continue;
            };
            let used_pct = clamp_pct(100.0 - remaining_pct)?;

            let detail = match (snap.get_f64("remaining"), snap.get_f64("entitlement")) {
                (Some(rem), Some(ent)) if ent > 0.0 => {
                    format!(
                        "{} / {} left",
                        format_count_en_us(rem),
                        format_count_en_us(ent)
                    )
                }
                _ => String::new(),
            };

            let overage_count = snap.get_f64("overage_count").unwrap_or(0.0);
            let overage_permitted = is_truthy(snap.get("overage_permitted"));
            let blocked_by = if overage_count > 0.0 && !overage_permitted {
                Some("Quota reached")
            } else {
                None
            };

            buckets.push(json_obj! {
                "id" => format!("copilot-{}", key),
                "label" => label,
                "remainingPct" => remaining_pct,
                "usedPct" => used_pct,
                "unlimited" => false,
                "resetAt" => reset_at.clone(),
                "windowSeconds" => window_seconds,
                "detail" => detail,
                "blockedBy" => blocked_by,
            });
        }

        if buckets.is_empty() {
            return None;
        }

        let raw_sku = data
            .get_str("access_type_sku")
            .unwrap_or("")
            .to_ascii_lowercase();
        let raw_plan = data
            .get_str("copilot_plan")
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_free = raw_sku.contains("free") || raw_plan == "free";

        let subscription = if !is_free && reset_at.is_some() {
            json_obj! {
                "status" => "active",
                "endsAt" => reset_at.clone(),
                "periodStart" => period_start,
                "billingPeriod" => "monthly",
                "willRenew" => Json::Null,
                "estimated" => false,
                "source" => "api",
                "actionUrl" => COPILOT_BILLING_URL,
            }
        } else {
            Json::Null
        };

        let status = non_empty_str(meta.get_str("status")).unwrap_or("live");
        let status_detail = meta.get_str("statusDetail").unwrap_or("");
        let fetched_at = meta.get_i64("fetchedAt").filter(|&t| t > 0).unwrap_or(now);
        let source = non_empty_str(meta.get_str("source")).unwrap_or("oauth_api");

        Some(json_obj! {
            "id" => "copilot",
            "name" => "GitHub Copilot",
            "plan" => format_copilot_plan(data.get_str("copilot_plan"), data.get_str("access_type_sku")),
            "status" => status,
            "statusDetail" => status_detail,
            "fetchedAt" => fetched_at,
            "source" => source,
            "supportsPing" => false,
            "subscription" => subscription,
            "sections" => vec![json_obj! {
                "id" => "copilot-main",
                "label" => Json::Null,
                "buckets" => buckets,
            }],
        })
    }

    pub fn from_cache(&self, status: &str, status_detail: &str, now: i64) -> Option<Json> {
        let cached = read_json_safe(&self.cache_path)?;
        let data = cached.get("data")?;
        let fetched_at = cached.get_i64("fetchedAt").filter(|&t| t > 0).unwrap_or(now);
        let meta = json_obj! {
            "fetchedAt" => fetched_at,
            "status" => status,
            "statusDetail" => status_detail,
            "source" => "cache",
        };
        Self::normalize(data, &meta, now)
    }

    pub fn fetch(&self, force: bool) -> Option<Json> {
        let (token, account) = self.session(now_ms())?;
        let mut scoped = Self::new(self.cache_dir.clone(), self.home_dir.clone(), None);
        let key = crate::utils::short_hash(&account.account_key, 32);
        scoped.cache_path = self.cache_dir.join(format!("copilot_usage_{key}.json"));
        scoped.backoff_path = self.cache_dir.join(format!("copilot_backoff_{key}.json"));
        let mut card = scoped.fetch_session(force, &token)?;
        card.set("accountKey", Json::from(account.account_key));
        card.set("accountLabel", Json::from(account.label));
        card.set("accountEmail", Json::from(account.email));
        card.set("accountSource", Json::from(account.source_label));
        card.set("isActiveAccount", Json::from(true));
        Some(card)
    }

    fn fetch_session(&self, force: bool, token: &str) -> Option<Json> {
        let now = now_ms();

        let backoff = read_backoff(&self.backoff_path);
        if backoff.until > now {
            let detail = format!(
                "Rate limited · retry in {}",
                format_duration_ms(backoff.until - now)
            );
            return self.from_cache("rate_limited", &detail, now);
        }

        if !force {
            let neg_cache = NO_SUB_NEGATIVE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            if let Ok(guard) = neg_cache.lock() {
                if let Some(&until) = guard.get(&self.cache_path) {
                    if until > now {
                        return self.from_cache("error", "No active Copilot subscription", now);
                    }
                }
            }
            if let Some(cached) = read_json_safe(&self.cache_path) {
                if let (Some(data), Some(fetched_at)) =
                    (cached.get("data"), cached.get_i64("fetchedAt"))
                {
                    if fetched_at > 0 && (now - fetched_at) < SHORT_CACHE_MS {
                        let meta = json_obj! {
                            "fetchedAt" => fetched_at,
                            "status" => "live",
                            "source" => "oauth_api",
                        };
                        return Self::normalize(data, &meta, now);
                    }
                }
            }
        }

        let auth_header = if token.starts_with("gh") {
            format!("token {}", token)
        } else {
            format!("Bearer {}", token)
        };

        let headers = [
            ("Authorization", auth_header.as_str()),
            ("Accept", "application/json"),
            ("Editor-Version", "vscode/1.96.0"),
            ("User-Agent", "GithubCopilot/1.250.0"),
        ];

        let res = json_request(
            "GET",
            "https://api.github.com/copilot_internal/user",
            &headers,
            None,
            5000,
            true,
        );

        if res.status == 429 {
            let retry_sec = parse_retry_after(res.header("retry-after"));
            let state = record_backoff(&self.backoff_path, retry_sec, now);
            let detail = format!(
                "Rate limited · retry in {}",
                format_duration_ms(state.until - now)
            );
            return self.from_cache("rate_limited", &detail, now);
        }

        if res.ok {
            if let Some(json) = res.json() {
                clear_backoff(&self.backoff_path);
                if let Some(neg) = NO_SUB_NEGATIVE_CACHE.get() {
                    if let Ok(mut g) = neg.lock() {
                        g.remove(&self.cache_path);
                    }
                }
                let cache_obj = json_obj! {
                    "fetchedAt" => now,
                    "data" => json.clone(),
                };
                write_json_safe(&self.cache_path, &cache_obj);
                let meta = json_obj! {
                    "fetchedAt" => now,
                    "status" => "live",
                    "source" => "oauth_api",
                };
                return Self::normalize(&json, &meta, now);
            }
        }

        // Negative-cache HTTP 403/404 ("no Copilot subscription") for 30 minutes so generic
        // GitHub tokens don't hammer the Copilot endpoint on every background poll.
        if res.status == 403 || res.status == 404 {
            let neg_cache = NO_SUB_NEGATIVE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
            if let Ok(mut g) = neg_cache.lock() {
                g.insert(self.cache_path.clone(), now + NEGATIVE_NO_SUB_CACHE_MS);
            }
        }

        // If token exists (e.g. generic gh token) but user has no Copilot subscription (404/403),
        // omit quietly unless we already have cached data.
        let status_label = if res.status > 0 {
            res.status.to_string()
        } else {
            "network".to_string()
        };
        let detail = format!("Unavailable (HTTP {})", status_label);
        self.from_cache("error", &detail, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::parse_date_ms;

    #[test]
    fn copilot_reads_real_quota_snapshots_and_omits_has_quota_false() {
        let data = json_obj! {
            "copilot_plan" => "individual",
            "quota_reset_date_utc" => "2027-01-01T00:00:00Z",
            "quota_snapshots" => json_obj! {
                "chat" => json_obj! {
                    "has_quota" => true,
                    "unlimited" => false,
                    "percent_remaining" => 75.5,
                    "remaining" => 151,
                    "entitlement" => 200,
                },
                "completions" => json_obj! {
                    "has_quota" => true,
                    "unlimited" => false,
                    "percent_remaining" => 100,
                    "remaining" => 2000,
                    "entitlement" => 2000,
                },
                "premium_interactions" => json_obj! {
                    "has_quota" => false,
                    "unlimited" => false,
                    "percent_remaining" => 0,
                    "remaining" => 0,
                    "entitlement" => 0,
                },
            },
        };

        let now = parse_date_ms("2026-12-10T00:00:00Z").unwrap();
        let payload = CopilotProvider::normalize(&data, &Json::object(), now).unwrap();

        assert_eq!(payload.get_str("plan"), Some("Individual"));
        assert_eq!(payload.get_bool("supportsPing"), Some(false));
        let buckets = payload
            .get("sections")
            .and_then(|s| s.as_array())
            .unwrap()[0]
            .get("buckets")
            .and_then(|b| b.as_array())
            .unwrap();
        assert_eq!(buckets.len(), 2);
        assert_eq!(buckets[0].get_str("label"), Some("Chat"));
        assert_eq!(buckets[0].get_f64("remainingPct"), Some(75.5));
        assert_eq!(buckets[0].get_str("detail"), Some("151 / 200 left"));
        assert_eq!(buckets[1].get_str("label"), Some("Completions"));
        assert_eq!(buckets[1].get_str("detail"), Some("2,000 / 2,000 left"));
    }

    #[test]
    fn copilot_omits_subscription_on_free_limited_and_emits_on_paid() {
        let now = parse_date_ms("2026-12-09T22:00:00Z").unwrap();

        let free_data = json_obj! {
            "copilot_plan" => "individual",
            "access_type_sku" => "free_limited_copilot",
            "quota_reset_date_utc" => "2027-01-01T00:00:00Z",
            "quota_snapshots" => json_obj! {
                "chat" => json_obj! {
                    "has_quota" => true,
                    "unlimited" => false,
                    "percent_remaining" => 98,
                    "remaining" => 196,
                    "entitlement" => 200,
                },
            },
        };
        let free_card = CopilotProvider::normalize(&free_data, &Json::object(), now).unwrap();
        assert!(free_card.get("subscription").unwrap().is_null());

        let paid_data = json_obj! {
            "copilot_plan" => "pro_plus",
            "access_type_sku" => "monthly_subscriber",
            "quota_reset_date_utc" => "2027-01-01T00:00:00Z",
            "quota_snapshots" => json_obj! {
                "chat" => json_obj! {
                    "has_quota" => true,
                    "unlimited" => true,
                },
            },
        };
        let paid_card = CopilotProvider::normalize(&paid_data, &Json::object(), now).unwrap();
        assert_eq!(paid_card.get_str("plan"), Some("Pro+"));
        let sub = paid_card.get("subscription").unwrap();
        assert_eq!(sub.get_str("endsAt"), Some("2027-01-01T00:00:00.000Z"));
        assert_eq!(sub.get_str("periodStart"), Some("2026-12-01T00:00:00.000Z"));
        assert_eq!(sub.get_str("billingPeriod"), Some("monthly"));
    }

    #[test]
    fn copilot_handles_overage_and_invalid_payloads() {
        let now = parse_date_ms("2026-12-10T00:00:00Z").unwrap();
        let data = json_obj! {
            "copilot_plan" => "enterprise",
            "quota_reset_date_utc" => "2027-01-01T00:00:00Z",
            "quota_snapshots" => json_obj! {
                "premium_interactions" => json_obj! {
                    "has_quota" => true,
                    "unlimited" => false,
                    "remaining" => 0,
                    "entitlement" => 300,
                    "overage_count" => 5,
                    "overage_permitted" => false,
                },
            },
        };
        let card = CopilotProvider::normalize(&data, &Json::object(), now).unwrap();
        assert_eq!(card.get_str("plan"), Some("Enterprise"));
        let bucket = &card.get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets")
            .unwrap()
            .as_array()
            .unwrap()[0];
        assert_eq!(bucket.get_f64("remainingPct"), Some(0.0));
        assert_eq!(bucket.get_str("blockedBy"), Some("Quota reached"));

        assert!(CopilotProvider::normalize(&Json::object(), &Json::object(), now).is_none());
    }

    #[test]
    fn copilot_resolves_token_from_hosts_json_and_cache() {
        let tmp = std::env::temp_dir().join(format!(
            "luw-copilot-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&tmp);
        let copilot_dir = tmp.join(".config").join("github-copilot");
        std::fs::create_dir_all(&copilot_dir).unwrap();
        let hosts = json_obj! {
            "github.com" => json_obj! {
                "oauth_token" => "ghu_test_token_12345",
            },
        };
        write_json_safe(&copilot_dir.join("hosts.json"), &hosts);

        let prov = CopilotProvider::new(tmp.join("cache"), Some(tmp.clone()), None);
        // Explicitly test explicit_token override as well
        let prov_explicit = CopilotProvider::new(
            tmp.join("cache"),
            Some(tmp.clone()),
            Some("  gho_explicit  ".to_string()),
        );
        assert_eq!(prov_explicit.resolve_token().as_deref(), Some("gho_explicit"));

        // Without env tokens interfering, hosts.json provides token (if env vars aren't set)
        if std::env::var("GITHUB_COPILOT_TOKEN").is_err()
            && std::env::var("GITHUB_TOKEN").is_err()
            && std::env::var("GH_TOKEN").is_err()
        {
            assert_eq!(prov.resolve_token().as_deref(), Some("ghu_test_token_12345"));
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
