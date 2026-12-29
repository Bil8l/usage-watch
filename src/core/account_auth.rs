//! OAuth PKCE / Isolated Sign-In & TOCTOU-Safe Rotating Token Refresh.
//!
//! Zero external Cargo crates: built strictly on `std::net::TcpListener`,
//! `crate::platform::crypto`, `crate::platform::http`, and `crate::platform::process`.
//!
//! Safety guarantees:
//! - Isolated sign-in NEVER modifies `~/.codex`, `~/.claude`, or OS Credential Manager.
//! - Subprocess fallbacks (`claude auth login`, `codex login`) always use `spawn_in_job`
//!   (`CREATE_NO_WINDOW`, zero console flashes) inside an ephemeral temp directory
//!   that is guaranteed to be cleaned up on success, cancel, or error.
//! - Rotating token refresh acquires a per-account mutex (`SessionVault::with_account_lock`),
//!   performs active-file read-through, writes to `SessionVault` first, and surgically patches
//!   `source_path` ONLY after re-verifying the on-disk file still belongs to `account_key`
//!   (preserving all unrelated keys like `mcpOAuth` and `oauth_provenance`).

use std::collections::HashMap;
use std::fmt;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crate::core::session_vault::{
    CredentialSourceKind, SessionMeta, SessionRecord, SessionSecret, SessionVault,
};
use crate::json::Json;
use crate::json_obj;
use crate::platform::crypto::{base64_encode, random_bytes, random_uuid_v4, sha256_bytes};
use crate::platform::http::{json_request, request, HttpRequest, HttpResponse};
use crate::platform::process::{open_external_url, spawn_in_job};
use crate::time::{format_iso_utc, now_ms, to_timestamp_ms_json};
use crate::utils::{
    decode_jwt_payload, home_dir, is_jwt_expired, percent_encode_component, read_json_safe,
    short_hash, write_json_safe,
};

pub const CODEX_OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
pub const CODEX_AUTHORIZE_URI: &str = "https://auth.openai.com/oauth/authorize";
pub const CODEX_TOKEN_URI: &str = "https://auth.openai.com/oauth/token";

pub const CLAUDE_OAUTH_CLIENT_ID: &str = "9d1c250a-e61b-44d9-88ed-5944d1962f5e";
pub const CLAUDE_AUTHORIZE_URI: &str = "https://claude.ai/oauth/authorize";
pub const CLAUDE_TOKEN_URI: &str = "https://console.anthropic.com/v1/oauth/token";

pub const ANTIGRAVITY_OAUTH_CLIENT_ID: &str =
    "1071006060591-tmhssin2h21lcre235vtolojh4g403ep.apps.googleusercontent.com";
pub const ANTIGRAVITY_AUTHORIZE_URI: &str = "https://accounts.google.com/o/oauth2/v2/auth";
pub const ANTIGRAVITY_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
pub const ANTIGRAVITY_OAUTH_SCOPES: &str = "https://www.googleapis.com/auth/cloud-platform https://www.googleapis.com/auth/userinfo.email https://www.googleapis.com/auth/userinfo.profile https://www.googleapis.com/auth/cclog https://www.googleapis.com/auth/experimentsandconfigs";

const CODEX_CLAUDE_SKEW_MS: i64 = 5 * 60 * 1000;
const ANTIGRAVITY_SKEW_MS: i64 = 3 * 60 * 1000;
const SIGN_IN_TIMEOUT_MS: u64 = 180_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthError {
    NotFound(String),
    NoRefreshToken(String),
    ReauthRequired(String),
    Network(String),
    UnsupportedProvider(String),
    VaultWriteFailed(String),
}

impl AuthError {
    pub fn needs_reauth(&self) -> bool {
        matches!(
            self,
            AuthError::NotFound(_)
                | AuthError::NoRefreshToken(_)
                | AuthError::ReauthRequired(_)
        )
    }

    pub fn message(&self) -> &str {
        match self {
            AuthError::NotFound(m)
            | AuthError::NoRefreshToken(m)
            | AuthError::ReauthRequired(m)
            | AuthError::Network(m)
            | AuthError::UnsupportedProvider(m)
            | AuthError::VaultWriteFailed(m) => m.as_str(),
        }
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WritebackOutcome {
    Updated,
    AccountSwitched,
    MissingOrUnreadable,
    WriteFailed,
}

fn non_empty_str(val: Option<&str>) -> Option<String> {
    val.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

// ---------------------------------------------------------------------------
// Base64URL, PKCE (S256), Query Parsing & Loopback OAuth Callback Server
// ---------------------------------------------------------------------------

pub fn base64url_encode(bytes: &[u8]) -> String {
    base64_encode(bytes)
        .replace('+', "-")
        .replace('/', "_")
        .trim_end_matches('=')
        .to_string()
}

/// Generates RFC 7636 PKCE `(verifier, challenge, state)` using `S256`.
pub fn generate_pkce() -> (String, String, String) {
    let verifier = base64url_encode(&random_bytes(32));
    let challenge = base64url_encode(&sha256_bytes(verifier.as_bytes()));
    let state = base64url_encode(&random_bytes(24));
    (verifier, challenge, state)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn percent_decode_query_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_query_params(query: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.find('=') {
            Some(idx) => (&pair[..idx], &pair[idx + 1..]),
            None => (pair, ""),
        };
        let key = percent_decode_query_component(k);
        if !key.is_empty() {
            out.insert(key, percent_decode_query_component(v));
        }
    }
    out
}

pub fn parse_http_request_target(request_line: &str) -> Option<(String, HashMap<String, String>)> {
    let mut parts = request_line.split_whitespace();
    let _method = parts.next()?;
    let target = parts.next()?;
    let (path, query) = match target.find('?') {
        Some(idx) => (&target[..idx], &target[idx + 1..]),
        None => (target, ""),
    };
    Some((path.to_string(), parse_query_params(query)))
}

fn send_http_html(stream: &mut std::net::TcpStream, status: &str, body_html: &str) {
    let resp = format!(
        "HTTP/1.1 {}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{}",
        status,
        body_html.len(),
        body_html
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

const CALLBACK_SUCCESS_HTML: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Usage Watch</title><style>body{font-family:system-ui,-apple-system,sans-serif;background:#111318;color:#e8ecf2;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0}div{text-align:center;padding:24px 32px;border-radius:12px;background:#1a1e26;border:1px solid #2b3240}h1{font-size:18px;margin:0 0 8px}p{font-size:14px;color:#9aa4b2;margin:0}</style></head><body><div><h1>Signed in to Usage Watch</h1><p>Signed in to Usage Watch — you can close this tab.</p></div></body></html>";

fn callback_error_html(msg: &str) -> String {
    let escaped = msg
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Usage Watch</title></head><body style=\"font-family:system-ui,sans-serif;background:#111318;color:#f4f4f5;padding:32px;text-align:center\"><h2>Sign-in failed</h2><p>{}</p><p>You can close this tab and try again in Usage Watch.</p></body></html>",
        escaped
    )
}

pub struct LoopbackServer {
    listener: TcpListener,
    port: u16,
}

impl LoopbackServer {
    pub fn bind(bind_addr: &str) -> Result<Self, String> {
        let listener = TcpListener::bind(bind_addr)
            .map_err(|e| format!("Failed to bind loopback callback on {}: {}", bind_addr, e))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Failed to inspect loopback port: {}", e))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("Failed to configure non-blocking loopback listener: {}", e))?;
        Ok(Self { listener, port })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn wait_for_code(
        &self,
        expected_path: &str,
        expected_state: &str,
        cancel: &AtomicBool,
        timeout_ms: u64,
    ) -> Result<String, String> {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(100));
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("Sign-in cancelled".to_string());
            }
            if Instant::now() >= deadline {
                return Err("Sign-in timed out waiting for browser callback".to_string());
            }

            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 8192];
                    let n = match stream.read(&mut buf) {
                        Ok(n) if n > 0 => n,
                        _ => continue,
                    };
                    let req_text = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req_text.lines().next().unwrap_or("");
                    let Some((path, params)) = parse_http_request_target(first_line) else {
                        send_http_html(
                            &mut stream,
                            "400 Bad Request",
                            &callback_error_html("Malformed OAuth callback request."),
                        );
                        continue;
                    };

                    if path != expected_path {
                        send_http_html(&mut stream, "404 Not Found", "Not found");
                        continue;
                    }

                    if let Some(err) = params.get("error").filter(|s| !s.is_empty()) {
                        let desc = params
                            .get("error_description")
                            .filter(|s| !s.is_empty())
                            .map(|d| format!("{}: {}", err, d))
                            .unwrap_or_else(|| err.clone());
                        send_http_html(
                            &mut stream,
                            "400 Bad Request",
                            &callback_error_html(&desc),
                        );
                        return Err(format!("OAuth error: {}", desc));
                    }

                    let got_state = params.get("state").map(String::as_str).unwrap_or("");
                    if got_state != expected_state {
                        send_http_html(
                            &mut stream,
                            "400 Bad Request",
                            &callback_error_html("OAuth state mismatch."),
                        );
                        return Err("OAuth state mismatch".to_string());
                    }

                    let Some(code) = params.get("code").filter(|s| !s.trim().is_empty()) else {
                        send_http_html(
                            &mut stream,
                            "400 Bad Request",
                            &callback_error_html("Missing authorization code."),
                        );
                        return Err("Missing authorization code in OAuth callback".to_string());
                    };

                    send_http_html(&mut stream, "200 OK", CALLBACK_SUCCESS_HTML);
                    return Ok(code.trim().to_string());
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(100));
                }
                Err(e) => {
                    return Err(format!("Loopback callback accept error: {}", e));
                }
            }
        }
    }
}

pub fn run_loopback_callback(
    bind_addr: &str,
    expected_path: &str,
    expected_state: &str,
    cancel: &AtomicBool,
    timeout_ms: u64,
) -> Result<(String, u16), String> {
    let server = LoopbackServer::bind(bind_addr)?;
    let port = server.port();
    let code = server.wait_for_code(expected_path, expected_state, cancel, timeout_ms)?;
    Ok((code, port))
}

// ---------------------------------------------------------------------------
// Token Expiry & Auth JSON Parsing / Surgical Patching
// ---------------------------------------------------------------------------

pub fn jwt_exp_ms(token: &str) -> Option<i64> {
    let payload = decode_jwt_payload(token)?;
    let exp = payload.get_f64("exp")?;
    if !exp.is_finite() || exp <= 0.0 {
        return None;
    }
    Some(if exp > 1_000_000_000_000.0 {
        exp.round() as i64
    } else {
        (exp * 1000.0).round() as i64
    })
}

pub fn freshness_skew_ms(provider: &str) -> i64 {
    match provider {
        "antigravity" => ANTIGRAVITY_SKEW_MS,
        _ => CODEX_CLAUDE_SKEW_MS,
    }
}

pub fn is_token_expiring(secret: &SessionSecret, now: i64, skew_ms: i64) -> bool {
    if secret.access_token.trim().is_empty() {
        return true;
    }
    let check_at = now.saturating_add(skew_ms.max(0));
    if let Some(exp) = secret.expires_at {
        if exp > 0 && exp <= check_at {
            return true;
        }
    }
    is_jwt_expired(&secret.access_token, check_at)
}

fn extract_openai_jwt_claims(
    id_token: Option<&str>,
    access_token: &str,
) -> (Option<String>, Option<String>, Option<String>) {
    let id_jwt = id_token.and_then(decode_jwt_payload);
    let acc_jwt = decode_jwt_payload(access_token);

    let pick_str = |key: &str| -> Option<String> {
        id_jwt
            .as_ref()
            .and_then(|j| non_empty_str(j.get_str(key)))
            .or_else(|| acc_jwt.as_ref().and_then(|j| non_empty_str(j.get_str(key))))
    };

    let email = pick_str("email").or_else(|| {
        acc_jwt
            .as_ref()
            .and_then(|j| j.get("https://api.openai.com/profile"))
            .and_then(|p| non_empty_str(p.get_str("email")))
    });
    let name = pick_str("name");
    let account_id = id_jwt
        .as_ref()
        .and_then(|j| j.get("https://api.openai.com/auth"))
        .and_then(|a| non_empty_str(a.get_str("chatgpt_account_id")))
        .or_else(|| {
            acc_jwt
                .as_ref()
                .and_then(|j| j.get("https://api.openai.com/auth"))
                .and_then(|a| non_empty_str(a.get_str("chatgpt_account_id")))
        });

    (email, name, account_id)
}

