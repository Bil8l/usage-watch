const AUTO_PROVIDERS = [
  { id: 'antigravity', label: 'Antigravity IDE', defaultTint: '#60A5FA' },
  { id: 'claude', label: 'Claude Code / Pro', defaultTint: '#E08B67' },
  { id: 'codex', label: 'ChatGPT / Codex', defaultTint: '#4ADE80' },
  { id: 'copilot', label: 'GitHub Copilot', defaultTint: '#A78BFA' },
  { id: 'cursor', label: 'Cursor IDE', defaultTint: '#38BDF8' },
  { id: 'capy', label: 'Capy', defaultTint: '#F59E0B' }
];

const TINT_SWATCHES = [
  { hex: '', name: 'None' },
  { hex: '#60A5FA', name: 'Blue' },
  { hex: '#38BDF8', name: 'Cyan' },
  { hex: '#4ADE80', name: 'Mint' },
  { hex: '#E08B67', name: 'Coral' },
  { hex: '#F59E0B', name: 'Amber' },
  { hex: '#A78BFA', name: 'Violet' },
  { hex: '#F472B6', name: 'Rose' }
];

let state = {
  config: null,
  snapshot: null,
  activity: {},
  updater: null,
  dismissedUpdateVersion: null,
  acpDiscovery: null,
  settingsOpen: false,
  openTintPicker: null,
  openClaimProvider: null,
  claimStatus: {}, // { [providerId]: { busy, ok, message, fallbackUrl } }
  probingAgent: null,
  discovering: false,
  loading: false
};

let savedToastTimer = null;
let opacityDebounceTimer = null;
let autoFitTimer = null;

const els = {
  shell: document.getElementById('app-shell'),
  topbarDrag: document.querySelector('.topbar-drag'),
  syncMeta: document.getElementById('sync-meta'),
  btnPin: document.getElementById('btn-pin'),
  btnRefresh: document.getElementById('btn-refresh'),
  btnSettings: document.getElementById('btn-settings'),
  btnHide: document.getElementById('btn-hide'),
  mainView: document.getElementById('main-view'),
  loadingState: document.getElementById('loading-state'),
  providerList: document.getElementById('provider-list'),
  emptyState: document.getElementById('empty-state'),
  claimOverlay: document.getElementById('claim-overlay'),
  claimSheet: document.getElementById('claim-sheet'),
  overflowBar: document.getElementById('overflow-bar'),
  overflowText: document.getElementById('overflow-text'),
  btnScrollMore: document.getElementById('btn-scroll-more'),
  btnFitHeight: document.getElementById('btn-fit-height'),
  btnEmptyDiscover: document.getElementById('btn-empty-discover'),
  btnEmptySettings: document.getElementById('btn-empty-settings'),
  settingsView: document.getElementById('settings-view'),
  settingsHeader: document.getElementById('settings-header'),
  settingsBody: document.getElementById('settings-body'),
  settingsGrid: document.getElementById('settings-grid'),
  autosaveNote: document.getElementById('autosave-note'),
  btnSettingsClose: document.getElementById('btn-settings-close'),
  inputOpacity: document.getElementById('input-opacity'),
  opacityVal: document.getElementById('opacity-val'),
  selectPoll: document.getElementById('select-poll'),
  checkLogin: document.getElementById('check-login'),
  providerToggles: document.getElementById('provider-toggles'),
  btnResetTints: document.getElementById('btn-reset-tints'),
  updateBanner: document.getElementById('update-banner'),
  updateBannerText: document.getElementById('update-banner-text'),
  btnUpdateAction: document.getElementById('btn-update-action'),
  btnUpdateDismiss: document.getElementById('btn-update-dismiss'),
  updateProgress: document.getElementById('update-progress'),
  updateProgressFill: document.getElementById('update-progress-fill'),
  appVersion: document.getElementById('app-version'),
  btnCheckUpdates: document.getElementById('btn-check-updates'),
  updaterSettingsMsg: document.getElementById('updater-settings-msg'),
  btnSettingsUpdate: document.getElementById('btn-settings-update'),
  btnAcpDiscover: document.getElementById('btn-acp-discover'),
  acpSummary: document.getElementById('acp-summary'),
  acpList: document.getElementById('acp-list')
};

function flashSaved() {
  if (!els.autosaveNote) return;
  els.autosaveNote.textContent = 'Saved';
  els.autosaveNote.classList.add('is-visible');
  if (savedToastTimer) clearTimeout(savedToastTimer);
  savedToastTimer = setTimeout(() => {
    els.autosaveNote.classList.remove('is-visible');
  }, 1200);
}

async function saveConfigAuto(patch, rerender = false, refit = false) {
  const next = await window.usageWatch.updateConfig(patch);
  state.config = next;
  applyConfigToDom(next);
  if (rerender) renderProviders();
  if (refit) scheduleAutoFit();
  flashSaved();
  return next;
}

function createLogoNode(svgString) {
  if (!svgString || typeof svgString !== 'string') return null;
  try {
    const parser = new DOMParser();
    const doc = parser.parseFromString(svgString, 'image/svg+xml');
    const svg = doc.documentElement;
    if (!svg || svg.tagName.toLowerCase() !== 'svg') return null;
    const span = document.createElement('span');
    span.className = 'provider-logo';
    span.setAttribute('aria-hidden', 'true');
    span.appendChild(document.importNode(svg, true));
    return span;
  } catch {
    return null;
  }
}

function formatCountdown(resetIso, now = Date.now()) {
  if (!resetIso) return '';
  const target = new Date(resetIso).getTime();
  if (!Number.isFinite(target)) return '';
  const diffMs = target - now;
  if (diffMs <= 0) return 'Now';
  const totalSec = Math.floor(diffMs / 1000);
  if (totalSec < 60) return `${totalSec}s`;
  const totalMin = Math.floor(totalSec / 60);
  const days = Math.floor(totalMin / (24 * 60));
  const hours = Math.floor((totalMin % (24 * 60)) / 60);
  const mins = totalMin % 60;
  if (days > 0) return hours > 0 ? `${days}d ${hours}h` : `${days}d`;
  if (hours > 0) return mins > 0 ? `${hours}h ${mins}m` : `${hours}h`;
  return `${mins}m`;
}

function formatClockTarget(resetIso) {
  if (!resetIso) return '';
  const d = new Date(resetIso);
  if (Number.isNaN(d.getTime())) return '';
  const now = new Date();
  const sameDay = d.toDateString() === now.toDateString();
  const timeStr = d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
  if (sameDay) return `Resets today at ${timeStr}`;
  const dateStr = d.toLocaleDateString([], { weekday: 'short', month: 'short', day: 'numeric' });
  return `Resets ${dateStr}, ${timeStr}`;
}

function formatShortDate(iso) {
  if (!iso) return '';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '';
  return d.toLocaleDateString([], { month: 'short', day: 'numeric' });
}

function formatPct(value) {
  if (value === null || value === undefined || !Number.isFinite(value)) return '--';
  return Number.isInteger(value) ? `${value}%` : `${value.toFixed(1)}%`;
}

