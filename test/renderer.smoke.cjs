// Run with node test/renderer.smoke.cjs [--packed]. Uses only synthetic account data.
const assert = require('node:assert/strict');
const path = require('node:path');
const fs = require('node:fs');
const os = require('node:os');
const { spawnSync } = require('node:child_process');
const { mergeConfig } = require('../src/core/config');

if (!process.versions.electron) {
  const env = { ...process.env };
  delete env.ELECTRON_RUN_AS_NODE;
  const profile = fs.mkdtempSync(path.join(os.tmpdir(), 'usage-watch-smoke-'));
  const result = spawnSync(require('electron'), [__filename, ...process.argv.slice(2)], {
    env: { ...env, USAGE_WATCH_TEST_PROFILE: profile }, stdio: 'inherit', timeout: 30000
  });
  fs.rmSync(profile, { recursive: true, force: true, maxRetries: 5 });
  if (result.error) throw result.error;
  process.exit(result.status ?? 1);
}

const { app, BrowserWindow, ipcMain } = require('electron');
const root = path.resolve(__dirname, '..', process.argv.includes('--packed') ? 'dist/win-unpacked/resources/app.asar' : '');
app.setPath('userData', process.env.USAGE_WATCH_TEST_PROFILE);

function account(providerType, name, key) {
  return {
    id: providerType + ':' + key, providerType, name, accountKey: key, accountLabel: key,
    status: 'live', plan: 'Pro', subscription: {
      status: 'active', willRenew: true, label: 'Renews Jan 12',
      endsAt: '2027-01-12T23:59:59Z', billingPeriod: 'monthly'
    },
    sections: ['Primary', 'More models'].map(label => ({
      id: label, label, buckets: [{ id: '5h', label: '5h', remainingPct: 80, usedPct: 20 }]
    }))
  };
}

