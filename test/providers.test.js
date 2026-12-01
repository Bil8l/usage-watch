const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const os = require('os');
const path = require('path');

const { AntigravityProvider } = require('../src/core/providers/antigravity');
const { ClaudeProvider } = require('../src/core/providers/claude');
const { CodexProvider } = require('../src/core/providers/codex');
const { CopilotProvider } = require('../src/core/providers/copilot');
const { CursorProvider } = require('../src/core/providers/cursor');
const { deriveBinaryNames, validateAgentEntry } = require('../src/core/acp_registry');
const { sanitizeSvg } = require('../src/core/icon_cache');
const { ResetCreditCoordinator } = require('../src/core/reset_coordinator');
const { summarizeCapabilities } = require('../src/core/acp_probe');
const { formatDurationMs, formatWindowLabel, recordBackoff, readBackoff, clearBackoff } = require('../src/core/utils');
const { loadConfig, updateConfig } = require('../src/core/config');
const { RateTracker, computePerfectRate, computeDivisions } = require('../src/core/rate_tracker');

test('Antigravity preserves 0.1% precision and flags 5h window gated by exhausted weekly quota', () => {
  const prov = new AntigravityProvider();
  const payload = prov.normalize({
    response: {
      groups: [
        {
          displayName: 'Gemini Models',
          buckets: [
            { bucketId: 'gemini-weekly', displayName: 'Weekly Limit Remaining', remainingFraction: 0.98618, resetTime: '2026-12-08T10:00:00Z' },
            { bucketId: 'gemini-5h', displayName: 'Five Hour Limit Remaining', remainingFraction: 0.94473, resetTime: '2026-12-01T15:00:00Z' }
          ]
        },
        {
          displayName: 'Claude and GPT models',
          buckets: [
            { bucketId: '3p-weekly', displayName: 'Weekly Limit Remaining', remainingFraction: 0, resetTime: '2026-12-06T18:00:00Z' },
            { bucketId: '3p-5h', displayName: 'Five Hour Limit Remaining', remainingFraction: 1 }
          ]
        }
      ]
    }
  }, { userStatus: { planStatus: { planInfo: { planName: 'Pro' } } } }, 'local_rpc', 1000);

  assert.equal(payload.plan, 'Pro');
  assert.equal(payload.sections.length, 2);
  // 5h sorted before weekly
  assert.equal(payload.sections[0].buckets[0].id, 'gemini-5h');
  assert.equal(payload.sections[0].buckets[0].remainingPct, 94.5);
  assert.equal(payload.sections[0].buckets[1].remainingPct, 98.6);
  // 3p-5h flagged as gated because 3p-weekly is 0
  assert.equal(payload.sections[1].buckets[0].blockedBy, 'Gated by weekly limit');
  assert.equal(payload.sections[1].buckets[1].remainingPct, 0);
});

test('Antigravity does not fabricate 100% when remainingFraction is missing', () => {
  const prov = new AntigravityProvider();
  const payload = prov.normalize({
    groups: [{ displayName: 'Test', buckets: [{ bucketId: 'b1', displayName: 'Limit' }] }]
  }, {});
  assert.equal(payload.sections[0].buckets[0].remainingPct, null);
});

test('Claude parses 5h, 7d, breakdown, model-specific windows, and retains cached 5h percentage cleanly', () => {
  const prov = new ClaudeProvider();
  const live = prov.normalize({
    five_hour: { utilization: 12.5, resets_at: '2026-12-01T15:30:00Z' },
    seven_day: { utilization: 29, resets_at: '2026-12-07T12:00:00Z' },
    seven_day_sonnet: { utilization: 10, resets_at: '2026-12-07T12:00:00Z' },
    seven_day_breakdown: {
      rows: [
        { display_name: 'Claude Code', percent: 80, percent_of_limit: 23 },
        { display_name: 'Chats', percent: 0, percent_of_limit: 0 },
        { display_name: 'Cowork', percent: 20, percent_of_limit: 6 }
      ]
    }
  }, { plan: 'Pro', status: 'live' }, Date.parse('2026-12-01T11:00:00Z'));

  assert.equal(live.sections[0].buckets.length, 3);
  assert.equal(live.sections[0].buckets[0].remainingPct, 87.5);
  assert.equal(live.sections[0].buckets[1].remainingPct, 71);
  assert.equal(live.sections[0].buckets[1].detail, 'Claude Code 80% · Cowork 20%');
  assert.equal(live.sections[0].buckets[2].label, 'Sonnet Weekly');

  const cached = prov.normalize({
    five_hour: { utilization: 40, resets_at: '2026-12-01T10:00:00Z' },
    seven_day: { utilization: 29, resets_at: '2026-12-07T12:00:00Z' }
  }, { plan: 'Pro', status: 'cached' }, Date.parse('2026-12-01T12:00:00Z'));
  assert.equal(cached.sections[0].buckets[0].remainingPct, 60);
});

