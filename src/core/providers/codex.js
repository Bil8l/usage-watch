/**
 * ChatGPT / OpenAI Codex Provider (Multi-Account)
 *
 * - Discovers ALL local Codex / ChatGPT / T3 Code accounts (not just the first auth.json)
 *   and monitors each account as a separate entity with isolated per-account caches.
 * - Remembers previously seen accounts via AccountRegistry so switching CLI accounts
 *   immediately updates the active account while keeping other accounts visible & polled.
 * - Fixes stale reset credit tickets: caches are keyed per account, reset credit cache is
 *   explicitly cleared when `/wham/usage` reports 0 available credits, and expired/stale
 *   credits are never resurrected across account switches.
 * - Auto-detects subscription renewal / cancellation dates accurately from entitlement data.
 */

const fs = require('fs');
const os = require('os');
const path = require('path');
const crypto = require('crypto');
const { execFileSync } = require('child_process');
const { CACHE_DIR } = require('../config');
const {
  readJsonSafe,
  writeJsonSafe,
  httpJsonRequest,
  toIsoString,
  toTimestampMs,
  formatWindowLabel,
  formatDurationMs,
  clampPct,
  readBackoff,
  recordBackoff,
  clearBackoff
} = require('../utils');
const {
  shortHash,
  decodeJwtPayload,
  formatAccountHandle,
  makeAccountCardId
} = require('../account_registry');

const SHORT_CACHE_MS = 35 * 1000;
const RESET_CREDITS_CACHE_MS = 5 * 60 * 1000;
const SUBSCRIPTION_CACHE_MS = 15 * 60 * 1000;
const CODEX_USAGE_URL = 'https://chatgpt.com/codex/settings/usage';
const CODEX_BILLING_URL = 'https://chatgpt.com/#settings/Subscription';

function formatPlanType(planType) {
  const p = (planType || '').toLowerCase();
  if (p === 'go') return 'Go';
  if (p === 'plus') return 'Plus';
  if (p === 'pro') return 'Pro';
  if (p === 'team') return 'Team';
  if (p === 'enterprise') return 'Enterprise';
  if (p === 'free') return 'Free';
  return p ? p.charAt(0).toUpperCase() + p.slice(1) : 'Codex';
}

function parseCodexAuthFile(filePath, sourceLabel = 'Codex CLI') {
  const parsed = readJsonSafe(filePath);
  if (!parsed || typeof parsed !== 'object') return null;
  const token = parsed?.tokens?.access_token || parsed?.accessToken || parsed?.access_token;
  if (!token || typeof token !== 'string' || !token.trim()) return null;
  const accountId = parsed?.tokens?.account_id || parsed?.accountId || null;
  const idToken = parsed?.tokens?.id_token || parsed?.idToken || null;
  const jwt = decodeJwtPayload(idToken) || decodeJwtPayload(token);
  const email = (jwt && typeof jwt.email === 'string' && jwt.email.trim()) ? jwt.email.trim() : null;
  const name = (jwt && typeof jwt.name === 'string' && jwt.name.trim()) ? jwt.name.trim() : null;
  const accountKey = accountId || `tok-${shortHash(token.trim(), 12)}`;
  return {
    token: token.trim(),
    accountId,
    accountKey,
    email,
    name,
    sourceLabel,
    sourcePath: filePath,
    isActiveAccount: true
  };
}

class CodexProvider {
  constructor(opts = {}) {
    this.id = 'codex';
    this.explicitToken = (opts.token || '').trim() || null;
    this.extraAccounts = Array.isArray(opts.accounts) ? opts.accounts : [];
    this.accountRegistry = opts.accountRegistry || null;
    this.cacheDir = opts.cacheDir || CACHE_DIR;
    // Legacy paths kept for cleanup / single-account unit tests
    this.cachePath = path.join(this.cacheDir, 'codex_usage.json');
    this.resetCreditsCachePath = path.join(this.cacheDir, 'codex_reset_credits.json');
    this.subscriptionCachePath = path.join(this.cacheDir, 'codex_subscription.json');
    this.backoffPath = path.join(this.cacheDir, 'codex_backoff.json');
  }

