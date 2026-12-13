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
const { AcpRegistry } = require('./acp_registry');
const { IconCache } = require('./icon_cache');
const { ResetCreditCoordinator } = require('./reset_coordinator');
const { RateTracker } = require('./rate_tracker');
const { ActivityTracker } = require('./activity_tracker');
const { AccountRegistry } = require('./account_registry');
const { annotateProviderSubscriptions } = require('./subscription');

const TRANSIENT_GRACE_MS = 5 * 60 * 1000;

class QuotaEngine {
  constructor(opts = {}) {
    this.configPath = opts.configPath;
    this.iconCache = new IconCache();
    this.acp = new AcpRegistry({ iconCache: this.iconCache });
    this.resetCoordinator = new ResetCreditCoordinator();
    this.rateTracker = new RateTracker(opts.rateTrackerOpts);
    this.activityTracker = new ActivityTracker(opts.activityTrackerOpts);
    this.accountRegistry = new AccountRegistry(opts.accountRegistryOpts);
    this.lastGood = new Map();
    this.apiSubscriptions = new Map();
    this.inFlight = null;
  }

  reapplySubscriptions(snapshot, cfg = null, now = Date.now()) {
    if (!snapshot || !Array.isArray(snapshot.providers)) return snapshot;
    const effectiveCfg = cfg || this.getConfig();
    for (const prov of snapshot.providers) {
      if (!prov || !prov.id) continue;
      if (this.apiSubscriptions.has(prov.id)) {
        prov.subscription = this.apiSubscriptions.get(prov.id);
      } else if (prov.subscription && prov.subscription.source === 'manual') {
        prov.subscription = null;
      }
    }
    annotateProviderSubscriptions(snapshot.providers, effectiveCfg, now);
    return snapshot;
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

  async claimReset(providerId, creditId, accountKey = null) {
    if (providerId === 'codex' || String(providerId || '').startsWith('codex:')) {
      const cfg = this.getConfig();
      const prov = new CodexProvider({
        token: cfg.providers?.codex?.token,
        accountRegistry: this.accountRegistry
      });
      const coordKey = accountKey ? `codex:${accountKey}` : providerId;
      return this.resetCoordinator.redeem(
        coordKey,
        (idempotencyKey) => prov.claimResetCredit(creditId, idempotencyKey, accountKey),
        (res) => Boolean(res && res.status && res.status >= 400 && res.status < 500)
      );
    }
    return { ok: false, error: 'Direct claiming is not available for this provider yet.' };
  }

  dismissAccount(providerType, accountKey) {
    if (!this.accountRegistry.dismiss(providerType, accountKey)) return false;
    const cached = this.lastGood.get(providerType);
    if (cached) cached.list = cached.list.filter(p => p.accountKey !== accountKey);
    return true;
  }

  getRemovedAccounts() {
    return Object.values(this.accountRegistry.load().accounts)
      .filter(entry => entry?.dismissed)
      .map(({ providerType, accountKey }) => ({ providerType, accountKey }));
  }

  // Keep the raw sections intact so a visibility change can be applied immediately.
  visibleSnapshot(snapshot, cfg = this.getConfig()) {
    if (!snapshot) return null;
    const providers = [];
    for (const card of snapshot.providers) {
      const type = card.providerType || card.id;
      if (cfg.providers[type]?.enabled === false) continue;
      if (type.startsWith('acp:') && !cfg.acp.enabledAgents[type.slice(4)]) continue;
      if (card.accountKey && this.accountRegistry.get(type, card.accountKey)?.dismissed) continue;
      if (type === 'antigravity' && cfg.ui.showAntigravityClaudeGpt === false) {
        const sections = (card.sections || []).filter(section =>
          !/\b(?:claude|gpt)\b/i.test([section.id, section.label].join(' ').replaceAll('_', ' '))
        );
        if (!sections.length && card.sections?.length) continue;
        providers.push({ ...card, sections });
      } else {
        providers.push(card);
      }
    }
    return { ...snapshot, providers, accounts: this.getKnownAccounts(), removedAccounts: this.getRemovedAccounts() };
  }

  renameAccount(providerType, accountKey, alias) {
    return this.accountRegistry.rename(providerType, accountKey, alias);
  }

  getKnownAccounts() {
    const out = [];
    for (const providerType of ['antigravity', 'codex', 'claude']) {
      for (const entry of this.accountRegistry.listByProvider(providerType)) {
        out.push({
          providerType: entry.providerType,
          accountKey: entry.accountKey,
          email: entry.email || null,
          alias: entry.alias || '',
          sourceLabel: entry.sourceLabel || '',
          lastLiveAt: entry.lastLiveAt || entry.lastSeenAt || 0
        });
      }
    }
    return out;
  }

  buildTasks(cfg, opts = {}) {
    const p = cfg.providers || {};
    const tasks = [];

    if (p.antigravity?.enabled !== false) {
      tasks.push({
        id: 'antigravity',
        multi: true,
        run: () => new AntigravityProvider({ accountRegistry: this.accountRegistry }).fetchAll(opts)
      });
    }
    if (p.claude?.enabled !== false) {
      tasks.push({
        id: 'claude',
        run: () => new ClaudeProvider({ token: p.claude?.token, accountRegistry: this.accountRegistry }).fetch(opts)
      });
    }
    if (p.codex?.enabled !== false) {
      tasks.push({
        id: 'codex',
        multi: true,
        run: () => new CodexProvider({ token: p.codex?.token, accountRegistry: this.accountRegistry }).fetchAll(opts)
      });
    }
    if (p.copilot?.enabled !== false) {
      tasks.push({ id: 'copilot', run: () => new CopilotProvider({ token: p.copilot?.token }).fetch(opts) });
    }
    if (p.cursor?.enabled !== false) {
      tasks.push({ id: 'cursor', run: () => new CursorProvider({ token: p.cursor?.token }).fetch(opts) });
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
        const task = tasks[idx];
        const id = task.id;
        const rawVal = res.status === 'fulfilled' ? res.value : null;
        const items = task.multi
          ? (Array.isArray(rawVal) ? rawVal : (rawVal ? [rawVal] : []))
          : (rawVal ? [rawVal] : []);

        const validItems = items.filter((val) =>
          val && (val.sections.length > 0 || val.status === 'error' || val.status === 'rate_limited' || val.plan === 'Free')
        );

        if (validItems.length > 0) {
          const enriched = validItems.map((val) => {
            const pType = val.providerType || id;
            const withIcon = {
              ...val,
              providerType: pType,
              iconSvg: this.iconCache.getProviderIconSvg(pType)
            };
            this.apiSubscriptions.set(withIcon.id, val.subscription || null);
            return withIcon;
          });
          if (enriched.some((v) => v.status === 'live' && v.sections.length > 0)) {
            this.lastGood.set(id, { at: now, list: enriched });
          }
          for (const item of enriched) {
            providers.push({ ...item });
          }
          return;
        }

        // Transient blip protection: keep last live reading for up to 5 minutes, explicitly marked cached
        const prev = this.lastGood.get(id);
        if (prev && (now - prev.at) < TRANSIENT_GRACE_MS && Array.isArray(prev.list)) {
          for (const item of prev.list) {
            const pType = item.providerType || id;
            providers.push({
              ...item,
              iconSvg: this.iconCache.getProviderIconSvg(pType),
              status: 'cached',
              statusDetail: 'Reconnecting · showing last reading'
            });
          }
        }
      });

      // Append user-enabled discovered ACP CLI harnesses
      const acpCards = this.acp.buildDiscoveredProviderCards(cfg);
      for (const card of acpCards) {
        providers.push({ ...card, providerType: card.providerType || card.id });
      }

      // Compute Perfect Rate pacing markers, divisions, and burn-rate depletion estimates
      this.rateTracker.annotateProviders(providers, now);

      // Resolve API-detected and user-configured subscription renewal / payment-due states
      // using the freshest config in case the user edited settings while polling was in flight
      annotateProviderSubscriptions(providers, this.getConfig(), now);

      const activityIds = Array.from(new Set(providers.map((p) => p.providerType || p.id)));
      const activity = await this.activityTracker.poll(activityIds, now);

      return {
        updatedAt: now,
        durationMs: now - startedAt,
        providers: providers.filter(p => !p.accountKey ||
          !this.accountRegistry.get(p.providerType || p.id, p.accountKey)?.dismissed),
        accounts: this.getKnownAccounts(),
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
