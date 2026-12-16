// Appended only in the temporary smoke-test checkout.
(async () => {
  const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
  async function waitForHeight(expected) {
    // Expanding past the compact breakpoint reveals the header and changes padding.
    const target = () => state.settingsOpen
      ? Math.min(Math.max(state.whatsNewOpen ? 260 : 480, measureDesiredWindowHeight()), screen.availHeight - 28)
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
    check(projected[0].remainingPct === null && projected[0].expiredWindow &&
      projected[0].resetAt === null && projected[1].remainingPct === 12 &&
      cached.sections[0].buckets[0].remainingPct === 0, 'cached usage stays measured');
    const offline = {...cached, accountKey:'offline', providerType:'antigravity', isActiveAccount:false};
    const estimate = (sub, now) => projectQuota({...offline, subscription:sub}, now).sections[0].buckets[0];
    check(estimate(null, 999).remainingPct === 0 && estimate(null, 1000).remainingPct === null, 'expired window is not current usage');
    check(!estimate({status:'expired'}, 1000).estimatedReset, 'expired subscription');
    check(!estimate({endsAt:new Date(1000).toISOString()}, 1001).estimatedReset, 'elapsed subscription');
    const weekly = buildSectionBuckets({buckets:[
      {id:'gemini-weekly', label:'Weekly', pendingSync:true},
      {id:'codex-5h', label:'5h', remainingPct:0, usedPct:100, blockedBy:'Limit reached'},
      {id:'copilot-chat', label:'Chat', remainingPct:96.9, usedPct:3.1, detail:'193 / 200 left'}
    ]}, 'remaining', false, 1000);
    const weeklyRow = weekly.querySelector('[data-bucket-id="gemini-weekly"]');
    const pendingBar = weeklyRow?.querySelector('.meter-track.is-pending');
    const pendingPct = weeklyRow?.querySelector('.bucket-pct.is-pending');
    check(
      weeklyRow && !weeklyRow.querySelector('.weekly-hint') && !weeklyRow.querySelector('.bucket-detail') &&
      pendingPct?.textContent === 'N/A' && pendingBar?.tabIndex === 0 &&
      pendingBar.dataset.tip === 'No weekly data from Google' &&
      pendingBar.dataset.hint === 'Sign in to Antigravity and refresh.' &&
      pendingPct.dataset.tip === 'No weekly data from Google',
      'weekly hover help'
    );
    check(
      weekly.querySelector('[data-bucket-id="codex-5h"] .bucket-detail')?.textContent === 'Limit reached' &&
      weekly.querySelector('[data-bucket-id="copilot-chat"] .bucket-detail')?.textContent === '193 / 200 left',
      'unrelated bucket details preserved'
    );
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
        check(!availBox.hidden, 'available accounts discovered automatically');
        rescanBtn.click();
        for (let t = 0; state.rescanning && t < 50; t++) await sleep(25);
        await sleep(80);
        check(!availBox.hidden && availBox.querySelector('.btn-add-account')?.offsetWidth > 0, 'available accounts revealed after scan');
        check(document.getElementById('rescan-status').textContent.includes('1 account found'), 'rescan inline status');
        check(availBox.querySelectorAll('.avail-row').length === 1, 'available account row');
        const email = availBox.querySelector('.acct-email-blur');
        check(email && getComputedStyle(email).filter.startsWith('blur('), 'available email blurred by default');
        email.click();
        await sleep(200);
        check(getComputedStyle(email).filter === 'none' && email.textContent.includes('@'), 'email revealed on click');
        email.click();
        await sleep(200);
        check(getComputedStyle(email).filter.startsWith('blur('), 'email blurred again');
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
        check(!document.getElementById('release-copy'), 'legacy inline release dropdown removed');
        const notes = document.getElementById('release-notes');
        notes.click();
        await waitForHeight();
        check(state.whatsNewOpen && els.settingsView.hidden && !els.whatsNewView.hidden, 'dedicated whats new page opens');
        check(document.activeElement === els.btnWhatsNewBack, 'whats new focus lands on back button');
        check(els.whatsNewBody.scrollWidth <= els.whatsNewBody.clientWidth + 1, 'whats new horizontal overflow');
        check(document.querySelectorAll('#version-history h3').length >= 3, 'older releases listed');
        els.whatsNewBody.scrollTop = els.whatsNewBody.scrollHeight;
        check(els.whatsNewBody.scrollTop > 0, 'release history scrolls');
        els.whatsNewBody.scrollTop = 0;
        const [currentVersion, currentNotes] = RELEASE_HISTORY[0];
        check(els.whatsNewVersion.textContent === 'v' + currentVersion, 'current release version');
        const renderedNotes = els.whatsNewList.querySelectorAll('[data-whats-new-kind]');
        check(currentNotes.length > 0 && renderedNotes.length === currentNotes.length, 'current release item count');
        currentNotes.forEach(({ kind, title }, index) => {
          const item = renderedNotes[index];
          check(item.dataset.whatsNewKind === kind, 'current release category ' + kind);
          check(item.querySelector('.whats-new-item-title').textContent === title, 'current release title ' + title);
        });
        for (const icon of els.whatsNewView.querySelectorAll('.glyph use')) {
          if (icon.closest('[hidden]')) continue;
          check(icon.getBBox().width > 0, 'missing whats new icon ' + icon.getAttribute('href'));
        }
        const savedUpdater = state.updater;
        state.updater = {
          ...savedUpdater,
          status: 'available',
          latestVersion: '1.6.3',
          canAutoUpdate: true,
          releaseUrl: 'https://github.com/Bil8l/usage-watch/releases/tag/v1.6.3',
          releaseNotes: '## v1.6.3\n\n### Features\n- **In-app What\'s New:** Browse curated highlights.\n\n### Fixes\n- **Antigravity quotas:** Fixed missing weekly quota syncing.\n\n### Improvements\n- Removed the Cached label from account cards.\n- Moved missing weekly data hint to hover on the empty bar.\n- Small spacing tweak in Settings.\n\n## Updates\nUse Settings -> About -> Check.'
        };
        renderUpdaterUi();
        await waitForHeight();
        check(els.whatsNewVersion.textContent === 'v1.6.3', 'upcoming release version');
        check(!els.btnWhatsNewUpdate.hidden && els.btnWhatsNewUpdate.textContent === (isMacPlatform() ? 'Update' : 'Update & restart'), 'upcoming update cta');
        check(!els.whatsNewList.textContent.includes('Use Settings'), 'boilerplate updates section stripped');
        check(els.whatsNewList.querySelectorAll('[data-whats-new-kind="feature"]').length === 1, 'parsed feature section');
        check(els.whatsNewList.querySelectorAll('[data-whats-new-kind="fix"]').length === 1, 'parsed fix section');
        check(els.whatsNewList.querySelectorAll('[data-whats-new-kind="improvement"]').length === 1, 'parsed minor tweaks rolled into overall improvements');
        state.updater = savedUpdater;
        renderUpdaterUi();
        await waitForHeight();
        document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
        await waitForHeight();
        check(!state.whatsNewOpen && !els.settingsView.hidden && els.whatsNewView.hidden, 'escape closes whats new back to about');
        check(document.activeElement === notes, 'focus returns to whats new trigger');
        notes.click();
        await waitForHeight();
        els.btnWhatsNewBack.click();
        await waitForHeight();
        check(!state.whatsNewOpen && state.settingsOpen && state.activeSettingsTab === 'about' && !els.settingsView.hidden && els.whatsNewView.hidden, 'back button returns to about');
        notes.click();
        await waitForHeight();
        els.btnWhatsNewClose.click();
        await waitForHeight();
        check(!state.whatsNewOpen && state.settingsOpen && state.activeSettingsTab === 'about' && !els.settingsView.hidden && els.whatsNewView.hidden, 'close button returns to about');
        check(document.activeElement === notes, 'close button returns focus to whats new trigger');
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
    // Verify Cached badge removal (single & multi-account) and hover tooltip on empty Weekly bar.
    setSettingsOpen(false);
    await sleep(60);
    state.snapshot = {
      updatedAt: Date.now(),
      providers: [
        {
          id: 'antigravity:a1', providerType: 'antigravity', accountKey: 'a1', accountLabel: 'alpha',
          name: 'Antigravity', plan: 'Pro', status: 'live', isActiveAccount: true,
          subscription: { status: 'canceling', willRenew: false, endsAt: '2027-01-13T00:00:00Z' },
          sections: [{ id: 'gemini', buckets: [
            { id: 'gemini-5h', label: '5h', remainingPct: 74.5, usedPct: 25.5 },
            { id: 'gemini-weekly', label: 'Weekly', remainingPct: 21.7, usedPct: 78.3 }
          ]}]
        },
        {
          id: 'antigravity:a2', providerType: 'antigravity', accountKey: 'a2', accountLabel: 'beta',
          name: 'Antigravity', plan: 'Pro', status: 'cached', isActiveAccount: false,
          subscription: { status: 'canceling', willRenew: false, endsAt: '2027-01-15T00:00:00Z' },
          sections: [{ id: 'gemini', buckets: [
            { id: 'gemini-5h', label: '5h', remainingPct: 100, usedPct: 0 },
            { id: 'gemini-weekly', label: 'Weekly', remainingPct: null, usedPct: null, pendingSync: true }
          ]}]
        },
        {
          id: 'codex', providerType: 'codex', accountKey: 'c1', accountLabel: 'solo',
          name: 'ChatGPT / Codex', plan: 'Plus', status: 'cached', isActiveAccount: true,
          sections: [{ id: 'usage', buckets: [{ id: '5h', label: '5h', remainingPct: 50, usedPct: 50 }] }]
        },
        {
          id: 'cursor', providerType: 'cursor', accountKey: 'u1', accountLabel: 'err',
          name: 'Cursor', plan: 'Pro', status: 'error', isActiveAccount: true,
          sections: [{ id: 'usage', buckets: [{ id: 'monthly', label: 'Monthly', remainingPct: 40, usedPct: 60 }] }]
        }
      ],
      accounts: []
    };
    state.config.ui.accountLayout = { antigravity: 'stack' };
    renderProviders();
    // Native resize events dismiss tooltips. Hover only after auto-fit settles.
    await waitForHeight(measureDesiredWindowHeight());
    check(!els.providerList.textContent.includes('Cached'), 'cached badge removed');
    check(els.providerList.querySelector('[data-provider-id="cursor"] .provider-status')?.textContent === 'Offline', 'error status retained');
    check(!els.providerList.textContent.includes('No weekly data from Google'), 'weekly warning not inline');
    const livePendingBar = els.providerList.querySelector('[data-account-card-id="antigravity:a2"] .meter-track.is-pending');
    check(livePendingBar && livePendingBar.tabIndex === 0, 'rendered pending weekly bar');
    const tipEl = document.getElementById('control-tip');
    // GTK can finish its final resize after the WebView first reports the target
    // height. A resize cancels hover, so re-enter only if the viewport moved.
    let resized = false;
    const noteResize = () => { resized = true; };
    window.addEventListener('resize', noteResize);
    try {
      for (let attempt = 0; attempt < 3; attempt++) {
        resized = false;
        livePendingBar.dispatchEvent(new PointerEvent('pointerover', { bubbles: true }));
        for (let i = 0; tipEl.hidden && !resized && i < 40; i++) await sleep(25);
        await sleep(150);
        if (!resized || !tipEl.hidden) break;
        await waitForHeight(measureDesiredWindowHeight());
      }
    } finally {
      window.removeEventListener('resize', noteResize);
    }
    const tipRect = tipEl.getBoundingClientRect();
    check(
      !tipEl.hidden &&
      tipEl.textContent.includes('No weekly data from Google') &&
      tipEl.textContent.includes('Sign in to Antigravity and refresh.') &&
      tipRect.left >= 0 && tipRect.right <= innerWidth + 1 &&
      tipRect.top >= 0 && tipRect.bottom <= innerHeight + 1,
      'pending weekly tooltip ' + JSON.stringify({
        hidden: tipEl.hidden, text: tipEl.textContent, resized, connected: livePendingBar.isConnected,
        rect: [tipRect.left, tipRect.top, tipRect.right, tipRect.bottom], viewport: [innerWidth, innerHeight]
      })
    );
    livePendingBar.dispatchEvent(new PointerEvent('pointerout', { bubbles: true, relatedTarget: document.body }));
    await sleep(40);
    check(tipEl.hidden, 'pending weekly hover tooltip hides on pointerout');
    // Verify macOS unsigned DMG update + Privacy & Security inline guidance (and hidden on non-Mac / signed builds).
    const savedPlat = state.platform;
    const savedUpd = state.updater;
    const macDmgUpdater = {
      currentVersion: '1.6.2',
      status: 'available',
      latestVersion: '1.6.3',
      canAutoUpdate: false,
      assetKind: 'dmg',
      assetName: 'UsageWatch-macOS.dmg',
      releaseUrl: 'https://github.com/Bil8l/usage-watch/releases/tag/v1.6.3',
      releaseNotes: '## v1.6.3\n\n### Features\n- **In-app What\'s New:** Curated highlights with icons.\n\n### Fixes\n- **macOS updates:** Cleaner DMG update guidance.\n\n### Improvements\n- Removed Cached badge and refined spacing.'
    };
    state.platform = 'win32';
    state.updater = macDmgUpdater;
    state.macDmgRequestedVersion = '1.6.3';
    renderUpdaterUi();
    check(els.aboutMacDmgGuide.hidden && els.whatsNewMacDmgGuide.hidden, 'mac dmg guide hidden on windows');
    state.platform = 'darwin';
    state.macDmgRequestedVersion = null;
    state.updater = { ...macDmgUpdater, canAutoUpdate: true };
    renderUpdaterUi();
    check(els.aboutMacDmgGuide.hidden && els.whatsNewMacDmgGuide.hidden, 'mac dmg guide hidden on signed builds');
    state.updater = {...macDmgUpdater, status:'error', canAutoUpdate:true, assetKind:'macos-app-zip',
      error:'macOS could not verify the update.'};
    renderUpdaterUi();
    check(!els.updateBanner.hidden && els.btnUpdateAction.textContent === 'Download', 'failed mac install offers DMG');
    check(!els.btnSettingsUpdate.hidden && els.btnSettingsUpdate.textContent === 'Download', 'manual fallback in About');
    state.updater = macDmgUpdater;
    renderUpdaterUi();
    const macPill = document.getElementById('release-pill');
    const macPillBtn = document.getElementById('pill-update');
    check(!macPill.hidden && macPillBtn.textContent === 'Update · v1.6.3', 'mac update pill before click');
    check(els.aboutMacDmgGuide.hidden && els.whatsNewMacDmgGuide.hidden, 'mac dmg guide hidden before click');
    macPillBtn.click();
    await sleep(120);
    check(state.settingsOpen && state.activeSettingsTab === 'about', 'mac pill click opens about');
    check(!els.aboutMacDmgGuide.hidden && els.btnSettingsUpdate.hidden, 'mac dmg guide revealed in about');
    check(els.updaterSettingsMsg.textContent === 'Replace in Applications', 'mac about status updated');
    check(els.settingsBody.scrollWidth <= els.settingsBody.clientWidth + 1, 'mac about no horizontal overflow');
    openWhatsNew();
    await sleep(120);
    check(!els.whatsNewMacDmgGuide.hidden && els.btnWhatsNewUpdate.hidden, 'mac dmg guide revealed in whats new');
    for (const icon of els.whatsNewMacDmgGuide.querySelectorAll('.glyph use')) {
      check(icon.getBBox().width > 0, 'missing mac dmg icon ' + icon.getAttribute('href'));
    }
    check(els.whatsNewStatus.textContent === 'Replace in Applications', 'mac whats new status updated');
    check(els.whatsNewBody.scrollWidth <= els.whatsNewBody.clientWidth + 1, 'mac whats new no horizontal overflow');
    els.btnWhatsNewClose.click();
    await sleep(80);
    check(!state.whatsNewOpen && state.settingsOpen && state.activeSettingsTab === 'about', 'mac whats new close stays in about');
    state.platform = savedPlat;
    state.updater = savedUpd;
    state.macDmgRequestedVersion = null;
    renderUpdaterUi();
    report(true, [window.usageWatch.platform, innerWidth, start, expanded, innerHeight]);
  } catch (e) {
    report(false, String(e));
  }
})();