  getAccountCachePaths(accountKey) {
    const slug = shortHash(accountKey || 'default', 10);
    return {
      usage: path.join(this.cacheDir, `codex_usage_${slug}.json`),
      resetCredits: path.join(this.cacheDir, `codex_reset_credits_${slug}.json`),
      subscription: path.join(this.cacheDir, `codex_subscription_${slug}.json`),
      backoff: path.join(this.cacheDir, `codex_backoff_${slug}.json`)
    };
  }

  cleanupLegacyUnkeyedCaches() {
    // Remove old global unkeyed reset credits file so stale tickets from prior accounts never resurface
    try { fs.rmSync(this.resetCreditsCachePath, { force: true }); } catch {}
  }

  buildHeaders(token, accountId, extra = {}) {
    const headers = {
      'Authorization': `Bearer ${token}`,
      'Accept': 'application/json',
      'User-Agent': 'codex-cli/0.1',
      ...extra
    };
    if (accountId) headers['ChatGPT-Account-ID'] = accountId;
    return headers;
  }

  async fetchResetCreditDetails(token, accountId, force = false, now = Date.now(), cacheFile = null) {
    const targetFile = cacheFile || this.resetCreditsCachePath;
    if (!force) {
      const cached = readJsonSafe(targetFile);
      if (
        cached &&
        cached.fetchedAt &&
        (now - cached.fetchedAt) < RESET_CREDITS_CACHE_MS &&
        cached.data &&
        (!accountId || !cached.accountId || cached.accountId === accountId)
      ) {
        return cached.data;
      }
    }
    const res = await httpJsonRequest({
      protocol: 'https:',
      hostname: 'chatgpt.com',
      path: '/backend-api/wham/rate-limit-reset-credits',
      method: 'GET',
      headers: this.buildHeaders(token, accountId),
      timeout: 4500
    });
    if (res.ok && res.json) {
      writeJsonSafe(targetFile, { fetchedAt: now, accountId: accountId || null, data: res.json });
      return res.json;
    }
    const fallback = readJsonSafe(targetFile);
    if (fallback && (!accountId || !fallback.accountId || fallback.accountId === accountId)) {
      return fallback.data || null;
    }
    return null;
  }

  async fetchSubscriptionDetails(token, accountId, force = false, now = Date.now(), cacheFile = null) {
    const targetFile = cacheFile || this.subscriptionCachePath;
    const cached = readJsonSafe(targetFile);
    if (
      !force &&
      cached &&
      cached.fetchedAt &&
      (now - cached.fetchedAt) < SUBSCRIPTION_CACHE_MS &&
      cached.data &&
      (!accountId || !cached.accountId || cached.accountId === accountId)
    ) {
      return cached.data;
    }

    if (accountId) {
      const res = await httpJsonRequest({
        protocol: 'https:',
        hostname: 'chatgpt.com',
        path: `/backend-api/subscriptions?account_id=${encodeURIComponent(accountId)}`,
        method: 'GET',
        headers: this.buildHeaders(token, accountId),
        timeout: 4500
      });
      if (res.ok && res.json) {
        writeJsonSafe(targetFile, { fetchedAt: now, accountId, data: res.json });
        return res.json;
      }
    }

    const acctRes = await httpJsonRequest({
      protocol: 'https:',
      hostname: 'chatgpt.com',
      path: '/backend-api/accounts/check/v4-2023-04-27',
      method: 'GET',
      headers: this.buildHeaders(token, accountId),
      timeout: 4500
    });
    if (acctRes.ok && acctRes.json && acctRes.json.accounts && typeof acctRes.json.accounts === 'object') {
      const accts = acctRes.json.accounts;
      const picked = (accountId && accts[accountId]) || accts.default || Object.values(accts)[0] || null;
      if (picked && (picked.entitlement || picked.last_active_subscription)) {
        const synthesized = {
          entitlement: picked.entitlement || null,
          last_active_subscription: picked.last_active_subscription || null,
          plan_type: picked.account?.plan_type || null
        };
        writeJsonSafe(targetFile, { fetchedAt: now, accountId: accountId || null, data: synthesized });
        return synthesized;
      }
    }

    if (cached && (!accountId || !cached.accountId || cached.accountId === accountId)) {
      return cached.data || null;
    }
    return null;
  }

