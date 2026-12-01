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
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});
