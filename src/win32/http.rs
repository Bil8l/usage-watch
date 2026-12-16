use std::ffi::c_void;
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use crate::json::Json;
use crate::win32::crypto::Sha256Hasher;
use crate::win32::process::to_wide;

const WINHTTP_ACCESS_TYPE_DEFAULT_PROXY: u32 = 0;
const WINHTTP_ACCESS_TYPE_NO_PROXY: u32 = 1;
const WINHTTP_FLAG_SECURE: u32 = 0x0080_0000;

const WINHTTP_OPTION_SECURITY_FLAGS: u32 = 31;
const WINHTTP_OPTION_REDIRECT_POLICY: u32 = 88;
const WINHTTP_OPTION_REDIRECT_POLICY_NEVER: u32 = 0;
const WINHTTP_OPTION_DECOMPRESSION: u32 = 118;
const WINHTTP_DECOMPRESSION_FLAG_ALL: u32 = 0x0000_0003;

const SECURITY_FLAG_IGNORE_ALL: u32 = 0x3300;

const WINHTTP_ADDREQ_FLAG_ADD: u32 = 0x2000_0000;
const WINHTTP_ADDREQ_FLAG_REPLACE: u32 = 0x8000_0000;

const WINHTTP_QUERY_STATUS_CODE: u32 = 19;
const WINHTTP_QUERY_RAW_HEADERS_CRLF: u32 = 22;
const WINHTTP_QUERY_FLAG_NUMBER: u32 = 0x2000_0000;

const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
const DEFAULT_MAX_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_TIMEOUT_MS: u32 = 15_000;

