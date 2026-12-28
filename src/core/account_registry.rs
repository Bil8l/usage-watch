//! Local Multi-Account Registry & Snapshot Vault
//!
//! Tracks distinct accounts discovered across local CLIs, IDEs, and harnesses
//! (Codex CLI, T3 Code, Antigravity IDE, Claude Code, etc.) with DPAPI-encrypted
//! token storage on Windows and zero plaintext token persistence.

use std::path::PathBuf;
use std::sync::OnceLock;

use crate::json::Json;
use crate::json_obj;
use crate::platform::crypto::{
    aes_256_gcm_decrypt, base64_decode, base64_encode, os_secret_available, os_secret_protect,
    os_secret_unprotect,
};
use crate::utils::{home_dir, read_json_safe, write_json_compact_fast};

pub use crate::utils::{
    decode_jwt_payload, format_account_handle, make_account_card_id, short_hash,
};

const REGISTRY_VERSION: i64 = 1;
pub const MAX_ACCOUNTS_PER_PROVIDER: usize = 24;
const TIMESTAMP_FLUSH_INTERVAL_MS: i64 = 15 * 60 * 1000;

fn json_equal_ignoring_keys(a: &Json, b: &Json, ignored: &[&str]) -> bool {
    match (a, b) {
        (Json::Obj(ao), Json::Obj(bo)) => {
            let mut a_count = 0usize;
            for (k, av) in ao {
                if ignored.contains(&k.as_str()) {
                    continue;
                }
                a_count += 1;
                let Some(bv) = b.get(k) else {
                    return false;
                };
                if k == "lastSnapshot" {
                    if !json_equal_ignoring_keys(av, bv, &["fetchedAt", "updatedAt"]) {
                        return false;
                    }
                } else if av != bv {
                    return false;
                }
            }
            let b_count = bo
                .iter()
                .filter(|(k, _)| !ignored.contains(&k.as_str()))
                .count();
            a_count == b_count
        }
        _ => a == b,
    }
}

fn entry_materially_equal(prev: &Json, next: &Json) -> bool {
    json_equal_ignoring_keys(
        prev,
        next,
        &["lastSeenAt", "lastLiveAt", "isActiveNow", "encryptedToken"],
    )
}

#[cfg(windows)]
static ELECTRON_OSCRYPT_KEY: OnceLock<Option<Vec<u8>>> = OnceLock::new();

#[cfg(windows)]
fn load_electron_oscrypt_key() -> Option<&'static [u8]> {
    ELECTRON_OSCRYPT_KEY
        .get_or_init(|| {
            let app_data = std::env::var("APPDATA")
                .ok()
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home_dir().join("AppData").join("Roaming"));
            for dir_name in ["usage-watch", "Usage Watch", "UsageWatch"] {
                let local_state = read_json_safe(&app_data.join(dir_name).join("Local State"));
                let Some(enc_b64) = local_state
                    .as_ref()
                    .and_then(|j| j.get("os_crypt"))
                    .and_then(|c| c.get_str("encrypted_key"))
                else {
                    continue;
                };
                let Some(key_buf) = base64_decode(enc_b64) else {
                    continue;
                };
                if key_buf.len() <= 5 || &key_buf[0..5] != b"DPAPI" {
                    continue;
                }
                if let Some(master_key) = crate::platform::crypto::dpapi_unprotect(&key_buf[5..]) {
                    if master_key.len() == 32 {
                        return Some(master_key);
                    }
                }
            }
            None
        })
        .as_deref()
}

#[cfg(windows)]
fn decrypt_electron_v10_bytes(ciphertext: &[u8]) -> Option<String> {
    if ciphertext.len() <= 31 {
        return None;
    }
    if &ciphertext[0..3] != b"v10" && &ciphertext[0..3] != b"v11" {
        return None;
    }
    let key = load_electron_oscrypt_key()?;
    let iv = &ciphertext[3..15];
    let body = &ciphertext[15..ciphertext.len() - 16];
    let tag = &ciphertext[ciphertext.len() - 16..];
    let plain = aes_256_gcm_decrypt(key, iv, body, tag)?;
    String::from_utf8(plain).ok()
}

