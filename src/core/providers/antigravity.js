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
const { exec, execFile, spawn } = require('child_process');
const util = require('util');
const { CACHE_DIR } = require('../config');
const {
  readJsonSafe,
  writeJsonSafe,
  isPidAlive,
  httpJsonRequest,
  toIsoString,
  toTimestampMs,
  clampPct
} = require('../utils');
const {
  shortHash,
  formatAccountHandle,
  makeAccountCardId
} = require('../account_registry');

const execAsync = util.promisify(exec);
const T3_OAUTH_CACHE_MS = 45 * 1000;
const CLOUDCODE_HOST = 'daily-cloudcode-pa.googleapis.com';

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
  constructor(opts = {}) {
    this.id = 'antigravity';
    this.accountRegistry = opts.accountRegistry || null;
    this.cacheDir = opts.cacheDir || CACHE_DIR;
  }

  discoverT3AntigravityTokens() {
    const accounts = new Map();
    const root = path.join(os.homedir(), '.t3', 'userdata', 'providers', 'antigravity');
    if (!fs.existsSync(root)) return accounts;
    try {
      for (const sub of fs.readdirSync(root)) {
        const subDir = path.join(root, sub);
        const tokCandidates = [
          path.join(subDir, 'antigravity-acp', 'antigravity-oauth-token'),
          path.join(subDir, 'usage-home', '.gemini', 'antigravity-cli', 'antigravity-oauth-token')
        ];
        for (const tf of tokCandidates) {
          const parsed = readJsonSafe(tf);
          const email = parsed?.id_token_email || parsed?.email;
          const accessToken = parsed?.token?.access_token || parsed?.access_token || null;
          if (typeof email !== 'string' || !email.includes('@') || !accessToken) continue;
          const normEmail = email.trim().toLowerCase();
          const expMs = toTimestampMs(parsed?.token?.expiry || parsed?.token?.expiry_date) || 0;
          const prev = accounts.get(normEmail);
          if (!prev || expMs > prev.expMs) {
            accounts.set(normEmail, {
              email: normEmail,
              accessToken: String(accessToken).trim(),
              expMs
            });
          }
        }
      }
    } catch {}
    return accounts;
  }

  async fetchT3AccountDirectOAuth(acct, force = false, now = Date.now()) {
    if (!acct || !acct.email || !acct.accessToken) return null;
    const cacheFile = path.join(this.cacheDir, `ag_oauth_${shortHash(acct.email, 10)}.json`);
    if (!force) {
      const cached = readJsonSafe(cacheFile);
      if (cached && cached.fetchedAt && (now - cached.fetchedAt) < T3_OAUTH_CACHE_MS && cached.summary) {
        return { summary: cached.summary, user: cached.user || {}, source: 't3_oauth' };
      }
    }

    const headers = {
      'Authorization': `Bearer ${acct.accessToken}`,
      'Content-Type': 'application/json',
      'User-Agent': 'antigravity/1.5.30'
    };

    const loadRes = await httpJsonRequest({
      protocol: 'https:',
      hostname: CLOUDCODE_HOST,
      path: '/v1internal:loadCodeAssist',
      method: 'POST',
      headers,
      timeout: 4500
    }, { metadata: { ideType: 'ANTIGRAVITY' } });

    if (!loadRes.ok || !loadRes.json) {
      const stale = readJsonSafe(cacheFile);
      if (stale && stale.summary) {
        return { summary: stale.summary, user: stale.user || {}, source: 't3_oauth_cache' };
      }
      return null;
    }

    const project = loadRes.json.cloudaicompanionProject || 'aicode-consumers';
    const [modelsRes, summaryMetaRes, quotaRes] = await Promise.all([
      httpJsonRequest({
        protocol: 'https:',
        hostname: CLOUDCODE_HOST,
        path: '/v1internal:fetchAvailableModels',
        method: 'POST',
        headers,
        timeout: 4500
      }, { project }),
      httpJsonRequest({
        protocol: 'https:',
        hostname: CLOUDCODE_HOST,
        path: '/v1internal:retrieveUserQuotaSummary',
        method: 'POST',
        headers,
        timeout: 4500
      }, { project, metadata: { ideName: 'antigravity', ideType: 'ANTIGRAVITY' } }),
      httpJsonRequest({
        protocol: 'https:',
        hostname: CLOUDCODE_HOST,
        path: '/v1internal:retrieveUserQuota',
        method: 'POST',
        headers,
        timeout: 4500
      }, { project })
    ]);

    const summaryRes = (summaryMetaRes.ok && Array.isArray(summaryMetaRes.json?.groups))
      ? summaryMetaRes
      : await httpJsonRequest({
          protocol: 'https:',
          hostname: CLOUDCODE_HOST,
          path: '/v1internal:retrieveUserQuotaSummary',
          method: 'POST',
          headers,
          timeout: 4500
        }, { project });

    const groups = [];

    // Check retrieveUserQuota buckets for any Gemini weekly entry
    const rawQuotaBuckets = Array.isArray(quotaRes.json?.buckets) ? quotaRes.json.buckets : [];
    const geminiQuotaWeekly = rawQuotaBuckets.find((b) =>
      /gemini/i.test(String(b.modelId || b.bucketId || '')) &&
      (/weekly|week|7d/i.test(String(b.tokenType || b.window || b.bucketId || ''))) &&
      typeof b.remainingFraction === 'number'
    ) || null;

    // 1. Gemini Models group from fetchAvailableModels (exact per-account remainingFraction & resetTime)
    if (modelsRes.ok && modelsRes.json?.models && typeof modelsRes.json.models === 'object') {
      const geminiEntries = Object.entries(modelsRes.json.models).filter(
        ([id, m]) => /^gemini/i.test(id) && m?.quotaInfo && typeof m.quotaInfo.remainingFraction === 'number'
      );
      if (geminiEntries.length > 0) {
        // Pick primary flagship/lowest remaining fraction among Gemini models for accurate 5h reading
        geminiEntries.sort((a, b) => a[1].quotaInfo.remainingFraction - b[1].quotaInfo.remainingFraction);
        const picked = geminiEntries[0][1].quotaInfo;
        const geminiBuckets = [
          {
            bucketId: 'gemini-5h',
            displayName: 'Five Hour Limit Remaining',
            remainingFraction: picked.remainingFraction,
            resetTime: picked.resetTime || null
          }
        ];
        if (geminiQuotaWeekly) {
          geminiBuckets.push({
            bucketId: 'gemini-weekly',
            displayName: 'Weekly Limit Remaining',
            remainingFraction: geminiQuotaWeekly.remainingFraction,
            resetTime: geminiQuotaWeekly.resetTime || null
          });
        }
        groups.push({
          displayName: 'Gemini Models',
          buckets: geminiBuckets
        });
      }
    }

    // 2. Claude and GPT models group (or any additional groups) from retrieveUserQuotaSummary
    const apiGroups = Array.isArray(summaryRes.json?.groups) ? summaryRes.json.groups : [];
    for (const g of apiGroups) {
      if (!g || !Array.isArray(g.buckets) || g.buckets.length === 0) continue;
      // Avoid duplicating Gemini Models if API already included it
      if (/gemini/i.test(g.displayName || '') && groups.some((x) => /gemini/i.test(x.displayName || ''))) {
        const idx = groups.findIndex((x) => /gemini/i.test(x.displayName || ''));
        groups[idx] = g;
      } else {
        groups.push(g);
      }
    }

    if (groups.length === 0) return null;

    const paidTier = loadRes.json.paidTier || null;
    const curTier = loadRes.json.currentTier || null;
    const rawTierName = paidTier?.name || curTier?.name || 'Pro';
    const planName = /ultra/i.test(rawTierName)
      ? 'Ultra'
      : /pro/i.test(rawTierName)
        ? 'Pro'
        : /free/i.test(paidTier?.id || curTier?.id || '')
          ? 'Free'
          : rawTierName;

    const summary = { groups };
    const user = {
      userStatus: {
        email: acct.email,
        planStatus: { planInfo: { planName } },
        userTier: { id: paidTier?.id || curTier?.id || '' }
      }
    };

    writeJsonSafe(cacheFile, { fetchedAt: now, summary, user });
    return { summary, user, source: 't3_oauth' };
  }

  extractSubscriptionFromUserStatus(userStatus, now = Date.now()) {
    if (!userStatus || typeof userStatus !== 'object') return null;
    const planStatus = userStatus.planStatus || {};
    const planInfo = planStatus.planInfo || {};
    const tier = userStatus.userTier || {};
    const endsAt = toIsoString(
      planStatus.nextBillingDate ||
      planStatus.renewalDate ||
      planStatus.currentPeriodEnd ||
      planStatus.subscriptionEndTime ||
      planStatus.expiresAt ||
      planInfo.nextBillingDate ||
      planInfo.subscriptionEndTime ||
      tier.renewalDate ||
      tier.expiresAt
    );
    if (!endsAt) return null;
    const endsMs = toTimestampMs(endsAt);
    return {
      status: (endsMs && endsMs <= now) ? 'expired' : 'active',
      endsAt,
      periodStart: toIsoString(planStatus.currentPeriodStart || planStatus.billingCycleStart),
      billingPeriod: null,
      willRenew: typeof planStatus.willRenew === 'boolean' ? planStatus.willRenew : null,
      estimated: false,
      source: 'api',
      actionUrl: 'https://one.google.com/settings'
    };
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
      path.join(localApp, 'Programs', 'antigravity', 'resources', 'bin', 'language_server.exe'),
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

  normalize(quotaData, userData, source = 'local_rpc', now = Date.now(), meta = {}) {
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

      // If Gemini Models only received a 5h bucket (e.g., OAuth summary omitted weekly),
      // include an honest Weekly row so the UI stays balanced and transparent instead of silently dropping it.
      const has5h = buckets.some((b) => String(b.id || '').includes('5h') || b.label === '5h Window');
      const hasWeekly = buckets.some((b) => String(b.id || '').includes('weekly') || /weekly/i.test(b.label || ''));
      if (/gemini/i.test(g.displayName || '') && has5h && !hasWeekly) {
        buckets.push({
          id: 'gemini-weekly',
          label: 'Weekly',
          remainingPct: null,
          usedPct: null,
          unlimited: false,
          pendingSync: true,
          resetAt: null,
          windowSeconds: 7 * 86400,
          detail: 'Weekly limit only exposed via active Antigravity IDE session',
          blockedBy: null
        });
      }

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

    const planName = planInfo.planName || (source === 'headless_rpc' ? 'Headless' : 'IDE');
    const tierId = String(userStatus.userTier?.id || '').toLowerCase();
    const paidPlan = Boolean(
      (planInfo.planName && !/\bfree\b/i.test(planInfo.planName)) ||
      /pro|ultra|team|enterprise/.test(tierId)
    );

    const accountEmail = (typeof userStatus.email === 'string' && userStatus.email.trim())
      ? userStatus.email.trim()
      : (meta.email || null);
    const accountName = (typeof userStatus.name === 'string' && userStatus.name.trim())
      ? userStatus.name.trim()
      : (meta.name || null);
    const accountKey = meta.accountKey || (accountEmail ? accountEmail.toLowerCase() : 'default');
    const accountLabel = meta.alias || formatAccountHandle(accountEmail, accountName, 'Google');
    const subscription = this.extractSubscriptionFromUserStatus(userStatus, now);

    const billingUrl = accountEmail
      ? `https://accounts.google.com/AccountChooser?Email=${encodeURIComponent(accountEmail)}&continue=${encodeURIComponent('https://one.google.com/settings')}`
      : 'https://one.google.com/settings';

    return {
      id: meta.cardId || this.id,
      providerType: 'antigravity',
      name: 'Antigravity',
      plan: planName,
      paidPlan,
      accountId: accountEmail ? accountEmail.toLowerCase() : null,
      accountKey,
      accountEmail,
      accountLabel,
      accountSource: meta.sourceLabel || (source === 'headless_rpc' ? 'Headless' : 'IDE'),
      billingUrl,
      isActiveAccount: meta.isActiveAccount !== false,
      status: meta.status || 'live',
      statusDetail: meta.statusDetail || '',
      fetchedAt: meta.fetchedAt || now,
      source,
      subscription,
      sections
    };
  }

  async fetchAll(opts = {}) {
    const now = Date.now();
    const force = opts.force === true;
    const t3Tokens = this.discoverT3AntigravityTokens();
    const liveCardsByKey = new Map();

    const recordHit = (hit, explicitSourceLabel = null) => {
      if (!hit) return;
      const rawEmail = hit.user?.userStatus?.email;
      const key = (typeof rawEmail === 'string' && rawEmail.trim()) ? rawEmail.trim().toLowerCase() : 'default';
      if (liveCardsByKey.has(key)) return;
      const inT3 = key !== 'default' && t3Tokens.has(key);
      const regEntry = this.accountRegistry ? this.accountRegistry.get('antigravity', key) : null;
      const sourceLabel = explicitSourceLabel || (inT3 ? 'IDE + T3' : (hit.source === 'headless_rpc' ? 'Headless' : 'IDE'));
      const card = this.normalize(hit.summary, hit.user, hit.source, now, {
        accountKey: key,
        alias: regEntry?.alias || '',
        sourceLabel,
        isActiveAccount: hit.source !== 't3_oauth' && hit.source !== 't3_oauth_cache'
      });
      if (card) liveCardsByKey.set(key, card);
    };

    // 1. Fast path: probe ALL live PID-verified IDE daemon hubs in parallel
    const liveHubs = this.findLiveDaemonHubs();
    if (liveHubs.length > 0) {
      const results = await Promise.all(liveHubs.slice(0, 8).map((h) => this.queryHub(h)));
      for (const hit of results) {
        if (hit) recordHit(hit);
      }
    }

    // 2. Fetch ALL additional T3 Code Antigravity accounts directly via Google Cloud Code OAuth API
    //    (100% isolated per-account OAuth token, zero cross-contamination!)
    const missingT3 = Array.from(t3Tokens.values()).filter((a) =>
      !liveCardsByKey.has(a.email) && !this.accountRegistry?.get('antigravity', a.email)?.dismissed
    );
    if (missingT3.length > 0) {
      const t3Hits = await Promise.all(
        missingT3.slice(0, 6).map((acct) => this.fetchT3AccountDirectOAuth(acct, force, now).catch(() => null))
      );
      for (const hit of t3Hits) {
        if (hit) recordHit(hit, 'T3 Code');
      }
    }

    // 3. Fallback: running process inspection if no daemon hubs or T3 accounts responded
    if (liveCardsByKey.size === 0) {
      const procs = await this.findRunningProcessFallback();
      for (const p of procs) {
        if (p.httpPort) {
          const hit = await this.queryHub(p);
          if (hit) recordHit(hit);
        }
      }
    }

    // 4. Fallback: headless language server ONLY if daemon dir or binary exists
    if (liveCardsByKey.size === 0 && (this.getDaemonDirs().length > 0 || this.findLanguageServerBinary())) {
      const headless = await this.fetchHeadless();
      if (headless) recordHit(headless);
    }

    const cards = [];
    let idx = 0;
    for (const [key, card] of liveCardsByKey.entries()) {
      if (this.accountRegistry?.get('antigravity', key)?.dismissed) continue;
      const cardId = makeAccountCardId('antigravity', key, idx === 0);
      const finalCard = { ...card, id: cardId };
      cards.push(finalCard);
      if (this.accountRegistry) {
        this.accountRegistry.upsert('antigravity', key, {
          accountId: finalCard.accountId,
          email: finalCard.accountEmail,
          sourceLabel: finalCard.accountSource,
          isActiveNow: true,
          lastSnapshot: finalCard
        }, now);
      }
      idx += 1;
    }

    // Merge remembered Google accounts that were previously signed in so switching accounts
    // keeps every Google account visible as its own entity with ticking reset countdowns!
    if (this.accountRegistry) {
      const remembered = this.accountRegistry.listByProvider('antigravity');
      for (const entry of remembered) {
        if (!entry || !entry.accountKey || liveCardsByKey.has(entry.accountKey)) continue;
        if (!entry.lastSnapshot || !Array.isArray(entry.lastSnapshot.sections) || entry.lastSnapshot.sections.length === 0) continue;
        const cardId = makeAccountCardId('antigravity', entry.accountKey, cards.length === 0);
        cards.push({
          ...entry.lastSnapshot,
          id: cardId,
          providerType: 'antigravity',
          accountKey: entry.accountKey,
          accountEmail: entry.email || entry.lastSnapshot.accountEmail || null,
          accountLabel: entry.alias || entry.lastSnapshot.accountLabel || formatAccountHandle(entry.email, null, 'Google'),
          isActiveAccount: false,
          status: 'cached',
          statusDetail: 'Inactive · switch account in IDE to refresh'
        });
      }
    }

    return cards;
  }

  async fetch() {
    const all = await this.fetchAll();
    return all[0] || null;
  }
}

module.exports = { AntigravityProvider, shortenBucketName };
