use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::core::account_ping;
use crate::core::account_registry::{AccountRegistry, DpapiTokenStorage, NoopTokenStorage, TokenStorage};
use crate::core::acp_registry::AcpRegistry;
use crate::core::activity_tracker::ActivityTracker;
use crate::core::config::{
    default_cache_dir, default_config_path, load_config, provider_enabled, provider_token,
    ui_show_antigravity_claude_gpt, update_config,
};
use crate::core::icon_cache::IconCache;
use crate::core::providers::antigravity::{AntigravityFetchOpts, AntigravityProvider};
use crate::core::providers::claude::ClaudeProvider;
use crate::core::providers::codex::CodexProvider;
use crate::core::providers::copilot::CopilotProvider;
use crate::core::providers::cursor::CursorProvider;
use crate::core::providers::DiscoveredLocalAccount;
use crate::core::rate_tracker::RateTracker;
use crate::core::reset_coordinator::ResetCreditCoordinator;
use crate::core::session_vault::{SessionRecord, SessionVault};
use crate::core::subscription::annotate_provider_subscriptions;
use crate::json::Json;
use crate::json_obj;
use crate::time::now_ms;
use crate::utils::format_account_handle;

pub const TRANSIENT_GRACE_MS: i64 = 5 * 60 * 1000;

#[derive(Clone, Debug, Default)]
pub struct PollOpts {
    pub force: bool,
    /// Explicit user refresh only. Session changes can bypass cache without spawning tools.
    pub allow_cli_fallbacks: bool,
}

#[derive(Default)]
struct LastGoodEntry {
    at: i64,
    list: Vec<Json>,
}

