//! Cursor IDE Provider
//!
//! - Reads `state.vscdb` cleanly via `SqliteDb::open_readonly` before falling back to
//!   raw binary scan.
//! - Uses the API's actual `startOfMonth` to compute the true billing cycle reset date
//!   (+1 UTC month) instead of assuming the 1st.
//! - Never fabricates a fake "100% / 500 fast requests" response when unauthenticated
//!   or unreachable.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use crate::core::providers::DiscoveredLocalAccount;
use crate::json::Json;
use crate::json_obj;
use crate::time::{
    add_utc_months_clamped, format_duration_ms, now_ms, to_iso_string_json, to_iso_string_ms,
    to_timestamp_ms_json,
};
use crate::utils::{
    clamp_pct, clear_backoff, decode_jwt_payload, format_account_handle, format_int_commas,
    is_jwt_expired, parse_retry_after, read_backoff, read_json_safe, record_backoff,
    write_json_safe,
};
use crate::platform::http::json_request;
use crate::platform::paths::{user_config_root, user_local_data_root};
use crate::platform::sqlite::SqliteDb;

const SHORT_CACHE_MS: i64 = 60 * 1000;
const AUTH_ERROR_BACKOFF_SEC: f64 = 10.0 * 60.0;
const MAX_FALLBACK_SCAN_BYTES: usize = 32 * 1024 * 1024;
const CURSOR_SETTINGS_URL: &str = "https://www.cursor.com/settings";

static CURSOR_DB_CACHE: OnceLock<Mutex<HashMap<PathBuf, (u128, u64, Option<String>, Option<String>)>>> =
    OnceLock::new();

const BINARY_TOKEN_MARKERS: [&[u8]; 4] = [
    b"cursorAuth/accessToken",
    b"cursorAuth/token",
    b"WorkosCursorSessionToken",
    b"workos_access_token",
];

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

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.'
}

/// Scans raw bytes of `state.vscdb` for:
/// `(?:cursorAuth/(?:accessToken|token)|WorkosCursorSessionToken|workos_access_token)[\x00-\x1f]*([a-zA-Z0-9_\-.]{20,})`
/// returning the earliest match in the buffer.
pub fn scan_token_from_bytes(bytes: &[u8]) -> Option<String> {
    let mut best: Option<(usize, String)> = None;

    for marker in BINARY_TOKEN_MARKERS {
        let mut search_from = 0usize;
        while search_from + marker.len() <= bytes.len() {
            let Some(rel) = bytes[search_from..]
                .windows(marker.len())
                .position(|w| w == marker)
            else {
                break;
            };
            let match_pos = search_from + rel;
            if let Some((best_pos, _)) = &best {
                if match_pos >= *best_pos {
                    break;
                }
            }

            let mut idx = match_pos + marker.len();
            while idx < bytes.len() && bytes[idx] <= 0x1f {
                idx += 1;
            }
            let tok_start = idx;
            while idx < bytes.len() && is_token_char(bytes[idx]) {
                idx += 1;
            }
            if idx - tok_start >= 20 {
                let tok = String::from_utf8_lossy(&bytes[tok_start..idx]).into_owned();
                best = Some((match_pos, tok));
                break;
            }
            search_from = match_pos + 1;
        }
    }

    best.map(|(_, tok)| tok)
}

fn scan_token_from_file_bounded(db_path: &Path) -> Option<String> {
    let mut file = File::open(db_path).ok()?;
    let mut scanned = 0usize;
    let mut carry = Vec::<u8>::new();
    let mut chunk = vec![0u8; 256 * 1024];
    while scanned < MAX_FALLBACK_SCAN_BYTES {
        let to_read = (MAX_FALLBACK_SCAN_BYTES - scanned).min(chunk.len());
        let n = file.read(&mut chunk[..to_read]).ok()?;
        if n == 0 {
            break;
        }
        scanned += n;
        let mut buf = Vec::with_capacity(carry.len() + n);
        buf.extend_from_slice(&carry);
        buf.extend_from_slice(&chunk[..n]);
        if let Some(tok) = scan_token_from_bytes(&buf) {
            return Some(tok);
        }
        let keep = buf.len().min(512);
        carry.clear();
        carry.extend_from_slice(&buf[buf.len() - keep..]);
    }
    None
}

