/**
 * Google Antigravity IDE Provider
 *
 * Accuracy improvements over upstream:
 * - Filters daemon hub_*.json files by LIVE PID (`process.kill(pid, 0)`) before any network call
 *   so stale hub files never waste timeout budgets or hide active sessions.
 * - Probes live hubs in parallel (HTTP first, then HTTPS) instead of sequential 1.5s timeouts.
 * - Preserves 0.1% fractional precision (no premature rounding to 100% when 98.6%).
 * - Never defaults missing remainingFraction to 100% (reports null/unknown honestly).
 * - Flags 5h buckets that are effectively gated when the matching Weekly bucket is exhausted (0%).
 * - Exposes authoritative ISO reset timestamps and AI Credits availability.
 */

const fs = require('fs');
const os = require('os');
const path = require('path');
const { exec, spawn } = require('child_process');
const util = require('util');
const {
  readJsonSafe,
  isPidAlive,
  httpJsonRequest,
  toIsoString,
  clampPct
} = require('../utils');

const execAsync = util.promisify(exec);

const RPC_SUMMARY_PATH = '/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary';
const RPC_USER_STATUS_PATH = '/exa.language_server_pb.LanguageServerService/GetUserStatus';
const DEFAULT_BODY = {
  metadata: {
    ideName: 'antigravity',
    extensionName: 'live-usage-watch',
    locale: 'en'
  }
};

function shortenBucketName(displayName, bucketId) {
  const id = (bucketId || '').toLowerCase();
  const raw = (displayName || '').trim();
  if (id.includes('5h') || /five\s*hour/i.test(raw)) return '5h Window';
  if (id.includes('weekly') || /weekly/i.test(raw)) {
    if (/argon/i.test(raw)) return 'Argon Weekly';
    return 'Weekly';
  }
  return raw.replace(/\s*Limit\s*Remaining$/i, '').replace(/\s*Remaining$/i, '') || 'Quota';
}

