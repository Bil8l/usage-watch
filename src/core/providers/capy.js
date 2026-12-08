/**
 * Capy Provider
 *
 * Reads real quota data from Capy's official public API:
 * - `GET /api/v1/usage/balance` → spendable credit balance, unlimited flag,
 *   and current subscription period.
 * - `GET /api/v1/usage`        → billed LLM / image / machine totals and token
 *   counts for the subscription period (or the UTC calendar month without a plan).
 *
 * The public API authenticates with an organization API key minted in Capy's
 * Settings → API (env `CAPY_API_KEY` or `providers.capy.token` in config.json).
 * The Capy desktop executable is auto-detected for install status, but its local
 * device credentials are never read: they are pairing credentials, not API keys.
 *
 * Honest numbers only: no percentage bar is fabricated for the dollar balance
 * (the API exposes no total entitlement), and non-finite payloads ("Infinity",
 * "NaN") are dropped instead of rendered.
 */

const fs = require('fs');
const path = require('path');
const { CACHE_DIR } = require('../config');
const {
  readJsonSafe,
  writeJsonSafe,
  httpJsonRequest,
  toIsoString,
  toTimestampMs,
  formatDurationMs,
  readBackoff,
  recordBackoff,
  clearBackoff
} = require('../utils');

const SHORT_CACHE_MS = 45 * 1000;
const API_HOST = 'api.capy.ai';

function detectDesktopInstall() {
  const candidates = [];
  if (process.platform === 'win32') {
    const localAppData = process.env.LOCALAPPDATA || path.join(require('os').homedir(), 'AppData', 'Local');
    candidates.push(path.join(localAppData, 'Programs', 'Capy', 'Capy.exe'));
  } else if (process.platform === 'darwin') {
    candidates.push('/Applications/Capy.app/Contents/MacOS/Capy');
  } else {
    candidates.push('/usr/bin/capy', '/usr/local/bin/capy');
  }
  for (const p of candidates) {
    try {
      if (fs.existsSync(p)) return p;
    } catch {}
  }
  return null;
}

function finiteNumber(value) {
  if (typeof value === 'number') {
    return Number.isFinite(value) ? value : null;
  }
  // The API encodes non-finite values as the strings "Infinity"/"-Infinity"/"NaN"
  if (typeof value === 'string') {
    return null;
  }
  return null;
}

function formatMoney(value) {
  const n = finiteNumber(value);
  if (n === null) return null;
  const abs = Math.abs(n);
  const sign = n < 0 ? '-' : '';
  if (abs >= 10000) return `${sign}$${(abs / 1000).toFixed(1)}k`;
  return `${sign}$${abs.toFixed(2)}`;
}

function formatTokens(value) {
  const n = finiteNumber(value);
  if (n === null || n <= 0) return null;
  if (n >= 1e9) return `${(n / 1e9).toFixed(1)}B`;
  if (n >= 1e6) return `${(n / 1e6).toFixed(1)}M`;
  if (n >= 1e3) return `${(n / 1e3).toFixed(1)}k`;
  return `${Math.round(n)}`;
}

function utcMonthWindow(now = Date.now()) {
  const d = new Date(now);
  const start = new Date(Date.UTC(d.getUTCFullYear(), d.getUTCMonth(), 1));
  const end = new Date(Date.UTC(d.getUTCFullYear(), d.getUTCMonth() + 1, 1));
  return { from: start.toISOString(), to: end.toISOString() };
}

/**
 * True when a cached usage report covers a sub-window of the requested period, so
 * it is safe to fall back to on a transient report failure. The API may clamp the
 * echoed window (e.g. `to` capped at the current time for an in-progress period),
 * so this checks containment of the report's window rather than exact equality —
 * while still rejecting any report from a prior period (its start precedes the
 * requested window's start).
 */
function reportMatchesWindow(report, win) {
  if (!report || typeof report !== 'object') return false;
  const from = toTimestampMs(report.from);
  const to = toTimestampMs(report.to);
  const winFrom = toTimestampMs(win.from);
  const winTo = toTimestampMs(win.to);
  if (from === null || to === null || winFrom === null || winTo === null) return false;
  // Daily usage buckets can extend one day past a period end; allow that slack
  return from >= winFrom && to <= winTo + 24 * 3600 * 1000;
}