async function smoke() {
  let config = mergeConfig({ providers: { copilot: { enabled: false } } });
  const providers = [
    account('antigravity', 'Antigravity', 'Studio'), account('antigravity', 'Antigravity', 'Personal'),
    account('codex', 'ChatGPT / Codex', 'Studio'), account('codex', 'ChatGPT / Codex', 'Personal')
  ];
  const win = new BrowserWindow({
    show: false, frame: false, width: 422, height: 480,
    webPreferences: {
      preload: path.join(root, 'src/main/preload.js'), sandbox: true, contextIsolation: true,
      backgroundThrottling: false
    }
  });
  const wc = win.webContents;
  const run = script => wc.executeJavaScript(script);
  const check = async expression => assert.ok(await run(expression), expression);
  const waitFor = async expression => {
    for (let attempt = 0; attempt < 100; attempt++) {
      if (await run(expression)) return;
      await new Promise(resolve => setTimeout(resolve, 20));
    }
    assert.fail('Timed out waiting for ' + expression);
  };
  ipcMain.handle('app:get-state', () => ({ config, snapshot: { providers, updatedAt: Date.now() } }));
  const fits = [];
  ipcMain.handle('window:fit-height', (_, request) => {
    fits.push(request.height);
    return true;
  });
  let removed;
  ipcMain.handle('account:dismiss', (_, account) => {
    removed = account;
    wc.send('quota:update', {
      providers: providers.filter(p => p.accountKey !== account.accountKey || p.providerType !== account.providerType),
      removedAccounts: [removed], updatedAt: Date.now()
    });
    return { ok: true };
  });
  ipcMain.handle('account:restore', (_, account) => {
    assert.deepEqual(account, removed);
    wc.send('quota:update', { providers, updatedAt: Date.now() });
    return { ok: true };
  });
  ipcMain.handle('config:update', (_, patch) => {
    config = mergeConfig({ ...config, ui: { ...config.ui, ...patch.ui },
      providers: { ...config.providers, ...patch.providers } });
    wc.send('config:updated', config);
    return config;
  });
  await win.loadFile(path.join(root, 'src/renderer/index.html'));
  await waitFor("document.querySelectorAll('.account-entity').length === 4");
  await check("document.querySelectorAll('.provider-card').length === 2");
  await check("getComputedStyle(document.querySelector('.account-list')).gridTemplateColumns.split(' ').length === 2");
  await run("window.unchanged = document.querySelector('.provider-card'); document.querySelector('.secondary-toggle').click()");
  await waitFor("state.config.ui.showSecondarySections && document.querySelectorAll('.secondary-body.is-open').length === 4");

  await check("!document.querySelector('[title]')");
  await run("document.querySelector('.sub-strip').dispatchEvent(new PointerEvent('pointerover', { bubbles: true }))");
  await waitFor("document.querySelector('#control-tip strong').textContent === 'Renews Jan 12'");
  await check("document.querySelector('#control-tip span').textContent === 'Monthly · Click to edit'");
  await run("document.querySelector('.sub-strip').click()");
  await waitFor("els.subOverlay.contains(document.activeElement) && els.mainView.inert");
  await run("document.querySelector('#sub-modal-date').value = '2027-01-10'");
  providers[2].sections[0].buckets[0].remainingPct = 12;
  wc.send('quota:update', { providers, updatedAt: Date.now() });
  await waitFor("document.querySelector('.lvl-crit')?.textContent === '12%'");
  await check("document.querySelector('#sub-modal-date').value === '2027-01-10'");
  await check("window.unchanged === document.querySelector('.provider-card')");
  await run("document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))");
  await check("els.subOverlay.hidden && !els.mainView.inert");

  // The 12% fixture adds a warning row. Complete its layout before isolating
  // navigation, even when Electron throttles frames in this hidden window.
  await run(`
    document.getAnimations().filter(a => a.effect.getTiming().iterations !== Infinity).forEach(a => a.finish());
    requestFitHeight(true)
  `);
  const settle = () => new Promise(resolve => setTimeout(resolve, 100));
  assert.ok(fits.length);
  fits.length = 0;
  await run('els.btnSettings.click()');
  await settle();
  for (const tab of ['preferences', 'agents', 'accounts']) {
    await run("document.getElementById('tab-btn-" + tab + "').click()");
    await settle();
  }
  await run('els.btnSettingsClose.click()');
  await run('requestFitHeight(true)');
  await settle();
  assert.deepEqual(fits, [], 'navigation must not resize the window');
  // Simulate a quota update while a model row is still collapsing, immediately
  // followed by opening Settings. Only the original collapse should resize.
  await run(`
    document.dispatchEvent(new PointerEvent('pointerdown'));
    document.querySelector('.secondary-toggle').click();
    requestFitHeight(true);
    els.btnSettings.click()
  `);
  await settle();
  await run('els.btnSettingsClose.click()');
  await run('requestFitHeight(true)');
  await settle();
  assert.deepEqual(fits, [await run('measureDesiredWindowHeight()')]);
  await run('els.btnSettings.click()');
  await run(`document.querySelector('[aria-label="Replace Cursor"]').click()`);
  await check("!els.manageOverlay.hidden && manage.options.selectedOptions[0].textContent === 'GitHub Copilot'");
  await run("manage.submit.click()");
  await waitFor("els.manageOverlay.hidden && !state.config.providers.cursor.enabled && state.config.providers.copilot.enabled");
  await run(`document.querySelector('[aria-label="Remove Copilot"]').click()`);
  await waitFor(`!document.querySelector('[aria-label="Remove Copilot"]')`);
  await run("document.querySelector('.va-row .va-replace').click()");
  await check("manage.options.options.length === 2");
  await run("closeManagement(); document.querySelector('.va-row .va-remove').click(); manage.submit.click()");
  await waitFor(`els.manageOverlay.hidden && !!document.querySelector('[aria-label="Reconnect account"]')`);
  assert.deepEqual(removed, { providerType: 'antigravity', accountKey: 'Studio' });
  await run(`document.querySelector('[aria-label="Reconnect account"]').click(); manage.submit.click()`);
  await waitFor("els.manageOverlay.hidden && document.querySelectorAll('.account-entity').length === 4");
  await check("els.checkAgModels.closest('#tab-pane-accounts .va-group')?.querySelector('.va-group-left').textContent === 'Antigravity'");
  await check("els.checkAgModels.getClientRects().length && !document.querySelector('#tab-pane-preferences #check-ag-models')");
  await run('els.checkAgModels.closest("label").click()');
  await waitFor('state.config.ui.showAntigravityClaudeGpt === false');
  await run('els.btnSettingsClose.click()');

  wc.debugger.attach();
  await wc.debugger.sendCommand('Emulation.setEmulatedMedia', {
    features: [{ name: 'prefers-reduced-motion', value: 'reduce' }]
  });
  await run("els.btnSettings.click(); document.querySelector('#tab-btn-accounts').dispatchEvent(new KeyboardEvent('keydown', { key: 'ArrowRight', bubbles: true }))");
  await check("document.activeElement.id === 'tab-btn-preferences'");
  await check('!els.checkAgModels.checked && !els.checkAgModels.getClientRects().length');
  await run("document.querySelector('[data-value=light]').click()");
  await waitFor("document.documentElement.dataset.theme === 'light'");
  win.setSize(240, 460);
  await waitFor('window.innerWidth === 240');
  await check("els.settingsBody.scrollWidth === els.settingsBody.clientWidth");
  await run("els.btnSettingsClose.click(); document.querySelector('.secondary-toggle').click()");
  await check("els.mainView.scrollWidth === els.mainView.clientWidth");
  await waitFor("document.getAnimations().length === 0");
  win.setSize(369, 536);
  await waitFor('window.innerWidth === 369');
  config.ui.accountLayout = { antigravity: 'stack', codex: 'grid' };
  providers[0].accountLabel = 'Studio.team1999';
  providers[2].plan = 'Plus';
  wc.send('config:updated', config);
  wc.send('quota:update', { providers, updatedAt: Date.now() });
  await waitFor("document.querySelector('.is-grid .provider-plan')?.textContent === 'Plus'");
  await check(`[...document.querySelectorAll('.account-ident')].every(row => {
    const plan = row.querySelector('.provider-plan');
    const edit = row.querySelector('.account-edit-btn');
    const before = plan.getBoundingClientRect();
    edit.focus();
    return plan.scrollWidth <= plan.clientWidth &&
      plan.getBoundingClientRect().right === before.right &&
      edit.getBoundingClientRect().left >= before.right + 3 &&
      edit.getBoundingClientRect().right <= row.getBoundingClientRect().right + 1;
  })`);
  await run("document.querySelector('.is-grid .account-edit-btn').click()");
  await check("document.activeElement.matches('.hud-inline-nick') && document.activeElement.parentElement.scrollWidth <= document.activeElement.parentElement.clientWidth");
  await run("document.activeElement.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))");
  await run("els.btnSettings.click(); document.querySelector('#tab-btn-accounts').click()");
  const toggleAntigravity = `document.querySelector('.provider-chip[aria-label="Antigravity"]').click()`;
  await run(toggleAntigravity);
  await waitFor("!document.querySelector('#check-ag-models')");
  await run(toggleAntigravity);
  await waitFor("els.checkAgModels.isConnected && !els.checkAgModels.checked");
  await run('els.checkAgModels.click()');
  await waitFor('state.config.ui.showAntigravityClaudeGpt === true');
  await run('els.btnSettingsClose.click()');
  wc.debugger.detach();
  wc.send('quota:update', { providers: [] });
  await waitFor("!els.emptyState.hidden && !els.providerList.childElementCount");
  win.destroy();
  console.log('Electron renderer smoke passed');
}

app.whenReady().then(smoke).then(() => app.exit(0), error => {
  console.error(error);
  app.exit(1);
});