pub fn parse_codex_auth_json(
    parsed: &Json,
    source_path: Option<PathBuf>,
    source_kind: CredentialSourceKind,
    source_label: &str,
    now: i64,
) -> Option<SessionRecord> {
    if !parsed.is_object() {
        return None;
    }
    let tokens = parsed.get("tokens").filter(|v| v.is_object());
    let access_token = non_empty_str(
        tokens
            .and_then(|t| t.get_str("access_token"))
            .or_else(|| parsed.get_str("accessToken"))
            .or_else(|| parsed.get_str("access_token")),
    )?;
    let refresh_token = non_empty_str(
        tokens
            .and_then(|t| t.get_str("refresh_token"))
            .or_else(|| parsed.get_str("refreshToken"))
            .or_else(|| parsed.get_str("refresh_token")),
    );
    let id_token = non_empty_str(
        tokens
            .and_then(|t| t.get_str("id_token"))
            .or_else(|| parsed.get_str("idToken"))
            .or_else(|| parsed.get_str("id_token")),
    );

    let (jwt_email, jwt_name, jwt_account_id) =
        extract_openai_jwt_claims(id_token.as_deref(), &access_token);

    let account_id = non_empty_str(
        tokens
            .and_then(|t| t.get_str("account_id"))
            .or_else(|| parsed.get_str("accountId")),
    )
    .or(jwt_account_id);

    let prov = tokens
        .and_then(|t| t.get("oauth_provenance"))
        .filter(|v| v.is_object());
    let client_id = prov.and_then(|p| non_empty_str(p.get_str("client_id")));
    let token_uri = prov
        .and_then(|p| non_empty_str(p.get_str("issuer")))
        .filter(|iss| iss.starts_with("https://"))
        .map(|iss| format!("{}/oauth/token", iss.trim_end_matches('/')));

    let expires_at = jwt_exp_ms(&access_token);
    let updated_at = parsed
        .get("last_refresh")
        .and_then(to_timestamp_ms_json)
        .unwrap_or(now);

    let account_key = account_id
        .clone()
        .unwrap_or_else(|| format!("tok-{}", short_hash(&access_token, 12)));

    let has_refresh_token = refresh_token.is_some();
    Some(SessionRecord {
        meta: SessionMeta {
            provider_type: "codex".to_string(),
            account_key,
            email: jwt_email,
            name: jwt_name,
            source_kind,
            source_path,
            source_label: source_label.to_string(),
            has_refresh_token,
            expires_at,
            updated_at,
            last_refresh_at: parsed.get("last_refresh").and_then(to_timestamp_ms_json),
            auth_error: None,
            last_ping: None,
        },
        secret: SessionSecret {
            access_token,
            refresh_token,
            id_token,
            expires_at,
            refresh_expires_at: None,
            client_id,
            client_secret: None,
            token_uri,
            account_id,
            organization_id: None,
            project_id: None,
            scopes: Vec::new(),
            subscription_type: None,
            raw_extra: None,
        },
    })
}

/// Surgically updates ONLY Codex token fields while preserving `auth_mode`, `OPENAI_API_KEY`,
/// `tokens.oauth_provenance`, `tokens.login_owner_id`, `tokens.account_id`, and any unknown keys.
pub fn patch_codex_auth_json(existing: &Json, secret: &SessionSecret, now: i64) -> Json {
    let mut out = if existing.is_object() {
        existing.clone()
    } else {
        Json::object()
    };
    let mut tokens = out
        .get("tokens")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(Json::object);
    tokens.set("access_token", Json::Str(secret.access_token.clone()));
    if let Some(ref rt) = secret.refresh_token {
        tokens.set("refresh_token", Json::Str(rt.clone()));
    }
    if let Some(ref idt) = secret.id_token {
        tokens.set("id_token", Json::Str(idt.clone()));
    }
    if tokens.get_str("account_id").is_none() {
        if let Some(ref aid) = secret.account_id {
            tokens.set("account_id", Json::Str(aid.clone()));
        }
    }
    out.set("tokens", tokens);
    out.set("last_refresh", Json::Str(format_iso_utc(now)));
    out
}

