//! Encrypted Persistent Multi-Account Session Vault (`cache/session_vault.json`).
//!
//! Stores OAuth refreshable credentials separately from `accounts_registry.json`,
//! keeping metadata in cleartext JSON while encrypting all sensitive token material
//! (`SessionSecret`) into `encryptedBlob` via the OS-backed `TokenStorage`
//! (Windows DPAPI, macOS Keychain + AES-256-GCM, Linux Secret Service + AES-256-GCM).
//!
//! Security invariants:
//! - Refuses to write plaintext secrets to disk if encryption is unavailable or fails.
//! - Redacts all secret fields in `Debug` output.
//! - Provides per-account locks (`with_account_lock`) that NEVER hold the vault's
//!   internal mutex across network or disk I/O.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::core::account_registry::TokenStorage;
use crate::json::Json;
use crate::json_obj;
use crate::platform::crypto::{base64_decode, base64_encode};
use crate::time::now_ms;
use crate::utils::{read_json_safe, write_json_safe};

const VAULT_VERSION: i64 = 1;

fn non_empty_str(val: Option<&str>) -> Option<String> {
    val.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CredentialSourceKind {
    VaultOAuth,
    ActiveCliFile,
    ExternalProfile,
    OsKeyring,
}

impl CredentialSourceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            CredentialSourceKind::VaultOAuth => "vault_oauth",
            CredentialSourceKind::ActiveCliFile => "active_cli_file",
            CredentialSourceKind::ExternalProfile => "external_profile",
            CredentialSourceKind::OsKeyring => "os_keyring",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim() {
            "vault_oauth" => Some(CredentialSourceKind::VaultOAuth),
            "active_cli_file" => Some(CredentialSourceKind::ActiveCliFile),
            "external_profile" => Some(CredentialSourceKind::ExternalProfile),
            "os_keyring" => Some(CredentialSourceKind::OsKeyring),
            _ => None,
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        Self::parse(s).unwrap_or(CredentialSourceKind::ExternalProfile)
    }

    fn priority(&self) -> u8 {
        match self {
            CredentialSourceKind::VaultOAuth => 3,
            CredentialSourceKind::ActiveCliFile => 2,
            CredentialSourceKind::ExternalProfile => 1,
            CredentialSourceKind::OsKeyring => 1,
        }
    }
}

/// Sensitive session tokens and OAuth client parameters.
///
/// Serialized to JSON ONLY in memory and encrypted into `encryptedBlob` before writing
/// to disk. Never stored in plaintext.
#[derive(Clone, Default, PartialEq)]
pub struct SessionSecret {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub id_token: Option<String>,
    pub expires_at: Option<i64>,
    pub refresh_expires_at: Option<i64>,
    pub client_id: Option<String>,
    pub client_secret: Option<String>,
    pub token_uri: Option<String>,
    pub account_id: Option<String>,
    pub organization_id: Option<String>,
    pub project_id: Option<String>,
    pub scopes: Vec<String>,
    pub subscription_type: Option<String>,
    pub raw_extra: Option<Json>,
}

impl fmt::Debug for SessionSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionSecret")
            .field(
                "access_token",
                &if self.access_token.is_empty() {
                    ""
                } else {
                    "[REDACTED]"
                },
            )
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("id_token", &self.id_token.as_ref().map(|_| "[REDACTED]"))
            .field("expires_at", &self.expires_at)
            .field("refresh_expires_at", &self.refresh_expires_at)
            .field("client_id", &self.client_id)
            .field(
                "client_secret",
                &self.client_secret.as_ref().map(|_| "[REDACTED]"),
            )
            .field("token_uri", &self.token_uri)
            .field("account_id", &self.account_id)
            .field("organization_id", &self.organization_id)
            .field("project_id", &self.project_id)
            .field("scopes", &self.scopes)
            .field("subscription_type", &self.subscription_type)
            .field("raw_extra", &self.raw_extra.as_ref().map(|_| "[EXTRA]"))
            .finish()
    }
}

