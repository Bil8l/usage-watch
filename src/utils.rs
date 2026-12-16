use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::json::Json;
use crate::time::now_ms;

static WRITE_SEQ: AtomicU64 = AtomicU64::new(0);

#[cfg(windows)]
fn replace_file_atomic(src: &Path, dst: &Path, write_through: bool) -> bool {
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;
    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }
    let src_w = crate::win32::process::to_wide(&src.to_string_lossy());
    let dst_w = crate::win32::process::to_wide(&dst.to_string_lossy());
    let flags = if write_through {
        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH
    } else {
        MOVEFILE_REPLACE_EXISTING
    };
    unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), flags) != 0 }
}

#[cfg(not(windows))]
fn replace_file_atomic(src: &Path, dst: &Path, _write_through: bool) -> bool {
    fs::rename(src, dst).is_ok()
}

pub const BACKOFF_MIN_MS: i64 = 30_000;
pub const BACKOFF_BASE_MS: i64 = 60_000;
pub const BACKOFF_MAX_MS: i64 = 15 * 60_000;

pub fn home_dir() -> PathBuf {
    if let Ok(v) = std::env::var("USERPROFILE") {
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    if let Ok(v) = std::env::var("HOME") {
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    PathBuf::from(".")
}

pub fn strip_bom(s: &str) -> &str {
    s.strip_prefix('\u{FEFF}').unwrap_or(s)
}

pub fn read_json_safe(path: &Path) -> Option<Json> {
    let raw = fs::read_to_string(path).ok()?;
    Json::parse(strip_bom(&raw)).ok()
}

fn write_json_atomic(path: &Path, payload: &str, write_through: bool) -> bool {
    if let Some(parent) = path.parent() {
        if fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    let pid = std::process::id();
    let seq = WRITE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = PathBuf::from(format!("{}.{}.{}.tmp", path.display(), pid, seq));
    if fs::write(&tmp, payload.as_bytes()).is_ok() {
        if replace_file_atomic(&tmp, path, write_through) {
            return true;
        }
        let _ = fs::remove_file(&tmp);
    }
    false
}

pub fn write_json_safe(path: &Path, data: &Json) -> bool {
    let payload = data.to_string_pretty();
    write_json_atomic(path, &payload, true)
}

/// Fast atomic JSON write for non-critical cache/history files:
/// compact JSON and no synchronous NTFS `MOVEFILE_WRITE_THROUGH` flush barrier.
pub fn write_json_compact_fast(path: &Path, data: &Json) -> bool {
    let payload = data.to_string_compact();
    write_json_atomic(path, &payload, false)
}

pub fn clamp_pct(value: f64) -> Option<f64> {
    if !value.is_finite() {
        return None;
    }
    let clamped = value.clamp(0.0, 100.0);
    Some((clamped * 10.0).round() / 10.0)
}

#[derive(Clone, Debug, Default)]
pub struct BackoffState {
    pub until: i64,
    pub attempts: u32,
    pub delay_ms: i64,
}

pub fn read_backoff(path: &Path) -> BackoffState {
    let Some(j) = read_json_safe(path) else {
        return BackoffState::default();
    };
    BackoffState {
        until: j.get_i64("until").unwrap_or(0),
        attempts: j.get_i64("attempts").unwrap_or(0).max(0) as u32,
        delay_ms: j.get_i64("delayMs").unwrap_or(0),
    }
}

pub fn record_backoff(path: &Path, retry_after_seconds: f64, now: i64) -> BackoffState {
    let prev = read_backoff(path);
    let attempts = prev.attempts + 1;
    let shift = (attempts.saturating_sub(1)).min(10);
    let exp_ms = (BACKOFF_BASE_MS.saturating_mul(1i64 << shift)).min(BACKOFF_MAX_MS);
    let mut delay_ms = exp_ms;
    if retry_after_seconds.is_finite() && retry_after_seconds > 0.0 {
        let retry_ms = ((retry_after_seconds * 1000.0).round() as i64)
            .clamp(BACKOFF_MIN_MS, BACKOFF_MAX_MS);
        delay_ms = if attempts == 1 {
            retry_ms
        } else {
            exp_ms.max(retry_ms)
        };
    }
    let next = BackoffState {
        until: now + delay_ms,
        attempts,
        delay_ms,
    };
    let obj = crate::json_obj! {
        "until" => next.until,
        "attempts" => next.attempts as i64,
        "delayMs" => next.delay_ms,
    };
    write_json_compact_fast(path, &obj);
    next
}

pub fn clear_backoff(path: &Path) {
    let _ = fs::remove_file(path);
}

pub fn parse_retry_after(header_val: Option<&str>) -> f64 {
    let Some(raw) = header_val else {
        return 0.0;
    };
    let trimmed = raw.trim();
    if let Ok(sec) = trimmed.parse::<f64>() {
        return if sec.is_finite() && sec > 0.0 {
            sec
        } else {
            0.0
        };
    }
    if let Some(target_ms) = crate::time::parse_date_ms(trimmed) {
        let diff = (target_ms - now_ms()) as f64 / 1000.0;
        if diff > 0.0 {
            return diff;
        }
    }
    0.0
}

pub fn format_int_commas(n: i64) -> String {
    let neg = n < 0;
    let digits = if neg {
        n.unsigned_abs().to_string()
    } else {
        (n as u64).to_string()
    };
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if neg {
        out.push('-');
    }
    let len = digits.len();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub fn format_account_handle(email: Option<&str>, name: Option<&str>, fallback: &str) -> String {
    if let Some(e) = email {
        let e = e.trim();
        if let Some(at) = e.find('@') {
            let local = &e[..at];
            if !local.is_empty() {
                return local.to_string();
            }
        }
    }
    if let Some(n) = name {
        let n = n.trim();
        if !n.is_empty() {
            return n.to_string();
        }
    }
    fallback.to_string()
}

pub fn short_hash(s: &str, len: usize) -> String {
    let hex = crate::platform::crypto::sha256_hex(s.as_bytes());
    hex.chars().take(len).collect()
}

pub fn make_account_card_id(provider_type: &str, account_key: &str, is_primary: bool) -> String {
    if is_primary {
        provider_type.to_string()
    } else {
        format!("{}:{}", provider_type, short_hash(account_key, 8))
    }
}

pub fn decode_jwt_payload(token: &str) -> Option<Json> {
    let mut parts = token.split('.');
    let _hdr = parts.next()?;
    let payload_b64 = parts.next()?;
    let bytes = crate::platform::crypto::base64url_decode(payload_b64)?;
    let s = String::from_utf8(bytes).ok()?;
    let parsed = Json::parse(&s).ok()?;
    if parsed.is_object() {
        Some(parsed)
    } else {
        None
    }
}

/// Returns `true` when `token` is a JWT with a numeric `exp` claim that has
/// already passed at `now_ms`. Non-JWT tokens or JWTs without `exp` return `false`.
pub fn is_jwt_expired(token: &str, now_ms: i64) -> bool {
    let Some(payload) = decode_jwt_payload(token) else {
        return false;
    };
    let Some(exp) = payload.get_f64("exp") else {
        return false;
    };
    if !exp.is_finite() || exp <= 0.0 {
        return false;
    }
    let exp_ms = if exp > 1_000_000_000_000.0 {
        exp as i64
    } else {
        (exp * 1000.0) as i64
    };
    exp_ms <= now_ms
}

pub fn sanitize_https_url(raw: Option<&str>) -> Option<String> {
    let s = raw?.trim();
    if s.is_empty() || s.len() > 2048 {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if !lower.starts_with("https://") {
        return None;
    }
    let after = &s[8..];
    let host_end = after.find('/').unwrap_or(after.len());
    let authority = &after[..host_end];
    if authority.is_empty() || authority.contains('@') || authority.contains(' ') {
        return None;
    }
    if s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    Some(s.to_string())
}

pub fn slugify(s: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in s.chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    out.trim_matches('-').to_string()
}

pub fn percent_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

pub fn strip_win_extended_prefix(p: &str) -> &str {
    p.strip_prefix(r"\\?\UNC\")
        .or_else(|| p.strip_prefix(r"\\?\"))
        .unwrap_or(p)
}
