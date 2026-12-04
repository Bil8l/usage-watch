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
const { CapyProvider, formatMoney, formatTokens, utcMonthWindow, reportMatchesWindow } = require('../src/core/providers/capy');
const { deriveBinaryNames, validateAgentEntry } = require('../src/core/acp_registry');
const { sanitizeSvg } = require('../src/core/icon_cache');
const { ResetCreditCoordinator } = require('../src/core/reset_coordinator');
const { summarizeCapabilities } = require('../src/core/acp_probe');
const { formatDurationMs, formatWindowLabel, recordBackoff, readBackoff, clearBackoff } = require('../src/core/utils');
const { loadConfig, updateConfig } = require('../src/core/config');
const { RateTracker, computePerfectRate, computeDivisions } = require('../src/core/rate_tracker');
const {
  ActivityTracker,
  classifyAntigravityConversations,
  classifyAntigravitySummaryRows,
  classifyClaudeTail,
  classifyCodexTail,
  classifyOpenCodeMessage,
  classifyCopilotTurn,
  classifyCopilotEventsTail,
  stripWinExtendedPrefix
} = require('../src/core/activity_tracker');
const {
  AppUpdater,
  parseRepoSlug,
  compareSemver,
  isAllowedDownloadUrl,
  extractSha256Digest,
  selectReleaseAsset,
  buildWindowsSwapScript,
  detectRuntimeEnvironment
} = require('../src/core/updater');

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

