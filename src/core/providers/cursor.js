/**
 * Cursor IDE Provider
 *
 * Accuracy improvements over upstream:
 * - Reads `state.vscdb` cleanly via Node's built-in `node:sqlite` (read-only) before falling back to binary scan.
 * - Uses the API's actual `startOfMonth` to compute the true billing cycle reset date (instead of assuming the 1st).
 * - Never fabricates a fake "100% / 500 fast requests" response when unauthenticated or unreachable.
 */

const fs = require('fs');
const os = require('os');
const path = require('path');
const { CACHE_DIR } = require('../config');
const {
  readJsonSafe,
  writeJsonSafe,
  httpJsonRequest,
  toIsoString,
  clampPct
} = require('../utils');

const SHORT_CACHE_MS = 60 * 1000;

function extractTokenFromSqlite(dbPath) {
  try {
    const { DatabaseSync } = require('node:sqlite');
    const db = new DatabaseSync(dbPath, { readOnly: true });
    try {
      const row = db.prepare(
        "SELECT value FROM ItemTable WHERE key IN ('cursorAuth/accessToken', 'cursorAuth/token', 'workos_access_token', 'WorkosCursorSessionToken') LIMIT 1"
      ).get();
      if (row && typeof row.value === 'string' && row.value.trim().length > 10) {
        return row.value.trim();
      }
    } finally {
      db.close();
    }
  } catch {}

  try {
    const str = fs.readFileSync(dbPath).toString('latin1');
    const m = str.match(/(?:cursorAuth\/(?:accessToken|token)|WorkosCursorSessionToken|workos_access_token)[\x00-\x1f]*([a-zA-Z0-9_\-.]{20,})/);
    if (m && m[1]) return m[1];
  } catch {}
  return null;
}

class CursorProvider {
  constructor(opts = {}) {
    this.id = 'cursor';
    this.explicitToken = (opts.token || process.env.CURSOR_TOKEN || process.env.CURSOR_SESSION_TOKEN || '').trim() || null;
    this.cacheDir = opts.cacheDir || CACHE_DIR;
    this.cachePath = path.join(this.cacheDir, 'cursor_usage.json');
  }

  getDbCandidates() {
    const home = os.homedir();
    if (process.platform === 'darwin') {
      return [path.join(home, 'Library', 'Application Support', 'Cursor', 'User', 'globalStorage', 'state.vscdb')];
    }
    if (process.platform === 'win32') {
      const appdata = process.env.APPDATA || path.join(home, 'AppData', 'Roaming');
      const local = process.env.LOCALAPPDATA || path.join(home, 'AppData', 'Local');
      return [
        path.join(appdata, 'Cursor', 'User', 'globalStorage', 'state.vscdb'),
        path.join(local, 'Cursor', 'User', 'globalStorage', 'state.vscdb')
      ];
    }
    return [path.join(home, '.config', 'Cursor', 'User', 'globalStorage', 'state.vscdb')];
  }

  resolveToken() {
    if (this.explicitToken) return this.explicitToken;
    for (const dbPath of this.getDbCandidates()) {
      if (!fs.existsSync(dbPath)) continue;
      const tok = extractTokenFromSqlite(dbPath);
      if (tok) return tok;
    }
    return null;
  }

  normalize(data, meta = {}, now = Date.now()) {
    if (!data || typeof data !== 'object') return null;
    const primary = data['gpt-4'] || data.premium || null;
    const numUsed = primary?.numRequests ?? data.numFastRequests;
    const maxReqs = primary?.maxRequestUsage ?? data.maxFastRequests;
    if (typeof numUsed !== 'number' || typeof maxReqs !== 'number' || maxReqs <= 0) return null;

    const remaining = Math.max(0, maxReqs - numUsed);
    const remainingPct = clampPct((remaining / maxReqs) * 100);
    const usedPct = clampPct(100 - remainingPct);

    let resetAt = null;
    let windowSeconds = 30 * 86400;
    if (data.startOfMonth) {
      const start = new Date(data.startOfMonth);
      if (!Number.isNaN(start.getTime())) {
        const next = new Date(start);
        next.setUTCMonth(next.getUTCMonth() + 1);
        resetAt = next.toISOString();
        const spanSec = Math.round((next.getTime() - start.getTime()) / 1000);
        if (spanSec > 0) windowSeconds = spanSec;
      }
    }

    const resetIso = toIsoString(resetAt);
    const periodStart = toIsoString(data.startOfMonth);
    const subscription = resetIso
      ? {
          status: 'active',
          endsAt: resetIso,
          periodStart,
          billingPeriod: 'monthly',
          willRenew: null,
          estimated: false,
          source: 'api',
          actionUrl: 'https://www.cursor.com/settings'
        }
      : null;

    return {
      id: this.id,
      name: 'Cursor',
      plan: 'Pro',
      status: meta.status || 'live',
      statusDetail: meta.statusDetail || '',
      fetchedAt: meta.fetchedAt || now,
      source: meta.source || 'oauth_api',
      subscription,
      sections: [
        {
          id: 'cursor-main',
          label: null,
          buckets: [
            {
              id: 'cursor-fast-requests',
              label: 'Fast Requests',
              remainingPct,
              usedPct,
              unlimited: false,
              resetAt: resetIso,
              windowSeconds,
              detail: `${remaining.toLocaleString('en-US')} / ${maxReqs.toLocaleString('en-US')} left`,
              blockedBy: remaining === 0 ? 'Fast requests exhausted' : null
            }
          ]
        }
      ]
    };
  }

  async fetch(opts = {}) {
    const now = Date.now();
    if (!opts.force) {
      const cached = readJsonSafe(this.cachePath);
      if (cached && cached.data && cached.fetchedAt && (now - cached.fetchedAt) < SHORT_CACHE_MS) {
        return this.normalize(cached.data, { fetchedAt: cached.fetchedAt, status: 'live' }, now);
      }
    }

    const token = this.resolveToken();
    if (!token) return null;

    const res = await httpJsonRequest({
      protocol: 'https:',
      hostname: 'www.cursor.com',
      path: '/api/usage',
      method: 'GET',
      headers: {
        'Authorization': `Bearer ${token}`,
        'Cookie': `WorkosCursorSessionToken=${token}`,
        'Accept': 'application/json',
        'User-Agent': 'Cursor/0.45'
      },
      timeout: 4500
    });

    if (res.ok && res.json) {
      writeJsonSafe(this.cachePath, { fetchedAt: now, data: res.json });
      return this.normalize(res.json, { fetchedAt: now, status: 'live' }, now);
    }

    const cached = readJsonSafe(this.cachePath);
    if (cached && cached.data) {
      return this.normalize(cached.data, {
        fetchedAt: cached.fetchedAt || now,
        status: 'error',
        statusDetail: `Unavailable (HTTP ${res.status || 'network'})`,
        source: 'cache'
      }, now);
    }
    return null;
  }
}

module.exports = { CursorProvider };