  parseSubscription(data, subDetails, now = Date.now()) {
    if (!subDetails || typeof subDetails !== 'object') return null;
    const ent = subDetails.entitlement && typeof subDetails.entitlement === 'object' ? subDetails.entitlement : {};
    const isDelinquent = Boolean(subDetails.is_delinquent || ent.is_delinquent);
    const hasActive = Boolean(subDetails.is_active || ent.has_active_subscription);
    const planType = (subDetails.plan_type || data?.plan_type || '').toLowerCase();

    const periodStart = toIsoString(subDetails.active_start || ent.active_start);
    const endsAt = toIsoString(subDetails.active_until || ent.cancels_at || ent.renews_at || ent.expires_at);
    const gracePeriodEnd = toIsoString(subDetails.grace_period_end_timestamp || ent.grace_period_end_timestamp);

    if (!hasActive && !isDelinquent && (planType === 'free' || !endsAt)) {
      return null;
    }

    let willRenew = null;
    if (typeof subDetails.will_renew === 'boolean') {
      willRenew = subDetails.will_renew;
    } else if (typeof subDetails.last_active_subscription?.will_renew === 'boolean') {
      willRenew = subDetails.last_active_subscription.will_renew;
    } else if (typeof ent.will_renew === 'boolean') {
      willRenew = ent.will_renew;
    } else if (Boolean(ent.cancels_at) || ent.discount?.cancellation_policy === 'term_end') {
      willRenew = false;
    } else if (Boolean(ent.renews_at) && !ent.cancels_at) {
      willRenew = true;
    }

    const rawPeriod = String(subDetails.billing_period || ent.billing_period || '').toLowerCase();
    const billingPeriod = (rawPeriod.includes('year') || rawPeriod.includes('annual'))
      ? 'yearly'
      : (rawPeriod.includes('month') ? 'monthly' : null);

    let status = null;
    if (isDelinquent) {
      status = 'past_due';
    } else if (ent.trial) {
      status = 'trialing';
    } else if (endsAt && toTimestampMs(endsAt) <= now) {
      status = 'expired';
    } else if (willRenew === false || Boolean(ent.cancels_at)) {
      status = 'canceling';
    } else if (hasActive || endsAt) {
      status = 'active';
    }

    if (!status) return null;

    return {
      status,
      endsAt,
      periodStart,
      gracePeriodEnd,
      billingPeriod,
      willRenew,
      estimated: false,
      source: 'api',
      actionUrl: CODEX_BILLING_URL
    };
  }

  async claimResetCredit(creditId = null, idempotencyKeyOverride = null, accountKey = null) {
    const allCreds = this.discoverCredentials();
    let picked = null;
    if (accountKey) {
      picked = allCreds.find((c) => c.accountKey === accountKey || c.accountId === accountKey) || null;
    }
    if (!picked) {
      const primary = this.getCredentials();
      if (primary.token) {
        picked = { token: primary.token, accountId: primary.accountId, accountKey: primary.accountId || 'default' };
      }
    }
    if (!picked || !picked.token) {
      return { ok: false, error: 'No active Codex session found.', fallbackUrl: CODEX_USAGE_URL };
    }

    const { token, accountId } = picked;
    const paths = this.getAccountCachePaths(picked.accountKey);

    let targetId = creditId;
    if (!targetId) {
      const details = await this.fetchResetCreditDetails(token, accountId, true, Date.now(), paths.resetCredits);
      const first = Array.isArray(details?.credits)
        ? details.credits.find((c) => c && c.status === 'available')
        : null;
      targetId = first?.id || null;
    }

    if (!targetId) {
      return { ok: false, error: 'No available reset credit found on account.', fallbackUrl: CODEX_USAGE_URL };
    }

    const idempotencyKey = idempotencyKeyOverride || (crypto.randomUUID ? crypto.randomUUID() : crypto.randomBytes(16).toString('hex'));
    const body = {
      credit_id: targetId,
      idempotency_key: idempotencyKey
    };

    const res = await httpJsonRequest({
      protocol: 'https:',
      hostname: 'chatgpt.com',
      path: '/backend-api/wham/rate-limit-reset-credits/consume',
      method: 'POST',
      headers: this.buildHeaders(token, accountId, {
        'Content-Type': 'application/json',
        'Idempotency-Key': idempotencyKey
      }),
      timeout: 6000
    }, body);

    if (res.ok) {
      try { fs.rmSync(paths.usage, { force: true }); } catch {}
      try { fs.rmSync(paths.resetCredits, { force: true }); } catch {}
      this.cleanupLegacyUnkeyedCaches();
      return { ok: true, message: 'Usage reset claimed.' };
    }

    const detail = res.json?.detail?.message || res.json?.detail || res.json?.error?.message || res.json?.message || '';
    const msg = typeof detail === 'string' && detail.trim()
      ? detail.trim()
      : `Could not claim directly (HTTP ${res.status || 'network'}).`;
    return {
      ok: false,
      status: res.status,
      error: msg,
      fallbackUrl: CODEX_USAGE_URL
    };
  }

