use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use std::time::UNIX_EPOCH;

use crate::json::Json;
use crate::json_obj;
use crate::time::parse_ymd_strict;
use crate::utils::{home_dir, read_json_safe, write_json_safe};

type ConfigStatKey = Option<(u128, u64)>;

fn config_cache() -> &'static RwLock<HashMap<PathBuf, (ConfigStatKey, Json)>> {
    static CACHE: OnceLock<RwLock<HashMap<PathBuf, (ConfigStatKey, Json)>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

fn stat_config_file(path: &Path) -> ConfigStatKey {
    let meta = fs::metadata(path).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some((mtime_ns, meta.len()))
}

pub const DEFAULT_PROVIDER_TINTS: &[(&str, &str)] = &[
    ("antigravity", "#60A5FA"),
    ("claude", "#E08B67"),
    ("codex", "#4ADE80"),
    ("copilot", "#A78BFA"),
    ("cursor", "#38BDF8"),
];

pub const DEFAULT_MASCOT_CHARACTER: &str = "pip";
pub const DEFAULT_MASCOT_PALETTE: &str = "chameleon";
pub const DEFAULT_MASCOT_ENERGY: &str = "lively";

fn sanitize_mascot_character(val: Option<&str>) -> &'static str {
    match val {
        Some("pip") => "pip",
        Some("spark") => "spark",
        Some("bloop") => "bloop",
        Some("tick") => "tick",
        Some("swoop") => "swoop",
        _ => DEFAULT_MASCOT_CHARACTER,
    }
}

fn sanitize_mascot_palette(val: Option<&str>) -> &'static str {
    match val {
        Some("chameleon") => "chameleon",
        Some("mint") => "mint",
        Some("sunset") => "sunset",
        Some("gold") => "gold",
        Some("retro") => "retro",
        _ => DEFAULT_MASCOT_PALETTE,
    }
}

fn sanitize_mascot_energy(val: Option<&str>) -> &'static str {
    match val {
        Some("chill") => "chill",
        Some("lively") => "lively",
        Some("chaos") => "chaos",
        _ => DEFAULT_MASCOT_ENERGY,
    }
}

pub fn app_config_dir() -> PathBuf {
    let folder = if cfg!(uw_sparkle_lab) { "UsageWatchSparkleLab" } else { "LiveUsageWatch" };
    home_dir().join(".config").join(folder)
}

pub fn default_config_path() -> PathBuf {
    app_config_dir().join("config.json")
}

pub fn default_cache_dir() -> PathBuf {
    app_config_dir().join("cache")
}

pub fn default_config() -> Json {
    let mut providers = Json::object();
    for &(id, tint) in DEFAULT_PROVIDER_TINTS {
        providers.set(
            id,
            json_obj! {
                "enabled" => true,
                "tint" => tint,
                "subscription" => Json::Null,
            },
        );
    }

    json_obj! {
        "ui" => json_obj! {
            "pinned" => true,
            "theme" => "dark",
            "displayMode" => "remaining",
            "compact" => true,
            "autoFit" => true,
            "mascot" => true,
            "mascotCharacter" => DEFAULT_MASCOT_CHARACTER,
            "mascotPalette" => DEFAULT_MASCOT_PALETTE,
            "mascotEnergy" => DEFAULT_MASCOT_ENERGY,
            "showSecondarySections" => false,
            "showAntigravityClaudeGpt" => true,
            "providerTints" => true,
            "perfectRate" => true,
            "subscriptionDue" => true,
            "autoCheckUpdates" => true,
            "alertThreshold" => 0i64,
            "opacity" => 1.0f64,
            "pollSeconds" => 45i64,
            "launchAtLogin" => true,
            "providerOrder" => Json::array(),
            "accountOrder" => Json::object(),
            "accountLayout" => Json::object(),
            "bounds" => Json::Null,
        },
        "providers" => providers,
        "acp" => json_obj! {
            "enabledAgents" => Json::object(),
            "tints" => Json::object(),
        },
        "accountSubscriptions" => Json::object(),
    }
}

fn json_truthy(val: &Json) -> bool {
    match val {
        Json::Null => false,
        Json::Bool(b) => *b,
        Json::Num(n) => *n != 0.0 && n.is_finite(),
        Json::Str(s) => !s.is_empty(),
        Json::Arr(_) | Json::Obj(_) => true,
    }
}