pub fn parse_claude_credentials_json(
    parsed: &Json,
    claude_json: Option<&Json>,
    source_path: Option<PathBuf>,
    source_kind: CredentialSourceKind,
    source_label: &str,
    now: i64,
) -> Option<SessionRecord> {
    if !parsed.is_object() {
        return None;
    }
    let oauth = parsed.get("claudeAiOauth").filter(|v| v.is_object())?;
    let access_token = non_empty_str(oauth.get_str("accessToken"))?;
    let refresh_token = non_empty_str(oauth.get_str("refreshToken"));
    let expires_at = oauth
        .get_i64("expiresAt")
        .filter(|&t| t > 0)
        .or_else(|| jwt_exp_ms(&access_token));
    let refresh_expires_at = oauth.get_i64("refreshTokenExpiresAt").filter(|&t| t > 0);
    let scopes = oauth
        .get("scopes")
        .and_then(Json::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Json::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    let subscription_type = non_empty_str(oauth.get_str("subscriptionType"));
    let oauth_account_uuid = non_empty_str(oauth.get_str("accountUuid"));
    let organization_id = non_empty_str(oauth.get_str("organizationUuid"));

    let acct_obj = claude_json
        .and_then(|c| c.get("oauthAccount"))
        .filter(|v| v.is_object());
    let email = acct_obj
        .and_then(|a| {
            non_empty_str(a.get_str("emailAddress")).or_else(|| non_empty_str(a.get_str("email")))
        });
    let name = acct_obj
        .and_then(|a| {
            non_empty_str(a.get_str("displayName")).or_else(|| non_empty_str(a.get_str("fullName")))
        });
    let account_uuid = oauth_account_uuid.or_else(|| {
        acct_obj.and_then(|a| {
            non_empty_str(a.get_str("accountUuid")).or_else(|| non_empty_str(a.get_str("uuid")))
        })
    });

    let account_key = email
        .as_deref()
        .map(|e| e.to_ascii_lowercase())
        .or_else(|| account_uuid.clone())
        .unwrap_or_else(|| format!("tok-{}", short_hash(&access_token, 12)));

    let has_refresh_token = refresh_token.is_some();
    Some(SessionRecord {
        meta: SessionMeta {
            provider_type: "claude".to_string(),
            account_key,
            email,
            name,
            source_kind,
            source_path,
            source_label: source_label.to_string(),
            has_refresh_token,
            expires_at,
            updated_at: now,
            last_refresh_at: None,
            auth_error: None,
            last_ping: None,
        },
        secret: SessionSecret {
            access_token,
            refresh_token,
            id_token: None,
            expires_at,
            refresh_expires_at,
            client_id: Some(CLAUDE_OAUTH_CLIENT_ID.to_string()),
            client_secret: None,
            token_uri: Some(CLAUDE_TOKEN_URI.to_string()),
            account_id: account_uuid,
            organization_id,
            project_id: None,
            scopes,
            subscription_type,
            raw_extra: None,
        },
    })
}

/// Surgically updates ONLY `claudeAiOauth.{accessToken, refreshToken, expiresAt, refreshTokenExpiresAt}`
/// while preserving `mcpOAuth` and every other key in `.credentials.json`.
pub fn patch_claude_credentials_json(existing: &Json, secret: &SessionSecret) -> Json {
    let mut out = if existing.is_object() {
        existing.clone()
    } else {
        Json::object()
    };
    let mut oauth = out
        .get("claudeAiOauth")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(Json::object);
    oauth.set("accessToken", Json::Str(secret.access_token.clone()));
    if let Some(ref rt) = secret.refresh_token {
        oauth.set("refreshToken", Json::Str(rt.clone()));
    }
    if let Some(exp) = secret.expires_at {
        oauth.set("expiresAt", Json::from(exp));
    }
    if let Some(rexp) = secret.refresh_expires_at {
        oauth.set("refreshTokenExpiresAt", Json::from(rexp));
    }
    out.set("claudeAiOauth", oauth);
    out
}

pub fn parse_antigravity_oauth_json(
    parsed: &Json,
    source_path: Option<PathBuf>,
    source_kind: CredentialSourceKind,
    source_label: &str,
    now: i64,
) -> Option<SessionRecord> {
    if !parsed.is_object() {
        return None;
    }
    let tok_obj = parsed.get("token").filter(|v| v.is_object());
    let access_token = non_empty_str(
        tok_obj
            .and_then(|t| t.get_str("access_token"))
            .or_else(|| parsed.get_str("access_token")),
    )?;
    let refresh_token = non_empty_str(
        tok_obj
            .and_then(|t| t.get_str("refresh_token"))
            .or_else(|| parsed.get_str("refresh_token")),
    );
    let email = non_empty_str(
        parsed
            .get_str("id_token_email")
            .or_else(|| parsed.get_str("email")),
    )
    .filter(|e| e.contains('@'))?;

    let expires_at = tok_obj
        .and_then(|t| t.get("expiry").or_else(|| t.get("expiry_date")))
        .or_else(|| parsed.get("expiry").or_else(|| parsed.get("expiry_date")))
        .and_then(to_timestamp_ms_json);

    let client_id = non_empty_str(
        parsed
            .get_str("client_id")
            .or_else(|| tok_obj.and_then(|t| t.get_str("client_id"))),
    );
    let client_secret = non_empty_str(
        parsed
            .get_str("client_secret")
            .or_else(|| tok_obj.and_then(|t| t.get_str("client_secret"))),
    );
    let token_uri = non_empty_str(
        parsed
            .get_str("token_uri")
            .or_else(|| tok_obj.and_then(|t| t.get_str("token_uri"))),
    );
    let project_id = non_empty_str(parsed.get_str("project_id"));

    let norm_email = email.to_ascii_lowercase();
    let has_refresh_token = refresh_token.is_some();

    Some(SessionRecord {
        meta: SessionMeta {
            provider_type: "antigravity".to_string(),
            account_key: norm_email.clone(),
            email: Some(norm_email),
            name: non_empty_str(parsed.get_str("name")),
            source_kind,
            source_path,
            source_label: source_label.to_string(),
            has_refresh_token,
            expires_at,
            updated_at: now,
            last_refresh_at: None,
            auth_error: None,
            last_ping: None,
        },
        secret: SessionSecret {
            access_token,
            refresh_token,
            id_token: non_empty_str(
                tok_obj
                    .and_then(|t| t.get_str("id_token"))
                    .or_else(|| parsed.get_str("id_token")),
            ),
            expires_at,
            refresh_expires_at: None,
            client_id,
            client_secret,
            token_uri,
            account_id: None,
            organization_id: None,
            project_id,
            scopes: Vec::new(),
            subscription_type: None,
            raw_extra: None,
        },
    })
}

/// Surgically updates ONLY `token.{access_token, refresh_token, expiry, expires_in}`
/// while preserving `auth_method`, `id_token_email`, and any unknown keys.
pub fn patch_antigravity_oauth_json(existing: &Json, secret: &SessionSecret, now: i64) -> Json {
    let mut out = if existing.is_object() {
        existing.clone()
    } else {
        Json::object()
    };
    let mut tok = out
        .get("token")
        .filter(|v| v.is_object())
        .cloned()
        .unwrap_or_else(Json::object);
    tok.set("access_token", Json::Str(secret.access_token.clone()));
    if let Some(ref rt) = secret.refresh_token {
        tok.set("refresh_token", Json::Str(rt.clone()));
    }
    if let Some(exp) = secret.expires_at {
        tok.set("expiry", Json::Str(format_iso_utc(exp)));
        let rem_sec = ((exp - now) / 1000).max(0);
        tok.set("expires_in", Json::from(rem_sec));
    }
    if tok.get_str("token_type").is_none() {
        tok.set("token_type", Json::Str("Bearer".to_string()));
    }
    out.set("token", tok);
    out
}

fn find_companion_claude_json(credentials_path: &Path) -> Option<Json> {
    let claude_dir = credentials_path.parent()?;
    // Try `<dir>/.claude.json` first (isolated CLAUDE_CONFIG_DIR), then `<parent>/.claude.json` (`~/.claude/.credentials.json` -> `~/.claude.json`).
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

pub fn read_auth_file_record(
    provider: &str,
    path: &Path,
    source_kind: CredentialSourceKind,
    source_label: &str,
    now: i64,
) -> Option<SessionRecord> {
    let parsed = read_json_safe(path)?;
    match provider {
        "codex" => parse_codex_auth_json(
            &parsed,
            Some(path.to_path_buf()),
            source_kind,
            source_label,
            now,
        ),
        "claude" => {
            let companion = find_companion_claude_json(path);
            parse_claude_credentials_json(
                &parsed,
                companion.as_ref(),
                Some(path.to_path_buf()),
                source_kind,
                source_label,
                now,
            )
        }
        "antigravity" => parse_antigravity_oauth_json(
            &parsed,
            Some(path.to_path_buf()),
            source_kind,
            source_label,
            now,
        ),
        _ => None,
    }
}

fn disk_record_matches_account(
    provider: &str,
    disk_record: &SessionRecord,
    expected_account_key: &str,
    expected_account_id: Option<&str>,
) -> bool {
    if disk_record
        .meta
        .account_key
        .eq_ignore_ascii_case(expected_account_key)
    {
        return true;
    }
    if provider == "claude" {
        // Claude `.credentials.json` alone may have `accountUuid` while `account_key` is email.
        if let (Some(disk_aid), Some(exp_aid)) =
            (disk_record.secret.account_id.as_deref(), expected_account_id)
        {
            if !disk_aid.is_empty() && disk_aid == exp_aid {
                return true;
            }
        }
    }
    false
}

/// Re-verifies the on-disk auth file still belongs to `expected_account_key`, patches ONLY
/// token fields preserving all unrelated keys, and atomically writes it back.
pub fn writeback_auth_file_if_matching(
    provider: &str,
    path: &Path,
    expected_account_key: &str,
    secret: &SessionSecret,
    now: i64,
) -> WritebackOutcome {
    let Some(existing_json) = read_json_safe(path) else {
        return WritebackOutcome::MissingOrUnreadable;
    };
    let Some(disk_rec) =
        read_auth_file_record(provider, path, CredentialSourceKind::ActiveCliFile, "", now)
    else {
        return WritebackOutcome::MissingOrUnreadable;
    };
    if !disk_record_matches_account(
        provider,
        &disk_rec,
        expected_account_key,
        secret.account_id.as_deref(),
    ) {
        return WritebackOutcome::AccountSwitched;
    }

    let patched = match provider {
        "codex" => patch_codex_auth_json(&existing_json, secret, now),
        "claude" => patch_claude_credentials_json(&existing_json, secret),
        "antigravity" => patch_antigravity_oauth_json(&existing_json, secret, now),
        _ => return WritebackOutcome::MissingOrUnreadable,
    };

    if write_json_safe(path, &patched) {
        WritebackOutcome::Updated
    } else {
        WritebackOutcome::WriteFailed
    }
}

// ---------------------------------------------------------------------------
// Per-Account TOCTOU-Safe Rotating Refresh
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct RefreshTokenOutcome {
    access_token: String,
    refresh_token: Option<String>,
    id_token: Option<String>,
    expires_at: Option<i64>,
    refresh_expires_at: Option<i64>,
}

#[derive(Clone, Debug)]
enum RefreshFailure {
    InvalidGrant(String),
    Network(String),
}

fn form_encode(pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut out = String::new();
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        out.push_str(&percent_encode_component(k));
        out.push('=');
        out.push_str(&percent_encode_component(v));
    }
    out.into_bytes()
}

fn post_form(url: &str, pairs: &[(&str, &str)], timeout_ms: u32) -> HttpResponse {
    let body = form_encode(pairs);
    let req = HttpRequest {
        method: "POST".to_string(),
        url: url.to_string(),
        headers: vec![
            (
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ),
            ("Accept".to_string(), "application/json".to_string()),
        ],
        body: Some(body),
        timeout_ms,
        reject_unauthorized: true,
        max_redirects: 3,
        max_bytes: 2 * 1024 * 1024,
    };
    request(&req)
}

fn classify_refresh_http_error(res: &HttpResponse) -> RefreshFailure {
    let body_text = res.text();
    let lower = body_text.to_ascii_lowercase();
    let parsed_json = res.json();
    let err_code = parsed_json
        .as_ref()
        .and_then(|j| {
            non_empty_str(j.get_str("error")).or_else(|| {
                j.get("error")
                    .and_then(|e| non_empty_str(e.get_str("code")))
            })
        })
        .unwrap_or_default()
        .to_ascii_lowercase();
    let err_desc = parsed_json
        .as_ref()
        .and_then(|j| non_empty_str(j.get_str("error_description")))
        .unwrap_or_default()
        .to_ascii_lowercase();

    // Never revoke or mark healthy refresh tokens expired on client configuration / request errors.
    let is_client_config_err = matches!(err_code.as_str(), "invalid_request" | "invalid_client")
        || err_desc.contains("client_secret")
        || lower.contains("client_secret");

    if is_client_config_err {
        let detail = if !err_desc.is_empty() {
            format!("OAuth client error (HTTP {} {}): {}", res.status, err_code, err_desc)
        } else if !err_code.is_empty() {
            format!("OAuth client error (HTTP {} {})", res.status, err_code)
        } else {
            format!("OAuth client error (HTTP {})", res.status)
        };
        return RefreshFailure::Network(detail);
    }

    let is_invalid_grant_code = matches!(
        err_code.as_str(),
        "invalid_grant"
            | "invalid_refresh_token"
            | "refresh_token_invalidated"
            | "refresh_token_reused"
            | "invalid_token"
            | "unauthorized_client"
    ) || lower.contains("invalid_grant")
        || lower.contains("invalid_refresh_token")
        || lower.contains("refresh_token_invalidated")
        || lower.contains("refresh_token_reused");

    let is_invalid_grant = res.status != 0 && (is_invalid_grant_code || res.status == 401);

    if is_invalid_grant {
        let detail = if err_code.is_empty() {
            format!("HTTP {}", res.status)
        } else {
            format!("HTTP {} ({})", res.status, err_code)
        };
        RefreshFailure::InvalidGrant(detail)
    } else {
        let msg = if !err_code.is_empty() {
            format!("Token refresh failed (HTTP {} {})", res.status, err_code)
        } else {
            res.error
                .clone()
                .unwrap_or_else(|| format!("Token refresh failed (HTTP {})", res.status))
        };
        RefreshFailure::Network(msg)
    }
}

fn extract_oauth_secret_for_client_id(text: &str, client_id: &str) -> Option<String> {
    if client_id.is_empty() {
        return None;
    }
    let mut search_from = 0usize;
    while let Some(rel) = text[search_from..].find(client_id) {
        let after = search_from + rel + client_id.len();
        let window_end = text.len().min(after + 256);
        let window = &text[after..window_end];
        for quote in ['"', '\''] {
            let needle = format!("{quote}GOCSPX-");
            if let Some(pos) = window.find(&needle) {
                let start = pos + 1;
                let rest = &window[start..];
                if let Some(end) = rest.find(quote) {
                    let candidate = &rest[..end];
                    if (20..=64).contains(&candidate.len())
                        && candidate
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                    {
                        return Some(candidate.to_string());
                    }
                }
            }
        }
        search_from = after;
    }
    None
}

fn installed_antigravity_oauth_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let home = home_dir();

    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let p = PathBuf::from(local).join("Programs");
            paths.push(p.join("Antigravity IDE").join("resources").join("app").join("out").join("main.js"));
            paths.push(p.join("Antigravity").join("resources").join("app").join("out").join("main.js"));
        }
        if let Ok(pf) = std::env::var("ProgramFiles") {
            let p = PathBuf::from(pf);
            paths.push(p.join("Antigravity IDE").join("resources").join("app").join("out").join("main.js"));
            paths.push(p.join("Antigravity").join("resources").join("app").join("out").join("main.js"));
        }
    }

    #[cfg(target_os = "macos")]
    {
        for base in [PathBuf::from("/Applications"), home.join("Applications")] {
            paths.push(base.join("Antigravity IDE.app/Contents/Resources/app/out/main.js"));
            paths.push(base.join("Antigravity.app/Contents/Resources/app/out/main.js"));
        }
    }

    #[cfg(target_os = "linux")]
    {
        for base in [
            PathBuf::from("/usr/share/antigravity-ide"),
            PathBuf::from("/opt/antigravity-ide"),
            PathBuf::from("/usr/share/antigravity"),
            PathBuf::from("/opt/antigravity"),
            home.join(".local/share/antigravity-ide"),
        ] {
            paths.push(base.join("resources/app/out/main.js"));
        }
    }

    let _ = &home;
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for bin_name in ["antigravity-ide", "antigravity-ide.cmd", "antigravity", "antigravity.cmd"] {
                let candidate = dir.join(bin_name);
                if candidate.is_file() {
                    if let Some(parent) = dir.parent() {
                        let js = parent.join("resources").join("app").join("out").join("main.js");
                        if !paths.contains(&js) {
                            paths.push(js);
                        }
                    }
                }
            }
        }
    }

    paths
}

fn discover_installed_antigravity_client_secret(client_id: &str) -> Option<String> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<HashMap<String, Option<String>>>> =
        std::sync::OnceLock::new();
    let map = CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    if let Ok(guard) = map.lock() {
        if let Some(hit) = guard.get(client_id) {
            return hit.clone();
        }
    }

    let mut found = None;
    for path in installed_antigravity_oauth_paths() {
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > 64 * 1024 * 1024 {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        if let Some(secret) = extract_oauth_secret_for_client_id(&text, client_id) {
            found = Some(secret);
            break;
        }
    }

    if let Ok(mut guard) = map.lock() {
        guard.insert(client_id.to_string(), found.clone());
    }
    found
}

fn resolve_antigravity_client(secret: &SessionSecret) -> (String, Option<String>) {
    let env_cid = std::env::var("UW_ANTIGRAVITY_CLIENT_ID")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let has_custom_session_cid = secret
        .client_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty() && s != ANTIGRAVITY_OAUTH_CLIENT_ID);
    let client_id = secret
        .client_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or(env_cid)
        .unwrap_or_else(|| ANTIGRAVITY_OAUTH_CLIENT_ID.to_string());
    let client_secret = secret
        .client_secret
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            if has_custom_session_cid {
                None
            } else {
                std::env::var("UW_ANTIGRAVITY_CLIENT_SECRET")
                    .ok()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            }
        })
        .or_else(|| discover_installed_antigravity_client_secret(&client_id));
    (client_id, client_secret)
}

fn execute_http_refresh(
    provider: &str,
    record: &SessionRecord,
    now: i64,
) -> Result<RefreshTokenOutcome, RefreshFailure> {
    let rt = record
        .secret
        .refresh_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| RefreshFailure::InvalidGrant("missing refresh token".to_string()))?;

    let res = match provider {
        "codex" => {
            let url = record
                .secret
                .token_uri
                .as_deref()
                .filter(|u| u.starts_with("https://"))
                .unwrap_or(CODEX_TOKEN_URI);
            let client_id = record
                .secret
                .client_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(CODEX_OAUTH_CLIENT_ID);
            let body = json_obj! {
                "grant_type" => "refresh_token",
                "client_id" => client_id,
                "refresh_token" => rt,
                "scope" => "openid profile email",
            };
            json_request("POST", url, &[], Some(&body), 12_000, true)
        }
        "claude" => {
            let url = record
                .secret
                .token_uri
                .as_deref()
                .filter(|u| u.starts_with("https://"))
                .unwrap_or(CLAUDE_TOKEN_URI);
            let client_id = record
                .secret
                .client_id
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or(CLAUDE_OAUTH_CLIENT_ID);
            let body = json_obj! {
                "grant_type" => "refresh_token",
                "client_id" => client_id,
                "refresh_token" => rt,
            };
            json_request("POST", url, &[], Some(&body), 12_000, true)
        }
        "antigravity" => {
            let url = record
                .secret
                .token_uri
                .as_deref()
                .filter(|u| u.starts_with("https://"))
                .unwrap_or(ANTIGRAVITY_TOKEN_URI);
            let (client_id, client_secret) = resolve_antigravity_client(&record.secret);
            let mut pairs: Vec<(&str, &str)> = vec![
                ("grant_type", "refresh_token"),
                ("client_id", client_id.as_str()),
                ("refresh_token", rt),
            ];
            if let Some(ref csec) = client_secret {
                pairs.push(("client_secret", csec.as_str()));
            }
            post_form(url, &pairs, 12_000)
        }
        _ => {
            return Err(RefreshFailure::Network(format!(
                "Unsupported provider: {}",
                provider
            )));
        }
    };

    if !res.ok {
        return Err(classify_refresh_http_error(&res));
    }

    let Some(json) = res.json() else {
        return Err(RefreshFailure::Network(
            "Invalid JSON response from OAuth token endpoint".to_string(),
        ));
    };

    let Some(access_token) = non_empty_str(json.get_str("access_token")) else {
        return Err(RefreshFailure::Network(
            "OAuth token response missing access_token".to_string(),
        ));
    };

    let new_refresh = non_empty_str(json.get_str("refresh_token"));
    let new_id = non_empty_str(json.get_str("id_token"));
    let expires_at = json
        .get_i64("expires_in")
        .filter(|&s| s > 0)
        .map(|s| now + s * 1000)
        .or_else(|| jwt_exp_ms(&access_token));
    let refresh_expires_at = json
        .get_i64("refresh_token_expires_in")
        .filter(|&s| s > 0)
        .map(|s| now + s * 1000);

    Ok(RefreshTokenOutcome {
        access_token,
        refresh_token: new_refresh,
        id_token: new_id,
        expires_at,
        refresh_expires_at,
    })
}

