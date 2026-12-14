//! Safe SVG Icon Fetcher & Local Disk Cache
//!
//! Fetches official monochrome 16x16 SVG icons from the ACP Registry CDN
//! (or validated HTTPS icon URLs), strips any unsafe tags/attributes,
//! normalizes sizing/currentColor, and caches locally so newly discovered
//! CLIs and providers automatically get crisp minimal logos.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

const MAX_SVG_BYTES: usize = 64 * 1024;

const FALLBACK_ANTIGRAVITY: &str = r#"<svg viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg"><path d="M8 1.8L13.4 13.6L8 10.6L2.6 13.6L8 1.8Z" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/></svg>"#;
const FALLBACK_CLAUDE: &str = r#"<svg viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg"><path d="M8 1.6V14.4M1.6 8H14.4M3.5 3.5L12.5 12.5M12.5 3.5L3.5 12.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/></svg>"#;
const FALLBACK_CODEX: &str = r#"<svg viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg"><circle cx="8" cy="8" r="5.6" stroke="currentColor" stroke-width="1.35"/><path d="M6.2 5.6L4.2 8L6.2 10.4M9.8 5.6L11.8 8L9.8 10.4" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/></svg>"#;
const FALLBACK_COPILOT: &str = r#"<svg viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg"><rect x="2.2" y="4.2" width="11.6" height="7.6" rx="3" stroke="currentColor" stroke-width="1.35"/><circle cx="6" cy="8" r="1.1" fill="currentColor"/><circle cx="10" cy="8" r="1.1" fill="currentColor"/></svg>"#;
const FALLBACK_CURSOR: &str = r#"<svg viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg"><path d="M3 2.2L13.2 7.5L8.4 9L6.8 13.8L3 2.2Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round"/></svg>"#;
const FALLBACK_DEFAULT: &str = r#"<svg viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg"><rect x="2.2" y="2.8" width="11.6" height="10.4" rx="2" stroke="currentColor" stroke-width="1.35"/><path d="M5 6.4L7.2 8.2L5 10M8.5 10H11" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/></svg>"#;

pub fn fallback_icon(id: &str) -> &'static str {
    match id {
        "antigravity" => FALLBACK_ANTIGRAVITY,
        "claude" => FALLBACK_CLAUDE,
        "codex" => FALLBACK_CODEX,
        "copilot" => FALLBACK_COPILOT,
        "cursor" => FALLBACK_CURSOR,
        _ => FALLBACK_DEFAULT,
    }
}

pub fn builtin_to_acp_id(id: &str) -> Option<&'static str> {
    match id {
        "antigravity" => Some("antigravity-acp"),
        "claude" => Some("claude-acp"),
        "codex" => Some("codex-acp"),
        "copilot" => Some("github-copilot-cli"),
        "cursor" => Some("cursor"),
        _ => None,
    }
}

fn is_allowed_icon_id(icon_id: &str) -> bool {
    let bytes = icon_id.as_bytes();
    if bytes.is_empty() || bytes.len() > 81 {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

pub fn is_safe_https_url(raw: &str) -> bool {
    if raw.len() > 1024 {
        return false;
    }
    let trimmed = raw.trim();
    if trimmed.len() < 9 {
        return false;
    }
    if !trimmed[..8].eq_ignore_ascii_case("https://") {
        return false;
    }
    if trimmed.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return false;
    }
    let after = &trimmed[8..];
    let auth_end = after
        .find(|c| matches!(c, '/' | '?' | '#'))
        .unwrap_or(after.len());
    let authority = &after[..auth_end];
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    let host = if let Some((h, port_str)) = authority.rsplit_once(':') {
        if port_str.is_empty() || port_str.parse::<u16>().is_err() {
            return false;
        }
        h
    } else {
        authority
    };
    !host.is_empty()
}

fn find_ascii_ci(haystack: &str, needle_lower: &str, start: usize) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || start + n.len() > h.len() {
        return None;
    }
    'outer: for i in start..=(h.len() - n.len()) {
        for j in 0..n.len() {
            if h[i + j].to_ascii_lowercase() != n[j] {
                continue 'outer;
            }
        }
        return Some(i);
    }
    None
}