fn json_to_nonzero_f64(val: &Json) -> Option<f64> {
    match val {
        Json::Num(n) if n.is_finite() && *n != 0.0 => Some(*n),
        Json::Str(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                trimmed
                    .parse::<f64>()
                    .ok()
                    .filter(|n| n.is_finite() && *n != 0.0)
            }
        }
        Json::Bool(true) => Some(1.0),
        _ => None,
    }
}

pub fn sanitize_hex_color(value: &Json, fallback: Option<&str>) -> Option<String> {
    if let Json::Str(s) = value {
        if s.is_empty() {
            return Some(String::new());
        }
        let trimmed = s.trim();
        let bytes = trimmed.as_bytes();
        if bytes.len() == 7
            && bytes[0] == b'#'
            && bytes[1..].iter().all(|b| b.is_ascii_hexdigit())
        {
            return Some(trimmed.to_ascii_uppercase());
        }
    }
    fallback.map(|f| f.to_string())
}

pub fn sanitize_subscription_config(raw: &Json) -> Json {
    if !raw.is_object() {
        return Json::Null;
    }
    let cycle = match raw.get_str("cycle") {
        Some("monthly") => "monthly",
        Some("yearly") => "yearly",
        Some("once") => "once",
        _ => "monthly",
    };
    let field = if cycle != "once"
        && raw
            .get_str("purchaseDate")
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
    {
        "purchaseDate"
    } else {
        "dueDate"
    };
    let Some(date_raw) = raw.get_str(field) else {
        return Json::Null;
    };
    let date = date_raw.trim();
    if parse_ymd_strict(date).is_none() {
        return Json::Null;
    }
    let auto_renew = if cycle == "once" {
        false
    } else {
        raw.get("autoRenew") != Some(&Json::Bool(false))
    };
    json_obj! {
        field => date,
        "cycle" => cycle,
        "autoRenew" => auto_renew,
    }
}

