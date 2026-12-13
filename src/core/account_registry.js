/**
 * Local Multi-Account Registry & Snapshot Vault
 *
 * Tracks distinct accounts discovered across local CLIs, IDEs, and harnesses
 * (Codex CLI, T3 Code, Antigravity IDE, Claude Code, etc.) so that:
 * - Each account is monitored as its own separate entity with isolated caches.
 * - Switching accounts in a CLI/IDE immediately updates the active account
 *   while keeping previously seen accounts visible (and live-polled when their
 *   own token is still valid) instead of overwriting or mixing data.
 * - Stored strictly locally with 0o600 permissions; zero external telemetry.
 */

const path = require('path');
const crypto = require('crypto');
const { CACHE_DIR } = require('./config');
const { readJsonSafe, writeJsonSafe } = require('./utils');

const REGISTRY_VERSION = 1;
const MAX_ACCOUNTS_PER_PROVIDER = 8;

function shortHash(str, len = 10) {
  return crypto.createHash('sha256').update(String(str || '')).digest('hex').slice(0, len);
}

function decodeJwtPayload(token) {
  if (typeof token !== 'string') return null;
  const parts = token.split('.');
  if (parts.length < 2) return null;
  try {
    const b64 = parts[1].replace(/-/g, '+').replace(/_/g, '/');
    const padded = b64 + '='.repeat((4 - (b64.length % 4)) % 4);
    const json = Buffer.from(padded, 'base64').toString('utf8');
    const parsed = JSON.parse(json);
    return parsed && typeof parsed === 'object' ? parsed : null;
  } catch {
    return null;
  }
}

function formatAccountHandle(email, name, fallback = 'Account') {
  if (typeof email === 'string' && email.includes('@')) {
    const local = email.split('@')[0].trim();
    if (local) return local;
  }
  if (typeof name === 'string' && name.trim()) {
    return name.trim();
  }
  return fallback;
}

function makeAccountCardId(providerType, accountKey, isPrimary = false) {
  if (isPrimary) return providerType;
  return `${providerType}:${shortHash(accountKey, 8)}`;
}

class AccountRegistry {
  constructor(opts = {}) {
    this.cacheDir = opts.cacheDir || CACHE_DIR;
    this.filePath = opts.filePath || path.join(this.cacheDir, 'accounts_registry.json');
    this.storage = opts.storage;
    this.data = null;
  }

  load() {
    if (this.data) return this.data;
    const raw = readJsonSafe(this.filePath);
    if (raw && typeof raw === 'object' && raw.accounts && typeof raw.accounts === 'object') {
      this.data = { version: REGISTRY_VERSION, accounts: raw.accounts };
      let migrate = false;
      for (const entry of Object.values(this.data.accounts)) {
        if (!entry || typeof entry !== 'object') continue;
        if (entry.token) {
          migrate = true;
          delete entry.encryptedToken;
        } else if (entry.encryptedToken && this.storage) {
          try {
            entry.token = this.storage.decryptString(Buffer.from(entry.encryptedToken, 'base64'));
          } catch {
            // Another Windows user or a temporarily unavailable key store.
            entry.token = null;
          }
        }
      }
      if (migrate) this.save();
    } else {
      this.data = { version: REGISTRY_VERSION, accounts: {} };
    }
    return this.data;
  }

  save() {
    if (!this.data) return;
    const accounts = {};
    for (const [key, entry] of Object.entries(this.data.accounts)) {
      if (!entry || typeof entry !== 'object') continue;
      const { token, ...record } = entry;
      if (token && !record.encryptedToken && this.storage) {
        try {
          if (this.storage.isEncryptionAvailable()) {
            record.encryptedToken = this.storage.encryptString(token).toString('base64');
            entry.encryptedToken = record.encryptedToken;
          }
        } catch {
          // Keep the session usable in memory without persisting the secret.
        }
      }
      accounts[key] = record;
    }
    const saved = writeJsonSafe(this.filePath, { version: REGISTRY_VERSION, accounts }, 0o600);
    if (!saved) {
      console.warn('Could not save the account registry. Check the cache directory permissions.');
    }
    return saved;
  }

  makeStoreKey(providerType, accountKey) {
    return `${providerType}:${accountKey}`;
  }

  get(providerType, accountKey) {
    const store = this.load().accounts;
    return store[this.makeStoreKey(providerType, accountKey)] || null;
  }

  listByProvider(providerType, { includeDismissed = false } = {}) {
    const store = this.load().accounts;
    const out = [];
    for (const entry of Object.values(store)) {
      if (!entry || entry.providerType !== providerType) continue;
      if (!includeDismissed && entry.dismissed) continue;
      out.push(entry);
    }
    out.sort((a, b) => (b.lastLiveAt || b.lastSeenAt || 0) - (a.lastLiveAt || a.lastSeenAt || 0));
    return out;
  }

  upsert(providerType, accountKey, patch = {}, now = Date.now()) {
    if (!providerType || !accountKey) return null;
    const store = this.load().accounts;
    const key = this.makeStoreKey(providerType, accountKey);
    const prev = store[key] || {
      providerType,
      accountKey,
      firstSeenAt: now,
      dismissed: false
    };

    // A refresh in flight must never put back a removed session or its token.
    if (prev.dismissed) return null;
    const next = {
      ...prev,
      ...patch,
      providerType,
      accountKey,
      lastSeenAt: now,
      dismissed: false
    };
    if (patch.lastSnapshot && patch.lastSnapshot.status === 'live') {
      next.lastLiveAt = now;
    }
    delete next.isActiveNow;
    if ('token' in patch && patch.token !== prev.token && this.storage) delete next.encryptedToken;

    store[key] = next;
    this.pruneProvider(providerType);
    this.save();
    return next;
  }

  dismiss(providerType, accountKey) {
    if (!providerType || !accountKey) return false;
    const store = this.load().accounts;
    const key = this.makeStoreKey(providerType, accountKey);
    const previous = store[key];
    // Keep only the identity needed to ignore future discovery of this session.
    store[key] = { providerType, accountKey, dismissed: true };
    if (this.save()) return true;
    if (previous) store[key] = previous;
    else delete store[key];
    return false;
  }

  restore(providerType, accountKey) {
    const store = this.load().accounts;
    const key = this.makeStoreKey(providerType, accountKey);
    const previous = store[key];
    if (!previous?.dismissed) return false;
    delete store[key];
    if (this.save()) return true;
    store[key] = previous;
    return false;
  }

  rename(providerType, accountKey, alias) {
    const store = this.load().accounts;
    const key = this.makeStoreKey(providerType, accountKey);
    if (!store[key]) return false;
    store[key].alias = typeof alias === 'string' ? alias.trim().slice(0, 48) : '';
    this.save();
    return true;
  }

  pruneProvider(providerType) {
    const list = this.listByProvider(providerType);
    if (list.length <= MAX_ACCOUNTS_PER_PROVIDER) return;
    const store = this.load().accounts;
    const toDrop = list.slice(MAX_ACCOUNTS_PER_PROVIDER);
    for (const item of toDrop) {
      delete store[this.makeStoreKey(providerType, item.accountKey)];
    }
  }
}

module.exports = {
  AccountRegistry,
  shortHash,
  decodeJwtPayload,
  formatAccountHandle,
  makeAccountCardId
};