/// Reads both the Cursor access token and cached email in a SINGLE read-only SQLite open,
/// cached in memory by `(mtime, size)`. Only falls back to a bounded streaming byte scan when
/// SQLite actually fails to open/query — NEVER when SQLite succeeds with 0 rows (signed-out user).
pub fn extract_token_and_email_from_sqlite(db_path: &Path) -> (Option<String>, Option<String>) {
    let sig = fs::metadata(db_path).ok().map(|m| {
        let mtime = m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        (mtime, m.len())
    });

    if let Some((mtime, len)) = sig {
        let cache = CURSOR_DB_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(guard) = cache.lock() {
            if let Some((cm, cl, tok, email)) = guard.get(db_path) {
                if *cm == mtime && *cl == len {
                    return (tok.clone(), email.clone());
                }
            }
        }
    }

    let mut token: Option<String> = None;
    let mut email: Option<String> = None;
    let mut sqlite_queried_ok = false;

    if let Some(db) = SqliteDb::open_readonly(db_path) {
        let sql = "SELECT key, value FROM ItemTable WHERE key IN ('cursorAuth/accessToken', 'cursorAuth/token', 'workos_access_token', 'WorkosCursorSessionToken', 'cursorAuth/cachedEmail')";
        if let Ok(rows) = db.query_rows(sql, &[]) {
            sqlite_queried_ok = true;
            for row in rows {
                let k = SqliteDb::row_get(&row, "key").and_then(|v| v.as_str()).unwrap_or("");
                let v = SqliteDb::row_get(&row, "value").and_then(|v| v.as_str()).unwrap_or("").trim();
                if k == "cursorAuth/cachedEmail" {
                    if v.contains('@') && !v.is_empty() {
                        email = Some(v.to_string());
                    }
                } else if token.is_none() && v.len() > 10 {
                    token = Some(v.to_string());
                }
            }
        }
    }

    // ONLY fall back to bounded streaming binary scan when SQLite open/query failed!
    if !sqlite_queried_ok && token.is_none() {
        token = scan_token_from_file_bounded(db_path);
    }

    if let Some((mtime, len)) = sig {
        let cache = CURSOR_DB_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(mut guard) = cache.lock() {
            if guard.len() > 16 {
                guard.clear();
            }
            guard.insert(db_path.to_path_buf(), (mtime, len, token.clone(), email.clone()));
        }
    }

    (token, email)
}

pub fn extract_token_from_sqlite(db_path: &Path) -> Option<String> {
    extract_token_and_email_from_sqlite(db_path).0
}

pub fn extract_cached_email_from_sqlite(db_path: &Path) -> Option<String> {
    extract_token_and_email_from_sqlite(db_path).1
}

pub struct CursorProvider {
    pub id: &'static str,
    pub cache_dir: PathBuf,
    pub home_dir: Option<PathBuf>,
    pub explicit_token: Option<String>,
    pub cache_path: PathBuf,
    pub backoff_path: PathBuf,
}

impl CursorProvider {
    pub fn new(
        cache_dir: PathBuf,
        home_dir: Option<PathBuf>,
        explicit_token: Option<String>,
    ) -> Self {
        let cleaned = explicit_token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let cache_path = cache_dir.join("cursor_usage.json");
        let backoff_path = cache_dir.join("cursor_backoff.json");
        Self {
            id: "cursor",
            cache_dir,
            home_dir,
            explicit_token: cleaned,
            cache_path,
            backoff_path,
        }
    }

    pub fn get_db_candidates(&self) -> Vec<PathBuf> {
        let (cfg_root, local_root) = match self.home_dir.as_deref() {
            Some(h) => (user_config_root(Some(h)), user_local_data_root(Some(h))),
            None => (user_config_root(None), user_local_data_root(None)),
        };
        let suffix = Path::new("Cursor")
            .join("User")
            .join("globalStorage")
            .join("state.vscdb");
        vec![cfg_root.join(&suffix), local_root.join(&suffix)]
    }