fn should_adopt_disk_record(vault_rec: &SessionRecord, disk_rec: &SessionRecord, now: i64) -> bool {
    let token_differs = disk_rec.secret.access_token != vault_rec.secret.access_token
        || (disk_rec.secret.has_refresh_token()
            && disk_rec.secret.refresh_token != vault_rec.secret.refresh_token);
    if !token_differs {
        return false;
    }
    // Never replace a refresh-capable record with an access-only disk record unless disk is unexpired
    // and we preserve the existing refresh token — handle safely by requiring refresh parity or newer expiry.
    let disk_exp = disk_rec.secret.expires_at;
    let vault_exp = vault_rec.secret.expires_at;
    let disk_unexpired = !is_token_expiring(&disk_rec.secret, now, 0);
    let vault_expiring = is_token_expiring(&vault_rec.secret, now, 0);
    match (vault_exp, disk_exp) {
        (Some(ve), Some(de)) => de > ve || (disk_unexpired && vault_expiring),
        (None, Some(_)) => disk_unexpired,
        _ => disk_unexpired && (vault_expiring || disk_rec.meta.updated_at >= vault_rec.meta.updated_at),
    }
}

fn merge_adopted_disk(vault_rec: &SessionRecord, disk_rec: &SessionRecord, now: i64) -> SessionRecord {
    let mut adopted = vault_rec.clone();
    adopted.secret.access_token = disk_rec.secret.access_token.clone();
    if disk_rec.secret.has_refresh_token() {
        adopted.secret.refresh_token = disk_rec.secret.refresh_token.clone();
    }
    if disk_rec.secret.id_token.is_some() {
        adopted.secret.id_token = disk_rec.secret.id_token.clone();
    }
    if disk_rec.secret.expires_at.is_some() {
        adopted.secret.expires_at = disk_rec.secret.expires_at;
    }
    if disk_rec.secret.refresh_expires_at.is_some() {
        adopted.secret.refresh_expires_at = disk_rec.secret.refresh_expires_at;
    }
    if adopted.meta.email.is_none() {
        adopted.meta.email = disk_rec.meta.email.clone();
    }
    if adopted.meta.name.is_none() {
        adopted.meta.name = disk_rec.meta.name.clone();
    }
    adopted.meta.has_refresh_token = adopted.secret.has_refresh_token();
    adopted.meta.expires_at = adopted.secret.expires_at;
    adopted.meta.updated_at = now;
    adopted.meta.auth_error = None;
    adopted
}

fn ensure_fresh_token_with_refresher<F>(
    vault: &SessionVault,
    provider: &str,
    account_key: &str,
    force_refresh: bool,
    now: i64,
    mut refresher: F,
) -> Result<SessionRecord, AuthError>
where
    F: FnMut(&str, &SessionRecord, i64) -> Result<RefreshTokenOutcome, RefreshFailure>,
{
    if !matches!(provider, "codex" | "claude" | "antigravity") {
        return Err(AuthError::UnsupportedProvider(format!(
            "Unsupported OAuth provider: {}",
            provider
        )));
    }

    let skew_ms = freshness_skew_ms(provider);

    vault.with_account_lock(provider, account_key, || {
        let mut record = vault.get(provider, account_key).ok_or_else(|| {
            AuthError::NotFound(format!(
                "No saved session for {}:{}",
                provider, account_key
            ))
        })?;

        // Step 3: Active-file read-through (TOCTOU guard)
        if let Some(ref source_path) = record.meta.source_path.clone() {
            if let Some(disk_rec) = read_auth_file_record(
                provider,
                source_path,
                record.meta.source_kind,
                &record.meta.source_label,
                now,
            ) {
                if disk_record_matches_account(
                    provider,
                    &disk_rec,
                    account_key,
                    record.secret.account_id.as_deref(),
                ) {
                    if should_adopt_disk_record(&record, &disk_rec, now) {
                        let adopted = merge_adopted_disk(&record, &disk_rec, now);
                        let _ = vault.upsert(adopted.clone());
                        record = adopted;
                    }
                } else {
                    // User switched the CLI to a different account — detach immediately so
                    // future refreshes NEVER overwrite the new CLI account's auth file!
                    let _ = vault.detach_source_path(provider, account_key);
                    record.meta.source_path = None;
                    record.meta.source_kind = CredentialSourceKind::VaultOAuth;
                }
            }
        }

        // Step 4: Freshness check (zero network calls if fresh)
        if !force_refresh && !is_token_expiring(&record.secret, now, skew_ms) {
            return Ok(record);
        }

        // Step 5: Requires refresh token
        if !record.secret.has_refresh_token() {
            let msg = "Session expired · sign in again".to_string();
            let _ = vault.set_auth_error(provider, account_key, Some(msg.clone()));
            return Err(AuthError::NoRefreshToken(msg));
        }

        // Perform refresh
        let refresh_res = refresher(provider, &record, now);
        match refresh_res {
            Ok(outcome) => {
                let mut updated = record.clone();
                updated.secret.access_token = outcome.access_token;
                // Preserve existing refresh_token when provider omits it (e.g. Google OAuth).
                if let Some(new_rt) = outcome.refresh_token {
                    updated.secret.refresh_token = Some(new_rt);
                }
                if let Some(new_id) = outcome.id_token {
                    updated.secret.id_token = Some(new_id);
                }
                updated.secret.expires_at = outcome.expires_at;
                if outcome.refresh_expires_at.is_some() {
                    updated.secret.refresh_expires_at = outcome.refresh_expires_at;
                }
                updated.meta.has_refresh_token = updated.secret.has_refresh_token();
                updated.meta.expires_at = updated.secret.expires_at;
                updated.meta.updated_at = now;
                updated.meta.last_refresh_at = Some(now);
                updated.meta.auth_error = None;

                // Step 6a: Persist rotated token to SessionVault FIRST (atomic).
                if !vault.upsert(updated.clone()) {
                    return Err(AuthError::VaultWriteFailed(
                        "Failed to encrypt and save refreshed session to vault".to_string(),
                    ));
                }

                // Step 6b: For rotating providers (`codex`, `claude`), atomically patch
                // `source_path` ONLY after re-verifying it still belongs to `account_key`.
                if matches!(provider, "codex" | "claude") {
                    if let Some(ref source_path) = updated.meta.source_path.clone() {
                        match writeback_auth_file_if_matching(
                            provider,
                            source_path,
                            account_key,
                            &updated.secret,
                            now,
                        ) {
                            WritebackOutcome::AccountSwitched => {
                                let _ = vault.detach_source_path(provider, account_key);
                                updated.meta.source_path = None;
                                updated.meta.source_kind = CredentialSourceKind::VaultOAuth;
                            }
                            WritebackOutcome::Updated
                            | WritebackOutcome::MissingOrUnreadable
                            | WritebackOutcome::WriteFailed => {}
                        }
                    }
                }

                Ok(updated)
            }
            Err(RefreshFailure::InvalidGrant(_detail)) => {
                // TOCTOU recovery: another process (e.g. active CLI) may have just rotated
                // the single-use refresh token on disk while we were about to refresh.
                if let Some(ref source_path) = record.meta.source_path.clone() {
                    if let Some(disk_rec) = read_auth_file_record(
                        provider,
                        source_path,
                        record.meta.source_kind,
                        &record.meta.source_label,
                        now,
                    ) {
                        if disk_record_matches_account(
                            provider,
                            &disk_rec,
                            account_key,
                            record.secret.account_id.as_deref(),
                        ) {
                            let differs = disk_rec.secret.access_token != record.secret.access_token
                                || disk_rec.secret.refresh_token != record.secret.refresh_token;
                            if differs && !is_token_expiring(&disk_rec.secret, now, skew_ms) {
                                let adopted = merge_adopted_disk(&record, &disk_rec, now);
                                if vault.upsert(adopted.clone()) {
                                    return Ok(adopted);
                                }
                            }
                        } else {
                            let _ = vault.detach_source_path(provider, account_key);
                        }
                    }
                }
                let msg = "Session expired · sign in again".to_string();
                let _ = vault.set_auth_error(provider, account_key, Some(msg.clone()));
                Err(AuthError::ReauthRequired(msg))
            }
            Err(RefreshFailure::Network(msg)) => Err(AuthError::Network(msg)),
        }
    })
}

/// Ensures `(provider, account_key)` has a valid, non-expiring access token in `vault`,
/// performing per-account locked active-file read-through, OAuth refresh, and atomic
/// dual writeback for rotating refresh tokens.
pub fn ensure_fresh_token(
    vault: &SessionVault,
    provider: &str,
    account_key: &str,
    force_refresh: bool,
    now: i64,
) -> Result<SessionRecord, AuthError> {
    ensure_fresh_token_with_refresher(
        vault,
        provider,
        account_key,
        force_refresh,
        now,
        execute_http_refresh,
    )
}

// ---------------------------------------------------------------------------
// Isolated Multi-Account Sign-In (`sign_in_account`)
// ---------------------------------------------------------------------------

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
            .map_err(|e| format!("Failed to create ephemeral auth temp dir: {}", e))?;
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

/// Locates an installed CLI binary (`"claude"` or `"codex"`), preferring native `.exe`
/// executables over `.cmd` shims on Windows.
pub fn find_cli_binary(name: &str) -> Option<PathBuf> {
    let home = home_dir();
    let mut candidates: Vec<PathBuf> = Vec::new();

    #[cfg(windows)]
    {
        let local_app = std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        let app_data = std::env::var("APPDATA")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));

        match name {
            "claude" => {
                candidates.push(home.join(".local").join("bin").join("claude.exe"));
                candidates.push(local_app.join("Programs").join("claude").join("claude.exe"));
            }
            "codex" => {
                candidates.push(
                    local_app
                        .join("Programs")
                        .join("OpenAI")
                        .join("Codex")
                        .join("bin")
                        .join("codex.exe"),
                );
                candidates.push(home.join(".local").join("bin").join("codex.exe"));
            }
            _ => {}
        }

        if let Some(path_os) = std::env::var_os("PATH") {
            let exe_name = format!("{}.exe", name);
            for dir in std::env::split_paths(&path_os) {
                candidates.push(dir.join(&exe_name));
            }
            let cmd_name = format!("{}.cmd", name);
            for dir in std::env::split_paths(&path_os) {
                candidates.push(dir.join(&cmd_name));
            }
        }
        candidates.push(app_data.join("npm").join(format!("{}.cmd", name)));
    }

    #[cfg(not(windows))]
    {
        candidates.push(home.join(".local").join("bin").join(name));
        candidates.push(PathBuf::from("/opt/homebrew/bin").join(name));
        candidates.push(PathBuf::from("/usr/local/bin").join(name));
        candidates.push(home.join(".npm-global").join("bin").join(name));
        if let Some(path_os) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path_os) {
                candidates.push(dir.join(name));
            }
        }
    }

    candidates.into_iter().find(|p| p.is_file())
}

