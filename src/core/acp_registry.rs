//! ACP (Agent Client Protocol) Registry, Logo Fetcher & Local Agent/CLI Discovery
//!
//! - Strict bounded schema & HTTPS-only URL validation on registry entries.
//! - Preserves official `icon` SVG URLs from `registry.json` and auto-fetches/caches
//!   sanitized monochrome SVG logos for built-in and newly discovered agents.
//! - Scans local binaries/home dirs and supports live ACP JSON-RPC 2.0 `initialize`
//!   capability probing over stdio.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use crate::core::acp_probe::{probe_acp_agent, DEFAULT_PROBE_TIMEOUT_MS};
use crate::core::icon_cache::IconCache;
use crate::json::Json;
use crate::json_obj;
use crate::time::now_ms;
use crate::utils::{home_dir, read_json_safe, sanitize_https_url, write_json_safe};
use crate::platform::http::json_request;
use crate::platform::process::run_hidden_cmd;

pub const ACP_REGISTRY_HOST: &str = "cdn.agentclientprotocol.com";
pub const ACP_REGISTRY_PATH: &str = "/registry/v1/latest/registry.json";
const REGISTRY_CACHE_TTL_MS: i64 = 6 * 60 * 60 * 1000;

pub const BUILTIN_ACP_MAP: &[(&str, &str)] = &[
    ("antigravity-acp", "antigravity"),
    ("claude-acp", "claude"),
    ("codex-acp", "codex"),
    ("github-copilot-cli", "copilot"),
    ("cursor", "cursor"),
];

const BUILTIN_ACP_IDS: &[&str] = &[
    "antigravity-acp",
    "claude-acp",
    "codex-acp",
    "github-copilot-cli",
    "cursor",
];

struct AgentHint {
    id: &'static str,
    bins: &'static [&'static str],
    dirs: &'static [&'static str],
}

const AGENT_HINTS: &[AgentHint] = &[
    AgentHint {
        id: "antigravity-acp",
        bins: &["antigravity", "agy"],
        dirs: &[".gemini/antigravity/daemon"],
    },
    AgentHint {
        id: "claude-acp",
        bins: &["claude"],
        dirs: &[".claude"],
    },
    AgentHint {
        id: "codex-acp",
        bins: &["codex"],
        dirs: &[".codex"],
    },
    AgentHint {
        id: "github-copilot-cli",
        bins: &["copilot", "github-copilot-cli"],
        dirs: &[".config/github-copilot"],
    },
    AgentHint {
        id: "cursor",
        bins: &["cursor", "cursor-agent"],
        dirs: &[".cursor"],
    },
    AgentHint {
        id: "opencode",
        bins: &["opencode"],
        dirs: &[".config/opencode", ".local/share/opencode"],
    },
    AgentHint {
        id: "opencode-v2",
        bins: &["opencode-v2"],
        dirs: &[],
    },
    AgentHint {
        id: "gemini",
        bins: &["gemini"],
        dirs: &[".gemini/settings.json"],
    },
    AgentHint {
        id: "cline",
        bins: &["cline"],
        dirs: &[".cline"],
    },
    AgentHint {
        id: "goose",
        bins: &["goose"],
        dirs: &[".config/goose"],
    },
    AgentHint {
        id: "kiro",
        bins: &["kiro", "kiro-cli"],
        dirs: &[".kiro"],
    },
    AgentHint {
        id: "kimi-code",
        bins: &["kimi"],
        dirs: &[".kimi"],
    },
    AgentHint {
        id: "qwen-code",
        bins: &["qwen"],
        dirs: &[".qwen"],
    },
    AgentHint {
        id: "mistral-vibe",
        bins: &["vibe"],
        dirs: &[".vibe"],
    },
    AgentHint {
        id: "amp-acp",
        bins: &["amp"],
        dirs: &[".config/amp"],
    },
    AgentHint {
        id: "auggie",
        bins: &["auggie"],
        dirs: &[".augment"],
    },
    AgentHint {
        id: "factory-droid",
        bins: &["droid"],
        dirs: &[".factory"],
    },
    AgentHint {
        id: "kilo",
        bins: &["kilo", "kilocode"],
        dirs: &[".kilocode"],
    },
    AgentHint {
        id: "pi-acp",
        bins: &["pi"],
        dirs: &[".pi"],
    },
    AgentHint {
        id: "junie",
        bins: &["junie"],
        dirs: &[".junie"],
    },
    AgentHint {
        id: "qoder",
        bins: &["qoder"],
        dirs: &[".qoder"],
    },
];