function getLevelClass(remainingPct, blockedBy, unlimited) {
  if (unlimited || remainingPct === null || remainingPct === undefined) return 'lvl-neutral';
  if (blockedBy) return 'lvl-warn';
  if (remainingPct < 20) return 'lvl-crit';
  if (remainingPct < 50) return 'lvl-warn';
  return 'lvl-ok';
}

function getProviderTint(provId) {
  if (!state.config || state.config.ui?.providerTints === false) return '';
  if (provId.startsWith('acp:')) {
    const acpId = provId.slice(4);
    return state.config.acp?.tints?.[acpId] || '#38BDF8';
  }
  return state.config.providers?.[provId]?.tint || '';
}

function buildSwatchPalette(pickerKey, currentTint, defaultHex, onPick) {
  const pal = document.createElement('div');
  pal.className = 'tint-palette';
  pal.setAttribute('role', 'group');
  pal.setAttribute('aria-label', `${pickerKey} tint swatches`);

  for (const sw of TINT_SWATCHES) {
    const swBtn = document.createElement('button');
    swBtn.type = 'button';
    const isSel = (currentTint || '').toUpperCase() === sw.hex;
    swBtn.className = `swatch-btn${sw.hex ? '' : ' is-none'}${isSel ? ' is-selected' : ''}`;
    if (sw.hex) swBtn.style.backgroundColor = sw.hex;
    swBtn.setAttribute('aria-label', sw.name);
    swBtn.title = sw.name;
    swBtn.addEventListener('click', () => onPick(sw.hex));
    pal.appendChild(swBtn);
  }

  const custom = document.createElement('input');
  custom.type = 'color';
  custom.className = 'swatch-custom';
  custom.value = currentTint || defaultHex || '#60A5FA';
  custom.setAttribute('aria-label', `Custom tint color for ${pickerKey}`);
  custom.title = 'Custom color';
  custom.addEventListener('input', () => onPick(custom.value.toUpperCase()));
  pal.appendChild(custom);

  return pal;
}

function renderAcpSection() {
  const disc = state.acpDiscovery;
  els.btnAcpDiscover.disabled = state.discovering;
  els.btnAcpDiscover.textContent = state.discovering ? 'Scanning...' : 'Discover';

  els.acpList.textContent = '';

  if (!disc) {
    els.acpSummary.textContent = 'Click Discover to sync the ACP Registry and detect installed CLIs, harnesses, and models.';
    return;
  }

  const detected = Array.isArray(disc.detected) ? disc.detected : [];
  const regCount = disc.registryCount || 0;
  els.acpSummary.textContent = `${regCount} agents in ACP Registry · ${detected.length} detected locally`;

  if (detected.length === 0) return;

  for (const agent of detected) {
    const wrap = document.createElement('div');
    wrap.className = 'prov-setting-item';
    const row = document.createElement('div');
    row.className = 'setting-row';

    const left = document.createElement('div');
    left.className = 'prov-setting-left';

    if (agent.builtinProviderId) {
      const nameSpan = document.createElement('span');
      nameSpan.className = 'setting-label';
      nameSpan.textContent = agent.name;
      left.appendChild(nameSpan);

      const badge = document.createElement('span');
      badge.className = 'acp-badge';
      badge.textContent = 'Live quota';
      row.appendChild(left);
      row.appendChild(badge);
      wrap.appendChild(row);
      els.acpList.appendChild(wrap);
      continue;
    }

    const pickerKey = `acp:${agent.id}`;
    const currentTint = state.config?.acp?.tints?.[agent.id] ?? '#38BDF8';
    const tintBtn = document.createElement('button');
    tintBtn.type = 'button';
    tintBtn.className = `tint-trigger${currentTint ? '' : ' is-none'}`;
    if (currentTint) tintBtn.style.backgroundColor = currentTint;
    tintBtn.setAttribute('aria-label', `Choose tint color for ${agent.name}`);
    tintBtn.setAttribute('aria-expanded', String(state.openTintPicker === pickerKey));
    tintBtn.addEventListener('click', () => {
      state.openTintPicker = state.openTintPicker === pickerKey ? null : pickerKey;
      renderAcpSection();
    });

    const toggleId = `toggle-acp-${agent.id}`;
    const label = document.createElement('label');
    label.className = 'setting-label';
    label.setAttribute('for', toggleId);
    const ver = agent.localVersion ? ` v${agent.localVersion}` : '';
    label.textContent = `${agent.name}${ver}`;
    if (agent.executablePath) label.title = agent.executablePath;

    left.appendChild(tintBtn);
    left.appendChild(label);

    const rightBox = document.createElement('div');
    rightBox.className = 'acp-row-right';

    if (agent.executablePath) {
      const probeBtn = document.createElement('button');
      probeBtn.type = 'button';
      const isProbing = state.probingAgent === agent.id;
      const probedOk = Boolean(agent.probe?.ok);
      probeBtn.className = `btn-probe${probedOk ? ' is-probed' : ''}`;
      probeBtn.disabled = isProbing;
      probeBtn.textContent = isProbing ? '...' : (probedOk ? `ACP v${agent.probe.protocolVersion || 1}` : 'Probe');
      probeBtn.title = probedOk
        ? `ACP handshake verified (${(agent.probe.capabilities || []).join(', ') || 'basic'})`
        : `Run ACP initialize handshake on ${agent.name}`;
      probeBtn.addEventListener('click', async () => {
        state.probingAgent = agent.id;
        renderAcpSection();
        try {
          const res = await window.usageWatch.probeAcpAgent(agent.id);
          if (res?.discovery) state.acpDiscovery = res.discovery;
        } finally {
          state.probingAgent = null;
          renderAcpSection();
        }
      });
      rightBox.appendChild(probeBtn);
    }

    const check = document.createElement('input');
    check.type = 'checkbox';
    check.id = toggleId;
    check.className = 'toggle-check';
    check.checked = state.config?.acp?.enabledAgents?.[agent.id] === true;
    check.addEventListener('change', () => {
      saveConfigAuto({ acp: { enabledAgents: { [agent.id]: check.checked } } }, false, true);
    });
    rightBox.appendChild(check);

    row.appendChild(left);
    row.appendChild(rightBox);
    wrap.appendChild(row);

    if (state.openTintPicker === pickerKey) {
      wrap.appendChild(buildSwatchPalette(agent.name, currentTint, '#38BDF8', (hex) => {
        saveConfigAuto({ acp: { tints: { [agent.id]: hex } } }, true);
      }));
    }

    els.acpList.appendChild(wrap);
  }
  if (state.settingsOpen) updateOverflowBar();
}

