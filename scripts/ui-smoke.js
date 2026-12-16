// Appended only in the temporary smoke-test checkout.
(async () => {
  const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
  async function waitForHeight(expected) {
    // Expanding past the compact breakpoint reveals the header and changes padding.
    const target = () => state.settingsOpen
      ? Math.min(Math.max(480, measureDesiredWindowHeight()), screen.availHeight - 28)
      : expected;
    for (let i = 0; i < 60; ++i) {
      if (Math.abs(innerHeight - target()) <= 2) {
        await sleep(150);
        if (Math.abs(innerHeight - target()) <= 2) return;
      }
      await sleep(75);
    }
    throw new Error('window height ' + innerHeight + ', expected ' + target());
  }
  async function capture(name) {
    if (window.usageWatch.platform !== 'darwin') return;
    window.webkit.messageHandlers.usageWatch.postMessage(JSON.stringify({
      type: 'invoke', id: 90002, channel: 'test:capture', args: name
    }));
    await sleep(500);
  }
  function report(passed, detail) {
    const message = { type: 'invoke', id: 90001, channel: 'test:result', args: { passed, detail } };
    if (window.chrome?.webview) window.chrome.webview.postMessage(message);
    else window.webkit.messageHandlers.usageWatch.postMessage(JSON.stringify(message));
  }
  const check = (ok, detail) => { if (!ok) throw new Error(detail); };
  try {
    for (let i = 0; i < 150 && !state.config; i++) await sleep(100);
    check(state.config && state.snapshot, 'native state bridge');
    const cached = {status:'cached', sections:[{buckets:[
      {remainingPct:0, usedPct:100, resetAt:1000, blockedBy:'Limit reached'},
      {remainingPct:12, resetAt:9000}
    ]}]};
    const projected = projectQuota(cached, 1000).sections[0].buckets;
    check(projected[0].remainingPct === 100 && projected[0].usedPct === 0 &&
      !projected[0].blockedBy && projected[1].remainingPct === 12 &&
      cached.sections[0].buckets[0].remainingPct === 0, 'independent estimated reset');
    const offline = {...cached, accountKey:'offline', providerType:'antigravity', isActiveAccount:false};
    const estimate = (sub, now) => projectQuota({...offline, subscription:sub}, now).sections[0].buckets[0];
    check(estimate(null, 999).remainingPct === 0 && estimate(null, 1000).estimatedReset, 'signed-out reset');
    check(!estimate({status:'expired'}, 1000).estimatedReset, 'expired subscription');
    check(!estimate({endsAt:new Date(1000).toISOString()}, 1001).estimatedReset, 'elapsed subscription');
    const weekly = buildSectionBuckets({buckets:[{id:'gemini-weekly', label:'Weekly', pendingSync:true}]}, 'remaining', false, 1000);
    check(weekly.querySelector('.weekly-hint') && weekly.textContent.includes('N/A'), 'weekly help');
    nextReset = Infinity;
    await document.fonts.ready;
    await waitForHeight(measureDesiredWindowHeight());
    const start = innerHeight;
    check(start < 300, 'compact widget height ' + start);
    check(document.querySelector('.brand-fills').getBBox().width > 0, 'brand logo');
    for (const name of Object.values(providerMarks)) {
      const image = new Image();
      image.src = 'media/' + name + '.svg';
      await image.decode();
      check(image.naturalWidth > 0, 'provider logo ' + name);
    }
    for (const icon of document.querySelectorAll('.topbar-actions .glyph use')) {
      // WebKit returns an empty bounding box for a single horizontal stroke.
      if (icon.getAttribute('href').endsWith('#minus')) continue;
      check(icon.getBBox().width > 0, 'missing ' + icon.getAttribute('href'));
    }
    els.btnSettings.click();
    await waitForHeight();
    check(!els.btnSettingsClose.hasAttribute('data-tip'), 'close button obscures tabs');
    const expanded = innerHeight;
    check(expanded >= 375 && els.settingsHeader.offsetHeight, 'settings height ' + expanded);
    for (const tab of els.settingsTabs.querySelectorAll('button')) {
      check(tab.scrollWidth <= tab.clientWidth + 1, 'tab width ' + tab.textContent);
      tab.click();
      await sleep(250);
      check(tab.getAttribute('aria-selected') === 'true', tab.textContent);
      check(document.getElementById('tab-pane-' + tab.dataset.settingsTab).offsetHeight, 'hidden tab');
      check(els.settingsBody.clientHeight > 230, 'clipped controls');
      check(els.settingsBody.scrollWidth <= els.settingsBody.clientWidth + 1, 'horizontal overflow ' + tab.textContent);
      await capture(tab.dataset.settingsTab);
      if (tab.dataset.settingsTab === 'accounts') {
        const rescanBtn = document.getElementById('btn-account-rescan');
        const availBox = document.getElementById('available-accounts');
        check(rescanBtn && rescanBtn.offsetWidth > 0, 'accounts rescan button');
        check(availBox.hidden, 'available accounts hidden before scan');
        rescanBtn.click();
        for (let t = 0; state.rescanning && t < 50; t++) await sleep(25);
        await sleep(80);
        check(!availBox.hidden && availBox.open, 'available accounts revealed after scan');
        check(document.getElementById('rescan-status').textContent.includes('1 account found'), 'rescan inline status');
        check(availBox.querySelectorAll('.avail-row').length === 1, 'available account row');
        check(availBox.querySelector('.acct-email-blur'), 'available account privacy masking');
        // Second rescan must never duplicate rows.
        rescanBtn.click();
        for (let t = 0; state.rescanning && t < 50; t++) await sleep(25);
        await sleep(80);
        check(availBox.querySelectorAll('.avail-row').length === 1, 'rescan deduplication');
        // Clear mock available state before proceeding to height checks.
        state.availableAccounts = [];
        renderAvailableAccounts();
        showRescanStatus('');
      }
      if (tab.dataset.settingsTab === 'about') {
        check(els.checkUpdates.closest('#tab-pane-about'), 'update preferences in About');
        const notes = document.getElementById('release-notes');
        notes.click();
        check(!document.getElementById('release-copy').hidden, 'inline release notes');
        notes.click();
        for (const id of ['guide','privacy','issues']) {
          document.getElementById('btn-' + id).click();
          check(document.getElementById('help').open, 'help dialog ' + id);
          document.getElementById('close-help').click();
        }
        const support = document.getElementById('support-row');
        const expected = (await window.usageWatch.getState()).supportUrl;
        check(support.hidden === !expected, 'support button visibility');
        if (expected) {
          check(expected.startsWith('https://') && document.getElementById('btn-support').offsetWidth > 0, 'support link');
        }
        const analytics = document.getElementById('check-analytics');
        check(analytics.checked && analytics.offsetWidth > 0, 'analytics default');
        for (const expected of [false, true]) {
          analytics.click();
          for (let t = 0; analytics.disabled && t < 50; t++) await sleep(25);
          check(!analytics.disabled && analytics.checked === expected && analyticsEnabled === expected, 'analytics consent');
        }
      }
    }
    els.btnSettings.click();
    await waitForHeight(start);
    check(!els.mainView.hidden && Math.abs(innerHeight - start) <= 2, 'restore ' + start + ' -> ' + innerHeight);
    // The first real accounts must fit even with ongoing auto-fit switched off.
    const autoFit = state.config.ui.autoFit;
    state.config.ui.autoFit = false;
    await window.usageWatch.refresh();
    await sleep(250);
    await waitForHeight(measureDesiredWindowHeight());
    check(els.providerList.querySelectorAll('.bucket-row').length === 2, 'quota event');
    check(els.providerList.textContent.includes('63%'), 'remaining percentage');
    check(els.mainView.scrollHeight <= els.mainView.clientHeight + 2, 'clipped usage rows');
    state.config.ui.autoFit = autoFit;
    const compact = innerHeight;
    await capture('widget');
    const mac = window.usageWatch.platform === 'darwin';
    document.dispatchEvent(new KeyboardEvent('keydown', { key: ',', metaKey: mac, ctrlKey: !mac }));
    await waitForHeight();
    check(innerHeight >= 375, 'reopen settings');
    document.getElementById('btn-settings-close').click();
    await waitForHeight(compact);
    check(Math.abs(innerHeight - compact) <= 2, 'restore compact view ' + compact + ' -> ' + innerHeight);
    // Verify empty-state recovery when all accounts are removed, plus Rescan -> Add restoration.
    state.snapshot = { providers: [], accounts: [], removedAccounts: [{ providerType: 'codex', accountKey: 'acct-demo' }] };
    renderProviders();
    check(!els.emptyState.hidden && els.emptyState.querySelector('.state-title').textContent === 'No visible accounts', 'empty state removed recovery');
    check(els.btnEmptyRetry.textContent === 'Rescan', 'empty state rescan cta');
    els.btnEmptyRetry.click();
    for (let t = 0; state.rescanning && t < 50; t++) await sleep(25);
    await sleep(80);
    check(state.settingsOpen && state.activeSettingsTab === 'accounts', 'empty rescan opens accounts');
    const addBtn = document.querySelector('#available-accounts-list .btn-add-account');
    check(addBtn && !document.getElementById('available-accounts').hidden, 'available account add button');
    addBtn.click();
    for (let t = 0; state.addingAccountKey && t < 50; t++) await sleep(25);
    await sleep(120);
    check(document.getElementById('available-accounts').hidden, 'available accounts collapses after add');
    check(state.snapshot.providers.some(p => p.accountKey === 'acct-demo'), 'account restored to snapshot');
    report(true, [window.usageWatch.platform, innerWidth, start, expanded, innerHeight]);
  } catch (e) {
    report(false, String(e));
  }
})();