impl LastGoodEntry {
    // Both full and targeted polls pass through here. Only identified accounts
    // may survive a switch. Provider-wide fallback is limited to short outages.
    fn reconcile(&mut self, provider: &str, mut cards: Vec<Json>, now: i64) -> Vec<Json> {
        let outage = cards.is_empty();
        for card in &mut cards {
            let key = card.get_str("accountKey").unwrap_or("");
            let previous = self.list.iter().position(|p| p.get_str("accountKey").unwrap_or("") == key);
            let live = card.get_str("status") == Some("live");
            let measured = card.get("sections").and_then(Json::as_array).is_some_and(|s| !s.is_empty());
            if live && (measured || card.get_str("plan") == Some("Free")) {
                if let Some(index) = previous {
                    self.list[index] = card.clone();
                } else {
                    self.list.push(card.clone());
                }
                self.at = now;
            } else if let Some(index) = previous {
                if !key.is_empty() && key != "default" {
                    let saved = &self.list[index];
                    if let Some(sections) = saved.get("sections") {
                        card.set("sections", sections.clone());
                        card.set("fetchedAt", saved.get("fetchedAt").cloned().unwrap_or(Json::Null));
                    }
                }
            }
        }
        for saved in &self.list {
            let key = saved.get_str("accountKey").unwrap_or("");
            if key.is_empty() || key == "default" {
                if !outage || now - self.at >= TRANSIENT_GRACE_MS {
                    continue;
                }
            } else if cards.iter().any(|c| c.get_str("accountKey") == Some(key)) {
                continue;
            }
            let mut frozen = saved.clone();
            let id = crate::utils::make_account_card_id(provider, key, cards.is_empty());
            frozen.set("id", Json::from(id));
            frozen.set("status", Json::from("cached"));
            frozen.set("isActiveAccount", Json::from(false));
            frozen.set("statusDetail", Json::from("Last verified usage"));
            cards.push(frozen);
        }
        cards
    }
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
    pub session_vault: Arc<SessionVault>,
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
        let vault_storage: Box<dyn TokenStorage> = if use_dpapi {
            Box::new(DpapiTokenStorage)
        } else {
            Box::new(NoopTokenStorage)
        };
        let cache = default_cache_dir();
        // Retire the old app-owned plaintext cache even when Claude is disabled.
        remove_legacy_desktop_cache(&cache);
        Self::with_paths_and_vault(default_config_path(), cache, None, storage, vault_storage)
    }

    pub fn with_paths(
        config_path: PathBuf,
        cache_dir: PathBuf,
        home_dir: Option<PathBuf>,
        storage: Option<Box<dyn TokenStorage>>,
    ) -> Self {
        Self::with_paths_and_vault(
            config_path,
            cache_dir,
            home_dir,
            storage,
            Box::new(NoopTokenStorage),
        )
    }

    pub fn with_paths_and_vault(
        config_path: PathBuf,
        cache_dir: PathBuf,
        home_dir: Option<PathBuf>,
        storage: Option<Box<dyn TokenStorage>>,
        vault_storage: Box<dyn TokenStorage>,
    ) -> Self {
        Self {
            config_path,
            icon_cache: Mutex::new(IconCache::new(cache_dir.clone())),
            acp: AcpRegistry::new(cache_dir.clone()),
            reset_coordinator: ResetCreditCoordinator::new(),
            rate_tracker: Mutex::new(RateTracker::new(cache_dir.clone())),
            activity_tracker: Mutex::new(ActivityTracker::new(home_dir.clone())),
            account_registry: Mutex::new(AccountRegistry::new(cache_dir.clone(), storage)),
            session_vault: Arc::new(SessionVault::new(cache_dir.clone(), vault_storage)),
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
        let _ = self.session_vault.remove(provider_type, account_key);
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

    /// Scans all supported providers for currently authenticated local accounts.
    /// Strictly read-only: never mutates `AccountRegistry`, `config.json`, or dashboard state,
    /// and never treats cached readings or dismissed tombstones as live authentication.
    pub fn discover_all_local_accounts(&self, now: i64) -> Vec<DiscoveredLocalAccount> {
        let cfg = self.get_config();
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

        let (ag_list, claude_list, codex_list, copilot_list, cursor_list) =
            std::thread::scope(|s| {
                let h_ag = s.spawn(move || {
                    AntigravityProvider::new(cache_dir.clone(), home_dir.clone())
                        .discover_local_accounts(now)
                });
                let h_claude = s.spawn(move || {
                    ClaudeProvider::new(cache_dir.clone(), home_dir.clone(), tok_claude)
                        .discover_local_accounts(now)
                });
                let h_codex = s.spawn(move || {
                    CodexProvider::new(
                        cache_dir.clone(),
                        home_dir.clone(),
                        tok_codex,
                        codex_extra,
                    )
                    .discover_local_accounts(now)
                });
                let h_copilot = s.spawn(move || {
                    CopilotProvider::new(cache_dir.clone(), home_dir.clone(), tok_copilot)
                        .discover_local_accounts(now)
                });
                let h_cursor = s.spawn(move || {
                    CursorProvider::new(cache_dir.clone(), home_dir.clone(), tok_cursor)
                        .discover_local_accounts(now)
                });

                (
                    h_ag.join().unwrap_or_default(),
                    h_claude.join().unwrap_or_default(),
                    h_codex.join().unwrap_or_default(),
                    h_copilot.join().unwrap_or_default(),
                    h_cursor.join().unwrap_or_default(),
                )
            });

        let mut all = Vec::new();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        for list in [ag_list, claude_list, codex_list, copilot_list, cursor_list] {
            for item in list {
                let dedup = (item.provider_type.clone(), item.account_key.clone());
                if seen.insert(dedup) {
                    all.push(item);
                }
            }
        }
        // Also surface healthy persistent sessions stored in SessionVault (e.g. Usage Watch
        // browser OAuth sign-ins) so rescan can restore them if their provider was disabled.
        for ptype in ["antigravity", "claude", "codex"] {
            for rec in self.session_vault.list_by_provider(ptype) {
                if rec.meta.auth_error.is_some() {
                    continue;
                }
                let exp = rec.secret.expires_at.or(rec.meta.expires_at);
                let live_or_refreshable =
                    rec.meta.has_refresh_token || exp.map(|e| e > now).unwrap_or(false);
                if !live_or_refreshable {
                    continue;
                }
                let dedup = (ptype.to_string(), rec.meta.account_key.clone());
                if !seen.insert(dedup) {
                    continue;
                }
                let fallback = match ptype {
                    "antigravity" => "Google",
                    "claude" => "Claude",
                    _ => "Codex",
                };
                let label = format_account_handle(
                    rec.meta.email.as_deref(),
                    rec.meta.name.as_deref(),
                    fallback,
                );
                let source_label = if rec.meta.source_label.trim().is_empty() {
                    "Usage Watch".to_string()
                } else {
                    rec.meta.source_label.clone()
                };
                all.push(DiscoveredLocalAccount {
                    provider_type: ptype.to_string(),
                    account_key: rec.meta.account_key,
                    email: rec.meta.email,
                    label,
                    source_label,
                });
            }
        }
        all
    }

    /// Rescans all supported providers for local accounts that are available to add
    /// (newly discovered, previously removed, or belonging to a disabled/removed provider)
    /// without duplicating already-visible accounts or modifying any user state.
    pub fn rescan_available_accounts(&self, latest_snapshot: Option<&Json>) -> Json {
        let now = now_ms();
        let discovered = self.discover_all_local_accounts(now);
        let cfg = self.get_config();
        let removed_providers: HashSet<String> = cfg
            .get("ui")
            .and_then(|u| u.get("removedProviders"))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let hidden_accounts: HashSet<String> = cfg
            .get("ui")
            .and_then(|u| u.get("hiddenAccounts"))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();

        let snap_providers = latest_snapshot
            .and_then(|s| s.get("providers"))
            .and_then(|v| v.as_array());

        let mut reg = self.account_registry.lock().unwrap();
        let mut available: Vec<Json> = Vec::new();
        let mut sessions = Vec::new();

        for acct in discovered {
            let ptype = acct.provider_type.as_str();
            let akey = acct.account_key.as_str();
            let prov_removed = removed_providers.contains(ptype);
            let prov_disabled = !provider_enabled(&cfg, ptype);
            let prov_enabled = !prov_removed && !prov_disabled;

            let reg_entry = reg.get(ptype, akey);
            let is_dismissed = reg_entry
                .as_ref()
                .and_then(|e| e.get_bool("dismissed"))
                == Some(true);
            let is_known_in_reg = reg_entry.is_some() && !is_dismissed;

            let hidden_id = format!("{}:{}", ptype, akey);
            let is_hidden = hidden_accounts.contains(&hidden_id);

            let is_in_snapshot = snap_providers
                .map(|arr| {
                    arr.iter().any(|card| {
                        let card_pt = card
                            .get_str("providerType")
                            .or_else(|| card.get_str("id"))
                            .unwrap_or("");
                        if card_pt != ptype {
                            return false;
                        }
                        match card.get_str("accountKey").filter(|s| !s.is_empty()) {
                            Some(card_ak) => card_ak == akey,
                            None => akey == "default",
                        }
                    })
                })
                .unwrap_or(false);

            sessions.push(json_obj! {
                "providerType" => ptype,
                "accountKey" => akey,
                "label" => acct.label.clone(),
                "sourceLabel" => acct.source_label.clone(),
                "enabled" => prov_enabled,
                "restricted" => is_hidden || is_dismissed,
            });

            // Already visible on the dashboard -> never duplicate.
            if prov_enabled && !is_dismissed && !is_hidden && is_in_snapshot {
                continue;
            }
            // Individually hidden on an enabled provider and already managed in Accounts ->
            // rescan must neither re-enable it nor duplicate it into Available accounts.
            if prov_enabled && !is_dismissed && is_hidden && (is_in_snapshot || is_known_in_reg) {
                continue;
            }

            let reason = if is_dismissed {
                "removed"
            } else if prov_removed {
                "provider_removed"
            } else if prov_disabled {
                "provider_disabled"
            } else {
                "new"
            };
            let alias = reg_entry
                .as_ref()
                .and_then(|e| e.get_str("alias"))
                .unwrap_or("");

            available.push(json_obj! {
                "providerType" => ptype,
                "accountKey" => akey,
                "email" => acct.email.clone(),
                "label" => acct.label.clone(),
                "alias" => alias,
                "sourceLabel" => acct.source_label.clone(),
                "reason" => reason,
                "providerRemoved" => prov_removed,
                "providerDisabled" => prov_disabled,
            });
        }

        json_obj! {
            "scannedAt" => now,
            "accounts" => Json::Arr(available),
            "sessions" => Json::Arr(sessions),
        }
    }

    /// Restores or enables an available account without resetting unrelated preferences,
    /// billing dates, account ordering, or other providers' visibility.
    /// Returns `Some((updated_config, config_changed))` on valid provider types.
    pub fn prepare_add_account(
        &self,
        provider_type: &str,
        account_key: &str,
    ) -> Option<(Json, bool)> {
        if !matches!(
            provider_type,
            "antigravity" | "claude" | "codex" | "copilot" | "cursor"
        ) {
            return None;
        }
        let akey = account_key.trim();

        // 1. Clear applicable dismissal record (safe no-op if not dismissed).
        if !akey.is_empty() {
            let mut reg = self.account_registry.lock().unwrap();
            let _ = reg.restore(provider_type, akey);
        }

        // 2. Minimally update config: restore provider if removed/disabled, clear this account
        // from hiddenAccounts, and if re-enabling a previously disabled multi-account provider
        // for a single chosen account, keep unselected sibling accounts hidden rather than
        // showing them without permission.
        let cur_cfg = self.get_config();
        let cur_removed: Vec<String> = cur_cfg
            .get("ui")
            .and_then(|u| u.get("removedProviders"))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let was_removed = cur_removed.iter().any(|p| p == provider_type);
        let was_disabled = !provider_enabled(&cur_cfg, provider_type);

        let cur_hidden: Vec<String> = cur_cfg
            .get("ui")
            .and_then(|u| u.get("hiddenAccounts"))
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let target_hidden_id = if !akey.is_empty() {
            Some(format!("{}:{}", provider_type, akey))
        } else {
            None
        };
        let was_hidden = target_hidden_id
            .as_deref()
            .map(|id| cur_hidden.iter().any(|h| h == id))
            .unwrap_or(false);

        let mut next_hidden = cur_hidden.clone();
        if let Some(ref tid) = target_hidden_id {
            next_hidden.retain(|h| h != tid);
        }

        if (was_removed || was_disabled)
            && !akey.is_empty()
            && akey != "default"
            && matches!(provider_type, "antigravity" | "codex" | "claude")
        {
            let mut sibling_keys: HashSet<String> = HashSet::new();
            {
                let mut reg = self.account_registry.lock().unwrap();
                for entry in reg.list_by_provider(provider_type, false) {
                    if let Some(k) = entry.get_str("accountKey").filter(|s| !s.is_empty()) {
                        if k != akey {
                            sibling_keys.insert(k.to_string());
                        }
                    }
                }
            }
            let now = now_ms();
            let local_for_provider: Vec<DiscoveredLocalAccount> = match provider_type {
                "antigravity" => {
                    AntigravityProvider::new(self.cache_dir.clone(), self.home_dir.clone())
                        .discover_local_accounts(now)
                }
                "claude" => ClaudeProvider::new(
                    self.cache_dir.clone(),
                    self.home_dir.clone(),
                    provider_token(&cur_cfg, "claude"),
                )
                .discover_local_accounts(now),
                "codex" => {
                    let codex_extra: Vec<Json> = cur_cfg
                        .get("providers")
                        .and_then(|p| p.get("codex"))
                        .and_then(|c| c.get("accounts"))
                        .and_then(|a| a.as_array())
                        .map(|a| a.to_vec())
                        .unwrap_or_default();
                    CodexProvider::new(
                        self.cache_dir.clone(),
                        self.home_dir.clone(),
                        provider_token(&cur_cfg, "codex"),
                        codex_extra,
                    )
                    .discover_local_accounts(now)
                }
                _ => Vec::new(),
            };
            let mut reg = self.account_registry.lock().unwrap();
            for item in local_for_provider {
                if item.account_key != akey
                    && reg
                        .get(provider_type, &item.account_key)
                        .and_then(|e| e.get_bool("dismissed"))
                        != Some(true)
                {
                    sibling_keys.insert(item.account_key);
                }
            }
            for sk in sibling_keys {
                let hid = format!("{}:{}", provider_type, sk);
                if !next_hidden.iter().any(|h| h == &hid) {
                    next_hidden.push(hid);
                }
            }
        }

        let hidden_changed = next_hidden != cur_hidden || was_hidden;
        if !was_removed && !was_disabled && !hidden_changed {
            return Some((cur_cfg, false));
        }

        let mut ui_patch = Json::object();
        if was_removed {
            let filtered: Vec<Json> = cur_removed
                .into_iter()
                .filter(|p| p != provider_type)
                .map(Json::Str)
                .collect();
            ui_patch.set("removedProviders", Json::Arr(filtered));
        }
        if hidden_changed {
            ui_patch.set(
                "hiddenAccounts",
                Json::Arr(next_hidden.into_iter().map(Json::Str).collect()),
            );
        }

        let mut patch = Json::object();
        if ui_patch
            .as_object()
            .map(|o| !o.is_empty())
            .unwrap_or(false)
        {
            patch.set("ui", ui_patch);
        }
        if was_removed || was_disabled {
            let mut prov_patch = Json::object();
            prov_patch.set(provider_type, json_obj! { "enabled" => true });
            patch.set("providers", prov_patch);
        }

        let next_cfg = update_config(&patch, Some(&self.config_path));
        Some((next_cfg, true))
    }

    pub fn get_removed_accounts(&self) -> Vec<Json> {
        let mut reg = self.account_registry.lock().unwrap();
        let mut out = Vec::new();
        for ptype in ["antigravity", "codex", "claude", "copilot", "cursor"] {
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
        let now = now_ms();
        let mut reg = self.account_registry.lock().unwrap();
        let mut out = Vec::new();
        for ptype in ["antigravity", "codex", "claude", "copilot", "cursor"] {
            for entry in reg.list_by_provider(ptype, false) {
                let pt = entry.get_str("providerType").unwrap_or(ptype);
                let ak = entry.get_str("accountKey").unwrap_or("");
                let last_live = entry
                    .get_i64("lastLiveAt")
                    .filter(|&v| v > 0)
                    .or_else(|| entry.get_i64("lastSeenAt"))
                    .unwrap_or(0);
                let vault_meta = if !ak.is_empty() {
                    self.session_vault.get_meta(pt, ak)
                } else {
                    None
                };
                let vault_rec = if !ak.is_empty() {
                    self.session_vault.get(pt, ak)
                } else {
                    None
                };
                let has_persistent = vault_rec.as_ref().is_some_and(|rec| {
                    if rec.meta.auth_error.is_some() {
                        return false;
                    }
                    let has_refresh = rec.meta.has_refresh_token || rec.secret.has_refresh_token();
                    if has_refresh {
                        return true;
                    }
                    if rec.secret.access_token.trim().is_empty() {
                        return false;
                    }
                    let expired = rec
                        .secret
                        .expires_at
                        .or(rec.meta.expires_at)
                        .map(|e| e > 0 && now >= e)
                        .unwrap_or(false)
                        || crate::utils::is_jwt_expired(&rec.secret.access_token, now);
                    !expired
                });
                let auth_error = vault_meta
                    .as_ref()
                    .and_then(|m| m.auth_error.clone())
                    .map(Json::Str)
                    .unwrap_or(Json::Null);
                let last_ping = vault_meta
                    .and_then(|m| m.last_ping)
                    .unwrap_or(Json::Null);
                out.push(json_obj! {
                    "providerType" => pt,
                    "accountKey" => ak,
                    "email" => entry.get("email").cloned().unwrap_or(Json::Null),
                    "alias" => entry.get_str("alias").unwrap_or(""),
                    "sourceLabel" => entry.get_str("sourceLabel").unwrap_or(""),
                    "lastLiveAt" => last_live,
                    "needsReconnect" => entry.get_str("encryptedToken").is_some()
                        && entry.get_str("token").is_none(),
                    "supportsPing" => account_ping::supports_ping(pt),
                    "hasPersistentSession" => has_persistent,
                    "sessionAuthError" => auth_error,
                    "lastPing" => last_ping,
                });
            }
        }
        out
    }

    pub fn harvest_provider_sessions(&self, provider_type: &str) {
        let cfg = self.get_config();
        match provider_type {
            "codex" => {
                let tok = provider_token(&cfg, "codex");
                let extra: Vec<Json> = cfg
                    .get("providers")
                    .and_then(|p| p.get("codex"))
                    .and_then(|c| c.get("accounts"))
                    .and_then(|a| a.as_array())
                    .map(|a| a.to_vec())
                    .unwrap_or_default();
                CodexProvider::new(self.cache_dir.clone(), self.home_dir.clone(), tok, extra)
                    .harvest_local_sessions(&self.session_vault);
            }
            "claude" => {
                let tok = provider_token(&cfg, "claude");
                ClaudeProvider::new(self.cache_dir.clone(), self.home_dir.clone(), tok)
                    .harvest_local_sessions(&self.session_vault);
            }
            "antigravity" => {
                AntigravityProvider::new(self.cache_dir.clone(), self.home_dir.clone())
                    .harvest_local_sessions(&self.session_vault);
            }
            _ => {}
        }
    }

    pub fn fetch_single_account_live(
        &self,
        provider_type: &str,
        account_key: &str,
    ) -> Option<Json> {
        if !account_ping::supports_ping(provider_type) {
            return None;
        }
        let cfg = self.get_config();
        let snapshot_entries = {
            let mut r = self.account_registry.lock().unwrap();
            r.load();
            r.list_by_provider(provider_type, true)
        };
        let mut work_reg = AccountRegistry::in_memory(&snapshot_entries);

        let card = match provider_type {
            "codex" => {
                let tok = provider_token(&cfg, "codex");
                let extra: Vec<Json> = cfg
                    .get("providers")
                    .and_then(|p| p.get("codex"))
                    .and_then(|c| c.get("accounts"))
                    .and_then(|a| a.as_array())
                    .map(|a| a.to_vec())
                    .unwrap_or_default();
                CodexProvider::new(self.cache_dir.clone(), self.home_dir.clone(), tok, extra)
                    .fetch_single_account_live(&self.session_vault, &mut work_reg, account_key)
            }
            "claude" => {
                let tok = provider_token(&cfg, "claude");
                ClaudeProvider::new(self.cache_dir.clone(), self.home_dir.clone(), tok)
                    .fetch_single_account_live(&self.session_vault, &mut work_reg, account_key)
            }
            "antigravity" => {
                AntigravityProvider::new(self.cache_dir.clone(), self.home_dir.clone())
                    .fetch_single_account_live(&self.session_vault, &mut work_reg, account_key)
            }
            _ => None,
        };

        {
            let mut canonical = self.account_registry.lock().unwrap();
            for (ptype, ak, patch, ts) in work_reg.take_dirty_upserts() {
                canonical.upsert_deferred(&ptype, &ak, patch, ts);
            }
            canonical.save_if_dirty(now_ms());
        }

        let mut card = card?;
        let now = now_ms();
        {
            let mut icons = self.icon_cache.lock().unwrap();
            let mut api_subs = self.api_subscriptions.lock().unwrap();
            card.set("providerType", Json::from(provider_type));
            card.set(
                "iconSvg",
                Json::Str(icons.get_provider_icon_svg(provider_type)),
            );
            if let Some(card_id) = card.get_str("id") {
                api_subs.insert(
                    card_id.to_string(),
                    card.get("subscription").cloned().unwrap_or(Json::Null),
                );
            }
        }

        let mut cards = vec![card];
        {
            let mut rt = self.rate_tracker.lock().unwrap();
            rt.annotate_providers(&mut cards, now);
        }
        let fresh_cfg = self.get_config();
        annotate_provider_subscriptions(&mut cards, &fresh_cfg, now);
        let card = cards.into_iter().next()?;

        if card.get_str("status") == Some("live") {
            let measured = card
                .get("sections")
                .and_then(Json::as_array)
                .is_some_and(|s| !s.is_empty());
            if measured || card.get_str("plan") == Some("Free") {
                let mut lg = self.last_good.lock().unwrap();
                let entry = lg.entry(provider_type.to_string()).or_default();
                let ck = card.get_str("accountKey").unwrap_or("");
                if !ck.is_empty() {
                    if let Some(idx) = entry
                        .list
                        .iter()
                        .position(|p| p.get_str("accountKey") == Some(ck))
                    {
                        entry.list[idx] = card.clone();
                    } else {
                        entry.list.push(card.clone());
                    }
                    entry.at = now;
                }
            }
        }

        Some(card)
    }

    pub fn ping_account(
        &self,
        provider_type: &str,
        account_key: &str,
        before_card: Option<&Json>,
    ) -> (Json, Option<Json>) {
        account_ping::ping_account_and_verify(
            &self.session_vault,
            provider_type,
            account_key,
            before_card,
            || self.harvest_provider_sessions(provider_type),
            || self.fetch_single_account_live(provider_type, account_key),
        )
    }

    /// Registers a newly signed-in `SessionRecord` in `AccountRegistry` and ensures its
    /// provider/account is un-dismissed, enabled, and visible.
    pub fn register_signed_in_account(&self, record: &SessionRecord) -> Option<(Json, bool)> {
        let ptype = record.meta.provider_type.as_str();
        let akey = record.meta.account_key.as_str();
        let prep = self.prepare_add_account(ptype, akey)?;

        let now = now_ms();
        let source_label = if record.meta.source_label.trim().is_empty() {
            "Usage Watch"
        } else {
            record.meta.source_label.as_str()
        };
        let mut patch = json_obj! {
            "sourceLabel" => source_label,
            "lastSeenAt" => now,
        };
        if let Some(ref email) = record.meta.email {
            if !email.trim().is_empty() {
                patch.set("email", Json::Str(email.clone()));
            }
        }
        if let Some(ref name) = record.meta.name {
            if !name.trim().is_empty() {
                patch.set("name", Json::Str(name.clone()));
            }
        }
        {
            let mut reg = self.account_registry.lock().unwrap();
            let _ = reg.upsert(ptype, akey, patch, now);
        }
        Some(prep)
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

    fn sync_activity_tracker_hints(
        &self,
        en_ag: bool,
        ag_t3_profiles: HashMap<String, String>,
        ag_cli_account: Option<String>,
        en_codex: bool,
        codex_res: &[Json],
    ) {
        if !en_ag && !en_codex {
            return;
        }
        let mut tracker = self.activity_tracker.lock().unwrap();
        if en_ag {
            tracker.set_t3_profiles(ag_t3_profiles);
            tracker.set_ag_cli_account(ag_cli_account);
        }
        if en_codex {
            tracker.set_codex_accounts(crate::core::providers::codex::extract_account_hints(
                codex_res,
                now_ms(),
            ));
        }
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
        let mut claude_res: Vec<Json> = Vec::new();
        let mut codex_res: Vec<Json> = Vec::new();
        let mut copilot_res: Option<Json> = None;
        let mut cursor_res: Option<Json> = None;
        let vault: &SessionVault = self.session_vault.as_ref();

        std::thread::scope(|s| {
            let h_ag = if en_ag {
                let r = ag_reg.as_mut().unwrap();
                let ag_opts = AntigravityFetchOpts {
                    force: opts.force,
                    refresh_antigravity: opts.allow_cli_fallbacks,
                };
                Some(s.spawn(move || {
                    let prov = AntigravityProvider::new(cache_dir.clone(), home_dir.clone());
                    prov.fetch_all_with_vault(r, Some(vault), &ag_opts)
                }))
            } else {
                None
            };
            let h_claude = if en_claude {
                let r = claude_reg.as_mut().unwrap();
                let allow_cli = opts.allow_cli_fallbacks;
                let tok = tok_claude.clone();
                let force = opts.force;
                Some(s.spawn(move || {
                    let mut prov = ClaudeProvider::new(cache_dir.clone(), home_dir.clone(), tok);
                    prov.allow_cli_fallbacks = allow_cli;
                    prov.fetch_all_with_vault(r, Some(vault), force)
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
                    prov.fetch_all_with_vault(r, Some(vault), force)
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
                        canonical.upsert_deferred(&ptype, &ak, patch, ts);
                    }
                }
            }
            canonical.save_if_dirty(now_ms());
        }
        self.sync_activity_tracker_hints(
            en_ag,
            ag_t3_profiles,
            ag_cli_account,
            en_codex,
            &codex_res,
        );

        let now = now_ms();
        let mut providers: Vec<Json> = Vec::new();
        let task_results: Vec<(&str, Vec<Json>)> = vec![
            ("antigravity", if en_ag { ag_res } else { Vec::new() }),
            ("claude", if en_claude { claude_res } else { Vec::new() }),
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

                let history = last_good.entry(id.to_string()).or_default();
                for mut val in history.reconcile(id, valid, now) {
                    val.set("providerType", Json::from(id));
                    val.set("iconSvg", Json::Str(icons.get_provider_icon_svg(id)));
                    if let Some(card_id) = val.get_str("id") {
                        api_subs.insert(
                            card_id.to_string(),
                            val.get("subscription").cloned().unwrap_or(Json::Null),
                        );
                    }
                    providers.push(val);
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
        self.poll_with_activity(opts, true)
    }

    pub fn poll_with_activity(&self, opts: PollOpts, include_activity: bool) -> Json {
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
        let mut claude_res: Vec<Json> = Vec::new();
        let mut codex_res: Vec<Json> = Vec::new();
        let mut copilot_res: Option<Json> = None;
        let mut cursor_res: Option<Json> = None;
        let vault: &SessionVault = self.session_vault.as_ref();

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
                    refresh_antigravity: opts.allow_cli_fallbacks,
                };
                Some(s.spawn(move || {
                    let prov = AntigravityProvider::new(cache_dir.clone(), home_dir.clone());
                    prov.fetch_all_with_vault(r, Some(vault), &ag_opts)
                }))
            } else {
                None
            };

            let h_claude = if en_claude {
                let r = claude_reg.as_mut().unwrap();
                let allow_cli = opts.allow_cli_fallbacks;
                let tok = tok_claude.clone();
                let force = opts.force;
                Some(s.spawn(move || {
                    let mut prov = ClaudeProvider::new(cache_dir.clone(), home_dir.clone(), tok);
                    prov.allow_cli_fallbacks = allow_cli;
                    prov.fetch_all_with_vault(r, Some(vault), force)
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
                    prov.fetch_all_with_vault(r, Some(vault), force)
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
        // Batch all upserts and flush to disk at most once (and skip disk flush if only timestamps changed).
        {
            let mut canonical = reg_mutex.lock().unwrap();
            for opt_reg in [ag_reg.as_mut(), claude_reg.as_mut(), codex_reg.as_mut()] {
                if let Some(r) = opt_reg {
                    for (ptype, ak, patch, ts) in r.take_dirty_upserts() {
                        canonical.upsert_deferred(&ptype, &ak, patch, ts);
                    }
                }
            }
            canonical.save_if_dirty(now_ms());
        }

        self.sync_activity_tracker_hints(
            en_ag,
            ag_t3_profiles,
            ag_cli_account,
            en_codex,
            &codex_res,
        );

        let now = now_ms();
        let mut providers: Vec<Json> = Vec::new();
        let task_results: Vec<(&str, Vec<Json>)> = vec![
            ("antigravity", if en_ag { ag_res } else { Vec::new() }),
            ("claude", if en_claude { claude_res } else { Vec::new() }),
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

                let history = last_good.entry(id.to_string()).or_default();
                for mut val in history.reconcile(id, valid, now) {
                    val.set("providerType", Json::from(id));
                    val.set("iconSvg", Json::Str(icons.get_provider_icon_svg(id)));
                    if let Some(card_id) = val.get_str("id") {
                        api_subs.insert(
                            card_id.to_string(),
                            val.get("subscription").cloned().unwrap_or(Json::Null),
                        );
                    }
                    providers.push(val);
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

        // Poll activity for detected provider types ONLY when UI is visible
        let activity = if include_activity {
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
            let mut tracker = self.activity_tracker.lock().unwrap();
            tracker.poll(&activity_ids, now)
        } else {
            Json::Null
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

    pub fn take_activity_hints(&self) -> Vec<&'static str> {
        let tracker = self.activity_tracker.lock().unwrap();
        tracker.take_hinted_providers()
    }

    pub fn flush_caches(&self) {
        if let Ok(mut reg) = self.account_registry.lock() {
            let _ = reg.flush_if_pending();
        }
        if let Ok(mut rt) = self.rate_tracker.lock() {
            let _ = rt.flush_if_pending();
        }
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
    fn switch_retains_only_the_same_accounts_verified_usage() {
        for provider in ["antigravity", "codex", "copilot", "cursor", "claude"] {
            let mut history = LastGoodEntry::default();
            let reading = |key: &str, amount: i64| json_obj! {
                "id" => provider,
                "accountKey" => key,
                "status" => "live",
                "fetchedAt" => amount,
                "sections" => vec![json_obj! { "remainingPct" => amount }],
            };
            let first = reading("a", 27);
            let second = reading("b", 82);
            history.reconcile(provider, vec![first.clone()], 1);
            let switched = history.reconcile(provider, vec![second.clone()], 2);
            assert_eq!(switched.len(), 2);
            assert_eq!(switched[0], second);
            assert_eq!(switched[1].get("sections"), first.get("sections"));
            assert_eq!(switched[1].get_str("status"), Some("cached"));
            assert_ne!(switched[0].get_str("id"), switched[1].get_str("id"));
            let mut bad = reading("a", 100);
            bad.set("status", Json::from("error"));
            let failed = history.reconcile(provider, vec![bad], 3);
            assert_eq!(failed[0].get("sections"), first.get("sections"));
            assert_eq!(failed[0].get_i64("fetchedAt"), Some(27));
            assert_eq!(failed[1].get("sections"), second.get("sections"));
            let offline = history.reconcile(provider, vec![], TRANSIENT_GRACE_MS + 10);
            assert_eq!(offline.len(), 2);
            let resumed = history.reconcile(provider, vec![reading("a", 19)], TRANSIENT_GRACE_MS + 11);
            assert_eq!(resumed[0].get_i64("fetchedAt"), Some(19));
            assert_eq!(resumed[1].get("sections"), second.get("sections"));
        }
    }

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

    fn make_jwt(payload: &Json) -> String {
        use crate::platform::crypto::base64_encode;
        let b64url = |bytes: &[u8]| {
            base64_encode(bytes)
                .replace('+', "-")
                .replace('/', "_")
                .trim_end_matches('=')
                .to_string()
        };
        let hdr = b64url(br#"{"alg":"none","typ":"JWT"}"#);
        let body = b64url(payload.to_string_compact().as_bytes());
        format!("{}.{}.sig", hdr, body)
    }

    fn write_codex_auth(home: &std::path::Path, account_id: &str, email: &str, exp_sec: i64) -> std::path::PathBuf {
        let dir = home.join(".codex");
        let _ = std::fs::create_dir_all(&dir);
        let tok = make_jwt(&json_obj! { "email" => email, "exp" => exp_sec });
        let auth = json_obj! {
            "tokens" => json_obj! {
                "access_token" => tok,
                "account_id" => account_id,
            },
        };
        let path = dir.join("auth.json");
        crate::utils::write_json_safe(&path, &auth);
        path
    }

    fn write_t3_antigravity(home: &std::path::Path, profile: &str, email: &str, expiry_iso: &str) {
        let dir = home
            .join(".t3")
            .join("userdata")
            .join("providers")
            .join("antigravity")
            .join(profile)
            .join("antigravity-acp");
        let _ = std::fs::create_dir_all(&dir);
        let tok = json_obj! {
            "id_token_email" => email,
            "token" => json_obj! {
                "access_token" => "ya29.valid_token",
                "expiry" => expiry_iso,
            },
        };
        crate::utils::write_json_safe(&dir.join("antigravity-oauth-token"), &tok);
    }

    fn write_claude_auth(home: &std::path::Path, email: &str, expires_at_ms: i64) {
        let dir = home.join(".claude");
        let _ = std::fs::create_dir_all(&dir);
        crate::utils::write_json_safe(
            &dir.join(".credentials.json"),
            &json_obj! {
                "claudeAiOauth" => json_obj! {
                    "accessToken" => "sk-ant-oat01-live",
                    "subscriptionType" => "pro",
                    "expiresAt" => expires_at_ms,
                },
            },
        );
        crate::utils::write_json_safe(
            &home.join(".claude.json"),
            &json_obj! {
                "oauthAccount" => json_obj! {
                    "emailAddress" => email,
                    "displayName" => "Claude User",
                },
            },
        );
    }

    #[test]
    fn rescan_rediscovers_removed_account_after_logout_login_and_restart_without_auto_showing() {
        let tmp = std::env::temp_dir().join(format!(
            "luw_rescan_lifecycle_{}_{}",
            std::process::id(),
            now_ms()
        ));
        let cfg_path = tmp.join("config.json");
        let cache_dir = tmp.join("cache");
        let future_sec = (now_ms() / 1000) + 3600;

        let auth_path = write_codex_auth(&tmp, "acct-alice", "alice@example.com", future_sec);
        let original_auth_bytes = std::fs::read(&auth_path).unwrap();

        let engine = QuotaEngine::with_paths(
            cfg_path.clone(),
            cache_dir.clone(),
            Some(tmp.clone()),
            Some(Box::new(NoopTokenStorage)),
        );
        {
            let mut reg = engine.account_registry.lock().unwrap();
            reg.upsert(
                "codex",
                "acct-alice",
                json_obj! { "email" => "alice@example.com", "token" => "t" },
                now_ms(),
            );
        }
        let visible_snap = json_obj! {
            "providers" => vec![json_obj! {
                "id" => "codex",
                "providerType" => "codex",
                "accountKey" => "acct-alice",
                "sections" => vec![json_obj! { "id" => "codex-main", "buckets" => Json::array() }],
            }],
        };

        // 1. Already visible account must never be duplicated by rescan.
        let r0 = engine.rescan_available_accounts(Some(&visible_snap));
        assert!(r0.get("accounts").unwrap().as_array().unwrap().is_empty());

        // 2. Remove Alice while still logged in -> background refresh never restores her; rescan finds her.
        assert!(engine.dismiss_account("codex", "acct-alice"));
        let empty_snap = json_obj! { "providers" => Json::array() };
        assert!(engine
            .visible_snapshot(&visible_snap, None)
            .get("providers")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty());

        let r_logged_in = engine.rescan_available_accounts(Some(&empty_snap));
        let avail_1 = r_logged_in.get("accounts").unwrap().as_array().unwrap();
        assert_eq!(avail_1.len(), 1);
        assert_eq!(avail_1[0].get_str("accountKey"), Some("acct-alice"));
        assert_eq!(avail_1[0].get_str("email"), Some("alice@example.com"));
        assert_eq!(avail_1[0].get_str("reason"), Some("removed"));

        // Rescan must NOT silently clear dismissal or restore Alice on background refreshes.
        {
            let mut reg = engine.account_registry.lock().unwrap();
            assert!(reg
                .upsert("codex", "acct-alice", json_obj! { "token" => "bg" }, now_ms())
                .is_none());
        }

        // 3. Log out (delete auth.json), leaving stale usage cache -> rescan must find 0 accounts.
        let codex_prov = CodexProvider::new(cache_dir.clone(), Some(tmp.clone()), None, Vec::new());
        let paths = codex_prov.get_account_cache_paths("acct-alice");
        crate::utils::write_json_safe(
            &paths.usage,
            &json_obj! { "fetchedAt" => now_ms(), "data" => json_obj! { "plan_type" => "plus" } },
        );
        std::fs::remove_file(&auth_path).unwrap();

        let r_logged_out = engine.rescan_available_accounts(Some(&empty_snap));
        assert!(r_logged_out
            .get("accounts")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty());

        // 4. Log back into the same account & simulate app restart after removal.
        write_codex_auth(&tmp, "acct-alice", "alice@example.com", future_sec);
        drop(engine);

        let restarted_after_remove = QuotaEngine::with_paths(
            cfg_path.clone(),
            cache_dir.clone(),
            Some(tmp.clone()),
            Some(Box::new(NoopTokenStorage)),
        );
        // After restart, Alice is STILL excluded from visible_snapshot and background upsert.
        assert!(restarted_after_remove
            .visible_snapshot(&visible_snap, None)
            .get("providers")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty());
        // Rescanning twice must find Alice once without duplicates.
        let r_relogin_1 = restarted_after_remove.rescan_available_accounts(Some(&empty_snap));
        let r_relogin_2 = restarted_after_remove.rescan_available_accounts(Some(&empty_snap));
        assert_eq!(
            r_relogin_1.get("accounts").unwrap().as_array().unwrap().len(),
            1
        );
        assert_eq!(
            r_relogin_2.get("accounts").unwrap().as_array().unwrap().len(),
            1
        );

        // 5. Explicit Add clears dismissal; restart after restoration keeps Alice visible.
        assert!(restarted_after_remove
            .prepare_add_account("codex", "acct-alice")
            .is_some());
        {
            let mut reg = restarted_after_remove.account_registry.lock().unwrap();
            assert!(reg
                .upsert(
                    "codex",
                    "acct-alice",
                    json_obj! { "email" => "alice@example.com", "token" => "live" },
                    now_ms(),
                )
                .is_some());
        }
        drop(restarted_after_remove);

        let restarted_after_restore = QuotaEngine::with_paths(
            cfg_path,
            cache_dir,
            Some(tmp.clone()),
            Some(Box::new(NoopTokenStorage)),
        );
        assert_eq!(
            restarted_after_restore
                .visible_snapshot(&visible_snap, None)
                .get("providers")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert!(restarted_after_restore
            .rescan_available_accounts(Some(&visible_snap))
            .get("accounts")
            .unwrap()
            .as_array()
            .unwrap()
            .is_empty());

        // Provider credentials file was never altered or deleted by Usage Watch.
        assert_eq!(std::fs::read(&auth_path).unwrap(), original_auth_bytes);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn rescan_handles_removed_provider_hidden_account_preferences_and_expired_or_cached_sessions() {
        let tmp = std::env::temp_dir().join(format!(
            "luw_rescan_edges_{}_{}",
            std::process::id(),
            now_ms()
        ));
        let cfg_path = tmp.join("config.json");
        let cache_dir = tmp.join("cache");
        let future_sec = (now_ms() / 1000) + 7200;
        let past_sec = (now_ms() / 1000) - 7200;
        let future_ms = now_ms() + 3_600_000;
        let past_ms = now_ms() - 3_600_000;

        // 1. Codex: two live accounts (alice + bob) via ~/.codex and ~/.codex-accounts/bob
        write_codex_auth(&tmp, "acct-alice", "alice@work.com", future_sec);
        let bob_dir = tmp.join(".codex-accounts").join("bob");
        std::fs::create_dir_all(&bob_dir).unwrap();
        crate::utils::write_json_safe(
            &bob_dir.join("auth.json"),
            &json_obj! {
                "tokens" => json_obj! {
                    "access_token" => make_jwt(&json_obj! { "email" => "bob@home.com", "exp" => future_sec }),
                    "account_id" => "acct-bob",
                },
            },
        );
        // 2. Expired Codex account must be ignored
        let exp_dir = tmp.join(".codex-accounts").join("expired");
        std::fs::create_dir_all(&exp_dir).unwrap();
        crate::utils::write_json_safe(
            &exp_dir.join("auth.json"),
            &json_obj! {
                "tokens" => json_obj! {
                    "access_token" => make_jwt(&json_obj! { "email" => "expired@old.com", "exp" => past_sec }),
                    "account_id" => "acct-expired",
                },
            },
        );
        // 3. Antigravity: one valid T3 account + one expired T3 account
        write_t3_antigravity(&tmp, "p1", "ag-live@gmail.com", "2099-01-01T00:00:00Z");
        write_t3_antigravity(&tmp, "p2", "ag-expired@gmail.com", "2020-01-01T00:00:00Z");
        // 4. Claude: expired credentials + stale usage cache must be ignored
        write_claude_auth(&tmp, "stale@claude.ai", past_ms);
        crate::utils::write_json_safe(
            &cache_dir.join("claude_usage.json"),
            &json_obj! { "fetchedAt" => now_ms(), "data" => json_obj! { "five_hour" => json_obj! { "utilization" => 10 } } },
        );
        // 5. Copilot: cached usage only (no hosts.json) must be ignored
        crate::utils::write_json_safe(
            &cache_dir.join("copilot_usage.json"),
            &json_obj! { "fetchedAt" => now_ms(), "data" => json_obj! { "copilot_plan" => "pro" } },
        );
        // 6. Cursor: cached usage only (no state.vscdb) must be ignored
        crate::utils::write_json_safe(
            &cache_dir.join("cursor_usage.json"),
            &json_obj! { "fetchedAt" => now_ms(), "data" => json_obj! { "numFastRequests" => 10, "maxFastRequests" => 500 } },
        );

        // Configure: remove codex provider, keep antigravity enabled with ag-live hidden,
        // and store preferences (billing date, tint, order) that must survive rescan + add.
        update_config(
            &json_obj! {
                "ui" => json_obj! {
                    "providerOrder" => vec![Json::from("codex"), Json::from("antigravity")],
                    "accountOrder" => json_obj! {
                        "codex" => vec![Json::from("acct-bob"), Json::from("acct-alice")],
                    },
                    "hiddenAccounts" => vec![Json::from("antigravity:ag-live@gmail.com")],
                    "removedProviders" => vec![Json::from("codex"), Json::from("cursor")],
                },
                "providers" => json_obj! {
                    "codex" => json_obj! { "enabled" => false, "tint" => "#F59E0B" },
                    "cursor" => json_obj! { "enabled" => false },
                },
                "accountSubscriptions" => json_obj! {
                    "codex:acct-alice" => json_obj! {
                        "dueDate" => "2027-02-15",
                        "cycle" => "monthly",
                        "autoRenew" => true,
                    },
                },
            },
            Some(&cfg_path),
        );

        let engine = QuotaEngine::with_paths(
            cfg_path.clone(),
            cache_dir.clone(),
            Some(tmp.clone()),
            Some(Box::new(NoopTokenStorage)),
        );
        // Register ag-live so it is already known & hidden on enabled antigravity provider.
        {
            let mut reg = engine.account_registry.lock().unwrap();
            reg.upsert(
                "antigravity",
                "ag-live@gmail.com",
                json_obj! { "email" => "ag-live@gmail.com" },
                now_ms(),
            );
        }

        let snap = json_obj! { "providers" => Json::array() };
        let rescan = engine.rescan_available_accounts(Some(&snap));
        let found = rescan.get("accounts").unwrap().as_array().unwrap();
        let keys: Vec<(&str, &str, &str)> = found
            .iter()
            .map(|a| {
                (
                    a.get_str("providerType").unwrap_or(""),
                    a.get_str("accountKey").unwrap_or(""),
                    a.get_str("reason").unwrap_or(""),
                )
            })
            .collect();

        // Only the two valid Codex accounts on the removed provider appear:
        // - expired Codex/Antigravity/Claude accounts excluded
        // - cached-only Copilot/Cursor excluded
        // - hidden ag-live on enabled Antigravity excluded (not re-enabled or duplicated)
        assert_eq!(found.len(), 2, "unexpected rescan results: {:?}", keys);
        assert!(keys.contains(&("codex", "acct-alice", "provider_removed")));
        assert!(keys.contains(&("codex", "acct-bob", "provider_removed")));

        // Rescan must not mutate config (removedProviders, hiddenAccounts, billing dates, tint).
        let cfg_after_rescan = engine.get_config();
        assert!(!provider_enabled(&cfg_after_rescan, "codex"));
        assert_eq!(
            cfg_after_rescan
                .get("ui")
                .and_then(|u| u.get("hiddenAccounts"))
                .and_then(|v| v.as_array())
                .unwrap()
                .len(),
            1
        );

        // Now add ONLY acct-alice from removed provider codex:
        // - codex is re-enabled and removed from removedProviders
        // - cursor stays removed
        // - acct-bob stays excluded via hiddenAccounts (not shown without permission)
        // - tint, billing date, accountOrder, providerOrder, and antigravity hiddenAccount preserved!
        let (cfg_after_add, changed) = engine
            .prepare_add_account("codex", "acct-alice")
            .unwrap();
        assert!(changed);
        assert!(provider_enabled(&cfg_after_add, "codex"));
        assert!(!provider_enabled(&cfg_after_add, "cursor"));
        let rem_provs: Vec<&str> = cfg_after_add
            .get("ui")
            .and_then(|u| u.get("removedProviders"))
            .and_then(|v| v.as_array())
            .unwrap()
            .iter()
            .filter_map(|x| x.as_str())
            .collect();
        assert_eq!(rem_provs, vec!["cursor"]);
        let hidden: Vec<&str> = cfg_after_add
            .get("ui")
            .and_then(|u| u.get("hiddenAccounts"))
            .and_then(|v| v.as_array())
            .unwrap()
            .iter()
            .filter_map(|x| x.as_str())
            .collect();
        assert!(hidden.contains(&"antigravity:ag-live@gmail.com"));
        assert!(hidden.contains(&"codex:acct-bob"));
        assert!(!hidden.contains(&"codex:acct-alice"));
        assert_eq!(
            cfg_after_add
                .get("providers")
                .and_then(|p| p.get("codex"))
                .and_then(|c| c.get_str("tint")),
            Some("#F59E0B")
        );
        assert_eq!(
            cfg_after_add
                .get("accountSubscriptions")
                .and_then(|s| s.get("codex:acct-alice"))
                .and_then(|c| c.get_str("dueDate")),
            Some("2027-02-15")
        );
        assert_eq!(
            cfg_after_add
                .get("ui")
                .and_then(|u| u.get("accountOrder"))
                .and_then(|o| o.get("codex"))
                .and_then(|a| a.as_array())
                .unwrap()
                .iter()
                .filter_map(|x| x.as_str())
                .collect::<Vec<_>>(),
            vec!["acct-bob", "acct-alice"]
        );

        // Now give Claude a valid unexpired credential -> rescan discovers Claude cleanly offline.
        write_claude_auth(&tmp, "live@claude.ai", future_ms);
        let r_claude = engine.rescan_available_accounts(Some(&snap));
        let claude_items: Vec<&Json> = r_claude
            .get("accounts")
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a.get_str("providerType") == Some("claude"))
            .collect();
        assert_eq!(claude_items.len(), 1);
        assert_eq!(claude_items[0].get_str("email"), Some("live@claude.ai"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    struct TestXorStorage;
    impl TokenStorage for TestXorStorage {
        fn is_available(&self) -> bool {
            true
        }
        fn encrypt(&self, plaintext: &str) -> Option<Vec<u8>> {
            Some(plaintext.as_bytes().iter().map(|b| b ^ 0x5A).collect())
        }
        fn decrypt(&self, ciphertext: &[u8]) -> Option<String> {
            let bytes: Vec<u8> = ciphertext.iter().map(|b| b ^ 0x5A).collect();
            String::from_utf8(bytes).ok()
        }
    }

    #[test]
    fn engine_session_vault_enrichment_dismissal_signin_and_rescan() {
        use crate::core::session_vault::{CredentialSourceKind, SessionMeta, SessionSecret};

        let tmp = std::env::temp_dir().join(format!(
            "luw_eng_vault_test_{}_{}",
            std::process::id(),
            now_ms()
        ));
        let cfg_path = tmp.join("config.json");
        let cache_dir = tmp.join("cache");
        let engine = QuotaEngine::with_paths_and_vault(
            cfg_path.clone(),
            cache_dir.clone(),
            Some(tmp.clone()),
            Some(Box::new(TestXorStorage)),
            Box::new(TestXorStorage),
        );

        let now = now_ms();
        let rec = SessionRecord {
            meta: SessionMeta {
                provider_type: "codex".to_string(),
                account_key: "acct-vaulted".to_string(),
                email: Some("vaulted@example.com".to_string()),
                name: Some("Vaulted User".to_string()),
                source_kind: CredentialSourceKind::VaultOAuth,
                source_path: None,
                source_label: "Usage Watch".to_string(),
                has_refresh_token: true,
                expires_at: Some(now + 3_600_000),
                updated_at: now,
                last_refresh_at: None,
                auth_error: None,
                last_ping: Some(json_obj! {
                    "ok" => true,
                    "verificationState" => "started",
                }),
            },
            secret: SessionSecret {
                access_token: "ey.test.token".to_string(),
                refresh_token: Some("rt_secret_123".to_string()),
                expires_at: Some(now + 3_600_000),
                ..SessionSecret::default()
            },
        };
        assert!(engine.session_vault.upsert(rec.clone()));
        assert!(engine.register_signed_in_account(&rec).is_some());

        // Add a non-pingable cursor account in registry
        {
            let mut reg = engine.account_registry.lock().unwrap();
            reg.upsert(
                "cursor",
                "cursor-user",
                json_obj! { "email" => "c@example.com" },
                now,
            );
        }

        let known = engine.get_known_accounts();
        let codex_acct = known
            .iter()
            .find(|a| a.get_str("accountKey") == Some("acct-vaulted"))
            .expect("signed-in codex account present");
        assert_eq!(codex_acct.get_bool("supportsPing"), Some(true));
        assert_eq!(codex_acct.get_bool("hasPersistentSession"), Some(true));
        assert!(codex_acct.get("sessionAuthError").unwrap().is_null());
        assert_eq!(
            codex_acct
                .get("lastPing")
                .and_then(|p| p.get_str("verificationState")),
            Some("started")
        );

        let cursor_acct = known
            .iter()
            .find(|a| a.get_str("accountKey") == Some("cursor-user"))
            .expect("cursor account present");
        assert_eq!(cursor_acct.get_bool("supportsPing"), Some(false));
        assert_eq!(cursor_acct.get_bool("hasPersistentSession"), Some(false));

        // Disable codex provider -> rescan still surfaces the healthy vaulted account!
        update_config(
            &json_obj! {
                "providers" => json_obj! { "codex" => json_obj! { "enabled" => false } },
            },
            Some(&cfg_path),
        );
        let empty_snap = json_obj! { "providers" => Json::array() };
        let rescan = engine.rescan_available_accounts(Some(&empty_snap));
        let avail = rescan.get("accounts").unwrap().as_array().unwrap();
        assert!(avail.iter().any(|a| {
            a.get_str("providerType") == Some("codex")
                && a.get_str("accountKey") == Some("acct-vaulted")
                && a.get_str("reason") == Some("provider_disabled")
        }));

        // Unsupported provider ping fails cleanly
        let (ping_res, ping_card) = engine.ping_account("cursor", "cursor-user", None);
        assert_eq!(ping_res.get_bool("ok"), Some(false));
        assert_eq!(ping_res.get_str("verificationState"), Some("failed"));
        assert!(ping_card.is_none());

        // Expired access-only session & auth-errored session must report hasPersistentSession = false
        let expired_rec = SessionRecord {
            meta: SessionMeta {
                provider_type: "claude".to_string(),
                account_key: "acct-expired".to_string(),
                email: Some("expired@example.com".to_string()),
                name: None,
                source_kind: CredentialSourceKind::ActiveCliFile,
                source_path: None,
                source_label: "Claude CLI".to_string(),
                has_refresh_token: false,
                expires_at: Some(now - 60_000),
                updated_at: now,
                last_refresh_at: None,
                auth_error: None,
                last_ping: None,
            },
            secret: SessionSecret {
                access_token: "sk-ant-oat01-expired".to_string(),
                refresh_token: None,
                expires_at: Some(now - 60_000),
                ..SessionSecret::default()
            },
        };
        assert!(engine.session_vault.upsert(expired_rec.clone()));
        assert!(engine.register_signed_in_account(&expired_rec).is_some());

        let errored_rec = SessionRecord {
            meta: SessionMeta {
                provider_type: "antigravity".to_string(),
                account_key: "errored@example.com".to_string(),
                email: Some("errored@example.com".to_string()),
                name: None,
                source_kind: CredentialSourceKind::VaultOAuth,
                source_path: None,
                source_label: "Usage Watch".to_string(),
                has_refresh_token: true,
                expires_at: Some(now + 3_600_000),
                updated_at: now,
                last_refresh_at: None,
                auth_error: Some("Session expired · sign in again".to_string()),
                last_ping: None,
            },
            secret: SessionSecret {
                access_token: "ya29.tok".to_string(),
                refresh_token: Some("1//rt".to_string()),
                expires_at: Some(now + 3_600_000),
                ..SessionSecret::default()
            },
        };
        assert!(engine.session_vault.upsert(errored_rec.clone()));
        assert!(engine.register_signed_in_account(&errored_rec).is_some());

        let known_after = engine.get_known_accounts();
        let expired_acct = known_after
            .iter()
            .find(|a| a.get_str("accountKey") == Some("acct-expired"))
            .expect("expired claude account present");
        assert_eq!(expired_acct.get_bool("hasPersistentSession"), Some(false));
        let errored_acct = known_after
            .iter()
            .find(|a| a.get_str("accountKey") == Some("errored@example.com"))
            .expect("errored ag account present");
        assert_eq!(errored_acct.get_bool("hasPersistentSession"), Some(false));
        assert_eq!(
            errored_acct.get_str("sessionAuthError"),
            Some("Session expired · sign in again")
        );

        // Dismissing account purges SessionVault credentials cleanly
        assert!(engine.dismiss_account("codex", "acct-vaulted"));
        assert!(engine.session_vault.get("codex", "acct-vaulted").is_none());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