pub fn merge_config(raw: Option<&Json>) -> Json {
    let empty = Json::object();
    let src = match raw {
        Some(v) if v.is_object() => v,
        _ => &empty,
    };
    let src_ui = match src.get("ui") {
        Some(v) if v.is_object() => v,
        _ => &empty,
    };

    let pinned = match src_ui.get("pinned") {
        Some(v) => json_truthy(v),
        None => true,
    };
    let theme = if src_ui.get_str("theme") == Some("light") {
        "light"
    } else {
        "dark"
    };
    let display_mode = if src_ui.get_str("displayMode") == Some("used") {
        "used"
    } else {
        "remaining"
    };
    let compact = src_ui.get("compact") != Some(&Json::Bool(false));
    let auto_fit = src_ui.get("autoFit") != Some(&Json::Bool(false));
    let mascot = src_ui.get("mascot") != Some(&Json::Bool(false));
    let mascot_character = sanitize_mascot_character(src_ui.get_str("mascotCharacter"));
    let mascot_palette = sanitize_mascot_palette(src_ui.get_str("mascotPalette"));
    let mascot_energy = sanitize_mascot_energy(src_ui.get_str("mascotEnergy"));
    let show_secondary_sections = match src_ui.get("showSecondarySections") {
        Some(v) => json_truthy(v),
        None => false,
    };
    let show_ag_claude_gpt = src_ui.get("showAntigravityClaudeGpt") != Some(&Json::Bool(false));
    let provider_tints = src_ui.get("providerTints") != Some(&Json::Bool(false));
    let perfect_rate = src_ui.get("perfectRate") != Some(&Json::Bool(false));
    let subscription_due = src_ui.get("subscriptionDue") != Some(&Json::Bool(false));
    let auto_check_updates = src_ui.get("autoCheckUpdates") != Some(&Json::Bool(false));

    // Strict check: only numeric 10, 20, or 30 are accepted (never booleans, strings, or other numbers).
    let alert_threshold: i64 = match src_ui.get("alertThreshold") {
        Some(Json::Num(n)) if *n == 10.0 => 10,
        Some(Json::Num(n)) if *n == 20.0 => 20,
        Some(Json::Num(n)) if *n == 30.0 => 30,
        _ => 0,
    };

    let launch_at_login = match src_ui.get("launchAtLogin") {
        Some(v) => json_truthy(v),
        None => true,
    };
    let opacity = src_ui
        .get("opacity")
        .and_then(json_to_nonzero_f64)
        .unwrap_or(1.0)
        .clamp(0.2, 1.0);
    let poll_seconds = src_ui
        .get("pollSeconds")
        .and_then(json_to_nonzero_f64)
        .unwrap_or(45.0)
        .clamp(15.0, 600.0);

    let mut provider_order = Vec::new();
    if let Some(arr) = src_ui.get("providerOrder").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(s) = item.as_str() {
                if !s.trim().is_empty() {
                    provider_order.push(Json::Str(s.to_string()));
                }
            }
        }
    }

    let mut clean_acct_order = Json::object();
    if let Some(entries) = src_ui.get("accountOrder").and_then(|v| v.as_object()) {
        for (k, arr_val) in entries {
            if let Some(arr) = arr_val.as_array() {
                let filtered: Vec<Json> = arr
                    .iter()
                    .filter_map(|x| x.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| Json::Str(s.to_string()))
                    .collect();
                clean_acct_order.set(k.clone(), Json::Arr(filtered));
            }
        }
    }

    let mut clean_acct_layout = Json::object();
    if let Some(entries) = src_ui.get("accountLayout").and_then(|v| v.as_object()) {
        for (k, v) in entries {
            if let Some(s) = v.as_str() {
                if s == "grid" || s == "stack" {
                    clean_acct_layout.set(k.clone(), Json::Str(s.to_string()));
                }
            }
        }
    }

    let mut clean_provider_labels = Json::object();
    if let Some(entries) = src_ui.get("providerLabels").and_then(|v| v.as_object()) {
        for (k, v) in entries {
            if !k.trim().is_empty() {
                if let Some(s) = v.as_str() {
                    let cleaned: String = s.trim().chars().take(48).collect();
                    if !cleaned.is_empty() {
                        clean_provider_labels.set(k.clone(), Json::Str(cleaned));
                    }
                }
            }
        }
    }

    let bounds = match src_ui.get("bounds") {
        Some(b) if !b.is_null() => b.clone(),
        _ => Json::Null,
    };

    let ui = json_obj! {
        "pinned" => pinned,
        "theme" => theme,
        "displayMode" => display_mode,
        "compact" => compact,
        "autoFit" => auto_fit,
        "mascot" => mascot,
        "mascotCharacter" => mascot_character,
        "mascotPalette" => mascot_palette,
        "mascotEnergy" => mascot_energy,
        "showSecondarySections" => show_secondary_sections,
        "showAntigravityClaudeGpt" => show_ag_claude_gpt,
        "providerTints" => provider_tints,
        "perfectRate" => perfect_rate,
        "subscriptionDue" => subscription_due,
        "autoCheckUpdates" => auto_check_updates,
        "dismissedAdvice" => ui_list(src_ui, "dismissedAdvice"),
        "hiddenAccounts" => ui_list(src_ui, "hiddenAccounts"),
        "removedProviders" => ui_list(src_ui, "removedProviders"),
        "removedAgents" => ui_list(src_ui, "removedAgents"),
        "dismissedUpdate" => src_ui.get_str("dismissedUpdate")
            .filter(|v| v.len() <= 64).unwrap_or(""),
        "feedbackInvited" => src_ui.get_bool("feedbackInvited").unwrap_or(false),
        "alertThreshold" => alert_threshold,
        "opacity" => opacity,
        "pollSeconds" => poll_seconds,
        "launchAtLogin" => launch_at_login,
        "providerOrder" => Json::Arr(provider_order),
        "providerLabels" => clean_provider_labels,
        "accountOrder" => clean_acct_order,
        "accountLayout" => clean_acct_layout,
        "bounds" => bounds,
    };

    let src_providers = src.get("providers").filter(|v| v.is_object());
    let mut providers = Json::object();
    for &(id, def_tint) in DEFAULT_PROVIDER_TINTS {
        let incoming = src_providers
            .and_then(|p| p.get(id))
            .filter(|v| v.is_object());

        let mut merged = json_obj! {
            "enabled" => true,
            "tint" => def_tint,
            "subscription" => Json::Null,
        };

        if let Some(inc) = incoming {
            if let Some(entries) = inc.as_object() {
                for (k, v) in entries {
                    merged.set(k.clone(), v.clone());
                }
            }
            if inc.has_key("enabled") {
                let enabled_val = inc.get("enabled").map(json_truthy).unwrap_or(true);
                merged.set("enabled", Json::Bool(enabled_val));
            }
            if let Some(raw_tint) = inc.get("tint") {
                let cleaned_tint = sanitize_hex_color(raw_tint, Some(def_tint))
                    .unwrap_or_else(|| def_tint.to_string());
                merged.set("tint", Json::Str(cleaned_tint));
            } else {
                merged.set("tint", Json::Str(def_tint.to_string()));
            }
            if let Some(raw_sub) = inc.get("subscription") {
                merged.set("subscription", sanitize_subscription_config(raw_sub));
            } else {
                merged.set("subscription", Json::Null);
            }
        }

        providers.set(id, merged);
    }

    let raw_acp = src.get("acp").filter(|v| v.is_object());
    let mut enabled_agents = Json::object();
    if let Some(entries) = raw_acp
        .and_then(|a| a.get("enabledAgents"))
        .and_then(|v| v.as_object())
    {
        for (k, v) in entries {
            enabled_agents.set(k.clone(), Json::Bool(json_truthy(v)));
        }
    }

    let mut acp_tints = Json::object();
    if let Some(entries) = raw_acp
        .and_then(|a| a.get("tints"))
        .and_then(|v| v.as_object())
    {
        for (k, v) in entries {
            let cleaned = sanitize_hex_color(v, Some("")).unwrap_or_default();
            acp_tints.set(k.clone(), Json::Str(cleaned));
        }
    }

    let mut account_subscriptions = Json::object();
    if let Some(entries) = src
        .get("accountSubscriptions")
        .and_then(|v| v.as_object())
    {
        for (k, v) in entries {
            let cleaned = sanitize_subscription_config(v);
            if !cleaned.is_null() {
                account_subscriptions.set(k.clone(), cleaned);
            }
        }
    }

    json_obj! {
        "ui" => ui,
        "providers" => providers,
        "acp" => json_obj! {
            "enabledAgents" => enabled_agents,
            "tints" => acp_tints,
        },
        "accountSubscriptions" => account_subscriptions,
    }
}