fn build_hidden_cli_command(bin: &Path, args: &[&str], env_pair: (&str, &Path)) -> Command {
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

fn wait_for_hidden_cli_login(
    bin: &Path,
    args: &[&str],
    env_pair: (&str, &Path),
    cancel: &AtomicBool,
    timeout_ms: u64,
) -> Result<(), String> {
    let mut cmd = build_hidden_cli_command(bin, args, env_pair);
    let (mut child, mut job) = spawn_in_job(&mut cmd)
        .map_err(|e| format!("Failed to start CLI sign-in process: {}", e))?;

    // Drain stdout/stderr on background threads so pipes never fill and block the child.
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    if let Some(mut out) = stdout {
        thread::spawn(move || {
            let mut sink = Vec::new();
            let _ = out.read_to_end(&mut sink);
        });
    }
    let err_handle = stderr.map(|mut err| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = err.read_to_end(&mut buf);
            String::from_utf8_lossy(&buf).into_owned()
        })
    });

    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let outcome = loop {
        if cancel.load(Ordering::Relaxed) {
            job.terminate();
            let _ = child.kill();
            let _ = child.wait();
            break Err("Sign-in cancelled".to_string());
        }
        if Instant::now() >= deadline {
            job.terminate();
            let _ = child.kill();
            let _ = child.wait();
            break Err("Sign-in timed out".to_string());
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                job.terminate();
                if status.success() {
                    break Ok(());
                } else {
                    let stderr_text = err_handle
                        .and_then(|h| h.join().ok())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty());
                    let detail = stderr_text
                        .map(|s| format!("CLI sign-in failed: {}", s.lines().next().unwrap_or(&s)))
                        .unwrap_or_else(|| {
                            format!(
                                "CLI sign-in exited with code {}",
                                status.code().unwrap_or(-1)
                            )
                        });
                    break Err(detail);
                }
            }
            Ok(None) => thread::sleep(Duration::from_millis(150)),
            Err(e) => {
                job.terminate();
                let _ = child.kill();
                break Err(format!("Failed waiting for CLI sign-in: {}", e));
            }
        }
    };

    outcome
}

fn fetch_codex_account_fallback(access_token: &str) -> (Option<String>, Option<String>) {
    let auth_hdr = format!("Bearer {}", access_token);
    let res = json_request(
        "GET",
        "https://chatgpt.com/backend-api/accounts/check/v4-2023-04-27",
        &[
            ("Authorization", auth_hdr.as_str()),
            ("User-Agent", "codex-cli/0.1"),
        ],
        None,
        8_000,
        true,
    );
    if !res.ok {
        return (None, None);
    }
    let Some(json) = res.json() else {
        return (None, None);
    };
    let Some(accts) = json.get("accounts").and_then(Json::as_object) else {
        return (None, None);
    };
    for (aid, entry) in accts {
        if aid == "default" {
            continue;
        }
        let email = entry
            .get("account")
            .and_then(|a| non_empty_str(a.get_str("email")));
        return (Some(aid.clone()), email);
    }
    (None, None)
}

fn fetch_claude_profile(access_token: &str) -> (Option<String>, Option<String>, Option<String>) {
    let auth_hdr = format!("Bearer {}", access_token);
    let res = json_request(
        "GET",
        "https://api.anthropic.com/api/oauth/profile",
        &[
            ("Authorization", auth_hdr.as_str()),
            ("anthropic-beta", "oauth-2025-04-20"),
            ("User-Agent", "claude-cli/2.1.114 (external, cli)"),
        ],
        None,
        8_000,
        true,
    );
    if !res.ok {
        return (None, None, None);
    }
    let Some(json) = res.json() else {
        return (None, None, None);
    };
    let acct = json.get("account");
    let email = acct.and_then(|a| non_empty_str(a.get_str("email")));
    let name = acct.and_then(|a| {
        non_empty_str(a.get_str("display_name")).or_else(|| non_empty_str(a.get_str("full_name")))
    });
    let uuid = acct.and_then(|a| non_empty_str(a.get_str("uuid")));
    (email, name, uuid)
}

fn fetch_google_userinfo(access_token: &str) -> (Option<String>, Option<String>) {
    let auth_hdr = format!("Bearer {}", access_token);
    let res = json_request(
        "GET",
        "https://www.googleapis.com/oauth2/v2/userinfo",
        &[("Authorization", auth_hdr.as_str())],
        None,
        8_000,
        true,
    );
    if !res.ok {
        return (None, None);
    }
    let Some(json) = res.json() else {
        return (None, None);
    };
    let email = non_empty_str(json.get_str("email"));
    let name = non_empty_str(json.get_str("name"));
    (email, name)
}

fn fetch_antigravity_project_id(access_token: &str) -> Option<String> {
    let auth_hdr = format!("Bearer {}", access_token);
    let body = json_obj! {
        "metadata" => json_obj! {
            "ideType" => "ANTIGRAVITY",
        }
    };
    let res = json_request(
        "POST",
        "https://daily-cloudcode-pa.googleapis.com/v1internal:loadCodeAssist",
        &[
            ("Authorization", auth_hdr.as_str()),
            ("User-Agent", "antigravity/1.5.30"),
        ],
        Some(&body),
        8_000,
        true,
    );
    if !res.ok {
        return None;
    }
    res.json()
        .and_then(|j| non_empty_str(j.get_str("cloudaicompanionProject")))
}

fn sign_in_codex_pkce(
    vault: &SessionVault,
    cancel: &AtomicBool,
    on_status: &impl Fn(&str, &str),
) -> Result<SessionRecord, String> {
    let server = LoopbackServer::bind("127.0.0.1:1455")?;
    let redirect_uri = format!("http://localhost:{}/auth/callback", server.port());
    let (verifier, challenge, state) = generate_pkce();

    let auth_url = format!(
        "{}?response_type=code&client_id={}&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}&id_token_add_organizations=true&codex_cli_simplified_flow=true",
        CODEX_AUTHORIZE_URI,
        percent_encode_component(CODEX_OAUTH_CLIENT_ID),
        percent_encode_component(&redirect_uri),
        percent_encode_component("openid profile email offline_access"),
        percent_encode_component(&challenge),
        percent_encode_component(&state),
    );

    on_status("waiting", "Opening browser for Codex sign-in…");
    if !open_external_url(&auth_url) {
        return Err("Failed to open default browser for Codex sign-in".to_string());
    }

    let code = server.wait_for_code("/auth/callback", &state, cancel, SIGN_IN_TIMEOUT_MS)?;
    on_status("exchanging", "Completing Codex sign-in…");

    let token_res = post_form(
        CODEX_TOKEN_URI,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", CODEX_OAUTH_CLIENT_ID),
            ("code", code.as_str()),
            ("code_verifier", verifier.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
        ],
        15_000,
    );
    if !token_res.ok {
        return Err(format!(
            "Codex token exchange failed (HTTP {})",
            token_res.status
        ));
    }
    let token_json = token_res
        .json()
        .ok_or_else(|| "Invalid JSON from Codex token endpoint".to_string())?;
    let access_token = non_empty_str(token_json.get_str("access_token"))
        .ok_or_else(|| "Codex token response missing access_token".to_string())?;
    let refresh_token = non_empty_str(token_json.get_str("refresh_token"));
    let id_token = non_empty_str(token_json.get_str("id_token"));
    let now = now_ms();
    let expires_at = token_json
        .get_i64("expires_in")
        .filter(|&s| s > 0)
        .map(|s| now + s * 1000)
        .or_else(|| jwt_exp_ms(&access_token));

    let (mut email, name, mut account_id) =
        extract_openai_jwt_claims(id_token.as_deref(), &access_token);
    if account_id.is_none() || email.is_none() {
        let (fb_aid, fb_email) = fetch_codex_account_fallback(&access_token);
        if account_id.is_none() {
            account_id = fb_aid;
        }
        if email.is_none() {
            email = fb_email;
        }
    }

    let account_key = account_id
        .clone()
        .unwrap_or_else(|| format!("tok-{}", short_hash(&access_token, 12)));
    let has_refresh_token = refresh_token.is_some();
    let record = SessionRecord {
        meta: SessionMeta {
            provider_type: "codex".to_string(),
            account_key,
            email,
            name,
            source_kind: CredentialSourceKind::VaultOAuth,
            source_path: None,
            source_label: "Usage Watch".to_string(),
            has_refresh_token,
            expires_at,
            updated_at: now,
            last_refresh_at: Some(now),
            auth_error: None,
            last_ping: None,
        },
        secret: SessionSecret {
            access_token,
            refresh_token,
            id_token,
            expires_at,
            refresh_expires_at: None,
            client_id: Some(CODEX_OAUTH_CLIENT_ID.to_string()),
            client_secret: None,
            token_uri: Some(CODEX_TOKEN_URI.to_string()),
            account_id,
            organization_id: None,
            project_id: None,
            scopes: vec![
                "openid".to_string(),
                "profile".to_string(),
                "email".to_string(),
                "offline_access".to_string(),
            ],
            subscription_type: None,
            raw_extra: None,
        },
    };

    if !vault.upsert(record.clone()) {
        return Err("Failed to save encrypted Codex session to vault".to_string());
    }
    on_status("done", "Signed in to Codex");
    Ok(record)
}

fn sign_in_codex_cli_fallback(
    vault: &SessionVault,
    codex_bin: &Path,
    cancel: &AtomicBool,
    on_status: &impl Fn(&str, &str),
) -> Result<SessionRecord, String> {
    let tmp = TempDirGuard::create("codex_login")?;
    on_status("waiting", "Opening browser via Codex CLI…");
    wait_for_hidden_cli_login(
        codex_bin,
        &["login"],
        ("CODEX_HOME", tmp.path()),
        cancel,
        SIGN_IN_TIMEOUT_MS,
    )?;

    on_status("exchanging", "Importing Codex session…");
    let auth_path = tmp.path().join("auth.json");
    let parsed = read_json_safe(&auth_path)
        .ok_or_else(|| "Codex login finished without creating auth.json".to_string())?;
    let now = now_ms();
    let mut record = parse_codex_auth_json(
        &parsed,
        None,
        CredentialSourceKind::VaultOAuth,
        "Usage Watch",
        now,
    )
    .ok_or_else(|| "Failed to parse Codex auth.json after login".to_string())?;
    record.meta.source_path = None;
    record.meta.source_kind = CredentialSourceKind::VaultOAuth;
    record.meta.source_label = "Usage Watch".to_string();
    record.meta.last_refresh_at = Some(now);

    if !vault.upsert(record.clone()) {
        return Err("Failed to save encrypted Codex session to vault".to_string());
    }
    on_status("done", "Signed in to Codex");
    Ok(record)
}

fn sign_in_claude_cli(
    vault: &SessionVault,
    claude_bin: &Path,
    cancel: &AtomicBool,
    on_status: &impl Fn(&str, &str),
) -> Result<SessionRecord, String> {
    let tmp = TempDirGuard::create("claude_login")?;
    on_status("waiting", "Opening browser for Claude sign-in…");
    wait_for_hidden_cli_login(
        claude_bin,
        &["auth", "login"],
        ("CLAUDE_CONFIG_DIR", tmp.path()),
        cancel,
        SIGN_IN_TIMEOUT_MS,
    )?;

    on_status("exchanging", "Importing Claude session…");
    let creds_path = tmp.path().join(".credentials.json");
    let claude_json_path = tmp.path().join(".claude.json");
    let parsed = read_json_safe(&creds_path)
        .ok_or_else(|| "Claude login finished without creating .credentials.json".to_string())?;
    let claude_json = read_json_safe(&claude_json_path);
    let now = now_ms();
    let mut record = parse_claude_credentials_json(
        &parsed,
        claude_json.as_ref(),
        None,
        CredentialSourceKind::VaultOAuth,
        "Usage Watch",
        now,
    )
    .ok_or_else(|| "Failed to parse Claude credentials after login".to_string())?;

    if record.meta.email.is_none() {
        let (email, name, uuid) = fetch_claude_profile(&record.secret.access_token);
        if let Some(e) = email {
            record.meta.account_key = e.to_ascii_lowercase();
            record.meta.email = Some(e);
        } else if let Some(ref u) = uuid {
            if record.meta.account_key.starts_with("tok-") {
                record.meta.account_key = u.clone();
            }
        }
        if record.meta.name.is_none() {
            record.meta.name = name;
        }
        if record.secret.account_id.is_none() {
            record.secret.account_id = uuid;
        }
    }

    record.meta.source_path = None;
    record.meta.source_kind = CredentialSourceKind::VaultOAuth;
    record.meta.source_label = "Usage Watch".to_string();
    record.meta.last_refresh_at = Some(now);

    if !vault.upsert(record.clone()) {
        return Err("Failed to save encrypted Claude session to vault".to_string());
    }
    on_status("done", "Signed in to Claude");
    Ok(record)
}