#[cfg(not(windows))]
fn decrypt_electron_v10_bytes(_ciphertext: &[u8]) -> Option<String> {
    let _ = (&home_dir, &aes_256_gcm_decrypt, &OnceLock::<()>::new);
    None
}

pub trait TokenStorage: Send + Sync {
    fn is_available(&self) -> bool;
    fn encrypt(&self, plaintext: &str) -> Option<Vec<u8>>;
    fn decrypt(&self, ciphertext: &[u8]) -> Option<String>;
}

/// Cross-platform OS-backed secret token storage:
/// Windows DPAPI, macOS Keychain + AES-256-GCM, Linux Secret Service + AES-256-GCM.
pub struct DpapiTokenStorage;

impl TokenStorage for DpapiTokenStorage {
    fn is_available(&self) -> bool {
        os_secret_available()
    }

    fn encrypt(&self, plaintext: &str) -> Option<Vec<u8>> {
        os_secret_protect(plaintext.as_bytes())
    }

    fn decrypt(&self, ciphertext: &[u8]) -> Option<String> {
        // Support existing Windows Electron safeStorage (Chromium OSCrypt v10/v11) tokens seamlessly
        if let Some(plain) = decrypt_electron_v10_bytes(ciphertext) {
            return Some(plain);
        }
        let bytes = os_secret_unprotect(ciphertext)?;
        String::from_utf8(bytes).ok()
    }
}

pub struct NoopTokenStorage;

impl TokenStorage for NoopTokenStorage {
    fn is_available(&self) -> bool {
        false
    }

    fn encrypt(&self, _plaintext: &str) -> Option<Vec<u8>> {
        None
    }

    fn decrypt(&self, _ciphertext: &[u8]) -> Option<String> {
        None
    }
}

pub struct AccountRegistry {
    file_path: PathBuf,
    storage: Option<Box<dyn TokenStorage>>,
    data: Option<Json>,
    persist: bool,
    dirty: bool,
    timestamp_dirty: bool,
    last_saved_ms: i64,
    dirty_upserts: Vec<(String, String, Json, i64)>,
}

impl AccountRegistry {
    pub fn new(cache_dir: PathBuf, storage: Option<Box<dyn TokenStorage>>) -> Self {
        let file_path = cache_dir.join("accounts_registry.json");
        Self {
            file_path,
            storage,
            data: None,
            persist: true,
            dirty: false,
            timestamp_dirty: false,
            last_saved_ms: 0,
            dirty_upserts: Vec::new(),
        }
    }

    pub fn with_file_path(file_path: PathBuf, storage: Option<Box<dyn TokenStorage>>) -> Self {
        Self {
            file_path,
            storage,
            data: None,
            persist: true,
            dirty: false,
            timestamp_dirty: false,
            last_saved_ms: 0,
            dirty_upserts: Vec::new(),
        }
    }

    /// Creates an in-memory working copy seeded from existing entries.
    /// Never writes to disk (avoiding plaintext token temp files) and records
    /// only actual `upsert()` patches so callers can merge cleanly into the canonical registry.
    pub fn in_memory(entries: &[Json]) -> Self {
        let mut accounts_obj = Json::object();
        for e in entries {
            if let (Some(pt), Some(ak)) = (e.get_str("providerType"), e.get_str("accountKey")) {
                accounts_obj.set(Self::make_store_key(pt, ak), e.clone());
            }
        }
        let doc = json_obj! {
            "version" => REGISTRY_VERSION,
            "accounts" => accounts_obj,
        };
        Self {
            file_path: PathBuf::new(),
            storage: None,
            data: Some(doc),
            persist: false,
            dirty: false,
            timestamp_dirty: false,
            last_saved_ms: 0,
            dirty_upserts: Vec::new(),
        }
    }

    pub fn take_dirty_upserts(&mut self) -> Vec<(String, String, Json, i64)> {
        std::mem::take(&mut self.dirty_upserts)
    }

    fn make_store_key(provider_type: &str, account_key: &str) -> String {
        format!("{}:{}", provider_type, account_key)
    }

