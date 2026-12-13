const test = require('node:test');
const assert = require('node:assert/strict');
const { createQuotaAlerts } = require('../src/core/quota_alerts');
const { mergeConfig } = require('../src/core/config');

function reading(remainingPct, overrides = {}, accountKey = 'private@example.org') {
  return {
    providerType: 'codex', status: 'live', accountKey,
    sections: [{ id: 'main', buckets: [{ id: 'weekly', remainingPct, ...overrides }] }]
  };
}

test('alerts are opt-in and only accept supported thresholds', () => {
  assert.equal(mergeConfig({}).ui.alertThreshold, 0);
  for (const value of [true, '10', -1, 100]) {
    assert.equal(mergeConfig({ ui: { alertThreshold: value } }).ui.alertThreshold, 0);
  }
  for (const value of [10, 20, 30]) {
    assert.equal(mergeConfig({ ui: { alertThreshold: value } }).ui.alertThreshold, value);
  }
});

test('one alert per low period, including across gaps and cached readings', () => {
  const collect = createQuotaAlerts();
  assert.equal(collect([reading(12)], 0), null);
  assert.match(collect([reading(20)], 20), /20% left/);
  assert.equal(collect([], 20), null);
  assert.equal(collect([{ ...reading(80), status: 'cached' }], 20), null);
  assert.equal(collect([reading(1)], 20), null);
  assert.equal(collect([reading(21)], 20), null);
  assert.match(collect([reading(0.1)], 20), /Less than 1%/);
});

test('alerts ignore unavailable, unlimited, gated and invalid readings', () => {
  const collect = createQuotaAlerts();
  for (const status of ['cached', 'rate_limited', 'error']) {
    assert.equal(collect([{ ...reading(1), status }], 10), null);
  }
  for (const bucket of [{ pendingSync: true }, { blockedBy: 'weekly' }, { unlimited: true },
    { remainingPct: null }, { remainingPct: -1 }, { remainingPct: NaN }]) {
    assert.equal(collect([reading(0, bucket)], 10), null);
  }
  assert.match(collect([reading(0)], 10), /0% left/);
});

test('aggregate notification counts accounts separately without leaking identity', () => {
  const collect = createQuotaAlerts();
  const message = collect([reading(8), reading(2, {}, 'second@example.org')], 10);
  assert.match(message, /2 quotas.*2%/);
  assert.doesNotMatch(message, /example|private|second|codex/);
});