fn sign_in_claude_pkce(
    vault: &SessionVault,
    cancel: &AtomicBool,
    on_status: &impl Fn(&str, &str),
) -> Result<SessionRecord, String> {
    let server = LoopbackServer::bind("127.0.0.1:0")?;
    let redirect_uri = format!("http://localhost:{}/callback", server.port());
    let (verifier, challenge, state) = generate_pkce();

    let auth_url = format!(
        "{}?code=true&client_id={}&response_type=code&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}",
        CLAUDE_AUTHORIZE_URI,
        percent_encode_component(CLAUDE_OAUTH_CLIENT_ID),
        percent_encode_component(&redirect_uri),
        percent_encode_component("org:create_api_key user:profile user:inference"),
        percent_encode_component(&challenge),
        percent_encode_component(&state),
    );

    on_status("waiting", "Opening browser for Claude sign-in…");
    if !open_external_url(&auth_url) {
        return Err("Failed to open default browser for Claude sign-in".to_string());
    }

    let code = server.wait_for_code("/callback", &state, cancel, SIGN_IN_TIMEOUT_MS)?;
    on_status("exchanging", "Completing Claude sign-in…");

    let body = json_obj! {
        "grant_type" => "authorization_code",
        "code" => code,
        "state" => state,
        "client_id" => CLAUDE_OAUTH_CLIENT_ID,
        "redirect_uri" => redirect_uri,
        "code_verifier" => verifier,
    };
    let token_res = json_request("POST", CLAUDE_TOKEN_URI, &[], Some(&body), 15_000, true);
    if !token_res.ok {
        return Err(format!(
            "Claude token exchange failed (HTTP {})",
            token_res.status
        ));
    }
    let token_json = token_res
        .json()
        .ok_or_else(|| "Invalid JSON from Claude token endpoint".to_string())?;
    let access_token = non_empty_str(token_json.get_str("access_token"))
        .ok_or_else(|| "Claude token response missing access_token".to_string())?;
    let refresh_token = non_empty_str(token_json.get_str("refresh_token"));
    let now = now_ms();
    let expires_at = token_json
        .get_i64("expires_in")
        .filter(|&s| s > 0)
        .map(|s| now + s * 1000)
        .or_else(|| jwt_exp_ms(&access_token));
    let refresh_expires_at = token_json
        .get_i64("refresh_token_expires_in")
        .filter(|&s| s > 0)
        .map(|s| now + s * 1000);

    let (email, name, uuid) = fetch_claude_profile(&access_token);
    let account_key = email
        .as_deref()
        .map(|e| e.to_ascii_lowercase())
        .or_else(|| uuid.clone())
        .unwrap_or_else(|| format!("tok-{}", short_hash(&access_token, 12)));
    let has_refresh_token = refresh_token.is_some();

    let record = SessionRecord {
        meta: SessionMeta {
            provider_type: "claude".to_string(),
            account_key,
            email,
            name,
            source_kind: CredentialSourceKind::VaultOAuth,
            source_path: None,
            source_label: "Usage Watch".to_string(),
            has_refresh_token,
            expires_at,
            updated_at: now,
            last_refresh_at: Some(now),
            auth_error: None,
            last_ping: None,
        },
        secret: SessionSecret {
            access_token,
            refresh_token,
            id_token: None,
            expires_at,
            refresh_expires_at,
            client_id: Some(CLAUDE_OAUTH_CLIENT_ID.to_string()),
            client_secret: None,
            token_uri: Some(CLAUDE_TOKEN_URI.to_string()),
            account_id: uuid,
            organization_id: None,
            project_id: None,
            scopes: vec![
                "org:create_api_key".to_string(),
                "user:profile".to_string(),
                "user:inference".to_string(),
            ],
            subscription_type: None,
            raw_extra: None,
        },
    };

    if !vault.upsert(record.clone()) {
        return Err("Failed to save encrypted Claude session to vault".to_string());
    }
    on_status("done", "Signed in to Claude");
    Ok(record)
}

fn sign_in_antigravity_pkce(
    vault: &SessionVault,
    cancel: &AtomicBool,
    on_status: &impl Fn(&str, &str),
) -> Result<SessionRecord, String> {
    let server = LoopbackServer::bind("127.0.0.1:0")?;
    let redirect_uri = format!("http://127.0.0.1:{}/oauth-callback", server.port());
    let (verifier, challenge, state) = generate_pkce();

    let (client_id, client_secret) = resolve_antigravity_client(&SessionSecret::default());
    let auth_url = format!(
        "{}?response_type=code&client_id={}&redirect_uri={}&scope={}&access_type=offline&prompt={}&code_challenge={}&code_challenge_method=S256&state={}",
        ANTIGRAVITY_AUTHORIZE_URI,
        percent_encode_component(&client_id),
        percent_encode_component(&redirect_uri),
        percent_encode_component(ANTIGRAVITY_OAUTH_SCOPES),
        percent_encode_component("consent select_account"),
        percent_encode_component(&challenge),
        percent_encode_component(&state),
    );

    on_status("waiting", "Opening browser for Antigravity sign-in…");
    if !open_external_url(&auth_url) {
        return Err("Failed to open default browser for Antigravity sign-in".to_string());
    }

    let code = server.wait_for_code("/oauth-callback", &state, cancel, SIGN_IN_TIMEOUT_MS)?;
    on_status("exchanging", "Completing Antigravity sign-in…");

    let mut pairs: Vec<(&str, &str)> = vec![
        ("grant_type", "authorization_code"),
        ("client_id", client_id.as_str()),
        ("code", code.as_str()),
        ("code_verifier", verifier.as_str()),
        ("redirect_uri", redirect_uri.as_str()),
    ];
    if let Some(ref csec) = client_secret {
        pairs.push(("client_secret", csec.as_str()));
    }

    let token_res = post_form(ANTIGRAVITY_TOKEN_URI, &pairs, 15_000);
    if !token_res.ok {
        let body_lower = token_res.text().to_ascii_lowercase();
        if body_lower.contains("client_secret") && client_secret.is_none() {
            return Err(
                "Google OAuth client requires client_secret (configure UW_ANTIGRAVITY_CLIENT_SECRET)"
                    .to_string(),
            );
        }
        return Err(format!(
            "Antigravity token exchange failed (HTTP {})",
            token_res.status
        ));
    }

    let token_json = token_res
        .json()
        .ok_or_else(|| "Invalid JSON from Google OAuth token endpoint".to_string())?;
    let access_token = non_empty_str(token_json.get_str("access_token"))
        .ok_or_else(|| "Google token response missing access_token".to_string())?;
    let refresh_token = non_empty_str(token_json.get_str("refresh_token"));
    let id_token = non_empty_str(token_json.get_str("id_token"));
    let now = now_ms();
    let expires_at = token_json
        .get_i64("expires_in")
        .filter(|&s| s > 0)
        .map(|s| now + s * 1000);

    let (mut email, mut name) = fetch_google_userinfo(&access_token);
    if email.is_none() || name.is_none() {
        if let Some(jwt) = id_token.as_deref().and_then(decode_jwt_payload) {
            if email.is_none() {
                email = non_empty_str(jwt.get_str("email"));
            }
            if name.is_none() {
                name = non_empty_str(jwt.get_str("name"));
            }
        }
    }
    let norm_email = email
        .map(|e| e.to_ascii_lowercase())
        .filter(|e| e.contains('@'))
        .ok_or_else(|| "Failed to determine Google account email after sign-in".to_string())?;

    let project_id = fetch_antigravity_project_id(&access_token);
    let has_refresh_token = refresh_token.is_some();
    let scopes = ANTIGRAVITY_OAUTH_SCOPES
        .split_whitespace()
        .map(String::from)
        .collect();

    let record = SessionRecord {
        meta: SessionMeta {
            provider_type: "antigravity".to_string(),
            account_key: norm_email.clone(),
            email: Some(norm_email),
            name,
            source_kind: CredentialSourceKind::VaultOAuth,
            source_path: None,
            source_label: "Usage Watch".to_string(),
            has_refresh_token,
            expires_at,
            updated_at: now,
            last_refresh_at: Some(now),
            auth_error: None,
            last_ping: None,
        },
        secret: SessionSecret {
            access_token,
            refresh_token,
            id_token,
            expires_at,
            refresh_expires_at: None,
            client_id: Some(client_id),
            client_secret,
            token_uri: Some(ANTIGRAVITY_TOKEN_URI.to_string()),
            account_id: None,
            organization_id: None,
            project_id,
            scopes,
            subscription_type: None,
            raw_extra: None,
        },
    };

    if !vault.upsert(record.clone()) {
        return Err("Failed to save encrypted Antigravity session to vault".to_string());
    }
    on_status("done", "Signed in to Antigravity");
    Ok(record)
}