function applyConfigToDom(cfg) {
  if (!cfg) return;
  const ui = cfg.ui || {};
  document.documentElement.dataset.theme = ui.theme === 'light' ? 'light' : 'dark';
  els.shell.dataset.displayMode = ui.displayMode === 'used' ? 'used' : 'remaining';
  els.shell.classList.toggle('is-compact', Boolean(ui.compact));

  els.btnPin.classList.toggle('is-active', Boolean(ui.pinned));
  els.btnPin.setAttribute('aria-pressed', String(Boolean(ui.pinned)));
  els.btnPin.title = ui.pinned ? 'Pinned on top (Ctrl+P)' : 'Pin on top (Ctrl+P)';

  document.querySelectorAll('.seg-btn').forEach((btn) => {
    const key = btn.dataset.setting;
    const val = btn.dataset.value;
    const current = String(ui[key]);
    btn.classList.toggle('is-selected', current === val);
  });

  const opPct = Math.round((ui.opacity || 0.96) * 100);
  els.inputOpacity.value = String(opPct);
  els.opacityVal.textContent = `${opPct}%`;
  els.selectPoll.value = String(ui.pollSeconds || 45);
  els.checkLogin.checked = Boolean(ui.launchAtLogin);

  // Built-in providers + per-provider tint pickers
  els.providerToggles.textContent = '';
  for (const p of AUTO_PROVIDERS) {
    const wrap = document.createElement('div');
    wrap.className = 'prov-setting-item';

    const row = document.createElement('div');
    row.className = 'setting-row';
    const id = `toggle-prov-${p.id}`;

    const left = document.createElement('div');
    left.className = 'prov-setting-left';

    const currentTint = cfg.providers?.[p.id]?.tint ?? p.defaultTint;
    const tintBtn = document.createElement('button');
    tintBtn.type = 'button';
    tintBtn.className = `tint-trigger${currentTint ? '' : ' is-none'}`;
    if (currentTint) tintBtn.style.backgroundColor = currentTint;
    tintBtn.setAttribute('aria-label', `Choose tint color for ${p.label}`);
    tintBtn.setAttribute('aria-expanded', String(state.openTintPicker === p.id));
    tintBtn.title = currentTint ? `Tint: ${currentTint} (click to change)` : 'No tint (click to pick)';
    tintBtn.addEventListener('click', () => {
      state.openTintPicker = state.openTintPicker === p.id ? null : p.id;
      applyConfigToDom(state.config);
    });

    const label = document.createElement('label');
    label.className = 'setting-label';
    label.setAttribute('for', id);
    label.textContent = p.label;

    left.appendChild(tintBtn);
    left.appendChild(label);

    const input = document.createElement('input');
    input.type = 'checkbox';
    input.id = id;
    input.className = 'toggle-check';
    input.checked = cfg.providers?.[p.id]?.enabled !== false;
    input.addEventListener('change', () => {
      saveConfigAuto({ providers: { [p.id]: { enabled: input.checked } } }, false);
    });

    row.appendChild(left);
    row.appendChild(input);
    wrap.appendChild(row);

    if (state.openTintPicker === p.id) {
      wrap.appendChild(buildSwatchPalette(p.label, currentTint, p.defaultTint, (hex) => {
        saveConfigAuto({ providers: { [p.id]: { tint: hex } } }, true);
      }));
    }

    els.providerToggles.appendChild(wrap);
  }

  renderAcpSection();
}

function updateSyncTimestamp() {
  if (!state.snapshot || !state.snapshot.updatedAt) {
    els.syncMeta.textContent = '';
    return;
  }
  const ageSec = Math.max(0, Math.floor((Date.now() - state.snapshot.updatedAt) / 1000));
  if (ageSec < 5) {
    els.syncMeta.textContent = 'just now';
  } else if (ageSec < 60) {
    els.syncMeta.textContent = `${ageSec}s ago`;
  } else {
    els.syncMeta.textContent = `${Math.floor(ageSec / 60)}m ago`;
  }
  els.syncMeta.title = `Updated at ${new Date(state.snapshot.updatedAt).toLocaleTimeString()}`;
}

function computeLivePacePct(resetIso, windowSec, displayMode, now = Date.now()) {
  if (!resetIso || !windowSec || windowSec <= 0) return null;
  const resetMs = new Date(resetIso).getTime();
  if (!Number.isFinite(resetMs)) return null;
  const windowMs = windowSec * 1000;
  const remMs = Math.max(0, Math.min(windowMs, resetMs - now));
  const idealRemaining = (remMs / windowMs) * 100;
  return displayMode === 'used' ? (100 - idealRemaining) : idealRemaining;
}

function tickCountdowns() {
  updateSyncTimestamp();
  const now = Date.now();
  document.querySelectorAll('[data-reset-at]').forEach((node) => {
    const iso = node.dataset.resetAt;
    if (iso) node.textContent = formatCountdown(iso, now);
  });
  document.querySelectorAll('[data-pace-reset]').forEach((node) => {
    const iso = node.dataset.paceReset;
    const winSec = Number(node.dataset.paceWindow);
    const mode = node.dataset.paceMode || 'remaining';
    const pct = computeLivePacePct(iso, winSec, mode, now);
    if (pct === null || pct <= 0.5 || pct >= 99.5) {
      node.hidden = true;
    } else {
      node.hidden = false;
      node.style.left = `${pct.toFixed(2)}%`;
    }
  });
}

function createTicketSvg() {
  const svgNS = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(svgNS, 'svg');
  svg.setAttribute('width', '13');
  svg.setAttribute('height', '10');
  svg.setAttribute('viewBox', '0 0 16 12');
  svg.setAttribute('fill', 'none');
  svg.setAttribute('aria-hidden', 'true');

  const ticketPath = document.createElementNS(svgNS, 'path');
  ticketPath.setAttribute('d', 'M1.5 2.2C1.5 1.54 2.04 1 2.7 1H13.3C13.96 1 14.5 1.54 14.5 2.2V4.3C13.67 4.46 13.05 5.16 13.05 6C13.05 6.84 13.67 7.54 14.5 7.7V9.8C14.5 10.46 13.96 11 13.3 11H2.7C2.04 11 1.5 10.46 1.5 9.8V7.7C2.33 7.54 2.95 6.84 2.95 6C2.95 5.16 2.33 4.46 1.5 4.3V2.2Z');
  ticketPath.setAttribute('stroke', 'currentColor');
  ticketPath.setAttribute('stroke-width', '1.35');
  ticketPath.setAttribute('stroke-linejoin', 'round');

  const perf = document.createElementNS(svgNS, 'path');
  perf.setAttribute('d', 'M10 3.2V8.8');
  perf.setAttribute('stroke', 'currentColor');
  perf.setAttribute('stroke-width', '1.2');
  perf.setAttribute('stroke-dasharray', '1.4 1.6');
  perf.setAttribute('stroke-linecap', 'round');

  svg.appendChild(ticketPath);
  svg.appendChild(perf);
  return svg;
}