pub fn load_config(path: Option<&Path>) -> Json {
    let default_path;
    let target = match path {
        Some(p) => p,
        None => {
            default_path = default_config_path();
            default_path.as_path()
        }
    };
    let stat_key = stat_config_file(target);
    if let Ok(guard) = config_cache().read() {
        if let Some((cached_stat, cached_json)) = guard.get(target) {
            if *cached_stat == stat_key {
                return cached_json.clone();
            }
        }
    }
    let raw = if stat_key.is_some() {
        read_json_safe(target)
    } else {
        None
    };
    let merged = merge_config(raw.as_ref());
    if let Ok(mut guard) = config_cache().write() {
        if guard.len() > 32 {
            guard.clear();
        }
        guard.insert(target.to_path_buf(), (stat_key, merged.clone()));
    }
    merged
}

pub fn save_config(cfg: &Json, path: Option<&Path>) -> Json {
    let default_path;
    let target = match path {
        Some(p) => p,
        None => {
            default_path = default_config_path();
            default_path.as_path()
        }
    };
    let merged = merge_config(Some(cfg));
    write_json_safe(target, &merged);
    let stat_key = stat_config_file(target);
    if let Ok(mut guard) = config_cache().write() {
        if guard.len() > 32 {
            guard.clear();
        }
        guard.insert(target.to_path_buf(), (stat_key, merged.clone()));
    }
    merged
}

fn ui_list(ui: &Json, key: &str) -> Json {
    Json::Arr(ui.get(key).and_then(Json::as_array).into_iter().flatten()
        .filter_map(Json::as_str)
        .filter(|id| !id.is_empty() && id.len() <= 512)
        .take(512).map(|id| Json::Str(id.to_owned())).collect())
}

fn merge_obj_shallow(base: &Json, patch: Option<&Json>) -> Json {
    let mut out = if base.is_object() {
        base.clone()
    } else {
        Json::object()
    };
    if let Some(entries) = patch.and_then(|p| p.as_object()) {
        for (k, v) in entries {
            out.set(k.clone(), v.clone());
        }
    }
    out
}

