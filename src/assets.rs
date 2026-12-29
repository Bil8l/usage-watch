use std::sync::OnceLock;

include!(concat!(env!("OUT_DIR"), "/embedded_assets.rs"));

static DECOMPRESSED_BUNDLE: OnceLock<Vec<u8>> = OnceLock::new();

fn bundle_bytes() -> &'static [u8] {
    if BUNDLE_CODEC == "raw" {
        return BUNDLE_DATA;
    }
    DECOMPRESSED_BUNDLE
        .get_or_init(|| {
            crate::platform::compress::decompress_bundle(BUNDLE_DATA, BUNDLE_RAW_LEN, BUNDLE_CODEC)
                .unwrap_or_else(|| BUNDLE_DATA.to_vec())
        })
        .as_slice()
}

pub fn get_asset(path: &str) -> Option<(&'static str, &'static [u8])> {
    let without_query = path.split_once('?').map(|(p, _)| p).unwrap_or(path);
    let without_frag = without_query
        .split_once('#')
        .map(|(p, _)| p)
        .unwrap_or(without_query);

    let normalized = without_frag.replace('\\', "/");
    let mut trimmed = normalized.trim_start_matches('/');
    while let Some(rest) = trimmed.strip_prefix("../") {
        trimmed = rest;
    }
    let rel = if trimmed.is_empty() {
        "index.html"
    } else {
        trimmed
    };

    let bytes = bundle_bytes();

    if let Some((_, mime, offset, len)) = ASSET_ENTRIES.iter().find(|(p, _, _, _)| *p == rel) {
        let end = offset.checked_add(*len)?;
        if end <= bytes.len() {
            return Some((*mime, &bytes[*offset..end]));
        }
    }

    if let Some((_, mime, offset, len)) = ASSET_ENTRIES
        .iter()
        .find(|(p, _, _, _)| p.eq_ignore_ascii_case(rel))
    {
        let end = offset.checked_add(*len)?;
        if end <= bytes.len() {
            return Some((*mime, &bytes[*offset..end]));
        }
    }

    None
}

pub fn app_version() -> &'static str {
    option_env!("UW_APP_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

pub fn app_repo() -> &'static str {
    option_env!("UW_APP_REPO").unwrap_or(env!("CARGO_PKG_REPOSITORY"))
}

pub fn support_url() -> Option<String> {
    let raw = option_env!("UW_SUPPORT_URL").unwrap_or("");
    crate::utils::sanitize_https_url(Some(raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundles_mascot_assets_with_expected_mime_types() {
        let (js_mime, js_bytes) = get_asset("mascot.js").expect("mascot.js bundled");
        assert!(js_mime.contains("javascript"), "got mime: {}", js_mime);
        assert!(!js_bytes.is_empty());

        let (css_mime, css_bytes) = get_asset("mascot.css").expect("mascot.css bundled");
        assert!(css_mime.contains("css"), "got mime: {}", css_mime);
        assert!(!css_bytes.is_empty());
    }
}