function extractCsrfToken(cmdLine) {
  if (!cmdLine || typeof cmdLine !== 'string') return null;
  const match = cmdLine.match(/--csrf[_-]token(?:=|\s+)["']?([a-z0-9_-]{8,})["']?/i);
  return match ? match[1] : null;
}

class AntigravityProvider {
  constructor() {
    this.id = 'antigravity';
  }

  getDaemonDirs() {
    const home = os.homedir();
    const userProfile = process.env.USERPROFILE || home;
    const localApp = process.env.LOCALAPPDATA || path.join(userProfile, 'AppData', 'Local');
    const appData = process.env.APPDATA || path.join(userProfile, 'AppData', 'Roaming');
    return Array.from(new Set([
      path.join(home, '.gemini', 'antigravity', 'daemon'),
      path.join(userProfile, '.gemini', 'antigravity', 'daemon'),
      path.join(localApp, 'Antigravity', 'daemon'),
      path.join(appData, 'Antigravity', 'daemon'),
      path.join(home, '.antigravity', 'daemon')
    ])).filter((d) => d && fs.existsSync(d));
  }

  findLiveDaemonHubs() {
    const live = [];
    for (const dir of this.getDaemonDirs()) {
      let files = [];
      try {
        files = fs.readdirSync(dir).filter((f) => f.startsWith('hub_') && f.endsWith('.json'));
      } catch {
        continue;
      }

      const entries = [];
      for (const f of files) {
        const full = path.join(dir, f);
        try {
          const stat = fs.statSync(full);
          const data = readJsonSafe(full);
          if (!data || !data.csrfToken || (!data.httpPort && !data.httpsPort)) continue;
          if (!isPidAlive(data.pid)) continue;
          entries.push({
            pid: data.pid,
            csrfToken: data.csrfToken,
            httpPort: data.httpPort || null,
            httpsPort: data.httpsPort || null,
            mtimeMs: stat.mtimeMs
          });
        } catch {}
      }

      entries.sort((a, b) => b.mtimeMs - a.mtimeMs);
      live.push(...entries);
    }
    return live;
  }

  async rpcCall(port, token, rpcPath, useHttps) {
    return httpJsonRequest({
      protocol: useHttps ? 'https:' : 'http:',
      hostname: '127.0.0.1',
      port,
      path: rpcPath,
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'x-codeium-csrf-token': token
      },
      timeout: 1800,
      rejectUnauthorized: false
    }, DEFAULT_BODY);
  }

  async queryHub(hub) {
    const attempts = [];
    if (hub.httpPort) attempts.push({ port: hub.httpPort, https: false });
    if (hub.httpsPort) attempts.push({ port: hub.httpsPort, https: true });

    for (const target of attempts) {
      const [sumRes, userRes] = await Promise.all([
        this.rpcCall(target.port, hub.csrfToken, RPC_SUMMARY_PATH, target.https),
        this.rpcCall(target.port, hub.csrfToken, RPC_USER_STATUS_PATH, target.https)
      ]);
      if (sumRes.ok && sumRes.json) {
        return {
          summary: sumRes.json,
          user: (userRes.ok && userRes.json) ? userRes.json : {},
          source: 'local_rpc'
        };
      }
    }
    return null;
  }

  findLanguageServerBinary() {
    const home = os.homedir();
    const userProfile = process.env.USERPROFILE || home;
    const localApp = process.env.LOCALAPPDATA || path.join(userProfile, 'AppData', 'Local');
    const progFiles = process.env.ProgramFiles || 'C:\\Program Files';
    const candidates = [
      path.join(localApp, 'Programs', 'Antigravity', 'resources', 'app', 'bin', 'language_server_windows_x64.exe'),
      path.join(localApp, 'Programs', 'Antigravity', 'resources', 'bin', 'language_server_windows_x64.exe'),
      path.join(localApp, 'Programs', 'Antigravity', 'bin', 'language_server_windows_x64.exe'),
      path.join(progFiles, 'Antigravity', 'resources', 'app', 'bin', 'language_server_windows_x64.exe'),
      path.join(home, '.gemini', 'antigravity', 'bin', 'language_server_windows_x64.exe'),
      '/Applications/Antigravity.app/Contents/Resources/bin/language_server_macos_arm64',
      '/Applications/Antigravity.app/Contents/Resources/bin/language_server_macos_x64',
      path.join(home, '.local', 'share', 'antigravity', 'bin', 'language_server')
    ];
    return candidates.find((p) => fs.existsSync(p)) || null;
  }

  async findRunningProcessFallback() {
    try {
      if (process.platform === 'win32') {
        const cmd = 'powershell -NoProfile -NonInteractive -Command "Get-CimInstance Win32_Process | Where-Object { $_.Name -match \'language_server\' } | Select-Object ProcessId, CommandLine | ConvertTo-Json"';
        const { stdout } = await execAsync(cmd, { timeout: 4500, windowsHide: true });
        let items = JSON.parse(stdout || '[]');
        if (!Array.isArray(items)) items = [items];
        const procs = [];
        for (const item of items) {
          const csrfToken = extractCsrfToken(item.CommandLine || '');
          if (item.ProcessId && csrfToken) {
            const portMatch = (item.CommandLine || '').match(/--(?:hub|extension_server|http)[_-]port(?:=|\s+)["']?(\d{2,5})["']?/i);
            procs.push({
              pid: item.ProcessId,
              csrfToken,
              httpPort: portMatch ? parseInt(portMatch[1], 10) : null,
              httpsPort: null
            });
          }
        }
        return procs;
      }
    } catch {}
    return [];
  }

  async fetchHeadless() {
    const binPath = this.findLanguageServerBinary();
    if (!binPath) return null;

    const token = 'luw-' + Math.random().toString(36).slice(2, 12);
    const args = [
      '--standalone',
      '--override_ide_name', 'antigravity',
      '--subclient_type', 'hub',
      '--app_data_dir', 'antigravity',
      '--api_server_url', 'https://generativelanguage.googleapis.com',
      '--cloud_code_endpoint', 'https://daily-cloudcode-pa.googleapis.com',
      '--https_server_port', '0',
      '--csrf_token', token
    ];

    const proc = spawn(binPath, args, { stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true });

    return new Promise((resolve) => {
      let done = false;
      const seen = new Set();
      const finish = (val) => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        try { proc.kill(); } catch {}
        resolve(val);
      };

      const timer = setTimeout(() => finish(null), 7000);

      const tryPort = async (port, isHttps) => {
        const key = `${port}:${isHttps}`;
        if (done || seen.has(key)) return;
        seen.add(key);
        for (let i = 0; i < 6 && !done; i++) {
          await new Promise((r) => setTimeout(r, 300));
          if (done) return;
          const [sumRes, userRes] = await Promise.all([
            this.rpcCall(port, token, RPC_SUMMARY_PATH, isHttps),
            this.rpcCall(port, token, RPC_USER_STATUS_PATH, isHttps)
          ]);
          if (sumRes.ok && sumRes.json) {
            finish({ summary: sumRes.json, user: userRes.json || {}, source: 'headless_rpc' });
            return;
          }
        }
      };

      const onText = (buf) => {
        const txt = buf.toString();
        const mHttp = txt.match(/listening on random port at (\d+) for HTTP\b/i);
        if (mHttp) tryPort(parseInt(mHttp[1], 10), false);
        const mHttps = txt.match(/listening on random port at (\d+) for HTTPS\b/i);
        if (mHttps) tryPort(parseInt(mHttps[1], 10), true);
      };

      proc.stdout.on('data', onText);
      proc.stderr.on('data', onText);
      proc.on('error', () => finish(null));
      proc.on('exit', () => finish(null));
    });
  }

  normalize(quotaData, userData, source = 'local_rpc', now = Date.now()) {
    const userStatus = (userData && userData.userStatus) || {};
    const planInfo = (userStatus.planStatus && userStatus.planStatus.planInfo) || {};
    const rawCredits = Array.isArray(userStatus.userTier?.availableCredits)
      ? userStatus.userTier.availableCredits
      : [];
    const aiCreditEntry = rawCredits.find((c) => c.creditType === 'GOOGLE_ONE_AI') || rawCredits[0] || null;
    const aiCredits = aiCreditEntry ? parseInt(aiCreditEntry.creditAmount, 10) || 0 : 0;

    const payload = (quotaData && (quotaData.response || quotaData)) || {};
    const rawGroups = Array.isArray(payload.groups) ? payload.groups : [];

    const sections = [];
    for (const g of rawGroups) {
      const rawBuckets = Array.isArray(g.buckets) ? g.buckets : [];
      if (rawBuckets.length === 0) continue;

      const weeklyBucket = rawBuckets.find((b) =>
        (b.bucketId || '').toLowerCase().includes('weekly') || /weekly/i.test(b.displayName || '')
      );
      const weeklyExhausted = weeklyBucket && typeof weeklyBucket.remainingFraction === 'number' && weeklyBucket.remainingFraction <= 0;

      const buckets = rawBuckets.map((b) => {
        const hasFraction = typeof b.remainingFraction === 'number' && Number.isFinite(b.remainingFraction);
        const remainingPct = hasFraction ? clampPct(b.remainingFraction * 100) : null;
        const usedPct = remainingPct !== null ? clampPct(100 - remainingPct) : null;
        const resetAt = toIsoString(b.resetTime);
        const is5h = (b.bucketId || '').toLowerCase().includes('5h') || /five\s*hour/i.test(b.displayName || '');
        const isWeekly = (b.bucketId || '').toLowerCase().includes('weekly') || /weekly/i.test(b.displayName || '');
        const windowSeconds = is5h ? 5 * 3600 : (isWeekly ? 7 * 86400 : null);

        let detail = '';
        let blockedBy = null;
        if (is5h && weeklyExhausted && remainingPct !== null && remainingPct > 0) {
          blockedBy = 'Gated by weekly limit';
          detail = 'Weekly quota exhausted; 5h window unusable until weekly reset';
        } else if (remainingPct === 0 && aiCredits > 0) {
          detail = `${aiCredits.toLocaleString('en-US')} AI credits available`;
        }

        return {
          id: b.bucketId || `${g.displayName}-${b.displayName}`,
          label: shortenBucketName(b.displayName, b.bucketId),
          remainingPct,
          usedPct,
          unlimited: false,
          resetAt,
          windowSeconds,
          detail,
          blockedBy
        };
      });

      // Put shorter rolling window (5h) before weekly so most urgent quota appears first
      buckets.sort((a, b) => {
        const a5 = a.id.includes('5h') ? 0 : 1;
        const b5 = b.id.includes('5h') ? 0 : 1;
        return a5 - b5;
      });

      sections.push({
        id: (g.displayName || 'antigravity').toLowerCase().replace(/[^a-z0-9]+/g, '-'),
        label: g.displayName || 'Antigravity',
        buckets
      });
    }

    if (sections.length === 0) return null;

    return {
      id: this.id,
      name: 'Antigravity',
      plan: planInfo.planName || (source === 'headless_rpc' ? 'Headless' : 'IDE'),
      status: 'live',
      statusDetail: '',
      fetchedAt: now,
      source,
      sections
    };
  }

  async fetch() {
    // 1. Fast path: live PID-verified daemon hubs probed in parallel
    const liveHubs = this.findLiveDaemonHubs();
    if (liveHubs.length > 0) {
      const results = await Promise.all(liveHubs.slice(0, 4).map((h) => this.queryHub(h)));
      const hit = results.find(Boolean);
      if (hit) return this.normalize(hit.summary, hit.user, hit.source);
    }

    // 2. Fallback: running process inspection
    const procs = await this.findRunningProcessFallback();
    for (const p of procs) {
      if (p.httpPort) {
        const hit = await this.queryHub(p);
        if (hit) return this.normalize(hit.summary, hit.user, hit.source);
      }
    }

    // 3. Fallback: headless language server ONLY if daemon dir or binary exists
    if (this.getDaemonDirs().length > 0 || this.findLanguageServerBinary()) {
      const headless = await this.fetchHeadless();
      if (headless) return this.normalize(headless.summary, headless.user, headless.source);
    }

    return null;
  }
}

module.exports = { AntigravityProvider, shortenBucketName };