test('Codex uses dynamic window labels, parses reset credits, and never fabricates null secondary windows', () => {
  const prov = new CodexProvider();
  const payload = prov.normalize({
    plan_type: 'go',
    rate_limit: {
      allowed: true,
      limit_reached: false,
      primary_window: {
        used_percent: 51,
        limit_window_seconds: 2592000,
        reset_after_seconds: 1943997,
        reset_at: 1798066290
      },
      secondary_window: null
    },
    rate_limit_reset_credits: {
      available_count: 1,
      applicable_available_count: 0
    }
  });

  assert.equal(payload.plan, 'Go');
  assert.equal(payload.sections[0].buckets.length, 1);
  assert.equal(payload.sections[0].buckets[0].label, 'Monthly Limit');
  assert.equal(payload.sections[0].buckets[0].remainingPct, 49);
  assert.equal(payload.sections[0].buckets[0].usedPct, 51);
  assert.equal(payload.resetCredits.available, 1);
  assert.equal(payload.resetCredits.applicable, 0);
  assert.equal(payload.resetCredits.claimUrl, 'https://chatgpt.com/codex/settings/usage');
});

test('ACP Registry derives CLI binary names and validates strict HTTPS entries', () => {
  const bins = deriveBinaryNames({
    id: 'opencode',
    distribution: { npx: { package: '@opencode/opencode@1.2.3' } }
  });
  assert.ok(bins.includes('opencode'));

  const valid = validateAgentEntry({
    id: 'opencode',
    name: 'OpenCode',
    version: '2.4.3',
    icon: 'https://cdn.agentclientprotocol.com/registry/v1/latest/opencode.svg'
  });
  assert.equal(valid.icon, 'https://cdn.agentclientprotocol.com/registry/v1/latest/opencode.svg');
  assert.equal(validateAgentEntry({ id: '../bad' }), null);
  assert.equal(validateAgentEntry({ id: 'ok', icon: 'http://insecure.example/a.svg' }).icon, '');
});

test('Icon SVG sanitizer strips scripts/handlers and normalizes monochrome fills', () => {
  const clean = sanitizeSvg('<svg width="24" height="24" onclick="alert(1)" viewBox="0 0 16 16"><script>evil()</script><path fill="#000000" d="M0 0h16"/></svg>');
  assert.ok(clean.startsWith('<svg'));
  assert.ok(!clean.includes('script'));
  assert.ok(!clean.includes('onclick'));
  assert.ok(clean.includes('fill="currentColor"'));
});

test('ResetCreditCoordinator reuses idempotency key on transient failure and clears on success', async () => {
  const coord = new ResetCreditCoordinator();
  const seenKeys = [];
  const failRes = await coord.redeem(
    'codex',
    async (key) => { seenKeys.push(key); return { ok: false, status: 503 }; },
    (r) => r.status >= 400 && r.status < 500
  );
  assert.equal(failRes.ok, false);

  const okRes = await coord.redeem(
    'codex',
    async (key) => { seenKeys.push(key); return { ok: true }; },
    (r) => r.status >= 400 && r.status < 500
  );
  assert.equal(okRes.ok, true);
  assert.equal(seenKeys[0], seenKeys[1]); // reused same key across transient 503

  const nextRes = await coord.redeem('codex', async (key) => { seenKeys.push(key); return { ok: true }; });
  assert.equal(nextRes.ok, true);
  assert.notEqual(seenKeys[1], seenKeys[2]); // fresh key after settled success
});

