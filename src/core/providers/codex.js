/**
 * ChatGPT / OpenAI Codex Provider
 *
 * Accuracy improvements over upstream:
 * - Reads real `plan_type` (Go, Plus, Pro, Team, Enterprise, Free) instead of hardcoding Plus.
 * - Derives exact window labels dynamically from `limit_window_seconds`
 *   (e.g. 10800s -> 3h Window, 18000s -> 5h Window, 604800s -> Weekly Limit, 2592000s -> Monthly Limit)
 *   instead of mislabeling a 30-day Go window as "GPT-4o (3h)".
 * - ONLY renders `secondary_window`, `code_review_rate_limit`, and `additional_rate_limits`
 *   when actually present in the API response (never fabricates a fake "o1 Reasoning 100%" bucket!).
 * - Zero fake 100% fallback when API fails or session expires.
 * - Supports `force: true` cache bypass and persisted 429 exponential backoff.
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
  formatWindowLabel,
  formatDurationMs,
  clampPct,
  readBackoff,
  recordBackoff,
  clearBackoff
} = require('../utils');

const SHORT_CACHE_MS = 35 * 1000;
const RESET_CREDITS_CACHE_MS = 5 * 60 * 1000;
const CODEX_USAGE_URL = 'https://chatgpt.com/codex/settings/usage';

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

class CodexProvider {
  constructor(opts = {}) {
    this.id = 'codex';
    this.explicitToken = (opts.token || '').trim() || null;
    this.cacheDir = opts.cacheDir || CACHE_DIR;
    this.cachePath = path.join(this.cacheDir, 'codex_usage.json');
    this.resetCreditsCachePath = path.join(this.cacheDir, 'codex_reset_credits.json');
    this.backoffPath = path.join(this.cacheDir, 'codex_backoff.json');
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

  async fetchResetCreditDetails(token, accountId, force = false, now = Date.now()) {
    if (!force) {
      const cached = readJsonSafe(this.resetCreditsCachePath);
      if (cached && cached.fetchedAt && (now - cached.fetchedAt) < RESET_CREDITS_CACHE_MS && cached.data) {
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
      writeJsonSafe(this.resetCreditsCachePath, { fetchedAt: now, data: res.json });
      return res.json;
    }
    const fallback = readJsonSafe(this.resetCreditsCachePath);
    return fallback?.data || null;
  }

  async claimResetCredit(creditId = null, idempotencyKeyOverride = null) {
    const { token, accountId } = this.getCredentials();
    if (!token) {
      return { ok: false, error: 'No active Codex session found.', fallbackUrl: CODEX_USAGE_URL };
    }

    let targetId = creditId;
    if (!targetId) {
      const details = await this.fetchResetCreditDetails(token, accountId, true);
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
      try { fs.rmSync(this.cachePath, { force: true }); } catch {}
      try { fs.rmSync(this.resetCreditsCachePath, { force: true }); } catch {}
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

  getCredentials() {
    if (this.explicitToken) {
      return { token: this.explicitToken, accountId: null };
    }

    const home = os.homedir();
    const userProfile = process.env.USERPROFILE || home;
    const appData = process.env.APPDATA || path.join(userProfile, 'AppData', 'Roaming');
    const localApp = process.env.LOCALAPPDATA || path.join(userProfile, 'AppData', 'Local');

    const candidates = [
      path.join(home, '.codex', 'auth.json'),
      path.join(userProfile, '.codex', 'auth.json'),
      path.join(appData, 'ChatGPT', 'auth.json'),
      path.join(localApp, 'ChatGPT', 'auth.json')
    ];

    for (const file of candidates) {
      const parsed = readJsonSafe(file);
      if (!parsed) continue;
      const token = parsed?.tokens?.access_token || parsed?.accessToken || parsed?.access_token;
      const accountId = parsed?.tokens?.account_id || parsed?.accountId || null;
      if (token) return { token, accountId };
    }

    const envToken = process.env.CHATGPT_ACCESS_TOKEN || process.env.CHATGPT_SESSION_TOKEN;
    if (envToken) return { token: envToken.trim(), accountId: null };

    if (process.platform === 'darwin') {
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
            if (t) return { token: t, accountId: j?.accountId || null };
          } catch {
            if (raw.startsWith('ey') || raw.length > 20) return { token: raw, accountId: null };
          }
        } catch {}
      }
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

    let resetCredits = null;
    const rc = data.rate_limit_reset_credits;
    const rcDetails = meta.resetCreditDetails || null;
    const availableList = Array.isArray(rcDetails?.credits)
      ? rcDetails.credits.filter((c) => c && c.status === 'available')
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

    return {
      id: this.id,
      name: 'ChatGPT / Codex',
      plan,
      status: meta.status || 'live',
      statusDetail: meta.statusDetail || '',
      fetchedAt: meta.fetchedAt || now,
      source: meta.source || 'oauth_api',
      resetCredits,
      sections: [{ id: 'codex-main', label: null, buckets }]
    };
  }

  fromCache(status, statusDetail, now = Date.now()) {
    const cached = readJsonSafe(this.cachePath);
    if (!cached || !cached.data) return null;
    const rcCache = readJsonSafe(this.resetCreditsCachePath);
    return this.normalize(cached.data, {
      fetchedAt: cached.fetchedAt || now,
      status,
      statusDetail,
      source: 'cache',
      resetCreditDetails: rcCache?.data || null
    }, now);
  }

  async fetch(opts = {}) {
    const now = Date.now();
    const force = opts.force === true;

    const backoff = readBackoff(this.backoffPath);
    if (backoff.until > now) {
      return this.fromCache('rate_limited', `Rate limited · retry in ${formatDurationMs(backoff.until - now)}`, now);
    }

    if (!force) {
      const cached = readJsonSafe(this.cachePath);
      if (cached && cached.data && cached.fetchedAt && (now - cached.fetchedAt) < SHORT_CACHE_MS) {
        const rcCache = readJsonSafe(this.resetCreditsCachePath);
        return this.normalize(cached.data, {
          fetchedAt: cached.fetchedAt,
          status: 'live',
          source: 'oauth_api',
          resetCreditDetails: rcCache?.data || null
        }, now);
      }
    }

    const { token, accountId } = this.getCredentials();
    if (!token) return null;

    const res = await httpJsonRequest({
      protocol: 'https:',
      hostname: 'chatgpt.com',
      path: '/backend-api/wham/usage',
      method: 'GET',
      headers: this.buildHeaders(token, accountId),
      timeout: 5000
    });

    if (res.status === 429) {
      const retrySec = Number(res.headers['retry-after']) || 0;
      const state = recordBackoff(this.backoffPath, retrySec, now);
      return this.fromCache('rate_limited', `Rate limited · retry in ${formatDurationMs(state.until - now)}`, now);
    }

    if (res.ok && res.json) {
      clearBackoff(this.backoffPath);
      writeJsonSafe(this.cachePath, { fetchedAt: now, data: res.json });

      let resetCreditDetails = null;
      const avail = Number(res.json?.rate_limit_reset_credits?.available_count) || 0;
      if (avail > 0) {
        resetCreditDetails = await this.fetchResetCreditDetails(token, accountId, force, now);
      }

      return this.normalize(res.json, {
        fetchedAt: now,
        status: 'live',
        source: 'oauth_api',
        resetCreditDetails
      }, now);
    }

    const errMsg = (res.status === 401 || res.status === 403)
      ? 'Session expired · sign in to Codex'
      : `Unavailable (HTTP ${res.status || 'network'})`;
    return this.fromCache('error', errMsg, now) || {
      id: this.id,
      name: 'ChatGPT / Codex',
      plan: 'Codex',
      status: 'error',
      statusDetail: errMsg,
      fetchedAt: now,
      source: 'oauth_api',
      sections: []
    };
  }
}

module.exports = { CodexProvider, formatPlanType };