fn lookup_builtin_provider(agent_id: &str) -> Option<&'static str> {
    BUILTIN_ACP_MAP
        .iter()
        .find(|(acp_id, _)| *acp_id == agent_id)
        .map(|(_, prov_id)| *prov_id)
}

fn lookup_agent_hint(agent_id: &str) -> Option<&'static AgentHint> {
    AGENT_HINTS.iter().find(|h| h.id == agent_id)
}

fn is_bounded_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 128 {
        return false;
    }
    if !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9') {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
}

fn is_safe_registry_https_url(raw: Option<&str>) -> Option<String> {
    let s = raw?;
    if s.len() > 1024 {
        return None;
    }
    sanitize_https_url(Some(s))
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

pub fn validate_agent_entry(raw: &Json) -> Option<Json> {
    if !raw.is_object() {
        return None;
    }
    let id = raw.get_str("id")?.trim();
    if !is_bounded_id(id) {
        return None;
    }
    let name = raw
        .get_str("name")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_chars(s, 160))
        .unwrap_or_else(|| id.to_string());
    let version = raw
        .get_str("version")
        .map(|s| truncate_chars(s.trim(), 128))
        .unwrap_or_default();
    let description = raw
        .get_str("description")
        .map(|s| truncate_chars(s.trim(), 512))
        .unwrap_or_default();
    let repository = is_safe_registry_https_url(raw.get_str("repository")).unwrap_or_default();
    let website = is_safe_registry_https_url(raw.get_str("website")).unwrap_or_default();
    let icon = is_safe_registry_https_url(raw.get_str("icon")).unwrap_or_default();
    let distribution = match raw.get("distribution") {
        Some(d) if d.is_object() => d.clone(),
        _ => Json::object(),
    };

    Some(json_obj! {
        "id" => id,
        "name" => name,
        "version" => version,
        "description" => description,
        "repository" => repository,
        "website" => website,
        "icon" => icon,
        "distribution" => distribution,
    })
}

fn strip_exe_ext_ascii(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".exe") || lower.ends_with(".cmd") || lower.ends_with(".bat") {
        &name[..name.len() - 4]
    } else {
        name
    }
}

fn basename_any_sep(cmd: &str) -> &str {
    cmd.rsplit(|c| c == '/' || c == '\\').next().unwrap_or(cmd)
}

fn strip_suffix_ascii_ci<'a>(s: &'a str, suffix: &str) -> &'a str {
    if s.len() >= suffix.len() && s[s.len() - suffix.len()..].eq_ignore_ascii_case(suffix) {
        &s[..s.len() - suffix.len()]
    } else {
        s
    }
}

fn push_unique(out: &mut Vec<String>, seen: &mut HashSet<String>, value: &str) {
    if value.len() >= 2 && seen.insert(value.to_string()) {
        out.push(value.to_string());
    }
}

pub fn derive_binary_names(agent: &Json) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    let id = agent.get_str("id").unwrap_or("");
    if let Some(hint) = lookup_agent_hint(id) {
        for b in hint.bins {
            if seen.insert((*b).to_string()) {
                out.push((*b).to_string());
            }
        }
    }

    if let Some(bin_entries) = agent
        .get("distribution")
        .and_then(|d| d.get("binary"))
        .and_then(|b| b.as_object())
    {
        for (_, entry) in bin_entries {
            if let Some(cmd) = entry.get_str("cmd") {
                let base = strip_exe_ext_ascii(basename_any_sep(cmd));
                push_unique(&mut out, &mut seen, base);
            }
        }
    }

    if let Some(npx_pkg) = agent
        .get("distribution")
        .and_then(|d| d.get("npx"))
        .and_then(|n| n.get_str("package"))
    {
        // Equivalent to npxPkg.replace(/^@[^/]+\//, '').replace(/@[^@]+$/, '')
        let without_scope = if npx_pkg.starts_with('@') {
            if let Some(slash) = npx_pkg.find('/') {
                &npx_pkg[slash + 1..]
            } else {
                npx_pkg
            }
        } else {
            npx_pkg
        };
        let clean = if let Some(at_pos) = without_scope.rfind('@') {
            if at_pos < without_scope.len() - 1 {
                &without_scope[..at_pos]
            } else {
                without_scope
            }
        } else {
            without_scope
        };
        push_unique(&mut out, &mut seen, clean);
    }

    let base_id = strip_suffix_ascii_ci(id, "-acp");
    push_unique(&mut out, &mut seen, base_id);

    out
}