fn rfind_ascii_ci(haystack: &str, needle_lower: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    'outer: for i in (0..=(h.len() - n.len())).rev() {
        for j in 0..n.len() {
            if h[i + j].to_ascii_lowercase() != n[j] {
                continue 'outer;
            }
        }
        return Some(i);
    }
    None
}

fn strip_paired_tag_ci(input: &str, tag_lower: &str) -> String {
    let open_prefix = format!("<{}", tag_lower);
    let close_prefix = format!("</{}", tag_lower);
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut pos = 0usize;

    while pos < bytes.len() {
        let Some(found) = find_ascii_ci(input, &open_prefix, pos) else {
            out.push_str(&input[pos..]);
            break;
        };
        let after_name = found + open_prefix.len();
        let valid_boundary = bytes
            .get(after_name)
            .map(|&b| b.is_ascii_whitespace() || b == b'>' || b == b'/')
            .unwrap_or(false);
        if !valid_boundary {
            out.push_str(&input[pos..after_name]);
            pos = after_name;
            continue;
        }
        out.push_str(&input[pos..found]);

        // Find matching closing tag </tag...>
        let mut search = after_name;
        let mut closed_end = None;
        while let Some(c_idx) = find_ascii_ci(input, &close_prefix, search) {
            let mut k = c_idx + close_prefix.len();
            while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < bytes.len() && bytes[k] == b'>' {
                closed_end = Some(k + 1);
                break;
            }
            search = c_idx + close_prefix.len();
        }
        match closed_end {
            Some(end_idx) => pos = end_idx,
            None => break, // unclosed dangerous tag: drop remainder defensively
        }
    }
    out
}

