/**
 * Private Quota Engine
 *
 * Orchestrates all providers in parallel with:
 * - Zero telemetry, zero external update pings, zero promotional payloads.
 * - Per-provider grace memory (short 5-minute in-memory fallback on transient blips,
 *   always clearly marked `status: 'cached'` with exact original `fetchedAt`).
 * - Honest state separation: live vs cached vs rate_limited vs error.
 */

const { loadConfig } = require('./config');
const { AntigravityProvider } = require('./providers/antigravity');
const { ClaudeProvider } = require('./providers/claude');
const { CodexProvider } = require('./providers/codex');
const { CopilotProvider } = require('./providers/copilot');
const { CursorProvider } = require('./providers/cursor');
const { CapyProvider } = require('./providers/capy');
const { AcpRegistry } = require('./acp_registry');
const { IconCache } = require('./icon_cache');
const { ResetCreditCoordinator } = require('./reset_coordinator');
const { RateTracker } = require('./rate_tracker');
const { ActivityTracker } = require('./activity_tracker');

const TRANSIENT_GRACE_MS = 5 * 60 * 1000;

class QuotaEngine {
  constructor(opts = {}) {
    this.configPath = opts.configPath;
    this.iconCache = new IconCache();
    this.acp = new AcpRegistry({ iconCache: this.iconCache });
    this.resetCoordinator = new ResetCreditCoordinator();
    this.rateTracker = new RateTracker(opts.rateTrackerOpts);
    this.activityTracker = new ActivityTracker(opts.activityTrackerOpts);
    this.lastGood = new Map();
    this.inFlight = null;
  }

  async pollActivity(providerIds = null, now = Date.now()) {
    let ids = providerIds;
    if (!Array.isArray(ids) || ids.length === 0) {
      const cfg = this.getConfig();
      ids = this.buildTasks(cfg).map((t) => t.id);
      const enabledAcp = cfg.acp?.enabledAgents || {};
      for (const [acpId, enabled] of Object.entries(enabledAcp)) {
        if (enabled === true) ids.push(`acp:${acpId}`);
      }
    }
    return this.activityTracker.poll(ids, now);
  }

  getConfig() {
    return loadConfig(this.configPath);
  }

  async discoverAcp(opts = {}) {
    return this.acp.discover(opts);
  }

  async probeAcpAgent(agentId) {
    return this.acp.probeAgent(agentId);
  }

  getAcpDiscovery() {
    return this.acp.getCachedDiscovery();
  }

  async claimReset(providerId, creditId) {
    if (providerId === 'codex') {
      const cfg = this.getConfig();
      const prov = new CodexProvider({ token: cfg.providers?.codex?.token });
      return this.resetCoordinator.redeem(
        'codex',
        (idempotencyKey) => prov.claimResetCredit(creditId, idempotencyKey),
        (res) => Boolean(res && res.status && res.status >= 400 && res.status < 500)
      );
    }
    return { ok: false, error: 'Direct claiming is not available for this provider yet.' };
  }

  buildTasks(cfg, opts = {}) {
    const p = cfg.providers || {};
    const tasks = [];

    if (p.antigravity?.enabled !== false) {
      tasks.push({ id: 'antigravity', run: () => new AntigravityProvider().fetch(opts) });
    }
    if (p.claude?.enabled !== false) {
      tasks.push({ id: 'claude', run: () => new ClaudeProvider({ token: p.claude?.token }).fetch(opts) });
    }
    if (p.codex?.enabled !== false) {
      tasks.push({ id: 'codex', run: () => new CodexProvider({ token: p.codex?.token }).fetch(opts) });
    }
    if (p.copilot?.enabled !== false) {
      tasks.push({ id: 'copilot', run: () => new CopilotProvider({ token: p.copilot?.token }).fetch(opts) });
    }
    if (p.cursor?.enabled !== false) {
      tasks.push({ id: 'cursor', run: () => new CursorProvider({ token: p.cursor?.token }).fetch(opts) });
    }
    if (p.capy?.enabled !== false) {
      tasks.push({ id: 'capy', run: () => new CapyProvider({ token: p.capy?.token }).fetch(opts) });
    }

    return tasks;
  }

  async poll(opts = {}) {
    if (this.inFlight && !opts.force) {
      return this.inFlight;
    }

    const run = async () => {
      const startedAt = Date.now();
      const cfg = this.getConfig();
      const tasks = this.buildTasks(cfg, opts);

      const settled = await Promise.allSettled(tasks.map((t) => t.run()));
      const now = Date.now();
      const providers = [];

      settled.forEach((res, idx) => {
        const id = tasks[idx].id;
        const val = res.status === 'fulfilled' ? res.value : null;

        if (val && (val.sections.length > 0 || val.status === 'error' || val.status === 'rate_limited')) {
          const withIcon = { ...val, iconSvg: this.iconCache.getProviderIconSvg(val.id) };
          if (val.status === 'live' && val.sections.length > 0) {
            this.lastGood.set(id, { at: now, data: withIcon });
          }
          providers.push(withIcon);
          return;
        }

        // Transient blip protection: keep last live reading for up to 5 minutes, explicitly marked cached
        const prev = this.lastGood.get(id);
        if (prev && (now - prev.at) < TRANSIENT_GRACE_MS) {
          providers.push({
            ...prev.data,
            iconSvg: this.iconCache.getProviderIconSvg(prev.data.id),
            status: 'cached',
            statusDetail: 'Reconnecting · showing last reading'
          });
        }
      });

      // Append user-enabled discovered ACP CLI harnesses
      const acpCards = this.acp.buildDiscoveredProviderCards(cfg);
      for (const card of acpCards) {
        providers.push(card);
      }

      // Compute Perfect Rate pacing markers, divisions, and burn-rate depletion estimates
      this.rateTracker.annotateProviders(providers, now);

      const activity = await this.activityTracker.poll(
        providers.map((p) => p.id),
        now
      );

      return {
        updatedAt: now,
        durationMs: now - startedAt,
        providers,
        activity
      };
    };

    this.inFlight = run().finally(() => {
      this.inFlight = null;
    });
    return this.inFlight;
  }
}

module.exports = { QuotaEngine, TRANSIENT_GRACE_MS };