class CapyProvider {
  constructor(opts = {}) {
    this.id = 'capy';
    this.explicitToken = (opts.token || '').trim() || null;
    this.cacheDir = opts.cacheDir || CACHE_DIR;
    this.cachePath = path.join(this.cacheDir, 'capy_usage.json');
    this.backoffPath = path.join(this.cacheDir, 'capy_backoff.json');
  }

  resolveToken() {
    if (this.explicitToken) return this.explicitToken;
    const envTok = (process.env.CAPY_API_KEY || '').trim();
    return envTok || null;
  }

  /**
   * Builds card buckets from a cached { balance, report } payload pair.
   * Returns null when neither response carries usable data.
   */
  normalize(cached, meta = {}, now = Date.now()) {
    if (!cached || typeof cached !== 'object') return null;
    const balance = cached.balance && typeof cached.balance === 'object' ? cached.balance : null;
    const report = cached.report && typeof cached.report === 'object' ? cached.report : null;
    if (!balance && !report) return null;

    const buckets = [];
    const periodStart = balance ? toIsoString(balance.periodStart) : null;
    const periodEnd = balance ? toIsoString(balance.periodEnd) : null;

    // Credit Balance: percentage bars are only emitted when a real entitlement exists
    if (balance) {
      const unlimited = balance.unlimited === true;
      const remaining = finiteNumber(balance.remainingDollars);
      if (unlimited) {
        buckets.push({
          id: 'capy-balance',
          label: 'Credit Balance',
          remainingPct: null,
          usedPct: null,
          unlimited: true,
          resetAt: periodEnd,
          detail: 'Unlimited on plan',
          blockedBy: null
        });
      } else if (remaining !== null) {
        buckets.push({
          id: 'capy-balance',
          label: 'Credit Balance',
          remainingPct: null,
          usedPct: null,
          unlimited: false,
          resetAt: periodEnd,
          detail: `${formatMoney(remaining)} spendable left`,
          blockedBy: remaining < 0 ? 'Balance overdrawn' : null
        });
      }
    }

    // Period Usage: billed totals for the subscription period (or UTC month)
    if (report && report.totals && typeof report.totals === 'object') {
      const billed = finiteNumber(report.totals.billedDollars);
      const llm = finiteNumber(report.totals.llmDollars);
      const vm = finiteNumber(report.totals.vmDollars);
      const images = finiteNumber(report.totals.imageDollars);
      if (billed !== null && billed !== 0) {
        const parts = [`LLM ${formatMoney(llm) || '$0.00'}`, `VM ${formatMoney(vm) || '$0.00'}`];
        if (images !== null && images !== 0) parts.push(`Img ${formatMoney(images)}`);
        buckets.push({
          id: 'capy-usage',
          label: 'Period Usage',
          remainingPct: null,
          usedPct: null,
          unlimited: false,
          resetAt: periodEnd,
          windowSeconds: periodEnd && periodStart
            ? Math.max(1, Math.round((new Date(periodEnd).getTime() - new Date(periodStart).getTime()) / 1000))
            : undefined,
          detail: `${formatMoney(billed)} billed · ${parts.join(' · ')}`,
          blockedBy: null
        });
      }

      const inTok = formatTokens(report.tokens ? report.tokens.inputTokens : null);
      const outTok = formatTokens(report.tokens ? report.tokens.outputTokens : null);
      if (inTok || outTok) {
        buckets.push({
          id: 'capy-tokens',
          label: 'Tokens',
          remainingPct: null,
          usedPct: null,
          unlimited: false,
          resetAt: periodEnd,
          detail: `${inTok ? `${inTok} in` : ''}${inTok && outTok ? ' · ' : ''}${outTok ? `${outTok} out` : ''}`,
          blockedBy: null
        });
      }
    }

    if (buckets.length === 0) return null;

    const installPath = detectDesktopInstall();
    return {
      id: this.id,
      name: 'Capy',
      plan: balance && balance.unlimited === true ? 'Unlimited' : (periodStart ? 'Capy' : null),
      status: meta.status || 'live',
      statusDetail: meta.statusDetail || (installPath ? '' : ''),
      fetchedAt: meta.fetchedAt || now,
      source: meta.source || (installPath ? 'usage_api+desktop' : 'usage_api'),
      sections: [{ id: 'capy-main', label: null, buckets }]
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

  async fetchUsageReport(from, to) {
    const params = [];
    if (from) params.push(`from=${encodeURIComponent(from)}`);
    if (to) params.push(`to=${encodeURIComponent(to)}`);
    const query = params.length > 0 ? `?${params.join('&')}` : '';
    return httpJsonRequest({
      protocol: 'https:',
      hostname: API_HOST,
      path: `/api/v1/usage${query}`,
      method: 'GET',
      headers: {
        'Authorization': `Bearer ${this.token}`,
        'Accept': 'application/json',
        'User-Agent': 'UsageWatch/1.0'
      },
      timeout: 5000
    });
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
        // Reuse the persisted status so a degraded reading never resurfaces as live
        return this.normalize(cached.data, {
          fetchedAt: cached.fetchedAt,
          status: cached.data.status || 'live',
          statusDetail: cached.data.statusDetail || '',
          source: 'usage_api'
        }, now);
      }
    }

    this.token = this.resolveToken();
    if (!this.token) return null;

    // Balance first: its subscription period scopes the usage report window
    const balanceRes = await httpJsonRequest({
      protocol: 'https:',
      hostname: API_HOST,
      path: '/api/v1/usage/balance',
      method: 'GET',
      headers: {
        'Authorization': `Bearer ${this.token}`,
        'Accept': 'application/json',
        'User-Agent': 'UsageWatch/1.0'
      },
      timeout: 5000
    });

    if (balanceRes.status === 429) {
      const retrySec = Number(balanceRes.headers['retry-after']) || 0;
      const state = recordBackoff(this.backoffPath, retrySec, now);
      return this.fromCache('rate_limited', `Rate limited · retry in ${formatDurationMs(state.until - now)}`, now);
    }

    if (!balanceRes.ok || !balanceRes.json) {
      const detail = balanceRes.status === 401
        ? 'API key rejected (HTTP 401) · mint a new key in Capy Settings → API'
        : `Unavailable (HTTP ${balanceRes.status || 'network'})`;
      return this.fromCache('error', detail, now);
    }

    const balance = balanceRes.json;
    const periodStart = toIsoString(balance.periodStart);
    const periodEnd = toIsoString(balance.periodEnd);
    const window = periodStart && periodEnd
      ? { from: periodStart, to: periodEnd }
      : utcMonthWindow(now);

    // Keep the last good report on hand so a report failure can't erase it
    const prevCache = readJsonSafe(this.cachePath);
    const prevReport = prevCache && prevCache.data ? prevCache.data.report : null;

    const reportRes = await this.fetchUsageReport(window.from, window.to);

    let report = null;
    let status = 'live';
    let statusDetail = '';
    if (reportRes.ok && reportRes.json) {
      report = reportRes.json;
      clearBackoff(this.backoffPath);
    } else {
      // Balance succeeded but the report failed: keep the cached report only when it
      // still covers the current window (a period rollover must never show old usage),
      // surface the degraded state, and honor backoff so rate-limited polling doesn't continue
      if (reportRes.status === 429) {
        const retrySec = Number(reportRes.headers['retry-after']) || 0;
        recordBackoff(this.backoffPath, retrySec, now);
      }
      report = reportMatchesWindow(prevReport, window) ? prevReport : null;
      status = 'error';
      statusDetail = `Usage report unavailable (HTTP ${reportRes.status || 'network'})`;
    }

    const payload = { balance, report };
    if (status !== 'live') {
      payload.status = status;
      payload.statusDetail = statusDetail;
    }
    writeJsonSafe(this.cachePath, { fetchedAt: now, data: payload });
    return this.normalize(payload, { fetchedAt: now, status, statusDetail, source: 'usage_api' }, now);
  }
}

module.exports = { CapyProvider, detectDesktopInstall, finiteNumber, formatMoney, formatTokens, utcMonthWindow, reportMatchesWindow };
