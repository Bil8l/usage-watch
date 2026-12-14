//! Cross-platform Unix HTTP client backed by dynamically-loaded `libcurl`
//! (`libcurl.4.dylib` on macOS, `libcurl.so.4` on Linux).
//! Zero crate dependencies, full TLS/HTTP2/proxy support, streaming downloads with SHA-256 & cancellation.

use std::ffi::{c_char, c_int, c_long, c_void, CString};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use crate::json::Json;
use crate::platform::crypto::Sha256Hasher;

const DEFAULT_MAX_BYTES: usize = 16 * 1024 * 1024;
const DEFAULT_TIMEOUT_MS: u32 = 15_000;

// libcurl option constants (stable ABI across all libcurl 7.x / 8.x versions)
const CURL_GLOBAL_DEFAULT: c_long = 3;
const CURLE_OK: c_int = 0;

const CURLOPT_WRITEDATA: c_int = 10001;
const CURLOPT_URL: c_int = 10002;
const CURLOPT_POSTFIELDS: c_int = 10015;
const CURLOPT_HTTPHEADER: c_int = 10023;
const CURLOPT_HEADERDATA: c_int = 10029;
const CURLOPT_CUSTOMREQUEST: c_int = 10036;
const CURLOPT_ACCEPT_ENCODING: c_int = 10102;

const CURLOPT_WRITEFUNCTION: c_int = 20011;
const CURLOPT_HEADERFUNCTION: c_int = 20079;

const CURLOPT_FOLLOWLOCATION: c_int = 52;
const CURLOPT_SSL_VERIFYPEER: c_int = 64;
const CURLOPT_SSL_VERIFYHOST: c_int = 81;
const CURLOPT_NOSIGNAL: c_int = 99;
const CURLOPT_TIMEOUT_MS: c_int = 155;
const CURLOPT_CONNECTTIMEOUT_MS: c_int = 156;
const CURLOPT_POSTFIELDSIZE_LARGE: c_int = 30120;

const CURLINFO_RESPONSE_CODE: c_int = 0x200002;

const RTLD_NOW: c_int = 2;

extern "C" {
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

type FnGlobalInit = unsafe extern "C" fn(c_long) -> c_int;
type FnEasyInit = unsafe extern "C" fn() -> *mut c_void;
type FnEasyCleanup = unsafe extern "C" fn(*mut c_void);
type FnEasySetopt = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int;
type FnEasyPerform = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnEasyGetinfo = unsafe extern "C" fn(*mut c_void, c_int, ...) -> c_int;
type FnSlistAppend = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void;
type FnSlistFreeAll = unsafe extern "C" fn(*mut c_void);

#[derive(Copy, Clone)]
struct CurlApi {
    easy_init: FnEasyInit,
    easy_cleanup: FnEasyCleanup,
    easy_setopt: FnEasySetopt,
    easy_perform: FnEasyPerform,
    easy_getinfo: FnEasyGetinfo,
    slist_append: FnSlistAppend,
    slist_free_all: FnSlistFreeAll,
}

static CURL_API: OnceLock<Option<CurlApi>> = OnceLock::new();

unsafe fn load_sym<T>(handle: *mut c_void, name: &[u8]) -> Option<T> {
    let p = dlsym(handle, name.as_ptr() as *const c_char);
    if p.is_null() {
        return None;
    }
    Some(std::mem::transmute_copy(&p))
}

fn curl_api() -> Option<&'static CurlApi> {
    CURL_API
        .get_or_init(|| unsafe {
            let candidates: &[&[u8]] = if cfg!(target_os = "macos") {
                &[
                    b"/usr/lib/libcurl.4.dylib\0",
                    b"libcurl.4.dylib\0",
                    b"libcurl.dylib\0",
                ]
            } else {
                &[
                    b"libcurl.so.4\0",
                    b"libcurl-gnutls.so.4\0",
                    b"libcurl-nss.so.4\0",
                    b"libcurl.so\0",
                ]
            };
            let mut handle = null_mut();
            for lib in candidates {
                handle = dlopen(lib.as_ptr() as *const c_char, RTLD_NOW);
                if !handle.is_null() {
                    break;
                }
            }
            if handle.is_null() {
                return None;
            }
            let global_init: FnGlobalInit = load_sym(handle, b"curl_global_init\0")?;
            let _ = global_init(CURL_GLOBAL_DEFAULT);
            Some(CurlApi {
                easy_init: load_sym(handle, b"curl_easy_init\0")?,
                easy_cleanup: load_sym(handle, b"curl_easy_cleanup\0")?,
                easy_setopt: load_sym(handle, b"curl_easy_setopt\0")?,
                easy_perform: load_sym(handle, b"curl_easy_perform\0")?,
                easy_getinfo: load_sym(handle, b"curl_easy_getinfo\0")?,
                slist_append: load_sym(handle, b"curl_slist_append\0")?,
                slist_free_all: load_sym(handle, b"curl_slist_free_all\0")?,
            })
        })
        .as_ref()
}