  /**
   * Scan ALL local credential sources for Codex / ChatGPT / T3 Code accounts.
   * Deduplicates by accountId (or token hash) so every distinct account is returned.
   */
  discoverCredentials() {
    const found = new Map();
    const addCred = (cred) => {
      if (!cred || !cred.token) return;
      const key = cred.accountKey || cred.accountId || `tok-${shortHash(cred.token, 12)}`;
      if (!found.has(key)) {
        found.set(key, { ...cred, accountKey: key });
      } else {
        const existing = found.get(key);
        if (cred.isActiveAccount && !existing.isActiveAccount) {
          found.set(key, { ...existing, ...cred, accountKey: key });
        }
      }
    };

    if (this.explicitToken) {
      const jwt = decodeJwtPayload(this.explicitToken);
      addCred({
        token: this.explicitToken,
        accountId: null,
        accountKey: `tok-${shortHash(this.explicitToken, 12)}`,
        email: jwt?.email || null,
        name: jwt?.name || null,
        sourceLabel: 'Config',
        isActiveAccount: true
      });
    }

    for (const acc of this.extraAccounts) {
      if (!acc || typeof acc !== 'object') continue;
      if (acc.authPath) {
        const parsed = parseCodexAuthFile(acc.authPath, acc.label || 'Custom');
        if (parsed) addCred(parsed);
      } else if (acc.token) {
        const jwt = decodeJwtPayload(acc.token);
        addCred({
          token: acc.token.trim(),
          accountId: acc.accountId || null,
          accountKey: acc.accountId || `tok-${shortHash(acc.token.trim(), 12)}`,
          email: acc.email || jwt?.email || null,
          name: acc.label || jwt?.name || null,
          sourceLabel: acc.label || 'Custom',
          isActiveAccount: true
        });
      }
    }

    const home = os.homedir();
    const userProfile = process.env.USERPROFILE || home;
    const appData = process.env.APPDATA || path.join(userProfile, 'AppData', 'Roaming');
    const localApp = process.env.LOCALAPPDATA || path.join(userProfile, 'AppData', 'Local');

    const fileCandidates = [
      { file: path.join(home, '.codex', 'auth.json'), source: 'Codex CLI' },
      { file: path.join(userProfile, '.codex', 'auth.json'), source: 'Codex CLI' },
      { file: path.join(appData, 'ChatGPT', 'auth.json'), source: 'ChatGPT' },
      { file: path.join(localApp, 'ChatGPT', 'auth.json'), source: 'ChatGPT' }
    ];

    // Scan T3 Code provider instances for custom CODEX_HOME or isolated codex provider dirs
    const t3Userdata = path.join(home, '.t3', 'userdata');
    const t3Settings = readJsonSafe(path.join(t3Userdata, 'settings.json'));
    if (t3Settings && t3Settings.providerInstances && typeof t3Settings.providerInstances === 'object') {
      for (const [instId, inst] of Object.entries(t3Settings.providerInstances)) {
        if (!inst || inst.driver !== 'codex' || inst.enabled === false) continue;
        const label = inst.displayName ? `T3 · ${inst.displayName}` : 'T3 Code';
        if (Array.isArray(inst.environment)) {
          for (const envVar of inst.environment) {
            if (envVar && envVar.name === 'CODEX_HOME' && typeof envVar.value === 'string' && envVar.value.trim()) {
              fileCandidates.push({
                file: path.join(envVar.value.trim(), 'auth.json'),
                source: label
              });
            }
          }
        }
        if (typeof inst.config?.codexHome === 'string' && inst.config.codexHome.trim()) {
          fileCandidates.push({
            file: path.join(inst.config.codexHome.trim(), 'auth.json'),
            source: label
          });
        }
      }
    }

    // Scan ~/.t3/userdata/providers/codex/*/auth.json (and */.codex/auth.json)
    const t3CodexDir = path.join(t3Userdata, 'providers', 'codex');
    if (fs.existsSync(t3CodexDir)) {
      try {
        for (const sub of fs.readdirSync(t3CodexDir)) {
          const subDir = path.join(t3CodexDir, sub);
          fileCandidates.push({ file: path.join(subDir, 'auth.json'), source: 'T3 Code' });
          fileCandidates.push({ file: path.join(subDir, '.codex', 'auth.json'), source: 'T3 Code' });
        }
      } catch {}
    }

    // Scan ~/.codex-accounts/*/auth.json if present
    const codexAcctsDir = path.join(home, '.codex-accounts');
    if (fs.existsSync(codexAcctsDir)) {
      try {
        for (const sub of fs.readdirSync(codexAcctsDir)) {
          const subDir = path.join(codexAcctsDir, sub);
          fileCandidates.push({ file: path.join(subDir, 'auth.json'), source: sub });
          fileCandidates.push({ file: path.join(subDir, '.codex', 'auth.json'), source: sub });
        }
      } catch {}
    }

    const seenFiles = new Set();
    for (const cand of fileCandidates) {
      const norm = path.normalize(cand.file).toLowerCase();
      if (seenFiles.has(norm)) continue;
      seenFiles.add(norm);
      const parsed = parseCodexAuthFile(cand.file, cand.source);
      if (parsed) addCred(parsed);
    }

    const envToken = process.env.CHATGPT_ACCESS_TOKEN || process.env.CHATGPT_SESSION_TOKEN;
    if (envToken && envToken.trim()) {
      const t = envToken.trim();
      const jwt = decodeJwtPayload(t);
      addCred({
        token: t,
        accountId: null,
        accountKey: `tok-${shortHash(t, 12)}`,
        email: jwt?.email || null,
        name: jwt?.name || null,
        sourceLabel: 'Env',
        isActiveAccount: true
      });
    }

    if (process.platform === 'darwin' && found.size === 0) {
      const user = process.env.USER || os.userInfo().username;
      for (const service of ['Codex-credentials', 'ChatGPT-credentials', 'ChatGPT']) {
        try {
          const raw = execFileSync('security', ['find-generic-password', '-a', user, '-w', '-s', service], {
            encoding: 'utf8',
            timeout: 3000,
            stdio: ['ignore', 'pipe', 'ignore']
          }).trim();
          if (!raw) continue;
          try {
            const j = JSON.parse(raw);
            const t = j?.accessToken || j?.access_token || j?.token;
            if (t) {
              addCred({
                token: t,
                accountId: j?.accountId || null,
                accountKey: j?.accountId || `tok-${shortHash(t, 12)}`,
                sourceLabel: 'Keychain',
                isActiveAccount: true
              });
            }
          } catch {
            if (raw.startsWith('ey') || raw.length > 20) {
              addCred({
                token: raw,
                accountId: null,
                accountKey: `tok-${shortHash(raw, 12)}`,
                sourceLabel: 'Keychain',
                isActiveAccount: true
              });
            }
          }
        } catch {}
      }
    }

    // Merge remembered accounts from AccountRegistry (inactive/switched-out accounts whose
    // tokens we still hold locally so we can continue polling them as separate entities!)
    if (this.accountRegistry) {
      const remembered = this.accountRegistry.listByProvider('codex');
      for (const entry of remembered) {
        if (!entry || !entry.accountKey) continue;
        if (found.has(entry.accountKey)) {
          // Carry over custom alias if set
          if (entry.alias) {
            found.get(entry.accountKey).alias = entry.alias;
          }
          continue;
        }
        if (entry.token) {
          found.set(entry.accountKey, {
            token: entry.token,
            accountId: entry.accountId || null,
            accountKey: entry.accountKey,
            email: entry.email || null,
            name: entry.name || null,
            alias: entry.alias || '',
            sourceLabel: entry.sourceLabel || 'Saved',
            isActiveAccount: false,
            lastSnapshot: entry.lastSnapshot || null
          });
        }
      }
    }

    return Array.from(found.values()).filter(cred =>
      !this.accountRegistry?.get('codex', cred.accountKey)?.dismissed
    );
  }