test('ACP probe summarizes capabilities cleanly', () => {
  assert.deepEqual(
    summarizeCapabilities({ loadSession: true, promptCapabilities: { image: true }, mcpCapabilities: { http: true } }),
    ['loadSession', 'image', 'mcp']
  );
});

test('Copilot reads real quota_snapshots and omits has_quota=false tiers', () => {
  const prov = new CopilotProvider();
  const payload = prov.normalize({
    copilot_plan: 'individual',
    quota_reset_date_utc: '2027-01-01T00:00:00Z',
    quota_snapshots: {
      chat: { has_quota: true, unlimited: false, percent_remaining: 75.5, remaining: 151, entitlement: 200 },
      completions: { has_quota: true, unlimited: false, percent_remaining: 100, remaining: 2000, entitlement: 2000 },
      premium_interactions: { has_quota: false, unlimited: false, percent_remaining: 0, remaining: 0, entitlement: 0 }
    }
  });

  assert.equal(payload.plan, 'Individual');
  assert.equal(payload.sections[0].buckets.length, 2);
  assert.equal(payload.sections[0].buckets[0].label, 'Chat');
  assert.equal(payload.sections[0].buckets[0].remainingPct, 75.5);
  assert.equal(payload.sections[0].buckets[0].detail, '151 / 200 left');
});

test('Cursor computes accurate billing cycle from startOfMonth and skips invalid payloads', () => {
  const prov = new CursorProvider();
  const ok = prov.normalize({
    startOfMonth: '2026-11-15T00:00:00Z',
    'gpt-4': { numRequests: 125, maxRequestUsage: 500 }
  });
  assert.equal(ok.sections[0].buckets[0].remainingPct, 75);
  assert.equal(ok.sections[0].buckets[0].resetAt, '2026-12-15T00:00:00.000Z');
  assert.equal(prov.normalize({}), null);
});

test('Utils formatting, backoff persistence, and config updates work cleanly', () => {
  assert.equal(formatWindowLabel(10800), '3h Window');
  assert.equal(formatWindowLabel(18000), '5h Window');
  assert.equal(formatWindowLabel(604800), 'Weekly Limit');
  assert.equal(formatWindowLabel(2592000), 'Monthly Limit');
  assert.equal(formatDurationMs(0), 'Now');
  assert.equal(formatDurationMs(45 * 1000), '45s');
  assert.equal(formatDurationMs((2 * 60 + 15) * 60 * 1000), '2h 15m');

  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'luw-test-'));
  try {
    const boPath = path.join(tmpDir, 'backoff.json');
    const st1 = recordBackoff(boPath, 0, 100000);
    assert.equal(st1.attempts, 1);
    assert.equal(readBackoff(boPath).until, 160000);
    const st2 = recordBackoff(boPath, 0, 100000);
    assert.equal(st2.attempts, 2);
    assert.equal(st2.delayMs, 120000);
    clearBackoff(boPath);
    assert.equal(readBackoff(boPath).until, 0);

    const cfgPath = path.join(tmpDir, 'config.json');
    const def = loadConfig(cfgPath);
    assert.equal(def.ui.displayMode, 'remaining');
    const updated = updateConfig({
      ui: { displayMode: 'used', theme: 'light', pinned: false, providerTints: true },
      providers: { codex: { tint: '#4ade80' }, claude: { tint: 'invalid-css' }, copilot: { tint: '' } }
    }, cfgPath);
    assert.equal(updated.ui.displayMode, 'used');
    assert.equal(updated.ui.theme, 'light');
    assert.equal(updated.ui.pinned, false);
    assert.equal(updated.providers.codex.tint, '#4ADE80');
    assert.equal(updated.providers.claude.tint, '#E08B67'); // falls back safely on invalid hex
    assert.equal(updated.providers.copilot.tint, ''); // empty string = None tint
    assert.equal(def.ui.perfectRate, true);
    const toggled = updateConfig({ ui: { perfectRate: false } }, cfgPath);
    assert.equal(toggled.ui.perfectRate, false);
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});

