/**
 * GitHub Copilot Provider
 *
 * Accuracy improvements over upstream:
 * - Queries the REAL quota endpoint `https://api.github.com/copilot_internal/user`
 *   which returns live `quota_snapshots` (chat, completions, premium_interactions)
 *   with exact `remaining`, `entitlement`, `percent_remaining`, `unlimited`, and `quota_reset_date_utc`.
 * - Upstream called `/copilot_internal/v2/token` and ALWAYS hardcoded 100%!
 * - Skips snapshots with `has_quota === false` and `unlimited === false` so unavailable tiers
 *   don't pollute the HUD with misleading 0% or fake 100% bars.
 * - Zero fake 100% fallback when VS Code is installed without valid auth.
 */

const fs = require('fs');
const os = require('os');
const path = require('path');
const { execFileSync } = require('child_process');
const { CACHE_DIR } = require('../config');
const {
  readJsonSafe,
  writeJsonSafe,
  httpJsonRequest,
  toIsoString,
  clampPct,
  formatDurationMs,
  readBackoff,
  recordBackoff,
  clearBackoff
} = require('../utils');

const SHORT_CACHE_MS = 45 * 1000;

const SNAPSHOT_ORDER = [
  { key: 'premium_interactions', label: 'Premium Requests' },
  { key: 'chat', label: 'Chat' },
  { key: 'completions', label: 'Completions' }
];

function formatCopilotPlan(plan, sku) {
  const raw = (plan || sku || '').toLowerCase();
  if (raw.includes('enterprise')) return 'Enterprise';
  if (raw.includes('business')) return 'Business';
  if (raw.includes('pro_plus') || raw.includes('pro+')) return 'Pro+';
  if (raw.includes('free')) return 'Free';
  if (raw.includes('individual') || raw.includes('pro')) return 'Individual';
  return 'Copilot';
}

class CopilotProvider {
  constructor(opts = {}) {
    this.id = 'copilot';
    this.explicitToken = (opts.token || '').trim() || null;
    this.cacheDir = opts.cacheDir || CACHE_DIR;
    this.cachePath = path.join(this.cacheDir, 'copilot_usage.json');
    this.backoffPath = path.join(this.cacheDir, 'copilot_backoff.json');
  }

  resolveToken() {
    if (this.explicitToken) return this.explicitToken;
    const envTok = (process.env.GITHUB_COPILOT_TOKEN || process.env.GITHUB_TOKEN || process.env.GH_TOKEN || '').trim();
    if (envTok) return envTok;

    // 1. Check github-copilot hosts.json / apps.json
    const home = os.homedir();
    const dirs = [path.join(home, '.config', 'github-copilot')];
    if (process.platform === 'win32') {
      dirs.unshift(path.join(process.env.LOCALAPPDATA || path.join(home, 'AppData', 'Local'), 'github-copilot'));
    }
    for (const dir of dirs) {
      for (const file of ['hosts.json', 'apps.json']) {
        const parsed = readJsonSafe(path.join(dir, file));
        if (!parsed || typeof parsed !== 'object') continue;
        for (const entry of Object.values(parsed)) {
          if (entry && entry.oauth_token) return entry.oauth_token;
        }
      }
    }

    // 2. Fallback: gh CLI auth token
    try {
      const ghTok = execFileSync('gh', ['auth', 'token'], {
        timeout: 2000,
        encoding: 'utf8',
        stdio: ['ignore', 'pipe', 'ignore'],
        windowsHide: true
      }).trim();
      if (ghTok && ghTok.startsWith('gh')) return ghTok;
    } catch {}

    return null;
  }

