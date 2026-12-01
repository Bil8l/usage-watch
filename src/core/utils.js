const fs = require('fs');
const path = require('path');
const http = require('http');
const https = require('https');

function stripBom(str) {
  return typeof str === 'string' ? str.replace(/^\uFEFF/, '') : '';
}

function readJsonSafe(filePath) {
  try {
    if (!filePath || !fs.existsSync(filePath)) return null;
    return JSON.parse(stripBom(fs.readFileSync(filePath, 'utf8')));
  } catch {
    return null;
  }
}

function writeJsonSafe(filePath, data, mode = 0o600) {
  try {
    fs.mkdirSync(path.dirname(filePath), { recursive: true });
    const tmp = `${filePath}.${process.pid}.tmp`;
    fs.writeFileSync(tmp, JSON.stringify(data, null, 2), { encoding: 'utf8', mode });
    fs.renameSync(tmp, filePath);
    return true;
  } catch {
    try {
      fs.writeFileSync(filePath, JSON.stringify(data, null, 2), { encoding: 'utf8', mode });
      return true;
    } catch {
      return false;
    }
  }
}

function isPidAlive(pid) {
  const num = Number(pid);
  if (!Number.isInteger(num) || num <= 0) return false;
  try {
    process.kill(num, 0);
    return true;
  } catch (err) {
    return err && err.code === 'EPERM';
  }
}

function toTimestampMs(value) {
  if (value === null || value === undefined || value === '') return null;
  if (typeof value === 'number') {
    if (!Number.isFinite(value) || value <= 0) return null;
    return value > 1e11 ? value : value * 1000;
  }
  const ms = new Date(value).getTime();
  if (!Number.isFinite(ms) || ms < Date.UTC(2020, 0, 1)) return null;
  return ms;
}

function toIsoString(value) {
  const ms = toTimestampMs(value);
  return ms ? new Date(ms).toISOString() : null;
}

function formatDurationMs(diffMs) {
  if (!Number.isFinite(diffMs)) return '';
  if (diffMs <= 0) return 'Now';
  const totalSec = Math.floor(diffMs / 1000);
  if (totalSec < 60) return `${totalSec}s`;
  const totalMin = Math.floor(totalSec / 60);
  const days = Math.floor(totalMin / (24 * 60));
  const hours = Math.floor((totalMin % (24 * 60)) / 60);
  const mins = totalMin % 60;
  if (days > 0) return hours > 0 ? `${days}d ${hours}h` : `${days}d`;
  if (hours > 0) return mins > 0 ? `${hours}h ${mins}m` : `${hours}h`;
  return `${mins}m`;
}

function formatResetCountdown(resetIsoOrMs, now = Date.now()) {
  const target = toTimestampMs(resetIsoOrMs);
  if (!target) return '';
  return formatDurationMs(target - now);
}

function formatWindowLabel(seconds) {
  const s = Number(seconds);
  if (!Number.isFinite(s) || s <= 0) return 'Quota Window';
  if (s < 3600) return `${Math.round(s / 60)}m Window`;
  const hours = s / 3600;
  if (hours < 24) return `${Math.round(hours)}h Window`;
  const days = Math.round(hours / 24);
  if (days === 7) return 'Weekly Limit';
  if (days === 30 || days === 31) return 'Monthly Limit';
  return `${days}d Limit`;
}

function clampPct(value) {
  const n = Number(value);
  if (!Number.isFinite(n)) return null;
  return Math.round(Math.max(0, Math.min(100, n)) * 10) / 10;
}

function httpJsonRequest(options, bodyObj = null) {
  return new Promise((resolve) => {
    const isHttp = options.protocol === 'http:';
    const lib = isHttp ? http : https;
    const bodyStr = bodyObj !== null && bodyObj !== undefined
      ? (typeof bodyObj === 'string' ? bodyObj : JSON.stringify(bodyObj))
      : null;

    const headers = { ...(options.headers || {}) };
    if (bodyStr !== null && headers['Content-Length'] === undefined && headers['content-length'] === undefined) {
      headers['Content-Length'] = Buffer.byteLength(bodyStr);
    }

    const reqOpts = {
      ...options,
      headers,
      timeout: options.timeout || 5000
    };

    const req = lib.request(reqOpts, (res) => {
      let raw = '';
      res.on('data', (chunk) => { raw += chunk; });
      res.on('end', () => {
        let json = null;
        try {
          json = raw ? JSON.parse(raw) : null;
        } catch {
          json = null;
        }
        resolve({
          ok: res.statusCode >= 200 && res.statusCode < 300,
          status: res.statusCode || 0,
          headers: res.headers || {},
          json,
          text: raw
        });
      });
    });

    req.on('error', (err) => {
      resolve({ ok: false, status: 0, headers: {}, json: null, text: '', error: err.code || err.message });
    });
    req.on('timeout', () => {
      req.destroy();
      resolve({ ok: false, status: 0, headers: {}, json: null, text: '', error: 'TIMEOUT' });
    });

    if (bodyStr !== null) req.write(bodyStr);
    req.end();
  });
}

const BACKOFF_MIN_MS = 30 * 1000;
const BACKOFF_BASE_MS = 60 * 1000;
const BACKOFF_MAX_MS = 15 * 60 * 1000;

function readBackoff(filePath) {
  const raw = readJsonSafe(filePath);
  if (!raw || typeof raw !== 'object') return { until: 0, attempts: 0, delayMs: 0 };
  return {
    until: Number(raw.until) || 0,
    attempts: Number(raw.attempts) || 0,
    delayMs: Number(raw.delayMs) || 0
  };
}

function recordBackoff(filePath, retryAfterSeconds = 0, now = Date.now()) {
  const prev = readBackoff(filePath);
  const attempts = (prev.attempts || 0) + 1;
  const expMs = Math.min(BACKOFF_MAX_MS, BACKOFF_BASE_MS * Math.pow(2, attempts - 1));
  let delayMs = expMs;
  if (retryAfterSeconds > 0) {
    const retryMs = Math.min(Math.max(retryAfterSeconds * 1000, BACKOFF_MIN_MS), BACKOFF_MAX_MS);
    delayMs = attempts === 1 ? retryMs : Math.max(expMs, retryMs);
  }
  const state = { until: now + delayMs, attempts, delayMs };
  writeJsonSafe(filePath, state);
  return state;
}

function clearBackoff(filePath) {
  try { fs.rmSync(filePath, { force: true }); } catch {}
}

module.exports = {
  stripBom,
  readJsonSafe,
  writeJsonSafe,
  isPidAlive,
  toTimestampMs,
  toIsoString,
  formatDurationMs,
  formatResetCountdown,
  formatWindowLabel,
  clampPct,
  httpJsonRequest,
  readBackoff,
  recordBackoff,
  clearBackoff,
  BACKOFF_BASE_MS,
  BACKOFF_MAX_MS
};
