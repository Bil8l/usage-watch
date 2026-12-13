/**
 * Claude Pro / Max / Team & Claude Code Provider
 *
 * Improvements (informed by live diagnostics & pingdotgg/t3code):
 * - Uses a 120s background cooldown (Anthropic's /api/oauth/usage rate-limits tight bursts
 *   when polled every 30s alongside Claude Code CLI) while letting manual Refresh probe cleanly.
 * - Caps 429 backoff cleanly at 3 minutes (unless Retry-After specifies longer) so Claude
 *   recovers quickly instead of staying stuck for 8-15 minutes.
 * - Parses five_hour, seven_day, model_scoped, seven_day_sonnet/opus/cowork, spend/extra_usage,
 *   seven_day_breakdown, AND cedar_ember reset credits (like t3code's claudeResetCredits).
 * - Never hides or turns the 5h Window into misleading "Ready" text if cached window rolled over.
 */

const fs = require('fs');
const os = require('os');
const path = require('path');
const crypto = require('crypto');
const { execFileSync, spawn } = require('child_process');
const { CACHE_DIR } = require('../config');
const {
  readJsonSafe,
  writeJsonSafe,
  httpJsonRequest,
  toIsoString,
  toTimestampMs,
  clampPct,
  formatDurationMs,
  readBackoff,
  clearBackoff
} = require('../utils');
const { computeMonthlyAnniversaryWindow, sanitizeHttpsUrl } = require('../subscription');
const { formatAccountHandle, makeAccountCardId } = require('../account_registry');

const BACKGROUND_CACHE_MS = 180 * 1000; // 3 min cooldown coexists cleanly with Claude Code & T3 Code without 429s
const FORCE_MIN_GAP_MS = 20 * 1000;     // prevent rapid-click 429 bursts
const PROFILE_CACHE_MS = 15 * 60 * 1000;
const CLAUDE_BACKOFF_MIN_MS = 60 * 1000;
const CLAUDE_BACKOFF_MAX_MS = 4 * 60 * 1000;
const STALE_AFTER_MS = 20 * 60 * 1000;
const CLAUDE_USAGE_URL = 'https://claude.ai/settings/usage';
const CLAUDE_BILLING_URL = 'https://claude.ai/settings/billing';

let _cachedClaudeCliVersion = null;

function formatPlanName(subType) {
  if (!subType || typeof subType !== 'string') return 'Claude';
  const s = subType.toLowerCase();
  if (s.includes('max')) return 'Max';
  if (s.includes('team')) return 'Team';
  if (s.includes('enterprise')) return 'Enterprise';
  if (s.includes('pro')) return 'Pro';
  return subType.charAt(0).toUpperCase() + subType.slice(1);
}

function recordClaudeBackoff(filePath, retryAfterSeconds = 0, now = Date.now()) {
  const prev = readBackoff(filePath);
  const attempts = Math.min(4, (prev.attempts || 0) + 1);
  let delayMs = Math.min(CLAUDE_BACKOFF_MAX_MS, CLAUDE_BACKOFF_MIN_MS * attempts);
  if (retryAfterSeconds > 0) {
    delayMs = Math.min(10 * 60 * 1000, Math.max(delayMs, retryAfterSeconds * 1000));
  }
  const state = { until: now + delayMs, attempts, delayMs };
  writeJsonSafe(filePath, state);
  return state;
}

class ClaudeProvider {
  constructor(opts = {}) {
    this.id = 'claude';
    this.explicitToken = (opts.token || '').trim() || null;
    this.accountRegistry = opts.accountRegistry || null;
    this.cacheDir = opts.cacheDir || CACHE_DIR;
    this.cachePath = path.join(this.cacheDir, 'claude_usage.json');
    this.profileCachePath = path.join(this.cacheDir, 'claude_profile.json');
    this.backoffPath = path.join(this.cacheDir, 'claude_backoff.json');
    this.tokenCachePath = path.join(this.cacheDir, 'claude_desktop_token.json');
  }