  normalize(data, meta = {}, now = Date.now()) {
    if (!data || typeof data !== 'object') return null;
    const snapshots = data.quota_snapshots;
    if (!snapshots || typeof snapshots !== 'object') return null;

    const resetAt = toIsoString(data.quota_reset_date_utc || data.quota_reset_date);
    let periodStart = null;
    let windowSeconds = 30 * 86400;
    if (resetAt) {
      const end = new Date(resetAt);
      const start = new Date(end.getTime());
      start.setUTCMonth(start.getUTCMonth() - 1);
      periodStart = start.toISOString();
      const diffSec = Math.round((end.getTime() - start.getTime()) / 1000);
      if (diffSec > 0) windowSeconds = diffSec;
    }
    const buckets = [];

    for (const { key, label } of SNAPSHOT_ORDER) {
      const snap = snapshots[key];
      if (!snap || typeof snap !== 'object') continue;

      if (snap.unlimited === true) {
        buckets.push({
          id: `copilot-${key}`,
          label,
          remainingPct: null,
          usedPct: null,
          unlimited: true,
          resetAt,
          detail: 'Unlimited on plan',
          blockedBy: null
        });
        continue;
      }

      if (snap.has_quota === false) continue;

      let remainingPct = null;
      if (typeof snap.percent_remaining === 'number' && Number.isFinite(snap.percent_remaining)) {
        remainingPct = clampPct(snap.percent_remaining);
      } else if (typeof snap.remaining === 'number' && typeof snap.entitlement === 'number' && snap.entitlement > 0) {
        remainingPct = clampPct((snap.remaining / snap.entitlement) * 100);
      }
      if (remainingPct === null) continue;

      const usedPct = clampPct(100 - remainingPct);
      const hasCounts = typeof snap.remaining === 'number' && typeof snap.entitlement === 'number' && snap.entitlement > 0;
      const detail = hasCounts
        ? `${snap.remaining.toLocaleString('en-US')} / ${snap.entitlement.toLocaleString('en-US')} left`
        : '';

      buckets.push({
        id: `copilot-${key}`,
        label,
        remainingPct,
        usedPct,
        unlimited: false,
        resetAt,
        windowSeconds,
        detail,
        blockedBy: (snap.overage_count > 0 && !snap.overage_permitted) ? 'Quota reached' : null
      });
    }

    if (buckets.length === 0) return null;

    const rawSku = (data.access_type_sku || '').toLowerCase();
    const rawPlan = (data.copilot_plan || '').toLowerCase();
    const isFree = rawSku.includes('free') || rawPlan === 'free';
    const subscription = (!isFree && resetAt)
      ? {
          status: 'active',
          endsAt: resetAt,
          periodStart,
          billingPeriod: 'monthly',
          willRenew: null,
          estimated: false,
          source: 'api',
          actionUrl: 'https://github.com/settings/billing'
        }
      : null;

    return {
      id: this.id,
      name: 'GitHub Copilot',
      plan: formatCopilotPlan(data.copilot_plan, data.access_type_sku),
      status: meta.status || 'live',
      statusDetail: meta.statusDetail || '',
      fetchedAt: meta.fetchedAt || now,
      source: meta.source || 'oauth_api',
      subscription,
      sections: [{ id: 'copilot-main', label: null, buckets }]
    };
  }

  fromCache(status, statusDetail, now = Date.now()) {
    const cached = readJsonSafe(this.cachePath);
    if (!cached || !cached.data) return null;
    return this.normalize(cached.data, {
      fetchedAt: cached.fetchedAt || now,
      status,
      statusDetail,
      source: 'cache'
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
        return this.normalize(cached.data, { fetchedAt: cached.fetchedAt, status: 'live', source: 'oauth_api' }, now);
      }
    }

    const token = this.resolveToken();
    if (!token) return null;

    const res = await httpJsonRequest({
      protocol: 'https:',
      hostname: 'api.github.com',
      path: '/copilot_internal/user',
      method: 'GET',
      headers: {
        'Authorization': token.startsWith('gh') ? `token ${token}` : `Bearer ${token}`,
        'Accept': 'application/json',
        'Editor-Version': 'vscode/1.96.0',
        'User-Agent': 'GithubCopilot/1.250.0'
      },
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
      return this.normalize(res.json, { fetchedAt: now, status: 'live', source: 'oauth_api' }, now);
    }

    // If token exists (e.g. generic gh token) but user has no Copilot subscription (404/403), omit quietly unless we had cache
    return this.fromCache('error', `Unavailable (HTTP ${res.status || 'network'})`, now);
  }
}

module.exports = { CopilotProvider, formatCopilotPlan };