fn get_search_dirs() -> Vec<PathBuf> {
    let home = home_dir();
    let mut raw_dirs: Vec<PathBuf> = Vec::new();

    if let Some(path_os) = std::env::var_os("PATH") {
        for p in std::env::split_paths(&path_os) {
            if !p.as_os_str().is_empty() {
                raw_dirs.push(p);
            }
        }
    }

    #[cfg(windows)]
    {
        let appdata = std::env::var("APPDATA")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));
        let local_appdata = std::env::var("LOCALAPPDATA")
            .ok()
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        raw_dirs.push(home.join(".local").join("bin"));
        raw_dirs.push(appdata.join("npm"));
        raw_dirs.push(
            local_appdata
                .join("Programs")
                .join("OpenAI")
                .join("Codex")
                .join("bin"),
        );
        raw_dirs.push(home.join(".cargo").join("bin"));
        raw_dirs.push(home.join(".bun").join("bin"));
    }

    #[cfg(not(windows))]
    {
        raw_dirs.push(home.join(".local").join("bin"));
        raw_dirs.push(PathBuf::from("/usr/local/bin"));
        raw_dirs.push(PathBuf::from("/opt/homebrew/bin"));
        raw_dirs.push(home.join(".cargo").join("bin"));
        raw_dirs.push(home.join(".bun").join("bin"));
    }

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for d in raw_dirs {
        if seen.insert(d.clone()) && d.exists() {
            out.push(d);
        }
    }
    out
}

/// Indexes all executable filenames across `dirs` with a single `fs::read_dir` per directory
/// (replacing O(agents × names × PATH_dirs × exts) `stat` storms with O(1) map lookups).
fn build_executable_index(dirs: &[PathBuf]) -> HashMap<String, String> {
    let mut index: HashMap<String, String> = HashMap::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() {
                continue;
            }
            let file_name = entry.file_name();
            let Some(name_str) = file_name.to_str() else {
                continue;
            };
            let key = if cfg!(windows) {
                name_str.to_ascii_lowercase()
            } else {
                name_str.to_string()
            };
            index
                .entry(key)
                .or_insert_with(|| entry.path().to_string_lossy().into_owned());
        }
    }
    index
}

fn find_executable_in_index(bin_name: &str, index: &HashMap<String, String>) -> Option<String> {
    if bin_name.is_empty() {
        return None;
    }
    #[cfg(windows)]
    const EXTS: &[&str] = &[".exe", ".cmd", ".bat", ""];
    #[cfg(not(windows))]
    const EXTS: &[&str] = &[""];

    let base = if cfg!(windows) {
        bin_name.to_ascii_lowercase()
    } else {
        bin_name.to_string()
    };
    for ext in EXTS {
        let key = if ext.is_empty() {
            base.clone()
        } else {
            format!("{}{}", base, ext)
        };
        if let Some(path) = index.get(&key) {
            return Some(path.clone());
        }
    }
    None
}

fn check_home_hints(agent_id: &str) -> Option<String> {
    let hint = lookup_agent_hint(agent_id)?;
    let home = home_dir();
    for rel in hint.dirs {
        let mut full = home.clone();
        for part in rel.split('/') {
            full.push(part);
        }
        if full.exists() {
            return Some(full.to_string_lossy().into_owned());
        }
    }
    None
}

fn read_local_model_hint(agent_id: &str) -> String {
    let home = home_dir();
    match agent_id {
        "opencode" => {
            let cfg = read_json_safe(&home.join(".config").join("opencode").join("opencode.json"))
                .or_else(|| {
                    read_json_safe(&home.join(".config").join("opencode").join("config.json"))
                });
            cfg.and_then(|c| c.get_str("model").map(str::to_string))
                .unwrap_or_default()
        }
        "gemini" => {
            let cfg = read_json_safe(&home.join(".gemini").join("settings.json"));
            cfg.and_then(|c| c.get_str("model").map(str::to_string))
                .unwrap_or_default()
        }
        "goose" => {
            let p = home.join(".config").join("goose").join("config.yaml");
            if let Ok(content) = fs::read_to_string(p) {
                for line in content.lines() {
                    if let Some(idx) = line.find("GOOSE_MODEL:") {
                        let val = line[idx + "GOOSE_MODEL:".len()..].trim();
                        if !val.is_empty() {
                            return val.to_string();
                        }
                    }
                }
            }
            String::new()
        }
        _ => String::new(),
    }
}