#[link(name = "winhttp")]
extern "system" {
    fn WinHttpOpen(
        psz_agent_w: *const u16,
        dw_access_type: u32,
        psz_proxy_w: *const u16,
        psz_proxy_bypass_w: *const u16,
        dw_flags: u32,
    ) -> *mut c_void;
    fn WinHttpCloseHandle(h_internet: *mut c_void) -> i32;
    fn WinHttpSetTimeouts(
        h_internet: *mut c_void,
        n_resolve_timeout: i32,
        n_connect_timeout: i32,
        n_send_timeout: i32,
        n_receive_timeout: i32,
    ) -> i32;
    fn WinHttpConnect(
        h_session: *mut c_void,
        pswz_server_name: *const u16,
        n_server_port: u16,
        dw_reserved: u32,
    ) -> *mut c_void;
    fn WinHttpOpenRequest(
        h_connect: *mut c_void,
        pwsz_verb: *const u16,
        pwsz_object_name: *const u16,
        pwsz_version: *const u16,
        pwsz_referrer: *const u16,
        ppwsz_accept_types: *const *const u16,
        dw_flags: u32,
    ) -> *mut c_void;
    fn WinHttpSetOption(
        h_internet: *mut c_void,
        dw_option: u32,
        lp_buffer: *const c_void,
        dw_buffer_length: u32,
    ) -> i32;
    fn WinHttpAddRequestHeaders(
        h_request: *mut c_void,
        lpsz_headers: *const u16,
        dw_headers_length: u32,
        dw_modifiers: u32,
    ) -> i32;
    fn WinHttpSendRequest(
        h_request: *mut c_void,
        lpsz_headers: *const u16,
        dw_headers_length: u32,
        lp_optional: *const c_void,
        dw_optional_length: u32,
        dw_total_length: u32,
        dw_context: usize,
    ) -> i32;
    fn WinHttpReceiveResponse(h_request: *mut c_void, lp_reserved: *mut c_void) -> i32;
    fn WinHttpQueryHeaders(
        h_request: *mut c_void,
        dw_info_level: u32,
        pwsz_name: *const u16,
        lp_buffer: *mut c_void,
        lpdw_buffer_length: *mut u32,
        lpdw_index: *mut u32,
    ) -> i32;
    fn WinHttpQueryDataAvailable(
        h_request: *mut c_void,
        lpdw_number_of_bytes_available: *mut u32,
    ) -> i32;
    fn WinHttpReadData(
        h_request: *mut c_void,
        lp_buffer: *mut c_void,
        dw_number_of_bytes_to_read: u32,
        lpdw_number_of_bytes_read: *mut u32,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn GetLastError() -> u32;
}

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                WinHttpCloseHandle(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

#[derive(Clone, Debug)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout_ms: u32,
    pub reject_unauthorized: bool,
    pub max_redirects: u32,
    pub max_bytes: usize,
}

#[derive(Clone, Debug)]
pub struct HttpResponse {
    pub ok: bool,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub error: Option<String>,
}

impl HttpResponse {
    fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            status: 0,
            headers: Vec::new(),
            body: Vec::new(),
            error: Some(msg.into()),
        }
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn json(&self) -> Option<Json> {
        let s = self.text();
        Json::parse(crate::utils::strip_bom(&s)).ok()
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

#[derive(Clone, Debug)]
struct ParsedUrl {
    scheme: String,
    is_https: bool,
    host: String,
    port: u16,
    path_and_query: String,
}

impl ParsedUrl {
    fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let (scheme, is_https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
            ("https".to_string(), true, r)
        } else if let Some(r) = trimmed.strip_prefix("http://") {
            ("http".to_string(), false, r)
        } else {
            let lower = trimmed.to_ascii_lowercase();
            if lower.starts_with("https://") {
                ("https".to_string(), true, &trimmed[8..])
            } else if lower.starts_with("http://") {
                ("http".to_string(), false, &trimmed[7..])
            } else {
                return Err(format!("Unsupported URL scheme: {}", trimmed));
            }
        };

        // Strip fragment (#...)
        let rest_no_frag = match rest.find('#') {
            Some(idx) => &rest[..idx],
            None => rest,
        };

        // Split authority vs path/query
        let auth_end = rest_no_frag
            .find(|c| c == '/' || c == '?')
            .unwrap_or(rest_no_frag.len());
        let authority = &rest_no_frag[..auth_end];
        let tail = &rest_no_frag[auth_end..];

        let path_and_query = if tail.is_empty() {
            "/".to_string()
        } else if tail.starts_with('?') {
            format!("/{}", tail)
        } else {
            tail.to_string()
        };

        // Strip optional userinfo if present
        let host_port = match authority.rfind('@') {
            Some(at) => &authority[at + 1..],
            None => authority,
        };

        let default_port = if is_https { 443 } else { 80 };
        let (host, port) = if host_port.starts_with('[') {
            let end_bracket = host_port
                .find(']')
                .ok_or_else(|| "Invalid IPv6 host in URL".to_string())?;
            let h = &host_port[1..end_bracket];
            let after = &host_port[end_bracket + 1..];
            let p = if let Some(p_str) = after.strip_prefix(':') {
                p_str
                    .parse::<u16>()
                    .map_err(|_| format!("Invalid port in URL: {}", p_str))?
            } else if after.is_empty() {
                default_port
            } else {
                return Err("Invalid authority in URL".to_string());
            };
            (h.to_string(), p)
        } else if let Some(colon) = host_port.rfind(':') {
            let h = &host_port[..colon];
            let p_str = &host_port[colon + 1..];
            let p = p_str
                .parse::<u16>()
                .map_err(|_| format!("Invalid port in URL: {}", p_str))?;
            (h.to_string(), p)
        } else {
            (host_port.to_string(), default_port)
        };

        if host.is_empty() {
            return Err("Empty host in URL".to_string());
        }

        Ok(Self {
            scheme,
            is_https,
            host,
            port,
            path_and_query,
        })
    }

    fn origin_key(&self) -> (String, String, u16) {
        (
            self.scheme.clone(),
            self.host.to_ascii_lowercase(),
            self.port,
        )
    }

    fn origin_prefix(&self) -> String {
        let host_fmt = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        let is_default = (self.is_https && self.port == 443) || (!self.is_https && self.port == 80);
        if is_default {
            format!("{}://{}", self.scheme, host_fmt)
        } else {
            format!("{}://{}:{}", self.scheme, host_fmt, self.port)
        }
    }

    fn resolve_location(&self, location: &str) -> Result<String, String> {
        let loc = location.trim();
        if loc.is_empty() {
            return Err("Empty redirect Location header".to_string());
        }
        let lower = loc.to_ascii_lowercase();
        if lower.starts_with("http://") || lower.starts_with("https://") {
            return Ok(loc.to_string());
        }
        if let Some(rest) = loc.strip_prefix("//") {
            return Ok(format!("{}://{}", self.scheme, rest));
        }
        if loc.starts_with('/') {
            return Ok(format!("{}{}", self.origin_prefix(), loc));
        }
        // Relative path against base path directory
        let base_path = self
            .path_and_query
            .split('?')
            .next()
            .unwrap_or("/");
        let dir = match base_path.rfind('/') {
            Some(idx) => &base_path[..=idx],
            None => "/",
        };
        Ok(format!("{}{}{}", self.origin_prefix(), dir, loc))
    }
}

struct SharedSession(*mut c_void);
unsafe impl Send for SharedSession {}
unsafe impl Sync for SharedSession {}

fn is_loopback_host(host: &str) -> bool {
    let h = host.trim();
    h == "127.0.0.1" || h == "::1" || h.eq_ignore_ascii_case("localhost")
}

fn create_persistent_session(no_proxy: bool, enable_decompression: bool) -> Result<SharedSession, String> {
    let agent = to_wide("UsageWatch/1.0");
    let access_type = if no_proxy {
        WINHTTP_ACCESS_TYPE_NO_PROXY
    } else {
        WINHTTP_ACCESS_TYPE_DEFAULT_PROXY
    };
    let mut h = unsafe {
        WinHttpOpen(
            agent.as_ptr(),
            access_type,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    };
    if h.is_null() && !no_proxy {
        h = unsafe {
            WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                std::ptr::null(),
                std::ptr::null(),
                0,
            )
        };
    }
    if h.is_null() {
        return Err(format!("WinHttpOpen failed (err={})", unsafe {
            GetLastError()
        }));
    }
    if enable_decompression {
        let flags = WINHTTP_DECOMPRESSION_FLAG_ALL;
        unsafe {
            WinHttpSetOption(
                h,
                WINHTTP_OPTION_DECOMPRESSION,
                &flags as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
    Ok(SharedSession(h))
}

fn shared_session(is_loopback: bool, enable_decompression: bool) -> Result<*mut c_void, String> {
    static LOOPBACK_DECOMP: OnceLock<Result<SharedSession, String>> = OnceLock::new();
    static EXTERNAL_DECOMP: OnceLock<Result<SharedSession, String>> = OnceLock::new();
    static LOOPBACK_RAW: OnceLock<Result<SharedSession, String>> = OnceLock::new();
    static EXTERNAL_RAW: OnceLock<Result<SharedSession, String>> = OnceLock::new();

    let cell = match (is_loopback, enable_decompression) {
        (true, true) => &LOOPBACK_DECOMP,
        (false, true) => &EXTERNAL_DECOMP,
        (true, false) => &LOOPBACK_RAW,
        (false, false) => &EXTERNAL_RAW,
    };
    match cell.get_or_init(|| create_persistent_session(is_loopback, enable_decompression)) {
        Ok(s) => Ok(s.0),
        Err(e) => Err(e.clone()),
    }
}

fn query_status_code(h_req: *mut c_void) -> Result<u16, String> {
    let mut status: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        WinHttpQueryHeaders(
            h_req,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            &mut status as *mut u32 as *mut c_void,
            &mut size,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(format!("WinHttpQueryHeaders(status) failed (err={})", unsafe {
            GetLastError()
        }));
    }
    Ok(status as u16)
}

fn query_headers(h_req: *mut c_void) -> Vec<(String, String)> {
    let mut byte_len: u32 = 0;
    unsafe {
        WinHttpQueryHeaders(
            h_req,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            std::ptr::null(),
            std::ptr::null_mut(),
            &mut byte_len,
            std::ptr::null_mut(),
        );
    }
    if byte_len == 0 || unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER {
        return Vec::new();
    }
    let u16_len = (byte_len as usize + 1) / 2;
    let mut buf = vec![0u16; u16_len];
    let mut out_len = (buf.len() * 2) as u32;
    let ok = unsafe {
        WinHttpQueryHeaders(
            h_req,
            WINHTTP_QUERY_RAW_HEADERS_CRLF,
            std::ptr::null(),
            buf.as_mut_ptr() as *mut c_void,
            &mut out_len,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Vec::new();
    }
    let actual_u16 = (out_len as usize / 2).min(buf.len());
    let raw = String::from_utf16_lossy(&buf[..actual_u16]);
    parse_raw_crlf_headers(&raw)
}

fn parse_raw_crlf_headers(raw: &str) -> Vec<(String, String)> {
    let mut headers = Vec::new();
    let mut lines = raw.split("\r\n");
    // First line is the HTTP status line (e.g. "HTTP/1.1 200 OK")
    let _ = lines.next();
    for line in lines {
        let trimmed = line.trim_end_matches('\0');
        if trimmed.is_empty() {
            continue;
        }
        if let Some(colon) = trimmed.find(':') {
            let name = trimmed[..colon].trim();
            let val = trimmed[colon + 1..].trim();
            if !name.is_empty() {
                headers.push((name.to_string(), val.to_string()));
            }
        }
    }
    headers
}

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn open_and_send_once(
    session: *mut c_void,
    parsed: &ParsedUrl,
    method: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
    timeout_ms: u32,
    reject_unauthorized: bool,
) -> Result<(WinHttpHandle, WinHttpHandle, u16, Vec<(String, String)>), String> {
    let host_w = to_wide(&parsed.host);
    let h_conn_raw = unsafe { WinHttpConnect(session, host_w.as_ptr(), parsed.port, 0) };
    if h_conn_raw.is_null() {
        return Err(format!("WinHttpConnect failed (err={})", unsafe {
            GetLastError()
        }));
    }
    let h_conn = WinHttpHandle(h_conn_raw);

    let verb = if method.trim().is_empty() {
        "GET"
    } else {
        method.trim()
    };
    let verb_w = to_wide(verb);
    let path_w = to_wide(&parsed.path_and_query);
    let flags = if parsed.is_https {
        WINHTTP_FLAG_SECURE
    } else {
        0
    };
    let h_req_raw = unsafe {
        WinHttpOpenRequest(
            h_conn.0,
            verb_w.as_ptr(),
            path_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            flags,
        )
    };
    if h_req_raw.is_null() {
        return Err(format!("WinHttpOpenRequest failed (err={})", unsafe {
            GetLastError()
        }));
    }
    let h_req = WinHttpHandle(h_req_raw);

    // Per-request timeouts on h_req so shared WinHTTP sessions stay thread-safe and pooled.
    let t = if timeout_ms == 0 {
        DEFAULT_TIMEOUT_MS
    } else {
        timeout_ms
    }
    .min(i32::MAX as u32) as i32;
    unsafe {
        WinHttpSetTimeouts(h_req.0, t, t, t, t);
    }

    // Disable automatic redirects so we handle them manually.
    let no_redirect: u32 = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
    unsafe {
        WinHttpSetOption(
            h_req.0,
            WINHTTP_OPTION_REDIRECT_POLICY,
            &no_redirect as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        );
    }

    if parsed.is_https && !reject_unauthorized {
        let sec_flags: u32 = SECURITY_FLAG_IGNORE_ALL;
        unsafe {
            WinHttpSetOption(
                h_req.0,
                WINHTTP_OPTION_SECURITY_FLAGS,
                &sec_flags as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }
    }

    for (k, v) in headers {
        if k.contains('\r') || k.contains('\n') || v.contains('\r') || v.contains('\n') {
            continue;
        }
        let line = format!("{}: {}\r\n", k.trim(), v.trim());
        let line_w = to_wide(&line);
        let len_no_nul = line_w.len().saturating_sub(1) as u32;
        unsafe {
            WinHttpAddRequestHeaders(
                h_req.0,
                line_w.as_ptr(),
                len_no_nul,
                WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
            );
        }
    }

    let (opt_ptr, opt_len) = match body {
        Some(b) if !b.is_empty() => {
            if b.len() > u32::MAX as usize {
                return Err("Request body exceeds 4 GiB".to_string());
            }
            (b.as_ptr() as *const c_void, b.len() as u32)
        }
        _ => (std::ptr::null(), 0u32),
    };

    let sent = unsafe {
        WinHttpSendRequest(
            h_req.0,
            std::ptr::null(),
            0,
            opt_ptr,
            opt_len,
            opt_len,
            0,
        )
    };
    if sent == 0 {
        return Err(format!("WinHttpSendRequest failed (err={})", unsafe {
            GetLastError()
        }));
    }

    let recvd = unsafe { WinHttpReceiveResponse(h_req.0, std::ptr::null_mut()) };
    if recvd == 0 {
        return Err(format!("WinHttpReceiveResponse failed (err={})", unsafe {
            GetLastError()
        }));
    }

    let status = query_status_code(h_req.0)?;
    let resp_headers = query_headers(h_req.0);
    Ok((h_conn, h_req, status, resp_headers))
}

pub fn request(req: &HttpRequest) -> HttpResponse {
    let max_bytes = if req.max_bytes == 0 {
        DEFAULT_MAX_BYTES
    } else {
        req.max_bytes
    };

    let mut current_url = req.url.clone();
    let mut current_method = if req.method.trim().is_empty() {
        "GET".to_string()
    } else {
        req.method.trim().to_ascii_uppercase()
    };
    let mut current_headers = req.headers.clone();
    let mut current_body = req.body.clone();
    let initial_origin = ParsedUrl::parse(&current_url).ok().map(|u| u.origin_key());

    for redirect_idx in 0..=req.max_redirects {
        let parsed = match ParsedUrl::parse(&current_url) {
            Ok(p) => p,
            Err(e) => return HttpResponse::err(e),
        };
        let session = match shared_session(is_loopback_host(&parsed.host), true) {
            Ok(s) => s,
            Err(e) => return HttpResponse::err(e),
        };

        let (_h_conn, h_req, status, resp_headers) = match open_and_send_once(
            session,
            &parsed,
            &current_method,
            &current_headers,
            current_body.as_deref(),
            req.timeout_ms,
            req.reject_unauthorized,
        ) {
            Ok(v) => v,
            Err(e) => return HttpResponse::err(e),
        };

        if is_redirect_status(status) {
            if let Some(loc) = find_header(&resp_headers, "location") {
                if redirect_idx < req.max_redirects {
                    let next_url = match parsed.resolve_location(loc) {
                        Ok(u) => u,
                        Err(e) => return HttpResponse::err(e),
                    };
                    if let Ok(next_parsed) = ParsedUrl::parse(&next_url) {
                        if initial_origin.as_ref() != Some(&next_parsed.origin_key()) {
                            current_headers.retain(|(k, _)| {
                                !k.eq_ignore_ascii_case("authorization")
                                    && !k.eq_ignore_ascii_case("cookie")
                            });
                        }
                    }
                    if status == 303
                        || ((status == 301 || status == 302) && current_method == "POST")
                    {
                        current_method = "GET".to_string();
                        current_body = None;
                        current_headers.retain(|(k, _)| {
                            !k.eq_ignore_ascii_case("content-type")
                                && !k.eq_ignore_ascii_case("content-length")
                        });
                    }
                    current_url = next_url;
                    continue;
                } else if req.max_redirects > 0 {
                    return HttpResponse {
                        ok: false,
                        status,
                        headers: resp_headers,
                        body: Vec::new(),
                        error: Some(format!("Too many redirects (max {})", req.max_redirects)),
                    };
                }
            }
        }

        // Read response body up to max_bytes (reuse one scratch buffer across chunks)
        let mut body: Vec<u8> = Vec::new();
        let mut chunk: Vec<u8> = Vec::new();
        loop {
            let mut avail: u32 = 0;
            let ok = unsafe { WinHttpQueryDataAvailable(h_req.0, &mut avail) };
            if ok == 0 {
                return HttpResponse {
                    ok: false,
                    status,
                    headers: resp_headers,
                    body,
                    error: Some(format!("WinHttpQueryDataAvailable failed (err={})", unsafe {
                        GetLastError()
                    })),
                };
            }
            if avail == 0 {
                break;
            }
            let remaining = max_bytes.saturating_sub(body.len());
            if remaining == 0 {
                return HttpResponse {
                    ok: false,
                    status,
                    headers: resp_headers,
                    body,
                    error: Some(format!("Response body exceeded max_bytes ({})", max_bytes)),
                };
            }
            let to_read = (avail as usize).min(65536).min(remaining + 1);
            if chunk.len() < to_read {
                chunk.resize(to_read, 0);
            }
            let mut read: u32 = 0;
            let rok = unsafe {
                WinHttpReadData(
                    h_req.0,
                    chunk.as_mut_ptr() as *mut c_void,
                    to_read as u32,
                    &mut read,
                )
            };
            if rok == 0 {
                return HttpResponse {
                    ok: false,
                    status,
                    headers: resp_headers,
                    body,
                    error: Some(format!("WinHttpReadData failed (err={})", unsafe {
                        GetLastError()
                    })),
                };
            }
            if read == 0 {
                break;
            }
            let read_usize = read as usize;
            if body.len() + read_usize > max_bytes {
                return HttpResponse {
                    ok: false,
                    status,
                    headers: resp_headers,
                    body,
                    error: Some(format!("Response body exceeded max_bytes ({})", max_bytes)),
                };
            }
            body.extend_from_slice(&chunk[..read_usize]);
        }

        return HttpResponse {
            ok: (200..300).contains(&status),
            status,
            headers: resp_headers,
            body,
            error: None,
        };
    }

    HttpResponse::err("Redirect loop terminated unexpectedly")
}

pub fn json_request(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&Json>,
    timeout_ms: u32,
    reject_unauthorized: bool,
) -> HttpResponse {
    let mut hdrs: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();

    if !hdrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("accept")) {
        hdrs.push(("Accept".to_string(), "application/json".to_string()));
    }

    let body_bytes = body.map(|j| {
        if !hdrs
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        {
            hdrs.push(("Content-Type".to_string(), "application/json".to_string()));
        }
        j.to_string_compact().into_bytes()
    });

    let req = HttpRequest {
        method: method.to_string(),
        url: url.to_string(),
        headers: hdrs,
        body: body_bytes,
        timeout_ms,
        reject_unauthorized,
        max_redirects: 5,
        max_bytes: DEFAULT_MAX_BYTES,
    };
    request(&req)
}

#[derive(Clone, Debug)]
pub struct DownloadResult {
    pub bytes: u64,
    pub sha256: String,
}

pub fn download_to_file<A, P>(
    url: &str,
    dest: &Path,
    headers: &[(&str, &str)],
    timeout_ms: u32,
    max_redirects: u32,
    url_allowlist: A,
    cancel_flag: &AtomicBool,
    mut on_progress: P,
) -> Result<DownloadResult, String>
where
    A: Fn(&str) -> bool,
    P: FnMut(u64, u64),
{
    if cancel_flag.load(Ordering::Relaxed) {
        return Err("Download cancelled".to_string());
    }

    let mut current_url = url.to_string();
    let mut current_headers: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    let initial_origin = ParsedUrl::parse(&current_url).ok().map(|u| u.origin_key());

    for redirect_idx in 0..=max_redirects {
        if cancel_flag.load(Ordering::Relaxed) {
            return Err("Download cancelled".to_string());
        }
        if !url_allowlist(&current_url) {
            return Err(format!("URL blocked by allowlist: {}", current_url));
        }

        let parsed = ParsedUrl::parse(&current_url)?;
        // Do not enable transparent decompression so byte count and SHA-256 match the server artifact.
        let session = shared_session(is_loopback_host(&parsed.host), false)?;
        let (_h_conn, h_req, status, resp_headers) = open_and_send_once(
            session,
            &parsed,
            "GET",
            &current_headers,
            None,
            timeout_ms,
            true,
        )?;

        if is_redirect_status(status) {
            if let Some(loc) = find_header(&resp_headers, "location") {
                if redirect_idx < max_redirects {
                    let next_url = parsed.resolve_location(loc)?;
                    if let Ok(next_parsed) = ParsedUrl::parse(&next_url) {
                        if initial_origin.as_ref() != Some(&next_parsed.origin_key()) {
                            current_headers.retain(|(k, _)| {
                                !k.eq_ignore_ascii_case("authorization")
                                    && !k.eq_ignore_ascii_case("cookie")
                            });
                        }
                    }
                    current_url = next_url;
                    continue;
                }
                return Err(format!("Too many redirects (max {})", max_redirects));
            }
        }

        if !(200..300).contains(&status) {
            return Err(format!("Download failed with HTTP {}", status));
        }

        let total_bytes: u64 = find_header(&resp_headers, "content-length")
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(0);

        if let Some(parent) = dest.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("Failed to create destination directory: {}", e))?;
            }
        }

        let mut file = File::create(dest)
            .map_err(|e| format!("Failed to create destination file: {}", e))?;
        let mut hasher =
            Sha256Hasher::new().ok_or_else(|| "Failed to initialize SHA-256 hasher".to_string())?;
        let mut downloaded: u64 = 0;
        let mut buf = vec![0u8; 65536];

        on_progress(0, total_bytes);

        let stream_res: Result<(), String> = (|| {
            loop {
                if cancel_flag.load(Ordering::Relaxed) {
                    return Err("Download cancelled".to_string());
                }
                let mut avail: u32 = 0;
                let ok = unsafe { WinHttpQueryDataAvailable(h_req.0, &mut avail) };
                if ok == 0 {
                    return Err(format!(
                        "WinHttpQueryDataAvailable failed (err={})",
                        unsafe { GetLastError() }
                    ));
                }
                if avail == 0 {
                    break;
                }
                let to_read = (avail as usize).min(buf.len());
                let mut read: u32 = 0;
                let rok = unsafe {
                    WinHttpReadData(
                        h_req.0,
                        buf.as_mut_ptr() as *mut c_void,
                        to_read as u32,
                        &mut read,
                    )
                };
                if rok == 0 {
                    return Err(format!("WinHttpReadData failed (err={})", unsafe {
                        GetLastError()
                    }));
                }
                if read == 0 {
                    break;
                }
                let chunk = &buf[..read as usize];
                file.write_all(chunk)
                    .map_err(|e| format!("Failed to write downloaded data: {}", e))?;
                hasher.update(chunk);
                downloaded += read as u64;
                on_progress(downloaded, total_bytes);
            }
            file.flush()
                .map_err(|e| format!("Failed to flush downloaded file: {}", e))?;
            Ok(())
        })();

        drop(file);
        if let Err(e) = stream_res {
            let _ = std::fs::remove_file(dest);
            return Err(e);
        }

        return Ok(DownloadResult {
            bytes: downloaded,
            sha256: hasher.finish(),
        });
    }

    Err(format!("Too many redirects (max {})", max_redirects))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn url_parsing_and_redirect_resolution() {
        let u = ParsedUrl::parse("https://api.example.com:8443/v1/usage?foo=1#frag").unwrap();
        assert!(u.is_https);
        assert_eq!(u.host, "api.example.com");
        assert_eq!(u.port, 8443);
        assert_eq!(u.path_and_query, "/v1/usage?foo=1");

        assert_eq!(
            u.resolve_location("/v2/data").unwrap(),
            "https://api.example.com:8443/v2/data"
        );
        assert_eq!(
            u.resolve_location("next").unwrap(),
            "https://api.example.com:8443/v1/next"
        );
        assert_eq!(
            u.resolve_location("//cdn.example.com/file.zip").unwrap(),
            "https://cdn.example.com/file.zip"
        );
    }

    #[test]
    fn parse_headers_and_local_http_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = thread::spawn(move || {
            // Serve 2 connections: redirect then 200 JSON
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req_buf = [0u8; 4096];
                let n = stream.read(&mut req_buf).unwrap();
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                if req_str.starts_with("GET /redirect ") {
                    let resp = "HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    stream.write_all(resp.as_bytes()).unwrap();
                } else {
                    let body = r#"{"ok":true,"count":42}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-Custom-Header: Hello\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                }
            }
        });

        let url = format!("http://127.0.0.1:{}/redirect", addr.port());
        let resp = json_request("GET", &url, &[("X-Test", "1")], None, 5000, true);
        server.join().unwrap();

        assert!(resp.ok, "expected ok, got err={:?}", resp.error);
        assert_eq!(resp.status, 200);
        assert_eq!(resp.header("x-custom-header"), Some("Hello"));
        let j = resp.json().expect("valid json");
        assert_eq!(j.get_bool("ok"), Some(true));
        assert_eq!(j.get_i64("count"), Some(42));
    }

    #[test]
    fn download_to_file_and_allowlist() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let payload = b"UsageWatch binary download payload 0123456789";

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            stream.write_all(resp.as_bytes()).unwrap();
            stream.write_all(payload).unwrap();
        });

        let dest = std::env::temp_dir().join(format!(
            "uw_dl_test_{}.bin",
            crate::win32::crypto::random_uuid_v4()
        ));
        let cancel = AtomicBool::new(false);

        // Allowlist rejection test
        let blocked = download_to_file(
            "https://blocked.invalid/file",
            &dest,
            &[],
            3000,
            2,
            |_| false,
            &cancel,
            |_, _| {},
        );
        assert!(blocked.is_err());

        // Real local download test
        let url = format!("http://127.0.0.1:{}/bin", addr.port());
        let mut last_progress = (0u64, 0u64);
        let res = download_to_file(
            &url,
            &dest,
            &[],
            5000,
            2,
            |u| u.starts_with("http://127.0.0.1:"),
            &cancel,
            |done, total| {
                last_progress = (done, total);
            },
        )
        .expect("download ok");
        server.join().unwrap();

        assert_eq!(res.bytes, payload.len() as u64);
        assert_eq!(res.sha256, crate::win32::crypto::sha256_hex(payload));
        assert_eq!(last_progress, (payload.len() as u64, payload.len() as u64));
        let on_disk = std::fs::read(&dest).unwrap();
        assert_eq!(on_disk, payload);
        let _ = std::fs::remove_file(&dest);
    }
}