    pub fn discover_local_accounts(&self, now: i64) -> Vec<DiscoveredLocalAccount> {
        self.session(now).map(|(_, item)| item).into_iter().collect()
    }

    fn session(&self, now: i64) -> Option<(String, DiscoveredLocalAccount)> {
        let mut token_and_email: Option<(String, Option<String>, &'static str)> = None;

        if let Some(ref tok) = self.explicit_token {
            token_and_email = Some((tok.clone(), None, "Config"));
        }

        if token_and_email.is_none() && self.home_dir.is_none() {
            for var in ["CURSOR_TOKEN", "CURSOR_SESSION_TOKEN"] {
                if let Ok(v) = std::env::var(var) {
                    let trimmed = v.trim();
                    if !trimmed.is_empty() {
                        token_and_email = Some((trimmed.to_string(), None, "Env"));
                        break;
                    }
                }
            }
        }

        if token_and_email.is_none() {
            for db_path in self.get_db_candidates() {
                if !db_path.exists() {
                    continue;
                }
                let (tok_opt, email) = extract_token_and_email_from_sqlite(&db_path);
                if let Some(tok) = tok_opt {
                    token_and_email = Some((tok, email, "Cursor IDE"));
                    break;
                }
            }
        }

        let Some((token, mut email, source)) = token_and_email else {
            return None;
        };
        if is_jwt_expired(&token, now) {
            return None;
        }
        let claims = decode_jwt_payload(&token);
        let subject = claims.as_ref().and_then(|j| non_empty_str(j.get_str("sub")));
        email = claims.as_ref().and_then(|j| non_empty_str(j.get_str("email")))
            .map(String::from).or(email);
        let account_key = subject.or(email.as_deref())
            .map(|id| crate::utils::short_hash(&id.to_ascii_lowercase(), 32))
            .unwrap_or_else(|| crate::utils::short_hash(&token, 32));
        let label = format_account_handle(email.as_deref(), None, "Cursor");
        Some((token, DiscoveredLocalAccount {
            provider_type: "cursor".to_string(),
            account_key,
            email,
            label,
            source_label: source.to_string(),
        }))
    }

    pub fn normalize(data: &Json, meta: &Json, now: i64) -> Option<Json> {
        if !data.is_object() {
            return None;
        }
        let primary = data
            .get("gpt-4")
            .filter(|v| v.is_object())
            .or_else(|| data.get("premium").filter(|v| v.is_object()));

        let num_used = primary
            .and_then(|p| p.get_f64("numRequests"))
            .or_else(|| data.get_f64("numFastRequests"))?;
        let max_reqs = primary
            .and_then(|p| p.get_f64("maxRequestUsage"))
            .or_else(|| data.get_f64("maxFastRequests"))?;
        if max_reqs <= 0.0 {
            return None;
        }

        let remaining = (max_reqs - num_used).max(0.0);
        let remaining_pct = clamp_pct((remaining / max_reqs) * 100.0)?;
        let used_pct = clamp_pct(100.0 - remaining_pct)?;

        let mut reset_iso: Option<String> = None;
        let mut window_seconds: i64 = 30 * 86_400;
        if let Some(som_val) = data.get("startOfMonth") {
            if let Some(start_ms) = to_timestamp_ms_json(som_val) {
                let next_ms = add_utc_months_clamped(start_ms, 1, None);
                reset_iso = to_iso_string_ms(next_ms);
                let span_sec = ((next_ms - start_ms) as f64 / 1000.0).round() as i64;
                if span_sec > 0 {
                    window_seconds = span_sec;
                }
            }
        }

        let period_start = data.get("startOfMonth").and_then(to_iso_string_json);
        let subscription = if let Some(ref ends_at) = reset_iso {
            json_obj! {
                "status" => "active",
                "endsAt" => ends_at.clone(),
                "periodStart" => period_start,
                "billingPeriod" => "monthly",
                "willRenew" => Json::Null,
                "estimated" => false,
                "source" => "api",
                "actionUrl" => CURSOR_SETTINGS_URL,
            }
        } else {
            Json::Null
        };

        let detail = format!(
            "{} / {} left",
            format_count_en_us(remaining),
            format_count_en_us(max_reqs)
        );
        let blocked_by = if remaining == 0.0 {
            Some("Fast requests exhausted")
        } else {
            None
        };

        let status = non_empty_str(meta.get_str("status")).unwrap_or("live");
        let status_detail = meta.get_str("statusDetail").unwrap_or("");
        let fetched_at = meta.get_i64("fetchedAt").filter(|&t| t > 0).unwrap_or(now);
        let source = non_empty_str(meta.get_str("source")).unwrap_or("oauth_api");

        Some(json_obj! {
            "id" => "cursor",
            "name" => "Cursor",
            "plan" => "Pro",
            "status" => status,
            "statusDetail" => status_detail,
            "fetchedAt" => fetched_at,
            "source" => source,
            "supportsPing" => false,
            "subscription" => subscription,
            "sections" => vec![json_obj! {
                "id" => "cursor-main",
                "label" => Json::Null,
                "buckets" => vec![json_obj! {
                    "id" => "cursor-fast-requests",
                    "label" => "Fast Requests",
                    "remainingPct" => remaining_pct,
                    "usedPct" => used_pct,
                    "unlimited" => false,
                    "resetAt" => reset_iso,
                    "windowSeconds" => window_seconds,
                    "detail" => detail,
                    "blockedBy" => blocked_by,
                }],
            }],
        })
    }

    pub fn fetch(&self, force: bool) -> Option<Json> {
        let (token, account) = self.session(now_ms())?;
        let mut scoped = Self::new(self.cache_dir.clone(), self.home_dir.clone(), None);
        let key = crate::utils::short_hash(&account.account_key, 32);
        scoped.cache_path = self.cache_dir.join(format!("cursor_usage_{key}.json"));
        scoped.backoff_path = self.cache_dir.join(format!("cursor_backoff_{key}.json"));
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
        if !force && backoff.until > now {
            if let Some(cached) = read_json_safe(&self.cache_path) {
                if let Some(data) = cached.get("data") {
                    let fetched_at = cached.get_i64("fetchedAt").filter(|&t| t > 0).unwrap_or(now);
                    let meta = json_obj! {
                        "fetchedAt" => fetched_at,
                        "status" => "rate_limited",
                        "statusDetail" => format!("Backoff · retry in {}", format_duration_ms(backoff.until - now)),
                        "source" => "cache",
                    };
                    return Self::normalize(data, &meta, now);
                }
            }
            return None;
        }

        if !force {
            if let Some(cached) = read_json_safe(&self.cache_path) {
                if let (Some(data), Some(fetched_at)) =
                    (cached.get("data"), cached.get_i64("fetchedAt"))
                {
                    if fetched_at > 0 && (now - fetched_at) < SHORT_CACHE_MS {
                        let meta = json_obj! {
                            "fetchedAt" => fetched_at,
                            "status" => "live",
                        };
                        return Self::normalize(data, &meta, now);
                    }
                }
            }
        }

        let auth_header = format!("Bearer {}", token);
        let cookie_header = format!("WorkosCursorSessionToken={}", token);
        let headers = [
            ("Authorization", auth_header.as_str()),
            ("Cookie", cookie_header.as_str()),
            ("Accept", "application/json"),
            ("User-Agent", "Cursor/0.45"),
        ];

        let res = json_request(
            "GET",
            "https://www.cursor.com/api/usage",
            &headers,
            None,
            4500,
            true,
        );

        if res.status == 429 {
            let retry_sec = parse_retry_after(res.header("retry-after"));
            let _ = record_backoff(&self.backoff_path, retry_sec, now);
        } else if res.status == 401 || res.status == 403 {
            let _ = record_backoff(&self.backoff_path, AUTH_ERROR_BACKOFF_SEC, now);
        }

        if res.ok {
            if let Some(json) = res.json() {
                clear_backoff(&self.backoff_path);
                let cache_obj = json_obj! {
                    "fetchedAt" => now,
                    "data" => json.clone(),
                };
                write_json_safe(&self.cache_path, &cache_obj);
                let meta = json_obj! {
                    "fetchedAt" => now,
                    "status" => "live",
                };
                return Self::normalize(&json, &meta, now);
            }
        }

        if let Some(cached) = read_json_safe(&self.cache_path) {
            if let Some(data) = cached.get("data") {
                let status_label = if res.status > 0 {
                    res.status.to_string()
                } else {
                    "network".to_string()
                };
                let fetched_at = cached.get_i64("fetchedAt").filter(|&t| t > 0).unwrap_or(now);
                let meta = json_obj! {
                    "fetchedAt" => fetched_at,
                    "status" => "error",
                    "statusDetail" => format!("Unavailable (HTTP {})", status_label),
                    "source" => "cache",
                };
                return Self::normalize(data, &meta, now);
            }
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::parse_date_ms;

    #[test]
    fn cursor_computes_accurate_billing_cycle_and_skips_invalid() {
        let now = parse_date_ms("2026-12-01T00:00:00Z").unwrap();
        let data = json_obj! {
            "startOfMonth" => "2026-11-15T00:00:00Z",
            "gpt-4" => json_obj! {
                "numRequests" => 125,
                "maxRequestUsage" => 500,
            },
        };
        let ok = CursorProvider::normalize(&data, &Json::object(), now).unwrap();
        assert_eq!(ok.get_bool("supportsPing"), Some(false));
        let bucket = &ok.get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets")
            .unwrap()
            .as_array()
            .unwrap()[0];
        assert_eq!(bucket.get_f64("remainingPct"), Some(75.0));
        assert_eq!(bucket.get_f64("usedPct"), Some(25.0));
        assert_eq!(bucket.get_str("resetAt"), Some("2026-12-15T00:00:00.000Z"));
        assert_eq!(bucket.get_str("detail"), Some("375 / 500 left"));
        assert!(bucket.get("blockedBy").unwrap().is_null());

        let sub = ok.get("subscription").unwrap();
        assert_eq!(sub.get_str("endsAt"), Some("2026-12-15T00:00:00.000Z"));
        assert_eq!(sub.get_str("periodStart"), Some("2026-11-15T00:00:00.000Z"));

        assert!(CursorProvider::normalize(&Json::object(), &Json::object(), now).is_none());
    }

    #[test]
    fn cursor_formats_commas_and_flags_exhausted_requests() {
        let now = parse_date_ms("2026-12-01T00:00:00Z").unwrap();
        let exhausted = json_obj! {
            "startOfMonth" => "2026-11-20T00:00:00Z",
            "premium" => json_obj! {
                "numRequests" => 1500,
                "maxRequestUsage" => 1500,
            },
        };
        let card = CursorProvider::normalize(&exhausted, &Json::object(), now).unwrap();
        let bucket = &card.get("sections").unwrap().as_array().unwrap()[0]
            .get("buckets")
            .unwrap()
            .as_array()
            .unwrap()[0];
        assert_eq!(bucket.get_f64("remainingPct"), Some(0.0));
        assert_eq!(bucket.get_str("detail"), Some("0 / 1,500 left"));
        assert_eq!(bucket.get_str("blockedBy"), Some("Fast requests exhausted"));
    }

    #[test]
    fn cursor_binary_fallback_extracts_token() {
        let mut blob = Vec::new();
        blob.extend_from_slice(b"random-header-bytes");
        blob.extend_from_slice(b"cursorAuth/accessToken");
        blob.extend_from_slice(&[0x00, 0x01, 0x10]);
        blob.extend_from_slice(b"eyJhbGciOiJIUzI1NiJ9.payload_value_12345");
        blob.extend_from_slice(&[0x00, 0xff]);
        assert_eq!(
            scan_token_from_bytes(&blob).as_deref(),
            Some("eyJhbGciOiJIUzI1NiJ9.payload_value_12345")
        );

        let short_blob = b"cursorAuth/token\x00short";
        assert!(scan_token_from_bytes(short_blob).is_none());
    }
}
