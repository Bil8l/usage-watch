// Appended only in the temporary smoke-test checkout.
(async () => {
  const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));
  async function waitForHeight(expected) {
    const caller = new Error().stack;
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
    throw new Error('window height ' + innerHeight + ', expected ' + target() + ' on ' + state.activeSettingsTab + ' ' + caller);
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
    const intro = document.getElementById('update-intro');
    const introKey = 'uw-intro:' + state.updater.currentVersion;
    try { localStorage.removeItem(introKey); } catch {}
    showUpdateIntro();
    check(intro.open && intro.querySelector('canvas').width === 20, 'release greeting opens');
    check(intro.querySelectorAll('.intro-account').length === 4, 'sample accounts');
    intro.querySelectorAll('.intro-nav button')[4].click();
    check(intro.classList.contains('intro-mini') && intro.querySelector('.intro-week').offsetWidth > 0, 'mini view preview');
    intro.querySelector('.intro-close').click();
    await sleep(100);
    showUpdateIntro();
    check(!intro.open, 'release greeting stays dismissed');
    const cached = {status:'cached', sections:[{buckets:[
      {remainingPct:0, usedPct:100, resetAt:1000, blockedBy:'Limit reached'},
      {remainingPct:12, resetAt:9000}
    ]}]};
    const projected = projectQuota(cached, 1000).sections[0].buckets;
    check(projected[0].remainingPct === 100 && projected[0].estimatedReset &&
      projected[0].resetAt === null && projected[1].remainingPct === 12 &&
      cached.sections[0].buckets[0].remainingPct === 0, 'cached usage stays measured');
    const offline = {...cached, accountKey:'offline', providerType:'antigravity', isActiveAccount:false};
    const estimate = (sub, now) => projectQuota({...offline, subscription:sub}, now).sections[0].buckets[0];
    check(estimate(null, 999).remainingPct === 0 && estimate(null, 1000).remainingPct === 100, 'offline refill');
    check(!estimate({status:'expired'}, 1000).estimatedReset, 'expired subscription');
    check(!estimate({endsAt:new Date(1000).toISOString()}, 1001).estimatedReset, 'elapsed subscription');
    check(formatCountdown(203040000, 0) === '2d 8h' &&
      formatCountdown(86400000, 0) === '1d' &&
      formatCountdown(82800000, 0) === '23h 00m', 'weekly countdown and final day');
    check(formatCountdown(18001000, 1000) === '5h 00m' &&
      formatCountdown(18001000, 61000) === '4h 59m', 'five hour timer advances');
    const saved = buildSectionBuckets({buckets:[{id:'gemini-5h', label:'5h', pendingSync:true,
      remainingPct:51, lastVerifiedAt:1000, resetAt:18001000}]}, 'remaining', false, 2000);
    check(saved.querySelector('.bucket-reset').textContent === '5h 00m', 'saved timer visible');
    celebrateRefill([{provider:'codex', key:'b', label:'Andy', window:'5h'}]);
    // WKWebView can still be hidden while the native window opens.
    if (document.hidden) {
      check(refillQueue.length === 1 && !refillFooter, 'hidden window queues the reset');
      showRefillTicket(refillQueue.shift());
    }
    const gift = document.querySelector('.refill-gift');
    check(gift && !refillQueue.length, 'reset ticket rendered once');
    check(gift.querySelector('.provider-logo') && gift.textContent === '5h reset100%' && gift.querySelector('strong')?.textContent === '100%', 'private refill ticket');
    check(gift.closest('.refill-footer') === els.shell.lastElementChild && !els.providerList.contains(gift), 'ticket has a separate footer');
    closeRefill();
    showRefillTicket({provider:'codex', account:'Demo', window:'5h', unlocked:true});
    const unlock = document.querySelector('.refill-gift.unlocked');
    check(unlock && unlock.textContent.includes('Ready again!'), 'confirmed unlock celebration');
    closeRefill();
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
    const checker = document.getElementById('btn-resets');
    const publishResets = status => window.__uwReceive({
      type: 'event', channel: 'reset:index', data: { checkedAt: Date.now(), feed: {
        codex: { status, next: new Date(Date.now()+3720000).toISOString() },
        claude: { status: 'overdue' },
        antigravity: { status: 'none', last: { day: '2026-12-21', type: 'banked' } }
      } }
    });
    publishResets('announced');
    check(checker.classList.contains('has-announcement') && checker.classList.contains('has-timer'), 'announcement and timer pill while closed');
    check(!document.getElementById('reset-btn-timer').hidden && document.getElementById('reset-btn-timer').textContent.includes('1h'), 'topbar live countdown pill');
    checker.click();
    const resets = document.getElementById('reset-rows').textContent;
    check(resets.includes('In 1h') && resets.includes('Awaiting confirmation') && resets.includes('Banked'), 'reset statuses');
    check(Boolean(document.querySelector('#reset-rows .reset-row-ring') && document.querySelector('#reset-rows .reset-progress-fill')), 'countdown ring and progress bar rendered');
    const panelHeight = document.getElementById('reset-checker').offsetHeight;
    check(panelHeight > 0 && Math.abs(measureDesiredWindowHeight() - start - panelHeight) <= 2, 'reset panel included in auto-fit');
    await waitForHeight(start + panelHeight);
    window.__uwReceive({
      type: 'event', channel: 'reset:index', data: { checkedAt: Date.now() + 1, feed: {
        codex: { status: 'none', claim: { until: new Date(Date.now() + 7200000).toISOString() } },
        claude: { status: 'none', last: { day: '2026-12-21', type: 'banked' } },
        antigravity: { status: 'none', last: { at: new Date(Date.now() - 120000).toISOString(), day: '2026-12-28', type: 'automatic' } }
      } }
    });
    const freshResets = document.getElementById('reset-rows').textContent;
    check(checker.classList.contains('has-announcement') && freshResets.includes('Claim ·') && freshResets.includes('New · 2m ago'), 'recent and claimable resets highlight');
    document.querySelectorAll('#reset-rows .reset-dismiss').forEach(btn => btn.click());
    check(!checker.classList.contains('has-announcement') && !checker.classList.contains('has-timer') && !document.getElementById('reset-rows').textContent.includes('New ·'), 'dismissing resets clears highlight, timer pill, and dot');
    checker.click();
    window.__uwReceive({
      type: 'event', channel: 'reset:index', data: { checkedAt: Date.now() + 2, feed: {
        codex: { status: 'none' },
        claude: { status: 'overdue' },
        antigravity: { status: 'none', last: { day: '2026-12-21', type: 'banked' } }
      } }
    });
    check(!checker.classList.contains('has-announcement'), 'announcement cleared');
    await waitForHeight(start);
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
    const mascotStage = document.getElementById('mascot-stage');
    const mascotCanvas = mascotStage?.querySelector('.mascot-canvas');
    const mascotHit = mascotStage?.querySelector('.mascot-hit');
    check(window.UsageWatchMascot && mascotStage && !mascotStage.hidden && mascotCanvas?.width === 40 && mascotCanvas?.height === 40, 'mascot rendered on main view');
    mascotHit?.click();
    check(!mascotStage.querySelector('.mascot-bubble')?.hidden, 'mascot responds to poke');
    window.__uwReceive({ type: 'event', channel: 'quota:alert', data: { message: '8% left · 5h', threshold: 10 } });
    check(mascotStage.querySelector('.mascot-bubble')?.textContent === 'low quota!', 'mascot reacts to quota alert');
    check(Math.abs(measureDesiredWindowHeight() - start) <= 2, 'mascot does not alter auto-fit height');
    els.btnSettings.click();
    await waitForHeight();
    check(mascotStage.hidden, 'mascot hides while settings open');
    check(els.checkMascot?.checked === true, 'mascot enabled by default in preferences');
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
      if (tab.dataset.settingsTab === 'preferences') {
        check(els.mascotOptions && !els.mascotOptions.hidden, 'mascot subpanel visible when enabled');
        check(els.selectMascotChar?.value === 'pip', 'default mascot character pip');
        check(els.selectMascotPalette?.value === 'chameleon', 'default mascot palette chameleon');
        check(document.querySelector('.seg-btn[data-setting="mascotEnergy"][data-value="lively"]')?.classList.contains('is-selected'), 'default mascot energy lively');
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
          latestVersion: '1.6.10',
          canAutoUpdate: true,
          releaseUrl: 'https://github.com/Bil8l/usage-watch/releases/tag/v1.6.10',
          releaseNotes: '## v1.6.10\n\n### Features\n- **In-app What\'s New:** Browse curated highlights.\n\n### Fixes\n- **Antigravity quotas:** Fixed missing weekly quota syncing.\n\n### Improvements\n- Removed the Cached label from account cards.\n- Moved missing weekly data hint to hover on the empty bar.\n- Small spacing tweak in Settings.\n\n## Updates\nUse Settings -> About -> Check.'
        };
        renderUpdaterUi();
        await waitForHeight();
        check(els.whatsNewVersion.textContent === 'v1.6.10', 'upcoming release version');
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
    const miniToggle = document.getElementById('btn-mini');
    const normalWidth = innerWidth;
    const samples = state.snapshot.providers;
    state.snapshot.providers = [...samples, ...['extra1', 'extra2'].map(id => ({
      ...samples[0], id, accountKey: id, accountLabel: 'long.account.name.' + id
    }))];
    renderProviders();
    miniToggle.click();
    await sleep(450);
    await waitForHeight(measureDesiredWindowHeight());
    check(!mascotStage.hidden && mascotStage.classList.contains('is-mini') && mascotCanvas.width === 20, 'mascot shrinks to ultra-tiny 1x in mini view');
    const miniRows = [...els.providerList.querySelectorAll('.account-entity')];
    check(miniRows.length === 6 && miniRows.every(row => row.querySelector('.mini-identity').offsetWidth), 'six mini identities');
    const previousActivity = state.activity;
    const miniDots = () => miniRows.filter(row =>
      getComputedStyle(row.querySelector('.mini-identity'), '::before').content !== 'none'
    ).map(row => row.dataset.accountKey).sort().join(',');
    state.activity = { antigravity: { working: true, activeAccountKeys: ['a1'] } };
    applyActivityToDom();
    check(miniDots() === 'a1', 'only the working account has a mini dot');
    state.activity = { antigravity: { working: false }, codex: { working: true, activeAccountKeys: ['c1'] } };
    applyActivityToDom();
    check(!miniDots(), 'idle signed-in and cached accounts have no mini dot');
    state.activity = previousActivity;
    applyActivityToDom();
    check(els.providerList.scrollWidth <= els.providerList.clientWidth + 1, 'mini width fits');
    check(miniRows[0].querySelector('.meter-track').offsetWidth > 15, 'mini meter visible');
    check(innerHeight < 200, 'mini six-account height ' + innerHeight);
    if (window.usageWatch.platform === 'win32') check(innerWidth <= 289, 'mini width');
    // Verify topbar countdown pill fits cleanly in Mini View without overlapping #btn-mini.
    window.__uwReceive({
      type: 'event', channel: 'reset:index', data: { checkedAt: Date.now() + 50, feed: {
        codex: { status: 'announced', next: new Date(Date.now() + 18 * 60000).toISOString(), next_source: 'https://x.com/example/status/mini' },
        claude: { status: 'none' },
        antigravity: { status: 'none' }
      } }
    });
    const rPill = document.getElementById('btn-resets').getBoundingClientRect();
    const rMini = document.getElementById('btn-mini').getBoundingClientRect();
    check(rPill.width > 36 && rPill.right <= rMini.left + 1, 'mini topbar reset pill does not overlap btn-mini');
    window.__uwReceive({
      type: 'event', channel: 'reset:index', data: { checkedAt: Date.now() + 51, feed: {
        codex: { status: 'none' }, claude: { status: 'none' }, antigravity: { status: 'none' }
      } }
    });
    miniToggle.click();
    await sleep(450);
    check(Math.abs(innerWidth - normalWidth) <= 1, 'restore width');
    check(!mascotStage.hidden && !mascotStage.classList.contains('is-mini') && mascotCanvas.width === 40, 'mascot restores 2x after mini view');
    state.snapshot.providers = samples;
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
    // Verify per-account Send Request button, dual timer verification strip, mini-mode zero height impact, and Settings -> Accounts sign-in controls.
    state.snapshot = {
      updatedAt: Date.now(),
      providers: [
        {
          id: 'antigravity:a1', providerType: 'antigravity', accountKey: 'a1', accountLabel: 'alpha',
          name: 'Antigravity', plan: 'Pro', status: 'live', isActiveAccount: true,
          supportsPing: true, hasPersistentSession: true,
          sections: [{ id: 'gemini', buckets: [
            { id: 'gemini-5h', label: '5h', windowSeconds: 18000, remainingPct: 80, usedPct: 20 },
            { id: 'gemini-weekly', label: 'Weekly', remainingPct: 50, usedPct: 50 }
          ]}]
        },
        {
          id: 'antigravity:a2', providerType: 'antigravity', accountKey: 'a2', accountLabel: 'beta',
          name: 'Antigravity', plan: 'Pro', status: 'live', isActiveAccount: false,
          supportsPing: true, hasPersistentSession: false, sessionAuthError: 'Session expired · sign in again',
          sections: [{ id: 'gemini', buckets: [
            { id: 'gemini-5h', label: '5h', windowSeconds: 18000, remainingPct: 100, usedPct: 0 }
          ]}]
        },
        {
          id: 'codex', providerType: 'codex', accountKey: 'acct-demo', accountLabel: 'demo',
          accountEmail: 'demo@example.com',
          name: 'ChatGPT / Codex', plan: 'Plus', status: 'live', isActiveAccount: true,
          supportsPing: true, hasPersistentSession: true,
          sections: [{ id: 'usage', buckets: [
            { id: 'codex-primary', label: '5h', windowSeconds: 18000, remainingPct: 100, usedPct: 0, resetAt: null }
          ]}]
        },
        {
          id: 'cursor', providerType: 'cursor', accountKey: 'u1', accountLabel: 'err',
          name: 'Cursor', plan: 'Pro', status: 'live', isActiveAccount: true,
          supportsPing: false,
          sections: [{ id: 'usage', buckets: [{ id: 'monthly', label: 'Monthly', remainingPct: 40, usedPct: 60 }] }]
        }
      ],
      accounts: [
        { providerType: 'codex', accountKey: 'acct-demo', email: 'demo@example.com', label: 'demo', alias: '', sourceLabel: 'Usage Watch', supportsPing: true, hasPersistentSession: true },
        { providerType: 'antigravity', accountKey: 'a1', email: 'alpha@example.com', label: 'alpha', alias: '', sourceLabel: 'Usage Watch', supportsPing: true, hasPersistentSession: true },
        { providerType: 'antigravity', accountKey: 'a2', email: 'beta@example.com', label: 'beta', alias: '', sourceLabel: 'IDE', supportsPing: true, hasPersistentSession: false, sessionAuthError: 'Session expired · sign in again' }
      ]
    };
    renderProviders();
    await waitForHeight(measureDesiredWindowHeight());
    check(!els.providerList.textContent.includes('Cached'), 'no Cached text with ping buttons');
    check(els.providerList.querySelectorAll('.account-ping-btn:not(.mini-ping-btn)').length === 3, 'ping button on all eligible accounts');
    check(!els.providerList.querySelector('[data-provider-id="cursor"] .account-ping-btn:not(.mini-ping-btn)'), 'no ping button on non-5h provider');
    const zapUse = els.providerList.querySelector('.account-ping-btn:not(.mini-ping-btn) .glyph use');
    check(zapUse && zapUse.getBBox().width > 0, 'zap icon rendered');
    const filledUse = document.querySelector('svg.glyph use[href$="#zap-filled"]');
    check(filledUse && filledUse.getBBox().width > 0, 'zap-filled symbol renders');
    check(!els.providerList.querySelector('.account-ping-btn:not(.mini-ping-btn) .ping-btn-label') && !els.providerList.querySelector('.account-ping-btn:not(.mini-ping-btn)').textContent.trim(), 'ping button is icon-only');
    const codexPingBtn = els.providerList.querySelector('[data-account-card-id="codex"] .account-ping-btn:not(.mini-ping-btn), [data-provider-id="codex"] .account-ping-btn:not(.mini-ping-btn)');
    check(codexPingBtn && codexPingBtn.offsetHeight > 0, 'codex ping button visible');
    check(
      codexPingBtn.disabled === false && codexPingBtn.classList.contains('is-ready') &&
      codexPingBtn.querySelector('use[href$="#zap-filled"]') && codexPingBtn.offsetWidth <= 24,
      'idle codex shows enabled filled ready icon'
    );
    codexPingBtn.click();
    const sendingBtn = els.providerList.querySelector('[data-provider-id="codex"] .account-ping-btn:not(.mini-ping-btn)');
    const sendingStrip = els.providerList.querySelector('[data-account-card-id="codex"] .ping-feedback');
    if (state.pingStatus['codex:acct-demo']?.busy) {
      check(sendingBtn?.disabled && sendingBtn.classList.contains('is-busy') && sendingBtn.dataset.tip === 'Sending request…', 'ping busy button state');
      check(sendingStrip?.classList.contains('is-sending') && sendingStrip.textContent.includes('Sending request'), 'ping in-flight strip');
    }
    for (let t = 0; state.pingStatus['codex:acct-demo']?.busy && t < 120; t++) await sleep(25);
    await sleep(60);
    await waitForHeight(measureDesiredWindowHeight());
    const verifiedStrip = els.providerList.querySelector('[data-account-card-id="codex"] .ping-feedback');
    const verifiedReset = els.providerList.querySelector('[data-account-card-id="codex"] .bucket-reset[data-reset-at]');
    check(
      verifiedStrip && verifiedStrip.classList.contains('is-verified') &&
      verifiedStrip.textContent.includes('5h timer'),
      'ping verified feedback strip: ' + (verifiedStrip?.textContent || 'missing')
    );
    check(
      verifiedReset && verifiedReset.dataset.resetAt && /\d+h|\d+m/.test(verifiedReset.textContent),
      'live 5h countdown active after ping: ' + (verifiedReset?.textContent || 'missing')
    );
    const lockedBtn = els.providerList.querySelector('[data-provider-id="codex"] .account-ping-btn:not(.mini-ping-btn), [data-account-card-id="codex"] .account-ping-btn:not(.mini-ping-btn)');
    check(
      lockedBtn && lockedBtn.disabled === true && lockedBtn.classList.contains('is-timer-active') &&
      lockedBtn.dataset.pingLocked === 'true' && Number(lockedBtn.dataset.unlockMs) > Date.now() &&
      lockedBtn.querySelector('use[href$="#zap"]') && !lockedBtn.querySelector('use[href$="#zap-filled"]'),
      'codex ping locks to grayed stroke icon after 5h timer starts'
    );
    state.snapshot.providers.find(p => p.id === 'codex').sections[0].buckets[0].resetAt = new Date(Date.now() + 1500).toISOString();
    renderProviders();
    const soonBtn = els.providerList.querySelector('[data-provider-id="codex"] .account-ping-btn:not(.mini-ping-btn), [data-account-card-id="codex"] .account-ping-btn:not(.mini-ping-btn)');
    check(soonBtn?.disabled === true && Number(soonBtn.dataset.unlockMs) > 0, 'ping locked until near-term reset');
    await sleep(2300);
    const unlockedBtn = els.providerList.querySelector('[data-provider-id="codex"] .account-ping-btn:not(.mini-ping-btn), [data-account-card-id="codex"] .account-ping-btn:not(.mini-ping-btn)');
    check(
      unlockedBtn && unlockedBtn.disabled === false && unlockedBtn.classList.contains('is-ready') &&
      unlockedBtn.querySelector('use[href$="#zap-filled"]'),
      'ping auto-unlocks to filled icon when 5h timer resets'
    );
    // Verify mini-mode keeps innerHeight < 200 for 6 accounts even while ping-feedback is active.
    const pingSamples = state.snapshot.providers;
    state.snapshot.providers = [...pingSamples, ...['extra3', 'extra4'].map(id => ({
      ...pingSamples[0], id, accountKey: id, accountLabel: 'acct.' + id
    }))];
    renderProviders();
    miniToggle.click();
    await sleep(450);
    await waitForHeight(measureDesiredWindowHeight());
    check(!mascotStage.hidden && mascotStage.classList.contains('is-mini') && mascotCanvas.width === 20, 'mascot shrinks to ultra-tiny 1x in mini view');
    check(innerHeight < 200, 'mini six-account height with ping controls ' + innerHeight);
    check(getComputedStyle(els.providerList.querySelector('[data-account-card-id="codex"] .ping-feedback')).display === 'none', 'ping feedback hidden in mini mode');
    const miniPings = [...els.providerList.querySelectorAll('.mini-ping-btn')];
    check(miniPings.length >= 5 && miniPings.every(b => b.getBoundingClientRect().width > 0), 'mini ping buttons visible: ' + miniPings.length);
    const miniPingRow = els.providerList.querySelector('[data-account-card-id="codex"]');
    const miniPingBtn = miniPingRow.querySelector('.mini-ping-btn');
    const miniFiveH = miniPingRow.querySelector('.bucket-row').getBoundingClientRect();
    const miniPingBox = miniPingBtn.getBoundingClientRect();
    check(miniPingBtn.previousElementSibling === miniPingRow.querySelector('.bucket-row'), 'mini ping follows the 5h bucket');
    check(miniFiveH.right <= miniPingBox.left + 2 && miniPingBox.right <= innerWidth, 'mini ping sits right of the 5h bucket');
    const miniWeekRow = miniPingBtn.nextElementSibling;
    if (miniWeekRow?.classList.contains('bucket-row')) {
      check(miniPingBox.right <= miniWeekRow.getBoundingClientRect().left + 2, 'mini ping sits left of the weekly bucket');
    }
    const miniA1Btn = els.providerList.querySelector('[data-account-card-id="antigravity:a1"] .mini-ping-btn');
    const miniA1Week = miniA1Btn?.nextElementSibling;
    check(miniA1Week?.classList.contains('bucket-row') && miniA1Btn.previousElementSibling.dataset.bucketId === 'gemini-5h' &&
      miniA1Btn.getBoundingClientRect().right <= miniA1Week.getBoundingClientRect().left + 2 &&
      miniA1Btn.previousElementSibling.getBoundingClientRect().right <= miniA1Btn.getBoundingClientRect().left + 2,
      'mini ping sits between 5h and Wk buckets');
    check(Math.abs((miniPingBox.top + miniPingBox.bottom) / 2 - (miniFiveH.top + miniFiveH.bottom) / 2) <= 6, 'mini ping vertically centered on row');
    check(miniPingBox.width <= 18 && miniPingBox.height <= 18, 'mini ping is small');
    check(miniPingBtn.classList.contains('is-ready') && miniPingBtn.querySelector('use[href$="#zap-filled"]'), 'mini idle ping is filled');
    check(els.providerList.scrollWidth <= els.providerList.clientWidth + 1, 'mini width fits with ping buttons');
    check(document.documentElement.scrollWidth <= innerWidth + 1, 'mini no horizontal overflow with ping buttons');
    check([...miniPingRow.querySelectorAll('.bucket-reset')].every(r => r.scrollWidth <= r.clientWidth + 1), 'mini reset timers not clipped with ping buttons');
    miniToggle.click();
    await sleep(450);
    state.snapshot.providers = pingSamples;
    renderProviders();
    await waitForHeight(measureDesiredWindowHeight());
    // Verify paused/exhausted (.weekly-paused) turns account name and logo --crit red in normal and mini views.
    const probeCrit = document.createElement('span');
    probeCrit.style.color = 'var(--crit)';
    document.body.appendChild(probeCrit);
    const critRgb = getComputedStyle(probeCrit).color;
    probeCrit.remove();
    const futureReset = new Date(Date.now() + 3600 * 1000).toISOString();
    const pausedBase = pingSamples.map(p => JSON.parse(JSON.stringify(p)));
    const makePaused = (p) => {
      const copy = JSON.parse(JSON.stringify(p));
      const b = copy.sections[0].buckets[0];
      b.remainingPct = 0; b.usedPct = 100; b.resetAt = futureReset;
      return copy;
    };
    // Partial multi-account pause: only paused account handle/icon turn red; card header stays normal.
    state.snapshot.providers = pausedBase.map(p =>
      (p.id === 'antigravity:a1' || p.id === 'codex') ? makePaused(p) : p
    );
    renderProviders();
    await waitForHeight(measureDesiredWindowHeight());
    const agCard = els.providerList.querySelector('[data-provider-id="antigravity"]');
    const agA1 = agCard.querySelector('[data-account-card-id="antigravity:a1"]');
    const agA2 = agCard.querySelector('[data-account-card-id="antigravity:a2"]');
    check(agA1.classList.contains('weekly-paused') && !agA2.classList.contains('weekly-paused'), 'partial pause marks only exhausted account');
    check(getComputedStyle(agA1.querySelector('.account-handle')).color === critRgb, 'paused multi-account handle is crit red');
    check(getComputedStyle(agA1.querySelector('.account-ident .provider-plan')).color !== critRgb, 'paused multi-account plan pill stays untouched');
    check(getComputedStyle(agA1.querySelector('.account-head')).filter === 'none', 'paused account head is not desaturated');
    check(getComputedStyle(agA1.querySelector('.weekly-notice .reset-summary strong')).color !== critRgb, 'paused limit-reached title stays untouched');
    check(getComputedStyle(agA2.querySelector('.account-handle')).color !== critRgb, 'healthy sibling handle stays normal');
    check(getComputedStyle(agCard.querySelector('.provider-head .provider-name')).color !== critRgb, 'partial-pause provider name stays normal');
    // Single-account paused card: provider logo, name, and handle turn crit red; plan pill stays untouched.
    const codexPausedCard = els.providerList.querySelector('[data-provider-id="codex"]');
    const codexPausedLogo = codexPausedCard.querySelector('.provider-head .provider-logo');
    check(getComputedStyle(codexPausedCard.querySelector('.provider-head .provider-name')).color === critRgb, 'single paused provider name is crit red');
    check(getComputedStyle(codexPausedCard.querySelector('.provider-head .provider-head-handle')).color === critRgb, 'single paused account handle is crit red');
    check(getComputedStyle(codexPausedCard.querySelector('.provider-head .provider-plan')).color !== critRgb, 'single paused plan pill stays untouched');
    check(getComputedStyle(codexPausedLogo).backgroundColor === critRgb && getComputedStyle(codexPausedLogo).backgroundImage === 'none', 'single paused logo is solid crit red');
    // All-accounts-paused multi-account card (incl. multicolor Antigravity SVG): header logo & title turn solid crit red.
    const allPausedProviders = pausedBase.map(p => p.providerType === 'antigravity' ? makePaused(p) : p);
    state.snapshot.providers = allPausedProviders;
    renderProviders();
    await waitForHeight(measureDesiredWindowHeight());
    const agAllCard = els.providerList.querySelector('[data-provider-id="antigravity"]');
    const agAllLogo = agAllCard.querySelector('.provider-head .provider-logo');
    check(getComputedStyle(agAllCard.querySelector('.provider-head .provider-name')).color === critRgb, 'all-paused provider name is crit red');
    check(getComputedStyle(agAllLogo).backgroundColor === critRgb && getComputedStyle(agAllLogo).backgroundImage === 'none', 'all-paused multicolor antigravity logo is solid crit red');
    check(getComputedStyle(agAllLogo).maskImage.includes('antigravity-color.svg'), 'all-paused antigravity logo keeps SVG mask');
    // Mini view: paused account turns entire .mini-identity (name + multicolor logo) crit red with zero height impact.
    const miniPausedSample = [...allPausedProviders, ...['extra3', 'extra4'].map(id => ({
      ...allPausedProviders[0], id, accountKey: id, accountLabel: 'acct.' + id
    }))];
    state.snapshot.providers = miniPausedSample;
    renderProviders();
    miniToggle.click();
    await sleep(450);
    await waitForHeight(measureDesiredWindowHeight());
    check(!mascotStage.hidden && mascotStage.classList.contains('is-mini') && mascotCanvas.width === 20, 'mascot shrinks to ultra-tiny 1x in mini view');
    const miniPausedEntity = els.providerList.querySelector('[data-account-card-id="antigravity:a1"]');
    const miniPausedIdentity = miniPausedEntity.querySelector('.mini-identity');
    const miniPausedLogo = miniPausedIdentity.querySelector('.provider-logo');
    const miniHealthyIdentity = els.providerList.querySelector('[data-account-card-id="codex"] .mini-identity');
    check(getComputedStyle(miniPausedIdentity).color === critRgb, 'mini paused name is crit red');
    check(getComputedStyle(miniPausedLogo).backgroundColor === critRgb && getComputedStyle(miniPausedLogo).backgroundImage === 'none', 'mini paused multicolor logo is solid crit red');
    check(getComputedStyle(miniPausedLogo).maskImage.includes('antigravity-color.svg'), 'mini paused logo preserves SVG mask');
    check(getComputedStyle(miniHealthyIdentity).color !== critRgb, 'mini healthy account stays normal');
    check(innerHeight < 200, 'mini six-account height with paused red styling ' + innerHeight);
    miniToggle.click();
    await sleep(450);
    // Recovery: removing .weekly-paused restores normal colors and multicolor logo immediately.
    state.snapshot.providers = pingSamples;
    renderProviders();
    await waitForHeight(measureDesiredWindowHeight());
    const agRestoredCard = els.providerList.querySelector('[data-provider-id="antigravity"]');
    const agRestoredLogo = agRestoredCard.querySelector('.provider-head .provider-logo');
    check(getComputedStyle(agRestoredCard.querySelector('.provider-head .provider-name')).color !== critRgb, 'recovered provider name restores normal color');
    check(getComputedStyle(agRestoredLogo).backgroundImage.includes('antigravity-color.svg'), 'recovered antigravity logo restores multicolor image');
    // Regression: logging out of an Antigravity account at 0% / near-0% (0.3%) with 2h 21m left
    // (pendingSync: true and/or status: "cached") MUST keep .weekly-paused ("5-hour limit reached" + red name/logo)
    // AND keep the Send Request button locked (disabled stroke #zap, NOT clickable filled #zap-filled).
    const logoutReset = new Date(Date.now() + (2 * 3600 + 21 * 60) * 1000).toISOString();
    const logoutWeekReset = new Date(Date.now() + (21 * 3600 + 3 * 60) * 1000).toISOString();
    const logoutProviders = [
      {
        id: 'antigravity:lo1', providerType: 'antigravity', accountKey: 'lo1', accountLabel: 'loggedout.near0',
        name: 'Antigravity', plan: 'Pro', status: 'live', isActiveAccount: false,
        supportsPing: true, hasPersistentSession: true,
        sections: [{ id: 'gemini-models', buckets: [
          { id: 'gemini-5h', label: '5h Window', windowSeconds: 18000, remainingPct: 0.3, usedPct: 99.7, resetAt: logoutReset, pendingSync: true },
          { id: 'gemini-weekly', label: 'Weekly', windowSeconds: 604800, remainingPct: 26.9, usedPct: 73.1, resetAt: logoutWeekReset, pendingSync: true }
        ]}]
      },
      {
        id: 'antigravity:lo2', providerType: 'antigravity', accountKey: 'lo2', accountLabel: 'loggedout.zero',
        name: 'Antigravity', plan: 'Pro', status: 'cached', isActiveAccount: false,
        supportsPing: true, hasPersistentSession: true,
        sections: [{ id: 'gemini-models', buckets: [
          { id: 'gemini-5h', label: '5h Window', windowSeconds: 18000, remainingPct: 0, usedPct: 100, resetAt: logoutReset, pendingSync: true },
          { id: 'gemini-weekly', label: 'Weekly', windowSeconds: 604800, remainingPct: 27, usedPct: 73, resetAt: logoutWeekReset, pendingSync: true }
        ]}]
      }
    ];
    state.snapshot.providers = logoutProviders;
    renderProviders();
    await waitForHeight(measureDesiredWindowHeight());
    for (const cid of ['antigravity:lo1', 'antigravity:lo2']) {
      const ent = els.providerList.querySelector(`[data-account-card-id="${cid}"]`);
      const pBtn = ent?.querySelector('.account-ping-btn:not(.mini-ping-btn)');
      const mBtn = ent?.querySelector('.mini-ping-btn');
      check(ent && ent.classList.contains('weekly-paused'), cid + ' keeps .weekly-paused after logout');
      check(ent.querySelector('.weekly-notice')?.textContent.includes('5-hour limit reached'), cid + ' shows 5-hour limit reached overlay');
      check(getComputedStyle(ent.querySelector('.account-handle')).color === critRgb, cid + ' keeps crit red handle after logout');
      for (const [tag, btn] of [['normal', pBtn], ['mini', mBtn]]) {
        check(
          btn && btn.disabled === true && btn.classList.contains('is-timer-active') &&
          !btn.classList.contains('is-ready') && btn.dataset.pingLocked === 'true' &&
          btn.querySelector('use[href$="#zap"]') && !btn.querySelector('use[href$="#zap-filled"]'),
          `${cid} ${tag} ping icon stays locked stroke #zap after logout`
        );
      }
    }
    const agLogoutLogo = els.providerList.querySelector('[data-provider-id="antigravity"] .provider-head .provider-logo');
    check(getComputedStyle(agLogoutLogo).backgroundColor === critRgb && getComputedStyle(agLogoutLogo).backgroundImage === 'none', 'logged-out exhausted antigravity logo stays crit red');
    // Once resetAt passes, pause clears and ping unlocks back to ready #zap-filled.
    const expiredLogout = JSON.parse(JSON.stringify(logoutProviders));
    expiredLogout[0].sections[0].buckets[0].resetAt = new Date(Date.now() - 2000).toISOString();
    state.snapshot.providers = expiredLogout;
    renderProviders();
    await waitForHeight(measureDesiredWindowHeight());
    const lo1Unlocked = els.providerList.querySelector('[data-account-card-id="antigravity:lo1"]');
    const lo1Btn = lo1Unlocked?.querySelector('.account-ping-btn:not(.mini-ping-btn)');
    check(!lo1Unlocked.classList.contains('weekly-paused'), 'logged-out account clears pause once resetAt passes');
    // Exhausted/paused account must NEVER show the green working dot, even if activity lists its key.
    state.snapshot.providers = logoutProviders;
    renderProviders();
    window.__uwReceive({
      type: 'event', channel: 'activity:update', data: {
        antigravity: { working: true, activeCount: 1, detail: 'Working', activeAccountKeys: ['lo1', 'lo2'] }
      }
    });
    const pausedLo2 = els.providerList.querySelector('[data-account-card-id="antigravity:lo2"]');
    check(pausedLo2?.classList.contains('weekly-paused') && !pausedLo2.classList.contains('is-working'), 'exhausted account suppresses working indicator');
    window.__uwReceive({ type: 'event', channel: 'activity:update', data: {} });
    state.snapshot.providers = expiredLogout;
    renderProviders();
    check(
      lo1Btn && lo1Btn.disabled === false && lo1Btn.classList.contains('is-ready') &&
      lo1Btn.querySelector('use[href$="#zap-filled"]'),
      'logged-out account unlocks ping to filled #zap-filled once resetAt passes'
    );
    state.snapshot.providers = pingSamples;
    renderProviders();
    await waitForHeight(measureDesiredWindowHeight());
    const dismissPingBtn = els.providerList.querySelector('[data-account-card-id="codex"] .ping-feedback-close');
    check(dismissPingBtn, 'ping feedback close button');
    dismissPingBtn.click();
    await sleep(40);
    check(!els.providerList.querySelector('[data-account-card-id="codex"] .ping-feedback'), 'ping feedback dismissed cleanly');
    // Verify needsAuth error strip renders inline Sign in button.
    state.pingStatus = {
      'antigravity:a2': {
        busy: false, ok: false, verificationState: 'failed',
        message: 'Sign in to this account in Usage Watch first.', needsAuth: true, checkedAt: Date.now()
      }
    };
    renderProviders();
    const needsAuthBtn = els.providerList.querySelector('[data-account-card-id="antigravity:a2"] .ping-feedback.is-error .ping-signin-btn');
    check(needsAuthBtn && needsAuthBtn.textContent === 'Sign in', 'inline Sign in button on needsAuth ping error');
    dismissPingFeedback('antigravity:a2');
    check(!els.providerList.querySelector('[data-account-card-id="antigravity:a2"] .ping-feedback'), 'needsAuth strip dismissed');
    // Verify Settings -> Accounts + Sign in, Saved/Sign in pills, Settings zap button, and onAuthState progress.
    setSettingsOpen(true, 'accounts');
    await waitForHeight();
    check(els.settingsBody.scrollWidth <= els.settingsBody.clientWidth + 1, 'accounts tab with sign-in controls fits width');
    const signInBtns = [...els.accountsMatrix.querySelectorAll('.va-signin-btn')];
    check(signInBtns.length === 3 && signInBtns.map(b => b.dataset.providerType).sort().join(',') === 'antigravity,claude,codex', 'three eligible sign-in buttons');
    const loginUse = signInBtns[0].querySelector('.glyph use');
    check(loginUse && loginUse.getBBox().width > 0, 'log-in icon rendered');
    check(els.accountsMatrix.querySelectorAll('.va-session-pill').length === 2, 'saved session pills');
    check(els.accountsMatrix.querySelectorAll('.va-session-signin').length === 1, 'reconnect sign-in pill on expired session');
    check(els.accountsMatrix.querySelectorAll('.va-ping-btn').length === 3, 'settings per-account send request buttons');
    window.__uwReceive({
      type: 'event',
      channel: 'account:auth-state',
      data: { providerType: 'codex', status: 'waiting', message: 'Waiting for browser sign-in…' }
    });
    await sleep(40);
    const authBanner = els.accountsMatrix.querySelector('.va-auth-banner');
    const authCancel = authBanner?.querySelector('.va-auth-cancel');
    check(authBanner && authBanner.textContent.includes('Waiting for browser sign-in') && authCancel, 'inline browser sign-in progress banner');
    authCancel.click();
    await sleep(40);
    check(!state.authFlow?.busy, 'cancel sign-in exits busy state');
    const authDismiss = els.accountsMatrix.querySelector('.va-auth-dismiss');
    if (authDismiss) authDismiss.click();
    setSettingsOpen(false);
    await sleep(60);
    // Sparkle errors must never add installation controls to the shared layout.
    const savedPlat = state.platform;
    const savedUpd = state.updater;
    setSettingsOpen(true, 'about');
    await waitForHeight();
    for (const status of ['idle', 'checking', 'up-to-date', 'error']) {
      state.updater = { currentVersion: RELEASE_HISTORY[0][0], status,
        error: status === 'error' ? 'Updater unavailable' : '' };
      let windows;
      for (const platform of ['win32', 'darwin']) {
        state.platform = platform;
        renderUpdaterUi();
        const card = document.querySelector('.about-updates');
        const buttons = [...card.querySelectorAll('button')].filter(b => !b.hidden);
        const layout = [card.offsetHeight, ...buttons.map(b => b.textContent.trim())].join('|');
        if (platform === 'win32') windows = layout;
        else check(layout === windows, 'Mac/Windows About parity ' + status);
        check(!card.querySelector('.mac-dmg-guide, #mac-manual-update'), 'no installation controls');
        check(!els.btnCheckUpdates.hidden && els.btnSettingsUpdate.hidden, 'one update action');
        check(els.btnCheckUpdates.disabled === (status === 'checking'), 'checking state');
        if (status === 'error') check(els.btnCheckUpdates.textContent === 'Retry', 'retry check');
      }
    }
    check(!document.querySelector('#mac-install-note, .mac-dmg-guide'), 'no legacy install banners');
    state.platform = savedPlat;
    state.updater = savedUpd;
    renderUpdaterUi();
    report(true, [window.usageWatch.platform, innerWidth, start, expanded, innerHeight]);
  } catch (e) {
    report(false, String(e));
  }
})();