fn extract_semver_token(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    while i < len {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i < len && bytes[i] == b'.' {
                i += 1;
                let minor_start = i;
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i > minor_start && i < len && bytes[i] == b'.' {
                    i += 1;
                    let patch_start = i;
                    while i < len && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                    if i > patch_start {
                        if i < len && bytes[i] == b'-' {
                            let pre_start = i + 1;
                            let mut j = pre_start;
                            while j < len
                                && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'.')
                            {
                                j += 1;
                            }
                            if j > pre_start {
                                i = j;
                            }
                        }
                        return Some(text[start..i].to_string());
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    None
}

fn try_read_cli_version(exe_path: &str) -> String {
    if exe_path.is_empty() {
        return String::new();
    }
    let lower = exe_path.to_ascii_lowercase();
    let is_batch = cfg!(windows) && (lower.ends_with(".cmd") || lower.ends_with(".bat"));
    let out = run_hidden_cmd(
        Path::new(exe_path),
        &["--version"],
        None,
        &[],
        1800,
        is_batch,
    );
    if !out.ok {
        return String::new();
    }
    extract_semver_token(out.stdout.trim()).unwrap_or_default()
}

pub struct AcpRegistry {
    pub cache_dir: PathBuf,
    pub registry_cache_path: PathBuf,
    pub discovery_cache_path: PathBuf,
}

impl AcpRegistry {
    pub fn new(cache_dir: PathBuf) -> Self {
        let registry_cache_path = cache_dir.join("acp_registry.json");
        let discovery_cache_path = cache_dir.join("acp_discovered.json");
        Self {
            cache_dir,
            registry_cache_path,
            discovery_cache_path,
        }
    }

    pub fn fetch_registry(&self, force: bool) -> Option<Json> {
        let now = now_ms();
        if !force {
            if let Some(mut cached) = read_json_safe(&self.registry_cache_path) {
                let has_icons = cached
                    .get("agents")
                    .and_then(|a| a.as_array())
                    .map(|arr| {
                        arr.iter()
                            .any(|a| a.get_str("icon").map(|s| !s.is_empty()).unwrap_or(false))
                    })
                    .unwrap_or(false);
                let fetched_at = cached.get_i64("fetchedAt").unwrap_or(0);
                if has_icons && fetched_at > 0 && (now - fetched_at) < REGISTRY_CACHE_TTL_MS {
                    cached.set("fromCache", Json::Bool(true));
                    return Some(cached);
                }
            }
        }

        let url = format!("https://{}{}", ACP_REGISTRY_HOST, ACP_REGISTRY_PATH);
        let headers = [
            ("Accept", "application/json"),
            ("User-Agent", "UsageWatch/1.0"),
        ];
        let res = json_request("GET", &url, &headers, None, 6000, true);

        if res.ok {
            if let Some(json) = res.json() {
                if let Some(raw_agents) = json.get("agents").and_then(|a| a.as_array()) {
                    let agents: Vec<Json> = raw_agents
                        .iter()
                        .filter_map(validate_agent_entry)
                        .collect();
                    let version = json
                        .get_str("version")
                        .filter(|s| !s.is_empty())
                        .unwrap_or("1.0.0");
                    let payload = json_obj! {
                        "fetchedAt" => now,
                        "version" => version,
                        "agents" => agents,
                    };
                    write_json_safe(&self.registry_cache_path, &payload);
                    let mut out = payload;
                    out.set("fromCache", Json::Bool(false));
                    return Some(out);
                }
            }
        }

        if let Some(mut fallback) = read_json_safe(&self.registry_cache_path) {
            if fallback.get("agents").and_then(|a| a.as_array()).is_some() {
                fallback.set("fromCache", Json::Bool(true));
                return Some(fallback);
            }
        }

        Some(json_obj! {
            "fetchedAt" => now,
            "version" => "offline",
            "agents" => Json::array(),
            "fromCache" => true,
        })
    }

    pub fn get_cached_discovery(&self) -> Option<Json> {
        static CACHE: OnceLock<Mutex<HashMap<PathBuf, (u128, u64, Json)>>> = OnceLock::new();
        let meta = fs::metadata(&self.discovery_cache_path).ok()?;
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let len = meta.len();
        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Ok(guard) = cache.lock() {
            if let Some((cm, cl, val)) = guard.get(&self.discovery_cache_path) {
                if *cm == mtime_ns && *cl == len {
                    return Some(val.clone());
                }
            }
        }
        let parsed = read_json_safe(&self.discovery_cache_path)?;
        if let Ok(mut guard) = cache.lock() {
            if guard.len() > 16 {
                guard.clear();
            }
            guard.insert(self.discovery_cache_path.clone(), (mtime_ns, len, parsed.clone()));
        }
        Some(parsed)
    }

    pub fn prefetch_icons(&self, icon_cache: &mut IconCache, agents: &[Json]) {
        let mut by_id: HashMap<&str, &str> = HashMap::new();
        for a in agents {
            if let (Some(id), Some(icon)) = (a.get_str("id"), a.get_str("icon")) {
                if !icon.is_empty() {
                    by_id.insert(id, icon);
                }
            }
        }

        let mut targets: Vec<(String, String)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        // Always prefetch official logos for our 5 built-in providers
        for &acp_id in BUILTIN_ACP_IDS {
            if let Some(&url) = by_id.get(acp_id) {
                if seen.insert(acp_id.to_string()) {
                    targets.push((acp_id.to_string(), url.to_string()));
                }
            }
        }

        // And for any detected agents passed in
        for a in agents {
            if a.get_bool("_detected") == Some(true) {
                if let (Some(id), Some(icon)) = (a.get_str("id"), a.get_str("icon")) {
                    if !icon.is_empty() && seen.insert(id.to_string()) {
                        targets.push((id.to_string(), icon.to_string()));
                    }
                }
            }
        }

        for (id, url) in targets {
            let _ = icon_cache.ensure_icon(&id, &url);
        }
    }

    pub fn discover(&self, force: bool, icon_cache: &mut IconCache) -> Json {
        let reg = self.fetch_registry(force).unwrap_or_else(|| {
            json_obj! {
                "fetchedAt" => now_ms(),
                "version" => "offline",
                "agents" => Json::array(),
                "fromCache" => true,
            }
        });

        let prev_disc = self.get_cached_discovery();
        let mut prev_by_id: HashMap<String, Json> = HashMap::new();
        if let Some(arr) = prev_disc
            .as_ref()
            .and_then(|d| d.get("detected"))
            .and_then(|v| v.as_array())
        {
            for d in arr {
                if let Some(id) = d.get_str("id") {
                    prev_by_id.insert(id.to_string(), d.clone());
                }
            }
        }

        let mut reg_agents = reg
            .get("agents")
            .and_then(|a| a.as_array())
            .map(|a| a.to_vec())
            .unwrap_or_default();

        // When offline with no cached registry, fall back to built-in local agent hints
        // so installed CLI harnesses and removed agents can still be rediscovered.
        if reg_agents.is_empty() {
            reg_agents = AGENT_HINTS
                .iter()
                .map(|hint| {
                    let display = hint
                        .id
                        .strip_suffix("-acp")
                        .unwrap_or(hint.id)
                        .split('-')
                        .map(|part| {
                            let mut chars = part.chars();
                            match chars.next() {
                                Some(first) => format!("{}{}", first.to_ascii_uppercase(), chars.as_str()),
                                None => String::new(),
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    json_obj! {
                        "id" => hint.id,
                        "name" => display,
                        "version" => "",
                        "description" => "",
                        "icon" => "",
                        "distribution" => Json::object(),
                    }
                })
                .collect();
        }

        let search_dirs = get_search_dirs();
        let exe_index = build_executable_index(&search_dirs);
        let mut detected: Vec<Json> = Vec::new();
        let mut icon_fetch_list: Vec<Json> = reg_agents.clone();

        for agent in &reg_agents {
            let id = agent.get_str("id").unwrap_or("");
            if id.is_empty() {
                continue;
            }
            let bin_names = derive_binary_names(agent);
            let mut found_bin: Option<String> = None;
            for b in &bin_names {
                found_bin = find_executable_in_index(b, &exe_index);
                if found_bin.is_some() {
                    break;
                }
            }
            let found_dir = check_home_hints(id);
            if found_bin.is_none() && found_dir.is_none() {
                continue;
            }
            if id == "opencode-v2" && detected.iter().any(|d| d.get_str("id") == Some("opencode")) {
                continue;
            }

            let builtin_id = lookup_builtin_provider(id);
            let local_model = read_local_model_hint(id);
            let local_version = match (builtin_id, found_bin.as_deref()) {
                (None, Some(exe)) if force => try_read_cli_version(exe),
                (None, Some(_)) => prev_by_id.get(id)
                    .and_then(|entry| entry.get_str("localVersion"))
                    .unwrap_or_default()
                    .to_string(),
                _ => String::new(),
            };
            let prev_probe = prev_by_id
                .get(id)
                .and_then(|p| p.get("probe"))
                .cloned()
                .unwrap_or(Json::Null);

            let entry = json_obj! {
                "id" => id,
                "name" => agent.get_str("name").unwrap_or(id),
                "registryVersion" => agent.get_str("version").unwrap_or(""),
                "localVersion" => local_version,
                "builtinProviderId" => builtin_id,
                "executablePath" => found_bin,
                "configPath" => found_dir,
                "localModel" => local_model,
                "iconUrl" => agent.get_str("icon").unwrap_or(""),
                "description" => agent.get_str("description").unwrap_or(""),
                "probe" => prev_probe,
            };
            detected.push(entry);

            if agent
                .get_str("icon")
                .map(|s| !s.is_empty())
                .unwrap_or(false)
            {
                let mut marked = agent.clone();
                marked.set("_detected", Json::Bool(true));
                icon_fetch_list.push(marked);
            }
        }

        self.prefetch_icons(icon_cache, &icon_fetch_list);

        let result = json_obj! {
            "discoveredAt" => now_ms(),
            "registryCount" => reg_agents.len(),
            "registryVersion" => reg.get_str("version").unwrap_or("offline"),
            "detected" => detected,
        };
        write_json_safe(&self.discovery_cache_path, &result);
        result
    }

    pub fn probe_agent(&self, agent_id: &str) -> Json {
        let Some(mut disc) = self.get_cached_discovery() else {
            return json_obj! {
                "ok" => false,
                "reason" => "not_discovered",
            };
        };

        let found_info = disc
            .get("detected")
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                arr.iter().enumerate().find_map(|(i, d)| {
                    if d.get_str("id") == Some(agent_id) {
                        Some((
                            i,
                            d.get_str("name").unwrap_or(agent_id).to_string(),
                            d.get_str("executablePath").unwrap_or("").to_string(),
                        ))
                    } else {
                        None
                    }
                })
            });

        let Some((idx, detected_name, exe_path)) = found_info else {
            return json_obj! {
                "ok" => false,
                "reason" => "agent_not_found",
            };
        };

        let reg = self.fetch_registry(false);
        let reg_agent = reg
            .as_ref()
            .and_then(|r| r.get("agents"))
            .and_then(|a| a.as_array())
            .and_then(|arr| arr.iter().find(|a| a.get_str("id") == Some(agent_id)))
            .cloned()
            .unwrap_or_else(|| {
                json_obj! {
                    "id" => agent_id,
                    "name" => detected_name,
                }
            });

        let probe_res = probe_acp_agent(&exe_path, &reg_agent, DEFAULT_PROBE_TIMEOUT_MS);
        let probe_ok = probe_res.get_bool("ok") == Some(true);
        let agent_version = probe_res
            .get_str("agentVersion")
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let mut probe_record = json_obj! {
            "probedAt" => now_ms(),
        };
        if let Some(entries) = probe_res.as_object() {
            for (k, v) in entries {
                probe_record.set(k.clone(), v.clone());
            }
        }

        if let Some(arr) = disc.get_mut("detected").and_then(|v| v.as_array_mut()) {
            if let Some(slot) = arr.get_mut(idx) {
                slot.set("probe", probe_record.clone());
                if probe_ok {
                    if let Some(ver) = agent_version {
                        slot.set("localVersion", Json::Str(ver));
                    }
                }
            }
        }

        write_json_safe(&self.discovery_cache_path, &disc);
        json_obj! {
            "ok" => probe_ok,
            "probe" => probe_record,
            "discovery" => disc,
        }
    }

    pub fn build_discovered_provider_cards(
        &self,
        cfg: &Json,
        icon_cache: &mut IconCache,
    ) -> Vec<Json> {
        let Some(disc) = self.get_cached_discovery() else {
            return Vec::new();
        };
        let Some(detected) = disc.get("detected").and_then(|v| v.as_array()) else {
            return Vec::new();
        };
        let enabled_map = cfg.get("acp").and_then(|a| a.get("enabledAgents"));
        let removed_agents: HashSet<&str> = cfg
            .get("ui")
            .and_then(|u| u.get("removedAgents"))
            .and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        let now = now_ms();
        let mut cards = Vec::new();

        for agent in detected {
            let builtin = agent.get("builtinProviderId");
            if builtin.is_some() && !builtin.unwrap().is_null() {
                continue;
            }
            let Some(id) = agent.get_str("id") else {
                continue;
            };
            if removed_agents.contains(id) || enabled_map.and_then(|m| m.get_bool(id)) != Some(true) {
                continue;
            }

            let exe_exists = agent
                .get_str("executablePath")
                .map(|p| Path::new(p).exists())
                .unwrap_or(false);
            let cfg_exists = agent
                .get_str("configPath")
                .map(|p| Path::new(p).exists())
                .unwrap_or(false);
            let still_installed = exe_exists || cfg_exists;

            let local_ver = agent.get_str("localVersion").unwrap_or("");
            let reg_ver = agent.get_str("registryVersion").unwrap_or("");
            let ver = if !local_ver.is_empty() {
                local_ver
            } else {
                reg_ver
            };

            let local_model = agent.get_str("localModel").unwrap_or("");
            let probe = agent.get("probe");
            let probe_ok = probe.and_then(|p| p.get_bool("ok")) == Some(true);

            let mut detail_parts: Vec<String> = Vec::new();
            if !local_model.is_empty() {
                detail_parts.push(format!("Model: {}", local_model));
            }
            if probe_ok {
                let p = probe.unwrap();
                let caps_count = p
                    .get("capabilities")
                    .and_then(|c| c.as_array())
                    .map(|a| a.len())
                    .unwrap_or(0);
                let proto = p
                    .get("protocolVersion")
                    .and_then(|v| match v {
                        Json::Num(n) if n.is_finite() => Some((*n as i64).to_string()),
                        Json::Str(s) if !s.is_empty() => Some(s.clone()),
                        _ => None,
                    })
                    .unwrap_or_else(|| "1".to_string());
                if caps_count > 0 {
                    detail_parts.push(format!("ACP v{} · {} caps", proto, caps_count));
                } else {
                    detail_parts.push(format!("ACP v{}", proto));
                }
            }
            if !ver.is_empty() {
                detail_parts.push(format!("v{}", ver));
            }
            if detail_parts.is_empty() {
                detail_parts.push("Installed locally".to_string());
            }

            let card_id = format!("acp:{}", id);
            let icon_svg = icon_cache.get_provider_icon_svg(&card_id);
            cards.push(json_obj! {
                "id" => card_id,
                "name" => agent.get_str("name").unwrap_or(id),
                "plan" => if probe_ok { "ACP Server" } else { "ACP CLI" },
                "iconSvg" => icon_svg,
                "status" => if still_installed { "live" } else { "error" },
                "statusDetail" => if still_installed { "" } else { "Binary not found" },
                "fetchedAt" => now,
                "source" => "acp_registry",
                "sections" => vec![json_obj! {
                    "id" => format!("{}-status", id),
                    "label" => Json::Null,
                    "buckets" => vec![json_obj! {
                        "id" => format!("{}-installed", id),
                        "label" => if !local_model.is_empty() { "Active Model" } else { "ACP Harness" },
                        "remainingPct" => Json::Null,
                        "usedPct" => Json::Null,
                        "unlimited" => false,
                        "resetAt" => Json::Null,
                        "detail" => detail_parts.join(" · "),
                        "blockedBy" => Json::Null,
                    }],
                }],
            });
        }

        cards
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_binary_names_and_validates_entries() {
        let bins = derive_binary_names(&json_obj! {
            "id" => "opencode",
            "distribution" => json_obj! {
                "npx" => json_obj! {
                    "package" => "@opencode/opencode@1.2.3",
                },
            },
        });
        assert!(bins.iter().any(|b| b == "opencode"));

        let bin_dist = derive_binary_names(&json_obj! {
            "id" => "custom-acp",
            "distribution" => json_obj! {
                "binary" => json_obj! {
                    "windows-x86_64" => json_obj! {
                        "cmd" => "bin/custom-cli.exe",
                    },
                },
            },
        });
        assert!(bin_dist.iter().any(|b| b == "custom-cli"));
        assert!(bin_dist.iter().any(|b| b == "custom"));

        let valid = validate_agent_entry(&json_obj! {
            "id" => "opencode",
            "name" => "OpenCode",
            "version" => "2.4.3",
            "icon" => "https://cdn.agentclientprotocol.com/registry/v1/latest/opencode.svg",
        })
        .expect("valid entry");
        assert_eq!(
            valid.get_str("icon"),
            Some("https://cdn.agentclientprotocol.com/registry/v1/latest/opencode.svg")
        );

        assert!(validate_agent_entry(&json_obj! { "id" => "../bad" }).is_none());
        assert!(validate_agent_entry(&json_obj! { "id" => "BadUpper" }).is_none());

        let insecure = validate_agent_entry(&json_obj! {
            "id" => "ok",
            "icon" => "http://insecure.example/a.svg",
        })
        .expect("entry with insecure icon stripped");
        assert_eq!(insecure.get_str("icon"), Some(""));
    }

    #[test]
    fn extracts_semver_tokens() {
        assert_eq!(
            extract_semver_token("opencode version 2.4.3-beta.1 (abc)"),
            Some("2.4.3-beta.1".to_string())
        );
        assert_eq!(extract_semver_token("v1.0.0"), Some("1.0.0".to_string()));
        assert_eq!(extract_semver_token("no version"), None);
    }

    #[test]
    fn builds_discovered_provider_cards_for_enabled_non_builtin_agents() {
        let tmp = std::env::temp_dir().join(format!("luw_acp_reg_{}", now_ms()));
        let _ = fs::create_dir_all(&tmp);
        let fake_exe = tmp.join("demo-cli.exe");
        fs::write(&fake_exe, b"MZ").unwrap();

        let reg = AcpRegistry::new(tmp.clone());
        let disc = json_obj! {
            "discoveredAt" => now_ms(),
            "registryCount" => 2i64,
            "registryVersion" => "1.0.0",
            "detected" => vec![
                json_obj! {
                    "id" => "claude-acp",
                    "name" => "Claude",
                    "builtinProviderId" => "claude",
                    "executablePath" => fake_exe.to_string_lossy().into_owned(),
                },
                json_obj! {
                    "id" => "opencode",
                    "name" => "OpenCode",
                    "registryVersion" => "2.4.3",
                    "localVersion" => "2.4.4",
                    "builtinProviderId" => Json::Null,
                    "executablePath" => fake_exe.to_string_lossy().into_owned(),
                    "configPath" => Json::Null,
                    "localModel" => "anthropic/claude-sonnet",
                    "probe" => json_obj! {
                        "ok" => true,
                        "protocolVersion" => 1i64,
                        "capabilities" => vec!["loadSession", "mcp"],
                    },
                },
            ],
        };
        write_json_safe(&reg.discovery_cache_path, &disc);

        let cfg = json_obj! {
            "acp" => json_obj! {
                "enabledAgents" => json_obj! {
                    "claude-acp" => true,
                    "opencode" => true,
                },
            },
        };
        let mut icons = IconCache::new(tmp.clone());
        let cards = reg.build_discovered_provider_cards(&cfg, &mut icons);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].get_str("id"), Some("acp:opencode"));
        assert_eq!(cards[0].get_str("plan"), Some("ACP Server"));
        assert_eq!(cards[0].get_str("status"), Some("live"));
        let detail = cards[0]
            .get("sections")
            .and_then(|s| s.as_array())
            .and_then(|a| a.first())
            .and_then(|s| s.get("buckets"))
            .and_then(|b| b.as_array())
            .and_then(|a| a.first())
            .and_then(|b| b.get_str("detail"))
            .unwrap_or("");
        assert!(detail.contains("Model: anthropic/claude-sonnet"));
        assert!(detail.contains("ACP v1 · 2 caps"));
        assert!(detail.contains("v2.4.4"));

        // Removed ACP agent stays excluded from dashboard cards even if enabledAgents still has true.
        let cfg_removed = json_obj! {
            "ui" => json_obj! {
                "removedAgents" => vec![Json::from("opencode")],
            },
            "acp" => json_obj! {
                "enabledAgents" => json_obj! {
                    "opencode" => true,
                },
            },
        };
        assert!(reg
            .build_discovered_provider_cards(&cfg_removed, &mut icons)
            .is_empty());

        let _ = fs::remove_dir_all(&tmp);
    }
}