struct EasyGuard {
    api: &'static CurlApi,
    handle: *mut c_void,
}

impl Drop for EasyGuard {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.easy_cleanup)(self.handle) };
        }
    }
}

struct SlistGuard {
    api: &'static CurlApi,
    list: *mut c_void,
}

impl Drop for SlistGuard {
    fn drop(&mut self) {
        if !self.list.is_null() {
            unsafe { (self.api.slist_free_all)(self.list) };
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
        let s = std::str::from_utf8(&self.body).ok()?;
        let trimmed = s.strip_prefix('\u{FEFF}').unwrap_or(s);
        Json::parse(trimmed).ok()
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
    host: String,
    port: u16,
    path_and_query: String,
}

impl ParsedUrl {
    fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
            ("https".to_string(), r)
        } else if let Some(r) = trimmed.strip_prefix("http://") {
            ("http".to_string(), r)
        } else {
            return Err("Unsupported URL scheme".to_string());
        };
        let default_port = if scheme == "https" { 443 } else { 80 };
        let (authority, path_and_query) = match rest.find(|c| c == '/' || c == '?' || c == '#') {
            Some(idx) => {
                let p = &rest[idx..];
                let pq = p.split('#').next().unwrap_or(p);
                let pq = if pq.starts_with('/') {
                    pq.to_string()
                } else {
                    format!("/{}", pq)
                };
                (&rest[..idx], pq)
            }
            None => (rest, "/".to_string()),
        };
        let (host, port) = if authority.starts_with('[') {
            if let Some(end) = authority.find(']') {
                let h = &authority[..=end];
                let p = authority[end + 1..]
                    .strip_prefix(':')
                    .and_then(|s| s.parse::<u16>().ok())
                    .unwrap_or(default_port);
                (h.to_string(), p)
            } else {
                return Err("Invalid IPv6 host".to_string());
            }
        } else if let Some((h, p_str)) = authority.rsplit_once(':') {
            let p = p_str
                .parse::<u16>()
                .map_err(|_| "Invalid port".to_string())?;
            (h.to_string(), p)
        } else {
            (authority.to_string(), default_port)
        };
        if host.is_empty() {
            return Err("Empty URL host".to_string());
        }
        Ok(Self {
            scheme,
            host,
            port,
            path_and_query,
        })
    }

    fn origin_key(&self) -> String {
        format!(
            "{}://{}:{}",
            self.scheme,
            self.host.to_ascii_lowercase(),
            self.port
        )
    }

    fn resolve_redirect(&self, location: &str) -> Result<String, String> {
        let loc = location.trim();
        if loc.starts_with("https://") || loc.starts_with("http://") {
            return Ok(loc.to_string());
        }
        if loc.starts_with("//") {
            return Ok(format!("{}:{}", self.scheme, loc));
        }
        let default_port = if self.scheme == "https" { 443 } else { 80 };
        let port_part = if self.port == default_port {
            String::new()
        } else {
            format!(":{}", self.port)
        };
        let origin = format!("{}://{}{}", self.scheme, self.host, port_part);
        if loc.starts_with('/') {
            Ok(format!("{}{}", origin, loc))
        } else {
            let base_path = self.path_and_query.split('?').next().unwrap_or("/");
            let dir = match base_path.rfind('/') {
                Some(idx) => &base_path[..=idx],
                None => "/",
            };
            Ok(format!("{}{}{}", origin, dir, loc))
        }
    }
}

struct MemWriteCtx {
    buf: Vec<u8>,
    max_bytes: usize,
    overflow: bool,
}

unsafe extern "C" fn mem_write_cb(
    ptr: *const u8,
    size: usize,
    nmemb: usize,
    userdata: *mut c_void,
) -> usize {
    let total = size.saturating_mul(nmemb);
    if total == 0 {
        return 0;
    }
    let ctx = &mut *(userdata as *mut MemWriteCtx);
    if ctx.buf.len().saturating_add(total) > ctx.max_bytes {
        ctx.overflow = true;
        return 0;
    }
    let slice = std::slice::from_raw_parts(ptr, total);
    ctx.buf.extend_from_slice(slice);
    total
}