  getCredentials() {
    const all = this.discoverCredentials();
    if (all.length > 0) {
      return { token: all[0].token, accountId: all[0].accountId };
    }
    return { token: null, accountId: null };
  }

  buildWindowBucket(id, win, labelOverride = null, now = Date.now()) {
    if (!win || typeof win !== 'object') return null;
    let usedPct = null;
    if (win.used_percent !== undefined && win.used_percent !== null) {
      usedPct = clampPct(Number(win.used_percent));
    } else if (win.utilization !== undefined && win.utilization !== null) {
      const u = Number(win.utilization);
      usedPct = clampPct(u > 1 ? u : u * 100);
    }
    if (usedPct === null) return null;

    const remainingPct = clampPct(100 - usedPct);
    let resetAt = toIsoString(win.reset_at || win.resets_at);
    if (!resetAt && typeof win.reset_after_seconds === 'number' && win.reset_after_seconds > 0) {
      resetAt = new Date(now + win.reset_after_seconds * 1000).toISOString();
    }

    const label = labelOverride || formatWindowLabel(win.limit_window_seconds);
    const windowSeconds = (typeof win.limit_window_seconds === 'number' && win.limit_window_seconds > 0)
      ? win.limit_window_seconds
      : null;
    return {
      id,
      label,
      remainingPct,
      usedPct,
      unlimited: false,
      resetAt,
      windowSeconds,
      detail: '',
      blockedBy: null
    };
  }