/// Runs an isolated interactive sign-in flow for `provider` (`"codex" | "claude" | "antigravity"`)
/// and stores the encrypted `SessionRecord` in `vault` WITHOUT touching `~/.codex`, `~/.claude`,
/// or the OS Credential Manager (`gemini:antigravity-unified`).
pub fn sign_in_account(
    vault: &SessionVault,
    provider: &str,
    cancel: &AtomicBool,
    on_status: impl Fn(&str, &str),
) -> Result<SessionRecord, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("Sign-in cancelled".to_string());
    }
    match provider {
        "codex" => match sign_in_codex_pkce(vault, cancel, &on_status) {
            Ok(rec) => Ok(rec),
            Err(pkce_err) => {
                if cancel.load(Ordering::Relaxed) {
                    return Err("Sign-in cancelled".to_string());
                }
                if let Some(bin) = find_cli_binary("codex") {
                    sign_in_codex_cli_fallback(vault, &bin, cancel, &on_status)
                } else {
                    Err(pkce_err)
                }
            }
        },
        "claude" => {
            if cfg!(target_os = "macos") {
                // On macOS, `claude auth login` writes to Keychain instead of `<CLAUDE_CONFIG_DIR>/.credentials.json`,
                // so use isolated PKCE directly to avoid touching Keychain or missing the credentials file.
                sign_in_claude_pkce(vault, cancel, &on_status)
            } else if let Some(bin) = find_cli_binary("claude") {
                match sign_in_claude_cli(vault, &bin, cancel, &on_status) {
                    Ok(rec) => Ok(rec),
                    Err(cli_err) => {
                        if cancel.load(Ordering::Relaxed) {
                            return Err("Sign-in cancelled".to_string());
                        }
                        sign_in_claude_pkce(vault, cancel, &on_status).map_err(|pkce_err| {
                            format!("{} (PKCE fallback failed: {})", cli_err, pkce_err)
                        })
                    }
                }
            } else {
                sign_in_claude_pkce(vault, cancel, &on_status)
            }
        }
        "antigravity" => sign_in_antigravity_pkce(vault, cancel, &on_status),
        other => Err(format!("Sign-in is not supported for provider '{}'", other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::account_registry::TokenStorage;
    use std::net::TcpStream;
    use std::sync::atomic::{AtomicU64, AtomicUsize};
    use std::sync::Arc;

    static AUTH_TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(prefix: &str) -> PathBuf {
        let seq = AUTH_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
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
            Some(plaintext.bytes().map(|b| b ^ 0xA5).collect())
        }
        fn decrypt(&self, ciphertext: &[u8]) -> Option<String> {
            String::from_utf8(ciphertext.iter().map(|b| b ^ 0xA5).collect()).ok()
        }
    }

    fn make_jwt(payload: &Json) -> String {
        let hdr = base64url_encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let body = base64url_encode(payload.to_string_compact().as_bytes());
        format!("{}.{}.sig", hdr, body)
    }

    #[test]
    fn pkce_s256_generation_is_rfc7636_compliant() {
        let (verifier, challenge, state) = generate_pkce();
        assert_eq!(verifier.len(), 43);
        assert_eq!(challenge.len(), 43);
        assert_eq!(state.len(), 32);
        for s in [&verifier, &challenge, &state] {
            assert!(
                s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
                "non-base64url char in {}",
                s
            );
        }
        let expected_challenge = base64url_encode(&sha256_bytes(verifier.as_bytes()));
        assert_eq!(challenge, expected_challenge);

        let (v2, _, s2) = generate_pkce();
        assert_ne!(verifier, v2);
        assert_ne!(state, s2);
    }

    #[test]
    fn loopback_query_parsing_and_callback_roundtrip() {
        let (path, params) = parse_http_request_target(
            "GET /auth/callback?code=abc%2B123&state=xyz_9&extra=hello+world HTTP/1.1",
        )
        .unwrap();
        assert_eq!(path, "/auth/callback");
        assert_eq!(params.get("code").map(String::as_str), Some("abc+123"));
        assert_eq!(params.get("state").map(String::as_str), Some("xyz_9"));
        assert_eq!(
            params.get("extra").map(String::as_str),
            Some("hello world")
        );

        let server = LoopbackServer::bind("127.0.0.1:0").unwrap();
        let port = server.port();
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_clone = Arc::clone(&cancel);

        let handle = thread::spawn(move || {
            server.wait_for_code("/auth/callback", "st-42", &cancel_clone, 5_000)
        });

        // Send a stray favicon request first; server should reply 404 and keep waiting.
        {
            let mut s = TcpStream::connect(format!("127.0.0.1:{}", port)).unwrap();
            s.write_all(b"GET /favicon.ico HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .unwrap();
            let mut resp = String::new();
            let _ = s.read_to_string(&mut resp);
            assert!(resp.contains("404"));
        }

        // Now send the real OAuth callback.
        {
            let mut s = TcpStream::connect(format!("127.0.0.1:{}", port)).unwrap();
            s.write_all(
                b"GET /auth/callback?code=code%5F999&state=st-42 HTTP/1.1\r\nHost: localhost\r\n\r\n",
            )
            .unwrap();
            let mut resp = String::new();
            let _ = s.read_to_string(&mut resp);
            assert!(resp.contains("200 OK"));
            assert!(resp.contains("Signed in to Usage Watch"));
        }

        let code = handle.join().unwrap().unwrap();
        assert_eq!(code, "code_999");

        // Verify cancellation aborts cleanly.
        let server2 = LoopbackServer::bind("127.0.0.1:0").unwrap();
        let cancel2 = AtomicBool::new(true);
        let err = server2
            .wait_for_code("/cb", "s", &cancel2, 5_000)
            .unwrap_err();
        assert!(err.contains("cancelled"));
    }

    #[test]
    fn codex_auth_json_parse_and_surgical_patch_preserves_provenance() {
        let now = 1_800_000_000_000i64;
        let id_tok = make_jwt(&json_obj! {
            "email" => "alice@example.com",
            "name" => "Alice",
        });
        let acc_tok = make_jwt(&json_obj! {
            "exp" => (now / 1000) + 3600,
        });
        let doc = json_obj! {
            "auth_mode" => "chatgpt",
            "OPENAI_API_KEY" => Json::Null,
            "tokens" => json_obj! {
                "id_token" => id_tok.clone(),
                "access_token" => acc_tok.clone(),
                "refresh_token" => "rt-old",
                "oauth_provenance" => json_obj! {
                    "issuer" => "https://auth.openai.com",
                    "client_id" => "cid-custom",
                },
                "login_owner_id" => "owner-77",
                "account_id" => "acct-alice",
            },
            "last_refresh" => "2026-12-28T10:00:00.000Z",
        };

        let rec = parse_codex_auth_json(
            &doc,
            None,
            CredentialSourceKind::ActiveCliFile,
            "Codex CLI",
            now,
        )
        .unwrap();
        assert_eq!(rec.meta.account_key, "acct-alice");
        assert_eq!(rec.meta.email.as_deref(), Some("alice@example.com"));
        assert_eq!(rec.secret.refresh_token.as_deref(), Some("rt-old"));
        assert_eq!(rec.secret.client_id.as_deref(), Some("cid-custom"));
        assert_eq!(
            rec.secret.token_uri.as_deref(),
            Some("https://auth.openai.com/oauth/token")
        );

        let mut next_secret = rec.secret.clone();
        next_secret.access_token = "acc-new".to_string();
        next_secret.refresh_token = Some("rt-new".to_string());
        next_secret.id_token = Some("id-new".to_string());

        let patched = patch_codex_auth_json(&doc, &next_secret, now);
        assert_eq!(patched.get_str("auth_mode"), Some("chatgpt"));
        assert!(patched.has_key("OPENAI_API_KEY"));
        let tokens = patched.get("tokens").unwrap();
        assert_eq!(tokens.get_str("access_token"), Some("acc-new"));
        assert_eq!(tokens.get_str("refresh_token"), Some("rt-new"));
        assert_eq!(tokens.get_str("id_token"), Some("id-new"));
        assert_eq!(tokens.get_str("login_owner_id"), Some("owner-77"));
        assert_eq!(tokens.get_str("account_id"), Some("acct-alice"));
        assert_eq!(
            tokens
                .get("oauth_provenance")
                .and_then(|p| p.get_str("client_id")),
            Some("cid-custom")
        );
    }

    #[test]
    fn claude_credentials_json_parse_and_surgical_patch_preserves_mcp_oauth() {
        let now = 1_800_000_000_000i64;
        let creds = json_obj! {
            "mcpOAuth" => json_obj! {
                "linear" => json_obj! { "token" => "keep-me" }
            },
            "claudeAiOauth" => json_obj! {
                "accessToken" => "cl-acc-1",
                "refreshToken" => "cl-rt-1",
                "expiresAt" => now + 3_600_000,
                "refreshTokenExpiresAt" => now + 86_400_000,
                "scopes" => vec![Json::from("user:profile"), Json::from("user:inference")],
                "subscriptionType" => "max",
                "subscriptionTypeSource" => "server",
                "rateLimitTier" => "default_claude_max_20x",
                "accountUuid" => "uuid-123",
                "organizationUuid" => "org-456",
            }
        };
        let claude_json = json_obj! {
            "oauthAccount" => json_obj! {
                "emailAddress" => "Dev@Example.com",
                "displayName" => "Dev User",
                "accountUuid" => "uuid-123",
            }
        };

        let rec = parse_claude_credentials_json(
            &creds,
            Some(&claude_json),
            None,
            CredentialSourceKind::ActiveCliFile,
            "Claude CLI",
            now,
        )
        .unwrap();
        assert_eq!(rec.meta.account_key, "dev@example.com");
        assert_eq!(rec.secret.account_id.as_deref(), Some("uuid-123"));
        assert_eq!(rec.secret.organization_id.as_deref(), Some("org-456"));
        assert_eq!(rec.secret.scopes.len(), 2);

        let mut next_secret = rec.secret.clone();
        next_secret.access_token = "cl-acc-2".to_string();
        next_secret.refresh_token = Some("cl-rt-2".to_string());
        next_secret.expires_at = Some(now + 7_200_000);

        let patched = patch_claude_credentials_json(&creds, &next_secret);
        assert_eq!(
            patched
                .get("mcpOAuth")
                .and_then(|m| m.get("linear"))
                .and_then(|l| l.get_str("token")),
            Some("keep-me")
        );
        let oauth = patched.get("claudeAiOauth").unwrap();
        assert_eq!(oauth.get_str("accessToken"), Some("cl-acc-2"));
        assert_eq!(oauth.get_str("refreshToken"), Some("cl-rt-2"));
        assert_eq!(oauth.get_i64("expiresAt"), Some(now + 7_200_000));
        assert_eq!(oauth.get_str("rateLimitTier"), Some("default_claude_max_20x"));
        assert_eq!(oauth.get_str("organizationUuid"), Some("org-456"));
    }

    #[test]
    fn antigravity_oauth_json_parse_and_surgical_patch_preserves_fields() {
        let now = 1_800_000_000_000i64;
        let doc = json_obj! {
            "token" => json_obj! {
                "access_token" => "ag-acc-1",
                "token_type" => "Bearer",
                "refresh_token" => "ag-rt-1",
                "expiry" => "2027-01-01T00:00:00.000Z",
                "expires_in" => 3599i64,
            },
            "auth_method" => "oauth",
            "id_token_email" => "User@Gmail.com",
        };

        let rec = parse_antigravity_oauth_json(
            &doc,
            None,
            CredentialSourceKind::ExternalProfile,
            "T3 Code",
            now,
        )
        .unwrap();
        assert_eq!(rec.meta.account_key, "user@gmail.com");
        assert_eq!(rec.secret.refresh_token.as_deref(), Some("ag-rt-1"));

        let mut next_secret = rec.secret.clone();
        next_secret.access_token = "ag-acc-2".to_string();
        next_secret.expires_at = Some(now + 3_600_000);

        let patched = patch_antigravity_oauth_json(&doc, &next_secret, now);
        assert_eq!(patched.get_str("auth_method"), Some("oauth"));
        assert_eq!(patched.get_str("id_token_email"), Some("User@Gmail.com"));
        let tok = patched.get("token").unwrap();
        assert_eq!(tok.get_str("access_token"), Some("ag-acc-2"));
        assert_eq!(tok.get_str("refresh_token"), Some("ag-rt-1"));
        assert_eq!(tok.get_str("token_type"), Some("Bearer"));
    }

    #[test]
    fn ensure_fresh_token_read_through_detach_dual_writeback_and_toctou_recovery() {
        let dir = temp_dir("uw_auth_refresh");
        let vault = SessionVault::new(dir.clone(), Box::new(MockStorage));
        let now = 1_800_000_000_000i64;
        let auth_path = dir.join("auth.json");

        // 1. Seed expired vault record linked to `auth_path`, while `auth_path` already has a fresher token on disk.
        let fresh_disk_jwt = make_jwt(&json_obj! { "exp" => (now / 1000) + 7200 });
        let disk_doc = json_obj! {
            "auth_mode" => "chatgpt",
            "tokens" => json_obj! {
                "access_token" => fresh_disk_jwt.clone(),
                "refresh_token" => "rt-fresh-on-disk",
                "account_id" => "acct-1",
                "oauth_provenance" => json_obj! { "client_id" => "cid-keep" },
            },
            "last_refresh" => format_iso_utc(now),
        };
        assert!(write_json_safe(&auth_path, &disk_doc));

        let expired_rec = SessionRecord {
            meta: SessionMeta {
                provider_type: "codex".to_string(),
                account_key: "acct-1".to_string(),
                email: Some("a@example.com".to_string()),
                name: None,
                source_kind: CredentialSourceKind::ActiveCliFile,
                source_path: Some(auth_path.clone()),
                source_label: "Codex CLI".to_string(),
                has_refresh_token: true,
                expires_at: Some(now - 60_000),
                updated_at: now - 120_000,
                last_refresh_at: None,
                auth_error: None,
                last_ping: None,
            },
            secret: SessionSecret {
                access_token: "stale-tok".to_string(),
                refresh_token: Some("rt-stale".to_string()),
                expires_at: Some(now - 60_000),
                account_id: Some("acct-1".to_string()),
                ..SessionSecret::default()
            },
        };
        assert!(vault.upsert(expired_rec));

        let mut calls = 0usize;
        let res = ensure_fresh_token_with_refresher(&vault, "codex", "acct-1", false, now, |_, _, _| {
            calls += 1;
            unreachable!("active-file read-through should adopt fresh disk token without refreshing");
        })
        .unwrap();
        assert_eq!(calls, 0);
        assert_eq!(res.secret.access_token, fresh_disk_jwt);
        assert_eq!(res.secret.refresh_token.as_deref(), Some("rt-fresh-on-disk"));

        // 2. Force refresh rotates token and atomically updates BOTH vault AND auth_path preserving oauth_provenance!
        let rotated = ensure_fresh_token_with_refresher(
            &vault,
            "codex",
            "acct-1",
            true,
            now,
            |_, _, n| {
                calls += 1;
                Ok(RefreshTokenOutcome {
                    access_token: "acc-rotated-2".to_string(),
                    refresh_token: Some("rt-rotated-2".to_string()),
                    id_token: None,
                    expires_at: Some(n + 3_600_000),
                    refresh_expires_at: None,
                })
            },
        )
        .unwrap();
        assert_eq!(calls, 1);
        assert_eq!(rotated.secret.access_token, "acc-rotated-2");
        let disk_after = read_json_safe(&auth_path).unwrap();
        assert_eq!(
            disk_after
                .get("tokens")
                .and_then(|t| t.get_str("refresh_token")),
            Some("rt-rotated-2")
        );
        assert_eq!(
            disk_after
                .get("tokens")
                .and_then(|t| t.get("oauth_provenance"))
                .and_then(|p| p.get_str("client_id")),
            Some("cid-keep")
        );

        // 3. Simulate user switching CLI `auth_path` to `acct-2`: refresh MUST detach `source_path` and NOT clobber `acct-2`!
        let switched_doc = json_obj! {
            "auth_mode" => "chatgpt",
            "tokens" => json_obj! {
                "access_token" => "acct2-live-token",
                "refresh_token" => "acct2-live-rt",
                "account_id" => "acct-2",
            }
        };
        assert!(write_json_safe(&auth_path, &switched_doc));

        let detached = ensure_fresh_token_with_refresher(
            &vault,
            "codex",
            "acct-1",
            true,
            now + 10_000,
            |_, _, n| {
                Ok(RefreshTokenOutcome {
                    access_token: "acc-rotated-3".to_string(),
                    refresh_token: Some("rt-rotated-3".to_string()),
                    id_token: None,
                    expires_at: Some(n + 3_600_000),
                    refresh_expires_at: None,
                })
            },
        )
        .unwrap();
        assert!(detached.meta.source_path.is_none());
        assert_eq!(detached.meta.source_kind, CredentialSourceKind::VaultOAuth);
        // On-disk `acct-2` file must be 100% untouched!
        let disk_acct2 = read_json_safe(&auth_path).unwrap();
        assert_eq!(
            disk_acct2.get("tokens").and_then(|t| t.get_str("account_id")),
            Some("acct-2")
        );
        assert_eq!(
            disk_acct2
                .get("tokens")
                .and_then(|t| t.get_str("refresh_token")),
            Some("acct2-live-rt")
        );

        // 4. Invalid grant without newer disk token sets auth_error and returns ReauthRequired.
        let err = ensure_fresh_token_with_refresher(
            &vault,
            "codex",
            "acct-1",
            true,
            now + 20_000,
            |_, _, _| Err(RefreshFailure::InvalidGrant("invalid_grant".to_string())),
        )
        .unwrap_err();
        assert!(matches!(err, AuthError::ReauthRequired(_)));
        assert!(err.needs_reauth());
        assert!(vault.get_meta("codex", "acct-1").unwrap().auth_error.is_some());

        // 5. Invalid grant WITH a newer rotated token written on disk mid-flight recovers via TOCTOU re-read!
        let claude_creds = dir.join(".credentials.json");
        let claude_doc_1 = json_obj! {
            "mcpOAuth" => json_obj! { "kept" => true },
            "claudeAiOauth" => json_obj! {
                "accessToken" => "cl-old-acc",
                "refreshToken" => "cl-old-rt",
                "expiresAt" => now - 10_000,
                "accountUuid" => "uuid-c1",
            }
        };
        assert!(write_json_safe(&claude_creds, &claude_doc_1));
        let claude_rec = parse_claude_credentials_json(
            &claude_doc_1,
            None,
            Some(claude_creds.clone()),
            CredentialSourceKind::ActiveCliFile,
            "Claude CLI",
            now - 10_000,
        )
        .unwrap();
        assert!(vault.upsert(claude_rec));

        let claude_creds_for_closure = claude_creds.clone();
        let recovered = ensure_fresh_token_with_refresher(
            &vault,
            "claude",
            "uuid-c1",
            false,
            now,
            move |_, _, n| {
                // Simulate active Claude CLI rotating the file concurrently right before our request fails!
                let claude_doc_2 = json_obj! {
                    "mcpOAuth" => json_obj! { "kept" => true },
                    "claudeAiOauth" => json_obj! {
                        "accessToken" => "cl-cli-rotated-acc",
                        "refreshToken" => "cl-cli-rotated-rt",
                        "expiresAt" => n + 3_600_000,
                        "accountUuid" => "uuid-c1",
                    }
                };
                assert!(write_json_safe(&claude_creds_for_closure, &claude_doc_2));
                Err(RefreshFailure::InvalidGrant(
                    "refresh_token_reused".to_string(),
                ))
            },
        )
        .unwrap();
        assert_eq!(recovered.secret.access_token, "cl-cli-rotated-acc");
        assert_eq!(
            recovered.secret.refresh_token.as_deref(),
            Some("cl-cli-rotated-rt")
        );
        assert!(vault.get_meta("claude", "uuid-c1").unwrap().auth_error.is_none());

        // 6. Mid-refresh account switch aborts writeback and detaches source_path without touching new account's file!
        let claude_creds_switch = claude_creds.clone();
        let after_mid_switch = ensure_fresh_token_with_refresher(
            &vault,
            "claude",
            "uuid-c1",
            true,
            now + 5_000,
            move |_, _, n| {
                // Simulate user switching Claude CLI to uuid-c2 while refresh HTTP is in flight!
                let switched = json_obj! {
                    "mcpOAuth" => json_obj! { "kept" => true },
                    "claudeAiOauth" => json_obj! {
                        "accessToken" => "cl-c2-live",
                        "refreshToken" => "cl-c2-rt",
                        "expiresAt" => n + 3_600_000,
                        "accountUuid" => "uuid-c2",
                    }
                };
                assert!(write_json_safe(&claude_creds_switch, &switched));
                Ok(RefreshTokenOutcome {
                    access_token: "cl-c1-fresh".to_string(),
                    refresh_token: Some("cl-c1-rt-fresh".to_string()),
                    id_token: None,
                    expires_at: Some(n + 3_600_000),
                    refresh_expires_at: None,
                })
            },
        )
        .unwrap();
        assert!(after_mid_switch.meta.source_path.is_none());
        assert_eq!(
            after_mid_switch.meta.source_kind,
            CredentialSourceKind::VaultOAuth
        );
        let disk_still_c2 = read_json_safe(&claude_creds).unwrap();
        assert_eq!(
            disk_still_c2
                .get("claudeAiOauth")
                .and_then(|o| o.get_str("accountUuid")),
            Some("uuid-c2")
        );
        assert_eq!(
            disk_still_c2
                .get("claudeAiOauth")
                .and_then(|o| o.get_str("accessToken")),
            Some("cl-c2-live")
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn ensure_fresh_token_concurrent_lock_deduplicates_refresh_and_preserves_google_rt() {
        let dir = temp_dir("uw_auth_conc");
        let vault = Arc::new(SessionVault::new(dir.clone(), Box::new(MockStorage)));
        let now = 1_800_000_000_000i64;

        let rec = SessionRecord {
            meta: SessionMeta {
                provider_type: "antigravity".to_string(),
                account_key: "ag@example.com".to_string(),
                email: Some("ag@example.com".to_string()),
                name: None,
                source_kind: CredentialSourceKind::VaultOAuth,
                source_path: None,
                source_label: "Usage Watch".to_string(),
                has_refresh_token: true,
                expires_at: Some(now + 60_000), // within 3-minute Antigravity skew!
                updated_at: now - 10_000,
                last_refresh_at: None,
                auth_error: None,
                last_ping: None,
            },
            secret: SessionSecret {
                access_token: "ag-expiring".to_string(),
                refresh_token: Some("ag-persistent-rt".to_string()),
                expires_at: Some(now + 60_000),
                ..SessionSecret::default()
            },
        };
        assert!(vault.upsert(rec));

        let refresh_count = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let v = Arc::clone(&vault);
            let cnt = Arc::clone(&refresh_count);
            handles.push(thread::spawn(move || {
                ensure_fresh_token_with_refresher(&v, "antigravity", "ag@example.com", false, now, |_, _, n| {
                    cnt.fetch_add(1, Ordering::SeqCst);
                    thread::sleep(Duration::from_millis(40));
                    // Google omits refresh_token in refresh response -> must preserve existing!
                    Ok(RefreshTokenOutcome {
                        access_token: "ag-brand-new".to_string(),
                        refresh_token: None,
                        id_token: None,
                        expires_at: Some(n + 3_600_000),
                        refresh_expires_at: None,
                    })
                })
                .unwrap()
            }));
        }

        for h in handles {
            let out = h.join().unwrap();
            assert_eq!(out.secret.access_token, "ag-brand-new");
            assert_eq!(out.secret.refresh_token.as_deref(), Some("ag-persistent-rt"));
        }
        assert_eq!(
            refresh_count.load(Ordering::SeqCst),
            1,
            "per-account lock must deduplicate concurrent refreshes to a single network call"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn classify_refresh_http_error_does_not_revoke_on_client_config_errors() {
        let make_resp = |status: u16, body: &str| HttpResponse {
            ok: false,
            status,
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
            error: None,
        };

        // Non-revoking client configuration errors (MUST NOT return InvalidGrant!)
        for resp in [
            make_resp(
                400,
                r#"{"error":"invalid_request","error_description":"client_secret is missing."}"#,
            ),
            make_resp(
                401,
                r#"{"error":"invalid_client","error_description":"The OAuth client was not found."}"#,
            ),
            make_resp(400, r#"{"error":"invalid_request","error_description":"bad param"}"#),
            make_resp(500, r#"{"error":"server_error"}"#),
            make_resp(429, r#"{"error":"rate_limit_exceeded"}"#),
        ] {
            let failure = classify_refresh_http_error(&resp);
            assert!(
                matches!(failure, RefreshFailure::Network(_)),
                "expected non-revoking Network failure for status={} body={}, got {:?}",
                resp.status,
                resp.text(),
                failure
            );
        }

        // Genuine revoked / invalid grant responses (MUST return InvalidGrant)
        for resp in [
            make_resp(400, r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#),
            make_resp(400, r#"{"error":"invalid_refresh_token"}"#),
            make_resp(400, r#"{"error":"refresh_token_reused"}"#),
            make_resp(400, r#"{"error":"refresh_token_invalidated"}"#),
            make_resp(401, r#"{"error":"invalid_token"}"#),
            make_resp(401, r#"Unauthorized"#),
        ] {
            let failure = classify_refresh_http_error(&resp);
            assert!(
                matches!(failure, RefreshFailure::InvalidGrant(_)),
                "expected InvalidGrant for status={} body={}, got {:?}",
                resp.status,
                resp.text(),
                failure
            );
        }

        // Verify ensure_fresh_token does NOT stamp auth_error onto a healthy vault entry on invalid_request!
        let dir = temp_dir("uw_auth_no_revoke");
        let vault = SessionVault::new(dir.clone(), Box::new(MockStorage));
        let now = 1_800_000_000_000i64;
        let rec = SessionRecord {
            meta: SessionMeta {
                provider_type: "antigravity".to_string(),
                account_key: "ag-keep@example.com".to_string(),
                email: Some("ag-keep@example.com".to_string()),
                name: None,
                source_kind: CredentialSourceKind::ExternalProfile,
                source_path: None,
                source_label: "T3 Code".to_string(),
                has_refresh_token: true,
                expires_at: Some(now - 10_000),
                updated_at: now - 20_000,
                last_refresh_at: None,
                auth_error: None,
                last_ping: None,
            },
            secret: SessionSecret {
                access_token: "ag-old".to_string(),
                refresh_token: Some("ag-rt-healthy".to_string()),
                expires_at: Some(now - 10_000),
                ..SessionSecret::default()
            },
        };
        assert!(vault.upsert(rec));

        let err = ensure_fresh_token_with_refresher(
            &vault,
            "antigravity",
            "ag-keep@example.com",
            false,
            now,
            |_, _, _| {
                Err(classify_refresh_http_error(&make_resp(
                    400,
                    r#"{"error":"invalid_request","error_description":"client_secret is missing."}"#,
                )))
            },
        )
        .unwrap_err();
        assert!(matches!(err, AuthError::Network(_)));
        assert!(!err.needs_reauth());
        assert!(
            vault
                .get_meta("antigravity", "ag-keep@example.com")
                .unwrap()
                .auth_error
                .is_none(),
            "client_secret/invalid_request must NOT mark healthy token expired"
        );

        // Default client_id resolves to the built-in id; the secret only comes from the session or env.
        let (cid, _) = resolve_antigravity_client(&SessionSecret::default());
        assert_eq!(cid, ANTIGRAVITY_OAUTH_CLIENT_ID);
        let stored_sec = SessionSecret {
            client_secret: Some("stored-test-secret".to_string()),
            ..SessionSecret::default()
        };
        let (_, csec) = resolve_antigravity_client(&stored_sec);
        assert_eq!(csec.as_deref(), Some("stored-test-secret"));

        // Verify custom client_id without custom client_secret does NOT attach the default Antigravity secret.
        let custom_sec = SessionSecret {
            client_id: Some("custom-client-id.apps.googleusercontent.com".to_string()),
            ..SessionSecret::default()
        };
        let (cid2, csec2) = resolve_antigravity_client(&custom_sec);
        assert_eq!(cid2, "custom-client-id.apps.googleusercontent.com");
        assert!(csec2.is_none());

        // Verify paired client_id -> client_secret extraction from minified Antigravity IDE JS bundle.
        let sample_js = r#"oAe="111-first.apps.googleusercontent.com",lAe="GOCSPX-firstSecretValue1234567890",zQe="222-second.apps.googleusercontent.com",jQe='GOCSPX-secondSecretValue987654321'"#;
        assert_eq!(
            extract_oauth_secret_for_client_id(sample_js, "111-first.apps.googleusercontent.com")
                .as_deref(),
            Some("GOCSPX-firstSecretValue1234567890")
        );
        assert_eq!(
            extract_oauth_secret_for_client_id(sample_js, "222-second.apps.googleusercontent.com")
                .as_deref(),
            Some("GOCSPX-secondSecretValue987654321")
        );
        assert_eq!(
            extract_oauth_secret_for_client_id(sample_js, "999-unknown.apps.googleusercontent.com"),
            None
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