    pub fn load(&mut self) {
        if self.data.is_some() {
            return;
        }
        let raw = read_json_safe(&self.file_path);
        let mut migrate = false;
        let loaded = if let Some(ref obj) = raw {
            if let Some(accounts) = obj.get("accounts").filter(|v| v.is_object()) {
                let mut accounts_clone = accounts.clone();
                if let Some(entries) = accounts_clone.as_object_mut() {
                    for (_key, entry) in entries.iter_mut() {
                        if !entry.is_object() {
                            continue;
                        }
                        let has_plain_token = entry
                            .get("token")
                            .map(|v| match v {
                                Json::Null | Json::Bool(false) => false,
                                Json::Str(s) => !s.is_empty(),
                                _ => true,
                            })
                            .unwrap_or(false);

                        if has_plain_token {
                            migrate = true;
                            entry.remove("encryptedToken");
                        } else if let Some(enc_b64) = entry
                            .get_str("encryptedToken")
                            .filter(|s| !s.is_empty())
                            .map(str::to_string)
                        {
                            if let Some(ref st) = self.storage {
                                let decrypted = base64_decode(&enc_b64)
                                    .and_then(|bytes| st.decrypt(&bytes));
                                match decrypted {
                                    Some(tok) => entry.set("token", Json::Str(tok)),
                                    None => entry.set("token", Json::Null),
                                }
                            }
                        }
                    }
                }
                json_obj! {
                    "version" => REGISTRY_VERSION,
                    "accounts" => accounts_clone,
                }
            } else {
                json_obj! {
                    "version" => REGISTRY_VERSION,
                    "accounts" => Json::object(),
                }
            }
        } else {
            json_obj! {
                "version" => REGISTRY_VERSION,
                "accounts" => Json::object(),
            }
        };

        self.data = Some(loaded);
        if migrate {
            self.save();
        }
    }

    pub fn save(&mut self) -> bool {
        if !self.persist {
            return true;
        }
        let Some(ref mut data) = self.data else {
            return false;
        };

        let mut serialized_accounts = Json::object();
        if let Some(entries) = data
            .get_mut("accounts")
            .and_then(|a| a.as_object_mut())
        {
            for (key, entry) in entries.iter_mut() {
                if !entry.is_object() {
                    continue;
                }
                let plain_token = entry
                    .get_str("token")
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);

                let mut record = entry.clone();
                record.remove("token");

                let has_encrypted = record
                    .get_str("encryptedToken")
                    .map(|s| !s.is_empty())
                    .unwrap_or(false);

                if let (Some(tok), false, Some(ref st)) =
                    (plain_token, has_encrypted, &self.storage)
                {
                    if st.is_available() {
                        if let Some(cipher) = st.encrypt(&tok) {
                            let b64 = base64_encode(&cipher);
                            record.set("encryptedToken", Json::Str(b64.clone()));
                            entry.set("encryptedToken", Json::Str(b64));
                        }
                    }
                }

                serialized_accounts.set(key.clone(), record);
            }
        }

