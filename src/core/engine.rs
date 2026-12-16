use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::core::account_registry::{AccountRegistry, DpapiTokenStorage, TokenStorage};
use crate::core::acp_registry::AcpRegistry;
use crate::core::activity_tracker::ActivityTracker;
use crate::core::config::{
    default_cache_dir, default_config_path, load_config, provider_enabled, provider_token,
    ui_show_antigravity_claude_gpt,
};
use crate::core::icon_cache::IconCache;
use crate::core::providers::antigravity::{AntigravityFetchOpts, AntigravityProvider};
use crate::core::providers::claude::ClaudeProvider;
use crate::core::providers::codex::CodexProvider;
use crate::core::providers::copilot::CopilotProvider;
use crate::core::providers::cursor::CursorProvider;
use crate::core::rate_tracker::RateTracker;
use crate::core::reset_coordinator::ResetCreditCoordinator;
use crate::core::subscription::annotate_provider_subscriptions;
use crate::json::Json;
use crate::json_obj;
use crate::time::now_ms;

pub const TRANSIENT_GRACE_MS: i64 = 5 * 60 * 1000;

#[derive(Clone, Debug, Default)]
pub struct PollOpts {
    pub force: bool,
    pub refresh_antigravity: bool,
}

struct LastGoodEntry {
    at: i64,
    list: Vec<Json>,
}

pub struct QuotaEngine {
    pub config_path: PathBuf,
    pub cache_dir: PathBuf,
    pub home_dir: Option<PathBuf>,
    pub icon_cache: Mutex<IconCache>,
    pub acp: AcpRegistry,
    pub reset_coordinator: ResetCreditCoordinator,
    pub rate_tracker: Mutex<RateTracker>,
    pub activity_tracker: Mutex<ActivityTracker>,
    pub account_registry: Mutex<AccountRegistry>,
    last_good: Mutex<HashMap<String, LastGoodEntry>>,
    api_subscriptions: Mutex<HashMap<String, Json>>,
    poll_lock: Mutex<()>,
}

fn remove_legacy_desktop_cache(cache: &std::path::Path) {
    if cache.file_name().is_some() && !cache.is_symlink() {
        let _ = std::fs::remove_file(cache.join("claude_desktop_token.json"));
    }
}