impl SessionSecret {
    pub fn has_refresh_token(&self) -> bool {
        self.refresh_token
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty())
    }

    pub fn to_json(&self) -> Json {
        let scopes_arr: Vec<Json> = self.scopes.iter().cloned().map(Json::Str).collect();
        json_obj! {
            "accessToken" => self.access_token.clone(),
            "refreshToken" => self.refresh_token.clone(),
            "idToken" => self.id_token.clone(),
            "expiresAt" => self.expires_at,
            "refreshExpiresAt" => self.refresh_expires_at,
            "clientId" => self.client_id.clone(),
            "clientSecret" => self.client_secret.clone(),
            "tokenUri" => self.token_uri.clone(),
            "accountId" => self.account_id.clone(),
            "organizationId" => self.organization_id.clone(),
            "projectId" => self.project_id.clone(),
            "scopes" => Json::Arr(scopes_arr),
            "subscriptionType" => self.subscription_type.clone(),
            "rawExtra" => self.raw_extra.clone().unwrap_or(Json::Null),
        }
    }

    pub fn from_json(v: &Json) -> Option<Self> {
        if !v.is_object() {
            return None;
        }
        let access_token = non_empty_str(v.get_str("accessToken"))?;
        let scopes = v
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
        let raw_extra = v.get("rawExtra").filter(|x| !x.is_null()).cloned();
        Some(Self {
            access_token,
            refresh_token: non_empty_str(v.get_str("refreshToken")),
            id_token: non_empty_str(v.get_str("idToken")),
            expires_at: v.get_i64("expiresAt").filter(|&t| t > 0),
            refresh_expires_at: v.get_i64("refreshExpiresAt").filter(|&t| t > 0),
            client_id: non_empty_str(v.get_str("clientId")),
            client_secret: non_empty_str(v.get_str("clientSecret")),
            token_uri: non_empty_str(v.get_str("tokenUri")),
            account_id: non_empty_str(v.get_str("accountId")),
            organization_id: non_empty_str(v.get_str("organizationId")),
            project_id: non_empty_str(v.get_str("projectId")),
            scopes,
            subscription_type: non_empty_str(v.get_str("subscriptionType")),
            raw_extra,
        })
    }
}

/// Cleartext non-secret session metadata persisted in `session_vault.json`.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionMeta {
    pub provider_type: String,
    pub account_key: String,
    pub email: Option<String>,
    pub name: Option<String>,
    pub source_kind: CredentialSourceKind,
    pub source_path: Option<PathBuf>,
    pub source_label: String,
    pub has_refresh_token: bool,
    pub expires_at: Option<i64>,
    pub updated_at: i64,
    pub last_refresh_at: Option<i64>,
    pub auth_error: Option<String>,
    pub last_ping: Option<Json>,
}

impl SessionMeta {
    pub fn to_json(&self) -> Json {
        let source_path_str = self
            .source_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        json_obj! {
            "providerType" => self.provider_type.clone(),
            "accountKey" => self.account_key.clone(),
            "email" => self.email.clone(),
            "name" => self.name.clone(),
            "sourceKind" => self.source_kind.as_str(),
            "sourcePath" => source_path_str,
            "sourceLabel" => self.source_label.clone(),
            "hasRefreshToken" => self.has_refresh_token,
            "expiresAt" => self.expires_at,
            "updatedAt" => self.updated_at,
            "lastRefreshAt" => self.last_refresh_at,
            "authError" => self.auth_error.clone(),
            "lastPing" => self.last_ping.clone().unwrap_or(Json::Null),
        }
    }