pub fn update_config(patch: &Json, path: Option<&Path>) -> Json {
    let current = load_config(path);

    let cur_ui = current.get("ui").cloned().unwrap_or_else(Json::object);
    let patch_ui = patch.get("ui").filter(|v| v.is_object());
    let mut next_ui = merge_obj_shallow(&cur_ui, patch_ui);

    let cur_acct_order = cur_ui
        .get("accountOrder")
        .cloned()
        .unwrap_or_else(Json::object);
    let patch_acct_order = patch_ui
        .and_then(|u| u.get("accountOrder"))
        .filter(|v| v.is_object());
    next_ui.set(
        "accountOrder",
        merge_obj_shallow(&cur_acct_order, patch_acct_order),
    );

    let cur_acct_layout = cur_ui
        .get("accountLayout")
        .cloned()
        .unwrap_or_else(Json::object);
    let patch_acct_layout = patch_ui
        .and_then(|u| u.get("accountLayout"))
        .filter(|v| v.is_object());
    next_ui.set(
        "accountLayout",
        merge_obj_shallow(&cur_acct_layout, patch_acct_layout),
    );

    let cur_prov_labels = cur_ui
        .get("providerLabels")
        .cloned()
        .unwrap_or_else(Json::object);
    let patch_prov_labels = patch_ui
        .and_then(|u| u.get("providerLabels"))
        .filter(|v| v.is_object());
    next_ui.set(
        "providerLabels",
        merge_obj_shallow(&cur_prov_labels, patch_prov_labels),
    );

    let mut next_providers = current
        .get("providers")
        .cloned()
        .unwrap_or_else(Json::object);
    if let Some(entries) = patch.get("providers").and_then(|v| v.as_object()) {
        for (k, v) in entries {
            let existing = next_providers
                .get(k)
                .cloned()
                .unwrap_or_else(Json::object);
            let merged_prov = merge_obj_shallow(&existing, Some(v));
            next_providers.set(k.clone(), merged_prov);
        }
    }

    let cur_acp = current.get("acp").cloned().unwrap_or_else(Json::object);
    let patch_acp = patch.get("acp").filter(|v| v.is_object());
    let next_enabled_agents = merge_obj_shallow(
        &cur_acp
            .get("enabledAgents")
            .cloned()
            .unwrap_or_else(Json::object),
        patch_acp.and_then(|a| a.get("enabledAgents")),
    );
    let next_acp_tints = merge_obj_shallow(
        &cur_acp.get("tints").cloned().unwrap_or_else(Json::object),
        patch_acp.and_then(|a| a.get("tints")),
    );

    let mut next_acct_subs = current
        .get("accountSubscriptions")
        .cloned()
        .unwrap_or_else(Json::object);
    if let Some(entries) = patch
        .get("accountSubscriptions")
        .and_then(|v| v.as_object())
    {
        for (k, v) in entries {
            if v.is_null() {
                next_acct_subs.remove(k);
            } else {
                next_acct_subs.set(k.clone(), v.clone());
            }
        }
    }

    let next = json_obj! {
        "ui" => next_ui,
        "providers" => next_providers,
        "acp" => json_obj! {
            "enabledAgents" => next_enabled_agents,
            "tints" => next_acp_tints,
        },
        "accountSubscriptions" => next_acct_subs,
    };
    save_config(&next, path)
}

/// Strips sensitive fields (such as provider `token`) before exposing config to the renderer.
pub fn renderer_config(cfg: &Json) -> Json {
    let mut out = if cfg.is_object() {
        cfg.clone()
    } else {
        default_config()
    };
    let mut safe_providers = Json::object();
    if let Some(entries) = out.get("providers").and_then(|v| v.as_object()) {
        for (id, p) in entries {
            let enabled = p.get_bool("enabled").unwrap_or(true);
            let tint = p.get("tint").cloned().unwrap_or_else(|| Json::Str(String::new()));
            let subscription = p.get("subscription").cloned().unwrap_or(Json::Null);
            safe_providers.set(
                id.clone(),
                json_obj! {
                    "enabled" => enabled,
                    "tint" => tint,
                    "subscription" => subscription,
                },
            );
        }
    }
    out.set("providers", safe_providers);
    out
}

pub fn ui_pinned(cfg: &Json) -> bool {
    cfg.get("ui")
        .and_then(|u| u.get_bool("pinned"))
        .unwrap_or(true)
}