test('Capy parses balance and period report, drops non-finite values, and omits the card without a token', () => {
  const prov = new CapyProvider({ cacheDir: os.tmpdir() });
  const payload = prov.normalize({
    balance: {
      currency: 'USD',
      remainingDollars: 123.5,
      unlimited: false,
      periodStart: '2026-12-01T00:00:00Z',
      periodEnd: '2027-01-01T00:00:00Z'
    },
    report: {
      from: '2026-12-01T00:00:00Z',
      to: '2026-12-04T00:00:00Z',
      totals: {
        llmDollars: 12.34,
        imageDollars: 0.5,
        vmDollars: 3.16,
        totalDollars: 16,
        standaloneTokenFeeDollars: 0,
        billedDollars: 16
      },
      tokens: { inputTokens: 1500000, outputTokens: 34000, cacheReadTokens: 0, cacheWriteTokens: 0 }
    }
  }, {}, 1764800000000);

  assert.equal(payload.id, 'capy');
  assert.equal(payload.sections[0].buckets[0].label, 'Credit Balance');
  assert.equal(payload.sections[0].buckets[0].remainingPct, null);
  assert.equal(payload.sections[0].buckets[0].detail, '$123.50 spendable left');
  const usage = payload.sections[0].buckets[1];
  assert.equal(usage.label, 'Period Usage');
  assert.equal(usage.detail, '$16.00 billed · LLM $12.34 · VM $3.16 · Img $0.50');
  assert.equal(usage.resetAt, '2027-01-01T00:00:00.000Z');
  const tokens = payload.sections[0].buckets[2];
  assert.equal(tokens.detail, '1.5M in · 34.0k out');

  // Unlimited plan renders an honest unlimited bucket instead of a fake bar
  const unlimited = prov.normalize({
    balance: { currency: 'USD', remainingDollars: null, unlimited: true, periodStart: '2026-12-01T00:00:00Z', periodEnd: '2027-01-01T00:00:00Z' }
  });
  assert.equal(unlimited.plan, 'Unlimited');
  assert.equal(unlimited.sections[0].buckets[0].unlimited, true);

  // Non-finite wire values ("Infinity"/"NaN") are never rendered
  assert.equal(prov.normalize({
    balance: { currency: 'USD', remainingDollars: 'Infinity', unlimited: false, periodStart: null, periodEnd: null }
  }), null);

  // Overdrawn balance is flagged, not shown as healthy
  const overdrawn = prov.normalize({
    balance: { currency: 'USD', remainingDollars: -2, unlimited: false, periodStart: null, periodEnd: null }
  });
  assert.equal(overdrawn.sections[0].buckets[0].blockedBy, 'Balance overdrawn');

  // Without a configured key the provider stays silent (no card)
  const saved = process.env.CAPY_API_KEY;
  delete process.env.CAPY_API_KEY;
  const bare = new CapyProvider({ cacheDir: os.tmpdir() });
  assert.equal(bare.resolveToken(), null);
  if (saved !== undefined) process.env.CAPY_API_KEY = saved;

  // A cached report may only be reused when it covers a sub-window of the requested
  // period: a clamped echo (to capped at "now") still matches, a prior period does not
  assert.equal(reportMatchesWindow({ from: '2026-12-01T00:00:00Z', to: '2027-01-01T00:00:00Z' }, { from: '2026-12-01T00:00:00.000Z', to: '2027-01-01T00:00:00.000Z' }), true);
  assert.equal(reportMatchesWindow({ from: '2026-12-01T00:00:00Z', to: '2026-12-04T00:00:00Z' }, { from: '2026-12-01T00:00:00.000Z', to: '2027-01-01T00:00:00.000Z' }), true);
  assert.equal(reportMatchesWindow({ from: '2026-11-01T00:00:00Z', to: '2026-12-01T00:00:00Z' }, { from: '2026-12-01T00:00:00.000Z', to: '2027-01-01T00:00:00.000Z' }), false);
  assert.equal(reportMatchesWindow({ from: '2026-12-01T00:00:00Z', to: '2027-02-01T00:00:00Z' }, { from: '2026-12-01T00:00:00.000Z', to: '2027-01-01T00:00:00.000Z' }), false);
  assert.equal(reportMatchesWindow(null, { from: '2026-12-01T00:00:00Z', to: '2027-01-01T00:00:00Z' }), false);

  assert.equal(formatMoney(1234567.89), '$1234.6k');
  assert.equal(formatTokens(0), null);
  const win = utcMonthWindow(Date.UTC(2026, 11, 15));
  assert.equal(win.from, '2026-12-01T00:00:00.000Z');
  assert.equal(win.to, '2027-01-01T00:00:00.000Z');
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

test('ActivityTracker classifies Antigravity, Claude, Codex, OpenCode, and Copilot working vs idle states', () => {
  const now = Date.parse('2026-12-01T18:30:00Z');

  // Antigravity ConversationService runState
  assert.equal(classifyAntigravityConversations([
    { id: '1', state: { runState: 'RUN_STATE_IDLE' } }
  ]).working, false);
  const agBusy = classifyAntigravityConversations([
    { id: '1', state: { runState: 'RUN_STATE_RUNNING' } },
    { id: '2', state: { runState: 'RUN_STATE_RUNNING' } },
    { id: '3', state: { runState: 'RUN_STATE_IDLE' } }
  ]);
  assert.equal(agBusy.working, true);
  assert.equal(agBusy.activeCount, 2);

  // Claude JSONL tail: active tool_use followed by real mid-turn metadata MUST stay working!
  assert.equal(classifyClaudeTail([
    JSON.stringify({ type: 'user', message: { role: 'user', content: 'hi' } }),
    JSON.stringify({ type: 'assistant', message: { role: 'assistant', stop_reason: 'tool_use', content: [{ type: 'tool_use' }] } }),
    JSON.stringify({ type: 'last-prompt' }),
    JSON.stringify({ type: 'custom-title' }),
    JSON.stringify({ type: 'agent-name' }),
    JSON.stringify({ type: 'session-owner' }),
    JSON.stringify({ type: 'atis-latch' }),
    JSON.stringify({ type: 'attachment' })
  ], now - 2000, now).working, true);

  // Claude thinking-only assistant block stays working until final text/stop hook
  assert.equal(classifyClaudeTail([
    JSON.stringify({ type: 'assistant', message: { role: 'assistant', stop_reason: 'end_turn', content: [{ type: 'thinking' }] } })
  ], now - 1000, now).working, true);

  // Claude end_turn + stop_hook_summary + trailing metadata clears cleanly to idle
  assert.equal(classifyClaudeTail([
    JSON.stringify({ type: 'assistant', message: { role: 'assistant', stop_reason: 'end_turn', content: [{ type: 'text' }] } }),
    JSON.stringify({ type: 'attachment' }),
    JSON.stringify({ type: 'system', subtype: 'stop_hook_summary' }),
    JSON.stringify({ type: 'last-prompt' }),
    JSON.stringify({ type: 'cost-state' })
  ], now - 1000, now).working, false);

  assert.equal(classifyClaudeTail([
    JSON.stringify({ type: 'progress' })
  ], now - 6 * 60_000, now).working, false); // stale without live PID (>5m)

  assert.equal(classifyClaudeTail([
    JSON.stringify({ type: 'progress' })
  ], now - 6 * 60_000, now, { hasLiveSessionPid: true }).working, true); // allowed while PID alive (<10m)

  // Antigravity conversation_summaries.db rows (including nested subagent / not_fully_idle)
  assert.equal(classifyAntigravitySummaryRows([
    { status: 'CASCADE_RUN_STATUS_IDLE', not_fully_idle: 0, killed: 0, nesting_depth: 0, last_modified_time: '2026-12-01 18:29:59+00:00' }
  ], now).working, false);
  const agSub = classifyAntigravitySummaryRows([
    { status: 'CASCADE_RUN_STATUS_IDLE', not_fully_idle: 1, killed: 0, nesting_depth: 1, last_modified_time: '2026-12-01 18:29:59+00:00' }
  ], now);
  assert.equal(agSub.working, true);
  assert.equal(agSub.detail, 'Task running');

  assert.equal(stripWinExtendedPrefix('\\\\?\\C:\\Users\\Test\\.codex\\sessions\\r.jsonl'), 'C:\\Users\\Test\\.codex\\sessions\\r.jsonl');

  // Codex rollout JSONL tail: task_started/function_call vs task_complete
  assert.equal(classifyCodexTail([
    JSON.stringify({ type: 'event_msg', payload: { type: 'task_started' } }),
    JSON.stringify({ type: 'response_item', payload: { type: 'function_call' } })
  ], now - 1500, now).working, true);

  assert.equal(classifyCodexTail([
    JSON.stringify({ type: 'response_item', payload: { type: 'message', role: 'assistant' } }),
    JSON.stringify({ type: 'event_msg', payload: { type: 'task_complete' } })
  ], now - 500, now).working, false);

  // OpenCode message JSON: streaming (no completed) vs completed
  assert.equal(classifyOpenCodeMessage(
    { role: 'assistant', time: { created: now - 3000 } },
    now - 1000,
    now
  ).working, true);
  assert.equal(classifyOpenCodeMessage(
    { role: 'assistant', time: { created: now - 3000, completed: now - 500 } },
    now - 500,
    now
  ).working, false);

  // Copilot turns & events
  assert.equal(classifyCopilotTurn({
    user_message: 'fix bug',
    assistant_response: null,
    timestamp: new Date(now - 2000).toISOString()
  }, now).working, true);
  assert.equal(classifyCopilotTurn({
    user_message: 'fix bug',
    assistant_response: 'done',
    timestamp: new Date(now - 2000).toISOString()
  }, now).working, false);
  assert.equal(classifyCopilotEventsTail([
    JSON.stringify({ type: 'tool.execution_start' })
  ], now - 1000, now).working, true);
  assert.equal(classifyCopilotEventsTail([
    JSON.stringify({ type: 'assistant.turn_end' })
  ], now - 1000, now).working, false);
});

test('ActivityTracker detects live Claude and Codex session files from disk and clears when finished', async () => {
  const tmpHome = fs.mkdtempSync(path.join(os.tmpdir(), 'luw-act-'));
  try {
    const now = Date.now();
    const d = new Date(now);
    const yyyy = String(d.getFullYear());
    const mm = String(d.getMonth() + 1).padStart(2, '0');
    const dd = String(d.getDate()).padStart(2, '0');

    const claudeDir = path.join(tmpHome, '.claude', 'projects', 'demo-proj');
    const codexDir = path.join(tmpHome, '.codex', 'sessions', yyyy, mm, dd);
    fs.mkdirSync(claudeDir, { recursive: true });
    fs.mkdirSync(codexDir, { recursive: true });

    const claudeFile = path.join(claudeDir, 'sess-1.jsonl');
    const codexFile = path.join(codexDir, 'rollout-1.jsonl');

    fs.writeFileSync(claudeFile, JSON.stringify({ type: 'progress' }) + '\n');
    fs.writeFileSync(codexFile, JSON.stringify({ type: 'event_msg', payload: { type: 'task_started' } }) + '\n');

    const tracker = new ActivityTracker({ homeDir: tmpHome });
    const busy = await tracker.poll(['claude', 'codex'], now);
    assert.equal(busy.claude.working, true);
    assert.equal(busy.codex.working, true);

    // Append terminal events and re-poll -> clears immediately
    fs.appendFileSync(claudeFile, JSON.stringify({ type: 'system', subtype: 'turn_duration' }) + '\n');
    fs.appendFileSync(codexFile, JSON.stringify({ type: 'event_msg', payload: { type: 'task_complete' } }) + '\n');

    const idle = await tracker.poll(['claude', 'codex'], Date.now());
    assert.equal(idle.claude.working, false);
    assert.equal(idle.codex.working, false);

    // Subagent JSONL inside <sessionId>/subagents/ is also detected
    const subDir = path.join(claudeDir, 'sess-1', 'subagents');
    fs.mkdirSync(subDir, { recursive: true });
    const subFile = path.join(subDir, 'agent-1.jsonl');
    fs.writeFileSync(subFile, JSON.stringify({ type: 'user', message: { role: 'user', content: 'subtask' } }) + '\n');
    tracker.lastClaudeScan = 0; // force rescan
    const subBusy = await tracker.poll(['claude'], Date.now());
    assert.equal(subBusy.claude.working, true);
    assert.equal(subBusy.claude.detail, 'Subagent running');

    // Resumed Codex thread from an older date folder is detected via state_5.sqlite
    const oldCodexDir = path.join(tmpHome, '.codex', 'sessions', '2025', '01', '10');
    fs.mkdirSync(oldCodexDir, { recursive: true });
    const oldRollout = path.join(oldCodexDir, 'rollout-old.jsonl');
    fs.writeFileSync(oldRollout, JSON.stringify({ type: 'event_msg', payload: { type: 'task_started' } }) + '\n');
    const { DatabaseSync } = require('node:sqlite');
    const stateDb = new DatabaseSync(path.join(tmpHome, '.codex', 'state_5.sqlite'));
    stateDb.exec('CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, updated_at INTEGER, updated_at_ms INTEGER)');
    stateDb.prepare('INSERT INTO threads VALUES (?, ?, ?, ?)').run('t1', '\\\\?\\' + oldRollout, Math.floor(Date.now() / 1000), Date.now());
    stateDb.close();
    const oldThreadBusy = await tracker.poll(['codex'], Date.now());
    assert.equal(oldThreadBusy.codex.working, true);
  } finally {
    fs.rmSync(tmpHome, { recursive: true, force: true });
  }
});

test('GitHub AppUpdater parses repo slugs, compares semver, enforces HTTPS allowlist, and picks optimal assets', () => {
  assert.deepEqual(parseRepoSlug({ url: 'https://github.com/Bil8l/usage-watch.git' }), { owner: 'Bil8l', repo: 'usage-watch' });
  assert.deepEqual(parseRepoSlug('Bil8l/usage-watch'), { owner: 'Bil8l', repo: 'usage-watch' });

  assert.equal(compareSemver('1.1.0', '1.0.0'), 1);
  assert.equal(compareSemver('v1.0.10', 'v1.0.2'), 1);
  assert.equal(compareSemver('1.0.0', '1.0.0'), 0);
  assert.equal(compareSemver('1.0.0-beta.1', '1.0.0'), -1);
  assert.equal(compareSemver('1.0.0', '1.0.0-beta.1'), 1);
  assert.equal(compareSemver('invalid', '1.0.0'), 0);

  assert.equal(isAllowedDownloadUrl('https://github.com/Bil8l/usage-watch/releases/download/v1.1.0/UsageWatch.exe'), true);
  assert.equal(isAllowedDownloadUrl('https://objects.githubusercontent.com/github-production-release-asset/123'), true);
  assert.equal(isAllowedDownloadUrl('http://github.com/Bil8l/usage-watch/releases/download/v1.1.0/UsageWatch.exe'), false);
  assert.equal(isAllowedDownloadUrl('https://evil.example.com/UsageWatch.exe'), false);

  const sha = '330a10a5ddc98d754abfb64dc1ed03c5f98a4d0686b7e7aced639c84019a901e';
  assert.equal(extractSha256Digest(`sha256:${sha.toUpperCase()}`), sha);
  assert.equal(extractSha256Digest('sha256:not-a-hash'), null);

  const mockRelease = {
    tag_name: 'v1.2.0',
    assets: [
      {
        name: 'UsageWatch.exe',
        size: 84000000,
        digest: `sha256:${sha}`,
        browser_download_url: 'https://github.com/Bil8l/usage-watch/releases/download/v1.2.0/UsageWatch.exe'
      },
      {
        name: 'app.asar',
        size: 102400,
        digest: `sha256:${sha}`,
        browser_download_url: 'https://github.com/Bil8l/usage-watch/releases/download/v1.2.0/app.asar'
      }
    ]
  };

  // Portable mode prefers full UsageWatch.exe; unpacked mode prefers lightweight app.asar
  const portableAsset = selectReleaseAsset(mockRelease, 'portable');
  assert.equal(portableAsset.name, 'UsageWatch.exe');
  assert.equal(portableAsset.kind, 'exe');
  assert.equal(portableAsset.sha256, sha);

  const unpackedAsset = selectReleaseAsset(mockRelease, 'unpacked');
  assert.equal(unpackedAsset.name, 'app.asar');
  assert.equal(unpackedAsset.kind, 'asar');

  // Unpacked falls back to UsageWatch.exe if release only includes portable exe
  const exeOnlyRelease = { tag_name: 'v1.2.0', assets: [mockRelease.assets[0]] };
  assert.equal(selectReleaseAsset(exeOnlyRelease, 'unpacked').kind, 'exe');

  // Runtime environment detection & safe PowerShell escaping for paths with spaces/apostrophes
  assert.equal(detectRuntimeEnvironment({
    platform: 'win32',
    isPackaged: true,
    env: { PORTABLE_EXECUTABLE_FILE: 'C:\\Users\\O\'Brien\\Live Usage watch\\UsageWatch.exe' }
  }).runtimeMode, 'portable');

  const script = buildWindowsSwapScript({
    pid: 12345,
    stagedPath: 'C:\\Temp\\UsageWatch.exe',
    targetPath: "C:\\Users\\O'Brien\\Live Usage watch\\UsageWatch.exe",
    launchPath: "C:\\Users\\O'Brien\\Live Usage watch\\UsageWatch.exe",
    scriptPath: 'C:\\Temp\\apply-update.ps1'
  });
  assert.ok(script.includes("$targetPid = 12345"));
  assert.ok(script.includes("C:\\Users\\O''Brien\\Live Usage watch\\UsageWatch.exe"));
  assert.ok(script.includes('Start-Process -FilePath $launchPath'));

  // Config autoCheckUpdates defaults true and toggles cleanly
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'luw-upd-cfg-'));
  try {
    const cfgPath = path.join(tmpDir, 'config.json');
    assert.equal(loadConfig(cfgPath).ui.autoCheckUpdates, true);
    assert.equal(updateConfig({ ui: { autoCheckUpdates: false } }, cfgPath).ui.autoCheckUpdates, false);
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }

  // AppUpdater resolves portable & unpacked install targets cleanly
  const portableUpdater = new AppUpdater({
    currentVersion: '1.0.0',
    platform: 'win32',
    isPackaged: true,
    env: { PORTABLE_EXECUTABLE_FILE: 'C:\\Tools\\UsageWatch.exe' }
  });
  assert.deepEqual(portableUpdater.resolveInstallTargets(portableAsset), {
    targetPath: 'C:\\Tools\\UsageWatch.exe',
    launchPath: 'C:\\Tools\\UsageWatch.exe'
  });

  const unpackedUpdater = new AppUpdater({
    currentVersion: '1.0.0',
    platform: 'win32',
    isPackaged: true,
    env: {},
    execPath: 'C:\\Tools\\win-unpacked\\Usage Watch.exe',
    resourcesPath: 'C:\\Tools\\win-unpacked\\resources'
  });
  assert.deepEqual(unpackedUpdater.resolveInstallTargets(unpackedAsset), {
    targetPath: path.join('C:\\Tools\\win-unpacked\\resources', 'app.asar'),
    launchPath: 'C:\\Tools\\win-unpacked\\Usage Watch.exe'
  });
});

test('Claude live session status lights the working dot for in-flight turns only', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'uw-session-status-'));
  try {
    const sessDir = path.join(tmp, '.claude', 'sessions');
    fs.mkdirSync(sessDir, { recursive: true });
    const now = Date.now();
    const writeSession = (status) => {
      fs.writeFileSync(path.join(sessDir, '9999.json'), JSON.stringify({
        pid: process.pid,
        sessionId: 'live-status-1',
        status,
        statusUpdatedAt: now,
        updatedAt: now
      }));
    };

    const tracker = new ActivityTracker({ homeDir: tmp });

    writeSession('working');
    assert.deepEqual(tracker.checkClaude(now), { working: true, activeCount: 1, detail: 'Working' });

    writeSession('running');
    assert.equal(tracker.checkClaude(now).working, true);

    writeSession('idle');
    assert.deepEqual(tracker.checkClaude(now), { working: false });

    writeSession('waiting');
    assert.deepEqual(tracker.checkClaude(now), { working: false }, 'permission-prompt waiting is not working');

    writeSession('shell');
    assert.deepEqual(tracker.checkClaude(now), { working: false });

    writeSession('some-future-status');
    assert.deepEqual(tracker.checkClaude(now), { working: false }, 'unknown statuses stay dark');
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});