  normalize(data, meta = {}, now = Date.now()) {
    if (!data || typeof data !== 'object') return null;
    const plan = formatPlanType(data.plan_type);
    const buckets = [];

    const rl = data.rate_limit;
    if (rl && typeof rl === 'object') {
      const primary = this.buildWindowBucket('codex-primary', rl.primary_window, null, now);
      if (primary) {
        if (rl.limit_reached) primary.blockedBy = 'Limit reached';
        buckets.push(primary);
      }
      const secondary = this.buildWindowBucket('codex-secondary', rl.secondary_window, null, now);
      if (secondary) buckets.push(secondary);
    }

    if (data.code_review_rate_limit?.primary_window) {
      const cr = this.buildWindowBucket('codex-review', data.code_review_rate_limit.primary_window, 'Code Review', now);
      if (cr) buckets.push(cr);
    }

    if (Array.isArray(data.additional_rate_limits)) {
      for (const extra of data.additional_rate_limits) {
        if (!extra || !extra.rate_limit?.primary_window) continue;
        const name = extra.limit_name || extra.metered_feature || 'Additional Limit';
        const b = this.buildWindowBucket(
          `codex-extra-${name.toLowerCase().replace(/[^a-z0-9]+/g, '-')}`,
          extra.rate_limit.primary_window,
          name,
          now
        );
        if (b) buckets.push(b);
      }
    }

    if (data.credits && data.credits.has_credits && data.credits.balance !== null && data.credits.balance !== undefined) {
      buckets.push({
        id: 'codex-credits',
        label: 'Credits',
        remainingPct: data.credits.unlimited ? null : null,
        usedPct: null,
        unlimited: Boolean(data.credits.unlimited),
        resetAt: null,
        detail: data.credits.unlimited ? 'Unlimited' : `Balance: ${data.credits.balance}`,
        blockedBy: data.credits.overage_limit_reached ? 'Overage limit reached' : null
      });
    }

    if (buckets.length === 0) return null;

    // Reset credits: strictly respect what the live usage response says for THIS account.
    // Never resurrect stale credits when `rate_limit_reset_credits` explicitly reports 0!
    let resetCredits = null;
    const rc = data.rate_limit_reset_credits;
    const rcHasExplicitZero = Boolean(
      rc && typeof rc === 'object' &&
      (Number(rc.available_count) || 0) <= 0 &&
      (Number(rc.applicable_available_count) || 0) <= 0
    );

    if (!rcHasExplicitZero) {
      const rcDetails = meta.resetCreditDetails || null;
      const availableList = Array.isArray(rcDetails?.credits)
        ? rcDetails.credits
            .filter((c) => c && c.status === 'available' && (!c.expires_at || !toTimestampMs(c.expires_at) || toTimestampMs(c.expires_at) > now))
            .sort((a, b) => (toTimestampMs(a.expires_at) || Infinity) - (toTimestampMs(b.expires_at) || Infinity))
        : [];
      const firstCredit = availableList[0] || null;

      if ((rc && typeof rc === 'object') || firstCredit) {
        const available = Math.max(
          Number(rc?.available_count) || 0,
          Number(rc?.applicable_available_count) || 0,
          availableList.length
        );
        const applicable = Number(rc?.applicable_available_count) || 0;
        if (available > 0) {
          resetCredits = {
            available,
            applicable,
            creditId: firstCredit?.id || null,
            title: firstCredit?.title || 'Usage reset credit',
            description: firstCredit?.description || '',
            expiresAt: toIsoString(firstCredit?.expires_at),
            claimUrl: CODEX_USAGE_URL
          };
        }
      }
    }

    const subscription = this.parseSubscription(data, meta.subscriptionDetails, now);
    const accountEmail = data.email || meta.email || null;
    const accountId = data.account_id || meta.accountId || null;
    const accountKey = meta.accountKey || accountId || accountEmail || 'default';
    const accountLabel = meta.alias || formatAccountHandle(accountEmail, meta.name, 'Codex');

    return {
      id: meta.cardId || this.id,
      providerType: 'codex',
      name: 'ChatGPT / Codex',
      plan,
      accountId,
      accountKey,
      accountEmail,
      accountLabel,
      accountSource: meta.sourceLabel || 'Codex CLI',
      isActiveAccount: meta.isActiveAccount !== false,
      status: meta.status || 'live',
      statusDetail: meta.statusDetail || '',
      fetchedAt: meta.fetchedAt || now,
      source: meta.source || 'oauth_api',
      resetCredits,
      subscription,
      sections: [{ id: 'codex-main', label: null, buckets }]
    };
  }