  findClaudeBinary() {
    const home = os.homedir();
    const candidates = process.platform === 'win32'
      ? [
          path.join(home, '.local', 'bin', 'claude.exe'),
          path.join(process.env.LOCALAPPDATA || path.join(home, 'AppData', 'Local'), 'Programs', 'claude', 'claude.exe')
        ]
      : [
          path.join(home, '.local', 'bin', 'claude'),
          '/usr/local/bin/claude',
          '/opt/homebrew/bin/claude'
        ];
    return candidates.find((p) => fs.existsSync(p)) || null;
  }

  tryCliTokenRefresh() {
    try {
      const bin = this.findClaudeBinary();
      if (!bin) return;
      execFileSync(bin, ['auth', 'status'], {
        timeout: 6000,
        stdio: ['ignore', 'ignore', 'ignore'],
        windowsHide: true
      });
    } catch {}
  }

  readCredentialsFile(homeDir) {
    const file = path.join(homeDir || os.homedir(), '.claude', '.credentials.json');
    let parsed = readJsonSafe(file);
    if (!parsed || !parsed.claudeAiOauth) return null;

    const oauth = parsed.claudeAiOauth;
    if (oauth.expiresAt && Date.now() >= oauth.expiresAt - 60000 && !homeDir) {
      this.tryCliTokenRefresh();
      parsed = readJsonSafe(file) || parsed;
    }

    const updated = parsed.claudeAiOauth || {};
    if (!updated.accessToken) return null;
    return {
      token: updated.accessToken,
      plan: formatPlanName(updated.subscriptionType),
      expired: Boolean(updated.expiresAt && Date.now() >= updated.expiresAt)
    };
  }

  readKeychainMac() {
    if (process.platform !== 'darwin') return null;
    try {
      const user = process.env.USER || os.userInfo().username;
      const raw = execFileSync('security', [
        'find-generic-password', '-a', user, '-w', '-s', 'Claude Code-credentials'
      ], { encoding: 'utf8', timeout: 3500, stdio: ['ignore', 'pipe', 'ignore'] }).trim();
      const parsed = JSON.parse(raw);
      const oauth = parsed?.claudeAiOauth;
      if (!oauth?.accessToken) return null;
      return {
        token: oauth.accessToken,
        plan: formatPlanName(oauth.subscriptionType),
        expired: Boolean(oauth.expiresAt && Date.now() >= oauth.expiresAt)
      };
    } catch {
      return null;
    }
  }