function renderProviders() {
  const snap = state.snapshot;
  const displayMode = state.config?.ui?.displayMode || 'remaining';
  const perfectRateEnabled = state.config?.ui?.perfectRate !== false;

  if (!snap) {
    els.loadingState.hidden = false;
    els.providerList.hidden = true;
    els.emptyState.hidden = true;
    return;
  }

  els.loadingState.hidden = true;
  const providers = Array.isArray(snap.providers) ? snap.providers : [];

  if (providers.length === 0) {
    els.providerList.hidden = true;
    els.emptyState.hidden = false;
    return;
  }

  els.emptyState.hidden = true;
  els.providerList.hidden = false;
  els.providerList.textContent = '';

  const now = Date.now();
  for (const prov of providers) {
    const card = document.createElement('article');
    card.dataset.providerId = prov.id;
    card.dataset.providerName = prov.name;
    const provTint = getProviderTint(prov.id);
    const hasTint = Boolean(provTint);
    const provAct = state.activity?.[prov.id];
    const isWorking = Boolean(provAct && provAct.working);
    card.className = `provider-card${(prov.sections && prov.sections.length > 1) ? ' has-multi-card' : ''}${hasTint ? ' has-tint' : ''}${isWorking ? ' is-working' : ''}`;
    if (hasTint) {
      card.style.setProperty('--prov-tint', provTint);
    }

    const head = document.createElement('div');
    head.className = 'provider-head';

    const ident = document.createElement('div');
    ident.className = 'provider-ident';

    const name = document.createElement('span');
    name.className = 'provider-name';
    name.textContent = prov.name;
    ident.appendChild(name);

    const logoNode = createLogoNode(prov.iconSvg);
    if (logoNode) {
      ident.appendChild(logoNode);
    }

    if (prov.plan) {
      const plan = document.createElement('span');
      plan.className = 'provider-plan';
      plan.textContent = prov.plan;
      ident.appendChild(plan);
    }

    head.appendChild(ident);

    const headRight = document.createElement('div');
    headRight.className = 'provider-head-right';

    if (prov.resetCredits && prov.resetCredits.available > 0) {
      const rc = prov.resetCredits;
      const isOpen = state.openClaimProvider === prov.id;
      const ticketBtn = document.createElement('button');
      ticketBtn.type = 'button';
      ticketBtn.className = `reset-ticket${rc.applicable > 0 ? ' is-ready' : ''}${isOpen ? ' is-open' : ''}`;
      const labelTxt = rc.applicable > 0
        ? `${rc.available} usage reset available (click to claim)`
        : `${rc.available} usage reset available (click for options)`;
      ticketBtn.title = labelTxt;
      ticketBtn.setAttribute('aria-label', labelTxt);
      ticketBtn.setAttribute('aria-expanded', String(isOpen));
      ticketBtn.appendChild(createTicketSvg());

      if (rc.available > 1) {
        const cnt = document.createElement('span');
        cnt.textContent = String(rc.available);
        ticketBtn.appendChild(cnt);
      }

      ticketBtn.addEventListener('click', () => {
        state.openClaimProvider = isOpen ? null : prov.id;
        delete state.claimStatus[prov.id];
        renderClaimOverlay();
        renderProviders();
      });

      headRight.appendChild(ticketBtn);
    }

    if (prov.status && prov.status !== 'live') {
      const status = document.createElement('span');
      status.className = `provider-status ${prov.status === 'error' ? 'is-error' : ''}`;
      status.textContent = prov.status === 'rate_limited'
        ? 'Rate limit'
        : prov.status === 'cached'
          ? 'Cached'
          : 'Offline';
      if (prov.statusDetail) status.title = prov.statusDetail;
      headRight.appendChild(status);
    }

    const workingDot = document.createElement('span');
    workingDot.className = 'working-dot';
    workingDot.setAttribute('role', 'status');
    const workTip = isWorking
      ? (provAct.detail ? `${prov.name} is working · ${provAct.detail}` : `${prov.name} is working`)
      : '';
    workingDot.title = workTip;
    workingDot.setAttribute('aria-label', workTip);
    workingDot.hidden = !isWorking;
    headRight.appendChild(workingDot);

    headRight.hidden = !Array.from(headRight.children).some((el) => !el.hidden);
    head.appendChild(headRight);

    card.appendChild(head);

    if (!prov.sections || prov.sections.length === 0) {
      const errNote = document.createElement('p');
      errNote.className = 'provider-error-note';
      errNote.textContent = prov.statusDetail || 'No quota data returned';
      card.appendChild(errNote);
      els.providerList.appendChild(card);
      continue;
    }

    const sectionsWrap = document.createElement('div');
    sectionsWrap.className = `provider-sections${prov.sections.length > 1 ? ' has-multi' : ''}`;

    for (const sec of prov.sections) {
      const secEl = document.createElement('div');
      secEl.className = 'section-block';

      if (sec.label) {
        const secLabel = document.createElement('h2');
        secLabel.className = 'section-label';
        secLabel.textContent = sec.label;
        secEl.appendChild(secLabel);
      }

      const bucketList = document.createElement('div');
      bucketList.className = 'bucket-list';

      for (const b of sec.buckets || []) {
        const hasNumericPct = b.remainingPct !== null && b.remainingPct !== undefined;
        const showBarTrack = hasNumericPct || b.pendingSync === true;
        const row = document.createElement('div');
        row.className = `bucket-row${showBarTrack ? ' has-bar' : ''}`;

        const rate = perfectRateEnabled ? b.rate : null;
        const tooltipParts = [];
        if (b.blockedBy) tooltipParts.push(b.blockedBy);
        if (b.detail) tooltipParts.push(b.detail);
        if (rate && rate.summary && !b.blockedBy) {
          if (displayMode === 'used' && rate.mode === 'timed' && rate.idealUsedPct !== null) {
            tooltipParts.push(rate.summary.replace(
              /Perfect rate: [^·]+/,
              `Perfect rate: ${formatPct(rate.idealUsedPct)} used `
            ));
          } else {
            tooltipParts.push(rate.summary);
          }
        }
        if (b.resetAt) tooltipParts.push(formatClockTarget(b.resetAt));
        if (tooltipParts.length > 0) row.title = tooltipParts.join(' · ');

        const top = document.createElement('div');
        top.className = 'bucket-top';

        const label = document.createElement('span');
        label.className = 'bucket-label';
        label.textContent = b.label;
        top.appendChild(label);

        const right = document.createElement('div');
        right.className = 'bucket-right';

        // Always emit .bucket-reset slot on bar rows so compact 4-column grid aligns cleanly
        const reset = document.createElement('span');
        reset.className = 'bucket-reset';
        if (b.resetAt) {
          reset.dataset.resetAt = b.resetAt;
          reset.textContent = formatCountdown(b.resetAt, now);
        } else if (rate && rate.compactEta) {
          reset.classList.add('is-est');
          reset.textContent = rate.compactEta;
        }
        right.appendChild(reset);

        const pctEl = document.createElement('span');
        const lvl = getLevelClass(b.remainingPct, b.blockedBy, b.unlimited);
        pctEl.className = `bucket-pct ${lvl}`;
        if (b.unlimited) {
          pctEl.textContent = 'Unlim';
        } else if (b.pendingSync) {
          pctEl.textContent = '--';
        } else if (!hasNumericPct) {
          pctEl.textContent = b.detail ? 'OK' : '--';
        } else {
          const shownVal = displayMode === 'used' ? b.usedPct : b.remainingPct;
          pctEl.textContent = formatPct(shownVal);
        }
        right.appendChild(pctEl);
        top.appendChild(right);
        row.appendChild(top);

        if (showBarTrack) {
          const track = document.createElement('div');
          track.className = 'meter-track';

          const clip = document.createElement('div');
          clip.className = 'meter-clip';

          if (hasNumericPct) {
            const fill = document.createElement('div');
            fill.className = `meter-fill ${lvl}${b.blockedBy ? ' is-gated' : ''}`;
            const barVal = displayMode === 'used' ? b.usedPct : b.remainingPct;
            fill.style.width = `${Math.max(0, Math.min(100, barVal))}%`;
            clip.appendChild(fill);
          }

          // Subtle equal-part division lines (e.g. 7 daily parts for Weekly, 5 hourly for 5h)
          if (rate && rate.divisions && rate.divisions >= 2 && !b.blockedBy) {
            for (let i = 1; i < rate.divisions; i += 1) {
              const tick = document.createElement('span');
              tick.className = 'meter-tick';
              tick.style.left = `${(i / rate.divisions) * 100}%`;
              clip.appendChild(tick);
            }
          }

          track.appendChild(clip);

          // Crisp vertical Perfect Rate pace marker
          if (rate && rate.mode === 'timed' && !b.blockedBy && b.resetAt && rate.windowSeconds) {
            const pacePct = computeLivePacePct(b.resetAt, rate.windowSeconds, displayMode, now);
            const pace = document.createElement('span');
            pace.className = `meter-pace${rate.paceStatus === 'fast' ? ' is-fast' : rate.paceStatus === 'exhausted' ? ' is-exhausted' : ''}`;
            pace.dataset.paceReset = b.resetAt;
            pace.dataset.paceWindow = String(rate.windowSeconds);
            pace.dataset.paceMode = displayMode;
            if (pacePct === null || pacePct <= 0.5 || pacePct >= 99.5) {
              pace.hidden = true;
            } else {
              pace.style.left = `${pacePct.toFixed(2)}%`;
            }
            track.appendChild(pace);
          }

          row.appendChild(track);
        }

        const rateSub = (!b.blockedBy && rate && rate.shortNote) ? rate.shortNote : '';
        const subText = b.blockedBy
          ? b.blockedBy
          : [b.detail, rateSub].filter(Boolean).join(' · ');
        if (subText) {
          const detail = document.createElement('div');
          const detailClass = b.blockedBy
            ? 'is-gated'
            : (rate && rate.paceStatus === 'fast' ? 'is-fast' : '');
          detail.className = `bucket-detail${detailClass ? ` ${detailClass}` : ''}`;
          detail.textContent = subText;
          row.appendChild(detail);
        }

        bucketList.appendChild(row);
      }

      secEl.appendChild(bucketList);
      sectionsWrap.appendChild(secEl);
    }

    card.appendChild(sectionsWrap);
    els.providerList.appendChild(card);
  }

  updateSyncTimestamp();
  renderClaimOverlay();
  updateSpaceAwareLayout();
}