pub fn ui_theme(cfg: &Json) -> &'static str {
    if cfg.get("ui").and_then(|u| u.get_str("theme")) == Some("light") {
        "light"
    } else {
        "dark"
    }
}

pub fn ui_opacity(cfg: &Json) -> f64 {
    cfg.get("ui")
        .and_then(|u| u.get_f64("opacity"))
        .unwrap_or(1.0)
        .clamp(0.2, 1.0)
}

pub fn ui_poll_seconds(cfg: &Json) -> u64 {
    cfg.get("ui")
        .and_then(|u| u.get_f64("pollSeconds"))
        .map(|v| v.clamp(15.0, 600.0).round() as u64)
        .unwrap_or(45)
}

pub fn ui_alert_threshold(cfg: &Json) -> i64 {
    match cfg.get("ui").and_then(|u| u.get("alertThreshold")) {
        Some(Json::Num(n)) if *n == 10.0 => 10,
        Some(Json::Num(n)) if *n == 20.0 => 20,
        Some(Json::Num(n)) if *n == 30.0 => 30,
        _ => 0,
    }
}

pub fn ui_auto_fit(cfg: &Json) -> bool {
    cfg.get("ui")
        .and_then(|u| u.get_bool("autoFit"))
        .unwrap_or(true)
}

pub fn ui_mascot(cfg: &Json) -> bool {
    cfg.get("ui")
        .and_then(|u| u.get_bool("mascot"))
        .unwrap_or(true)
}

pub fn ui_mascot_character(cfg: &Json) -> &'static str {
    sanitize_mascot_character(cfg.get("ui").and_then(|u| u.get_str("mascotCharacter")))
}

pub fn ui_mascot_palette(cfg: &Json) -> &'static str {
    sanitize_mascot_palette(cfg.get("ui").and_then(|u| u.get_str("mascotPalette")))
}

pub fn ui_mascot_energy(cfg: &Json) -> &'static str {
    sanitize_mascot_energy(cfg.get("ui").and_then(|u| u.get_str("mascotEnergy")))
}

pub fn ui_auto_check_updates(cfg: &Json) -> bool {
    cfg.get("ui")
        .and_then(|u| u.get_bool("autoCheckUpdates"))
        .unwrap_or(true)
}

pub fn ui_launch_at_login(cfg: &Json) -> bool {
    cfg.get("ui")
        .and_then(|u| u.get_bool("launchAtLogin"))
        .unwrap_or(true)
}

pub fn ui_show_antigravity_claude_gpt(cfg: &Json) -> bool {
    cfg.get("ui")
        .and_then(|u| u.get_bool("showAntigravityClaudeGpt"))
        .unwrap_or(true)
}

pub fn provider_enabled(cfg: &Json, id: &str) -> bool {
    if let Some(acp_id) = id.strip_prefix("acp:") {
        return cfg
            .get("acp")
            .and_then(|a| a.get("enabledAgents"))
            .and_then(|m| m.get_bool(acp_id))
            .unwrap_or(false);
    }
    cfg.get("providers")
        .and_then(|p| p.get(id))
        .and_then(|v| v.get("enabled"))
        != Some(&Json::Bool(false))
}