    pub fn from_json(v: &Json) -> Option<Self> {
        if !v.is_object() {
            return None;
        }
        let provider_type = non_empty_str(v.get_str("providerType"))?;
        let account_key = non_empty_str(v.get_str("accountKey"))?;
        let source_kind = v
            .get_str("sourceKind")
            .map(CredentialSourceKind::from_str_lossy)
            .unwrap_or(CredentialSourceKind::ExternalProfile);
        let source_path = non_empty_str(v.get_str("sourcePath")).map(PathBuf::from);
        let source_label = non_empty_str(v.get_str("sourceLabel")).unwrap_or_default();
        let has_refresh_token = v.get_bool("hasRefreshToken").unwrap_or(false);
        let expires_at = v.get_i64("expiresAt").filter(|&t| t > 0);
        let updated_at = v.get_i64("updatedAt").unwrap_or(0);
        let last_refresh_at = v.get_i64("lastRefreshAt").filter(|&t| t > 0);
        let auth_error = non_empty_str(v.get_str("authError"));
        let last_ping = v.get("lastPing").filter(|x| !x.is_null()).cloned();

        Some(Self {
            provider_type,
            account_key,
            email: non_empty_str(v.get_str("email")),
            name: non_empty_str(v.get_str("name")),
            source_kind,
            source_path,
            source_label,
            has_refresh_token,
            expires_at,
            updated_at,
            last_refresh_at,
            auth_error,
            last_ping,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionRecord {
    pub meta: SessionMeta,
    pub secret: SessionSecret,
}

#[derive(Clone)]
struct StoredSession {
    meta: SessionMeta,
    secret: Option<SessionSecret>,
    encrypted_blob: String,
}

#[derive(Default)]
struct VaultState {
    loaded: bool,
    entries: HashMap<String, StoredSession>,
}

pub struct SessionVault {
    file_path: PathBuf,
    storage: Box<dyn TokenStorage>,
    inner: Mutex<VaultState>,
    account_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl SessionVault {
    pub fn make_key(provider_type: &str, account_key: &str) -> String {
        format!("{}:{}", provider_type.trim(), account_key.trim())
    }

    pub fn new(cache_dir: PathBuf, storage: Box<dyn TokenStorage>) -> Self {
        Self::with_file_path(cache_dir.join("session_vault.json"), storage)
    }

    pub fn with_file_path(file_path: PathBuf, storage: Box<dyn TokenStorage>) -> Self {
        Self {
            file_path,
            storage,
            inner: Mutex::new(VaultState::default()),
            account_locks: Mutex::new(HashMap::new()),
        }
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    /// Acquires a per-account mutex without holding the vault's global `inner` lock,
    /// allowing concurrent refreshes and pings across distinct accounts while strictly
    /// serializing rotating-token refreshes for the same `(provider, account_key)`.
    pub fn with_account_lock<T>(
        &self,
        provider: &str,
        account_key: &str,
        f: impl FnOnce() -> T,
    ) -> T {
        let key = Self::make_key(provider, account_key);
        let acct_lock = {
            let mut map = self
                .account_locks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            Arc::clone(
                map.entry(key)
                    .or_insert_with(|| Arc::new(Mutex::new(()))),
            )
        };
        let _guard = acct_lock.lock().unwrap_or_else(|e| e.into_inner());
        f()
    }

    fn ensure_loaded(&self, state: &mut VaultState) {
        if state.loaded {
            return;
        }
        state.loaded = true;
        let Some(raw) = read_json_safe(&self.file_path) else {
            return;
        };
        let Some(sessions) = raw.get("sessions").and_then(Json::as_object) else {
            return;
        };
        for (store_key, entry) in sessions {
            let Some(mut meta) = SessionMeta::from_json(entry) else {
                continue;
            };
            let Some(blob) = non_empty_str(entry.get_str("encryptedBlob")) else {
                continue;
            };
            let secret = if self.storage.is_available() {
                base64_decode(&blob)
                    .and_then(|bytes| self.storage.decrypt(&bytes))
                    .and_then(|plain| Json::parse(&plain).ok())
                    .and_then(|j| SessionSecret::from_json(&j))
            } else {
                None
            };
            if let Some(ref sec) = secret {
                meta.has_refresh_token = sec.has_refresh_token();
                if sec.expires_at.is_some() {
                    meta.expires_at = sec.expires_at;
                }
            }
            let canonical_key = Self::make_key(&meta.provider_type, &meta.account_key);
            let k = if canonical_key == ":" {
                store_key.clone()
            } else {
                canonical_key
            };
            state.entries.insert(
                k,
                StoredSession {
                    meta,
                    secret,
                    encrypted_blob: blob,
                },
            );
        }
    }

    fn encrypt_secret(&self, secret: &SessionSecret) -> Option<String> {
        if !self.storage.is_available() {
            return None;
        }
        let plain = secret.to_json().to_string_compact();
        let cipher = self.storage.encrypt(&plain)?;
        if cipher.is_empty() {
            return None;
        }
        Some(base64_encode(&cipher))
    }

    fn persist_state(&self, state: &VaultState) -> bool {
        let mut keys: Vec<&String> = state.entries.keys().collect();
        keys.sort();
        let mut sessions_obj = Json::object();
        for key in keys {
            if let Some(stored) = state.entries.get(key) {
                if stored.encrypted_blob.is_empty() {
                    continue;
                }
                let mut record_json = stored.meta.to_json();
                record_json.set("encryptedBlob", Json::Str(stored.encrypted_blob.clone()));
                sessions_obj.set(key.clone(), record_json);
            }
        }
        let doc = json_obj! {
            "version" => VAULT_VERSION,
            "sessions" => sessions_obj,
        };
        write_json_safe(&self.file_path, &doc)
    }

    pub fn get(&self, provider: &str, account_key: &str) -> Option<SessionRecord> {
        let key = Self::make_key(provider, account_key);
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_loaded(&mut state);
        let stored = state.entries.get(&key)?;
        let secret = stored.secret.clone()?;
        Some(SessionRecord {
            meta: stored.meta.clone(),
            secret,
        })
    }

    pub fn get_meta(&self, provider: &str, account_key: &str) -> Option<SessionMeta> {
        let key = Self::make_key(provider, account_key);
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_loaded(&mut state);
        state.entries.get(&key).map(|s| s.meta.clone())
    }

    pub fn list_by_provider(&self, provider: &str) -> Vec<SessionRecord> {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_loaded(&mut state);
        let mut out: Vec<SessionRecord> = state
            .entries
            .values()
            .filter(|s| s.meta.provider_type == provider)
            .filter_map(|s| {
                s.secret.clone().map(|secret| SessionRecord {
                    meta: s.meta.clone(),
                    secret,
                })
            })
            .collect();
        out.sort_by(|a, b| {
            b.meta
                .updated_at
                .cmp(&a.meta.updated_at)
                .then_with(|| a.meta.account_key.cmp(&b.meta.account_key))
        });
        out
    }

    pub fn list_meta_by_provider(&self, provider: &str) -> Vec<SessionMeta> {
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_loaded(&mut state);
        let mut out: Vec<SessionMeta> = state
            .entries
            .values()
            .filter(|s| s.meta.provider_type == provider)
            .map(|s| s.meta.clone())
            .collect();
        out.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| a.account_key.cmp(&b.account_key))
        });
        out
    }

    /// Encrypts `record.secret` via `TokenStorage` and atomically writes `session_vault.json`.
    /// Refuses to write plaintext if encryption is unavailable or fails.
    pub fn upsert(&self, mut record: SessionRecord) -> bool {
        if record.meta.provider_type.trim().is_empty()
            || record.meta.account_key.trim().is_empty()
            || record.secret.access_token.trim().is_empty()
        {
            return false;
        }
        record.meta.provider_type = record.meta.provider_type.trim().to_string();
        record.meta.account_key = record.meta.account_key.trim().to_string();
        record.meta.has_refresh_token = record.secret.has_refresh_token();
        record.meta.expires_at = record.secret.expires_at.or(record.meta.expires_at);
        if record.meta.updated_at <= 0 {
            record.meta.updated_at = now_ms();
        }

        let Some(encrypted_blob) = self.encrypt_secret(&record.secret) else {
            return false;
        };

        let key = Self::make_key(&record.meta.provider_type, &record.meta.account_key);
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_loaded(&mut state);

        let prev = state.entries.get(&key).cloned();
        if record.meta.last_ping.is_none() {
            if let Some(ref p) = prev {
                record.meta.last_ping = p.meta.last_ping.clone();
            }
        }

        state.entries.insert(
            key.clone(),
            StoredSession {
                meta: record.meta,
                secret: Some(record.secret),
                encrypted_blob,
            },
        );

        if self.persist_state(&state) {
            true
        } else {
            match prev {
                Some(old) => {
                    state.entries.insert(key, old);
                }
                None => {
                    state.entries.remove(&key);
                }
            }
            false
        }
    }

    /// Safe non-clobbering credential import:
    /// - Never overwrites a `VaultOAuth` entry that has a healthy refresh token with a
    ///   non-`VaultOAuth` or access-only credential.
    /// - Never downgrades a refresh-capable entry to an access-only entry.
    /// - Preserves `last_ping`, existing `email`/`name`, and OAuth client metadata when omitted.
    /// - Avoids unnecessary disk writes when tokens and metadata are unchanged.
    /// - Returns `true` if the vault was updated and persisted, `false` otherwise.
    pub fn harvest_if_newer(&self, mut incoming: SessionRecord) -> bool {
        if incoming.meta.provider_type.trim().is_empty()
            || incoming.meta.account_key.trim().is_empty()
            || incoming.secret.access_token.trim().is_empty()
        {
            return false;
        }
        incoming.meta.provider_type = incoming.meta.provider_type.trim().to_string();
        incoming.meta.account_key = incoming.meta.account_key.trim().to_string();
        incoming.meta.has_refresh_token = incoming.secret.has_refresh_token();
        incoming.meta.expires_at = incoming.secret.expires_at.or(incoming.meta.expires_at);
        if incoming.meta.updated_at <= 0 {
            incoming.meta.updated_at = now_ms();
        }

        let key = Self::make_key(&incoming.meta.provider_type, &incoming.meta.account_key);
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_loaded(&mut state);

        let existing = state.entries.get(&key).cloned();
        let merged = match existing.as_ref() {
            None => incoming,
            Some(prev) => match prev.secret.as_ref() {
                None => {
                    // Existing entry could not be decrypted; replace with fresh incoming while keeping last_ping.
                    let mut next = incoming;
                    if next.meta.last_ping.is_none() {
                        next.meta.last_ping = prev.meta.last_ping.clone();
                    }
                    next
                }
                Some(prev_secret) => match decide_harvest_merge(&prev.meta, prev_secret, &incoming) {
                    Some(next) => next,
                    None => return false,
                },
            },
        };

        let Some(encrypted_blob) = self.encrypt_secret(&merged.secret) else {
            return false;
        };

        state.entries.insert(
            key.clone(),
            StoredSession {
                meta: merged.meta,
                secret: Some(merged.secret),
                encrypted_blob,
            },
        );

        if self.persist_state(&state) {
            true
        } else {
            match existing {
                Some(old) => {
                    state.entries.insert(key, old);
                }
                None => {
                    state.entries.remove(&key);
                }
            }
            false
        }
    }

    pub fn set_auth_error(&self, provider: &str, account_key: &str, err: Option<String>) -> bool {
        let key = Self::make_key(provider, account_key);
        let cleaned = err
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_loaded(&mut state);
        let Some(entry) = state.entries.get_mut(&key) else {
            return false;
        };
        if entry.meta.auth_error == cleaned {
            return true;
        }
        let prev_err = entry.meta.auth_error.clone();
        entry.meta.auth_error = cleaned;
        if self.persist_state(&state) {
            true
        } else {
            if let Some(e) = state.entries.get_mut(&key) {
                e.meta.auth_error = prev_err;
            }
            false
        }
    }

    pub fn record_ping_result(&self, provider: &str, account_key: &str, ping: Json) -> bool {
        let key = Self::make_key(provider, account_key);
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_loaded(&mut state);
        let Some(entry) = state.entries.get_mut(&key) else {
            return false;
        };
        let prev_ping = entry.meta.last_ping.clone();
        entry.meta.last_ping = Some(ping);
        if self.persist_state(&state) {
            true
        } else {
            if let Some(e) = state.entries.get_mut(&key) {
                e.meta.last_ping = prev_ping;
            }
            false
        }
    }

    /// Detaches an account from a shared active CLI auth file (when the user switched
    /// the CLI to another account) and promotes its source kind to `VaultOAuth` so future
    /// refreshes never touch or clobber the active CLI file.
    pub fn detach_source_path(&self, provider: &str, account_key: &str) -> bool {
        let key = Self::make_key(provider, account_key);
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_loaded(&mut state);
        let Some(entry) = state.entries.get_mut(&key) else {
            return false;
        };
        if entry.meta.source_path.is_none()
            && entry.meta.source_kind == CredentialSourceKind::VaultOAuth
        {
            return true;
        }
        let prev_path = entry.meta.source_path.clone();
        let prev_kind = entry.meta.source_kind;
        entry.meta.source_path = None;
        entry.meta.source_kind = CredentialSourceKind::VaultOAuth;
        if self.persist_state(&state) {
            true
        } else {
            if let Some(e) = state.entries.get_mut(&key) {
                e.meta.source_path = prev_path;
                e.meta.source_kind = prev_kind;
            }
            false
        }
    }

    pub fn remove(&self, provider: &str, account_key: &str) -> bool {
        let key = Self::make_key(provider, account_key);
        let mut state = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_loaded(&mut state);
        let Some(prev) = state.entries.remove(&key) else {
            return false;
        };
        if self.persist_state(&state) {
            true
        } else {
            state.entries.insert(key, prev);
            false
        }
    }
}

fn decide_harvest_merge(
    prev_meta: &SessionMeta,
    prev_secret: &SessionSecret,
    incoming: &SessionRecord,
) -> Option<SessionRecord> {
    let prev_has_rt = prev_secret.has_refresh_token();
    let inc_has_rt = incoming.secret.has_refresh_token();
    let prev_has_err = prev_meta.auth_error.is_some();

    // Never downgrade a refresh-capable credential to an access-only credential.
    if prev_has_rt && !inc_has_rt {
        return None;
    }

    // Protect healthy VaultOAuth credentials with refresh tokens from being clobbered
    // by external or active CLI files.
    if prev_meta.source_kind == CredentialSourceKind::VaultOAuth && prev_has_rt {
        if incoming.meta.source_kind != CredentialSourceKind::VaultOAuth {
            if !prev_has_err {
                return None;
            }
            // Only recover a broken VaultOAuth entry if incoming has a different refresh/access token.
            let token_changed = incoming.secret.access_token != prev_secret.access_token
                || incoming.secret.refresh_token != prev_secret.refresh_token;
            if !token_changed {
                return None;
            }
        } else {
            let newer = is_strictly_fresher(prev_meta, prev_secret, incoming) || prev_has_err;
            if !newer {
                return None;
            }
        }
    }

    let tokens_equal = incoming.secret.access_token == prev_secret.access_token
        && incoming.secret.refresh_token == prev_secret.refresh_token;

    let should_accept = if !prev_has_rt && inc_has_rt {
        // Always upgrade access-only -> refresh-capable.
        true
    } else if incoming.meta.source_kind == CredentialSourceKind::VaultOAuth
        && prev_meta.source_kind != CredentialSourceKind::VaultOAuth
        && inc_has_rt
    {
        // Always upgrade external/CLI -> dedicated VaultOAuth session.
        true
    } else if tokens_equal {
        // Only write if metadata materially improved (e.g. newly discovered email/name/source_path/priority).
        let meta_improved = (prev_meta.email.is_none() && incoming.meta.email.is_some())
            || (prev_meta.name.is_none() && incoming.meta.name.is_some())
            || (prev_meta.source_path.is_none() && incoming.meta.source_path.is_some())
            || (incoming.meta.source_kind.priority() > prev_meta.source_kind.priority());
        meta_improved
    } else {
        // Tokens differ: accept if strictly fresher, or if existing has an auth error, or
        // if incoming is higher-priority source at >= timestamp.
        is_strictly_fresher(prev_meta, prev_secret, incoming)
            || prev_has_err
            || (incoming.meta.source_kind.priority() > prev_meta.source_kind.priority()
                && incoming.meta.updated_at >= prev_meta.updated_at)
    };

    if !should_accept {
        return None;
    }

    let mut merged = incoming.clone();
    if merged.meta.email.is_none() {
        merged.meta.email = prev_meta.email.clone();
    }
    if merged.meta.name.is_none() {
        merged.meta.name = prev_meta.name.clone();
    }
    if merged.meta.last_ping.is_none() {
        merged.meta.last_ping = prev_meta.last_ping.clone();
    }
    if merged.meta.last_refresh_at.is_none() {
        merged.meta.last_refresh_at = prev_meta.last_refresh_at;
    }
    if merged.meta.source_label.is_empty() {
        merged.meta.source_label = prev_meta.source_label.clone();
    }
    if merged.secret.client_id.is_none() {
        merged.secret.client_id = prev_secret.client_id.clone();
    }
    if merged.secret.client_secret.is_none() {
        merged.secret.client_secret = prev_secret.client_secret.clone();
    }
    if merged.secret.token_uri.is_none() {
        merged.secret.token_uri = prev_secret.token_uri.clone();
    }
    if merged.secret.account_id.is_none() {
        merged.secret.account_id = prev_secret.account_id.clone();
    }
    if merged.secret.organization_id.is_none() {
        merged.secret.organization_id = prev_secret.organization_id.clone();
    }
    if merged.secret.project_id.is_none() {
        merged.secret.project_id = prev_secret.project_id.clone();
    }
    if merged.secret.id_token.is_none() {
        merged.secret.id_token = prev_secret.id_token.clone();
    }
    if merged.secret.scopes.is_empty() {
        merged.secret.scopes = prev_secret.scopes.clone();
    }
    if merged.secret.subscription_type.is_none() {
        merged.secret.subscription_type = prev_secret.subscription_type.clone();
    }
    if merged.secret.raw_extra.is_none() {
        merged.secret.raw_extra = prev_secret.raw_extra.clone();
    }
    if !tokens_equal && merged.meta.auth_error.is_none() {
        merged.meta.auth_error = None;
    } else if tokens_equal && merged.meta.auth_error.is_none() {
        merged.meta.auth_error = prev_meta.auth_error.clone();
    }

    merged.meta.has_refresh_token = merged.secret.has_refresh_token();
    merged.meta.expires_at = merged.secret.expires_at.or(merged.meta.expires_at);
    Some(merged)
}

fn is_strictly_fresher(
    prev_meta: &SessionMeta,
    prev_secret: &SessionSecret,
    incoming: &SessionRecord,
) -> bool {
    let prev_exp = prev_secret.expires_at.or(prev_meta.expires_at);
    let inc_exp = incoming.secret.expires_at.or(incoming.meta.expires_at);
    match (prev_exp, inc_exp) {
        (Some(pe), Some(ie)) if ie != pe => ie > pe,
        (None, Some(_)) => incoming.meta.updated_at >= prev_meta.updated_at,
        _ => incoming.meta.updated_at > prev_meta.updated_at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::account_registry::{DpapiTokenStorage, NoopTokenStorage};
    use std::fs;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::thread;
    use std::time::Duration;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_dir(prefix: &str) -> PathBuf {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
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
            // Simple reversible XOR transform so plaintext substrings never appear on disk.
            let bytes: Vec<u8> = plaintext.bytes().map(|b| b ^ 0x5A).collect();
            Some(bytes)
        }
        fn decrypt(&self, ciphertext: &[u8]) -> Option<String> {
            let bytes: Vec<u8> = ciphertext.iter().map(|b| b ^ 0x5A).collect();
            String::from_utf8(bytes).ok()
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

    fn sample_record(
        provider: &str,
        key: &str,
        source_kind: CredentialSourceKind,
        access: &str,
        refresh: Option<&str>,
        expires_at: Option<i64>,
        updated_at: i64,
    ) -> SessionRecord {
        SessionRecord {
            meta: SessionMeta {
                provider_type: provider.to_string(),
                account_key: key.to_string(),
                email: Some(format!("{}@example.com", key)),
                name: Some("Test User".to_string()),
                source_kind,
                source_path: None,
                source_label: "Usage Watch".to_string(),
                has_refresh_token: refresh.is_some(),
                expires_at,
                updated_at,
                last_refresh_at: None,
                auth_error: None,
                last_ping: None,
            },
            secret: SessionSecret {
                access_token: access.to_string(),
                refresh_token: refresh.map(String::from),
                id_token: Some("id-tok-super-secret".to_string()),
                expires_at,
                refresh_expires_at: Some(expires_at.unwrap_or(1_900_000_000_000) + 86_400_000),
                client_id: Some("cid-test".to_string()),
                client_secret: Some("csec-super-secret".to_string()),
                token_uri: Some("https://auth.example.com/token".to_string()),
                account_id: Some(key.to_string()),
                organization_id: Some("org-1".to_string()),
                project_id: Some("proj-1".to_string()),
                scopes: vec!["openid".to_string(), "email".to_string()],
                subscription_type: Some("pro".to_string()),
                raw_extra: Some(json_obj! { "custom" => "value" }),
            },
        }
    }

    #[test]
    fn encryption_round_trip_and_zero_plaintext_on_disk() {
        let dir = temp_dir("uw_vault_rt");
        let vault = SessionVault::new(dir.clone(), Box::new(MockStorage));
        let rec = sample_record(
            "codex",
            "acct-alpha",
            CredentialSourceKind::VaultOAuth,
            "access-secret-999",
            Some("refresh-secret-888"),
            Some(1_850_000_000_000),
            1_800_000_000_000,
        );
        assert!(vault.upsert(rec.clone()));

        let raw = fs::read_to_string(vault.file_path()).expect("vault file written");
        // Verify ZERO plaintext secret material appears anywhere on disk
        for forbidden in [
            "access-secret-999",
            "refresh-secret-888",
            "id-tok-super-secret",
            "csec-super-secret",
        ] {
            assert!(
                !raw.contains(forbidden),
                "found plaintext secret '{}' on disk!",
                forbidden
            );
        }
        // Verify Debug formatting also redacts secrets
        let dbg = format!("{:?}", rec.secret);
        assert!(!dbg.contains("access-secret-999"));
        assert!(!dbg.contains("refresh-secret-888"));
        assert!(!dbg.contains("csec-super-secret"));

        // Verify disk JSON structure
        let parsed = Json::parse(&raw).unwrap();
        assert_eq!(parsed.get_i64("version"), Some(1));
        let disk_entry = parsed
            .get("sessions")
            .and_then(|s| s.get("codex:acct-alpha"))
            .unwrap();
        assert!(disk_entry.get_str("encryptedBlob").is_some());
        assert_eq!(disk_entry.get_str("sourceKind"), Some("vault_oauth"));
        assert_eq!(disk_entry.get_bool("hasRefreshToken"), Some(true));

        // Reopen from disk and verify full round-trip
        let reopened = SessionVault::new(dir.clone(), Box::new(MockStorage));
        let loaded = reopened.get("codex", "acct-alpha").expect("decrypted");
        assert_eq!(loaded, rec);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_plaintext_write_when_encryption_unavailable_or_fails() {
        for (tag, storage) in [
            ("noop", Box::new(NoopTokenStorage) as Box<dyn TokenStorage>),
            (
                "fail",
                Box::new(FailingEncryptStorage) as Box<dyn TokenStorage>,
            ),
        ] {
            let dir = temp_dir(&format!("uw_vault_{}", tag));
            let vault = SessionVault::new(dir.clone(), storage);
            let rec = sample_record(
                "claude",
                "user@example.com",
                CredentialSourceKind::VaultOAuth,
                "secret-access-token",
                Some("secret-refresh-token"),
                Some(1_850_000_000_000),
                1_800_000_000_000,
            );
            assert!(!vault.upsert(rec.clone()));
            assert!(!vault.harvest_if_newer(rec));
            assert!(!vault.file_path().exists());
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn harvest_if_newer_precedence_and_preserves_last_ping() {
        let dir = temp_dir("uw_vault_harvest");
        let vault = SessionVault::new(dir.clone(), Box::new(MockStorage));

        // 1. Seed a VaultOAuth record with refresh token and a last_ping result.
        let vault_rec = sample_record(
            "codex",
            "acct-1",
            CredentialSourceKind::VaultOAuth,
            "vault-access-1",
            Some("vault-refresh-1"),
            Some(1_850_000_000_000),
            1_800_000_000_000,
        );
        assert!(vault.upsert(vault_rec));
        let ping_json = json_obj! { "ok" => true, "verificationState" => "started" };
        assert!(vault.record_ping_result("codex", "acct-1", ping_json.clone()));

        // 2. An external or active CLI file (even with newer timestamp) must NOT clobber a healthy VaultOAuth refresh entry.
        let cli_newer = sample_record(
            "codex",
            "acct-1",
            CredentialSourceKind::ActiveCliFile,
            "cli-access-2",
            Some("cli-refresh-2"),
            Some(1_860_000_000_000),
            1_810_000_000_000,
        );
        assert!(!vault.harvest_if_newer(cli_newer));
        assert_eq!(
            vault.get("codex", "acct-1").unwrap().secret.access_token,
            "vault-access-1"
        );

        // 3. An access-only token must NEVER overwrite a refresh-capable entry.
        let access_only = sample_record(
            "codex",
            "acct-1",
            CredentialSourceKind::VaultOAuth,
            "access-only-3",
            None,
            Some(1_870_000_000_000),
            1_820_000_000_000,
        );
        assert!(!vault.harvest_if_newer(access_only));

        // 4. A fresher VaultOAuth record with refresh token DOES update and preserves last_ping!
        let mut vault_rec_2 = sample_record(
            "codex",
            "acct-1",
            CredentialSourceKind::VaultOAuth,
            "vault-access-2",
            Some("vault-refresh-2"),
            Some(1_880_000_000_000),
            1_830_000_000_000,
        );
        vault_rec_2.meta.last_ping = None;
        assert!(vault.harvest_if_newer(vault_rec_2));
        let updated = vault.get("codex", "acct-1").unwrap();
        assert_eq!(updated.secret.access_token, "vault-access-2");
        assert_eq!(updated.meta.last_ping, Some(ping_json));

        // 5. Access-only external entry gets upgraded by refresh-capable external entry.
        let ext_access = sample_record(
            "antigravity",
            "ag@example.com",
            CredentialSourceKind::ExternalProfile,
            "ag-acc-1",
            None,
            Some(1_850_000_000_000),
            1_800_000_000_000,
        );
        assert!(vault.harvest_if_newer(ext_access));
        let ext_refresh = sample_record(
            "antigravity",
            "ag@example.com",
            CredentialSourceKind::ExternalProfile,
            "ag-acc-2",
            Some("ag-rt-2"),
            Some(1_840_000_000_000),
            1_790_000_000_000,
        );
        assert!(vault.harvest_if_newer(ext_refresh));
        let ag = vault.get("antigravity", "ag@example.com").unwrap();
        assert!(ag.meta.has_refresh_token);
        assert_eq!(ag.secret.refresh_token.as_deref(), Some("ag-rt-2"));

        // 6. Re-harvesting identical record returns false (no redundant disk churn).
        assert!(!vault.harvest_if_newer(ag));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn set_auth_error_detach_and_remove_preserve_integrity() {
        let dir = temp_dir("uw_vault_meta");
        let vault = SessionVault::new(dir.clone(), Box::new(MockStorage));
        let mut rec = sample_record(
            "claude",
            "dev@example.com",
            CredentialSourceKind::ActiveCliFile,
            "cl-acc",
            Some("cl-rt"),
            Some(1_850_000_000_000),
            1_800_000_000_000,
        );
        rec.meta.source_path = Some(dir.join(".credentials.json"));
        assert!(vault.upsert(rec));

        assert!(vault.set_auth_error(
            "claude",
            "dev@example.com",
            Some("Session expired".to_string())
        ));
        assert_eq!(
            vault
                .get_meta("claude", "dev@example.com")
                .unwrap()
                .auth_error
                .as_deref(),
            Some("Session expired")
        );

        assert!(vault.detach_source_path("claude", "dev@example.com"));
        let detached = vault.get("claude", "dev@example.com").unwrap();
        assert!(detached.meta.source_path.is_none());
        assert_eq!(detached.meta.source_kind, CredentialSourceKind::VaultOAuth);
        assert_eq!(detached.secret.access_token, "cl-acc");

        assert!(vault.remove("claude", "dev@example.com"));
        assert!(vault.get("claude", "dev@example.com").is_none());
        assert!(vault.list_by_provider("claude").is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn per_account_lock_serializes_same_account_without_blocking_others() {
        let dir = temp_dir("uw_vault_locks");
        let vault = Arc::new(SessionVault::new(dir.clone(), Box::new(MockStorage)));
        let active_same = Arc::new(AtomicUsize::new(0));
        let max_same = Arc::new(AtomicUsize::new(0));

        let v1 = Arc::clone(&vault);
        let a1 = Arc::clone(&active_same);
        let m1 = Arc::clone(&max_same);
        let t1 = thread::spawn(move || {
            v1.with_account_lock("codex", "same", || {
                let cur = a1.fetch_add(1, Ordering::SeqCst) + 1;
                m1.fetch_max(cur, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(60));
                a1.fetch_sub(1, Ordering::SeqCst);
            });
        });

        let v2 = Arc::clone(&vault);
        let a2 = Arc::clone(&active_same);
        let m2 = Arc::clone(&max_same);
        let t2 = thread::spawn(move || {
            v2.with_account_lock("codex", "same", || {
                let cur = a2.fetch_add(1, Ordering::SeqCst) + 1;
                m2.fetch_max(cur, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(20));
                a2.fetch_sub(1, Ordering::SeqCst);
            });
        });

        // Distinct account must still read/write vault freely while "same" lock is held!
        let other_done = vault.with_account_lock("codex", "other", || {
            vault.list_meta_by_provider("codex").is_empty()
        });
        assert!(other_done);

        t1.join().unwrap();
        t2.join().unwrap();
        assert_eq!(max_same.load(Ordering::SeqCst), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn dpapi_storage_round_trip_when_available() {
        if !DpapiTokenStorage.is_available() {
            return;
        }
        let dir = temp_dir("uw_vault_dpapi");
        let vault = SessionVault::new(dir.clone(), Box::new(DpapiTokenStorage));
        let rec = sample_record(
            "antigravity",
            "dpapi@example.com",
            CredentialSourceKind::VaultOAuth,
            "ag-live-token",
            Some("ag-live-refresh"),
            Some(1_850_000_000_000),
            1_800_000_000_000,
        );
        assert!(vault.upsert(rec.clone()));
        let raw = fs::read_to_string(vault.file_path()).unwrap();
        assert!(!raw.contains("ag-live-token"));
        assert!(!raw.contains("ag-live-refresh"));

        let reopened = SessionVault::new(dir.clone(), Box::new(DpapiTokenStorage));
        assert_eq!(reopened.get("antigravity", "dpapi@example.com"), Some(rec));

        let _ = fs::remove_dir_all(&dir);
    }
}