        let payload = json_obj! {
            "version" => REGISTRY_VERSION,
            "accounts" => serialized_accounts,
        };
        let ok = write_json_compact_fast(&self.file_path, &payload);
        if ok {
            self.dirty = false;
            self.timestamp_dirty = false;
            self.last_saved_ms = crate::time::now_ms();
        }
        ok
    }

    pub fn save_if_dirty(&mut self, now: i64) -> bool {
        if !self.persist {
            return true;
        }
        if self.dirty {
            return self.save();
        }
        if self.timestamp_dirty
            && (self.last_saved_ms == 0 || (now - self.last_saved_ms) >= TIMESTAMP_FLUSH_INTERVAL_MS)
        {
            return self.save();
        }
        true
    }

    pub fn flush_if_pending(&mut self) -> bool {
        if !self.persist || (!self.dirty && !self.timestamp_dirty) {
            return true;
        }
        self.save()
    }

    pub fn get(&mut self, provider_type: &str, account_key: &str) -> Option<Json> {
        self.load();
        let key = Self::make_store_key(provider_type, account_key);
        self.data
            .as_ref()
            .and_then(|d| d.get("accounts"))
            .and_then(|a| a.get(&key))
            .cloned()
    }

    pub fn list_by_provider(
        &mut self,
        provider_type: &str,
        include_dismissed: bool,
    ) -> Vec<Json> {
        self.load();
        let mut out: Vec<Json> = Vec::new();
        if let Some(entries) = self
            .data
            .as_ref()
            .and_then(|d| d.get("accounts"))
            .and_then(|a| a.as_object())
        {
            for (_k, entry) in entries {
                if entry.get_str("providerType") != Some(provider_type) {
                    continue;
                }
                if !include_dismissed && entry.get_bool("dismissed") == Some(true) {
                    continue;
                }
                out.push(entry.clone());
            }
        }
        out.sort_by(|a, b| {
            let ta = a
                .get_i64("lastLiveAt")
                .filter(|&v| v != 0)
                .or_else(|| a.get_i64("lastSeenAt"))
                .unwrap_or(0);
            let tb = b
                .get_i64("lastLiveAt")
                .filter(|&v| v != 0)
                .or_else(|| b.get_i64("lastSeenAt"))
                .unwrap_or(0);
            tb.cmp(&ta)
        });
        out
    }

    pub fn list_dismissed(&mut self) -> Vec<(String, String)> {
        self.load();
        let mut out = Vec::new();
        if let Some(entries) = self
            .data
            .as_ref()
            .and_then(|d| d.get("accounts"))
            .and_then(|a| a.as_object())
        {
            for (_k, entry) in entries {
                if entry.get_bool("dismissed") == Some(true) {
                    if let (Some(pt), Some(ak)) = (
                        entry.get_str("providerType"),
                        entry.get_str("accountKey"),
                    ) {
                        out.push((pt.to_string(), ak.to_string()));
                    }
                }
            }
        }
        out
    }

    pub fn upsert(
        &mut self,
        provider_type: &str,
        account_key: &str,
        patch: Json,
        now: i64,
    ) -> Option<Json> {
        self.upsert_inner(provider_type, account_key, patch, now, true)
    }

    /// Updates the in-memory registry without immediately flushing to disk.
    /// Call `save_if_dirty(now)` once after a batch of upserts.
    pub fn upsert_deferred(
        &mut self,
        provider_type: &str,
        account_key: &str,
        patch: Json,
        now: i64,
    ) -> Option<Json> {
        self.upsert_inner(provider_type, account_key, patch, now, false)
    }

    fn upsert_inner(
        &mut self,
        provider_type: &str,
        account_key: &str,
        patch: Json,
        now: i64,
        save_now: bool,
    ) -> Option<Json> {
        if provider_type.is_empty() || account_key.is_empty() {
            return None;
        }
        self.load();
        let key = Self::make_store_key(provider_type, account_key);

        let prev = self
            .data
            .as_ref()
            .and_then(|d| d.get("accounts"))
            .and_then(|a| a.get(&key))
            .cloned();

        // A refresh in flight must never put back a removed session or its token.
        if let Some(ref p) = prev {
            if p.get_bool("dismissed") == Some(true) {
                return None;
            }
        }

        let prev_token = prev.as_ref().and_then(|p| p.get("token")).cloned();
        let mut next = prev.clone().unwrap_or_else(|| {
            json_obj! {
                "providerType" => provider_type,
                "accountKey" => account_key,
                "firstSeenAt" => now,
                "dismissed" => false,
            }
        });

        let patch_has_token = patch.has_key("token");
        let patch_token = patch.get("token").cloned();
        let patch_live = patch
            .get("lastSnapshot")
            .and_then(|s| s.get_str("status"))
            == Some("live");

        if !self.persist {
            self.dirty_upserts.push((
                provider_type.to_string(),
                account_key.to_string(),
                patch.clone(),
                now,
            ));
        }

        if let Some(entries) = patch.as_object() {
            for (k, v) in entries {
                next.set(k.clone(), v.clone());
            }
        }

        next.set("providerType", Json::Str(provider_type.to_string()));
        next.set("accountKey", Json::Str(account_key.to_string()));
        next.set("lastSeenAt", Json::from(now));
        next.set("dismissed", Json::Bool(false));

        if patch_live {
            next.set("lastLiveAt", Json::from(now));
        }
        next.remove("isActiveNow");

        let token_rotated = patch_has_token && patch_token != prev_token && self.storage.is_some();
        if token_rotated {
            next.remove("encryptedToken");
        }

        let materially_changed = match prev.as_ref() {
            None => true,
            Some(p) => token_rotated || !entry_materially_equal(p, &next),
        };

        if let Some(accounts) = self.data.as_mut().and_then(|d| d.get_mut("accounts")) {
            accounts.set(key, next.clone());
        }

        let pruned = self.prune_provider(provider_type);
        if materially_changed || pruned {
            self.dirty = true;
        } else {
            self.timestamp_dirty = true;
        }

        if save_now && self.dirty {
            self.save();
        }

        // Return the saved record (including newly computed encryptedToken if any).
        let key2 = Self::make_store_key(provider_type, account_key);
        self.data
            .as_ref()
            .and_then(|d| d.get("accounts"))
            .and_then(|a| a.get(&key2))
            .cloned()
            .or(Some(next))
    }

    pub fn dismiss(&mut self, provider_type: &str, account_key: &str) -> bool {
        if provider_type.is_empty() || account_key.is_empty() {
            return false;
        }
        self.load();
        let key = Self::make_store_key(provider_type, account_key);
        let previous = self
            .data
            .as_ref()
            .and_then(|d| d.get("accounts"))
            .and_then(|a| a.get(&key))
            .cloned();

        // Keep only the identity needed to ignore future discovery of this session.
        if let Some(accounts) = self.data.as_mut().and_then(|d| d.get_mut("accounts")) {
            accounts.set(
                key.clone(),
                json_obj! {
                    "providerType" => provider_type,
                    "accountKey" => account_key,
                    "dismissed" => true,
                },
            );
        }

        if self.save() {
            return true;
        }

        if let Some(accounts) = self.data.as_mut().and_then(|d| d.get_mut("accounts")) {
            match previous {
                Some(prev) => accounts.set(key, prev),
                None => {
                    accounts.remove(&key);
                }
            }
        }
        false
    }

    pub fn restore(&mut self, provider_type: &str, account_key: &str) -> bool {
        self.load();
        let key = Self::make_store_key(provider_type, account_key);
        let previous = self
            .data
            .as_ref()
            .and_then(|d| d.get("accounts"))
            .and_then(|a| a.get(&key))
            .cloned();

        let is_dismissed = previous
            .as_ref()
            .and_then(|p| p.get_bool("dismissed"))
            == Some(true);
        if !is_dismissed {
            return false;
        }

        if let Some(accounts) = self.data.as_mut().and_then(|d| d.get_mut("accounts")) {
            accounts.remove(&key);
        }

        if self.save() {
            return true;
        }

        if let (Some(accounts), Some(prev)) = (
            self.data.as_mut().and_then(|d| d.get_mut("accounts")),
            previous,
        ) {
            accounts.set(key, prev);
        }
        false
    }

    pub fn rename(&mut self, provider_type: &str, account_key: &str, alias: &str) -> bool {
        if provider_type.trim().is_empty() || account_key.trim().is_empty() {
            return false;
        }
        self.load();
        let key = Self::make_store_key(provider_type, account_key);
        let cleaned: String = alias.trim().chars().take(48).collect();
        let exists = self
            .data
            .as_ref()
            .and_then(|d| d.get("accounts"))
            .and_then(|a| a.get(&key))
            .is_some();
        if !exists {
            // Create a minimal registry record so single-account providers (e.g. Claude Pro/Max)
            // can always persist a custom nickname even before a full upsert has occurred.
            let now = crate::time::now_ms();
            let entry = json_obj! {
                "providerType" => provider_type,
                "accountKey" => account_key,
                "alias" => cleaned,
                "dismissed" => false,
                "firstSeenAt" => now,
                "lastSeenAt" => now,
                "lastLiveAt" => now,
            };
            if let Some(accounts) = self
                .data
                .as_mut()
                .and_then(|d| d.get_mut("accounts"))
                .filter(|v| v.is_object())
            {
                accounts.set(key, entry);
            }
            self.save();
            return true;
        }
        if let Some(entry) = self
            .data
            .as_mut()
            .and_then(|d| d.get_mut("accounts"))
            .and_then(|a| a.get_mut(&key))
        {
            entry.set("alias", Json::Str(cleaned));
        }
        self.save();
        true
    }

    fn prune_provider(&mut self, provider_type: &str) -> bool {
        let list = self.list_by_provider(provider_type, false);
        if list.len() <= MAX_ACCOUNTS_PER_PROVIDER {
            return false;
        }
        let to_drop: Vec<String> = list
            .iter()
            .skip(MAX_ACCOUNTS_PER_PROVIDER)
            .filter_map(|item| item.get_str("accountKey"))
            .map(|ak| Self::make_store_key(provider_type, ak))
            .collect();
        let dropped = !to_drop.is_empty();
        if let Some(accounts) = self.data.as_mut().and_then(|d| d.get_mut("accounts")) {
            for k in to_drop {
                accounts.remove(&k);
            }
        }
        dropped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(prefix: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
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
            Some(format!("wrapped-{}", plaintext).into_bytes())
        }
        fn decrypt(&self, ciphertext: &[u8]) -> Option<String> {
            let s = String::from_utf8(ciphertext.to_vec()).ok()?;
            s.strip_prefix("wrapped-").map(str::to_string)
        }
    }

    struct FailingEncryptStorage;
    impl TokenStorage for FailingEncryptStorage {
        fn is_available(&self) -> bool {
            true
        }
        fn encrypt(&self, _plaintext: &str) -> Option<Vec<u8>> {
            None
        }
        fn decrypt(&self, _ciphertext: &[u8]) -> Option<String> {
            None
        }
    }

    fn read_demo(file_path: &PathBuf) -> Json {
        let raw = fs::read_to_string(file_path).unwrap();
        let parsed = Json::parse(&raw).unwrap();
        parsed
            .get("accounts")
            .and_then(|a| a.get("codex:demo"))
            .cloned()
            .unwrap()
    }

    #[test]
    fn migrates_rotates_and_removes_remembered_credentials() {
        let dir = temp_dir("uw_reg_migrate");
        let file_path = dir.join("registry.json");

        let seed = json_obj! {
            "accounts" => json_obj! {
                "codex:demo" => json_obj! {
                    "providerType" => "codex",
                    "accountKey" => "demo",
                    "token" => "old",
                }
            }
        };
        fs::write(&file_path, seed.to_string_compact()).unwrap();

        let mut registry =
            AccountRegistry::with_file_path(file_path.clone(), Some(Box::new(MockStorage)));
        assert_eq!(
            registry
                .get("codex", "demo")
                .and_then(|e| e.get_str("token").map(str::to_string))
                .as_deref(),
            Some("old")
        );
        let on_disk = read_demo(&file_path);
        assert!(on_disk.get_str("encryptedToken").is_some());
        assert!(on_disk.get("token").is_none());

        registry.upsert("codex", "demo", json_obj! { "token" => "rotated" }, 1000);
        // Rename via a registry without storage must preserve encryptedToken
        let mut no_storage = AccountRegistry::with_file_path(file_path.clone(), None);
        assert!(no_storage.rename("codex", "demo", "Work"));

        let mut reopened =
            AccountRegistry::with_file_path(file_path.clone(), Some(Box::new(MockStorage)));
        assert_eq!(
            reopened
                .get("codex", "demo")
                .and_then(|e| e.get_str("token").map(str::to_string))
                .as_deref(),
            Some("rotated")
        );
        assert_eq!(
            reopened
                .get("codex", "demo")
                .and_then(|e| e.get_str("alias").map(str::to_string))
                .as_deref(),
            Some("Work")
        );

        let mut for_dismiss =
            AccountRegistry::with_file_path(file_path.clone(), Some(Box::new(MockStorage)));
        assert!(for_dismiss.dismiss("codex", "demo"));
        let after_dismiss = read_demo(&file_path);
        assert!(after_dismiss.get("encryptedToken").is_none());
        assert!(after_dismiss.get("token").is_none());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_plaintext_fallback_when_encryption_unavailable_or_fails() {
        let dir = temp_dir("uw_reg_no_plain");
        let file_path = dir.join("registry.json");

        let backends: Vec<Option<Box<dyn TokenStorage>>> = vec![
            None,
            Some(Box::new(NoopTokenStorage)),
            Some(Box::new(FailingEncryptStorage)),
        ];

        for backend in backends {
            let mut registry = AccountRegistry::with_file_path(file_path.clone(), backend);
            registry.upsert(
                "codex",
                "demo",
                json_obj! { "token" => "local-only" },
                2000,
            );
            assert_eq!(
                registry
                    .get("codex", "demo")
                    .and_then(|e| e.get_str("token").map(str::to_string))
                    .as_deref(),
                Some("local-only")
            );
            let on_disk = read_demo(&file_path);
            assert!(on_disk.get("token").is_none());
            assert!(on_disk.get("encryptedToken").is_none());
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn removal_survives_rediscovery_and_restart_until_restored() {
        let dir = temp_dir("uw_reg_dismiss");
        let file_path = dir.join("registry.json");

        let mut registry =
            AccountRegistry::with_file_path(file_path.clone(), Some(Box::new(MockStorage)));
        registry.upsert(
            "codex",
            "demo",
            json_obj! {
                "token" => "secret",
                "alias" => "Work",
                "lastSnapshot" => json_obj! { "status" => "live" },
            },
            3000,
        );
        assert!(registry.dismiss("codex", "demo"));
        assert!(registry
            .upsert(
                "codex",
                "demo",
                json_obj! { "token" => "late", "isActiveNow" => true },
                3001
            )
            .is_none());

        let mut restarted =
            AccountRegistry::with_file_path(file_path.clone(), Some(Box::new(MockStorage)));
        assert!(restarted.list_by_provider("codex", false).is_empty());
        assert!(restarted
            .upsert(
                "codex",
                "demo",
                json_obj! { "token" => "new", "isActiveNow" => true },
                3002
            )
            .is_none());

        let on_disk = read_demo(&file_path);
        assert_eq!(
            on_disk,
            json_obj! {
                "providerType" => "codex",
                "accountKey" => "demo",
                "dismissed" => true,
            }
        );

        assert!(restarted.restore("codex", "demo"));
        let mut after_restore =
            AccountRegistry::with_file_path(file_path.clone(), Some(Box::new(MockStorage)));
        let restored_entry = after_restore
            .upsert("codex", "demo", json_obj! { "token" => "new" }, 3003)
            .unwrap();
        assert_eq!(restored_entry.get_str("token"), Some("new"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_account_tracking_rename_dismiss_and_dpapi() {
        let dir = temp_dir("uw_reg_multi");
        let mut reg = AccountRegistry::new(dir.clone(), Some(Box::new(DpapiTokenStorage)));
        let now = 1_797_163_200_000i64;

        reg.upsert(
            "codex",
            "acct-1",
            json_obj! {
                "email" => "one@example.com",
                "sourceLabel" => "Codex CLI",
                "isActiveNow" => true,
                "token" => "dpapi-secret-1",
            },
            now - 5000,
        );
        reg.upsert(
            "codex",
            "acct-2",
            json_obj! {
                "email" => "two@example.com",
                "sourceLabel" => "T3 Code",
                "isActiveNow" => true,
            },
            now,
        );

        let list = reg.list_by_provider("codex", false);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].get_str("accountKey"), Some("acct-2"));

        assert!(reg.rename("codex", "acct-2", "Work Codex"));
        assert_eq!(
            reg.get("codex", "acct-2")
                .and_then(|e| e.get_str("alias").map(str::to_string))
                .as_deref(),
            Some("Work Codex")
        );

        // Verify OS secret storage round-trip across reopen (and zero plaintext if unavailable in headless CI)
        let mut reg2 = AccountRegistry::new(dir.clone(), Some(Box::new(DpapiTokenStorage)));
        let reopened_tok = reg2
            .get("codex", "acct-1")
            .and_then(|e| e.get_str("token").map(str::to_string));
        if DpapiTokenStorage.is_available() {
            assert_eq!(reopened_tok.as_deref(), Some("dpapi-secret-1"));
        } else {
            assert!(reopened_tok.is_none());
        }

        assert!(reg2.dismiss("codex", "acct-1"));
        let remaining = reg2.list_by_provider("codex", false);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].get_str("accountKey"), Some("acct-2"));

        let _ = fs::remove_dir_all(&dir);
    }
}