unsafe extern "C" fn header_cb(
    ptr: *const u8,
    size: usize,
    nmemb: usize,
    userdata: *mut c_void,
) -> usize {
    let total = size.saturating_mul(nmemb);
    if total == 0 {
        return 0;
    }
    let headers = &mut *(userdata as *mut Vec<(String, String)>);
    let slice = std::slice::from_raw_parts(ptr, total);
    if let Ok(line) = std::str::from_utf8(slice) {
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    total
}

fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

fn build_slist(api: &'static CurlApi, headers: &[(String, String)]) -> SlistGuard {
    let mut list: *mut c_void = null_mut();
    for (k, v) in headers {
        let line = if v.is_empty() {
            format!("{};", k)
        } else {
            format!("{}: {}", k, v)
        };
        if let Ok(c_line) = CString::new(line) {
            list = unsafe { (api.slist_append)(list, c_line.as_ptr()) };
        }
    }
    SlistGuard { api, list }
}

pub fn request(req: &HttpRequest) -> HttpResponse {
    let Some(api) = curl_api() else {
        return HttpResponse::err("libcurl is not available on this system");
    };

    let mut current_url = req.url.clone();
    let mut current_method = req.method.to_ascii_uppercase();
    let mut current_body = req.body.clone();
    let mut current_headers = req.headers.clone();
    let initial_origin = ParsedUrl::parse(&current_url).ok().map(|u| u.origin_key());
    let timeout_ms = if req.timeout_ms == 0 {
        DEFAULT_TIMEOUT_MS
    } else {
        req.timeout_ms
    };
    let max_bytes = if req.max_bytes == 0 {
        DEFAULT_MAX_BYTES
    } else {
        req.max_bytes
    };

    for redirect_idx in 0..=req.max_redirects {
        let parsed = match ParsedUrl::parse(&current_url) {
            Ok(p) => p,
            Err(e) => return HttpResponse::err(e),
        };
        let Ok(c_url) = CString::new(current_url.as_str()) else {
            return HttpResponse::err("URL contains NUL byte");
        };
        let Ok(c_method) = CString::new(current_method.as_str()) else {
            return HttpResponse::err("Method contains NUL byte");
        };
        let Ok(c_empty) = CString::new("") else {
            return HttpResponse::err("Internal error");
        };

        let easy = unsafe { (api.easy_init)() };
        if easy.is_null() {
            return HttpResponse::err("curl_easy_init failed");
        }
        let _easy_guard = EasyGuard { api, handle: easy };

        let mut mem_ctx = MemWriteCtx {
            buf: Vec::new(),
            max_bytes,
            overflow: false,
        };
        let mut resp_headers: Vec<(String, String)> = Vec::new();
        let slist = build_slist(api, &current_headers);

        unsafe {
            (api.easy_setopt)(easy, CURLOPT_URL, c_url.as_ptr());
            (api.easy_setopt)(easy, CURLOPT_CUSTOMREQUEST, c_method.as_ptr());
            (api.easy_setopt)(easy, CURLOPT_FOLLOWLOCATION, 0 as c_long);
            (api.easy_setopt)(easy, CURLOPT_NOSIGNAL, 1 as c_long);
            (api.easy_setopt)(easy, CURLOPT_TIMEOUT_MS, timeout_ms as c_long);
            (api.easy_setopt)(
                easy,
                CURLOPT_CONNECTTIMEOUT_MS,
                timeout_ms.min(10_000) as c_long,
            );
            (api.easy_setopt)(easy, CURLOPT_ACCEPT_ENCODING, c_empty.as_ptr());

            let verify: c_long = if req.reject_unauthorized { 1 } else { 0 };
            (api.easy_setopt)(easy, CURLOPT_SSL_VERIFYPEER, verify);
            (api.easy_setopt)(
                easy,
                CURLOPT_SSL_VERIFYHOST,
                if req.reject_unauthorized { 2 } else { 0 } as c_long,
            );

            if !slist.list.is_null() {
                (api.easy_setopt)(easy, CURLOPT_HTTPHEADER, slist.list);
            }
            if let Some(ref body) = current_body {
                (api.easy_setopt)(easy, CURLOPT_POSTFIELDS, body.as_ptr() as *const c_void);
                (api.easy_setopt)(easy, CURLOPT_POSTFIELDSIZE_LARGE, body.len() as i64);
            }

            (api.easy_setopt)(
                easy,
                CURLOPT_WRITEFUNCTION,
                mem_write_cb as *const c_void,
            );
            (api.easy_setopt)(
                easy,
                CURLOPT_WRITEDATA,
                &mut mem_ctx as *mut MemWriteCtx as *mut c_void,
            );
            (api.easy_setopt)(
                easy,
                CURLOPT_HEADERFUNCTION,
                header_cb as *const c_void,
            );
            (api.easy_setopt)(
                easy,
                CURLOPT_HEADERDATA,
                &mut resp_headers as *mut Vec<(String, String)> as *mut c_void,
            );
        }

        let rc = unsafe { (api.easy_perform)(easy) };
        if mem_ctx.overflow {
            return HttpResponse::err("Response exceeded maximum allowed size");
        }
        if rc != CURLE_OK {
            return HttpResponse::err(format!("curl error {}", rc));
        }

        let mut code: c_long = 0;
        unsafe {
            (api.easy_getinfo)(easy, CURLINFO_RESPONSE_CODE, &mut code as *mut c_long);
        }
        let status = code.clamp(0, u16::MAX as c_long) as u16;

        if is_redirect_status(status) && redirect_idx < req.max_redirects {
            if let Some(loc) = resp_headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                .map(|(_, v)| v.as_str())
            {
                let next_url = match parsed.resolve_redirect(loc) {
                    Ok(u) => u,
                    Err(e) => return HttpResponse::err(e),
                };
                if let (Some(init_orig), Ok(next_parsed)) =
                    (&initial_origin, ParsedUrl::parse(&next_url))
                {
                    if next_parsed.origin_key() != *init_orig {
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
                }
                current_url = next_url;
                continue;
            }
        }

        return HttpResponse {
            ok: (200..300).contains(&status),
            status,
            headers: resp_headers,
            body: mem_ctx.buf,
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

struct FileWriteCtx<'a> {
    file: Option<File>,
    dest: &'a Path,
    hasher: Sha256Hasher,
    bytes: u64,
    content_length: u64,
    status: u16,
    cancel_flag: &'a AtomicBool,
    on_progress: &'a mut dyn FnMut(u64, u64),
    io_err: Option<String>,
    cancelled: bool,
    headers: Vec<(String, String)>,
}

unsafe extern "C" fn dl_header_cb(
    ptr: *const u8,
    size: usize,
    nmemb: usize,
    userdata: *mut c_void,
) -> usize {
    let total = size.saturating_mul(nmemb);
    if total == 0 {
        return 0;
    }
    let ctx = &mut *(userdata as *mut FileWriteCtx<'_>);
    let slice = std::slice::from_raw_parts(ptr, total);
    if let Ok(line) = std::str::from_utf8(slice) {
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if let Some(rest) = trimmed.strip_prefix("HTTP/") {
            if let Some(code_str) = rest.split_whitespace().nth(1) {
                if let Ok(c) = code_str.parse::<u16>() {
                    ctx.status = c;
                }
            }
        } else if let Some((k, v)) = trimmed.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let vt = v.trim().to_string();
            if kl == "content-length" {
                if let Ok(cl) = vt.parse::<u64>() {
                    ctx.content_length = cl;
                }
            }
            ctx.headers.push((kl, vt));
        }
    }
    total
}

unsafe extern "C" fn dl_write_cb(
    ptr: *const u8,
    size: usize,
    nmemb: usize,
    userdata: *mut c_void,
) -> usize {
    let total = size.saturating_mul(nmemb);
    let ctx = &mut *(userdata as *mut FileWriteCtx<'_>);
    if ctx.cancel_flag.load(Ordering::Acquire) {
        ctx.cancelled = true;
        return 0;
    }
    if is_redirect_status(ctx.status) {
        // Drain redirect body without creating file
        return total;
    }
    if !(200..300).contains(&ctx.status) {
        return total;
    }
    if ctx.file.is_none() {
        match File::create(ctx.dest) {
            Ok(f) => ctx.file = Some(f),
            Err(e) => {
                ctx.io_err = Some(format!("Failed to create download file: {}", e));
                return 0;
            }
        }
    }
    let slice = std::slice::from_raw_parts(ptr, total);
    if let Some(ref mut f) = ctx.file {
        if let Err(e) = f.write_all(slice) {
            ctx.io_err = Some(format!("Failed writing download: {}", e));
            return 0;
        }
    }
    ctx.hasher.update(slice);
    ctx.bytes += total as u64;
    (ctx.on_progress)(ctx.bytes, ctx.content_length);
    total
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
    let Some(api) = curl_api() else {
        return Err("libcurl is not available on this system".to_string());
    };
    if cancel_flag.load(Ordering::Acquire) {
        return Err("Download cancelled".to_string());
    }

    let mut current_url = url.to_string();
    let mut current_headers: Vec<(String, String)> = headers
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    let initial_origin = ParsedUrl::parse(&current_url).ok().map(|u| u.origin_key());

    for redirect_idx in 0..=max_redirects {
        if cancel_flag.load(Ordering::Acquire) {
            return Err("Download cancelled".to_string());
        }
        if !url_allowlist(&current_url) {
            return Err(format!("URL blocked by allowlist: {}", current_url));
        }

        let parsed = ParsedUrl::parse(&current_url)?;
        let c_url = CString::new(current_url.as_str()).map_err(|_| "URL contains NUL byte")?;
        let easy = unsafe { (api.easy_init)() };
        if easy.is_null() {
            return Err("curl_easy_init failed".to_string());
        }
        let _easy_guard = EasyGuard { api, handle: easy };
        let slist = build_slist(api, &current_headers);

        let hasher = Sha256Hasher::new().ok_or_else(|| "SHA-256 init failed".to_string())?;
        let mut ctx = FileWriteCtx {
            file: None,
            dest,
            hasher,
            bytes: 0,
            content_length: 0,
            status: 0,
            cancel_flag,
            on_progress: &mut on_progress,
            io_err: None,
            cancelled: false,
            headers: Vec::new(),
        };

        unsafe {
            (api.easy_setopt)(easy, CURLOPT_URL, c_url.as_ptr());
            (api.easy_setopt)(easy, CURLOPT_FOLLOWLOCATION, 0 as c_long);
            (api.easy_setopt)(easy, CURLOPT_NOSIGNAL, 1 as c_long);
            (api.easy_setopt)(
                easy,
                CURLOPT_CONNECTTIMEOUT_MS,
                timeout_ms.min(15_000) as c_long,
            );
            (api.easy_setopt)(easy, CURLOPT_SSL_VERIFYPEER, 1 as c_long);
            (api.easy_setopt)(easy, CURLOPT_SSL_VERIFYHOST, 2 as c_long);
            if !slist.list.is_null() {
                (api.easy_setopt)(easy, CURLOPT_HTTPHEADER, slist.list);
            }
            (api.easy_setopt)(
                easy,
                CURLOPT_HEADERFUNCTION,
                dl_header_cb as *const c_void,
            );
            (api.easy_setopt)(
                easy,
                CURLOPT_HEADERDATA,
                &mut ctx as *mut FileWriteCtx<'_> as *mut c_void,
            );
            (api.easy_setopt)(
                easy,
                CURLOPT_WRITEFUNCTION,
                dl_write_cb as *const c_void,
            );
            (api.easy_setopt)(
                easy,
                CURLOPT_WRITEDATA,
                &mut ctx as *mut FileWriteCtx<'_> as *mut c_void,
            );
        }

        let rc = unsafe { (api.easy_perform)(easy) };
        if let Some(mut f) = ctx.file.take() {
            let _ = f.flush();
        }
        if ctx.cancelled || cancel_flag.load(Ordering::Acquire) {
            let _ = std::fs::remove_file(dest);
            return Err("Download cancelled".to_string());
        }
        if let Some(err) = ctx.io_err {
            let _ = std::fs::remove_file(dest);
            return Err(err);
        }
        if rc != CURLE_OK {
            let _ = std::fs::remove_file(dest);
            return Err(format!("Download failed (curl error {})", rc));
        }

        let mut code: c_long = 0;
        unsafe {
            (api.easy_getinfo)(easy, CURLINFO_RESPONSE_CODE, &mut code as *mut c_long);
        }
        let status = code.clamp(0, u16::MAX as c_long) as u16;

        if is_redirect_status(status) && redirect_idx < max_redirects {
            if let Some(loc) = ctx
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                .map(|(_, v)| v.as_str())
            {
                let next_url = parsed.resolve_redirect(loc)?;
                if let (Some(init_orig), Ok(next_parsed)) =
                    (&initial_origin, ParsedUrl::parse(&next_url))
                {
                    if next_parsed.origin_key() != *init_orig {
                        current_headers.retain(|(k, _)| {
                            !k.eq_ignore_ascii_case("authorization")
                                && !k.eq_ignore_ascii_case("cookie")
                        });
                    }
                }
                current_url = next_url;
                continue;
            }
        }

        if !(200..300).contains(&status) {
            let _ = std::fs::remove_file(dest);
            return Err(format!("Download failed with HTTP {}", status));
        }

        let sha256 = ctx
            .hasher
            .finish_hex()
            .ok_or_else(|| "SHA-256 finalize failed".to_string())?;
        return Ok(DownloadResult {
            bytes: ctx.bytes,
            sha256,
        });
    }

    Err("Too many redirects".to_string())
}