test('Perfect Rate divides Weekly into 7 parts, 5h into 5, 3h into 3, Monthly into 4, and computes pace', () => {
  assert.equal(computeDivisions(7 * 86400), 7);
  assert.equal(computeDivisions(5 * 3600), 5);
  assert.equal(computeDivisions(3 * 3600), 3);
  assert.equal(computeDivisions(30 * 86400), 4);
  assert.equal(computeDivisions(4 * 86400), 4);

  const now = Date.parse('2026-12-03T12:00:00Z');
  // Weekly window: 5 days left out of 7 => idealRemaining = 71.4%, idealUsed = 28.6%
  const resetAt = new Date(now + 5 * 86400 * 1000).toISOString();

  // Ahead of pace: 85% left vs 71.4% ideal
  const ahead = computePerfectRate({
    id: 'w1',
    remainingPct: 85,
    usedPct: 15,
    resetAt,
    windowSeconds: 7 * 86400
  }, [], now);
  assert.equal(ahead.mode, 'timed');
  assert.equal(ahead.divisions, 7);
  assert.equal(ahead.idealRemainingPct, 71.4);
  assert.equal(ahead.idealUsedPct, 28.6);
  assert.equal(ahead.paceStatus, 'ahead');
  assert.equal(ahead.exhaustsBeforeReset, false);
  assert.ok(ahead.projectedRemainingAtReset > 40);

  // Burning fast: 40% left (60% used in 2 days = 30%/day) -> ~1.33d left before reset
  const fast = computePerfectRate({
    id: 'w2',
    remainingPct: 40,
    usedPct: 60,
    resetAt,
    windowSeconds: 7 * 86400
  }, [], now);
  assert.equal(fast.paceStatus, 'fast');
  assert.equal(fast.exhaustsBeforeReset, true);
  assert.ok(fast.paceRatio > 2);
  assert.ok(fast.estHoursToEmpty > 30 && fast.estHoursToEmpty < 34);
  assert.ok(fast.shortNote.includes('at pace'));
});

test('Perfect Rate estimates depletion for untimed/custom bars from observed history and resets on refill', () => {
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'luw-rate-'));
  try {
    const tracker = new RateTracker({ historyPath: path.join(tmpDir, 'history.json') });
    const t0 = Date.parse('2026-12-01T10:00:00Z');

    // First sample: untimed bar at 80% -> no fabricated burn rate yet
    const provs0 = [{
      id: 'custom',
      status: 'live',
      sections: [{ buckets: [{ id: 'credits', remainingPct: 80, usedPct: 20, resetAt: null, windowSeconds: null }] }]
    }];
    tracker.annotateProviders(provs0, t0);
    assert.equal(provs0[0].sections[0].buckets[0].rate.mode, 'untimed');
    assert.equal(provs0[0].sections[0].buckets[0].rate.burnPctPerHour, null);

    // 2 hours later: dropped from 80% -> 60% (10%/h => ~6h remaining)
    const t1 = t0 + 2 * 3600 * 1000;
    const provs1 = [{
      id: 'custom',
      status: 'live',
      sections: [{ buckets: [{ id: 'credits', remainingPct: 60, usedPct: 40, resetAt: null, windowSeconds: null }] }]
    }];
    tracker.annotateProviders(provs1, t1);
    const rate1 = provs1[0].sections[0].buckets[0].rate;
    assert.equal(rate1.burnPctPerHour, 10);
    assert.equal(rate1.estHoursToEmpty, 6);
    assert.equal(rate1.compactEta, '~6h');
    assert.ok(rate1.shortNote.includes('~6h'));

    // Quota refills to 100% -> history resets cleanly without negative/stale burn rate
    const t2 = t1 + 3600 * 1000;
    const provs2 = [{
      id: 'custom',
      status: 'live',
      sections: [{ buckets: [{ id: 'credits', remainingPct: 100, usedPct: 0, resetAt: null, windowSeconds: null }] }]
    }];
    tracker.annotateProviders(provs2, t2);
    assert.equal(provs2[0].sections[0].buckets[0].rate.burnPctPerHour, null);
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});