  decryptElectronSafeStorage(encBase64, desktopDir) {
    if (!encBase64 || typeof encBase64 !== 'string') return null;
    try {
      const buf = Buffer.from(encBase64, 'base64');
      if (buf.length < 4 || buf.subarray(0, 3).toString('utf8') !== 'v10') return null;

      if (process.platform === 'win32') {
        if (buf.length <= 31) return null;
        const localState = readJsonSafe(path.join(desktopDir, 'Local State'));
        const encKeyB64 = localState?.os_crypt?.encrypted_key;
        if (!encKeyB64) return null;
        const keyBuf = Buffer.from(encKeyB64, 'base64');
        if (keyBuf.length <= 5 || keyBuf.subarray(0, 5).toString('utf8') !== 'DPAPI') return null;

        const ps = [
          'Add-Type -AssemblyName System.Security;',
          '$b=[Convert]::FromBase64String($env:LUW_DPAPI);',
          '$p=[System.Security.Cryptography.ProtectedData]::Unprotect($b,$null,[System.Security.Cryptography.DataProtectionScope]::CurrentUser);',
          '[Convert]::ToBase64String($p)'
        ].join(' ');
        const masterB64 = execFileSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command', ps], {
          encoding: 'utf8',
          timeout: 5000,
          stdio: ['ignore', 'pipe', 'ignore'],
          windowsHide: true,
          env: { ...process.env, LUW_DPAPI: keyBuf.subarray(5).toString('base64') }
        }).trim();
        const masterKey = Buffer.from(masterB64, 'base64');
        if (masterKey.length !== 32) return null;

        const decipher = crypto.createDecipheriv('aes-256-gcm', masterKey, buf.subarray(3, 15));
        decipher.setAuthTag(buf.subarray(buf.length - 16));
        return Buffer.concat([decipher.update(buf.subarray(15, buf.length - 16)), decipher.final()]).toString('utf8');
      }
      return null;
    } catch {
      return null;
    }
  }

  readDesktopToken(ignoreCache = false) {
    if (!ignoreCache) {
      const cached = readJsonSafe(this.tokenCachePath);
      if (cached?.token && (!cached.expiresAt || cached.expiresAt > Date.now() + 60000)) {
        return { token: cached.token, plan: 'Desktop', expired: false };
      }
    }

    const desktopDir = process.platform === 'win32'
      ? path.join(process.env.APPDATA || path.join(os.homedir(), 'AppData', 'Roaming'), 'Claude')
      : process.platform === 'darwin'
        ? path.join(os.homedir(), 'Library', 'Application Support', 'Claude')
        : path.join(os.homedir(), '.config', 'Claude');

    const cfg = readJsonSafe(path.join(desktopDir, 'config.json'));
    if (!cfg) return null;

    const now = Date.now();
    const candidates = [];
    for (const k of ['oauth:tokenCache', 'oauth:tokenCacheV2']) {
      if (!cfg[k]) continue;
      const dec = this.decryptElectronSafeStorage(cfg[k], desktopDir);
      if (!dec) continue;
      try {
        const obj = JSON.parse(dec);
        for (const [entryKey, entry] of Object.entries(obj || {})) {
          const tok = entry?.token || entry?.accessToken;
          if (typeof tok !== 'string' || !tok.trim()) continue;
          const exp = typeof entry.expiresAt === 'number' ? entry.expiresAt : null;
          if (exp !== null && exp <= now + 60000) continue;
          candidates.push({ token: tok.trim(), expiresAt: exp, hasProfile: entryKey.includes('user:profile') });
        }
      } catch {}
    }

    if (candidates.length === 0) return null;
    candidates.sort((a, b) => (b.hasProfile - a.hasProfile) || ((b.expiresAt || 0) - (a.expiresAt || 0)));
    writeJsonSafe(this.tokenCachePath, { token: candidates[0].token, expiresAt: candidates[0].expiresAt });
    return { token: candidates[0].token, plan: 'Desktop', expired: false };
  }

  resolveAuth(ignoreCache = false) {
    if (this.explicitToken) return { token: this.explicitToken, plan: 'Pro', expired: false };
    return this.readCredentialsFile() || this.readKeychainMac() || this.readDesktopToken(ignoreCache);
  }

  parseCedarEmberCredits(data, now) {
    const ce = data?.cedar_ember;
    if (!ce || typeof ce !== 'object' || ce.eligible !== true || !Array.isArray(ce.grants)) return null;
    const usable = ce.grants.filter((g) => {
      if (!g || typeof g !== 'object') return false;
      if (g.paused === true) return false;
      if ((Number(g.resets_left) || 0) <= 0) return false;
      if (g.ends_at && toTimestampMs(g.ends_at) && toTimestampMs(g.ends_at) <= now) return false;
      return true;
    });
    if (usable.length === 0) return null;
    const totalLeft = usable.reduce((sum, g) => sum + (Number(g.resets_left) || 0), 0);
    const readyCount = usable.filter((g) => g.usable_now === true).reduce((sum, g) => sum + (Number(g.resets_left) || 0), 0);
    const byExpiry = [...usable].sort((a, b) => (toTimestampMs(a.ends_at) || Infinity) - (toTimestampMs(b.ends_at) || Infinity));
    const first = byExpiry.find((g) => g.usable_now === true) || byExpiry[0];
    const soonestExpiry = byExpiry.find((g) => toTimestampMs(g.ends_at))?.ends_at || first.ends_at;
    return {
      available: totalLeft,
      applicable: readyCount,
      creditId: first.id || null,
      title: first.gives_back_weekly ? 'Fable reset' : 'Claude usage reset',
      description: '',
      expiresAt: toIsoString(soonestExpiry),
      claimUrl: CLAUDE_USAGE_URL
    };
  }

  parseSubscription(profile, now = Date.now()) {
    const org = profile?.organization;
    if (!org || typeof org !== 'object') return null;

    const rawStatus = typeof org.subscription_status === 'string'
      ? org.subscription_status.trim().toLowerCase()
      : '';
    const orgType = typeof org.organization_type === 'string'
      ? org.organization_type.trim().toLowerCase()
      : '';
    const billingType = typeof org.billing_type === 'string'
      ? org.billing_type.trim().toLowerCase()
      : '';
    const invoiceUrl = sanitizeHttpsUrl(org.payment_auth_hosted_invoice_url);
    const trialEndsAt = toIsoString(org.claude_code_trial_ends_at);
    const createdAt = toIsoString(org.subscription_created_at);
    const explicitEnd = toIsoString(
      org.current_period_end || org.subscription_ends_at || org.cancel_at || org.renews_at || org.ends_at
    );

    if (
      rawStatus === 'past_due' ||
      rawStatus === 'unpaid' ||
      rawStatus === 'incomplete' ||
      rawStatus === 'incomplete_expired'
    ) {
      return {
        status: 'past_due',
        endsAt: explicitEnd,
        periodStart: createdAt,
        billingPeriod: null,
        willRenew: true,
        estimated: false,
        source: 'api',
        actionUrl: invoiceUrl || CLAUDE_BILLING_URL
      };
    }

    if (rawStatus === 'trialing' || (trialEndsAt && toTimestampMs(trialEndsAt) > now)) {
      return {
        status: 'trialing',
        endsAt: trialEndsAt || explicitEnd,
        periodStart: createdAt,
        billingPeriod: null,
        willRenew: true,
        estimated: false,
        source: 'api',
        actionUrl: CLAUDE_BILLING_URL
      };
    }

    // Free / unbilled accounts with a historical 'canceled' status do NOT have an active subscription
    if (orgType === 'claude_free' || billingType === 'none') {
      return null;
    }

    if (rawStatus === 'canceled' || rawStatus === 'cancelled') {
      const win = explicitEnd
        ? { endsAt: explicitEnd, periodStart: createdAt }
        : (createdAt ? computeMonthlyAnniversaryWindow(createdAt, now) : null);
      return {
        status: 'canceling',
        endsAt: win ? win.endsAt : null,
        periodStart: win ? win.periodStart : createdAt,
        billingPeriod: win ? 'monthly' : null,
        willRenew: false,
        estimated: Boolean(!explicitEnd && win),
        source: 'api',
        actionUrl: CLAUDE_BILLING_URL
      };
    }

    if (rawStatus === 'active' && (billingType === 'stripe_subscription' || explicitEnd)) {
      const win = explicitEnd
        ? { endsAt: explicitEnd, periodStart: createdAt }
        : (createdAt ? computeMonthlyAnniversaryWindow(createdAt, now) : null);
      if (win) {
        return {
          status: 'active',
          endsAt: win.endsAt,
          periodStart: win.periodStart,
          billingPeriod: 'monthly',
          willRenew: true,
          estimated: !explicitEnd,
          source: 'api',
          actionUrl: CLAUDE_BILLING_URL
        };
      }
    }

    return null;
  }

  normalize(data, meta = {}, now = Date.now()) {
    if (!data || typeof data !== 'object') return null;

    const buckets = [];
    const seenIds = new Set();

    const addWindow = (id, label, win, detailExtra = '', windowSeconds = null) => {
      if (seenIds.has(id)) return;
      if (!win || typeof win !== 'object') return;
      const rawUtil = win.utilization ?? win.percent;
      if (rawUtil === null || rawUtil === undefined) return;
      const num = Number(rawUtil);
      if (!Number.isFinite(num)) return;
      const usedPct = clampPct(num);
      const remainingPct = clampPct(100 - usedPct);
      const resetAt = toIsoString(win.resets_at);
      seenIds.add(id);
      buckets.push({
        id,
        label,
        remainingPct,
        usedPct,
        unlimited: false,
        resetAt,
        windowSeconds,
        detail: detailExtra,
        blockedBy: win.locked_reason || null
      });
    };

    // Build concise breakdown note for 7d window if Anthropic returned active rows
    let weeklyBreakdown = '';
    const rows = data.seven_day_breakdown?.rows;
    if (Array.isArray(rows)) {
      const nonZero = rows
        .filter((r) => Number(r.percent_of_limit) > 0 || Number(r.percent) > 0)
        .map((r) => `${r.display_name} ${r.percent}%`);
      if (nonZero.length > 0) weeklyBreakdown = nonZero.join(' · ');
    }

    // Primary 5h window: prefer five_hour, fall back to limits[] session entry
    const sessionLimit = Array.isArray(data.limits)
      ? data.limits.find((l) => l && (l.kind === 'session' || l.group === 'session'))
      : null;
    const weeklyLimit = Array.isArray(data.limits)
      ? data.limits.find((l) => l && (l.kind === 'weekly_all' || l.group === 'weekly'))
      : null;

    addWindow('claude-5h', '5h Window', data.five_hour || sessionLimit, '', 5 * 3600);
    addWindow('claude-7d', 'Weekly', data.seven_day || weeklyLimit, weeklyBreakdown, 7 * 86400);
    addWindow('claude-7d-sonnet', 'Sonnet Weekly', data.seven_day_sonnet, '', 7 * 86400);
    addWindow('claude-7d-opus', 'Opus Weekly', data.seven_day_opus, '', 7 * 86400);
    addWindow('claude-7d-cowork', 'Cowork Weekly', data.seven_day_cowork, '', 7 * 86400);

    // Support model_scoped windows (adopted from t3code's claudeUsageLimits.ts)
    if (Array.isArray(data.model_scoped)) {
      for (const m of data.model_scoped) {
        if (!m || typeof m.display_name !== 'string' || m.utilization === null || m.utilization === undefined) continue;
        const slug = m.display_name.toLowerCase().replace(/[^a-z0-9]+/g, '-');
        addWindow(`claude-scoped-${slug}`, m.display_name, m, '', 7 * 86400);
      }
    }

    if (data.extra_usage && data.extra_usage.is_enabled && data.extra_usage.utilization !== null) {
      const used = clampPct(Number(data.extra_usage.utilization));
      const rem = used !== null ? clampPct(100 - used) : null;
      const spent = data.extra_usage.used_credits;
      const limit = data.extra_usage.monthly_limit;
      const currency = data.extra_usage.currency || 'USD';
      const detail = (spent !== null && limit !== null)
        ? `${spent} / ${limit} ${currency}`
        : 'Extra usage enabled';
      buckets.push({
        id: 'claude-extra',
        label: 'Extra Usage',
        remainingPct: rem,
        usedPct: used,
        unlimited: false,
        resetAt: null,
        detail,
        blockedBy: data.extra_usage.spend_limit_reached ? 'Spend limit reached' : null
      });
    }

    if (buckets.length === 0) return null;

    const fetchedAt = meta.fetchedAt || now;
    const status = meta.status || 'live';
    const statusDetail = meta.statusDetail || '';
    const resetCredits = this.parseCedarEmberCredits(data, now);
    const subscription = this.parseSubscription(meta.profile, now);
    const profilePlan = meta.profile?.organization?.organization_type
      ? formatPlanName(meta.profile.organization.organization_type)
      : null;
    const plan = (meta.plan && meta.plan !== 'Desktop') ? meta.plan : (profilePlan || meta.plan || 'Pro');

    const accountEmail = meta.profile?.account?.email || null;
    const accountName = meta.profile?.account?.display_name || meta.profile?.account?.full_name || null;
    const accountKey = accountEmail ? accountEmail.toLowerCase() : (meta.profile?.account?.uuid || 'default');
    const regEntry = (this.accountRegistry && accountKey !== 'default') ? this.accountRegistry.get('claude', accountKey) : null;
    const accountLabel = regEntry?.alias || formatAccountHandle(accountEmail, accountName, 'Claude');

    return {
      id: meta.cardId || this.id,
      providerType: 'claude',
      name: 'Claude',
      plan,
      accountId: meta.profile?.account?.uuid || accountEmail || null,
      accountKey,
      accountEmail,
      accountLabel,
      accountSource: meta.source === 'cli_control' ? 'Claude CLI' : 'OAuth',
      isActiveAccount: meta.isActiveAccount !== false,
      status,
      statusDetail,
      fetchedAt,
      source: meta.source || 'oauth_api',
      resetCredits,
      subscription,
      sections: [{ id: 'claude-main', label: null, buckets }]
    };
  }

  fromCache(status, statusDetail, plan, now = Date.now(), profile = null) {
    const cached = readJsonSafe(this.cachePath);
    if (!cached || !cached.data) return null;
    const effectiveProfile = profile || readJsonSafe(this.profileCachePath)?.data || null;
    const age = now - (cached.fetchedAt || 0);
    const effectiveStatus = status || (age > STALE_AFTER_MS ? 'error' : 'cached');
    return this.normalize(cached.data, {
      fetchedAt: cached.fetchedAt || now,
      status: effectiveStatus,
      statusDetail: statusDetail || (age > STALE_AFTER_MS ? 'Stale cache · re-sign in to Claude' : 'Cached'),
      plan: cached.plan || plan || 'Pro',
      source: 'cache',
      profile: effectiveProfile
    }, now);
  }

  getClaudeCliVersion() {
    if (_cachedClaudeCliVersion) return _cachedClaudeCliVersion;
    try {
      const bin = this.findClaudeBinary();
      if (bin) {
        const out = execFileSync(bin, ['--version'], {
          timeout: 2000,
          encoding: 'utf8',
          stdio: ['ignore', 'pipe', 'ignore'],
          windowsHide: true
        }).trim();
        const m = out.match(/\d+\.\d+\.\d+/);
        if (m) {
          _cachedClaudeCliVersion = m[0];
          return _cachedClaudeCliVersion;
        }
      }
    } catch {}
    _cachedClaudeCliVersion = '2.1.114';
    return _cachedClaudeCliVersion;
  }

  async callUsageApi(token) {
    const ver = this.getClaudeCliVersion();
    return httpJsonRequest({
      protocol: 'https:',
      hostname: 'api.anthropic.com',
      path: '/api/oauth/usage?cedar_ember=1',
      method: 'GET',
      headers: {
        'Authorization': `Bearer ${token}`,
        'anthropic-beta': 'oauth-2025-04-20',
        'Accept': 'application/json',
        'User-Agent': `claude-cli/${ver} (external, cli)`
      },
      timeout: 5500
    });
  }

  async callProfileApi(token) {
    const ver = this.getClaudeCliVersion();
    return httpJsonRequest({
      protocol: 'https:',
      hostname: 'api.anthropic.com',
      path: '/api/oauth/profile',
      method: 'GET',
      headers: {
        'Authorization': `Bearer ${token}`,
        'anthropic-beta': 'oauth-2025-04-20',
        'Accept': 'application/json',
        'User-Agent': `claude-cli/${ver} (external, cli)`
      },
      timeout: 4500
    });
  }

  async fetchProfile(force = false, now = Date.now()) {
    const cached = readJsonSafe(this.profileCachePath);
    if (!force && cached?.data && cached.fetchedAt && (now - cached.fetchedAt) < PROFILE_CACHE_MS) {
      return cached.data;
    }

    const auth = this.resolveAuth(false);
    if (!auth || !auth.token) return cached?.data || null;

    let res = await this.callProfileApi(auth.token);
    if ((res.status === 401 || res.status === 403) && !this.explicitToken) {
      try { fs.rmSync(this.tokenCachePath, { force: true }); } catch {}
      this.tryCliTokenRefresh();
      const freshAuth = this.resolveAuth(true);
      if (freshAuth && freshAuth.token && freshAuth.token !== auth.token) {
        res = await this.callProfileApi(freshAuth.token);
      }
    }

    if (res.ok && res.json) {
      writeJsonSafe(this.profileCachePath, { fetchedAt: now, data: res.json });
      return res.json;
    }
    return cached?.data || null;
  }

  /**
   * Fetches live Claude usage via the local Claude Code CLI's stream-json `get_usage`
   * control request (modeled directly after pingdotgg/t3code's ClaudeProvider.ts).
   * Succeeds reliably even when direct HTTP /api/oauth/usage is rate-limited.
   */
  fetchViaCliControl(timeoutMs = 9500) {
    return new Promise((resolve) => {
      const bin = this.findClaudeBinary();
      if (!bin) {
        resolve(null);
        return;
      }

      let settled = false;
      let buf = '';
      let child = null;

      const finish = (val) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        if (child) {
          try { child.stdin?.end(); } catch {}
          try { child.kill(); } catch {}
        }
        resolve(val);
      };

      const timer = setTimeout(() => finish(null), timeoutMs);

      try {
        child = spawn(bin, [
          '--output-format', 'stream-json',
          '--input-format', 'stream-json',
          '--verbose',
          '--permission-mode', 'default',
          '--setting-sources', 'user'
        ], { stdio: ['pipe', 'pipe', 'ignore'], windowsHide: true });
      } catch {
        finish(null);
        return;
      }

      child.on('error', () => finish(null));
      child.on('exit', () => finish(null));

      child.stdout.on('data', (chunk) => {
        if (settled) return;
        buf += chunk.toString('utf8');
        const lines = buf.split(/\r?\n/);
        buf = lines.pop() || '';
        for (const line of lines) {
          if (!line.trim()) continue;
          try {
            const msg = JSON.parse(line);
            if (msg.type === 'control_response' && msg.response?.request_id === 'luw-init') {
              child.stdin.write(JSON.stringify({
                type: 'control_request',
                request_id: 'luw-usage',
                request: { subtype: 'get_usage', skip_behaviors: true }
              }) + '\n');
            } else if (msg.type === 'control_response' && msg.response?.request_id === 'luw-usage') {
              const payload = msg.response?.response;
              if (msg.response?.subtype === 'success' && payload?.rate_limits_available && payload?.rate_limits) {
                finish({
                  data: payload.rate_limits,
                  plan: formatPlanName(payload.subscription_type)
                });
              } else {
                finish(null);
              }
              return;
            }
          } catch {}
        }
      });

      try {
        child.stdin.write(JSON.stringify({
          type: 'control_request',
          request_id: 'luw-init',
          request: { subtype: 'initialize' }
        }) + '\n');
      } catch {
        finish(null);
      }
    });
  }

  isFreePlanProfile(profile) {
    if (!profile || typeof profile !== 'object') return false;
    const acct = profile.account || {};
    const org = profile.organization || {};
    const orgType = String(org.organization_type || '').trim().toLowerCase();
    const billingType = String(org.billing_type || '').trim().toLowerCase();
    const hasPaidFlag = acct.has_claude_pro === true || acct.has_claude_max === true;
    if (hasPaidFlag) return false;
    if (orgType === 'claude_free') return true;
    if (billingType === 'none' && (org.subscription_status === 'canceled' || org.subscription_status === 'cancelled' || !org.subscription_status)) {
      return true;
    }
    return false;
  }

  buildFreePlanCard(profile, now = Date.now()) {
    const accountEmail = profile?.account?.email || null;
    const accountName = profile?.account?.display_name || profile?.account?.full_name || null;
    const accountKey = accountEmail ? accountEmail.toLowerCase() : (profile?.account?.uuid || 'default');
    const regEntry = (this.accountRegistry && accountKey !== 'default') ? this.accountRegistry.get('claude', accountKey) : null;
    const accountLabel = regEntry?.alias || formatAccountHandle(accountEmail, accountName, 'Claude');
    const card = {
      id: this.id,
      providerType: 'claude',
      name: 'Claude',
      plan: 'Free',
      accountId: profile?.account?.uuid || accountEmail || null,
      accountKey,
      accountEmail,
      accountLabel,
      hasNickname: Boolean(regEntry?.alias),
      accountSource: 'Account',
      isActiveAccount: true,
      status: 'live',
      statusDetail: 'Free plan · no active usage quota',
      fetchedAt: now,
      source: 'oauth_profile',
      resetCredits: null,
      subscription: null,
      sections: []
    };
    if (this.accountRegistry && accountKey !== 'default') {
      this.accountRegistry.upsert('claude', accountKey, {
        accountId: card.accountId,
        email: accountEmail,
        sourceLabel: 'Account',
        isActiveNow: true,
        lastSnapshot: card
      }, now);
    }
    return card;
  }

  async fetch(opts = {}) {
    const now = Date.now();
    const force = opts.force === true;
    const cached = readJsonSafe(this.cachePath);
    const cachedAge = cached?.fetchedAt ? (now - cached.fetchedAt) : Infinity;
    const profilePromise = this.fetchProfile(force, now).catch(() => null);

    // Check profile first when available: if the account is on the Free plan,
    // clear stale Pro usage cache and return a clean Free card (no fake bars, no rate-limit warning).
    const profileEarly = await profilePromise;
    if (this.isFreePlanProfile(profileEarly)) {
      try { fs.rmSync(this.cachePath, { force: true }); } catch {}
      clearBackoff(this.backoffPath);
      return this.buildFreePlanCard(profileEarly, now);
    }

    // Smart cooldown: 90s on background polls, 10s min gap on manual force refresh
    const minCacheMs = force ? 10 * 1000 : 90 * 1000;
    if (cached && cached.data && cachedAge < minCacheMs) {
      return this.normalize(cached.data, {
        fetchedAt: cached.fetchedAt,
        status: 'live',
        plan: cached.plan || 'Pro',
        source: cached.source || 'cli_control',
        profile: profileEarly
      }, now);
    }

    // 1. Primary path (like pingdotgg/t3code): Claude Code CLI stream-json `get_usage`
    //    when local claude binary is installed and no explicit token override is given.
    if (!this.explicitToken && this.findClaudeBinary()) {
      const cliRes = await this.fetchViaCliControl();
      if (cliRes && cliRes.data) {
        clearBackoff(this.backoffPath);
        writeJsonSafe(this.cachePath, {
          fetchedAt: now,
          plan: cliRes.plan,
          source: 'cli_control',
          data: cliRes.data
        });
        return this.normalize(cliRes.data, {
          fetchedAt: now,
          status: 'live',
          plan: cliRes.plan,
          source: 'cli_control',
          profile: profileEarly
        }, now);
      }
    }

    // 2. Fallback path: direct OAuth HTTP endpoint (respecting 429 backoff)
    const backoff = readBackoff(this.backoffPath);
    if (backoff.until > now) {
      const waitStr = formatDurationMs(backoff.until - now);
      return this.fromCache('rate_limited', `Rate limited · retry in ${waitStr}`, null, now, profileEarly);
    }

    const auth = this.resolveAuth(false);
    if (!auth || !auth.token) {
      return this.fromCache('cached', 'No active Claude session', null, now, profileEarly);
    }

    let res = await this.callUsageApi(auth.token);

    if ((res.status === 401 || res.status === 403) && !this.explicitToken) {
      try { fs.rmSync(this.tokenCachePath, { force: true }); } catch {}
      this.tryCliTokenRefresh();
      const freshAuth = this.resolveAuth(true);
      if (freshAuth && freshAuth.token && freshAuth.token !== auth.token) {
        res = await this.callUsageApi(freshAuth.token);
      }
    }

    if (res.status === 429) {
      const retrySec = Number(res.headers['retry-after']) || 0;
      const state = recordClaudeBackoff(this.backoffPath, retrySec, now);
      const waitStr = formatDurationMs(state.until - now);
      return this.fromCache('rate_limited', `Rate limited · retry in ${waitStr}`, auth.plan, now, profileEarly);
    }

    if (res.ok && res.json) {
      clearBackoff(this.backoffPath);
      writeJsonSafe(this.cachePath, { fetchedAt: now, plan: auth.plan, source: 'oauth_api', data: res.json });
      return this.normalize(res.json, {
        fetchedAt: now,
        status: 'live',
        plan: auth.plan,
        source: 'oauth_api',
        profile: profileEarly
      }, now);
    }

    const errMsg = (res.status === 401 || res.status === 403)
      ? 'Auth expired · run "claude auth login"'
      : `Unavailable (HTTP ${res.status || 'network'})`;
    return this.fromCache('error', errMsg, auth.plan, now, profileEarly) || {
      id: this.id,
      name: 'Claude',
      plan: auth.plan,
      status: 'error',
      statusDetail: errMsg,
      fetchedAt: now,
      source: 'oauth_api',
      subscription: this.parseSubscription(profileEarly, now),
      sections: []
    };
  }
}

module.exports = { ClaudeProvider, formatPlanName };