function formatBytesMb(bytes) {
  if (!bytes || bytes <= 0) return '';
  if (bytes < 1024 * 1024) return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

function renderUpdaterUi() {
  const u = state.updater;
  if (!u) return;

  if (els.appVersion && u.currentVersion) {
    els.appVersion.textContent = `v${u.currentVersion}`;
  }

  const busy = u.status === 'checking' || u.status === 'downloading' || u.status === 'verifying' || u.status === 'applying';
  if (els.btnCheckUpdates) {
    els.btnCheckUpdates.disabled = busy;
    els.btnCheckUpdates.textContent = u.status === 'checking' ? 'Checking...' : 'Check';
  }

  // Settings panel status & button
  if (els.updaterSettingsMsg && els.btnSettingsUpdate) {
    els.updaterSettingsMsg.classList.remove('is-error', 'is-ok');
    els.btnSettingsUpdate.hidden = true;
    els.btnSettingsUpdate.disabled = false;

    if (u.status === 'checking') {
      els.updaterSettingsMsg.textContent = 'Checking GitHub Releases...';
    } else if (u.status === 'up-to-date') {
      els.updaterSettingsMsg.textContent = `Up to date (v${u.currentVersion})`;
      els.updaterSettingsMsg.classList.add('is-ok');
    } else if (u.status === 'available') {
      els.updaterSettingsMsg.textContent = `v${u.latestVersion} is available`;
      els.updaterSettingsMsg.title = u.releaseNotes || '';
      els.btnSettingsUpdate.hidden = false;
      els.btnSettingsUpdate.textContent = u.canAutoUpdate ? 'Update' : 'GitHub';
    } else if (u.status === 'downloading') {
      const pct = u.progress?.percent || 0;
      const sz = u.progress?.totalBytes ? ` (${formatBytesMb(u.progress.receivedBytes)} / ${formatBytesMb(u.progress.totalBytes)})` : '';
      els.updaterSettingsMsg.textContent = `Downloading v${u.latestVersion}... ${pct}%${sz}`;
      els.btnSettingsUpdate.hidden = false;
      els.btnSettingsUpdate.textContent = 'Cancel';
    } else if (u.status === 'verifying') {
      els.updaterSettingsMsg.textContent = `Verifying v${u.latestVersion}...`;
    } else if (u.status === 'applying') {
      els.updaterSettingsMsg.textContent = `Installing v${u.latestVersion} & restarting...`;
    } else if (u.status === 'error') {
      els.updaterSettingsMsg.textContent = u.error || 'Update check failed.';
      els.updaterSettingsMsg.classList.add('is-error');
      if (u.latestVersion) {
        els.btnSettingsUpdate.hidden = false;
        els.btnSettingsUpdate.textContent = 'Retry';
      }
    } else {
      els.updaterSettingsMsg.textContent = 'Checks GitHub Releases for 1-click updates.';
    }
  }

  // Inline HUD update banner (shown on main view when actionable/in-progress)
  if (!els.updateBanner) return;
  const dismissed = Boolean(u.latestVersion && state.dismissedUpdateVersion === u.latestVersion && u.status === 'available');
  const showBanner = !state.settingsOpen && !dismissed && (
    u.status === 'available' ||
    u.status === 'downloading' ||
    u.status === 'verifying' ||
    u.status === 'applying' ||
    (u.status === 'error' && Boolean(u.latestVersion) && state.dismissedUpdateVersion !== '__error__')
  );

  const wasHidden = els.updateBanner.hidden;
  els.updateBanner.hidden = !showBanner;
  els.updateBanner.classList.toggle('is-error', u.status === 'error');

  if (showBanner) {
    els.updateProgress.hidden = true;
    els.btnUpdateAction.hidden = false;
    els.btnUpdateAction.disabled = false;
    els.btnUpdateDismiss.hidden = false;

    if (u.status === 'available') {
      els.updateBannerText.textContent = `v${u.latestVersion} available`;
      els.updateBannerText.title = u.releaseNotes
        ? `${u.releaseName || `v${u.latestVersion}`}\n${u.releaseNotes}`
        : `Update to v${u.latestVersion}`;
      els.btnUpdateAction.textContent = u.canAutoUpdate ? 'Update' : 'GitHub';
      els.btnUpdateAction.title = u.canAutoUpdate
        ? 'Download, swap in place, and restart automatically'
        : 'Open GitHub release page';
    } else if (u.status === 'downloading') {
      const pct = u.progress?.percent || 0;
      els.updateBannerText.textContent = `Updating to v${u.latestVersion}... ${pct}%`;
      els.updateBannerText.title = u.progress?.totalBytes
        ? `${formatBytesMb(u.progress.receivedBytes)} of ${formatBytesMb(u.progress.totalBytes)}`
        : '';
      els.updateProgress.hidden = false;
      els.updateProgressFill.style.width = `${pct}%`;
      els.btnUpdateAction.textContent = 'Cancel';
      els.btnUpdateDismiss.hidden = true;
    } else if (u.status === 'verifying') {
      els.updateBannerText.textContent = `Verifying v${u.latestVersion}...`;
      els.updateProgress.hidden = false;
      els.updateProgressFill.style.width = '100%';
      els.btnUpdateAction.hidden = true;
      els.btnUpdateDismiss.hidden = true;
    } else if (u.status === 'applying') {
      els.updateBannerText.textContent = `Restarting to v${u.latestVersion}...`;
      els.updateProgress.hidden = false;
      els.updateProgressFill.style.width = '100%';
      els.btnUpdateAction.hidden = true;
      els.btnUpdateDismiss.hidden = true;
    } else if (u.status === 'error') {
      els.updateBannerText.textContent = u.error || 'Update failed';
      els.updateBannerText.title = u.error || '';
      els.btnUpdateAction.textContent = 'Retry';
    }
  }

  if (wasHidden !== els.updateBanner.hidden) {
    updateSpaceAwareLayout();
    scheduleAutoFit();
  }
}

async function handlePrimaryUpdateAction() {
  const u = state.updater;
  if (!u) return;
  if (u.status === 'downloading') {
    state.updater = await window.usageWatch.cancelUpdate();
    renderUpdaterUi();
    return;
  }
  if (u.status === 'available' || u.status === 'error') {
    if (u.canAutoUpdate) {
      await window.usageWatch.applyUpdate();
    } else if (u.releaseUrl) {
      await window.usageWatch.openExternal(u.releaseUrl);
    }
  }
}

function applyActivityToDom() {
  const activity = state.activity || {};
  els.providerList.querySelectorAll('.provider-card[data-provider-id]').forEach((card) => {
    const pid = card.dataset.providerId;
    const name = card.dataset.providerName || pid;
    const act = activity[pid];
    const isWorking = Boolean(act && act.working);
    card.classList.toggle('is-working', isWorking);

    const dot = card.querySelector('.working-dot');
    if (dot) {
      dot.hidden = !isWorking;
      const tip = isWorking
        ? (act.detail ? `${name} is working · ${act.detail}` : `${name} is working`)
        : '';
      dot.title = tip;
      dot.setAttribute('aria-label', tip);
    }

    const headRight = card.querySelector('.provider-head-right');
    if (headRight) {
      headRight.hidden = !Array.from(headRight.children).some((el) => !el.hidden);
    }
  });
}

function closeClaimOverlay() {
  if (!state.openClaimProvider) return;
  const pid = state.openClaimProvider;
  state.openClaimProvider = null;
  delete state.claimStatus[pid];
  renderClaimOverlay();
  renderProviders();
}

function renderClaimOverlay() {
  const pid = state.openClaimProvider;
  if (!pid || state.settingsOpen) {
    els.claimOverlay.hidden = true;
    els.claimSheet.textContent = '';
    return;
  }

  const prov = (state.snapshot?.providers || []).find((p) => p.id === pid);
  const rc = prov?.resetCredits;
  if (!prov || !rc || rc.available <= 0) {
    state.openClaimProvider = null;
    els.claimOverlay.hidden = true;
    els.claimSheet.textContent = '';
    return;
  }

  const st = state.claimStatus[pid] || {};
  els.claimSheet.textContent = '';

  const head = document.createElement('div');
  head.className = 'claim-head';

  const title = document.createElement('h2');
  title.className = 'claim-title';
  title.id = 'claim-overlay-title';
  title.textContent = rc.title || `${prov.name} reset credit`;
  head.appendChild(title);

  const closeX = document.createElement('button');
  closeX.type = 'button';
  closeX.className = 'icon-btn';
  closeX.setAttribute('aria-label', 'Close claim dialog');
  closeX.textContent = '×';
  closeX.addEventListener('click', closeClaimOverlay);
  head.appendChild(closeX);
  els.claimSheet.appendChild(head);

  const subParts = [`${prov.name}`, `${rc.available} available`];
  if (rc.expiresAt) subParts.push(`Expires ${formatShortDate(rc.expiresAt)}`);
  const sub = document.createElement('div');
  sub.className = 'claim-sub';
  sub.textContent = subParts.join(' · ');
  els.claimSheet.appendChild(sub);

  if (st.message) {
    const msg = document.createElement('div');
    msg.className = `claim-msg${st.ok ? ' is-ok' : ''}`;
    msg.textContent = st.message;
    els.claimSheet.appendChild(msg);
  }

  const actions = document.createElement('div');
  actions.className = 'claim-actions';

  const claimBtn = document.createElement('button');
  claimBtn.type = 'button';
  claimBtn.className = 'btn-xs';
  claimBtn.disabled = Boolean(st.busy);
  claimBtn.textContent = st.busy ? 'Claiming...' : 'Claim Reset';
  claimBtn.addEventListener('click', async () => {
    state.claimStatus[pid] = { busy: true, message: '' };
    renderClaimOverlay();
    const res = await window.usageWatch.claimReset(pid, rc.creditId);
    if (res && res.ok) {
      state.claimStatus[pid] = { busy: false, ok: true, message: res.message || 'Reset claimed.' };
      renderClaimOverlay();
      setTimeout(() => {
        if (state.openClaimProvider === pid) closeClaimOverlay();
      }, 1600);
    } else {
      state.claimStatus[pid] = {
        busy: false,
        ok: false,
        message: res?.error || 'Could not claim directly.',
        fallbackUrl: res?.fallbackUrl || rc.claimUrl
      };
      renderClaimOverlay();
    }
  });
  actions.appendChild(claimBtn);

  if (st.fallbackUrl || rc.claimUrl) {
    const openBtn = document.createElement('button');
    openBtn.type = 'button';
    openBtn.className = 'btn-xs btn-ghost';
    openBtn.textContent = 'Open Page';
    openBtn.addEventListener('click', () => {
      window.usageWatch.openExternal(st.fallbackUrl || rc.claimUrl);
    });
    actions.appendChild(openBtn);
  }

  const cancelBtn = document.createElement('button');
  cancelBtn.type = 'button';
  cancelBtn.className = 'btn-xs btn-ghost';
  cancelBtn.textContent = 'Close';
  cancelBtn.addEventListener('click', closeClaimOverlay);
  actions.appendChild(cancelBtn);

  els.claimSheet.appendChild(actions);
  els.claimOverlay.hidden = false;
}

function updateOverflowBar() {
  if (state.settingsOpen) {
    const scroller = els.settingsBody;
    if (!scroller) {
      els.overflowBar.hidden = true;
      return;
    }
    const remainingScroll = scroller.scrollHeight - scroller.clientHeight - scroller.scrollTop;
    if (remainingScroll <= 6) {
      els.overflowBar.hidden = true;
      return;
    }
    els.overflowText.textContent = 'More below';
    els.overflowBar.hidden = false;
    return;
  }

  if (els.providerList.hidden) {
    els.overflowBar.hidden = true;
    return;
  }

  const content = els.mainView;
  const remainingScroll = content.scrollHeight - content.clientHeight - content.scrollTop;
  if (remainingScroll <= 6) {
    els.overflowBar.hidden = true;
    return;
  }

  const viewBottom = content.getBoundingClientRect().bottom;
  let hiddenBelow = 0;
  els.providerList.querySelectorAll('.provider-card').forEach((card) => {
    const r = card.getBoundingClientRect();
    if (r.top >= viewBottom - 10) hiddenBelow += 1;
  });

  els.overflowText.textContent = hiddenBelow > 0
    ? `${hiddenBelow} more below`
    : 'More below';
  els.overflowBar.hidden = false;
}

function updateSpaceAwareLayout() {
  const w = els.shell.clientWidth;
  const h = els.shell.clientHeight;
  if (!w || !h) return;

  if (w < 228) els.shell.dataset.narrow = 'xs';
  else if (w < 275) els.shell.dataset.narrow = 'sm';
  else delete els.shell.dataset.narrow;

  if (h < 180) els.shell.dataset.short = 'true';
  else delete els.shell.dataset.short;

  if (state.settingsOpen) {
    delete els.shell.dataset.fit;
    els.providerList.style.zoom = '';
    const sCols = w >= 740 ? 3 : w >= 480 ? 2 : 1;
    if (els.settingsGrid) {
      els.settingsGrid.style.setProperty('--settings-cols', String(sCols));
    }
    els.shell.dataset.settingsCols = String(sCols);
    updateOverflowBar();
    return;
  }

  delete els.shell.dataset.settingsCols;

  if (els.providerList.hidden) {
    delete els.shell.dataset.fit;
    els.providerList.style.zoom = '';
    els.overflowBar.hidden = true;
    return;
  }

  // Reset dynamic zoom before measuring natural layout
  els.providerList.style.zoom = '';
  els.overflowBar.hidden = true;

  const provCount = Math.max(1, els.providerList.children.length);
  const multiCount = els.providerList.querySelectorAll('.provider-card.has-multi-card').length;

  // 1. Horizontal column reflow
  const colMin = h < 230 ? 186 : 210;
  const maxColsByWidth = Math.max(1, Math.floor((w - 10) / colMin));
  const spanMulti = multiCount > 0 && h < 195 && maxColsByWidth >= (provCount + multiCount);
  const cols = spanMulti ? (provCount + multiCount) : Math.min(provCount, maxColsByWidth);
  els.providerList.style.setProperty('--cols', String(cols));

  if (spanMulti) els.shell.dataset.spanMulti = 'true';
  else delete els.shell.dataset.spanMulti;

  const perColWidth = (w - 16 - (cols - 1) * 6) / cols;
  if (!spanMulti && perColWidth >= 340) els.shell.dataset.wideSections = 'true';
  else delete els.shell.dataset.wideSections;

  // 2. Respect explicit Standard vs Compact density first; only escalate to micro inline
  //    when content genuinely overflows the window's real estate vertically.
  delete els.shell.dataset.fit;

  const availH = els.mainView.clientHeight;
  const neededNormal = els.mainView.scrollHeight;

  if (neededNormal > availH + 2) {
    // Engage compact micro layout if still overflowing
    els.shell.dataset.fit = 'micro';
    const neededMicro = els.mainView.scrollHeight;
    if (neededMicro > availH + 2 && availH > 40) {
      // Dynamically scale content down cleanly so ZERO models clip out of screen real estate
      const padH = parseFloat(getComputedStyle(els.mainView).paddingTop || '6') * 2;
      const listH = Math.max(1, els.providerList.scrollHeight);
      const targetH = Math.max(24, availH - padH - 2);
      const scale = Math.max(0.42, Math.min(1, targetH / listH));
      if (scale < 0.99) {
        els.providerList.style.zoom = String(Math.round(scale * 1000) / 1000);
        // Fine-tune once if zooming altered wrapping slightly
        if (els.mainView.scrollHeight > els.mainView.clientHeight + 2) {
          const refine = Math.max(0.38, Math.min(scale, scale * (els.mainView.clientHeight / els.mainView.scrollHeight) - 0.01));
          els.providerList.style.zoom = String(Math.round(refine * 1000) / 1000);
        }
      }
    }
  }

  // Only show overflow bar if even at 0.55x micro scale items still extend below
  updateOverflowBar();
}

function measureDesiredWindowHeight() {
  const topH = document.querySelector('.topbar').offsetHeight;
  els.overflowBar.hidden = true;

  if (state.settingsOpen) {
    const headerH = els.settingsHeader ? els.settingsHeader.offsetHeight : 0;
    const bodyScrollH = els.settingsBody ? els.settingsBody.scrollHeight : 0;
    const desired = topH + headerH + bodyScrollH + 2;
    updateOverflowBar();
    return desired;
  }

  const prevFit = els.shell.dataset.fit;
  const prevZoom = els.providerList.style.zoom;
  delete els.shell.dataset.fit;
  els.providerList.style.zoom = '';
  const bannerH = (els.updateBanner && !els.updateBanner.hidden) ? els.updateBanner.offsetHeight : 0;
  const padH = parseFloat(getComputedStyle(els.mainView).paddingTop || '8') * 2;
  const desired = topH + bannerH + els.providerList.scrollHeight + padH + 4;
  if (prevFit) els.shell.dataset.fit = prevFit;
  els.providerList.style.zoom = prevZoom;
  updateOverflowBar();
  return desired;
}

function requestFitHeight(auto = false) {
  if (auto && (state.settingsOpen || els.providerList.hidden)) return;
  if (!state.settingsOpen && els.providerList.hidden) return;
  const desired = measureDesiredWindowHeight();
  window.usageWatch.fitHeight(desired, { auto });
}

function scheduleAutoFit(force = false) {
  if (state.settingsOpen || els.providerList.hidden) return;
  if (!force && state.config?.ui?.autoFit === false) return;
  if (autoFitTimer) clearTimeout(autoFitTimer);
  autoFitTimer = setTimeout(() => {
    requestFitHeight(!force);
  }, 40);
}

async function runDiscover() {
  if (state.discovering) return;
  state.discovering = true;
  renderAcpSection();
  try {
    const disc = await window.usageWatch.discoverAcp(true);
    state.acpDiscovery = disc;
  } finally {
    state.discovering = false;
    renderAcpSection();
  }
}

function setSettingsOpen(open) {
  state.settingsOpen = Boolean(open);
  if (!state.settingsOpen) state.openTintPicker = null;
  els.settingsView.hidden = !state.settingsOpen;
  els.mainView.hidden = state.settingsOpen;
  els.btnSettings.classList.toggle('is-active', state.settingsOpen);
  els.btnSettings.setAttribute('aria-expanded', String(state.settingsOpen));
  if (state.settingsOpen && els.settingsBody) {
    els.settingsBody.scrollTop = 0;
  }
  renderClaimOverlay();
  renderUpdaterUi();
  updateSpaceAwareLayout();
  if (!state.settingsOpen) scheduleAutoFit();
}

function wireEvents() {
  els.btnPin.addEventListener('click', async () => {
    const next = await window.usageWatch.togglePin();
    state.config = next;
    applyConfigToDom(next);
  });

  els.btnRefresh.addEventListener('click', () => {
    window.usageWatch.refresh(true);
  });

  els.btnSettings.addEventListener('click', () => {
    setSettingsOpen(!state.settingsOpen);
  });

  els.btnSettingsClose.addEventListener('click', () => {
    setSettingsOpen(false);
  });

  els.btnHide.addEventListener('click', () => {
    window.usageWatch.hideToTray();
  });

  els.btnEmptyDiscover.addEventListener('click', async () => {
    await runDiscover();
  });

  els.btnEmptySettings.addEventListener('click', () => {
    setSettingsOpen(true);
  });

  els.btnAcpDiscover.addEventListener('click', () => {
    runDiscover();
  });

  if (els.btnCheckUpdates) {
    els.btnCheckUpdates.addEventListener('click', async () => {
      state.dismissedUpdateVersion = null;
      state.updater = await window.usageWatch.checkForUpdates();
      renderUpdaterUi();
    });
  }

  if (els.btnUpdateAction) {
    els.btnUpdateAction.addEventListener('click', () => {
      handlePrimaryUpdateAction();
    });
  }

  if (els.btnSettingsUpdate) {
    els.btnSettingsUpdate.addEventListener('click', () => {
      handlePrimaryUpdateAction();
    });
  }

  if (els.btnUpdateDismiss) {
    els.btnUpdateDismiss.addEventListener('click', () => {
      const u = state.updater;
      state.dismissedUpdateVersion = u?.status === 'error' ? '__error__' : (u?.latestVersion || '__dismissed__');
      renderUpdaterUi();
    });
  }

  els.btnScrollMore.addEventListener('click', () => {
    const scroller = state.settingsOpen ? els.settingsBody : els.mainView;
    if (!scroller) return;
    scroller.scrollBy({ top: Math.max(80, scroller.clientHeight * 0.75), behavior: 'smooth' });
  });

  els.btnFitHeight.addEventListener('click', () => {
    requestFitHeight();
  });

  if (els.topbarDrag) {
    els.topbarDrag.addEventListener('dblclick', () => {
      requestFitHeight();
    });
  }

  els.mainView.addEventListener('scroll', updateOverflowBar, { passive: true });
  if (els.settingsBody) {
    els.settingsBody.addEventListener('scroll', updateOverflowBar, { passive: true });
  }

  const resizeObserver = new ResizeObserver(() => {
    updateSpaceAwareLayout();
  });
  resizeObserver.observe(els.shell);

  document.querySelectorAll('.seg-btn').forEach((btn) => {
    btn.addEventListener('click', () => {
      const key = btn.dataset.setting;
      let val = btn.dataset.value;
      if (val === 'true') val = true;
      else if (val === 'false') val = false;
      const shouldRefit = key === 'compact' || key === 'perfectRate' || (key === 'autoFit' && val === true);
      saveConfigAuto({ ui: { [key]: val } }, true, shouldRefit);
    });
  });

  els.inputOpacity.addEventListener('input', () => {
    const pct = Number(els.inputOpacity.value);
    els.opacityVal.textContent = `${pct}%`;
    if (opacityDebounceTimer) clearTimeout(opacityDebounceTimer);
    opacityDebounceTimer = setTimeout(() => {
      saveConfigAuto({ ui: { opacity: pct / 100 } }, false);
    }, 120);
  });

  els.selectPoll.addEventListener('change', () => {
    saveConfigAuto({ ui: { pollSeconds: Number(els.selectPoll.value) } }, false);
  });

  els.checkLogin.addEventListener('change', () => {
    saveConfigAuto({ ui: { launchAtLogin: els.checkLogin.checked } }, false);
  });

  document.querySelectorAll('.corner-btn').forEach((btn) => {
    btn.addEventListener('click', () => {
      window.usageWatch.snapCorner(btn.dataset.corner);
    });
  });

  els.btnResetTints.addEventListener('click', () => {
    const providersPatch = {};
    for (const p of AUTO_PROVIDERS) {
      providersPatch[p.id] = { tint: p.defaultTint };
    }
    state.openTintPicker = null;
    saveConfigAuto({ ui: { providerTints: true }, providers: providersPatch }, true);
  });

  els.claimOverlay.addEventListener('click', (e) => {
    if (e.target === els.claimOverlay) closeClaimOverlay();
  });

  document.addEventListener('keydown', (e) => {
    if (e.key === 'Escape') {
      if (state.settingsOpen) setSettingsOpen(false);
      else if (state.openClaimProvider) closeClaimOverlay();
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'r') {
      e.preventDefault();
      window.usageWatch.refresh(true);
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'p') {
      e.preventDefault();
      window.usageWatch.togglePin();
    } else if ((e.ctrlKey || e.metaKey) && e.key === ',') {
      e.preventDefault();
      setSettingsOpen(!state.settingsOpen);
    }
  });

  window.usageWatch.onQuotaUpdate((snap) => {
    const prevCount = state.snapshot?.providers?.length || 0;
    state.snapshot = snap;
    if (snap && snap.activity) {
      state.activity = snap.activity;
    }
    renderProviders();
    if ((snap?.providers?.length || 0) !== prevCount) {
      scheduleAutoFit();
    }
  });

  window.usageWatch.onActivityUpdate((activity) => {
    state.activity = activity || {};
    applyActivityToDom();
  });

  window.usageWatch.onUpdaterState((updaterState) => {
    const prevVer = state.updater?.latestVersion;
    state.updater = updaterState;
    if (updaterState?.latestVersion && updaterState.latestVersion !== prevVer) {
      state.dismissedUpdateVersion = null;
    }
    renderUpdaterUi();
  });

  window.usageWatch.onConfigUpdate((cfg) => {
    state.config = cfg;
    applyConfigToDom(cfg);
    renderProviders();
  });

  window.usageWatch.onAcpUpdate((disc) => {
    state.acpDiscovery = disc;
    renderAcpSection();
  });

  window.usageWatch.onLoadingState((loading) => {
    state.loading = Boolean(loading);
    els.btnRefresh.classList.toggle('is-loading', state.loading);
  });
}

async function init() {
  wireEvents();
  const initial = await window.usageWatch.getState();
  state.config = initial.config;
  state.snapshot = initial.snapshot;
  state.activity = initial.activity || initial.snapshot?.activity || {};
  state.updater = initial.updater || null;
  state.acpDiscovery = initial.acpDiscovery || null;
  applyConfigToDom(state.config);
  renderProviders();
  renderUpdaterUi();
  scheduleAutoFit();
  setInterval(tickCountdowns, 1000);
}

init();