fn strip_event_handlers(input: &str) -> String {
    let b = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < b.len() {
        if b[i].is_ascii_whitespace()
            && i + 3 < b.len()
            && b[i + 1].to_ascii_lowercase() == b'o'
            && b[i + 2].to_ascii_lowercase() == b'n'
            && b[i + 3].is_ascii_alphabetic()
        {
            let mut k = i + 3;
            while k < b.len() && b[k].is_ascii_alphabetic() {
                k += 1;
            }
            while k < b.len() && b[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < b.len() && b[k] == b'=' {
                k += 1;
                while k < b.len() && b[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k < b.len() && (b[k] == b'"' || b[k] == b'\'') {
                    let q = b[k];
                    k += 1;
                    while k < b.len() && b[k] != q {
                        k += 1;
                    }
                    if k < b.len() && b[k] == q {
                        k += 1;
                        i = k;
                        continue;
                    }
                } else {
                    let val_start = k;
                    while k < b.len() && !b[k].is_ascii_whitespace() && b[k] != b'>' {
                        k += 1;
                    }
                    if k > val_start {
                        i = k;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn strip_href_attrs(input: &str) -> String {
    let b = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;

    while i < b.len() {
        let matched_len = if i + 10 <= b.len() && input[i..i + 10].eq_ignore_ascii_case("xlink:href")
        {
            Some(10)
        } else if i + 4 <= b.len() && input[i..i + 4].eq_ignore_ascii_case("href") {
            Some(4)
        } else {
            None
        };

        if let Some(name_len) = matched_len {
            let mut k = i + name_len;
            while k < b.len() && b[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < b.len() && b[k] == b'=' {
                k += 1;
                while k < b.len() && b[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k < b.len() && (b[k] == b'"' || b[k] == b'\'') {
                    let q = b[k];
                    k += 1;
                    while k < b.len() && b[k] != q {
                        k += 1;
                    }
                    if k < b.len() && b[k] == q {
                        i = k + 1;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn strip_literal_ci(input: &str, needle_lower: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut pos = 0usize;
    while let Some(idx) = find_ascii_ci(input, needle_lower, pos) {
        out.push_str(&input[pos..idx]);
        pos = idx + needle_lower.len();
    }
    out.push_str(&input[pos..]);
    out
}

fn strip_root_svg_attrs(attrs: &str) -> String {
    const STRIP_NAMES: [&str; 4] = ["width", "height", "class", "style"];
    let b = attrs.as_bytes();
    let mut out = String::with_capacity(attrs.len());
    let mut i = 0usize;

    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            let mut matched = None;
            for name in STRIP_NAMES {
                let end = i + 1 + name.len();
                if end <= b.len() && attrs[i + 1..end].eq_ignore_ascii_case(name) {
                    let mut k = end;
                    while k < b.len() && b[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    if k < b.len() && b[k] == b'=' {
                        k += 1;
                        while k < b.len() && b[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        if k < b.len() && (b[k] == b'"' || b[k] == b'\'') {
                            let q = b[k];
                            k += 1;
                            while k < b.len() && b[k] != q {
                                k += 1;
                            }
                            if k < b.len() && b[k] == q {
                                matched = Some(k + 1);
                                break;
                            }
                        }
                    }
                }
            }
            if let Some(next_i) = matched {
                i = next_i;
                continue;
            }
        }
        let ch = attrs[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn normalize_root_svg_tag(input: &str) -> String {
    let Some(svg_start) = find_ascii_ci(input, "<svg", 0) else {
        return input.to_string();
    };
    let after_name = svg_start + 4;
    if let Some(gt_rel) = input[after_name..].find('>') {
        let attrs = &input[after_name..after_name + gt_rel];
        let cleaned = strip_root_svg_attrs(attrs);
        let mut out = String::with_capacity(input.len() + 20);
        out.push_str(&input[..svg_start]);
        out.push_str("<svg");
        out.push_str(&cleaned);
        out.push_str(" aria-hidden=\"true\">");
        out.push_str(&input[after_name + gt_rel + 1..]);
        return out;
    }
    input.to_string()
}

fn is_monochrome_black_or_white(val: &str) -> bool {
    val.eq_ignore_ascii_case("#000")
        || val.eq_ignore_ascii_case("#000000")
        || val.eq_ignore_ascii_case("#fff")
        || val.eq_ignore_ascii_case("#ffffff")
        || val.eq_ignore_ascii_case("black")
        || val.eq_ignore_ascii_case("white")
}

fn normalize_monochrome_colors(input: &str) -> String {
    let b = input.as_bytes();
    let mut out = String::with_capacity(input.len() + 32);
    let mut i = 0usize;

    while i < b.len() {
        let attr_len = if i + 4 <= b.len() && input[i..i + 4].eq_ignore_ascii_case("fill") {
            Some(4)
        } else if i + 6 <= b.len() && input[i..i + 6].eq_ignore_ascii_case("stroke") {
            Some(6)
        } else {
            None
        };

        if let Some(len) = attr_len {
            let mut k = i + len;
            while k < b.len() && b[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < b.len() && b[k] == b'=' {
                k += 1;
                while k < b.len() && b[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k < b.len() && (b[k] == b'"' || b[k] == b'\'') {
                    let q = b[k];
                    let val_start = k + 1;
                    let mut val_end = val_start;
                    while val_end < b.len() && b[val_end] != q {
                        val_end += 1;
                    }
                    if val_end < b.len()
                        && b[val_end] == q
                        && is_monochrome_black_or_white(&input[val_start..val_end])
                    {
                        out.push_str(&input[i..i + len]);
                        out.push('=');
                        out.push(q as char);
                        out.push_str("currentColor");
                        out.push(q as char);
                        i = val_end + 1;
                        continue;
                    }
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn sanitize_svg(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SVG_BYTES {
        return None;
    }

    // Locate first <svg followed by whitespace or '>'
    let mut start = None;
    let mut scan = 0usize;
    let bytes = trimmed.as_bytes();
    while let Some(idx) = find_ascii_ci(trimmed, "<svg", scan) {
        if let Some(&next) = bytes.get(idx + 4) {
            if next.is_ascii_whitespace() || next == b'>' {
                start = Some(idx);
                break;
            }
        }
        scan = idx + 4;
    }
    let start = start?;
    let end = rfind_ascii_ci(trimmed, "</svg>")?;
    if end <= start {
        return None;
    }

    let mut s = trimmed[start..end + 6].to_string();

    // Strip dangerous tags, event handlers, hrefs, and javascript: URIs
    s = strip_paired_tag_ci(&s, "script");
    s = strip_paired_tag_ci(&s, "foreignobject");
    s = strip_paired_tag_ci(&s, "iframe");
    s = strip_paired_tag_ci(&s, "style");
    s = strip_event_handlers(&s);
    s = strip_href_attrs(&s);
    s = strip_literal_ci(&s, "javascript:");

    // Normalize root <svg> attributes and monochrome fills/strokes
    s = normalize_root_svg_tag(&s);
    s = normalize_monochrome_colors(&s);

    Some(s)
}

fn split_https_url(url: &str) -> Option<(String, u16, String)> {
    if !is_safe_https_url(url) {
        return None;
    }
    let after = &url.trim()[8..];
    let (authority, path_and_query) = match after.find('/') {
        Some(idx) => (&after[..idx], &after[idx..]),
        None => (after, "/"),
    };
    let path_clean = match path_and_query.find('#') {
        Some(h) => &path_and_query[..h],
        None => path_and_query,
    };
    let (host, port) = if let Some((h, p)) = authority.rsplit_once(':') {
        (h.to_string(), p.parse::<u16>().ok()?)
    } else {
        (authority.to_string(), 443u16)
    };
    Some((
        host,
        port,
        if path_clean.is_empty() {
            "/".to_string()
        } else {
            path_clean.to_string()
        },
    ))
}

fn resolve_redirect(base_url: &str, location: &str) -> Option<String> {
    let loc = location.trim();
    if loc.is_empty() {
        return None;
    }
    if loc.len() >= 8 && loc[..8].eq_ignore_ascii_case("https://") {
        return Some(loc.to_string());
    }
    if loc.starts_with("//") {
        return Some(format!("https:{}", loc));
    }
    let (host, port, base_path) = split_https_url(base_url)?;
    let origin = if port == 443 {
        format!("https://{}", host)
    } else {
        format!("https://{}:{}", host, port)
    };
    if loc.starts_with('/') {
        return Some(format!("{}{}", origin, loc));
    }
    let dir = match base_path.rfind('/') {
        Some(idx) => &base_path[..=idx],
        None => "/",
    };
    Some(format!("{}{}{}", origin, dir, loc))
}

fn fetch_text_https(url: &str, max_redirects: u8) -> Option<String> {
    let mut current_url = url.to_string();
    for hop in 0..=max_redirects {
        if !is_safe_https_url(&current_url) {
            return None;
        }
        let resp = crate::platform::http::request(&crate::platform::http::HttpRequest {
            method: "GET".to_string(),
            url: current_url.clone(),
            headers: vec![(
                "Accept".to_string(),
                "image/svg+xml,text/plain,*/*".to_string(),
            )],
            body: None,
            timeout_ms: 5000,
            reject_unauthorized: true,
            max_redirects: 0,
            max_bytes: MAX_SVG_BYTES,
        });
        if (300..400).contains(&resp.status) && hop < max_redirects {
            let loc = resp.header("location")?;
            current_url = resolve_redirect(&current_url, loc)?;
            continue;
        }
        if resp.status != 200 || !resp.ok {
            return None;
        }
        return String::from_utf8(resp.body).ok();
    }
    None
}

pub struct IconCache {
    icons_dir: PathBuf,
    mem: HashMap<String, String>,
}

impl IconCache {
    pub fn new(cache_dir: PathBuf) -> Self {
        Self {
            icons_dir: cache_dir.join("icons"),
            mem: HashMap::new(),
        }
    }

    fn icon_file_path(&self, icon_id: &str) -> Option<PathBuf> {
        if !is_allowed_icon_id(icon_id) {
            return None;
        }
        Some(self.icons_dir.join(format!("{}.svg", icon_id)))
    }

    pub fn read_cached(&mut self, icon_id: &str) -> Option<String> {
        if let Some(cached) = self.mem.get(icon_id) {
            return Some(cached.clone());
        }
        let fp = self.icon_file_path(icon_id)?;
        let svg = fs::read_to_string(&fp).ok()?;
        if svg.starts_with("<svg") {
            self.mem.insert(icon_id.to_string(), svg.clone());
            return Some(svg);
        }
        None
    }

    pub fn ensure_icon(&mut self, icon_id: &str, url: &str) -> Option<String> {
        if let Some(existing) = self.read_cached(icon_id) {
            return Some(existing);
        }
        if url.is_empty() || !is_safe_https_url(url) {
            return None;
        }

        let raw = fetch_text_https(url, 2)?;
        let clean = sanitize_svg(&raw)?;

        if let Some(fp) = self.icon_file_path(icon_id) {
            if fs::create_dir_all(&self.icons_dir).is_ok() {
                let _ = fs::write(&fp, clean.as_bytes());
            }
        }
        self.mem.insert(icon_id.to_string(), clean.clone());
        Some(clean)
    }

    /// Returns the best available safe SVG string for a provider ID (`antigravity`, `claude`,
    /// `codex`, `copilot`, `cursor`, or `acp:<agentId>`).
    pub fn get_provider_icon_svg(&mut self, provider_id: &str) -> String {
        if provider_id.is_empty() {
            return fallback_icon("default").to_string();
        }
        if let Some(acp_id) = provider_id.strip_prefix("acp:") {
            return self
                .read_cached(acp_id)
                .unwrap_or_else(|| fallback_icon("default").to_string());
        }
        if let Some(mapped) = builtin_to_acp_id(provider_id) {
            if let Some(fetched) = self.read_cached(mapped) {
                return fetched;
            }
        }
        self.read_cached(provider_id)
            .unwrap_or_else(|| fallback_icon(provider_id).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    #[test]
    fn sanitize_svg_strips_scripts_handlers_and_normalizes_monochrome() {
        let clean = sanitize_svg(
            r##"<svg width="24" height="24" onclick="alert(1)" viewBox="0 0 16 16"><script>evil()</script><path fill="#000000" d="M0 0h16"/></svg>"##,
        )
        .expect("should sanitize");
        assert!(clean.starts_with("<svg"));
        assert!(!clean.contains("script"));
        assert!(!clean.contains("onclick"));
        assert!(!clean.contains("width="));
        assert!(!clean.contains("height="));
        assert!(clean.contains("aria-hidden=\"true\""));
        assert!(clean.contains("fill=\"currentColor\""));
    }

    #[test]
    fn sanitize_svg_strips_href_style_foreignobject_and_javascript_uri() {
        let raw = r#"<!-- comment --><svg style="color:red" class="x" viewBox="0 0 16 16"><style>.a{}</style><foreignObject><div>hi</div></foreignObject><iframe src="x"></iframe><a xlink:href="javascript:alert(1)" href="https://evil.test"><path stroke='#fff' d="M0 0"/></a></svg>"#;
        let clean = sanitize_svg(raw).expect("clean svg");
        assert!(!clean.contains("style"));
        assert!(!clean.contains("foreignObject"));
        assert!(!clean.contains("iframe"));
        assert!(!clean.contains("href"));
        assert!(!clean.contains("javascript:"));
        assert!(clean.contains("stroke='currentColor'"));
    }

    #[test]
    fn safe_https_url_and_icon_cache_disk_lookup() {
        assert!(is_safe_https_url(
            "https://cdn.agentclientprotocol.com/registry/v1/latest/opencode.svg"
        ));
        assert!(!is_safe_https_url("http://insecure.example/a.svg"));
        assert!(!is_safe_https_url("https://user:pass@example.com/a.svg"));
        assert!(!is_safe_https_url("javascript:alert(1)"));

        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "uw_icon_cache_test_{}_{}",
            std::process::id(),
            seq
        ));
        let icons_dir = dir.join("icons");
        fs::create_dir_all(&icons_dir).unwrap();

        let custom_svg = r#"<svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="4"/></svg>"#;
        fs::write(icons_dir.join("codex-acp.svg"), custom_svg).unwrap();
        fs::write(icons_dir.join("opencode.svg"), custom_svg).unwrap();

        let mut cache = IconCache::new(dir.clone());
        // Built-in provider resolves via BUILTIN_TO_ACP_ID cached icon first
        assert_eq!(cache.get_provider_icon_svg("codex"), custom_svg);
        // ACP provider resolves directly
        assert_eq!(cache.get_provider_icon_svg("acp:opencode"), custom_svg);
        // Uncached built-in falls back cleanly
        assert_eq!(cache.get_provider_icon_svg("claude"), fallback_icon("claude"));
        // Invalid path traversal icon ID rejected
        assert!(cache.read_cached("../bad").is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