pub fn provider_token(cfg: &Json, id: &str) -> Option<String> {
    cfg.get("providers")
        .and_then(|p| p.get(id))
        .and_then(|v| v.get_str("token"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(prefix: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "{}_{}_{}",
            prefix,
            std::process::id(),
            seq
        ));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn startup_defaults_respect_explicit_opt_outs() {
        let defaults = merge_config(None);
        assert!(ui_launch_at_login(&defaults));
        assert!(ui_auto_check_updates(&defaults));
        assert!(ui_mascot(&defaults));
        assert_eq!(ui_mascot_character(&defaults), "pip");
        assert_eq!(ui_mascot_palette(&defaults), "chameleon");
        assert_eq!(ui_mascot_energy(&defaults), "lively");
        let off = merge_config(Some(&json_obj! { "ui" => json_obj! {
            "launchAtLogin" => false, "autoCheckUpdates" => false, "mascot" => false
        }}));
        assert!(!ui_launch_at_login(&off));
        assert!(!ui_auto_check_updates(&off));
        assert!(!ui_mascot(&off));
    }

    #[test]
    fn mascot_customization_defaults_and_strict_whitelisting() {
        let dir = temp_dir("mascot_prefs");
        let path = dir.join("config.json");
        for (ch, pal, en) in [
            ("pip", "chameleon", "chill"),
            ("spark", "mint", "lively"),
            ("bloop", "sunset", "chaos"),
            ("tick", "gold", "lively"),
            ("swoop", "retro", "chaos"),
        ] {
            let cfg = merge_config(Some(&json_obj! { "ui" => json_obj! {
                "mascotCharacter" => ch,
                "mascotPalette" => pal,
                "mascotEnergy" => en,
            }}));
            assert_eq!(ui_mascot_character(&cfg), ch);
            assert_eq!(ui_mascot_palette(&cfg), pal);
            assert_eq!(ui_mascot_energy(&cfg), en);
        }
        let bad = merge_config(Some(&json_obj! { "ui" => json_obj! {
            "mascotCharacter" => "PIP",
            "mascotPalette" => Json::Num(2.0),
            "mascotEnergy" => Json::Bool(true),
        }}));
        assert_eq!(ui_mascot_character(&bad), "pip");
        assert_eq!(ui_mascot_palette(&bad), "chameleon");
        assert_eq!(ui_mascot_energy(&bad), "lively");

        update_config(&json_obj! { "ui" => json_obj! {
            "mascotCharacter" => "swoop",
            "mascotPalette" => "sunset",
            "mascotEnergy" => "chaos",
        }}, Some(&path));
        update_config(&json_obj! { "ui" => json_obj! { "mascot" => false }}, Some(&path));
        let loaded = renderer_config(&load_config(Some(&path)));
        assert!(!ui_mascot(&loaded));
        assert_eq!(ui_mascot_character(&loaded), "swoop");
        assert_eq!(ui_mascot_palette(&loaded), "sunset");
        assert_eq!(ui_mascot_energy(&loaded), "chaos");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn notice_preferences_survive_reload_and_unrelated_changes() {
        let dir = temp_dir("notice_prefs");
        let path = dir.join("config.json");
        update_config(&json_obj! { "ui" => json_obj! {
            "dismissedAdvice" => vec![Json::from("claude")],
            "removedProviders" => vec![Json::from("cursor")],
            "removedAgents" => vec![Json::from("test-agent")],
            "hiddenAccounts" => vec![Json::from("codex:work")],
            "dismissedUpdate" => "1.5.8",
            "feedbackInvited" => true,
        }}, Some(&path));
        update_config(&json_obj! { "ui" => json_obj! { "pinned" => true }}, Some(&path));
        let config = renderer_config(&load_config(Some(&path)));
        let ui = config.get("ui").unwrap();
        assert_eq!(ui.get_str("dismissedUpdate"), Some("1.5.8"));
        assert_eq!(ui.get_bool("feedbackInvited"), Some(true));
        for (key, expected) in [("removedProviders", "cursor"), ("removedAgents", "test-agent"),
                                ("hiddenAccounts", "codex:work")] {
            assert_eq!(ui.get(key).unwrap().as_array().unwrap()[0].as_str(), Some(expected));
        }
        assert_eq!(ui.get("dismissedAdvice").unwrap().as_array().unwrap()[0].as_str(), Some("claude"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn alert_threshold_opt_in_and_strict_values() {
        assert_eq!(ui_alert_threshold(&merge_config(None)), 0);
        for bad in [
            Json::Bool(true),
            Json::Str("10".to_string()),
            Json::Num(-1.0),
            Json::Num(100.0),
        ] {
            let cfg = merge_config(Some(&json_obj! {
                "ui" => json_obj! { "alertThreshold" => bad }
            }));
            assert_eq!(ui_alert_threshold(&cfg), 0);
        }
        for good in [10i64, 20, 30] {
            let cfg = merge_config(Some(&json_obj! {
                "ui" => json_obj! { "alertThreshold" => good }
            }));
            assert_eq!(ui_alert_threshold(&cfg), good);
        }
    }

    #[test]
    fn config_updates_tints_toggles_and_subscriptions() {
        let dir = temp_dir("uw_cfg_test");
        let cfg_path = dir.join("config.json");

        let def = load_config(Some(&cfg_path));
        assert_eq!(
            def.get("ui").and_then(|u| u.get_str("displayMode")),
            Some("remaining")
        );
        assert_eq!(
            def.get("ui").and_then(|u| u.get_bool("perfectRate")),
            Some(true)
        );
        assert_eq!(ui_auto_check_updates(&def), true);
        assert_eq!(
            def.get("ui").and_then(|u| u.get_bool("subscriptionDue")),
            Some(true)
        );
        assert!(def
            .get("providers")
            .and_then(|p| p.get("antigravity"))
            .and_then(|a| a.get("subscription"))
            .unwrap()
            .is_null());

        let updated = update_config(
            &json_obj! {
                "ui" => json_obj! {
                    "displayMode" => "used",
                    "theme" => "light",
                    "pinned" => false,
                    "providerTints" => true,
                    "autoCheckUpdates" => false,
                    "subscriptionDue" => false,
                },
                "providers" => json_obj! {
                    "codex" => json_obj! { "tint" => "#4ade80", "token" => "secret-tok" },
                    "claude" => json_obj! {
                        "tint" => "invalid-css",
                        "subscription" => json_obj! {
                            "dueDate" => "2026-02-31",
                            "cycle" => "monthly",
                            "autoRenew" => true,
                        },
                    },
                    "copilot" => json_obj! { "tint" => "" },
                    "antigravity" => json_obj! {
                        "subscription" => json_obj! {
                            "dueDate" => "2026-12-20",
                            "cycle" => "monthly",
                            "autoRenew" => true,
                        },
                    },
                },
            },
            Some(&cfg_path),
        );

        assert_eq!(
            updated.get("ui").and_then(|u| u.get_str("displayMode")),
            Some("used")
        );
        assert_eq!(ui_theme(&updated), "light");
        assert_eq!(ui_pinned(&updated), false);
        assert_eq!(ui_auto_check_updates(&updated), false);
        assert_eq!(
            updated
                .get("providers")
                .and_then(|p| p.get("codex"))
                .and_then(|c| c.get_str("tint")),
            Some("#4ADE80")
        );
        assert_eq!(
            updated
                .get("providers")
                .and_then(|p| p.get("claude"))
                .and_then(|c| c.get_str("tint")),
            Some("#E08B67")
        );
        assert_eq!(
            updated
                .get("providers")
                .and_then(|p| p.get("copilot"))
                .and_then(|c| c.get_str("tint")),
            Some("")
        );
        assert_eq!(provider_token(&updated, "codex").as_deref(), Some("secret-tok"));
        assert!(updated
            .get("providers")
            .and_then(|p| p.get("claude"))
            .and_then(|c| c.get("subscription"))
            .unwrap()
            .is_null());
        assert_eq!(
            updated
                .get("providers")
                .and_then(|p| p.get("antigravity"))
                .and_then(|a| a.get("subscription"))
                .and_then(|s| s.get_str("dueDate")),
            Some("2026-12-20")
        );

        // renderer_config must strip provider tokens
        let safe = renderer_config(&updated);
        assert!(provider_token(&safe, "codex").is_none());
        assert_eq!(
            safe.get("providers")
                .and_then(|p| p.get("codex"))
                .and_then(|c| c.get_str("tint")),
            Some("#4ADE80")
        );

        let toggled = update_config(
            &json_obj! { "ui" => json_obj! { "perfectRate" => false } },
            Some(&cfg_path),
        );
        assert_eq!(
            toggled.get("ui").and_then(|u| u.get_bool("perfectRate")),
            Some(false)
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn account_subscriptions_null_removes_entry() {
        let dir = temp_dir("uw_cfg_acct_sub");
        let cfg_path = dir.join("config.json");

        let saved = update_config(
            &json_obj! {
                "accountSubscriptions" => json_obj! {
                    "codex:acct-2" => json_obj! {
                        "dueDate" => "2026-12-28",
                        "cycle" => "monthly",
                        "autoRenew" => false,
                    }
                }
            },
            Some(&cfg_path),
        );
        assert_eq!(
            saved
                .get("accountSubscriptions")
                .and_then(|m| m.get("codex:acct-2"))
                .and_then(|s| s.get_str("dueDate")),
            Some("2026-12-28")
        );

        let cleared = update_config(
            &json_obj! {
                "accountSubscriptions" => json_obj! {
                    "codex:acct-2" => Json::Null
                }
            },
            Some(&cfg_path),
        );
        assert!(cleared
            .get("accountSubscriptions")
            .and_then(|m| m.get("codex:acct-2"))
            .is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
