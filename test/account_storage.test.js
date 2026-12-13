const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const { AccountRegistry } = require('../src/core/account_registry');

function fixture(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'usage-watch-registry-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  const filePath = path.join(dir, 'registry.json');
  const storage = {
    isEncryptionAvailable: () => true,
    encryptString: value => Buffer.from('wrapped-' + value),
    decryptString: bytes => bytes.toString().slice('wrapped-'.length)
  };
  const read = () => JSON.parse(fs.readFileSync(filePath, 'utf8')).accounts['codex:demo'];
  return { filePath, storage, read };
}

test('registry migrates, rotates and removes remembered credentials', t => {
  const { filePath, storage, read } = fixture(t);
  fs.writeFileSync(filePath, JSON.stringify({ accounts: {
    'codex:demo': { providerType: 'codex', accountKey: 'demo', token: 'old' }
  } }));
  const open = () => new AccountRegistry({ filePath, storage });
  const registry = open();
  assert.equal(registry.get('codex', 'demo').token, 'old');
  assert.ok(read().encryptedToken);
  assert.equal(read().token, undefined);
  registry.upsert('codex', 'demo', { token: 'rotated' });
  new AccountRegistry({ filePath }).rename('codex', 'demo', 'Work');
  assert.equal(open().get('codex', 'demo').token, 'rotated');
  open().dismiss('codex', 'demo');
  assert.equal(read().encryptedToken, undefined);
  assert.equal(read().token, undefined);
});

test('no plaintext fallback if encryption is unavailable or fails', t => {
  const { filePath, storage, read } = fixture(t);
  for (const backend of [undefined, { isEncryptionAvailable: () => false },
    { ...storage, encryptString() { throw Error('unavailable'); } }]) {
    const registry = new AccountRegistry({ filePath, storage: backend });
    registry.upsert('codex', 'demo', { token: 'local-only' });
    assert.equal(registry.get('codex', 'demo').token, 'local-only');
    assert.equal(read().token, undefined);
    assert.equal(read().encryptedToken, undefined);
  }
});

test('removal survives rediscovery and restart until explicitly reconnected', t => {
  const { filePath, storage, read } = fixture(t);
  const open = () => new AccountRegistry({ filePath, storage });
  const registry = open();
  registry.upsert('codex', 'demo', { token: 'secret', alias: 'Work', lastSnapshot: { status: 'live' } });
  assert.equal(registry.dismiss('codex', 'demo'), true);
  assert.equal(registry.upsert('codex', 'demo', { token: 'late', isActiveNow: true }), null);
  const restarted = open();
  assert.deepEqual(restarted.listByProvider('codex'), []);
  assert.equal(restarted.upsert('codex', 'demo', { token: 'new', isActiveNow: true }), null);
  assert.deepEqual(read(), { providerType: 'codex', accountKey: 'demo', dismissed: true });
  assert.equal(restarted.restore('codex', 'demo'), true);
  assert.equal(open().upsert('codex', 'demo', { token: 'new' }).token, 'new');
});

test('visibility filters dismissed accounts, disabled providers and only Antigravity Claude/GPT sections', t => {
  const { QuotaEngine } = require('../src/core/engine');
  const { mergeConfig } = require('../src/core/config');
  const { filePath } = fixture(t);
  const engine = new QuotaEngine({ accountRegistryOpts: { filePath } });
  const sections = [{ label: 'Gemini Models' }, { label: 'Claude and GPT models' }, { id: 'gpt_4' }];
  const raw = { providers: [
    { id: 'antigravity:a', providerType: 'antigravity', accountKey: 'a', sections },
    { id: 'antigravity:b', providerType: 'antigravity', accountKey: 'b', sections: sections.slice(1) },
    { id: 'codex:a', providerType: 'codex', accountKey: 'a', sections },
    { id: 'codex:b', providerType: 'codex', accountKey: 'b', sections },
    { id: 'cursor', sections: [] }
  ] };
  engine.lastGood.set('codex', { list: raw.providers.slice(2, 4) });
  assert.equal(engine.dismissAccount('codex', 'b'), true);
  assert.deepEqual(engine.lastGood.get('codex').list, [raw.providers[2]]);
  const filtered = engine.visibleSnapshot(raw, mergeConfig({
    providers: { cursor: { enabled: false } }, ui: { showAntigravityClaudeGpt: false }
  }));
  assert.deepEqual(filtered.providers.map(p => p.id), ['antigravity:a', 'codex:a']);
  assert.deepEqual(filtered.providers[0].sections, [{ label: 'Gemini Models' }]);
  assert.equal(filtered.providers[1].sections.length, 3);
  assert.deepEqual(filtered.removedAccounts, [{ providerType: 'codex', accountKey: 'b' }]);
  const visible = engine.visibleSnapshot(raw, mergeConfig({}));
  assert.equal(visible.providers[0].sections.length, 3);
  assert.deepEqual(visible.providers.map(p => p.id), ['antigravity:a', 'antigravity:b', 'codex:a', 'cursor']);
});
