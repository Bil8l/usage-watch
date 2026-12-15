// Appended only in the temporary smoke-test checkout.
(async () => {
  const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
  async function waitForHeight(expected) {
    if (state.settingsOpen) expected = Math.min(expected, screen.availHeight - 28);
    for (let i = 0; i < 60; ++i) {
      if (Math.abs(innerHeight - expected) <= 2) {
        await sleep(150);
        if (Math.abs(innerHeight - expected) <= 2) return;
      }
      await sleep(75);
    }
    throw new Error('window height ' + innerHeight + ', expected ' + expected);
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
    await waitForHeight(Math.max(480, measureDesiredWindowHeight()));
    const expanded = innerHeight;
    check(expanded >= 375 && els.settingsHeader.offsetHeight, 'settings height ' + expanded);
    for (const tab of els.settingsTabs.querySelectorAll('button')) {
      check(tab.querySelector('use').getBBox().width > 0, 'tab icon ' + tab.textContent);
      tab.click();
      await sleep(250);
      check(tab.getAttribute('aria-selected') === 'true', tab.textContent);
      check(document.getElementById('tab-pane-' + tab.dataset.settingsTab).offsetHeight, 'hidden tab');
      check(els.settingsBody.clientHeight > 230, 'clipped controls');
      check(els.settingsBody.scrollWidth <= els.settingsBody.clientWidth + 1, 'horizontal overflow ' + tab.textContent);
      await capture(tab.dataset.settingsTab);
      if (tab.dataset.settingsTab === 'preferences') {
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
        check(!analytics.checked && analytics.offsetWidth > 0, 'analytics default');
        for (const expected of [true, false]) {
          analytics.click();
          for (let t = 0; analytics.disabled && t < 50; t++) await sleep(25);
          check(!analytics.disabled && analytics.checked === expected && analyticsEnabled === expected, 'analytics consent');
        }
        const details = document.getElementById('diagnostics');
        const closedHeight = Math.max(480, measureDesiredWindowHeight());
        await waitForHeight(closedHeight);
        details.open = true;
        const openedHeight = Math.max(480, measureDesiredWindowHeight());
        check(openedHeight > closedHeight, 'diagnostics changed content height');
        await waitForHeight(openedHeight);
        if (openedHeight > innerHeight + 2) {
          els.settingsBody.scrollTop = els.settingsBody.scrollHeight;
          check(els.settingsBody.scrollTop > 0, 'oversized settings remain scrollable');
          els.settingsBody.scrollTop = 0;
        }
        const lines = document.getElementById('diagnostic-preview').value.split('\n');
        check(lines.length === 4 && /^Usage Watch \d+\.\d+\.\d+$/.test(lines[0]), 'app version');
        check(/^(Windows|macOS|Linux) (x86_64|aarch64)$/.test(lines[1]), 'platform');
        check(lines[2] === 'Install: Portable' && /^(Edge [\d.]+|WebKit [\d.]+|Engine unavailable)$/.test(lines[3]), 'diagnostic allowlist');
        check(els.settingsBody.scrollWidth <= els.settingsBody.clientWidth + 1, 'diagnostic overflow');
        details.open = false;
        await waitForHeight(closedHeight);
      }
    }
    els.btnSettings.click();
    await waitForHeight(start);
    check(!els.mainView.hidden && Math.abs(innerHeight - start) <= 2, 'restore ' + start + ' -> ' + innerHeight);
    await window.usageWatch.refresh();
    await sleep(250);
    await waitForHeight(measureDesiredWindowHeight());
    check(els.providerList.querySelectorAll('.bucket-row').length === 2, 'quota event');
    check(els.providerList.textContent.includes('63%'), 'remaining percentage');
    check(els.mainView.scrollHeight <= els.mainView.clientHeight + 2, 'clipped usage rows');
    const compact = innerHeight;
    await capture('widget');
    const mac = window.usageWatch.platform === 'darwin';
    document.dispatchEvent(new KeyboardEvent('keydown', { key: ',', metaKey: mac, ctrlKey: !mac }));
    await waitForHeight(480);
    check(innerHeight >= 375, 'reopen settings');
    document.getElementById('btn-settings-close').click();
    await waitForHeight(compact);
    check(Math.abs(innerHeight - compact) <= 2, 'restore compact view ' + compact + ' -> ' + innerHeight);
    report(true, [window.usageWatch.platform, innerWidth, start, expanded, innerHeight]);
  } catch (e) {
    report(false, String(e));
  }
})();