  fromCacheForAccount(cred, paths, cardId, status, statusDetail, now = Date.now(), subscriptionDetails = null) {
    const cached = readJsonSafe(paths.usage);
    if (!cached || !cached.data) return null;
    const availInCached = Number(cached.data?.rate_limit_reset_credits?.available_count) || 0;
    const rcCache = availInCached > 0 ? readJsonSafe(paths.resetCredits) : null;
    const subCache = subscriptionDetails || readJsonSafe(paths.subscription)?.data || null;
    return this.normalize(cached.data, {
      cardId,
      accountId: cred.accountId,
      accountKey: cred.accountKey,
      email: cred.email,
      name: cred.name,
      alias: cred.alias,
      sourceLabel: cred.sourceLabel,
      isActiveAccount: cred.isActiveAccount,
      fetchedAt: cached.fetchedAt || now,
      status,
      statusDetail,
      source: 'cache',
      resetCreditDetails: rcCache?.data || null,
      subscriptionDetails: subCache
    }, now);
  }

  async fetchAccount(cred, cardId, opts = {}) {
    const now = Date.now();
    const force = opts.force === true;
    const paths = this.getAccountCachePaths(cred.accountKey);

    const backoff = readBackoff(paths.backoff);
    if (backoff.until > now) {
      return this.fromCacheForAccount(
        cred, paths, cardId, 'rate_limited',
        `Rate limited · retry in ${formatDurationMs(backoff.until - now)}`, now
      );
    }

    if (!force) {
      const cached = readJsonSafe(paths.usage);
      if (cached && cached.data && cached.fetchedAt && (now - cached.fetchedAt) < SHORT_CACHE_MS) {
        const availInCached = Number(cached.data?.rate_limit_reset_credits?.available_count) || 0;
        const rcCache = availInCached > 0 ? readJsonSafe(paths.resetCredits) : null;
        const subscriptionDetails = cred.token
          ? await this.fetchSubscriptionDetails(cred.token, cred.accountId, false, now, paths.subscription)
          : (readJsonSafe(paths.subscription)?.data || null);
        return this.normalize(cached.data, {
          cardId,
          accountId: cred.accountId,
          accountKey: cred.accountKey,
          email: cred.email,
          name: cred.name,
          alias: cred.alias,
          sourceLabel: cred.sourceLabel,
          isActiveAccount: cred.isActiveAccount,
          fetchedAt: cached.fetchedAt,
          status: 'live',
          source: 'oauth_api',
          resetCreditDetails: rcCache?.data || null,
          subscriptionDetails
        }, now);
      }
    }

    const [res, subscriptionDetails] = await Promise.all([
      httpJsonRequest({
        protocol: 'https:',
        hostname: 'chatgpt.com',
        path: '/backend-api/wham/usage',
        method: 'GET',
        headers: this.buildHeaders(cred.token, cred.accountId),
        timeout: 5000
      }),
      this.fetchSubscriptionDetails(cred.token, cred.accountId, force, now, paths.subscription).catch(() => null)
    ]);

    if (res.status === 429) {
      const retrySec = Number(res.headers['retry-after']) || 0;
      const state = recordBackoff(paths.backoff, retrySec, now);
      return this.fromCacheForAccount(
        cred, paths, cardId, 'rate_limited',
        `Rate limited · retry in ${formatDurationMs(state.until - now)}`, now, subscriptionDetails
      );
    }

    if (res.ok && res.json) {
      clearBackoff(paths.backoff);
      writeJsonSafe(paths.usage, { fetchedAt: now, accountId: cred.accountId || null, data: res.json });

      let resetCreditDetails = null;
      const avail = Number(res.json?.rate_limit_reset_credits?.available_count) || 0;
      const applicable = Number(res.json?.rate_limit_reset_credits?.applicable_available_count) || 0;
      if (avail > 0 || applicable > 0) {
        resetCreditDetails = await this.fetchResetCreditDetails(cred.token, cred.accountId, force, now, paths.resetCredits);
      } else {
        // Explicitly clear stale reset credit cache when account has 0 credits
        try { fs.rmSync(paths.resetCredits, { force: true }); } catch {}
      }

      const card = this.normalize(res.json, {
        cardId,
        accountId: cred.accountId,
        accountKey: cred.accountKey,
        email: cred.email,
        name: cred.name,
        alias: cred.alias,
        sourceLabel: cred.sourceLabel,
        isActiveAccount: cred.isActiveAccount,
        fetchedAt: now,
        status: 'live',
        source: 'oauth_api',
        resetCreditDetails,
        subscriptionDetails
      }, now);

      if (card && this.accountRegistry) {
        this.accountRegistry.upsert('codex', card.accountKey, {
          accountId: card.accountId,
          email: card.accountEmail,
          name: cred.name || null,
          sourceLabel: cred.sourceLabel,
          token: cred.token,
          isActiveNow: cred.isActiveAccount,
          lastSnapshot: card
        }, now);
      }

      return card;
    }

    const errMsg = (res.status === 401 || res.status === 403)
      ? (cred.isActiveAccount ? 'Session expired · sign in to Codex' : 'Session expired · switch back to refresh')
      : `Unavailable (HTTP ${res.status || 'network'})`;

    const cachedCard = this.fromCacheForAccount(cred, paths, cardId, cred.isActiveAccount ? 'error' : 'cached', errMsg, now, subscriptionDetails);
    if (cachedCard) return cachedCard;

    if (cred.lastSnapshot) {
      return {
        ...cred.lastSnapshot,
        id: cardId,
        isActiveAccount: cred.isActiveAccount,
        status: 'cached',
        statusDetail: errMsg
      };
    }

    if (!cred.isActiveAccount) return null;

    return {
      id: cardId,
      providerType: 'codex',
      name: 'ChatGPT / Codex',
      plan: 'Codex',
      accountId: cred.accountId,
      accountKey: cred.accountKey,
      accountEmail: cred.email,
      accountLabel: cred.alias || formatAccountHandle(cred.email, cred.name, 'Codex'),
      accountSource: cred.sourceLabel || 'Codex CLI',
      isActiveAccount: true,
      status: 'error',
      statusDetail: errMsg,
      fetchedAt: now,
      source: 'oauth_api',
      subscription: this.parseSubscription({}, subscriptionDetails, now),
      sections: []
    };
  }

  async fetchAll(opts = {}) {
    this.cleanupLegacyUnkeyedCaches();
    const creds = this.discoverCredentials();
    if (creds.length === 0) return [];

    // Active accounts first, then remembered accounts
    creds.sort((a, b) => Number(Boolean(b.isActiveAccount)) - Number(Boolean(a.isActiveAccount)));

    const settled = await Promise.all(
      creds.map((cred, idx) => {
        const cardId = makeAccountCardId('codex', cred.accountKey, idx === 0);
        return this.fetchAccount(cred, cardId, opts).catch(() => null);
      })
    );

    return settled.filter(Boolean);
  }

  async fetch(opts = {}) {
    const all = await this.fetchAll(opts);
    return all[0] || null;
  }
}

module.exports = { CodexProvider, formatPlanType, parseCodexAuthFile };