#[test]
fn remove_only_legacy_token_cache() {
    let dir = std::env::temp_dir().join(format!("uw-legacy-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let old = dir.join("claude_desktop_token.json");
    let keep = dir.join("accounts_registry.json");
    std::fs::write(&old, b"fake").unwrap();
    std::fs::write(&keep, b"keep").unwrap();
    remove_legacy_desktop_cache(&dir);
    remove_legacy_desktop_cache(&dir);
    assert!(!old.exists());
    assert_eq!(std::fs::read(&keep).unwrap(), b"keep");
    std::fs::remove_file(keep).unwrap();
    std::fs::remove_dir(dir).unwrap();
}

impl QuotaEngine {
    pub fn new(use_dpapi: bool) -> Self {
        let storage: Option<Box<dyn TokenStorage>> = if use_dpapi {
            Some(Box::new(DpapiTokenStorage))
        } else {
            None
        };
        let cache = default_cache_dir();
        // Retire the old app-owned plaintext cache even when Claude is disabled.
        remove_legacy_desktop_cache(&cache);
        Self::with_paths(default_config_path(), cache, None, storage)
    }

    pub fn with_paths(
        config_path: PathBuf,
        cache_dir: PathBuf,
        home_dir: Option<PathBuf>,
        storage: Option<Box<dyn TokenStorage>>,
    ) -> Self {
        Self {
            config_path,
            icon_cache: Mutex::new(IconCache::new(cache_dir.clone())),
            acp: AcpRegistry::new(cache_dir.clone()),
            reset_coordinator: ResetCreditCoordinator::new(),
            rate_tracker: Mutex::new(RateTracker::new(cache_dir.clone())),
            activity_tracker: Mutex::new(ActivityTracker::new(home_dir.clone())),
            account_registry: Mutex::new(AccountRegistry::new(cache_dir.clone(), storage)),
            cache_dir,
            home_dir,
            last_good: Mutex::new(HashMap::new()),
            api_subscriptions: Mutex::new(HashMap::new()),
            poll_lock: Mutex::new(()),
        }
    }

    pub fn get_config(&self) -> Json {
        load_config(Some(&self.config_path))
    }

    pub fn reapply_subscriptions(&self, snapshot: &mut Json, cfg: Option<&Json>, now: i64) {
        let owned_cfg;
        let effective_cfg = match cfg {
            Some(c) => c,
            None => {
                owned_cfg = self.get_config();
                &owned_cfg
            }
        };
        let api_subs = self.api_subscriptions.lock().unwrap();
        if let Some(providers) = snapshot.get_mut("providers").and_then(|v| v.as_array_mut()) {
            for prov in providers.iter_mut() {
                let id = match prov.get_str("id") {
                    Some(s) if !s.is_empty() => s.to_string(),
                    _ => continue,
                };
                if let Some(sub) = api_subs.get(&id) {
                    prov.set("subscription", sub.clone());
                } else if prov
                    .get("subscription")
                    .and_then(|s| s.get_str("source"))
                    == Some("manual")
                {
                    prov.set("subscription", Json::Null);
                }
            }
            drop(api_subs);
            annotate_provider_subscriptions(providers, effective_cfg, now);
        }
    }

    pub fn poll_activity(&self, provider_ids: Option<&[String]>, now: i64) -> Json {
        let ids: Vec<String> = match provider_ids {
            Some(list) if !list.is_empty() => list.to_vec(),
            _ => {
                let cfg = self.get_config();
                let mut out = Vec::new();
                for p in ["antigravity", "claude", "codex", "copilot", "cursor"] {
                    if provider_enabled(&cfg, p) {
                        out.push(p.to_string());
                    }
                }
                if let Some(enabled_acp) = cfg
                    .get("acp")
                    .and_then(|a| a.get("enabledAgents"))
                    .and_then(|e| e.as_object())
                {
                    for (acp_id, val) in enabled_acp {
                        if val.as_bool() == Some(true) {
                            out.push(format!("acp:{}", acp_id));
                        }
                    }
                }
                out
            }
        };
        let mut tracker = self.activity_tracker.lock().unwrap();
        tracker.poll(&ids, now)
    }

    pub fn discover_acp(&self, force: bool) -> Json {
        let mut icons = self.icon_cache.lock().unwrap();
        self.acp.discover(force, &mut icons)
    }

    pub fn probe_acp_agent(&self, agent_id: &str) -> Json {
        self.acp.probe_agent(agent_id)
    }

    pub fn get_acp_discovery(&self) -> Option<Json> {
        self.acp.get_cached_discovery()
    }

    pub fn claim_reset(
        &self,
        provider_id: &str,
        credit_id: Option<&str>,
        account_key: Option<&str>,
    ) -> Json {
        if provider_id == "codex" || provider_id.starts_with("codex:") {
            let cfg = self.get_config();
            let token = provider_token(&cfg, "codex");
            let prov = CodexProvider::new(
                self.cache_dir.clone(),
                self.home_dir.clone(),
                token,
                Vec::new(),
            );
            let coord_key = match account_key {
                Some(k) if !k.is_empty() => format!("codex:{}", k),
                _ => provider_id.to_string(),
            };
            return self.reset_coordinator.redeem(
                &coord_key,
                |idempotency_key| {
                    let mut reg = self.account_registry.lock().unwrap();
                    prov.claim_reset_credit(&mut reg, credit_id, account_key, idempotency_key)
                },
                |res| {
                    res.get_i64("status")
                        .map(|s| (400..500).contains(&s))
                        .unwrap_or(false)
                },
            );
        }
        json_obj! {
            "ok" => false,
            "error" => "Direct claiming is not available for this provider yet.",
        }
    }

    pub fn dismiss_account(&self, provider_type: &str, account_key: &str) -> bool {
        let ok = {
            let mut reg = self.account_registry.lock().unwrap();
            reg.dismiss(provider_type, account_key)
        };
        if !ok {
            return false;
        }
        let mut lg = self.last_good.lock().unwrap();
        if let Some(entry) = lg.get_mut(provider_type) {
            entry
                .list
                .retain(|p| p.get_str("accountKey") != Some(account_key));
        }
        true
    }

    pub fn restore_account(&self, provider_type: &str, account_key: &str) -> bool {
        let mut reg = self.account_registry.lock().unwrap();
        reg.restore(provider_type, account_key)
    }

    pub fn rename_account(&self, provider_type: &str, account_key: &str, alias: &str) -> bool {
        let mut reg = self.account_registry.lock().unwrap();
        reg.rename(provider_type, account_key, alias)
    }

    pub fn has_registry_account(&self, provider_type: &str, account_key: &str) -> bool {
        let mut reg = self.account_registry.lock().unwrap();
        reg.get(provider_type, account_key).is_some()
    }

    pub fn get_removed_accounts(&self) -> Vec<Json> {
        let mut reg = self.account_registry.lock().unwrap();
        let mut out = Vec::new();
        for ptype in ["antigravity", "codex", "claude"] {
            for entry in reg.list_by_provider(ptype, true) {
                if entry.get_bool("dismissed") == Some(true) {
                    out.push(json_obj! {
                        "providerType" => entry.get_str("providerType").unwrap_or(ptype),
                        "accountKey" => entry.get_str("accountKey").unwrap_or(""),
                    });
                }
            }
        }
        out
    }

    pub fn get_known_accounts(&self) -> Vec<Json> {
        let mut reg = self.account_registry.lock().unwrap();
        let mut out = Vec::new();
        for ptype in ["antigravity", "codex", "claude"] {
            for entry in reg.list_by_provider(ptype, false) {
                let last_live = entry
                    .get_i64("lastLiveAt")
                    .filter(|&v| v > 0)
                    .or_else(|| entry.get_i64("lastSeenAt"))
                    .unwrap_or(0);
                out.push(json_obj! {
                    "providerType" => entry.get_str("providerType").unwrap_or(ptype),
                    "accountKey" => entry.get_str("accountKey").unwrap_or(""),
                    "email" => entry.get("email").cloned().unwrap_or(Json::Null),
                    "alias" => entry.get_str("alias").unwrap_or(""),
                    "sourceLabel" => entry.get_str("sourceLabel").unwrap_or(""),
                    "lastLiveAt" => last_live,
                    "needsReconnect" => entry.get_str("encryptedToken").is_some()
                        && entry.get_str("token").is_none(),
                });
            }
        }
        out
    }

    pub fn visible_snapshot(&self, snapshot: &Json, cfg: Option<&Json>) -> Json {
        let owned_cfg;
        let cfg = match cfg {
            Some(c) => c,
            None => {
                owned_cfg = self.get_config();
                &owned_cfg
            }
        };
        let show_ag_claude_gpt = ui_show_antigravity_claude_gpt(cfg);
        let mut reg = self.account_registry.lock().unwrap();
        let mut providers_out: Vec<Json> = Vec::new();

        if let Some(list) = snapshot.get("providers").and_then(|v| v.as_array()) {
            for card in list {
                let card_id = card.get_str("id").unwrap_or("");
                let ptype = card.get_str("providerType").unwrap_or(card_id);
                if cfg
                    .get("providers")
                    .and_then(|p| p.get(ptype))
                    .and_then(|p| p.get_bool("enabled"))
                    == Some(false)
                {
                    continue;
                }
                if let Some(acp_id) = ptype.strip_prefix("acp:") {
                    let enabled = cfg
                        .get("acp")
                        .and_then(|a| a.get("enabledAgents"))
                        .and_then(|m| m.get_bool(acp_id))
                        .unwrap_or(false);
                    if !enabled {
                        continue;
                    }
                }
                if let Some(akey) = card.get_str("accountKey") {
                    if !akey.is_empty()
                        && reg
                            .get(ptype, akey)
                            .and_then(|e| e.get_bool("dismissed"))
                            == Some(true)
                    {
                        continue;
                    }
                }
                if ptype == "antigravity" && !show_ag_claude_gpt {
                    let orig_sections = card
                        .get("sections")
                        .and_then(|v| v.as_array())
                        .map(|a| a.to_vec())
                        .unwrap_or_default();
                    let filtered: Vec<Json> = orig_sections
                        .iter()
                        .filter(|sec| !is_claude_or_gpt_section(sec))
                        .cloned()
                        .collect();
                    if filtered.is_empty() && !orig_sections.is_empty() {
                        continue;
                    }
                    let mut cloned = card.clone();
                    cloned.set("sections", Json::Arr(filtered));
                    providers_out.push(cloned);
                } else {
                    providers_out.push(card.clone());
                }
            }
        }
        drop(reg);

        let mut next = snapshot.clone();
        next.set("providers", Json::Arr(providers_out));
        next.set("accounts", Json::Arr(self.get_known_accounts()));
        next.set("removedAccounts", Json::Arr(self.get_removed_accounts()));
        next
    }

    /// Fast targeted poll for specific newly-enabled provider IDs (e.g. when the user toggles
    /// Claude on in Settings). Runs lock-free with respect to `poll_lock` and does not block on
    /// unrelated providers or `activity_tracker`.
    pub fn poll_subset(&self, provider_ids: &[String], opts: PollOpts) -> Vec<Json> {
        let now_start = now_ms();
        let _ = now_start;
        let cfg = self.get_config();
        let wanted: HashSet<&str> = provider_ids.iter().map(|s| s.as_str()).collect();

        let en_ag = wanted.contains("antigravity") && provider_enabled(&cfg, "antigravity");
        let en_claude = wanted.contains("claude") && provider_enabled(&cfg, "claude");
        let en_codex = wanted.contains("codex") && provider_enabled(&cfg, "codex");
        let en_copilot = wanted.contains("copilot") && provider_enabled(&cfg, "copilot");
        let en_cursor = wanted.contains("cursor") && provider_enabled(&cfg, "cursor");

        let tok_claude = provider_token(&cfg, "claude");
        let tok_codex = provider_token(&cfg, "codex");
        let tok_copilot = provider_token(&cfg, "copilot");
        let tok_cursor = provider_token(&cfg, "cursor");
        let codex_extra: Vec<Json> = cfg
            .get("providers")
            .and_then(|p| p.get("codex"))
            .and_then(|c| c.get("accounts"))
            .and_then(|a| a.as_array())
            .map(|a| a.to_vec())
            .unwrap_or_default();

        let cache_dir = &self.cache_dir;
        let home_dir = &self.home_dir;
        let reg_mutex = &self.account_registry;

        let snapshot_entries = if en_ag || en_claude || en_codex {
            let mut r = reg_mutex.lock().unwrap();
            r.load();
            (
                if en_ag { r.list_by_provider("antigravity", true) } else { Vec::new() },
                if en_claude { r.list_by_provider("claude", true) } else { Vec::new() },
                if en_codex { r.list_by_provider("codex", true) } else { Vec::new() },
            )
        } else {
            (Vec::new(), Vec::new(), Vec::new())
        };

        let mut ag_reg = if en_ag { Some(AccountRegistry::in_memory(&snapshot_entries.0)) } else { None };
        let mut claude_reg = if en_claude { Some(AccountRegistry::in_memory(&snapshot_entries.1)) } else { None };
        let mut codex_reg = if en_codex { Some(AccountRegistry::in_memory(&snapshot_entries.2)) } else { None };

        let mut ag_res: Vec<Json> = Vec::new();
        let mut ag_t3_profiles: HashMap<String, String> = HashMap::new();
        let mut ag_cli_account: Option<String> = None;
        let mut claude_res: Option<Json> = None;
        let mut codex_res: Vec<Json> = Vec::new();
        let mut copilot_res: Option<Json> = None;
        let mut cursor_res: Option<Json> = None;

        std::thread::scope(|s| {
            let h_ag = if en_ag {
                let r = ag_reg.as_mut().unwrap();
                let ag_opts = AntigravityFetchOpts {
                    force: opts.force,
                    refresh_antigravity: opts.refresh_antigravity,
                };
                Some(s.spawn(move || {
                    let prov = AntigravityProvider::new(cache_dir.clone(), home_dir.clone());
                    prov.fetch_all(r, &ag_opts)
                }))
            } else {
                None
            };
            let h_claude = if en_claude {
                let r = claude_reg.as_mut().unwrap();
                let tok = tok_claude.clone();
                let force = opts.force;
                Some(s.spawn(move || {
                    let prov = ClaudeProvider::new(cache_dir.clone(), home_dir.clone(), tok);
                    prov.fetch(r, force)
                }))
            } else {
                None
            };
            let h_codex = if en_codex {
                let r = codex_reg.as_mut().unwrap();
                let tok = tok_codex.clone();
                let extra = codex_extra.clone();
                let force = opts.force;
                Some(s.spawn(move || {
                    let prov = CodexProvider::new(cache_dir.clone(), home_dir.clone(), tok, extra);
                    prov.fetch_all(r, force)
                }))
            } else {
                None
            };
            let h_copilot = if en_copilot {
                let tok = tok_copilot.clone();
                let force = opts.force;
                Some(s.spawn(move || {
                    let prov = CopilotProvider::new(cache_dir.clone(), home_dir.clone(), tok);
                    prov.fetch(force)
                }))
            } else {
                None
            };
            let h_cursor = if en_cursor {
                let tok = tok_cursor.clone();
                let force = opts.force;
                Some(s.spawn(move || {
                    let prov = CursorProvider::new(cache_dir.clone(), home_dir.clone(), tok);
                    prov.fetch(force)
                }))
            } else {
                None
            };

            if let Some(h) = h_ag {
                if let Ok((cards, t3_map, cli_acct)) = h.join() {
                    ag_res = cards;
                    ag_t3_profiles = t3_map;
                    ag_cli_account = cli_acct;
                }
            }
            if let Some(h) = h_claude {
                if let Ok(c) = h.join() {
                    claude_res = c;
                }
            }
            if let Some(h) = h_codex {
                if let Ok(c) = h.join() {
                    codex_res = c;
                }
            }
            if let Some(h) = h_copilot {
                if let Ok(c) = h.join() {
                    copilot_res = c;
                }
            }
            if let Some(h) = h_cursor {
                if let Ok(c) = h.join() {
                    cursor_res = c;
                }
            }
        });

        if en_ag || en_claude || en_codex {
            let mut canonical = reg_mutex.lock().unwrap();
            for opt_reg in [ag_reg.as_mut(), claude_reg.as_mut(), codex_reg.as_mut()] {
                if let Some(r) = opt_reg {
                    for (ptype, ak, patch, ts) in r.take_dirty_upserts() {
                        canonical.upsert(&ptype, &ak, patch, ts);
                    }
                }
            }
        }
        if en_ag {
            let mut tracker = self.activity_tracker.lock().unwrap();
            tracker.set_t3_profiles(ag_t3_profiles);
            tracker.set_ag_cli_account(ag_cli_account);
        }

        let now = now_ms();
        let mut providers: Vec<Json> = Vec::new();
        let task_results: Vec<(&str, Vec<Json>)> = vec![
            ("antigravity", if en_ag { ag_res } else { Vec::new() }),
            ("claude", if en_claude { claude_res.into_iter().collect() } else { Vec::new() }),
            ("codex", if en_codex { codex_res } else { Vec::new() }),
            ("copilot", if en_copilot { copilot_res.into_iter().collect() } else { Vec::new() }),
            ("cursor", if en_cursor { cursor_res.into_iter().collect() } else { Vec::new() }),
        ];

        {
            let mut icons = self.icon_cache.lock().unwrap();
            let mut api_subs = self.api_subscriptions.lock().unwrap();
            let mut last_good = self.last_good.lock().unwrap();

            for (id, items) in task_results {
                if !wanted.contains(id) || !provider_enabled(&cfg, id) {
                    continue;
                }
                let valid: Vec<Json> = items
                    .into_iter()
                    .filter(|val| {
                        let has_sections = val
                            .get("sections")
                            .and_then(|s| s.as_array())
                            .map(|a| !a.is_empty())
                            .unwrap_or(false);
                        let st = val.get_str("status").unwrap_or("");
                        let plan = val.get_str("plan").unwrap_or("");
                        has_sections || st == "error" || st == "rate_limited" || plan == "Free"
                    })
                    .collect();

                if !valid.is_empty() {
                    let mut enriched = Vec::with_capacity(valid.len());
                    for mut val in valid {
                        let ptype = val.get_str("providerType").unwrap_or(id).to_string();
                        val.set("providerType", Json::Str(ptype.clone()));
                        val.set("iconSvg", Json::Str(icons.get_provider_icon_svg(&ptype)));
                        if let Some(card_id) = val.get_str("id") {
                            api_subs.insert(
                                card_id.to_string(),
                                val.get("subscription").cloned().unwrap_or(Json::Null),
                            );
                        }
                        enriched.push(val);
                    }
                    let has_live = enriched.iter().any(|v| {
                        v.get_str("status") == Some("live")
                            && v.get("sections")
                                .and_then(|s| s.as_array())
                                .map(|a| !a.is_empty())
                                .unwrap_or(false)
                    });
                    if has_live {
                        last_good.insert(
                            id.to_string(),
                            LastGoodEntry {
                                at: now,
                                list: enriched.clone(),
                            },
                        );
                    }
                    providers.extend(enriched);
                }
            }
        }

        if !providers.is_empty() {
            {
                let mut rt = self.rate_tracker.lock().unwrap();
                rt.annotate_providers(&mut providers, now);
            }
            let fresh_cfg = self.get_config();
            annotate_provider_subscriptions(&mut providers, &fresh_cfg, now);
            let mut reg = self.account_registry.lock().unwrap();
            providers.retain(|p| {
                let Some(ak) = p.get_str("accountKey").filter(|s| !s.is_empty()) else {
                    return true;
                };
                let pt = p.get_str("providerType").or_else(|| p.get_str("id")).unwrap_or("");
                reg.get(pt, ak).and_then(|e| e.get_bool("dismissed")) != Some(true)
            });
        }

        providers
    }

    pub fn poll(&self, opts: PollOpts) -> Json {
        let _guard = self.poll_lock.lock().unwrap();
        let started_at = now_ms();
        let cfg = self.get_config();

        let en_ag = provider_enabled(&cfg, "antigravity");
        let en_claude = provider_enabled(&cfg, "claude");
        let en_codex = provider_enabled(&cfg, "codex");
        let en_copilot = provider_enabled(&cfg, "copilot");
        let en_cursor = provider_enabled(&cfg, "cursor");

        let tok_claude = provider_token(&cfg, "claude");
        let tok_codex = provider_token(&cfg, "codex");
        let tok_copilot = provider_token(&cfg, "copilot");
        let tok_cursor = provider_token(&cfg, "cursor");

        let codex_extra: Vec<Json> = cfg
            .get("providers")
            .and_then(|p| p.get("codex"))
            .and_then(|c| c.get("accounts"))
            .and_then(|a| a.as_array())
            .map(|a| a.to_vec())
            .unwrap_or_default();

        let cache_dir = &self.cache_dir;
        let home_dir = &self.home_dir;
        let reg_mutex = &self.account_registry;

        let mut ag_res: Vec<Json> = Vec::new();
        let mut ag_t3_profiles: HashMap<String, String> = HashMap::new();
        let mut ag_cli_account: Option<String> = None;
        let mut claude_res: Option<Json> = None;
        let mut codex_res: Vec<Json> = Vec::new();
        let mut copilot_res: Option<Json> = None;
        let mut cursor_res: Option<Json> = None;

        // Run all 5 providers concurrently!
        // Antigravity/Claude/Codex each use a per-provider scratch registry clone for read/upsert
        // during concurrent network I/O, or lock reg_mutex briefly? Locking reg_mutex only when
        // reading/writing avoids blocking network I/O, and since the provider APIs accept `&mut AccountRegistry`,
        // we construct read-synchronized copies with `with_file_path`? Wait: if we share the real
        // `accounts_registry.json`, concurrent saves would race. Instead, run Copilot & Cursor
        // completely lock-free in parallel alongside Antigravity, Claude, Codex; for Antigravity/Claude/Codex
        // we load the registry snapshot before parallel execution into in-memory copies using separate temp
        // files, then merge all non-dismissed upserts back into the canonical `self.account_registry`!
        let snapshot_entries = {
            let mut r = reg_mutex.lock().unwrap();
            r.load();
            (
                r.list_by_provider("antigravity", true),
                r.list_by_provider("claude", true),
                r.list_by_provider("codex", true),
            )
        };

        // Use pure in-memory working registries so decrypted tokens NEVER touch disk
        // and only actual provider upserts merge back into the canonical registry.
        let mut ag_reg = if en_ag {
            Some(AccountRegistry::in_memory(&snapshot_entries.0))
        } else {
            None
        };
        let mut claude_reg = if en_claude {
            Some(AccountRegistry::in_memory(&snapshot_entries.1))
        } else {
            None
        };
        let mut codex_reg = if en_codex {
            Some(AccountRegistry::in_memory(&snapshot_entries.2))
        } else {
            None
        };

        std::thread::scope(|s| {
            let h_ag = if en_ag {
                let r = ag_reg.as_mut().unwrap();
                let ag_opts = AntigravityFetchOpts {
                    force: opts.force,
                    refresh_antigravity: opts.refresh_antigravity,
                };
                Some(s.spawn(move || {
                    let prov = AntigravityProvider::new(cache_dir.clone(), home_dir.clone());
                    prov.fetch_all(r, &ag_opts)
                }))
            } else {
                None
            };

            let h_claude = if en_claude {
                let r = claude_reg.as_mut().unwrap();
                let tok = tok_claude.clone();
                let force = opts.force;
                Some(s.spawn(move || {
                    let prov = ClaudeProvider::new(cache_dir.clone(), home_dir.clone(), tok);
                    prov.fetch(r, force)
                }))
            } else {
                None
            };

            let h_codex = if en_codex {
                let r = codex_reg.as_mut().unwrap();
                let tok = tok_codex.clone();
                let extra = codex_extra.clone();
                let force = opts.force;
                Some(s.spawn(move || {
                    let prov = CodexProvider::new(cache_dir.clone(), home_dir.clone(), tok, extra);
                    prov.fetch_all(r, force)
                }))
            } else {
                None
            };

            let h_copilot = if en_copilot {
                let tok = tok_copilot.clone();
                let force = opts.force;
                Some(s.spawn(move || {
                    let prov = CopilotProvider::new(cache_dir.clone(), home_dir.clone(), tok);
                    prov.fetch(force)
                }))
            } else {
                None
            };

            let h_cursor = if en_cursor {
                let tok = tok_cursor.clone();
                let force = opts.force;
                Some(s.spawn(move || {
                    let prov = CursorProvider::new(cache_dir.clone(), home_dir.clone(), tok);
                    prov.fetch(force)
                }))
            } else {
                None
            };

            if let Some(h) = h_ag {
                if let Ok((cards, t3_map, cli_acct)) = h.join() {
                    ag_res = cards;
                    ag_t3_profiles = t3_map;
                    ag_cli_account = cli_acct;
                }
            }
            if let Some(h) = h_claude {
                if let Ok(c) = h.join() {
                    claude_res = c;
                }
            }
            if let Some(h) = h_codex {
                if let Ok(c) = h.join() {
                    codex_res = c;
                }
            }
            if let Some(h) = h_copilot {
                if let Ok(c) = h.join() {
                    copilot_res = c;
                }
            }
            if let Some(h) = h_cursor {
                if let Ok(c) = h.join() {
                    cursor_res = c;
                }
            }
        });

        // Merge only actual provider upserts back into canonical registry cleanly
        // (respecting any concurrent dismiss/rename and preserving canonical TokenStorage).
        {
            let mut canonical = reg_mutex.lock().unwrap();
            for opt_reg in [ag_reg.as_mut(), claude_reg.as_mut(), codex_reg.as_mut()] {
                if let Some(r) = opt_reg {
                    for (ptype, ak, patch, ts) in r.take_dirty_upserts() {
                        canonical.upsert(&ptype, &ak, patch, ts);
                    }
                }
            }
        }

        if en_ag {
            let mut tracker = self.activity_tracker.lock().unwrap();
            tracker.set_t3_profiles(ag_t3_profiles);
            tracker.set_ag_cli_account(ag_cli_account);
        }

        let now = now_ms();
        let mut providers: Vec<Json> = Vec::new();
        let task_results: Vec<(&str, Vec<Json>)> = vec![
            ("antigravity", if en_ag { ag_res } else { Vec::new() }),
            (
                "claude",
                if en_claude {
                    claude_res.into_iter().collect()
                } else {
                    Vec::new()
                },
            ),
            ("codex", if en_codex { codex_res } else { Vec::new() }),
            (
                "copilot",
                if en_copilot {
                    copilot_res.into_iter().collect()
                } else {
                    Vec::new()
                },
            ),
            (
                "cursor",
                if en_cursor {
                    cursor_res.into_iter().collect()
                } else {
                    Vec::new()
                },
            ),
        ];

        {
            let mut icons = self.icon_cache.lock().unwrap();
            let mut api_subs = self.api_subscriptions.lock().unwrap();
            let mut last_good = self.last_good.lock().unwrap();

            for (id, items) in task_results {
                if !provider_enabled(&cfg, id) {
                    continue;
                }
                let valid: Vec<Json> = items
                    .into_iter()
                    .filter(|val| {
                        let has_sections = val
                            .get("sections")
                            .and_then(|s| s.as_array())
                            .map(|a| !a.is_empty())
                            .unwrap_or(false);
                        let st = val.get_str("status").unwrap_or("");
                        let plan = val.get_str("plan").unwrap_or("");
                        has_sections || st == "error" || st == "rate_limited" || plan == "Free"
                    })
                    .collect();

                if !valid.is_empty() {
                    let mut enriched = Vec::with_capacity(valid.len());
                    for mut val in valid {
                        let ptype = val.get_str("providerType").unwrap_or(id).to_string();
                        val.set("providerType", Json::Str(ptype.clone()));
                        val.set("iconSvg", Json::Str(icons.get_provider_icon_svg(&ptype)));
                        if let Some(card_id) = val.get_str("id") {
                            api_subs.insert(
                                card_id.to_string(),
                                val.get("subscription").cloned().unwrap_or(Json::Null),
                            );
                        }
                        enriched.push(val);
                    }
                    let has_live = enriched.iter().any(|v| {
                        v.get_str("status") == Some("live")
                            && v.get("sections")
                                .and_then(|s| s.as_array())
                                .map(|a| !a.is_empty())
                                .unwrap_or(false)
                    });
                    if has_live {
                        last_good.insert(
                            id.to_string(),
                            LastGoodEntry {
                                at: now,
                                list: enriched.clone(),
                            },
                        );
                    }
                    providers.extend(enriched);
                    continue;
                }

                // Transient blip protection
                if let Some(prev) = last_good.get(id) {
                    if now - prev.at < TRANSIENT_GRACE_MS {
                        for item in &prev.list {
                            let mut cloned = item.clone();
                            let ptype = cloned.get_str("providerType").unwrap_or(id).to_string();
                            cloned.set("iconSvg", Json::Str(icons.get_provider_icon_svg(&ptype)));
                            cloned.set("status", Json::Str("cached".to_string()));
                            cloned.set(
                                "statusDetail",
                                Json::Str("Reconnecting · showing last reading".to_string()),
                            );
                            providers.push(cloned);
                        }
                    }
                }
            }

            // Append user-enabled discovered ACP CLI harnesses
            let acp_cards = self.acp.build_discovered_provider_cards(&cfg, &mut icons);
            for mut card in acp_cards {
                if !card.has_key("providerType") {
                    if let Some(cid) = card.get_str("id").map(|s| s.to_string()) {
                        card.set("providerType", Json::Str(cid));
                    }
                }
                providers.push(card);
            }
        }

        // Compute Perfect Rate pacing markers & depletion estimates
        {
            let mut rt = self.rate_tracker.lock().unwrap();
            rt.annotate_providers(&mut providers, now);
        }

        // Resolve subscriptions using freshest config
        let fresh_cfg = self.get_config();
        annotate_provider_subscriptions(&mut providers, &fresh_cfg, now);

        // Poll activity for detected provider types
        let mut seen_ids = HashSet::new();
        let mut activity_ids = Vec::new();
        for p in &providers {
            let pid = p
                .get_str("providerType")
                .or_else(|| p.get_str("id"))
                .unwrap_or("");
            if !pid.is_empty() && seen_ids.insert(pid.to_string()) {
                activity_ids.push(pid.to_string());
            }
        }
        let activity = {
            let mut tracker = self.activity_tracker.lock().unwrap();
            tracker.poll(&activity_ids, now)
        };

        // Filter dismissed accounts
        let filtered_providers: Vec<Json> = {
            let mut reg = self.account_registry.lock().unwrap();
            providers
                .into_iter()
                .filter(|p| {
                    let Some(ak) = p.get_str("accountKey").filter(|s| !s.is_empty()) else {
                        return true;
                    };
                    let pt = p
                        .get_str("providerType")
                        .or_else(|| p.get_str("id"))
                        .unwrap_or("");
                    reg.get(pt, ak)
                        .and_then(|e| e.get_bool("dismissed"))
                        != Some(true)
                })
                .collect()
        };

        let finished_at = now_ms();
        json_obj! {
            "updatedAt" => finished_at,
            "durationMs" => (finished_at - started_at).max(0),
            "providers" => Json::Arr(filtered_providers),
            "accounts" => Json::Arr(self.get_known_accounts()),
            "activity" => activity,
        }
    }

    pub fn start_activity_watchers(&self, on_hint: Arc<dyn Fn() + Send + Sync>) {
        let mut tracker = self.activity_tracker.lock().unwrap();
        tracker.start_watchers(on_hint);
    }

    pub fn stop_activity_watchers(&self) {
        let mut tracker = self.activity_tracker.lock().unwrap();
        tracker.dispose();
    }
}

fn is_claude_or_gpt_section(section: &Json) -> bool {
    let id = section.get_str("id").unwrap_or("");
    let label = section.get_str("label").unwrap_or("");
    let joined = format!("{} {}", id, label).replace('_', " ");
    has_ascii_word(&joined, "claude") || has_ascii_word(&joined, "gpt")
}

fn has_ascii_word(haystack: &str, needle: &str) -> bool {
    let lower = haystack.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let nbytes = needle.as_bytes();
    if nbytes.is_empty() || bytes.len() < nbytes.len() {
        return false;
    }
    let mut i = 0;
    while i + nbytes.len() <= bytes.len() {
        if &bytes[i..i + nbytes.len()] == nbytes {
            let left_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let right_ok =
                i + nbytes.len() == bytes.len() || !bytes[i + nbytes.len()].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::account_registry::NoopTokenStorage;

    #[test]
    fn visible_snapshot_filters_dismissed_disabled_and_ag_claude_gpt() {
        let tmp = std::env::temp_dir().join(format!("luw_eng_test_{}", now_ms()));
        let cfg_path = tmp.join("config.json");
        let engine = QuotaEngine::with_paths(
            cfg_path,
            tmp.join("cache"),
            Some(tmp.clone()),
            Some(Box::new(NoopTokenStorage)),
        );
        {
            let mut reg = engine.account_registry.lock().unwrap();
            reg.upsert(
                "antigravity",
                "gone@example.com",
                json_obj! { "email" => "gone@example.com" },
                1_700_000_000_000,
            );
            reg.dismiss("antigravity", "gone@example.com");
        }
        let snap = json_obj! {
            "updatedAt" => 1_700_000_000_000i64,
            "providers" => Json::Arr(vec![
                json_obj! {
                    "id" => "antigravity",
                    "providerType" => "antigravity",
                    "accountKey" => "keep@example.com",
                    "sections" => Json::Arr(vec![
                        json_obj! { "id" => "gemini-models", "label" => "Gemini Models", "buckets" => Json::Arr(vec![]) },
                        json_obj! { "id" => "claude-and-gpt-models", "label" => "Claude and GPT Models", "buckets" => Json::Arr(vec![]) },
                    ]),
                },
                json_obj! {
                    "id" => "antigravity:deadbeef",
                    "providerType" => "antigravity",
                    "accountKey" => "gone@example.com",
                    "sections" => Json::Arr(vec![
                        json_obj! { "id" => "gemini-models", "label" => "Gemini Models", "buckets" => Json::Arr(vec![]) },
                    ]),
                },
                json_obj! {
                    "id" => "claude",
                    "providerType" => "claude",
                    "sections" => Json::Arr(vec![
                        json_obj! { "id" => "claude-main", "label" => Json::Null, "buckets" => Json::Arr(vec![]) },
                    ]),
                },
            ]),
        };
        let mut cfg = crate::core::config::default_config();
        cfg.get_mut("ui")
            .unwrap()
            .set("showAntigravityClaudeGpt", Json::Bool(false));
        let visible = engine.visible_snapshot(&snap, Some(&cfg));
        let provs = visible.get("providers").unwrap().as_array().unwrap();
        assert_eq!(provs.len(), 2);
        let ag_secs = provs[0].get("sections").unwrap().as_array().unwrap();
        assert_eq!(ag_secs.len(), 1);
        assert_eq!(ag_secs[0].get_str("id"), Some("gemini-models"));
        assert_eq!(provs[1].get_str("id"), Some("claude"));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
