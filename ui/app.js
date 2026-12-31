const AUTO_PROVIDERS = [
  { id: 'antigravity', label: 'Antigravity', shortLabel: 'Antigravity', defaultTint: '#60A5FA', billingUrl: 'https://one.google.com/settings', billingLabel: 'Google One' },
  { id: 'claude', label: 'Claude', shortLabel: 'Claude', defaultTint: '#E08B67', billingUrl: 'https://claude.ai/settings/billing', billingLabel: 'Claude Billing' },
  { id: 'codex', label: 'ChatGPT / Codex', shortLabel: 'Codex', defaultTint: '#4ADE80', billingUrl: 'https://chatgpt.com/#settings/Subscription', billingLabel: 'ChatGPT Billing' },
  { id: 'copilot', label: 'GitHub Copilot', shortLabel: 'Copilot', defaultTint: '#A78BFA', billingUrl: 'https://github.com/settings/billing', billingLabel: 'GitHub Billing' },
  { id: 'cursor', label: 'Cursor', shortLabel: 'Cursor', defaultTint: '#38BDF8', billingUrl: 'https://www.cursor.com/settings', billingLabel: 'Cursor Billing' }
];

const PING_ELIGIBLE_PROVIDERS = new Set(['codex', 'claude', 'antigravity']);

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
  platform: (window.usageWatch && window.usageWatch.platform) || 'win32',
  acpDiscovery: null,
  settingsOpen: false,
  whatsNewOpen: false,
  activeSettingsTab: 'accounts',
  tabScroll: {},
  openTintPicker: null,
  openSubModalProvider: null,
  openSubModalAccountKey: null,
  openClaimProvider: null,
  claimStatus: {}, // { [providerId]: { busy, ok, message, fallbackUrl } }
  pingStatus: {}, // { [providerType:accountKey]: { busy, ok, verificationState, message, needsAuth, checkedAt } }
  authFlow: null, // { providerType, busy, status, message, email, accountKey }
  probingAgent: null,
  discovering: false,
  rescanning: false,
  availableAccounts: [],
  addingAccountKey: null,
  retrying: false,
  refreshFailed: false,
  loading: false
};

let savedToastTimer = null;
let rescanStatusTimer = null;
let acpScanStatusTimer = null;
let authBannerTimer = null;
const pingDismissTimers = new Map();
const pingPendingUntil = new Map();
let opacityDebounceTimer = null;
let autoFitFrame = null;
let lastFittedHeight = null;
let initialFitPending = true;
let emptyLaunchFitted = false;
let checkoutReturnHeight = null;
let widgetHeightBeforeSettings = null;
let widthRefitTimer = null;
let lastObservedWidth = 0;
const reduceMotion = matchMedia('(prefers-reduced-motion: reduce)');
const clockFormat = new Intl.DateTimeFormat([], { hour: '2-digit', minute: '2-digit' });
const resetFormat = new Intl.DateTimeFormat([], { weekday: 'short', month: 'short', day: 'numeric' });
const shortFormat = new Intl.DateTimeFormat([], { month: 'short', day: 'numeric' });
// Match the calendar date used by the subscription resolver in all time zones.
const billingFormat = new Intl.DateTimeFormat('en-US', { month: 'short', day: 'numeric', timeZone: 'UTC' });

const fullBillingDate = new Intl.DateTimeFormat('en-US', { dateStyle: 'medium', timeZone: 'UTC' });

function billingDaysLeft(iso, now) {
  return (Date.parse(iso.slice(0, 10)) - calendarDay(now)) / 86400000;
}

function billingCountdown(iso, now) {
  const days = billingDaysLeft(iso, now);
  if (!Number.isFinite(days) || days < 0) return '';
  return days === 0 ? 'Today' : days + 'd';
}

function updateBillingCountdown(node, now) {
  const iso = node.dataset.subEndsAt;
  const days = billingDaysLeft(iso, now);
  setText(node, billingCountdown(iso, now));
  node.dataset.urgency = days <= 1 ? 'urgent' : days <= 5 ? 'soon' : 'normal';
}

function billingDate(iso) {
  const ms = Date.parse(iso);
  return Number.isFinite(ms) ? billingFormat.format(ms) : '';
}

function setText(node, value) {
  if (node.textContent !== value) node.textContent = value;
}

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
  subOverlay: document.getElementById('sub-overlay'),
  subSheet: document.getElementById('sub-sheet'),
  overflowBar: document.getElementById('overflow-bar'),
  overflowText: document.getElementById('overflow-text'),
  btnScrollMore: document.getElementById('btn-scroll-more'),
  btnFitHeight: document.getElementById('btn-fit-height'),
  btnEmptyRetry: document.getElementById('btn-empty-retry'),
  selectAlert: document.getElementById('select-alert'),
  checkUpdates: document.getElementById('check-updates'),
  btnEmptySettings: document.getElementById('btn-empty-settings'),
  settingsView: document.getElementById('settings-view'),
  settingsHeader: document.getElementById('settings-header'),
  settingsTabs: document.getElementById('settings-tabs'),
  settingsBody: document.getElementById('settings-body'),
  settingsGrid: document.getElementById('settings-grid'),
  autosaveNote: document.getElementById('autosave-note'),
  btnSettingsClose: document.getElementById('btn-settings-close'),
  inputOpacity: document.getElementById('input-opacity'),
  opacityVal: document.getElementById('opacity-val'),
  checkAutofit: document.getElementById('check-autofit'),
  checkMascot: document.getElementById('check-mascot'),
  mascotOptions: document.getElementById('mascot-options'),
  selectMascotChar: document.getElementById('select-mascot-char'),
  selectMascotPalette: document.getElementById('select-mascot-palette'),
  mascotPaletteDot: document.getElementById('mascot-palette-dot'),
  checkAgModels: document.getElementById('check-ag-models'),
  manageOverlay: document.getElementById('manage-overlay'),
  selectPoll: document.getElementById('select-poll'),
  checkLogin: document.getElementById('check-login'),
  providerToggles: document.getElementById('provider-toggles'),
  providerTintDrawer: document.getElementById('provider-tint-drawer'),
  btnAccountRescan: document.getElementById('btn-account-rescan'),
  rescanStatus: document.getElementById('rescan-status'),
  availableAccounts: document.getElementById('available-accounts'),
  accountPrompt: document.getElementById('account-prompt'),
  availableAccountsList: document.getElementById('available-accounts-list'),
  accountsMatrix: document.getElementById('accounts-matrix'),
  updateBanner: document.getElementById('update-banner'),
  updateBannerText: document.getElementById('update-banner-text'),
  btnUpdateAction: document.getElementById('btn-update-action'),
  btnUpdateDismiss: document.getElementById('btn-update-dismiss'),
  updateProgress: document.getElementById('update-progress'),
  updateProgressFill: document.getElementById('update-progress-fill'),
  appVersion: document.getElementById('app-version'),
  btnReleaseNotes: document.getElementById('release-notes'),
  btnCheckUpdates: document.getElementById('btn-check-updates'),
  updaterSettingsMsg: document.getElementById('updater-settings-msg'),
  btnSettingsUpdate: document.getElementById('btn-settings-update'),
  whatsNewView: document.getElementById('whats-new-view'),
  whatsNewHeader: document.getElementById('whats-new-header'),
  whatsNewBody: document.getElementById('whats-new-body'),
  whatsNewContent: document.getElementById('whats-new-content'),
  btnWhatsNewBack: document.getElementById('btn-whats-new-back'),
  btnWhatsNewClose: document.getElementById('btn-whats-new-close'),
  whatsNewVersion: document.getElementById('whats-new-version'),
  whatsNewStatus: document.getElementById('whats-new-status'),
  btnWhatsNewUpdate: document.getElementById('btn-whats-new-update'),
  whatsNewProgress: document.getElementById('whats-new-progress'),
  whatsNewProgressFill: document.getElementById('whats-new-progress-fill'),
  whatsNewList: document.getElementById('whats-new-list'),
  btnWhatsNewGithub: document.getElementById('btn-whats-new-github'),
  whatsNewLinkError: document.getElementById('whats-new-link-error'),
  btnAcpDiscover: document.getElementById('btn-acp-discover'),
  acpScanStatus: document.getElementById('acp-scan-status'),
  acpSummary: document.getElementById('acp-summary'),
  acpList: document.getElementById('acp-list'),
  removedAgents: document.getElementById('removed-agents'),
  removedAgentsCount: document.getElementById('removed-agents-count'),
  removedAgentsList: document.getElementById('removed-agents-list')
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

// The main process broadcasts config:updated for both renderer and tray actions.
async function saveConfigAuto(patch) {
  await window.usageWatch.updateConfig(patch);
  flashSaved();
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
  if (diffMs < 60000) return '<1m';
  if (diffMs >= 86400000) {
    const days = Math.floor(diffMs / 86400000);
    const hours = Math.floor(diffMs / 3600000) % 24;
    return hours ? days + 'd ' + hours + 'h' : days + 'd';
  }
  const totalMin = Math.ceil(diffMs / 60000);
  const hours = Math.floor(totalMin / 60);
  const mins = totalMin % 60;
  return hours ? hours + 'h ' + String(mins).padStart(2, '0') + 'm' : mins + 'm';
}

function formatClockTarget(resetIso) {
  if (!resetIso) return '';
  const d = new Date(resetIso);
  if (Number.isNaN(d.getTime())) return '';
  const now = new Date();
  const sameDay = d.toDateString() === now.toDateString();
  const timeStr = clockFormat.format(d);
  if (sameDay) return `Resets today at ${timeStr}`;
  const dateStr = resetFormat.format(d);
  return `Resets ${dateStr}, ${timeStr}`;
}

function formatShortDate(iso) {
  if (!iso) return '';
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return '';
  return shortFormat.format(d);
}

const TICKET_WARN_MS = 24 * 3600 * 1000;
const TICKET_URGENT_MS = 6 * 3600 * 1000;

function formatTicketExpiry(expiresIso, now = Date.now()) {
  if (!expiresIso) return null;
  const target = new Date(expiresIso).getTime();
  if (!Number.isFinite(target)) return null;
  const diffMs = target - now;
  const expiringSoon = diffMs <= TICKET_WARN_MS;
  const urgent = diffMs <= TICKET_URGENT_MS;
  let text = '0m';
  if (diffMs > 0) {
    const totalMin = Math.floor(diffMs / 60000);
    if (totalMin < 60) {
      text = `${Math.max(1, totalMin)}m`;
    } else {
      const totalHours = Math.floor(totalMin / 60);
      if (totalHours < 24) {
        text = `${totalHours}h`;
      } else {
        text = `${Math.floor(totalHours / 24)}d`;
      }
    }
  }
  return { text, diffMs, expiringSoon, urgent };
}

function formatPct(value) {
  if (value === null || value === undefined || !Number.isFinite(value)) return '--';
  return `${Math.round(value)}%`;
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
  const baseId = provId.includes(':') ? provId.split(':')[0] : provId;
  return state.config.providers?.[baseId]?.tint || '';
}

function glyph(name, size = 14) {
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('class', 'glyph');
  svg.setAttribute('aria-hidden', 'true');
  svg.style.width = svg.style.height = size + 'px';
  const use = document.createElementNS(ns, 'use');
  use.setAttribute('href', 'media/icons.svg#' + name);
  svg.appendChild(use);
  return svg;
}

const providerMarks = {
  antigravity: 'antigravity-color',
  claude: 'claude-color',
  codex: 'openai',
  copilot: 'githubcopilot',
  cursor: 'cursor'
};

function providerMark(id, fallback) {
  const file = providerMarks[id];
  if (!file && fallback) return createLogoNode(fallback);
  const mark = document.createElement('span');
  mark.className = 'provider-logo';
  mark.setAttribute('aria-hidden', 'true');
  if (file) {
    const url = 'url("media/' + file + '.svg")';
    if (file.endsWith('-color')) {
      mark.style.backgroundImage = url;
      mark.style.maskImage = url;
    } else {
      mark.style.maskImage = url;
      mark.style.backgroundColor = 'currentColor';
    }
  } else {
    mark.appendChild(glyph('bot', 16));
  }
  return mark;
}

let activeDrag = null; // { kind: 'provider' | 'account', providerType, accountKey }

function clearDropIndicators() {
  document.querySelectorAll('.drop-before, .drop-after, .drop-left, .drop-right').forEach((el) => {
    el.classList.remove('drop-before', 'drop-after', 'drop-left', 'drop-right');
  });
}

function reorderList(ids, draggedId, targetId, position) {
  const list = ids.filter((id) => id !== draggedId);
  const idx = list.indexOf(targetId);
  if (idx === -1) return [...list, draggedId];
  const insertAt = (position === 'after' || position === 'right') ? idx + 1 : idx;
  list.splice(insertAt, 0, draggedId);
  return list;
}

function hideProviderInstantly(providerType) {
  if (!providerType) return;
  if (state.snapshot && Array.isArray(state.snapshot.providers)) {
    state.snapshot = {
      ...state.snapshot,
      providers: state.snapshot.providers.filter((p) => (p.providerType || p.id) !== providerType)
    };
  }
  if (state.config?.providers?.[providerType]) {
    state.config = {
      ...state.config,
      providers: {
        ...state.config.providers,
        [providerType]: { ...state.config.providers[providerType], enabled: false }
      }
    };
  }
  renderProviders();
  saveConfigAuto(providerPatch(providerType, false));
}

function getAccountsForProvider(providerType) {
  const list = [];
  const seen = new Set();
  for (const a of (state.snapshot?.accounts || [])) {
    if (!a || a.providerType !== providerType || !a.accountKey) continue;
    if (seen.has(a.accountKey)) continue;
    seen.add(a.accountKey);
    list.push({ ...a });
  }
  for (const p of (state.snapshot?.providers || [])) {
    if ((p.providerType || p.id) !== providerType || !p.accountKey) continue;
    if (seen.has(p.accountKey)) {
      const current = list.find(a => a.accountKey === p.accountKey);
      current.label = p.accountLabel;
      if (p.supportsPing !== undefined) current.supportsPing = p.supportsPing;
      if (p.hasPersistentSession !== undefined) current.hasPersistentSession = p.hasPersistentSession;
      if (p.sessionAuthError !== undefined) current.sessionAuthError = p.sessionAuthError;
      continue;
    }
    seen.add(p.accountKey);
    list.push({
      providerType,
      accountKey: p.accountKey,
      email: p.accountEmail || null,
      label: p.accountLabel,
      alias: p.hasNickname ? p.accountLabel : '',
      sourceLabel: p.accountSource || '',
      supportsPing: p.supportsPing,
      hasPersistentSession: p.hasPersistentSession,
      sessionAuthError: p.sessionAuthError || null
    });
  }
  return list;
}

function accountPingKey(providerType, accountKey) {
  return `${providerType}:${accountKey || 'default'}`;
}

function getPingState(providerType, accountKey) {
  return state.pingStatus[accountPingKey(providerType, accountKey)] || null;
}

function pingViewFor(p) {
  const pType = p.providerType || (p.id?.includes(':') ? p.id.split(':')[0] : p.id);
  const st = getPingState(pType, p.accountKey);
  if (!st) return null;
  const signingIn = Boolean(st.needsAuth && state.authFlow?.busy && state.authFlow.providerType === pType);
  return [st.busy, st.verificationState, st.message, st.ok, st.needsAuth, signingIn];
}

function normalizeResetIso(val) {
  if (!val) return null;
  if (typeof val === 'number' && Number.isFinite(val)) return new Date(val).toISOString();
  if (typeof val === 'string' && /^\d+$/.test(val)) {
    const n = Number(val);
    return Number.isFinite(n) ? new Date(n).toISOString() : null;
  }
  const ms = Date.parse(val);
  return Number.isFinite(ms) ? new Date(ms).toISOString() : null;
}

function isFiveHourBucket(b) {
  if (!b) return false;
  if (b.windowSeconds === 18000) return true;
  const id = String(b.id || '');
  const lbl = String(b.label || '');
  return /^(?:codex-primary|claude-5h|gemini-5h|5h)$/i.test(id) || /^5\s*(?:h|hr|hour)/i.test(lbl);
}

function findAccount5hResetAt(providerType, accountKey) {
  const key = accountKey || 'default';
  const card = (state.snapshot?.providers || []).find((p) => {
    const pt = p.providerType || (p.id?.includes(':') ? p.id.split(':')[0] : p.id);
    return pt === providerType && (p.accountKey || 'default') === key;
  });
  for (const sec of card?.sections || []) {
    for (const b of sec.buckets || []) {
      if (isFiveHourBucket(b) && b.resetAt) return normalizeResetIso(b.resetAt) || b.resetAt;
    }
  }
  return null;
}

function applyPingAfterToSnapshot(providerType, accountKey, after) {
  const resetIso = normalizeResetIso(after?.resetAt ?? after?.resetAtMs);
  if (!resetIso || !state.snapshot?.providers) return;
  const key = accountKey || 'default';
  for (const p of state.snapshot.providers) {
    const pt = p.providerType || (p.id?.includes(':') ? p.id.split(':')[0] : p.id);
    if (pt !== providerType || (p.accountKey || 'default') !== key) continue;
    for (const sec of p.sections || []) {
      for (const b of sec.buckets || []) {
        if (!isFiveHourBucket(b)) continue;
        if (!b.resetAt || Date.parse(b.resetAt) <= Date.now()) b.resetAt = resetIso;
        if (typeof after.remainingPct === 'number' && Number.isFinite(after.remainingPct)) {
          b.remainingPct = after.remainingPct;
          b.usedPct = typeof after.usedPct === 'number' ? after.usedPct : Math.max(0, 100 - after.remainingPct);
          b.pendingSync = false;
        }
        return;
      }
    }
  }
}

function formatPingFeedbackMessage(res, countdown) {
  if (!res || !res.ok || res.verificationState === 'failed') {
    return res?.error || res?.message || 'Could not send request.';
  }
  if (res.message) return res.message;
  if (res.verificationState === 'started') {
    return countdown
      ? `Request sent · 5h timer started (${countdown})`
      : 'Request sent · 5h timer started';
  }
  if (res.verificationState === 'already_active') {
    return countdown
      ? `Request sent · 5h timer active (${countdown})`
      : 'Request sent · 5h timer active';
  }
  return 'Request sent · timer syncing…';
}

function refreshPingViews() {
  renderProviders();
  if (state.settingsOpen && state.config && !document.activeElement?.matches('.va-nick-input:focus')) {
    applyConfigToDom(state.config);
    fitSettings();
  }
  scheduleAutoFit();
}

function dismissPingFeedback(key) {
  if (pingDismissTimers.has(key)) {
    clearTimeout(pingDismissTimers.get(key));
    pingDismissTimers.delete(key);
  }
  if (!state.pingStatus[key]) return;
  const next = { ...state.pingStatus };
  delete next[key];
  state.pingStatus = next;
  refreshPingViews();
}

function schedulePingDismiss(key, delayMs = 12000) {
  if (pingDismissTimers.has(key)) clearTimeout(pingDismissTimers.get(key));
  pingDismissTimers.set(key, setTimeout(() => {
    pingDismissTimers.delete(key);
    if (state.pingStatus[key] && !state.pingStatus[key].busy) {
      const next = { ...state.pingStatus };
      delete next[key];
      state.pingStatus = next;
      refreshPingViews();
    }
  }, delayMs));
}

async function triggerAccountPing(providerType, accountKey) {
  if (!providerType) return;
  const normKey = accountKey || 'default';
  const key = accountPingKey(providerType, normKey);
  if (state.pingStatus[key]?.busy) return;
  const liveCard = findLiveCard(providerType, normKey);
  if (liveCard) {
    const lock = pingLockState(liveCard, state.pingStatus[key], Date.now());
    if (lock && (lock.timerActive || lock.pendingLocked || lock.exhausted)) return;
  }
  if (pingDismissTimers.has(key)) {
    clearTimeout(pingDismissTimers.get(key));
    pingDismissTimers.delete(key);
  }
  state.pingStatus = {
    ...state.pingStatus,
    [key]: {
      busy: true,
      ok: null,
      verificationState: 'sending',
      message: 'Sending request & verifying 5h timer…',
      needsAuth: false,
      checkedAt: Date.now()
    }
  };
  refreshPingViews();

  if (typeof window.usageWatch?.pingAccount !== 'function') {
    state.pingStatus = {
      ...state.pingStatus,
      [key]: {
        busy: false,
        ok: false,
        verificationState: 'failed',
        message: 'Send Request is unavailable in this build.',
        needsAuth: false,
        checkedAt: Date.now()
      }
    };
    schedulePingDismiss(key, 12000);
    refreshPingViews();
    return;
  }

  let res;
  window.UsageWatchMascot?.onPing(providerType);
  try {
    res = await window.usageWatch.pingAccount(providerType, normKey);
  } catch (err) {
    res = { ok: false, verificationState: 'failed', error: err?.message || 'Request failed.' };
  }

  const ok = Boolean(res?.ok && res?.verificationState !== 'failed');
  if (ok && res?.after) {
    applyPingAfterToSnapshot(providerType, normKey, res.after);
  }
  const resetIso = normalizeResetIso(res?.after?.resetAt ?? res?.after?.resetAtMs)
    || findAccount5hResetAt(providerType, normKey);
  const countdown = resetIso ? formatCountdown(resetIso, Date.now()) : '';
  const vState = !ok
    ? 'failed'
    : (res.verificationState || (res.timerVerified ? 'started' : 'pending_delay'));

  const checkedAt = Date.now();
  if (vState === 'pending_delay') {
    pingPendingUntil.set(key, checkedAt + 60_000);
  } else {
    pingPendingUntil.delete(key);
  }
  state.pingStatus = {
    ...state.pingStatus,
    [key]: {
      busy: false,
      ok,
      verificationState: vState,
      message: formatPingFeedbackMessage(res, countdown),
      needsAuth: Boolean(!ok && res?.needsAuth),
      checkedAt
    }
  };
  schedulePingDismiss(key, 12000);
  refreshPingViews();
}

const PING_TIMER_MAX_MS = 18_900_000;

// Mirrors score_five_hour_bucket in src/core/account_ping.rs.
function pingBucketScore(b) {
  const id = String(b?.id || '').trim().toLowerCase();
  const label = String(b?.label || '').trim().toLowerCase();
  const ws = Number.isFinite(Number(b?.windowSeconds)) && b?.windowSeconds !== null && b?.windowSeconds !== ''
    ? Math.round(Number(b.windowSeconds)) : null;
  if (id.includes('weekly') || id.includes('week') || id.includes('7d') || label.includes('weekly') ||
      id.includes('monthly') || label.includes('monthly')) return 0;
  if (id === 'codex-primary' || id === 'claude-5h' || id === 'gemini-5h') {
    return ws !== null && ws > 21600 ? 0 : 3;
  }
  if (ws !== null && ws >= 17400 && ws <= 18600) return 2;
  if (id.includes('5h') || label.includes('5h') || label.includes('five hour')) return 1;
  return 0;
}

function getAccount5hWindow(prov, now = Date.now()) {
  let bucket = null;
  let best = 0;
  for (const sec of prov?.sections || []) {
    for (const b of sec.buckets || []) {
      const score = pingBucketScore(b);
      if (score > best) { best = score; bucket = b; }
    }
  }
  if (prov?.sections?.length > 0 && !bucket) return null;
  const iso = bucket?.resetAt ? normalizeResetIso(bucket.resetAt) : null;
  const resetAtMs = iso ? Date.parse(iso) : null;
  const timerActive = Boolean(bucket && resetAtMs !== null && resetAtMs > now &&
    resetAtMs - now <= PING_TIMER_MAX_MS &&
    !bucket.expiredWindow && !bucket.estimatedReset);
  const unexpiredOrNoReset = resetAtMs === null || resetAtMs > now;
  const bucketExhausted = Boolean(
    bucket && !bucket.expiredWindow && !bucket.estimatedReset && unexpiredOrNoReset && (
      (Number.isFinite(bucket.remainingPct) && (bucket.remainingPct <= 0 || Math.round(bucket.remainingPct) <= 0)) ||
      (Number.isFinite(bucket.usedPct) && bucket.usedPct >= 100)
    )
  );
  const pause = pauseWindow(prov, now);
  const exhausted = Boolean(bucketExhausted || pause);
  const pauseResetMs = pause?.resetAt ? Date.parse(pause.resetAt) : null;
  return { has5h: Boolean(bucket), bucket, resetAtMs, timerActive, exhausted, bucketExhausted, pauseResetMs };
}

function pingLockState(prov, st, now = Date.now()) {
  const win = getAccount5hWindow(prov, now);
  if (!win) return null;
  const pType = prov?.providerType || (prov?.id?.includes(':') ? prov.id.split(':')[0] : prov?.id);
  const key = accountPingKey(pType, prov?.accountKey);
  const isBusy = Boolean(st?.busy);
  const statusUntil = (!isBusy && st?.ok && st.verificationState === 'pending_delay')
    ? (st.checkedAt || 0) + 60_000 : 0;
  const mapUntil = pingPendingUntil.get(key) || 0;
  if (mapUntil > 0 && mapUntil <= now) pingPendingUntil.delete(key);
  const pendingUntilMs = Math.max(statusUntil, mapUntil);
  const pendingLocked = Boolean(!isBusy && pendingUntilMs > now);
  return { ...win, isBusy, pendingLocked, pendingUntilMs };
}

function pingLockView(prov, now = Date.now()) {
  const pType = prov?.providerType || (prov?.id?.includes(':') ? prov.id.split(':')[0] : prov?.id);
  const lock = pingLockState(prov, getPingState(pType, prov?.accountKey), now);
  if (!lock) return null;
  return [lock.has5h, lock.timerActive, lock.resetAtMs, lock.exhausted, lock.pendingLocked];
}

function findLiveCard(providerType, accountKey) {
  const key = accountKey || 'default';
  return (state.snapshot?.providers || []).find((p) => {
    const pt = p.providerType || (p.id?.includes(':') ? p.id.split(':')[0] : p.id);
    return pt === providerType && (p.accountKey || 'default') === key;
  }) || null;
}

function pingClock(ms) {
  return new Date(ms).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' });
}

function decoratePingButton(btn, baseClass, lock, st, { needsSession, authErr, name }) {
  const isBusy = Boolean(lock.isBusy);
  let cls = '';
  let icon = 'zap';
  let tip;
  let hint;
  let disabled = true;
  let unlockMs = null;
  let locked = false;
  if (isBusy) {
    cls = 'is-busy'; icon = 'refresh-cw';
    tip = 'Sending request…'; hint = 'Verifying 5h timer';
  } else if (lock.timerActive) {
    cls = 'is-timer-active'; locked = true; unlockMs = lock.resetAtMs;
    tip = lock.bucketExhausted ? '5h limit reached' : '5h timer active';
    hint = `Resets at ${pingClock(lock.resetAtMs)} · unlocks after reset`;
  } else if (lock.pendingLocked) {
    cls = 'is-pending-lock'; unlockMs = lock.pendingUntilMs || ((st?.checkedAt || 0) + 60_000);
    tip = 'Request sent'; hint = 'Waiting for 5h timer to sync';
  } else if (lock.exhausted) {
    cls = 'is-timer-active'; locked = true;
    if (lock.pauseResetMs !== null && Number.isFinite(lock.pauseResetMs) && lock.pauseResetMs > Date.now()) {
      unlockMs = lock.pauseResetMs;
    }
    tip = '5h limit reached'; hint = 'Unlocks after reset';
  } else if (needsSession) {
    cls = 'is-needs-auth'; disabled = false;
    tip = 'Send request'; hint = authErr || 'Sign in to enable Send Request';
  } else {
    cls = 'is-ready'; icon = 'zap-filled'; disabled = false;
    tip = 'Send request'; hint = 'Start 5h timer';
  }
  btn.className = `${baseClass} ${cls}`;
  btn.disabled = disabled;
  if (locked) btn.dataset.pingLocked = 'true';
  if (unlockMs !== null && Number.isFinite(unlockMs)) btn.dataset.unlockMs = String(unlockMs);
  btn.setAttribute('aria-label', name ? `${tip} for ${name}` : tip);
  btn.setAttribute('aria-busy', String(isBusy));
  btn.dataset.tip = tip;
  btn.dataset.hint = hint;
  btn.appendChild(glyph(icon, 12));
}

function buildAccountPingButton(prov) {
  if (prov?.supportsPing !== true) return null;
  const pType = prov.providerType || (prov.id?.includes(':') ? prov.id.split(':')[0] : prov.id);
  const acctKey = prov.accountKey || 'default';
  const st = getPingState(pType, acctKey);
  const lock = pingLockState(prov, st, Date.now());
  if (!lock) return null;
  const needsSession = prov.hasPersistentSession === false || Boolean(prov.sessionAuthError);

  const btn = document.createElement('button');
  btn.type = 'button';
  btn.dataset.action = 'ping-account';
  btn.dataset.providerType = pType;
  btn.dataset.accountKey = acctKey;
  decoratePingButton(btn, 'account-ping-btn', lock, st, { needsSession, authErr: prov.sessionAuthError });
  return btn;
}

function buildPingFeedbackStrip(prov) {
  if (prov?.supportsPing !== true) return null;
  const pType = prov.providerType || (prov.id?.includes(':') ? prov.id.split(':')[0] : prov.id);
  const acctKey = prov.accountKey || 'default';
  const key = accountPingKey(pType, acctKey);
  const st = state.pingStatus[key];
  if (!st) return null;

  const isSending = Boolean(st.busy);
  const isVerified = Boolean(!isSending && st.ok && (st.verificationState === 'started' || st.verificationState === 'already_active'));
  const isPending = Boolean(!isSending && st.ok && st.verificationState === 'pending_delay');
  const isError = Boolean(!isSending && !st.ok);

  const strip = document.createElement('div');
  strip.className = `ping-feedback${isSending ? ' is-sending' : isVerified ? ' is-verified' : isPending ? ' is-pending' : ' is-error'}`;
  strip.dataset.pingState = isSending ? 'sending' : (st.verificationState || 'done');
  strip.setAttribute('role', 'status');
  strip.setAttribute('aria-live', 'polite');

  const iconName = isSending ? 'refresh-cw' : isVerified ? 'check' : isPending ? 'clock-3' : 'triangle-alert';
  strip.appendChild(glyph(iconName, 12));

  const txt = document.createElement('span');
  txt.className = 'ping-feedback-text';
  txt.textContent = st.message;
  strip.appendChild(txt);

  if (isError && st.needsAuth) {
    const signingIn = Boolean(state.authFlow?.busy && state.authFlow.providerType === pType);
    const signInBtn = document.createElement('button');
    signInBtn.type = 'button';
    signInBtn.className = 'ping-signin-btn';
    signInBtn.disabled = Boolean(state.authFlow?.busy);
    signInBtn.dataset.action = 'signin-provider';
    signInBtn.dataset.providerType = pType;
    signInBtn.textContent = signingIn ? 'Signing in…' : 'Sign in';
    strip.appendChild(signInBtn);
  }

  if (!isSending) {
    const closeBtn = document.createElement('button');
    closeBtn.type = 'button';
    closeBtn.className = 'ping-feedback-close';
    closeBtn.dataset.action = 'dismiss-ping';
    closeBtn.dataset.pingKey = key;
    closeBtn.setAttribute('aria-label', 'Dismiss request verification');
    closeBtn.appendChild(glyph('x', 11));
    strip.appendChild(closeBtn);
  }

  return strip;
}

function syncAuthFlowUi() {
  renderProviders();
  if (state.settingsOpen && state.config && !document.activeElement?.matches('.va-nick-input:focus')) {
    applyConfigToDom(state.config);
    fitSettings();
  }
}

function scheduleAuthFlowClear(delayMs = 6000) {
  if (authBannerTimer) clearTimeout(authBannerTimer);
  authBannerTimer = setTimeout(() => {
    authBannerTimer = null;
    if (state.authFlow && !state.authFlow.busy) {
      state.authFlow = null;
      syncAuthFlowUi();
    }
  }, delayMs);
}

async function startProviderSignIn(providerType) {
  if (!providerType || state.authFlow?.busy) return;
  if (authBannerTimer) {
    clearTimeout(authBannerTimer);
    authBannerTimer = null;
  }
  state.authFlow = {
    providerType,
    busy: true,
    status: 'waiting',
    message: 'Waiting for browser sign-in…',
    email: null,
    accountKey: null
  };
  syncAuthFlowUi();

  if (typeof window.usageWatch?.signInAccount !== 'function') {
    state.authFlow = {
      providerType,
      busy: false,
      status: 'error',
      message: 'Browser sign-in is unavailable in this build.',
      email: null,
      accountKey: null
    };
    scheduleAuthFlowClear(8000);
    syncAuthFlowUi();
    return;
  }

  try {
    const res = await window.usageWatch.signInAccount(providerType);
    if (!state.authFlow || (!state.authFlow.busy && state.authFlow.status === 'cancelled')) {
      return;
    }
    if (res?.ok) {
      const who = res.label || res.email || 'account';
      state.authFlow = {
        providerType,
        busy: false,
        status: 'success',
        message: `Signed in ${who}`,
        email: res.email || null,
        accountKey: res.accountKey || null
      };
      const nextPings = { ...state.pingStatus };
      let cleared = false;
      for (const k of Object.keys(nextPings)) {
        if (k.startsWith(providerType + ':') && nextPings[k]?.needsAuth) {
          delete nextPings[k];
          cleared = true;
        }
      }
      if (cleared) state.pingStatus = nextPings;
      flashSaved();
      scheduleAuthFlowClear(6000);
    } else if (res?.cancelled) {
      state.authFlow = {
        providerType,
        busy: false,
        status: 'cancelled',
        message: res?.message || 'Sign-in cancelled.',
        email: null,
        accountKey: null
      };
      scheduleAuthFlowClear(3500);
    } else {
      const errMsg = res?.error || res?.message || 'Sign-in failed.';
      state.authFlow = {
        providerType,
        busy: false,
        status: 'error',
        message: errMsg,
        email: null,
        accountKey: null
      };
      if (!state.settingsOpen) {
        const nextPings = { ...state.pingStatus };
        let updated = false;
        for (const k of Object.keys(nextPings)) {
          if (k.startsWith(providerType + ':') && nextPings[k]?.needsAuth) {
            nextPings[k] = { ...nextPings[k], message: errMsg };
            updated = true;
          }
        }
        if (updated) state.pingStatus = nextPings;
      }
      scheduleAuthFlowClear(10000);
    }
  } catch (err) {
    if (!state.authFlow || (!state.authFlow.busy && state.authFlow.status === 'cancelled')) {
      return;
    }
    const msg = String(err?.message || err || '');
    const cancelled = /cancel/i.test(msg);
    state.authFlow = {
      providerType,
      busy: false,
      status: cancelled ? 'cancelled' : 'error',
      message: cancelled ? 'Sign-in cancelled.' : (msg || 'Sign-in failed.'),
      email: null,
      accountKey: null
    };
    scheduleAuthFlowClear(cancelled ? 3500 : 10000);
  }
  syncAuthFlowUi();
}

async function cancelProviderSignIn() {
  if (authBannerTimer) {
    clearTimeout(authBannerTimer);
    authBannerTimer = null;
  }
  if (state.authFlow) {
    state.authFlow = {
      ...state.authFlow,
      busy: false,
      status: 'cancelled',
      message: 'Sign-in cancelled.'
    };
    scheduleAuthFlowClear(3000);
    syncAuthFlowUi();
  }
  try {
    await window.usageWatch?.cancelSignIn?.();
  } catch {}
}

function buildAuthFlowBanner() {
  const af = state.authFlow;
  if (!af) return null;
  const isWaiting = Boolean(af.busy);
  const isOk = !isWaiting && af.status === 'success';
  const isError = !isWaiting && af.status === 'error';

  const banner = document.createElement('div');
  banner.className = `va-auth-banner${isWaiting ? ' is-waiting' : isOk ? ' is-ok' : isError ? ' is-error' : ' is-cancelled'}`;
  banner.dataset.authProvider = af.providerType || '';
  banner.dataset.authStatus = af.status || '';
  banner.setAttribute('role', 'status');
  banner.setAttribute('aria-live', 'polite');

  const iconName = isWaiting ? 'refresh-cw' : isOk ? 'check' : isError ? 'triangle-alert' : 'x';
  banner.appendChild(glyph(iconName, 12));

  const msg = document.createElement('span');
  msg.className = 'va-auth-msg';
  msg.textContent = af.message || (isWaiting ? 'Waiting for browser sign-in…' : '');
  banner.appendChild(msg);

  if (isWaiting) {
    const cancelBtn = document.createElement('button');
    cancelBtn.type = 'button';
    cancelBtn.className = 'va-auth-cancel';
    cancelBtn.dataset.action = 'cancel-signin';
    cancelBtn.textContent = 'Cancel';
    banner.appendChild(cancelBtn);
  } else {
    const closeBtn = document.createElement('button');
    closeBtn.type = 'button';
    closeBtn.className = 'va-auth-dismiss';
    closeBtn.dataset.action = 'dismiss-auth';
    closeBtn.setAttribute('aria-label', 'Dismiss sign-in status');
    closeBtn.appendChild(glyph('x', 11));
    banner.appendChild(closeBtn);
  }
  return banner;
}

function getShortChipLabel(p) {
  if (p.id === 'codex') return 'Codex';
  if (p.id === 'copilot') return 'Copilot';
  return p.label;
}

function buildMatrixDateButton(provider, saved, onClick) {
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = 'matrix-date-pill';
  const live = provider?.subscription;
  const sub = live?.status === 'past_due' ? live : resolveManualDateWindow(saved) || live;
  if (sub?.status === 'past_due') {
    btn.textContent = 'Due';
    btn.classList.add('is-overdue');
  } else if (sub?.endsAt) {
    const renews = sub.willRenew === true && sub.status === 'active';
    const ends = sub.willRenew === false || sub.status === 'canceling';
    btn.textContent = (renews ? '↻ ' : ends ? '⊘ ' : '') + billingDate(sub.endsAt);
    btn.classList.add(renews ? 'is-ok' : ends ? 'is-warn' : 'is-set');
  } else {
    btn.textContent = provider?.plan === 'Free' ? 'Free' : '+ Date';
  }
  if (sub) billingTip(btn, sub);
  else btn.dataset.tip = 'Set subscription dates';
  btn.addEventListener('click', onClick);
  return btn;
}

function syncOpacityTrack(pct) {
  if (!els.inputOpacity) return;
  const clamped = Math.max(20, Math.min(100, Number(pct) || 100));
  const ratio = ((clamped - 20) / 80) * 100;
  els.inputOpacity.style.setProperty('--pct', `${ratio.toFixed(1)}%`);
}

function setActiveSettingsTab(tabId) {
  const valid = ['accounts', 'preferences', 'agents', 'about'];
  const next = valid.includes(tabId) ? tabId : 'accounts';
  if (state.settingsOpen && !els.settingsView.hidden && next !== state.activeSettingsTab) {
    state.tabScroll[state.activeSettingsTab] = els.settingsBody.scrollTop;
  }
  const direction = valid.indexOf(next) - valid.indexOf(state.activeSettingsTab);
  els.settingsGrid.style.setProperty('--offset', (Math.sign(direction) * 5) + 'px');
  state.activeSettingsTab = next;
  if (next === 'about' && state.settingsOpen && !els.settingsView.hidden) {
    updateFeedbackInvitation();
  }
  if (direction && state.openTintPicker) {
    state.openTintPicker = null;
    applyConfigToDom(state.config);
  }
  if (els.settingsTabs) {
    els.settingsTabs.querySelectorAll('.settings-tab[data-settings-tab]').forEach((btn) => {
      const active = btn.dataset.settingsTab === next;
      btn.tabIndex = active ? 0 : -1;
      btn.classList.toggle('is-active', active);
      btn.setAttribute('aria-selected', String(active));
    });
  }
  for (const id of valid) {
    const pane = document.getElementById(`tab-pane-${id}`);
    if (pane) pane.hidden = id !== next;
  }
  els.settingsBody.scrollTop = state.tabScroll[next] || 0;
  if (state.settingsOpen) {
    updateOverflowBar();
  }
}

function providerPatch(id, enabled) {
  return id.startsWith('acp:')
    ? { acp: { enabledAgents: { [id.slice(4)]: enabled } } }
    : { providers: { [id]: { enabled } } };
}

function accountName(account) {
  return account.alias || account.label || account.email?.split('@')[0] || String(account.accountKey).split('@')[0];
}

function changeList(key, id, add, patch = {}) {
  const ids = new Set(state.config.ui[key] || []);
  if (add) ids.add(id);
  else ids.delete(id);
  state.config.ui[key] = [...ids];
  state.openTintPicker = null;
  return saveConfigAuto({ ...patch, ui: { [key]: [...ids] } });
}

function visibilityButton(provider, key, label, className) {
  const id = provider + ':' + key;
  const hidden = state.config.ui.hiddenAccounts?.includes(id);
  const button = actionButton((hidden ? 'Show ' : 'Hide ') + label + ' on dashboard',
    hidden ? 'eye' : 'eye-off', className, () => {
      if (!hidden) skippedSessions.add(id);
      changeList('hiddenAccounts', id, !hidden);
    });
  button.classList.toggle('is-hidden-account', Boolean(hidden));
  button.dataset.tip = hidden ? 'Show on dashboard' : 'Hide from dashboard';
  if (!hidden) button.dataset.hint = 'Restore in Accounts';
  return button;
}

function actionButton(label, icon, className, action) {
  const button = document.createElement('button');
  button.type = 'button';
  button.className = className;
  button.setAttribute('aria-label', label);
  button.dataset.tip = label;
  button.appendChild(glyph(icon, 14));
  button.addEventListener('click', action);
  return button;
}

function addAccountActions(container, provider, account = null) {
  const name = account ? accountName(account) : provider.shortLabel || provider.label;
  const swap = actionButton('Replace ' + name, 'swap-horizontal', 'va-replace',
    () => openManagement('replace', provider, account));
  const remove = actionButton('Remove ' + name, account ? 'trash' : 'x', 'va-remove', () => {
    if (account) openManagement('remove', provider, account);
    else hideProviderInstantly(provider.id);
  });
  swap.dataset.tip = account ? 'Replace account' : 'Replace provider';
  remove.dataset.tip = account ? 'Remove account' : 'Remove provider';
  remove.dataset.hint = account ? 'Only from Usage Watch' : 'Re-enable in Settings';
  container.append(swap, remove);
}

const manage = {
  title: document.getElementById('manage-title'),
  description: document.getElementById('manage-description'),
  options: document.getElementById('manage-options'),
  status: document.getElementById('manage-status'),
  submit: document.getElementById('manage-submit')
};

let management = null;

function closeManagement() {
  if (manage.submit.disabled) return;
  management = null;
  els.manageOverlay.hidden = true;
}

function removedFor(id) {
  return (state.snapshot?.removedAccounts || []).filter(a => a.providerType === id);
}

function openManagement(mode, provider, account = null) {
  const name = account ? accountName(account) : provider.label;
  const choices = [];
  const { id } = provider;
  const restoring = mode === 'restore';
  const removing = mode === 'remove';
  management = { mode, provider, account, choices };
  manage.title.textContent = restoring ? 'Reconnect ' + name : (removing ? 'Remove ' : 'Replace ') + name;
  manage.status.textContent = '';
  manage.options.replaceChildren();
  manage.options.setAttribute('aria-label', restoring ? 'Account to reconnect' : 'Replacement');
  if (restoring) {
    for (const a of removedFor(id)) choices.push({ key: a.accountKey, label: accountName(a) });
    manage.description.textContent = 'Allow Usage Watch to detect this local account again.';
  } else if (removing) {
    manage.description.textContent = 'Forget this account and its billing date in Usage Watch? You’ll stay signed in to ' + provider.label + '.';
  } else if (account) {
    for (const a of getAccountsForProvider(id)) {
      if (a.accountKey !== account.accountKey) choices.push({ key: a.accountKey, label: accountName(a) });
    }
    choices.push({ scan: true, label: 'Find another local account' });
  } else {
    for (const p of AUTO_PROVIDERS) {
      if (p.id !== id && !state.config.ui.removedProviders?.includes(p.id) &&
          state.config.providers[p.id]?.enabled === false) choices.push({ id: p.id, label: p.label });
    }
    for (const agent of state.acpDiscovery?.detected || []) {
      if (!agent.builtinProviderId && !state.config.ui.removedAgents?.includes(agent.id) &&
          !state.config.acp.enabledAgents[agent.id] && 'acp:' + agent.id !== id) {
        choices.push({ id: 'acp:' + agent.id, label: agent.name });
      }
    }
    choices.push({ scan: true, label: 'Refresh local session' });
  }
  choices.forEach((choice, i) => manage.options.add(new Option(choice.label, String(i))));
  manage.options.hidden = !choices.length;
  manage.submit.classList.toggle('is-destructive', removing);
  updateManagementChoice();
  els.manageOverlay.hidden = false;
}

function updateManagementChoice() {
  const { mode, provider, account, choices } = management;
  const choice = choices[manage.options.selectedIndex];
  manage.status.textContent = '';
  if (mode === 'replace') {
    manage.description.textContent = choice.scan
      ? 'Switch accounts in ' + provider.label + ', then scan for the new session.'
      : account ? 'Keep the selected account and remove ' + accountName(account) + ' and its billing date from Usage Watch.'
        : 'Turn off ' + provider.label + ' and show the selected provider in its place.';
  }
  manage.submit.textContent = choice?.scan ? 'Scan now' : mode === 'restore' ? 'Reconnect' : mode === 'remove' ? 'Remove' : 'Replace';
}

async function submitManagement() {
  const { mode, provider, account, choices } = management;
  const { id } = provider;
  const choice = choices[manage.options.selectedIndex];
  manage.submit.disabled = true;
  manage.options.disabled = true;
  try {
    if (choice?.scan) {
      manage.status.textContent = 'Checking local sessions…';
      await window.usageWatch.refresh(true);
      if (account) {
        openManagement(mode, provider, account);
        if (management.choices.length === 1) manage.status.textContent = 'No other account found. Your current account is unchanged.';
        return;
      }
      const found = state.snapshot?.providers?.some(p => (p.providerType || p.id) === id && p.status === 'live');
      if (!found) {
        manage.status.textContent = 'No active session found.';
        return;
      }
    } else if (mode === 'restore') {
      const result = await window.usageWatch.restoreAccount(id, choice.key);
      if (!result?.ok) throw new Error();
    } else if (account) {
      if (choice && !getAccountsForProvider(id).some(a => a.accountKey === choice.key)) {
        manage.status.textContent = 'That account is no longer available.';
        return;
      }
      const order = state.config.ui.accountOrder[id] || getAccountsForProvider(id).map(a => a.accountKey);
      const result = await window.usageWatch.dismissAccount(id, account.accountKey);
      if (!result?.ok) throw new Error();
      skippedSessions.add(id + ':' + account.accountKey);
      if (choice) {
        const next = order.filter(key => key !== choice.key).map(key => key === account.accountKey ? choice.key : key);
        if (!next.includes(choice.key)) next.push(choice.key);
        await saveConfigAuto({ ui: { accountOrder: { [id]: next } } });
      }
    } else {
      const disable = providerPatch(id, false);
      const enable = providerPatch(choice.id, true);
      const current = state.config.ui.providerOrder;
      const order = [...new Set([...current, ...(state.snapshot?.providers || []).map(p => p.providerType || p.id), id])];
      await saveConfigAuto({
        providers: { ...disable.providers, ...enable.providers },
        acp: { enabledAgents: { ...disable.acp?.enabledAgents, ...enable.acp?.enabledAgents } },
        ui: { providerOrder: order.filter(key => key !== choice.id).map(key => key === id ? choice.id : key) }
      });
    }
    manage.submit.disabled = false;
    closeManagement();
    flashSaved();
  } catch {
    manage.status.textContent = 'Couldn’t save this change. Try again.';
  } finally {
    manage.submit.disabled = false;
    manage.options.disabled = false;
  }
}

function wireManagement() {
  document.getElementById('manage-close').addEventListener('click', closeManagement);
  document.getElementById('manage-cancel').addEventListener('click', closeManagement);
  els.manageOverlay.addEventListener('click', e => {
    if (e.target === els.manageOverlay) closeManagement();
  });
  manage.options.addEventListener('change', updateManagementChoice);
  manage.submit.addEventListener('click', submitManagement);
}


function showRescanStatus(message, tone = '') {
  if (!els.rescanStatus) return;
  if (rescanStatusTimer) {
    clearTimeout(rescanStatusTimer);
    rescanStatusTimer = null;
  }
  els.rescanStatus.classList.remove('is-ok', 'is-error');
  if (!message) {
    els.rescanStatus.textContent = '';
    els.rescanStatus.hidden = true;
    document.getElementById('provider-hint').hidden = false;
    return;
  }
  els.rescanStatus.textContent = message;
  if (tone === 'ok') els.rescanStatus.classList.add('is-ok');
  else if (tone === 'error') els.rescanStatus.classList.add('is-error');
  els.rescanStatus.hidden = false;
  document.getElementById('provider-hint').hidden = true;
  rescanStatusTimer = setTimeout(() => {
    rescanStatusTimer = null;
    if (els.rescanStatus) {
      els.rescanStatus.hidden = true;
      document.getElementById('provider-hint').hidden = false;
      els.rescanStatus.textContent = '';
    }
  }, 4500);
}

function showAcpScanStatus(message, tone = '') {
  if (!els.acpScanStatus) return;
  if (acpScanStatusTimer) {
    clearTimeout(acpScanStatusTimer);
    acpScanStatusTimer = null;
  }
  els.acpScanStatus.classList.remove('is-ok', 'is-error');
  if (!message) {
    els.acpScanStatus.textContent = '';
    els.acpScanStatus.hidden = true;
    return;
  }
  els.acpScanStatus.textContent = message;
  if (tone === 'ok') els.acpScanStatus.classList.add('is-ok');
  else if (tone === 'error') els.acpScanStatus.classList.add('is-error');
  els.acpScanStatus.hidden = false;
  acpScanStatusTimer = setTimeout(() => {
    acpScanStatusTimer = null;
    if (els.acpScanStatus) {
      els.acpScanStatus.hidden = true;
      els.acpScanStatus.textContent = '';
    }
  }, 4500);
}

function isAccountCurrentlyVisible(providerType, accountKey) {
  if (!state.config) return false;
  const removed = new Set(state.config.ui?.removedProviders || []);
  if (removed.has(providerType) || state.config.providers?.[providerType]?.enabled === false) return false;
  const hidden = new Set(state.config.ui?.hiddenAccounts || []);
  if (accountKey && hidden.has(`${providerType}:${accountKey}`)) return false;
  return (state.snapshot?.providers || []).some(p => {
    const pt = p.providerType || p.id;
    if (pt !== providerType) return false;
    return p.accountKey ? p.accountKey === accountKey : accountKey === 'default';
  });
}

function syncRescanButton() {
  if (!els.btnAccountRescan) return;
  els.btnAccountRescan.disabled = state.rescanning;
  els.btnAccountRescan.classList.toggle('is-loading', state.rescanning);
  els.btnAccountRescan.setAttribute('aria-busy', String(state.rescanning));
  const label = els.btnAccountRescan.querySelector('span');
  if (label) label.textContent = state.rescanning ? 'Scanning…' : 'Rescan';
}

function providerIsShown(id) {
  return state.config?.providers?.[id]?.enabled !== false && !state.config?.ui?.removedProviders?.includes(id);
}

function renderAvailableAccounts() {
  if (!els.availableAccounts || !els.availableAccountsList) return;
  const seen = new Set();
  const filtered = [];
  for (const item of state.availableAccounts) {
    if (!item?.providerType || !item?.accountKey) continue;
    const key = `${item.providerType}:${item.accountKey}`;
    if (!providerIsShown(item.providerType) || seen.has(key) || isAccountCurrentlyVisible(item.providerType, item.accountKey)) continue;
    seen.add(key);
    filtered.push(item);
  }
  state.availableAccounts = filtered;

  els.availableAccounts.hidden = filtered.length === 0;
  els.availableAccountsList.textContent = '';

  for (const item of filtered) {
    const provDef = AUTO_PROVIDERS.find(p => p.id === item.providerType);
    const provShort = provDef?.shortLabel || provDef?.label || item.providerType;
    const provFull = provDef?.label || provShort;
    const itemKey = `${item.providerType}:${item.accountKey}`;
    const isAdding = state.addingAccountKey === itemKey;

    const row = document.createElement('div');
    row.className = 'avail-row';
    row.dataset.providerType = item.providerType;
    row.dataset.accountKey = item.accountKey;

    const left = document.createElement('div');
    left.className = 'avail-left';
    left.appendChild(providerMark(item.providerType));

    const ident = document.createElement('div');
    ident.className = 'avail-ident';

    const top = document.createElement('div');
    top.className = 'avail-top';
    const primaryText = item.alias || item.label || item.email?.split('@')[0] || provShort;
    const labelSpan = document.createElement('span');
    labelSpan.className = 'avail-label';
    labelSpan.textContent = primaryText;
    top.appendChild(labelSpan);

    const sameAsProvider = primaryText.toLowerCase() === provShort.toLowerCase()
      || primaryText.toLowerCase() === provFull.toLowerCase();
    if (!sameAsProvider) {
      const provSpan = document.createElement('span');
      provSpan.className = 'avail-provider';
      provSpan.textContent = provShort;
      top.appendChild(provSpan);
    }
    ident.appendChild(top);

    if (item.email) {
      const emailSpan = document.createElement('span');
      emailSpan.className = 'acct-email-blur va-email';
      emailSpan.textContent = item.email;
      emailSpan.dataset.tip = 'Hover or click to reveal';
      emailSpan.addEventListener('click', () => {
        emailSpan.classList.toggle('is-revealed');
      });
      ident.appendChild(emailSpan);
    } else if (item.sourceLabel && item.sourceLabel.toLowerCase() !== primaryText.toLowerCase()) {
      const subSpan = document.createElement('span');
      subSpan.className = 'avail-sub';
      subSpan.textContent = item.sourceLabel;
      ident.appendChild(subSpan);
    }

    left.appendChild(ident);
    row.appendChild(left);

    const addBtn = document.createElement('button');
    addBtn.type = 'button';
    addBtn.className = 'btn-discover btn-add-account';
    addBtn.disabled = isAdding;
    addBtn.setAttribute('aria-label', `Add ${primaryText} (${provFull})`);
    addBtn.dataset.tip = `Add ${primaryText} to dashboard`;
    if (isAdding) {
      addBtn.textContent = 'Adding…';
    } else {
      addBtn.append(glyph('plus', 12), document.createTextNode('Add'));
    }
    addBtn.addEventListener('click', () => addAvailableAccount(item));
    row.appendChild(addBtn);

    els.availableAccountsList.appendChild(row);
  }
}

async function addAvailableAccount(item) {
  const key = `${item.providerType}:${item.accountKey}`;
  if (state.addingAccountKey) return;
  state.addingAccountKey = key;
  let failed = false;
  renderAccountPrompt();
  renderAvailableAccounts();
  try {
    const res = await window.usageWatch.addAccount(item.providerType, item.accountKey);
    if (!res?.ok) throw new Error('Could not restore account');
    detectedSessions = detectedSessions.filter(a => sessionKey(a) !== key);
    state.availableAccounts = state.availableAccounts.filter(
      a => !(a.providerType === item.providerType && a.accountKey === item.accountKey)
    );
    showRescanStatus('');
    flashSaved();
  } catch {
    failed = true;
    showRescanStatus('Could not add account', 'error');
  } finally {
    state.addingAccountKey = null;
    renderAccountPrompt(failed);
    renderAvailableAccounts();
    if (state.settingsOpen && state.config) {
      lastSettingsKey = null;
      applyConfigToDom(state.config);
      fitSettings();
    }
  }
}

const skippedSessions = new Set();
let detectedSessions = [];
let previousSessions = null;
let sessionRefreshPending = false;
let lastDiscovery = 0;
const sessionKey = item => item.providerType + ':' + item.accountKey;

function renderAccountPrompt(failed = false) {
  const box = els.accountPrompt;
  const item = detectedSessions.find(a => providerIsShown(a.providerType) && !skippedSessions.has(sessionKey(a))
    && !isAccountCurrentlyVisible(a.providerType, a.accountKey));
  box.hidden = !item;
  box.replaceChildren();
  scheduleAutoFit();
  if (!item) return;
  const card = !els.providerList.hidden && [...els.providerList.children]
    .find(el => el.dataset.providerId === item.providerType);
  if (card) card.prepend(box);
  else els.mainView.prepend(box);
  const provider = AUTO_PROVIDERS.find(p => p.id === item.providerType);
  const name = item.alias || item.label || item.email?.split('@')[0];
  const message = document.createElement('span');
  message.textContent = name || provider?.label || item.providerType;
  message.dataset.tip = [provider?.label, name].filter(Boolean).join(' · ');
  const add = document.createElement('button');
  add.className = 'btn-discover btn-add-account';
  add.textContent = state.addingAccountKey ? 'Adding…' : failed ? 'Retry' : 'Add';
  add.setAttribute('aria-label', add.textContent + ' ' + message.dataset.tip);
  add.disabled = !!state.addingAccountKey;
  add.onclick = () => addAvailableAccount(item);
  const close = actionButton('Not now', 'x', 'icon-btn', () => {
    skippedSessions.add(sessionKey(item));
    renderAccountPrompt();
  });
  box.append(providerMark(item.providerType), message, add, close);
}

// Discovery includes visible accounts. Hiding or deleting one is not a sign-in.
function updateSessions(sessions) {
  if (!Array.isArray(sessions)) return false;
  const current = new Map(sessions.map(item => [sessionKey(item), item]));
  const previous = previousSessions;
  previousSessions = current;
  if (!previous) return false;

  let refresh = false;
  const pending = new Set(detectedSessions.map(sessionKey));
  detectedSessions = [];
  for (const [key, old] of previous) {
    if (!current.has(key)) {
      skippedSessions.delete(key);
      if (old.enabled) refresh = true;
    }
  }
  for (const [key, item] of current) {
    if (!item.enabled) continue;
    const old = previous.get(key);
    // A fallback scan of the same IDE login is not a new sign-in.
    const sources = session => (session.sourceLabel || '').replace('Headless', 'IDE').split(' + ');
    const signedIn = !old || sources(item).some(source => !sources(old).includes(source));
    if (old && signedIn) skippedSessions.delete(key);
    if (signedIn && !item.restricted) refresh = true;
    if (item.restricted && (signedIn || pending.has(key)) && !skippedSessions.has(key)) {
      detectedSessions.push(item);
    }
  }
  return refresh;
}

function flushSessionRefresh() {
  if (!sessionRefreshPending || state.loading || state.retrying) return;
  sessionRefreshPending = false;
  refreshQuotas(false);
}

function checkLocalSessions(minIntervalMs = 30000) {
  if (document.hidden || !state.config) return;
  if (Date.now() - lastDiscovery >= minIntervalMs) runAccountRescan(true);
}

async function runAccountRescan(quiet = false) {
  if (state.rescanning) return;
  lastDiscovery = Date.now();
  state.rescanning = true;
  syncRescanButton();
  if (!quiet) showRescanStatus('');
  try {
    const res = await window.usageWatch.rescanAccounts();
    const raw = Array.isArray(res?.accounts) ? res.accounts : [];
    const seen = new Set();
    const next = [];
    for (const item of raw) {
      if (!item?.providerType || !item?.accountKey) continue;
      const key = `${item.providerType}:${item.accountKey}`;
      if (!providerIsShown(item.providerType) || seen.has(key) || isAccountCurrentlyVisible(item.providerType, item.accountKey)) continue;
      seen.add(key);
      next.push(item);
    }
    const changed = updateSessions(res?.sessions);
    if (changed) sessionRefreshPending = true;
    flushSessionRefresh();
    renderAccountPrompt();
    state.availableAccounts = next;
    renderAvailableAccounts();
    if (quiet) return;
    if (next.length > 0) {
      showRescanStatus(next.length === 1 ? '1 account found' : `${next.length} accounts found`, 'ok');
    } else {
      showRescanStatus('No new accounts found');
    }
  } catch {
    if (!quiet) showRescanStatus('Rescan failed', 'error');
  } finally {
    state.rescanning = false;
    syncRescanButton();
    if (state.settingsOpen) fitSettings();
  }
}

function renderAccountsMatrix(cfg) {
  if (!els.accountsMatrix) return;
  els.accountsMatrix.textContent = '';

  let totalRows = 0;
  let authBannerRendered = false;

  for (const p of AUTO_PROVIDERS) {
    const isEnabled = cfg.providers?.[p.id]?.enabled !== false;
    if (!isEnabled) continue;

    const isEligible = PING_ELIGIBLE_PROVIDERS.has(p.id);
    const provAccounts = getAccountsForProvider(p.id);
    const groupWrap = document.createElement('div');
    groupWrap.className = 'va-group';

    const groupHead = document.createElement('div');
    groupHead.className = 'va-group-label';
    const grpLeft = document.createElement('span');
    grpLeft.className = 'va-group-left';
    grpLeft.appendChild(providerMark(p.id));
    const grpName = document.createElement('span');
    grpName.textContent = p.label;
    grpLeft.appendChild(grpName);
    groupHead.appendChild(grpLeft);

    if (provAccounts.length > 0) {
      const grpCnt = document.createElement('span');
      grpCnt.className = 'va-count';
      grpCnt.textContent = provAccounts.length === 1 ? '1 account' : `${provAccounts.length} accounts`;
      groupHead.appendChild(grpCnt);
    }
    const controls = document.createElement('div');
    controls.className = 'va-actions';
    if (isEligible) {
      const signingInThis = Boolean(state.authFlow?.busy && state.authFlow.providerType === p.id);
      const signInBtn = document.createElement('button');
      signInBtn.type = 'button';
      signInBtn.className = `va-signin-btn${signingInThis ? ' is-busy' : ''}`;
      signInBtn.disabled = Boolean(state.authFlow?.busy);
      signInBtn.dataset.action = 'signin-provider';
      signInBtn.dataset.providerType = p.id;
      signInBtn.setAttribute('aria-label', `Sign in ${p.shortLabel || p.label} account`);
      signInBtn.dataset.tip = `Sign in ${p.shortLabel || p.label} account`;
      signInBtn.dataset.hint = 'Opens browser · saves isolated session';
      signInBtn.append(
        glyph(signingInThis ? 'refresh-cw' : 'log-in', 11),
        document.createTextNode(signingInThis ? 'Signing in…' : '+ Sign in')
      );
      controls.appendChild(signInBtn);
    }
    if (provAccounts.length) addAccountActions(controls, p);
    if (controls.childElementCount) groupHead.appendChild(controls);
    groupWrap.appendChild(groupHead);

    if (state.authFlow && state.authFlow.providerType === p.id) {
      const banner = buildAuthFlowBanner();
      if (banner) {
        groupWrap.appendChild(banner);
        authBannerRendered = true;
      }
    }

    const listBox = document.createElement('div');
    listBox.className = 'settings-list';

    if (provAccounts.length > 0) {
      for (const acct of provAccounts) {
        totalRows += 1;
        const matchedLive = (state.snapshot?.providers || []).find(
          (sp) => (sp.providerType || sp.id) === acct.providerType && sp.accountKey === acct.accountKey
        );
        const hasSavedSession = Boolean(acct.hasPersistentSession ?? matchedLive?.hasPersistentSession);
        const authErr = acct.sessionAuthError || matchedLive?.sessionAuthError || '';
        const canPingAcct = isEligible || acct.supportsPing === true || matchedLive?.supportsPing === true;
        const pingSt = getPingState(p.id, acct.accountKey);

        const row = document.createElement('div');
        row.className = 'va-row';

        const ident = document.createElement('div');
        ident.className = 'va-ident';

        const nameRow = document.createElement('div');
        nameRow.className = 'va-name-row';

        const nickWrap = document.createElement('div');
        nickWrap.className = 'va-nick-wrap';

        const nickInput = document.createElement('input');
        nickInput.type = 'text';
        nickInput.className = 'va-nick-input';
        const fallbackHandle = acct.label || acct.email?.split('@')[0] || acct.accountKey;
        nickInput.value = acct.alias || '';
        nickInput.placeholder = fallbackHandle || 'Nickname';
        nickInput.maxLength = 40;
        nickInput.dataset.tip = 'Edit account nickname';
        const syncNickSize = () => {
          const shownLen = (nickInput.value || nickInput.placeholder || '').length;
          nickInput.size = Math.min(20, Math.max(4, shownLen + 1));
        };
        syncNickSize();
        nickInput.addEventListener('input', syncNickSize);
        const commitNick = async () => {
          const nextNick = nickInput.value.trim();
          if (nextNick === (acct.alias || '')) return;
          acct.alias = nextNick;
          await window.usageWatch.renameAccount(acct.providerType, acct.accountKey, nextNick);
          flashSaved();
        };
        nickInput.addEventListener('blur', commitNick);
        nickInput.addEventListener('keydown', (e) => {
          if (e.key === 'Enter') {
            e.preventDefault();
            nickInput.blur();
          }
        });

        const nickPencil = document.createElement('button');
        nickPencil.type = 'button';
        nickPencil.className = 'va-pencil';
        nickPencil.dataset.tip = 'Rename account';
        nickPencil.setAttribute('aria-label', 'Rename account');
        nickPencil.appendChild(glyph('pencil', 11));
        nickPencil.addEventListener('click', () => {
          nickInput.focus();
          nickInput.select();
        });

        nickWrap.appendChild(nickInput);
        nickWrap.appendChild(nickPencil);
        nameRow.appendChild(nickWrap);

        if (isEligible) {
          if (authErr || !hasSavedSession) {
            const reconnectBtn = document.createElement('button');
            reconnectBtn.type = 'button';
            reconnectBtn.className = `va-session-signin${authErr ? ' is-error' : ''}`;
            reconnectBtn.disabled = Boolean(state.authFlow?.busy);
            reconnectBtn.dataset.action = 'signin-provider';
            reconnectBtn.dataset.providerType = p.id;
            reconnectBtn.setAttribute('aria-label', `Sign in ${accountName(acct)}`);
            reconnectBtn.dataset.tip = authErr || 'Sign in to save persistent session';
            reconnectBtn.textContent = 'Sign in';
            nameRow.appendChild(reconnectBtn);
          } else {
            const savedPill = document.createElement('span');
            savedPill.className = 'va-session-pill';
            savedPill.dataset.tip = 'Persistent session saved';
            savedPill.textContent = 'Saved';
            nameRow.appendChild(savedPill);
          }
        }

        ident.appendChild(nameRow);

        const emailText = acct.email || acct.sourceLabel || '';
        if (emailText) {
          const emailSpan = document.createElement('span');
          emailSpan.className = 'acct-email-blur va-email';
          emailSpan.textContent = emailText;
          emailSpan.dataset.tip = acct.email ? 'Hover or click to reveal' : '';
          if (acct.email) {
            emailSpan.addEventListener('click', () => {
              emailSpan.classList.toggle('is-revealed');
            });
          }
          ident.appendChild(emailSpan);
        }

        if (acct.needsReconnect) {
          const notice = document.createElement('p');
          notice.className = 'reconnect-note';
          notice.textContent = 'Saved session unavailable. Sign in again in ' + p.label + ', then refresh.';
          ident.appendChild(notice);
        }
        if (pingSt) {
          const pingNote = document.createElement('span');
          const pDoneOk = !pingSt.busy && pingSt.ok && (pingSt.verificationState === 'started' || pingSt.verificationState === 'already_active');
          const pPending = !pingSt.busy && pingSt.ok && pingSt.verificationState === 'pending_delay';
          const pErr = !pingSt.busy && !pingSt.ok;
          pingNote.className = `va-ping-note${pDoneOk ? ' is-verified' : pPending ? ' is-pending' : pErr ? ' is-error' : ''}`;
          pingNote.textContent = pingSt.message;
          ident.appendChild(pingNote);
        }
        row.appendChild(ident);

        const actions = document.createElement('div');
        actions.className = 'va-actions';

        const pingLock = canPingAcct ? pingLockState(matchedLive || acct, pingSt, Date.now()) : null;
        if (pingLock) {
          const pingBtn = document.createElement('button');
          pingBtn.type = 'button';
          pingBtn.dataset.action = 'ping-account';
          pingBtn.dataset.providerType = p.id;
          pingBtn.dataset.accountKey = acct.accountKey;
          decoratePingButton(pingBtn, 'va-ping-btn', pingLock, pingSt, {
            needsSession: !hasSavedSession || Boolean(authErr), authErr, name: accountName(acct)
          });
          actions.appendChild(pingBtn);
        }

        const acctSubKey = `${acct.providerType}:${acct.accountKey}`;
        const savedAcctSub = cfg.accountSubscriptions?.[acctSubKey] || null;
        const dateBtn = buildMatrixDateButton(matchedLive, savedAcctSub, () => {
          openSubOverlay(matchedLive?.id || acct.providerType, acct.accountKey, true);
        });
        dateBtn.classList.add('va-date');
        actions.appendChild(dateBtn);
        actions.appendChild(visibilityButton(p.id, acct.accountKey, accountName(acct), 'va-replace'));

        addAccountActions(actions, p, acct);
        row.appendChild(actions);
        listBox.appendChild(row);
      }
    } else {
      totalRows += 1;
      const row = document.createElement('div');
      row.className = 'va-row va-row-single';

      const liveProv = (state.snapshot?.providers || []).find((sp) => (sp.providerType || sp.id) === p.id);
      const ident = document.createElement('div');
      ident.className = 'va-ident';
      const singleLabel = document.createElement('span');
      singleLabel.className = 'va-single-label';
      singleLabel.textContent = liveProv?.accountLabel || liveProv?.plan ||
        (liveProv ? 'Connected account' : removedFor(p.id).length ? 'No accounts added · click Rescan' : 'No session detected');
      ident.appendChild(singleLabel);
      row.appendChild(ident);

      const currentSubCfg = cfg.providers?.[p.id]?.subscription || null;
      const dateBtn = buildMatrixDateButton(liveProv, currentSubCfg, () => {
        openSubOverlay(p.id, null, true);
      });
      dateBtn.classList.add('va-date');
      const actions = document.createElement('div');
      actions.className = 'va-actions';
      if (liveProv || currentSubCfg) actions.appendChild(dateBtn);
      addAccountActions(actions, p);
      row.appendChild(actions);
      listBox.appendChild(row);
    }

    if (p.id === 'antigravity') listBox.appendChild(els.checkAgModels.closest('label'));
    groupWrap.appendChild(listBox);
    els.accountsMatrix.appendChild(groupWrap);
  }

  if (state.authFlow && !authBannerRendered) {
    const banner = buildAuthFlowBanner();
    if (banner) els.accountsMatrix.prepend(banner);
  }

  if (totalRows === 0) {
    const empty = document.createElement('div');
    empty.className = 'va-empty';
    const msg = document.createElement('p');
    msg.className = 'va-empty-text';
    msg.textContent = 'Select a provider above to show its accounts.';
    empty.appendChild(msg);
    els.accountsMatrix.appendChild(empty);
  }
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
    swBtn.dataset.tip = sw.name;
    swBtn.addEventListener('click', () => onPick(sw.hex));
    pal.appendChild(swBtn);
  }

  const custom = document.createElement('input');
  custom.type = 'color';
  custom.className = 'swatch-custom';
  custom.value = currentTint || defaultHex || '#60A5FA';
  custom.setAttribute('aria-label', `Custom tint color for ${pickerKey}`);
  custom.dataset.tip = 'Custom color';
  custom.addEventListener('change', () => onPick(custom.value.toUpperCase()));
  pal.appendChild(custom);

  return pal;
}

function renderAcpSection() {
  const disc = state.acpDiscovery;
  els.btnAcpDiscover.disabled = state.discovering;
  els.btnAcpDiscover.replaceChildren(glyph('scan-line'), state.discovering ? 'Scanning…' : 'Scan');

  els.acpList.textContent = '';

  if (!disc) {
    els.acpSummary.textContent = 'Scan this computer for installed agents in the ACP Registry.';
    return;
  }

  const all = Array.isArray(disc.detected) ? disc.detected : [];
  const removed = new Set(state.config?.ui?.removedAgents || []);
  const detected = all.filter(agent => !removed.has(agent.id));
  const removedDetected = all.filter(agent => removed.has(agent.id));
  if (els.removedAgents && els.removedAgentsList) {
    els.removedAgents.hidden = removedDetected.length === 0;
    if (els.removedAgentsCount) {
      els.removedAgentsCount.textContent = removedDetected.length ? String(removedDetected.length) : '';
    }
    els.removedAgentsList.textContent = '';
    if (removedDetected.length === 0) {
      els.removedAgents.open = false;
    } else {
      for (const agent of removedDetected) {
        const row = document.createElement('div');
        row.className = 'avail-row';
        const left = document.createElement('div');
        left.className = 'avail-left';
        left.appendChild(providerMark(agent.builtinProviderId || `acp:${agent.id}`));
        const ident = document.createElement('div');
        ident.className = 'avail-ident';
        const lbl = document.createElement('span');
        lbl.className = 'avail-label';
        lbl.textContent = agent.name || agent.id;
        ident.appendChild(lbl);
        if (agent.localVersion) {
          const sub = document.createElement('span');
          sub.className = 'avail-sub';
          sub.textContent = `v${agent.localVersion}`;
          ident.appendChild(sub);
        }
        left.appendChild(ident);
        row.appendChild(left);

        const addBtn = document.createElement('button');
        addBtn.type = 'button';
        addBtn.className = 'btn-discover btn-add-account';
        addBtn.setAttribute('aria-label', `Add ${agent.name || agent.id}`);
        addBtn.append(glyph('plus', 12), document.createTextNode('Add'));
        addBtn.addEventListener('click', () => {
          changeList('removedAgents', agent.id, false,
            agent.builtinProviderId ? {} : providerPatch('acp:' + agent.id, true));
        });
        row.appendChild(addBtn);
        els.removedAgentsList.appendChild(row);
      }
    }
  }
  const regCount = disc.registryCount || 0;
  els.acpSummary.textContent = `${regCount} agents in ACP Registry · ${detected.length} detected locally`;

  if (detected.length === 0) return;

  for (const agent of detected) {
    const remove = actionButton('Remove ' + agent.name + ' from Agents', 'x', 'va-remove',
      () => changeList('removedAgents', agent.id, true,
        agent.builtinProviderId ? {} : providerPatch('acp:' + agent.id, false)));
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
      const controls = document.createElement('div');
      controls.className = 'acp-row-right';
      controls.append(badge, remove);
      row.appendChild(controls);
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
    if (agent.executablePath) label.dataset.tip = agent.name;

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
      probeBtn.dataset.tip = probedOk ? 'Connection verified' : 'Test connection';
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
      saveConfigAuto({ acp: { enabledAgents: { [agent.id]: check.checked } } });
    });
    if (check.checked) {
      rightBox.appendChild(actionButton('Replace ' + agent.name, 'repeat-2', 'va-replace',
        () => openManagement('replace', { id: pickerKey, label: agent.name })));
    }
    rightBox.append(check, remove);

    row.appendChild(left);
    row.appendChild(rightBox);
    wrap.appendChild(row);

    if (state.openTintPicker === pickerKey) {
      wrap.appendChild(buildSwatchPalette(agent.name, currentTint, '#38BDF8', (hex) => {
        saveConfigAuto({ acp: { tints: { [agent.id]: hex } } });
      }));
    }

    els.acpList.appendChild(wrap);
  }
  if (state.settingsOpen) updateOverflowBar();
}

let lastSettingsKey;
function applyConfigToDom(cfg) {
  if (!cfg) return;
  const ui = cfg.ui || {};
  document.documentElement.dataset.theme = ui.theme === 'light' ? 'light' : 'dark';
  els.shell.dataset.displayMode = ui.displayMode === 'used' ? 'used' : 'remaining';
  els.shell.classList.toggle('is-compact', Boolean(ui.compact));

  els.btnPin.classList.toggle('is-active', Boolean(ui.pinned));
  els.btnPin.setAttribute('aria-pressed', String(Boolean(ui.pinned)));
  const modKey = (window.usageWatch && window.usageWatch.platform === 'darwin') ? '⌘' : 'Ctrl+';
  els.btnPin.dataset.tip = ui.pinned ? `Unpin (${modKey}P)` : `Pin on top (${modKey}P)`;
  els.btnPin.setAttribute('aria-label', ui.pinned ? 'Unpin window' : 'Pin window on top');

  document.querySelectorAll('.seg-btn[data-setting]').forEach((btn) => {
    const key = btn.dataset.setting;
    const val = btn.dataset.value;
    const current = String(ui[key] ?? (key === 'mascotEnergy' ? 'lively' : ''));
    btn.classList.toggle('is-selected', current === val);
    btn.setAttribute('aria-pressed', String(current === val));
  });

  const opPct = Math.round((ui.opacity ?? 1) * 100);
  if (els.inputOpacity) els.inputOpacity.value = String(opPct);
  if (els.opacityVal) els.opacityVal.textContent = `${opPct}%`;
  syncOpacityTrack(opPct);
  if (els.checkAutofit) {
    const af = ui.autoFit !== false;
    els.checkAutofit.checked = af;
    els.checkAutofit.setAttribute('aria-checked', String(af));
  }
  const mascotOn = ui.mascot !== false;
  const mascotChar = ui.mascotCharacter || 'pip';
  const mascotPalette = ui.mascotPalette || 'chameleon';
  const mascotEnergy = ui.mascotEnergy || 'lively';
  if (els.checkMascot) {
    els.checkMascot.checked = mascotOn;
    els.checkMascot.setAttribute('aria-checked', String(mascotOn));
  }
  if (els.mascotOptions) els.mascotOptions.hidden = !mascotOn;
  if (els.selectMascotChar) els.selectMascotChar.value = mascotChar;
  if (els.selectMascotPalette) els.selectMascotPalette.value = mascotPalette;
  if (els.mascotPaletteDot) els.mascotPaletteDot.dataset.palette = mascotPalette;
  window.UsageWatchMascot?.setTheme(ui.theme === 'light' ? 'light' : 'dark');
  window.UsageWatchMascot?.setCharacter?.(mascotChar);
  window.UsageWatchMascot?.setPalette?.(mascotPalette);
  window.UsageWatchMascot?.setEnergy?.(mascotEnergy);
  window.UsageWatchMascot?.setEnabled(mascotOn);
  els.checkAgModels.checked = ui.showAntigravityClaudeGpt !== false;
  els.selectAlert.value = String(ui.alertThreshold || 0);
  syncMascotSnapshot();
  els.checkUpdates.checked = ui.autoCheckUpdates !== false;
  document.getElementById('restore-advice-row').hidden = !ui.dismissedAdvice?.length;
  if (els.selectPoll) els.selectPoll.value = String(ui.pollSeconds || 45);
  if (els.checkLogin) {
    const login = Boolean(ui.launchAtLogin);
    els.checkLogin.checked = login;
    els.checkLogin.setAttribute('aria-checked', String(login));
  }

  if (!state.settingsOpen) return;
  const settingsKey = JSON.stringify([ui.hiddenAccounts, ui.removedProviders, ui.removedAgents, state.snapshot?.removedAccounts, cfg.providers, cfg.accountSubscriptions, cfg.acp, state.openTintPicker,
    state.authFlow, state.pingStatus,
    state.snapshot?.accounts?.map(a => [a.providerType, a.accountKey, a.alias, a.email, a.sourceLabel, a.needsReconnect, a.hasPersistentSession, a.supportsPing, a.sessionAuthError]),
    state.snapshot?.providers?.map(p => [p.id, p.accountKey, p.accountLabel, p.plan, p.subscription?.endsAt, p.subscription?.status, p.subscription?.willRenew, p.hasPersistentSession, p.supportsPing, p.sessionAuthError, pingLockView(p)])]);
  if (settingsKey === lastSettingsKey) return;
  lastSettingsKey = settingsKey;
  const focusLabel = els.settingsView.contains(document.activeElement) && document.activeElement.getAttribute('aria-label');
  els.providerToggles.textContent = '';
  if (els.providerTintDrawer) els.providerTintDrawer.textContent = '';

  const removed = new Set(ui.removedProviders || []);
  for (const p of AUTO_PROVIDERS) {
    const isEnabled = !removed.has(p.id) && cfg.providers?.[p.id]?.enabled !== false;
    const currentTint = cfg.providers?.[p.id]?.tint ?? p.defaultTint ?? '#60A5FA';

    const chip = document.createElement('button');
    chip.type = 'button';
    chip.className = `provider-chip${isEnabled ? ' is-enabled' : ''}${state.openTintPicker === p.id ? ' is-tint-open' : ''}`;
    chip.setAttribute('aria-pressed', String(isEnabled));
    const wrap = document.createElement('div');
    wrap.className = 'chip-wrap' + (isEnabled ? ' is-enabled' : '');
    wrap.style.setProperty('--chip-tint', currentTint || 'var(--muted)');
    chip.setAttribute('aria-label', p.label);
    chip.dataset.tip = (isEnabled ? 'Hide ' : 'Show ') + p.shortLabel;

    const dotBtn = document.createElement('button');
    dotBtn.type = 'button';
    dotBtn.className = 'provider-chip-dot';
    dotBtn.setAttribute('aria-controls', 'provider-tint-drawer');
    dotBtn.setAttribute('aria-expanded', String(state.openTintPicker === p.id));
    dotBtn.setAttribute('aria-label', 'Change color for ' + p.label);
    dotBtn.dataset.tip = `Change color for ${p.label}`;
    dotBtn.addEventListener('click', (e) => {
      e.stopPropagation();
      state.openTintPicker = state.openTintPicker === p.id ? null : p.id;
      applyConfigToDom(state.config);
    });
    wrap.append(dotBtn, chip);
    const lbl = document.createElement('span');
    lbl.className = 'provider-chip-label';
    lbl.textContent = getShortChipLabel(p);
    chip.appendChild(lbl);

    chip.addEventListener('contextmenu', (e) => {
      e.preventDefault();
      state.openTintPicker = state.openTintPicker === p.id ? null : p.id;
      applyConfigToDom(state.config);
    });

    chip.addEventListener('click', () => {
      const nextEnabled = !isEnabled;
      if (!nextEnabled && state.snapshot && Array.isArray(state.snapshot.providers)) {
        state.snapshot = {
          ...state.snapshot,
          providers: state.snapshot.providers.filter((sp) => (sp.providerType || sp.id) !== p.id)
        };
      }
      if (removed.has(p.id)) changeList('removedProviders', p.id, false, providerPatch(p.id, true));
      else saveConfigAuto(providerPatch(p.id, nextEnabled));
    });

    els.providerToggles.appendChild(wrap);

    if (state.openTintPicker === p.id && els.providerTintDrawer) {
      els.providerTintDrawer.appendChild(buildSwatchPalette(p.label, currentTint, p.defaultTint, (hex) => {
        saveConfigAuto({ providers: { [p.id]: { tint: hex } } });
      }));
    }
  }

  els.providerToggles.appendChild(els.btnAccountRescan);
  renderAvailableAccounts();
  renderAccountsMatrix(cfg);
  renderAcpSection();
  syncRescanButton();
  if (focusLabel) {
    const target = Array.from(els.settingsView.querySelectorAll('button[aria-label]'))
      .find(btn => btn.getAttribute('aria-label') === focusLabel);
    target?.focus({ preventScroll: true });
  }
  updateOverflowBar();
}

let lastSync;
function updateSyncTimestamp(now = Date.now()) {
  const stamp = state.snapshot?.updatedAt;
  if (stamp !== lastSync) {
    lastSync = stamp;
    els.syncMeta.dataset.tip = stamp ? 'Updated at ' + new Date(stamp).toLocaleTimeString() : '';
  }
  if (!stamp) {
    setText(els.syncMeta, '');
    return null;
  }
  const ageMs = Math.max(0, now - stamp);
  const ageSec = Math.floor(ageMs / 1000);
  setText(els.syncMeta, ageSec < 60 ? 'just now' : Math.floor(ageSec / 60) + 'm ago');
  const rem = 60000 - (ageMs % 60000);
  return rem + 50;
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

let analyticsEnabled = false;
let lastDisplayMonth = '';

function wireAnalytics(settings) {
  if (!['EU', 'US'].includes(settings?.region)) return;
  const toggle = document.getElementById('check-analytics');
  const error = document.getElementById('analytics-error');
  document.getElementById('analytics-region').textContent = settings.region;
  document.getElementById('analytics-option').hidden = false;
  toggle.checked = analyticsEnabled = settings.enabled === true;
  toggle.addEventListener('change', async () => {
    toggle.disabled = true;
    error.hidden = true;
    analyticsEnabled = false;
    try {
      if (!await window.usageWatch.setAnalytics(toggle.checked)) throw new Error();
      analyticsEnabled = toggle.checked;
      lastDisplayMonth = '';
    } catch {
      error.textContent = 'Could not save this preference. Please retry before restarting.';
      error.hidden = false;
      toggle.checked = false;
    } finally {
      toggle.disabled = false;
    }
  });
}

function countVisibleReading(now) {
  const date = new Date(now);
  const day = new Date(now - date.getTimezoneOffset() * 60000).toISOString().slice(0, 10);
  const month = day.slice(0, 7);
  if (month === lastDisplayMonth || document.hidden || els.mainView.hidden || els.providerList.hidden ||
      els.mainView.inert || document.getElementById('help').open ||
      !els.subOverlay?.hidden || !els.claimOverlay?.hidden || !els.manageOverlay?.hidden) return;
  const viewport = els.mainView.getBoundingClientRect();
  if (viewport.height <= 0 || viewport.width <= 0) return;
  const visible = [...els.providerList.querySelectorAll('.bucket-pct')].some(node => {
    if (node.closest('[inert], [hidden]') || node.closest('.bucket-row')?.dataset.estimated) return false;
    const id = node.closest('.account-entity')?.dataset.accountCardId;
    if (!node.textContent.includes('%') || !state.snapshot?.providers?.some(p => p.id === id && p.status === 'live')) return false;
    const rect = node.getBoundingClientRect();
    return rect.height > 0 && rect.width > 0 &&
      rect.top >= viewport.top && rect.bottom <= Math.min(innerHeight, viewport.bottom) &&
      rect.left >= viewport.left && rect.right <= Math.min(innerWidth, viewport.right);
  });
  if (!visible) return;
  lastDisplayMonth = month;
  // A native window can still be hidden while its web view is rendering.
  window.usageWatch.recordDisplay(day).then(visible => {
    if (visible === false && lastDisplayMonth === month) lastDisplayMonth = '';
  }).catch(() => {
    if (lastDisplayMonth === month) lastDisplayMonth = '';
  });
}

let nextReset = Infinity;
// Count focused time locally using focus/blur timestamps (zero background timers).
let focusedMs = 0;
let focusStartedAt = (!document.hidden && document.hasFocus()) ? Date.now() : null;

function syncFocusClock() {
  const active = !document.hidden && document.hasFocus();
  if (active) {
    if (focusStartedAt === null) focusStartedAt = Date.now();
  } else if (focusStartedAt !== null) {
    focusedMs += Math.max(0, Date.now() - focusStartedAt);
    focusStartedAt = null;
  }
}

function getFocusedSeconds() {
  const live = focusStartedAt !== null ? Math.max(0, Date.now() - focusStartedAt) : 0;
  return Math.floor((focusedMs + live) / 1000);
}

function updateFeedbackInvitation() {
  const label = document.querySelector('#btn-issues span');
  if (getFocusedSeconds() >= 1200 && !state.config.ui.feedbackInvited) {
    label.textContent = 'Tell us what you think';
    rememberNotice({ feedbackInvited: true });
  } else {
    label.textContent = 'Report an issue';
  }
}

function rememberNotice(patch) {
  Object.assign(state.config.ui, patch);
  window.usageWatch.updateConfig({ ui: patch });
}

const refillQueue = [];
let refillFooter = null;

function celebrateRefill(events) {
  refillQueue.push(...events);
  if (!refillFooter) showNextRefill();
}

function resizeRefill(footer, extra) {
  if (footer.extra === extra) return;
  footer.extra = extra;
  window.usageWatch.fitHeight(footer.base + extra, { footerHeight: extra, instant: true });
}

function closeRefill() {
  const footer = refillFooter;
  if (!footer) return;
  cancelAnimationFrame(footer.frame);
  clearTimeout(footer.timer);
  resizeRefill(footer, 0);
  footer.el.remove();
  refillFooter = null;
  scheduleAutoFit();
}

function animateRefillSpace(footer, opening, done) {
  const start = performance.now();
  function frame(now) {
    const t = reduceMotion.matches ? 1 : Math.min(1, Math.max(0, (now - start) / 300));
    const progress = t * t * (3 - 2 * t);
    resizeRefill(footer, Math.round(footer.height * (opening ? progress : 1 - progress)));
    if (t < 1) footer.frame = requestAnimationFrame(frame);
    else done();
  }
  footer.frame = requestAnimationFrame(frame);
}

function showNextRefill() {
  if (!refillQueue.length || state.settingsOpen || document.hidden) return;
  showRefillTicket(refillQueue.shift());
}

function showRefillTicket({provider, window: period, unlocked, account}) {
  const gift = document.createElement('div');
  gift.className = 'refill-gift';
  gift.setAttribute('role', 'status');
  const reward = document.createElement('strong');
  reward.textContent = unlocked ? 'Ready again!' : '100%';
  const label = document.createElement('span');
  label.textContent = unlocked ? (account || provider) + ' · ' + period + ' reset' : (period || 'Usage') + ' reset';
  gift.append(providerMark(provider), label, reward);
  if (unlocked) {
    gift.classList.add('unlocked');
    for (let i = 0; i < 18; i++) {
      const bit = document.createElement('i');
      bit.style.setProperty('--x', (i % 2 ? 1 : -1) * (15 + (i * 17) % 82) + 'px');
      bit.style.setProperty('--y', -(8 + (i * 13) % 28) + 'px');
      bit.style.animationDelay = (i % 5) * 38 + 'ms';
      gift.appendChild(bit);
    }
  }
  const opening = !refillFooter;
  if (opening) {
    const el = document.createElement('div');
    el.className = 'refill-footer';
    el.style.setProperty('--base-height', innerHeight + 'px');
    els.shell.appendChild(el);
    refillFooter = { el, base: innerHeight, extra: 0, height: 34 };
  }
  const footer = refillFooter;
  footer.el.replaceChildren(gift);
  function reveal() {
    // At the screen height limit, reserve space within the scrollable view.
    if (innerHeight < footer.base + footer.height - 2) footer.el.classList.add('limited');
    gift.classList.add('visible');
    window.UsageWatchMascot?.onRefill({ provider, window: period, unlocked, account });
    footer.timer = setTimeout(() => {
      gift.classList.remove('visible');
      footer.timer = setTimeout(() => {
        if (refillQueue.length) showNextRefill();
        else animateRefillSpace(footer, false, () => {
          closeRefill();
          showNextRefill();
        });
      }, reduceMotion.matches ? 0 : 160);
    }, 2900);
  }
  if (opening) animateRefillSpace(footer, true, () => {
    footer.frame = requestAnimationFrame(() => { footer.frame = requestAnimationFrame(reveal); });
  });
  else reveal();
}

function pauseWindow(provider, now = Date.now()) {
  if (!['antigravity', 'codex'].includes(provider.providerType || provider.id)) return null;
  // When both windows are spent, the later reset determines access.
  return (provider.sections?.[0]?.buckets || []).reduce((latest, b) => {
    if (b.unlimited || b.expiredWindow || b.estimatedReset) return latest;
    // A resumed poll can report a fraction such as 0.3% for a spent window.
    // Match formatPct without treating missing or last-seen data as zero.
    const showsZero = (Number.isFinite(b.remainingPct) && (b.remainingPct <= 0 || Math.round(b.remainingPct) <= 0)) ||
      (Number.isFinite(b.usedPct) && b.usedPct >= 100);
    const resetMs = Date.parse(b.resetAt);
    if (!Number.isFinite(resetMs) || resetMs <= now) return latest;
    if (!showsZero && !b.blockedBy && !b.weeklyPaused) return latest;
    if (latest && !(resetMs > Date.parse(latest.resetAt))) return latest;
    return b;
  }, null);
}

const pauseStarts = new Map();
function pauseStart(provider, bucket, now) {
  const key = JSON.stringify([provider.providerType, provider.accountKey || provider.id, bucket.id]);
  const storageKey = 'quota.pause.' + key;
  let saved = pauseStarts.get(key);
  if (!saved) {
    try { saved = JSON.parse(localStorage.getItem(storageKey)); } catch {}
  }
  const history = Number.isFinite(bucket.exhaustedAt) && bucket.exhaustedAt <= now
    ? bucket.exhaustedAt : now;
  if (saved?.reset !== bucket.resetAt || !Number.isFinite(saved.start) || saved.start > history) {
    saved = {reset:bucket.resetAt, start:history};
    try { localStorage.setItem(storageKey, JSON.stringify(saved)); } catch {}
  }
  pauseStarts.set(key, saved);
  return saved.start;
}

function updateResetRing(ring, now) {
  const end = Number(ring.dataset.deadline);
  const left = Math.max(0, Math.min(1, (end - now) / Math.max(1, end - Number(ring.dataset.start))));
  ring.style.strokeDashoffset = String(100 * (1 - left));
  const notice = ring.closest('.weekly-notice');
  notice.dataset.stage = left > .75 ? 'red' : left > .5 ? 'orange' : left > .2 ? 'yellow' : 'green';
  setText(notice.querySelector('time'), formatCountdown(Number(ring.dataset.deadline), now));
}

function resetIndicator(provider, bucket, now) {
  const notice = document.createElement('div');
  const weekly = bucket.windowSeconds === 604800 || /weekly/i.test(bucket.id + ' ' + bucket.label)
    || (!bucket.windowSeconds && /secondary/i.test(bucket.id));
  const period = weekly ? 'Weekly' : bucket.windowSeconds && bucket.windowSeconds !== 18000 ? 'Session' : '5-hour';
  notice.className = 'weekly-notice';
  notice.innerHTML = '<div class="reset-summary"><svg viewBox="0 0 36 36" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" aria-hidden="true">' +
    '<circle cx="18" cy="18" r="16" opacity=".18"/>' +
    '<circle class="reset-ring" cx="18" cy="18" r="16" pathLength="100" stroke-dasharray="100" transform="rotate(-90 18 18)"/>' +
    '</svg><div><strong>' + period + ' limit reached</strong><span>Resets in <time></time></span></div></div>';
  notice.querySelector('time').dateTime = bucket.resetAt;
  const ring = notice.querySelector('.reset-ring');
  ring.dataset.deadline = Date.parse(bucket.resetAt);
  const windowSeconds = weekly ? 604800 : bucket.windowSeconds || 18000;
  ring.dataset.start = windowSeconds === 604800 || windowSeconds === 18000
    ? Number(ring.dataset.deadline) - windowSeconds * 1000
    : pauseStart(provider, bucket, now);
  updateResetRing(ring, now);
  return notice;
}

// Derive the refill from the saved timestamp without overwriting the provider reading.
function projectQuota(provider, now) {
  if (!provider.sections) return provider;
  return {...provider, sections: provider.sections.map(section => ({
    ...section, buckets: section.buckets?.map(bucket => {
      const deadline = new Date(bucket.resetAt ?? NaN).getTime();
      const hasLiveVaultSession = provider.hasPersistentSession === true && provider.status === 'live';
      const needsSessionSync = (provider.providerType || provider.id) === 'antigravity' &&
        bucket.windowSeconds === 18000 &&
        ((!hasLiveVaultSession && provider.isActiveAccount === false) || provider.status === 'cached' || bucket.pendingSync);
      if (needsSessionSync && !bucket.estimatedReset && !Number.isFinite(deadline) && bucket.remainingPct === 100 && !bucket.unlimited) {
        return {...bucket, remainingPct:null, usedPct:null, pendingSync:true, rate:null,
          detail:'Sign in to confirm the five-hour balance.'};
      }
      if (deadline > now) nextReset = Math.min(nextReset, deadline);
      if (deadline <= now && !bucket.unlimited) {
        const sub = provider.subscription;
        if (sub?.status !== 'expired' && !(sub?.willRenew !== true && new Date(sub?.endsAt ?? NaN).getTime() <= now)) {
          return {...bucket, resetAt:null, rate:null, remainingPct:100, usedPct:0,
            pendingSync:false, lastVerifiedAt:null, blockedBy:null, estimatedReset:true, refilledAt:bucket.resetAt, detail:null};
        }
        const last = bucket.remainingPct;
        const label = typeof last === 'number' ? 'Last window ended with ' + formatPct(last) + ' remaining. ' : '';
        return {...bucket, resetAt:null, rate:null, remainingPct:null, usedPct:null,
          pendingSync:true, lastVerifiedAt:null, blockedBy:null, expiredWindow:true,
          detail:label + 'Refresh or sign in to get the current reading.'};
      }
      // Keep fractional balances in history, but show only usable whole percentages here.
      if ((provider.providerType || provider.id) === 'antigravity' &&
          (/weekly/i.test(bucket.id) || bucket.label === 'Weekly') && !bucket.unlimited &&
          (bucket.weeklyPaused ?? (bucket.remainingPct > 0 && bucket.remainingPct < 1))) {
        return {...bucket, remainingPct:0, usedPct:100};
      }
      return bucket;
    })
  }))};
}

let countdownTimer = null;
let inTick = false;
let lastSubDay = calendarDay();
const liveNodes = { resets: [], subs: [], tickets: [], paces: [] };

function refreshLiveNodeCache() {
  liveNodes.rings = els.providerList.querySelectorAll('.reset-ring');
  liveNodes.resets = Array.from(els.providerList.querySelectorAll('[data-reset-at]'));
  liveNodes.subs = Array.from(els.providerList.querySelectorAll('[data-sub-ends-at]'));
  liveNodes.tickets = Array.from(els.providerList.querySelectorAll('[data-ticket-expires-at]'));
  liveNodes.paces = Array.from(els.providerList.querySelectorAll('[data-pace-reset]'));
  const now = Date.now();
  for (const node of liveNodes.subs) updateBillingCountdown(node, now);
  lastSubDay = calendarDay(now);
}

function stopCountdownTimer() {
  if (countdownTimer !== null) {
    clearTimeout(countdownTimer);
    countdownTimer = null;
  }
}

function scheduleCountdownTick(delayMs) {
  stopCountdownTimer();
  if (document.hidden || !Number.isFinite(delayMs)) return;
  countdownTimer = setTimeout(() => {
    countdownTimer = null;
    tickCountdowns();
  }, Math.max(250, Math.ceil(delayMs)));
}

function tickCountdowns() {
  stopCountdownTimer();
  if (document.hidden || inTick) return;
  inTick = true;
  try {
    const now = Date.now();
    let nextDelay = Infinity;
    const syncDelay = updateSyncTimestamp(now);
    if (syncDelay !== null) nextDelay = Math.min(nextDelay, syncDelay);

    let pingUnlockDue = false;
    for (const el of document.querySelectorAll('.account-ping-btn[data-unlock-ms], .va-ping-btn[data-unlock-ms]')) {
      const unlockMs = Number(el.dataset.unlockMs);
      if (!Number.isFinite(unlockMs)) continue;
      if (unlockMs <= now) pingUnlockDue = true;
      else nextDelay = Math.min(nextDelay, unlockMs - now + 50);
    }
    if (pingUnlockDue) {
      renderProviders();
      if (state.settingsOpen && state.config) applyConfigToDom(state.config);
    }

    if (state.settingsOpen) {
      if (Number.isFinite(nextDelay)) scheduleCountdownTick(nextDelay);
      return;
    }

    if (now >= nextReset) renderProviders();
    for (const ring of liveNodes.rings || []) {
      updateResetRing(ring, now);
      nextDelay = Math.min(nextDelay, 1000);
    }
    if ((liveNodes.rings || []).length) syncMascotSnapshot();
    if (Number.isFinite(nextReset)) {
      nextDelay = Math.min(nextDelay, Math.max(250, nextReset - now + 50));
    }
    if (analyticsEnabled) countVisibleReading(now);

    for (const node of liveNodes.resets) {
      const iso = node.dataset.resetAt;
      if (!iso) continue;
      setText(node, formatCountdown(iso, now));
      const targetMs = Number(node.dataset.resetMs);
      if (Number.isFinite(targetMs)) {
        const diffMs = targetMs - now;
        if (diffMs >= 60000) {
          const rem = diffMs % 60000;
          nextDelay = Math.min(nextDelay, diffMs === 60000 ? 50 : (rem || 60000) + 50);
        }
      }
    }

    const today = calendarDay(now);
    if (liveNodes.subs.length) {
      const midnight = new Date(now);
      midnight.setHours(24, 0, 0, 0);
      nextDelay = Math.min(nextDelay, midnight.getTime() - now + 50);
    }
    if (today !== lastSubDay) {
      lastSubDay = today;
      for (const node of liveNodes.subs) {
        updateBillingCountdown(node, now);
      }
    }

    for (const node of liveNodes.tickets) {
      const iso = node.dataset.ticketExpiresAt;
      if (!iso) continue;
      const info = formatTicketExpiry(iso, now);
      if (!info) continue;
      const expEl = node.querySelector('.reset-ticket-exp');
      if (expEl) setText(expEl, info.text);
      node.classList.toggle('is-expiring', info.expiringSoon);
      node.classList.toggle('is-expiring-urgent', info.urgent);
      nextDelay = Math.min(nextDelay, 60000);
    }

    for (const node of liveNodes.paces) {
      const iso = node.dataset.paceReset;
      const winSec = Number(node.dataset.paceWindow);
      const mode = node.dataset.paceMode || 'remaining';
      const pct = computeLivePacePct(iso, winSec, mode, now);
      if (pct === null || pct <= 0.5 || pct >= 99.5) {
        if (!node.hidden) node.hidden = true;
      } else {
        if (node.hidden) node.hidden = false;
        const rounded = String(Math.round(pct));
        if (node.dataset.paceRounded !== rounded) {
          node.dataset.paceRounded = rounded;
          node.style.left = rounded + '%';
        }
        nextDelay = Math.min(nextDelay, 60000);
      }
    }

    if (Number.isFinite(nextDelay)) scheduleCountdownTick(nextDelay);
  } finally {
    inTick = false;
  }
}

function openSubOverlay(providerId, accountKey = null, allowOverSettings = false) {
  state.openClaimProvider = null;
  state.openSubModalProvider = providerId;
  state.openSubModalAccountKey = accountKey;
  state.openSubOverSettings = Boolean(allowOverSettings);
  renderClaimOverlay();
  renderSubOverlay();
}

function closeSubOverlay() {
  if (!state.openSubModalProvider) return;
  state.openSubModalProvider = null;
  state.openSubModalAccountKey = null;
  state.openSubOverSettings = false;
  renderSubOverlay();
  if (state.settingsOpen) applyConfigToDom(state.config);
}

function renderSubOverlay() {
  if (!els.subOverlay || !els.subSheet) return;
  const pid = state.openSubModalProvider;
  if (!pid || (state.settingsOpen && !state.openSubOverSettings)) {
    els.subOverlay.hidden = true;
    els.subSheet.textContent = '';
    return;
  }

  const liveProv = (state.snapshot?.providers || []).find(p =>
    p.id === pid && (!state.openSubModalAccountKey || p.accountKey === state.openSubModalAccountKey));
  const baseId = liveProv?.providerType || (pid.includes(':') ? pid.split(':')[0] : pid);
  const provDef = AUTO_PROVIDERS.find((p) => p.id === baseId);
  if (!provDef && !liveProv) {
    state.openSubModalProvider = null;
    state.openSubModalAccountKey = null;
    els.subOverlay.hidden = true;
    els.subSheet.textContent = '';
    return;
  }

  const acctKey = state.openSubModalAccountKey || liveProv?.accountKey || null;
  const acctSubStoreKey = acctKey ? `${baseId}:${acctKey}` : null;
  const acctDisplay = liveProv?.accountLabel ? ` · ${liveProv.accountLabel}` : '';
  const name = (liveProv?.name || provDef?.label || baseId) + acctDisplay;
  const providerDate = !acctKey || (pid === baseId && liveProv?.accountKey === acctKey);
  const currentSubCfg = (acctSubStoreKey && state.config?.accountSubscriptions?.[acctSubStoreKey])
    || (providerDate ? state.config?.providers?.[baseId]?.subscription : null);
  const liveSub = liveProv?.subscription || null;
  const billingUrl = liveSub?.actionUrl || liveProv?.billingUrl || provDef?.billingUrl || null;
  const billingLabel = provDef?.billingLabel || 'Billing page';

  els.subSheet.textContent = '';

  const head = document.createElement('div');
  head.className = 'claim-head';

  const title = document.createElement('h2');
  title.className = 'claim-title';
  title.id = 'sub-overlay-title';
  title.textContent = name + ' · Billing';
  head.appendChild(title);

  const closeX = document.createElement('button');
  closeX.type = 'button';
  closeX.className = 'icon-btn';
  closeX.setAttribute('aria-label', 'Close billing settings');
  closeX.appendChild(glyph('x'));
  closeX.addEventListener('click', closeSubOverlay);
  head.appendChild(closeX);
  els.subSheet.appendChild(head);

  const subNote = document.createElement('div');
  subNote.className = 'claim-sub';
  if (liveSub?.status === 'past_due') {
    subNote.classList.add('is-overdue');
    subNote.textContent = 'Your provider reports an overdue payment.';
  } else {
    subNote.textContent = 'These dates only affect Usage Watch.';
  }
  els.subSheet.appendChild(subNote);

  const form = document.createElement('div');
  form.className = 'sub-sheet-form';
  const mode = document.createElement('div');
  mode.className = 'pill-seg billing-mode';
  mode.setAttribute('role', 'group');
  mode.setAttribute('aria-label', 'Which date do you know?');
  const purchase = document.createElement('button');
  const due = document.createElement('button');
  purchase.textContent = 'Purchase date';
  for (const button of [purchase, due]) {
    button.type = 'button';
    button.className = 'seg-btn';
    mode.appendChild(button);
  }
  form.appendChild(mode);

  const dateRow = document.createElement('div');
  dateRow.className = 'sub-editor-row';
  const dateLbl = document.createElement('label');
  dateLbl.className = 'sub-editor-label';
  dateLbl.setAttribute('for', 'sub-modal-date');
  dateLbl.textContent = 'Purchased on';
  const dateInput = document.createElement('input');
  dateInput.type = 'date';
  dateInput.id = 'sub-modal-date';
  dateInput.className = 'sub-date-input';
  const dates = {
    purchaseDate: currentSubCfg?.purchaseDate || '',
    dueDate: currentSubCfg?.dueDate || liveSub?.endsAt?.slice(0, 10) || ''
  };
  let field = currentSubCfg?.purchaseDate || !dates.dueDate ? 'purchaseDate' : 'dueDate';
  dateInput.value = dates[field];
  dateInput.required = true;
  dateRow.appendChild(dateLbl);
  dateRow.appendChild(dateInput);
  form.appendChild(dateRow);

  const cycleRow = document.createElement('div');
  cycleRow.className = 'sub-editor-row';
  const cycleLbl = document.createElement('label');
  cycleLbl.className = 'sub-editor-label';
  cycleLbl.setAttribute('for', 'sub-modal-cycle');
  cycleLbl.textContent = 'Cycle';
  const cycleSelect = document.createElement('select');
  cycleSelect.id = 'sub-modal-cycle';
  cycleSelect.className = 'select-input sub-cycle-select';
  const defaultCycle = currentSubCfg?.cycle || (liveSub?.billingPeriod === 'yearly' ? 'yearly' : 'monthly');
  for (const [val, text] of [['monthly', 'Monthly'], ['yearly', 'Yearly'], ['once', 'One-time']]) {
    const opt = document.createElement('option');
    opt.value = val;
    opt.textContent = text;
    if (defaultCycle === val) opt.selected = true;
    cycleSelect.appendChild(opt);
  }
  cycleRow.appendChild(cycleLbl);
  cycleRow.appendChild(cycleSelect);
  form.appendChild(cycleRow);

  const renewRow = document.createElement('div');
  renewRow.className = 'sub-editor-row';
  const renewWrap = document.createElement('label');
  renewWrap.className = 'sub-renew-label';
  const renewCheck = document.createElement('input');
  renewCheck.type = 'checkbox';
  renewCheck.id = 'sub-modal-autorenew';
  renewCheck.className = 'toggle-check';
  const isOnce = defaultCycle === 'once';
  renewCheck.checked = !isOnce && (currentSubCfg?.autoRenew ?? liveSub?.willRenew ?? true);
  renewCheck.disabled = isOnce;
  const renewTxt = document.createElement('span');
  renewTxt.textContent = 'My plan renews automatically';
  renewWrap.appendChild(renewCheck);
  renewWrap.appendChild(renewTxt);
  renewRow.appendChild(renewWrap);
  form.appendChild(renewRow);

  const preview = document.createElement('div');
  preview.className = 'billing-preview';
  preview.setAttribute('role', 'status');
  form.appendChild(preview);

  function subscriptionInput() {
    return { [field]: dateInput.value, cycle: cycleSelect.value, autoRenew: cycleSelect.value !== 'once' && renewCheck.checked };
  }

  function displayDate(nextField) {
    if (nextField !== field) {
      dates[field] = dateInput.value;
      field = nextField;
      dateInput.value = dates[field];
    }
    const once = cycleSelect.value === 'once';
    mode.hidden = once;
    renewRow.hidden = once;
    const renews = !once && renewCheck.checked;
    due.textContent = renews ? 'Renewal date' : 'End date';
    dateLbl.textContent = field === 'purchaseDate' ? 'Purchased on' : renews ? 'Renews on' : 'Ends on';
    for (const btn of [purchase, due]) {
      const selected = (btn === purchase) === (field === 'purchaseDate');
      btn.classList.toggle('is-selected', selected);
      btn.setAttribute('aria-pressed', String(selected));
    }
    const result = resolveManualDateWindow(subscriptionInput());
    saveBtn.disabled = !result;
    preview.classList.toggle('is-empty', !result);
    if (!result) {
      preview.textContent = field === 'purchaseDate' ? 'Enter the date you bought your plan.' : 'Enter the date shown by your provider.';
      return;
    }
    const action = result.status === 'expired' ? 'Ended' : result.willRenew ? 'Renews' : 'Ends';
    preview.textContent = action + ' ' + fullBillingDate.format(new Date(result.endsAt));
  }

  purchase.addEventListener('click', () => displayDate('purchaseDate'));
  due.addEventListener('click', () => displayDate('dueDate'));
  dateInput.addEventListener('input', () => displayDate(field));
  renewCheck.addEventListener('change', () => displayDate(field));
  let recurringField = field;
  cycleSelect.addEventListener('change', () => {
    if (!renewCheck.disabled) recurringField = field;
    renewCheck.disabled = cycleSelect.value === 'once';
    displayDate(renewCheck.disabled ? 'dueDate' : recurringField);
  });

  els.subSheet.appendChild(form);

  const actions = document.createElement('div');
  actions.className = 'claim-actions';

  const saveBtn = document.createElement('button');
  saveBtn.type = 'button';
  saveBtn.className = 'btn-xs';
  saveBtn.id = 'btn-sub-modal-save';
  saveBtn.textContent = 'Save';
  saveBtn.addEventListener('click', async () => {
    const subscription = subscriptionInput();
    if (!resolveManualDateWindow(subscription)) return;
    const patch = acctSubStoreKey
      ? { accountSubscriptions: { [acctSubStoreKey]: subscription } }
      : { providers: { [baseId]: { subscription } } };
    await saveConfigAuto(patch);
    closeSubOverlay();
  });
  actions.appendChild(saveBtn);

  if (billingUrl) {
    const checkBtn = document.createElement('button');
    checkBtn.type = 'button';
    checkBtn.className = 'btn-xs btn-ghost';
    checkBtn.textContent = billingLabel;
    checkBtn.dataset.tip = 'Check renewal date';
    checkBtn.addEventListener('click', () => {
      window.usageWatch.openExternal(billingUrl);
    });
    actions.appendChild(checkBtn);
  }

  if (currentSubCfg) {
    const clearBtn = document.createElement('button');
    clearBtn.type = 'button';
    clearBtn.className = 'btn-xs btn-ghost';
    clearBtn.id = 'btn-sub-modal-clear';
    clearBtn.textContent = 'Clear';
    clearBtn.addEventListener('click', async () => {
      const patch = acctSubStoreKey
        ? { accountSubscriptions: { [acctSubStoreKey]: null } }
        : { providers: { [baseId]: { subscription: null } } };
      await saveConfigAuto(patch);
      closeSubOverlay();
    });
    actions.appendChild(clearBtn);
  }

  displayDate(field);
  els.subSheet.appendChild(actions);
  els.subOverlay.hidden = false;
}

function buildSubscriptionStrip(prov, now = Date.now()) {
  const sub = prov?.subscription;
  const baseId = prov?.providerType || (prov?.id?.includes(':') ? prov.id.split(':')[0] : prov?.id);
  const isBuiltin = AUTO_PROVIDERS.some((p) => p.id === baseId);

  // Automatic-first: only render subscription strip when API detected a date or user set one.
  // Never nag with an empty "Payment due · Set date" prompt on providers without API dates.
  if (!sub || typeof sub !== 'object') {
    return null;
  }

  const urgency = sub.urgency || 'normal';
  const isAutoRenew = sub.willRenew === true && sub.status === 'active';
  const isCanceling = sub.status === 'canceling' || sub.willRenew === false;
  const strip = document.createElement('div');
  strip.className = `sub-strip is-${urgency}${isAutoRenew ? ' is-autorenew' : ''}${isCanceling ? ' is-canceling' : ''}${isBuiltin ? ' is-editable' : ''}`;
  strip.dataset.subStatus = sub.status || 'active';
  billingTip(strip, sub, isBuiltin);

  const left = document.createElement('div');
  left.className = 'sub-left';
  if (sub.status === 'past_due' || sub.status === 'expired') {
    left.appendChild(glyph('triangle-alert', 13));
  } else if (isCanceling) {
    left.appendChild(glyph('circle-off', 12));
  } else if (isAutoRenew) {
    left.appendChild(glyph('repeat-2', 13));
  } else {
    left.appendChild(glyph('calendar-days', 13));
  }

  const lbl = document.createElement('span');
  lbl.className = 'sub-label';
  lbl.textContent = (sub.label || 'Subscription').replace(/^Auto-renews /, 'Renews ');
  left.appendChild(lbl);
  strip.appendChild(left);

  const right = document.createElement('div');
  right.className = 'sub-right';

  if (sub.status === 'past_due') {
    if (sub.actionUrl) {
      const payBtn = document.createElement('button');
      payBtn.type = 'button';
      payBtn.className = 'sub-pay-btn';
      payBtn.textContent = 'Pay';
      payBtn.dataset.tip = 'Open billing page';
      payBtn.setAttribute('aria-label', 'Open billing page to pay overdue subscription');
      payBtn.addEventListener('click', (e) => {
        e.stopPropagation();
        window.usageWatch.openExternal(sub.actionUrl);
      });
      right.appendChild(payBtn);
    } else {
      const tag = document.createElement('span');
      tag.className = 'sub-time';
      tag.textContent = 'Overdue';
      right.appendChild(tag);
    }
  } else if (sub.status === 'expired') {
    const tag = document.createElement('span');
    tag.className = 'sub-time';
    tag.textContent = 'Ended';
    right.appendChild(tag);
  } else if (sub.endsAt) {
    const countdown = document.createElement('span');
    countdown.className = 'sub-time tabular';
    countdown.dataset.subEndsAt = sub.endsAt;
    countdown.textContent = billingCountdown(sub.endsAt, now);
    right.appendChild(countdown);
  }

  strip.appendChild(right);
  if (isBuiltin) {
    strip.setAttribute('role', 'button');
    strip.tabIndex = 0;
    strip.addEventListener('click', () => openSubOverlay(prov.id, prov.accountKey || null));
    strip.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' || e.key === ' ') {
        e.preventDefault();
        openSubOverlay(prov.id, prov.accountKey || null);
      }
    });
  }
  return strip;
}

function getPrimaryRemainingMetric(prov) {
  let lowest = null;
  let hasFast = false;
  for (const sec of prov.sections || []) {
    for (const b of sec.buckets || []) {
      if (b.unlimited || b.pendingSync) continue;
      if (typeof b.remainingPct === 'number') {
        const effective = b.blockedBy ? 0 : b.remainingPct;
        if (lowest === null || effective < lowest) lowest = effective;
        if (b.rate && b.rate.paceStatus === 'fast') hasFast = true;
      }
    }
  }
  return { lowest, hasFast };
}

function computeSwitchAdvice(accounts) {
  if (!Array.isArray(accounts) || accounts.length < 2) return null;
  const active = accounts.find((a) => a.isActiveAccount !== false) || accounts[0];
  const activeMetric = getPrimaryRemainingMetric(active);
  if (activeMetric.lowest === null) return null;

  let bestAlt = null;
  let bestPct = -1;
  for (const acc of accounts) {
    if (acc === active) continue;
    const m = getPrimaryRemainingMetric(acc);
    if (m.lowest !== null && m.lowest > bestPct) {
      bestPct = m.lowest;
      bestAlt = acc;
    }
  }
  if (!bestAlt || bestPct < 40) return null;

  const needsSwitch = activeMetric.lowest <= 25 || (activeMetric.hasFast && activeMetric.lowest <= 45);
  if (needsSwitch && (bestPct - activeMetric.lowest) >= 20) {
    return {
      urgent: activeMetric.lowest <= 20,
      text: `Switch to ${bestAlt.accountLabel || 'other account'} (${Math.round(bestPct)}% left)`
    };
  }
  return null;
}

function shortenHudBucketLabel(label) {
  if (!label) return '';
  if (/^5h\s*window$/i.test(label)) return '5h';
  if (/^3h\s*window$/i.test(label)) return '3h';
  if (/^weekly\s*limit$/i.test(label)) return 'Weekly';
  if (/^monthly\s*limit$/i.test(label)) return 'Monthly';
  return label;
}

function buildResetTicketButton(prov, now) {
  if (!prov.resetCredits || prov.resetCredits.available <= 0) return null;
  const rc = prov.resetCredits;
  const isOpen = state.openClaimProvider === prov.id;
  const expInfo = formatTicketExpiry(rc.expiresAt, now);
  const ticketBtn = document.createElement('button');
  ticketBtn.dataset.claimId = prov.id;
  ticketBtn.type = 'button';
  ticketBtn.className = `reset-ticket${rc.applicable > 0 ? ' is-ready' : ''}${expInfo?.expiringSoon ? ' is-expiring' : ''}${expInfo?.urgent ? ' is-expiring-urgent' : ''}${isOpen ? ' is-open' : ''}`;
  if (rc.expiresAt) ticketBtn.dataset.ticketExpiresAt = rc.expiresAt;

  const baseLabel = rc.applicable > 0
    ? `${rc.available} usage reset available (click to claim)`
    : `${rc.available} usage reset available (click for options)`;
  const expNote = expInfo
    ? (expInfo.expiringSoon
        ? ` · Expiring soon (${formatCountdown(rc.expiresAt, now)} left, ${formatShortDate(rc.expiresAt)})`
        : ` · Expires in ${formatCountdown(rc.expiresAt, now)} (${formatShortDate(rc.expiresAt)})`)
    : '';
  const labelTxt = `${baseLabel}${expNote}`;
  ticketBtn.dataset.tip = rc.available + (rc.available === 1 ? ' reset available' : ' resets available');
  ticketBtn.dataset.hint = expInfo ? 'Expires ' + formatShortDate(rc.expiresAt) : 'View options';
  ticketBtn.setAttribute('aria-label', labelTxt);
  ticketBtn.setAttribute('aria-expanded', String(isOpen));
  ticketBtn.appendChild(glyph('ticket', 14));

  if (rc.available > 1) {
    const cnt = document.createElement('span');
    cnt.className = 'reset-ticket-count';
    cnt.textContent = `×${rc.available}`;
    ticketBtn.appendChild(cnt);
  }

  if (expInfo) {
    const expEl = document.createElement('span');
    expEl.className = 'reset-ticket-exp';
    expEl.textContent = expInfo.text;
    ticketBtn.appendChild(expEl);
  }

  ticketBtn.addEventListener('click', () => {
    state.openClaimProvider = prov.id;
    delete state.claimStatus[prov.id];
    renderClaimOverlay();
  });

  return ticketBtn;
}

function buildSectionBuckets(sec, displayMode, perfectRateEnabled, now) {
  const bucketList = document.createElement('div');
  bucketList.className = 'bucket-list';

  for (const b of sec.buckets || []) {
    const hasNumericPct = b.remainingPct !== null && b.remainingPct !== undefined;
    const isPendingEmpty = b.pendingSync === true && !hasNumericPct;
    const pendingTip = isPendingEmpty ? pendingQuotaTip(b) : null;
    const showBarTrack = hasNumericPct || b.pendingSync === true;
    const row = document.createElement('div');
    row.dataset.bucketId = b.id || b.label;
    row.className = `bucket-row${showBarTrack ? ' has-bar' : ''}`;
    row.classList.toggle('is-carried', Boolean(b.pendingSync && hasNumericPct));

    const rate = perfectRateEnabled ? b.rate : null;
    if (!isPendingEmpty) {
      quotaTip(row, b, rate, displayMode);
    }

    const top = document.createElement('div');
    top.className = 'bucket-top';

    const label = document.createElement('span');
    label.className = 'bucket-label';
    label.textContent = shortenHudBucketLabel(b.label);
    if (/^weekly$/i.test(label.textContent)) label.dataset.mini = 'Wk';
    top.appendChild(label);

    const right = document.createElement('div');
    right.className = 'bucket-right';

    const reset = document.createElement('span');
    reset.className = 'bucket-reset';
    if (b.estimatedReset) {
      row.dataset.estimated = 'true';
      reset.textContent = 'Reset ~';
      row.dataset.tip = 'Estimated refill at ' + formatClockTarget(b.refilledAt) + '. Sync this account to confirm.';
    } else if (b.expiredWindow) {
      reset.textContent = 'Reset';
    } else if (b.pendingSync && b.lastVerifiedAt && !b.resetAt) {
      row.dataset.estimated = 'true';
      reset.textContent = 'Last seen';
    } else if (b.resetAt) {
      reset.dataset.resetAt = b.resetAt;
      const resetMs = new Date(b.resetAt).getTime();
      if (Number.isFinite(resetMs)) reset.dataset.resetMs = String(resetMs);
      reset.textContent = formatCountdown(b.resetAt, now);
    } else if (rate && rate.compactEta) {
      reset.classList.add('is-est');
      reset.textContent = rate.compactEta;
    } else if (isPendingEmpty || b.windowSeconds) {
      reset.textContent = b.remainingPct === 100 ? 'Ready' : 'Sync';
    }
    right.appendChild(reset);

    const pctEl = document.createElement('span');
    const lvl = getLevelClass(b.remainingPct, b.blockedBy, b.unlimited);
    pctEl.className = `bucket-pct ${lvl}${isPendingEmpty ? ' is-pending' : ''}`;
    if (b.unlimited) {
      pctEl.textContent = 'Unlim';
    } else if (isPendingEmpty) {
      pctEl.textContent = 'N/A';
      pctEl.dataset.tip = pendingTip.tip;
      pctEl.dataset.hint = pendingTip.hint;
      pctEl.dataset.tipDelay = '150';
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
      track.classList.toggle('is-pending', !hasNumericPct);
      if (isPendingEmpty) {
        track.tabIndex = 0;
        track.setAttribute('role', 'img');
        track.setAttribute(
          'aria-label',
          `${shortenHudBucketLabel(b.label) || 'Quota'}: N/A. ${pendingTip.tip}. ${pendingTip.hint}`
        );
        track.dataset.tip = pendingTip.tip;
        track.dataset.hint = pendingTip.hint;
        track.dataset.tipDelay = '150';
      }

      const clip = document.createElement('div');
      clip.className = 'meter-clip';

      if (hasNumericPct) {
        const fill = document.createElement('div');
        fill.className = `meter-fill ${lvl}${b.blockedBy ? ' is-gated' : ''}`;
        const barVal = displayMode === 'used' ? b.usedPct : b.remainingPct;
        fill.style.width = `${Math.max(0, Math.min(100, barVal))}%`;
        clip.appendChild(fill);
      }

      if (rate && rate.divisions && rate.divisions >= 2 && !b.blockedBy) {
        for (let i = 1; i < rate.divisions; i += 1) {
          const tick = document.createElement('span');
          tick.className = 'meter-tick';
          tick.style.left = `${(i / rate.divisions) * 100}%`;
          clip.appendChild(tick);
        }
      }

      track.appendChild(clip);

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
          const rounded = String(Math.round(pacePct));
          pace.dataset.paceRounded = rounded;
          pace.style.left = rounded + '%';
        }
        track.appendChild(pace);
      }

      row.appendChild(track);
    }

    const subText = b.blockedBy || (b.pendingSync ? '' : (b.detail || ''));
    if (subText) {
      const detail = document.createElement('div');
      detail.className = `bucket-detail${b.blockedBy ? ' is-gated' : ''}`;
      detail.textContent = subText;
      row.appendChild(detail);
    }

    bucketList.appendChild(row);
  }

  return bucketList;
}

function summarizeSectionLowest(sec, displayMode) {
  let lowest = null;
  for (const b of sec.buckets || []) {
    if (typeof b.remainingPct === 'number') {
      if (lowest === null || b.remainingPct < lowest) lowest = b.remainingPct;
    }
  }
  if (lowest === null) return '';
  const shown = displayMode === 'used' ? (100 - lowest) : lowest;
  return formatPct(shown);
}

function isAccountExhausted(prov, now = Date.now()) {
  if (!prov) return false;
  if (prov.exhausted === true) return true;
  if (pauseWindow(prov, now)) return true;
  for (const sec of prov.sections || []) {
    for (const b of sec.buckets || []) {
      if (!b || b.unlimited || b.expiredWindow || b.estimatedReset) continue;
      const resetMs = b.resetAt ? Date.parse(b.resetAt) : NaN;
      if (Number.isFinite(resetMs) && resetMs <= now) continue;
      const remZero = Number.isFinite(b.remainingPct) && (b.remainingPct <= 0 || Math.round(b.remainingPct) <= 0);
      const usedFull = Number.isFinite(b.usedPct) && b.usedPct >= 100;
      const blocked = typeof b.blockedBy === 'string' && b.blockedBy.trim().length > 0;
      if (remZero || usedFull || blocked || b.weeklyPaused === true) return true;
    }
  }
  return false;
}

function isAccountWorking(prov, provAct) {
  if (!provAct || !provAct.working) return false;
  if (isAccountExhausted(prov)) return false;
  if ((prov.providerType || prov.id) === 'antigravity' &&
      (prov.status !== 'live' || !prov.accountKey || !Array.isArray(provAct.activeAccountKeys))) return false;
  if (Array.isArray(provAct.activeAccountKeys) && prov.accountKey) {
    return provAct.activeAccountKeys.includes(String(prov.accountKey).toLowerCase());
  }
  return prov.isActiveAccount !== false;
}

function buildHeaderSubBadge(prov) {
  const sub = prov?.subscription;
  const pType = prov?.providerType || (prov?.id?.includes(':') ? prov.id.split(':')[0] : prov?.id);
  const isBuiltin = AUTO_PROVIDERS.some((p) => p.id === pType);
  if (!sub || typeof sub !== 'object') return null;

  const isAutoRenew = sub.willRenew === true && sub.status === 'active';
  const isCanceling = sub.status === 'canceling' || sub.willRenew === false;
  const btn = document.createElement('button');
  btn.type = 'button';
  btn.className = `account-head-sub${isAutoRenew ? ' is-autorenew' : ''}${isCanceling ? ' is-canceling' : ''}${sub.status === 'past_due' ? ' is-overdue' : ''}`;
  const ended = sub.status === 'expired';
  const icon = ended || isCanceling ? 'billing-end' : isAutoRenew ? 'billing-renew' : 'calendar-days';
  btn.appendChild(glyph(icon, 14));
  if ((isAutoRenew || isCanceling) && !ended && sub.status !== 'past_due' && sub.endsAt) {
    const days = document.createElement('span');
    days.className = 'billing-days';
    days.dataset.subEndsAt = sub.endsAt;
    updateBillingCountdown(days, Date.now());
    btn.appendChild(days);
  }
  btn.classList.toggle('is-overdue', ended || sub.status === 'past_due');
  billingTip(btn, sub, isBuiltin);
  btn.dataset.tipDelay = '160';
  btn.setAttribute('aria-label', btn.dataset.tip);
  if (isBuiltin) {
    btn.addEventListener('click', (e) => {
      e.stopPropagation();
      openSubOverlay(prov.id, prov.accountKey || null);
    });
  }
  return btn;
}

function renderAccountEntity(prov, groupHasMultiple, groupAccountKeys, displayMode, perfectRateEnabled, subscriptionDueEnabled, now, acctLayoutMode = 'grid') {
  const entity = document.createElement('div');
  const pType = prov.providerType || prov.id;
  const provAct = state.activity?.[pType] || state.activity?.[prov.id];
  const isWorking = isAccountWorking(prov, provAct);
  entity.className = `account-entity${isWorking ? ' is-working' : ''}`;
  entity.classList.toggle('is-saved', prov.status === 'cached');
  const inlineBilling = state.config?.ui?.compact || (groupHasMultiple && acctLayoutMode === 'stack');
  entity.dataset.accountCardId = prov.id;
  entity.dataset.accountKey = prov.accountKey || prov.id;
  entity.dataset.providerType = pType;
  entity.dataset.providerName = prov.name;
  entity.dataset.isActiveAccount = String(prov.isActiveAccount !== false);
  entity.dataset.readingStatus = prov.status || '';
  const mini = document.createElement('div');
  mini.className = 'mini-identity';
  const mark = providerMark(pType, prov.iconSvg);
  if (mark) mini.appendChild(mark);
  const nickname = document.createElement('span');
  nickname.textContent = prov.accountLabel || prov.name;
  mini.dataset.tip = [prov.name, prov.accountLabel, prov.status === 'cached' && 'Saved reading'].filter(Boolean).join(' · ');
  mini.appendChild(nickname);
  entity.appendChild(mini);

  // For multi-account groups, each equal tile gets a top-left drag grip handle + identity row.
  // Drag onto left/right edge for side-by-side grid, or top/bottom edge for vertical stack!
  if (groupHasMultiple) {
    const accHead = document.createElement('div');
    accHead.className = 'account-head';

    const accIdent = document.createElement('div');
    accIdent.className = 'account-ident';

    const grip = document.createElement('span');
    grip.className = 'account-drag-handle';
    grip.dataset.tip = 'Drag to rearrange';
    grip.dataset.hint = 'Side by side or stacked';
    grip.setAttribute('aria-label', `Reorder ${prov.accountLabel || 'account'}`);
    grip.appendChild(glyph('grip-vertical', 13));
    accIdent.appendChild(grip);

    // Enable drag only when initiated from the grip corner
    grip.addEventListener('pointerdown', () => { entity.draggable = true; });
    grip.addEventListener('pointerup', () => { entity.draggable = false; });
    entity.addEventListener('dragstart', (e) => {
      if (!entity.draggable) { e.preventDefault(); return; }
      e.stopPropagation();
      activeDrag = { kind: 'account', providerType: pType, accountKey: prov.accountKey || prov.id };
      entity.classList.add('is-dragging');
      window.UsageWatchMascot?.setDragging(true);
      try { e.dataTransfer.effectAllowed = 'move'; e.dataTransfer.setData('text/plain', prov.accountKey || prov.id); } catch {}
    });
    entity.addEventListener('dragend', () => {
      entity.draggable = false;
      entity.classList.remove('is-dragging');
      activeDrag = null;
      window.UsageWatchMascot?.setDragging(false);
      clearDropIndicators();
    });
    entity.addEventListener('dragover', (e) => {
      if (!activeDrag || activeDrag.kind !== 'account' || activeDrag.providerType !== pType) return;
      if (activeDrag.accountKey === (prov.accountKey || prov.id)) return;
      e.preventDefault();
      e.stopPropagation();
      const rect = entity.getBoundingClientRect();
      const rx = (e.clientX - rect.left) / Math.max(1, rect.width);
      const ry = (e.clientY - rect.top) / Math.max(1, rect.height);
      const dx = Math.min(rx, 1 - rx);
      const dy = Math.min(ry, 1 - ry);
      clearDropIndicators();
      if (dx < dy && dx < 0.34) {
        entity.classList.add(rx < 0.5 ? 'drop-left' : 'drop-right');
      } else {
        entity.classList.add(ry < 0.5 ? 'drop-before' : 'drop-after');
      }
    });
    entity.addEventListener('dragleave', () => {
      entity.classList.remove('drop-before', 'drop-after', 'drop-left', 'drop-right');
    });
    entity.addEventListener('drop', (e) => {
      if (!activeDrag || activeDrag.kind !== 'account' || activeDrag.providerType !== pType) return;
      const targetKey = prov.accountKey || prov.id;
      if (activeDrag.accountKey === targetKey) return;
      e.preventDefault();
      e.stopPropagation();
      const pos = entity.classList.contains('drop-left')
        ? 'left'
        : entity.classList.contains('drop-right')
          ? 'right'
          : entity.classList.contains('drop-before')
            ? 'before'
            : 'after';
      const nextLayout = (pos === 'left' || pos === 'right') ? 'grid' : 'stack';
      const nextOrder = reorderList(groupAccountKeys, activeDrag.accountKey, targetKey, pos);
      clearDropIndicators();
      activeDrag = null;
      window.UsageWatchMascot?.setDragging(false);
      saveConfigAuto({
        ui: {
          accountOrder: { [pType]: nextOrder },
          accountLayout: { [pType]: nextLayout }
        }
      });
    });

    const handle = document.createElement('span');
    handle.className = 'account-handle';
    handle.textContent = prov.accountLabel || prov.name;
    attachInlineAccountRename(accIdent, handle, pType, prov);

    if (prov.plan) {
      const plan = document.createElement('span');
      plan.className = 'provider-plan';
      plan.textContent = prov.plan;
      accIdent.appendChild(plan);
    }

    accHead.appendChild(accIdent);

    const accRight = document.createElement('div');
    accRight.className = 'account-head-right';

    const pingBtn = buildAccountPingButton(prov);
    if (pingBtn) accRight.appendChild(pingBtn);

    const ticketBtn = buildResetTicketButton(prov, now);
    if (ticketBtn) accRight.appendChild(ticketBtn);

    // In stacked multi-account layout (Options 04 & 05), show compact renewal/end badge right in the header row
    const useInlineHeaderSub = subscriptionDueEnabled && inlineBilling && Boolean(prov.subscription);
    if (useInlineHeaderSub) {
      const headSub = buildHeaderSubBadge(prov);
      if (headSub) accRight.appendChild(headSub);
    } else if (!prov.subscription && AUTO_PROVIDERS.some((p) => p.id === pType) && prov.plan !== 'Free') {
      const calBtn = document.createElement('button');
      calBtn.type = 'button';
      calBtn.className = 'account-date-btn';
      calBtn.dataset.tip = `Set billing date for ${prov.accountLabel || prov.name}`;
      calBtn.setAttribute('aria-label', `Set billing date for ${prov.accountLabel || prov.name}`);
      calBtn.appendChild(glyph('calendar-days', 13));
      calBtn.addEventListener('click', (e) => {
        e.stopPropagation();
        openSubOverlay(prov.id, prov.accountKey || null);
      });
      accRight.appendChild(calBtn);
    }

    if (prov.status && prov.status !== 'live' && prov.status !== 'cached') {
      const status = document.createElement('span');
      status.className = `provider-status ${prov.status === 'error' ? 'is-error' : ''}`;
      status.textContent = prov.status === 'rate_limited' ? 'Rate limit' : 'Offline';
      if (prov.statusDetail) status.dataset.tip = prov.statusDetail;
      accRight.appendChild(status);
    }

    const workingDot = document.createElement('span');
    workingDot.className = 'working-dot';
    workingDot.setAttribute('role', 'status');
    const workTip = isWorking
      ? (provAct.detail ? `${prov.name} is working · ${provAct.detail}` : `${prov.name} is working`)
      : '';
    workingDot.dataset.tip = 'Working';
    workingDot.setAttribute('aria-label', workTip);
    workingDot.hidden = !isWorking;
    accRight.appendChild(workingDot);
    if (prov.accountKey && AUTO_PROVIDERS.some(p => p.id === pType)) {
      accRight.appendChild(visibilityButton(pType, prov.accountKey, prov.accountLabel || prov.name, 'account-hide'));
    }

    accHead.appendChild(accRight);
    entity.appendChild(accHead);
  }

  const pingStrip = buildPingFeedbackStrip(prov);
  if (pingStrip) entity.appendChild(pingStrip);

  if (!prov.sections || prov.sections.length === 0) {
    const note = document.createElement('p');
    note.className = prov.plan === 'Free' ? 'provider-free-note' : 'provider-error-note';
    note.textContent = prov.statusDetail || (prov.plan === 'Free' ? 'Free plan · no active usage quota' : 'No quota data returned');
    entity.appendChild(note);
    if (subscriptionDueEnabled && !inlineBilling) {
      const subStrip = buildSubscriptionStrip(prov, now);
      if (subStrip) entity.appendChild(subStrip);
    }
    return entity;
  }

  const showSecondary = Boolean(state.config?.ui?.showSecondarySections);
  const sectionsWrap = document.createElement('div');
  sectionsWrap.className = 'provider-sections';

  prov.sections.forEach((sec, secIdx) => {
    const isSecondary = prov.sections.length > 1 && secIdx > 0;
    const secEl = document.createElement('div');
    secEl.className = 'section-block';
    secEl.dataset.sectionId = sec.id || secIdx;

    if (isSecondary) {
      const toggleBtn = document.createElement('button');
      toggleBtn.type = 'button';
      toggleBtn.className = `secondary-toggle${showSecondary ? ' is-expanded' : ''}`;
      toggleBtn.setAttribute('aria-expanded', String(showSecondary));

      const leftSpan = document.createElement('span');
      leftSpan.className = 'secondary-toggle-left';
      const chev = document.createElement('span');
      chev.className = 'secondary-chevron';
      chev.appendChild(glyph('chevron-right', 13));
      leftSpan.appendChild(chev);
      const lblTxt = document.createElement('span');
      const rawSecLbl = sec.label || 'More models';
      lblTxt.textContent = /claude\s+and\s+gpt/i.test(rawSecLbl) ? 'Claude & GPT' : rawSecLbl;
      leftSpan.appendChild(lblTxt);
      toggleBtn.appendChild(leftSpan);

      const summaryPct = summarizeSectionLowest(sec, displayMode);
      const metaSpan = document.createElement('span');
      metaSpan.className = 'secondary-toggle-meta';
      metaSpan.textContent = summaryPct || '';
      metaSpan.hidden = !summaryPct || showSecondary;
      toggleBtn.appendChild(metaSpan);

      const bodyWrap = document.createElement('div');
      bodyWrap.className = `secondary-body${showSecondary ? ' is-open' : ''}`;
      const bodyInner = document.createElement('div');
      bodyInner.className = 'secondary-body-inner';
      bodyInner.appendChild(buildSectionBuckets(sec, displayMode, perfectRateEnabled, now));
      bodyWrap.appendChild(bodyInner);
      bodyWrap.inert = !showSecondary;

      toggleBtn.addEventListener('click', () => {
        const nextOpen = !Boolean(state.config?.ui?.showSecondarySections);
        setSecondaryOpen(nextOpen);
        saveConfigAuto({ ui: { showSecondarySections: nextOpen } });
      });

      secEl.appendChild(toggleBtn);
      secEl.appendChild(bodyWrap);
      sectionsWrap.appendChild(secEl);
      return;
    }

    if (sec.label && prov.sections.length > 1) {
      const secLabel = document.createElement('h2');
      secLabel.className = 'section-label';
      secLabel.textContent = sec.label;
      secEl.appendChild(secLabel);
    }

    secEl.appendChild(buildSectionBuckets(sec, displayMode, perfectRateEnabled, now));
    sectionsWrap.appendChild(secEl);
  });

  entity.appendChild(sectionsWrap);
  const miniPing = buildAccountPingButton(prov);
  const fiveHBucket = getAccount5hWindow(prov)?.bucket;
  if (miniPing && fiveHBucket) {
    miniPing.classList.add('mini-ping-btn');
    const wantedId = fiveHBucket.id || fiveHBucket.label;
    const rows = sectionsWrap.querySelectorAll('.bucket-list > .bucket-row');
    const fiveHRow = Array.from(rows).find((r) => r.dataset.bucketId === wantedId);
    if (fiveHRow) fiveHRow.after(miniPing);
  }
  const pause = pauseWindow(prov, now);
  if (pause) {
    entity.classList.add('weekly-paused');
    if (prov.resetCredits?.available > 0) entity.classList.add('has-ticket');
    entity.appendChild(resetIndicator(prov, pause, now));
  }
  if (subscriptionDueEnabled && !inlineBilling) {
    const subStrip = buildSubscriptionStrip(prov, now);
    if (subStrip) {
      entity.appendChild(subStrip);
    }
  }
  return entity;
}

function setSecondaryOpen(open) {
  const toggles = [...els.providerList.querySelectorAll('.secondary-toggle')];
  const bodies = toggles.map(btn => btn.nextElementSibling);
  toggles.forEach((btn, i) => {
    btn.classList.toggle('is-expanded', open);
    btn.setAttribute('aria-expanded', String(open));
    const meta = btn.querySelector('.secondary-toggle-meta');
    meta.hidden = open || !meta.textContent;
    const body = bodies[i];
    body.classList.toggle('is-open', open);
    body.inert = !open;
  });
  state.config.ui.showSecondarySections = open;
  if (!bodies.length || state.settingsOpen) return;
  requestFitHeight(true);
}

const cardMeta = new WeakMap();

// Only compare fields rendered by the HUD. Timestamps and derived rate estimates
// change on every poll even when the displayed account is identical.
function accountView(p) {
  const sub = p.subscription;
  return [p.id, p.accountKey, p.accountLabel, p.name, p.plan, p.status, p.statusDetail,
    p.isActiveAccount, Boolean(p.supportsPing), p.hasPersistentSession ?? null, p.sessionAuthError || null, pingViewFor(p), pingLockView(p),
    p.resetCredits, sub && [sub.status, sub.endsAt, sub.label, sub.urgency, sub.billingPeriod, sub.estimated,
      sub.willRenew, sub.actionUrl, sub.detail],
    p.sections?.map(s => [s.id, s.label, s.buckets?.map(b => [
      b.id, b.label, b.remainingPct, b.usedPct, b.blockedBy, b.detail, b.unlimited, b.pendingSync, b.pendingSync && b.lastVerifiedAt,
      b.resetAt, b.refilledAt, b.estimatedReset, b.expiredWindow, b.rate && [b.rate.compactEta, b.rate.mode, b.rate.paceStatus,
        b.rate.windowSeconds, b.rate.divisions, b.rate.shortNote]
    ])])];
}

function accountStructure(p, perfectRateEnabled) {
  const sub = p.subscription;
  const pause = pauseWindow(p);
  return [p.id, pause && [pause.id, pause.resetAt, pause.windowSeconds, pause.exhaustedAt], p.accountKey, p.accountLabel, p.name, p.plan, p.status, p.statusDetail,
    p.isActiveAccount, Boolean(p.supportsPing), p.hasPersistentSession ?? null, p.sessionAuthError || null, pingViewFor(p), pingLockView(p),
    p.resetCredits, sub && [sub.status, sub.endsAt, sub.label, sub.urgency, sub.billingPeriod, sub.estimated,
      sub.willRenew, sub.actionUrl, sub.detail],
    p.sections?.map((s, si) => [s.id || si, s.label, s.buckets?.map(b => {
      const hasNumericPct = b.remainingPct !== null && b.remainingPct !== undefined;
      const isPendingEmpty = b.pendingSync === true && !hasNumericPct;
      const showBarTrack = hasNumericPct || b.pendingSync === true;
      const rate = perfectRateEnabled ? b.rate : null;
      const hasPace = Boolean(rate && rate.mode === 'timed' && !b.blockedBy && b.resetAt && rate.windowSeconds);
      const hasDetail = Boolean(b.blockedBy || (b.pendingSync ? '' : (b.detail || '')));
      return [b.id || b.label, b.label, hasNumericPct, isPendingEmpty, showBarTrack,
        Boolean(b.unlimited), Boolean(b.blockedBy), rate?.divisions || 0, hasPace, hasDetail];
    })])];
}

function patchCardInPlace(card, grp, displayMode, perfectRateEnabled, now) {
  const entities = card.querySelectorAll('.account-entity');
  if (entities.length !== grp.accounts.length) return false;
  const showSecondary = Boolean(state.config?.ui?.showSecondarySections);

  for (let ai = 0; ai < grp.accounts.length; ai++) {
    const prov = grp.accounts[ai];
    const entity = entities[ai];
    if (entity.dataset.accountCardId !== prov.id) return false;
    const sections = prov.sections || [];
    const secEls = entity.querySelectorAll('.section-block');
    if (secEls.length !== sections.length) return false;

    for (let si = 0; si < sections.length; si++) {
      const sec = sections[si];
      const secEl = secEls[si];
      if (sections.length > 1 && si > 0) {
        const metaSpan = secEl.querySelector('.secondary-toggle-meta');
        if (metaSpan) {
          const summaryPct = summarizeSectionLowest(sec, displayMode);
          setText(metaSpan, summaryPct || '');
          metaSpan.hidden = !summaryPct || showSecondary;
        }
      }
      const buckets = sec.buckets || [];
      const rows = secEl.querySelectorAll('.bucket-row');
      if (rows.length !== buckets.length) return false;

      for (let bi = 0; bi < buckets.length; bi++) {
        const b = buckets[bi];
        const row = rows[bi];
        row.classList.toggle('is-carried', Boolean(b.pendingSync && b.remainingPct != null));
        const hasNumericPct = b.remainingPct !== null && b.remainingPct !== undefined;
        const isPendingEmpty = b.pendingSync === true && !hasNumericPct;
        const rate = perfectRateEnabled ? b.rate : null;

        if (!isPendingEmpty) {
          quotaTip(row, b, rate, displayMode);
        } else {
          delete row.dataset.tip;
          delete row.dataset.hint;
        }

        const reset = row.querySelector('.bucket-reset');
        if (!reset) return false;
        delete row.dataset.estimated;
        delete reset.dataset.resetAt;
        delete reset.dataset.resetMs;
        reset.classList.remove('is-est');
        if (b.estimatedReset) {
          row.dataset.estimated = 'true';
          setText(reset, 'Reset ~');
          row.dataset.tip = 'Estimated refill at ' + formatClockTarget(b.refilledAt) + '. Sync this account to confirm.';
        } else if (b.expiredWindow) {
          setText(reset, 'Reset');
        } else if (b.pendingSync && b.lastVerifiedAt && !b.resetAt) {
          row.dataset.estimated = 'true';
          setText(reset, 'Last seen');
        } else if (b.resetAt) {
          reset.dataset.resetAt = b.resetAt;
          const resetMs = new Date(b.resetAt).getTime();
          if (Number.isFinite(resetMs)) reset.dataset.resetMs = String(resetMs);
          setText(reset, formatCountdown(b.resetAt, now));
        } else if (rate && rate.compactEta) {
          reset.classList.add('is-est');
          setText(reset, rate.compactEta);
        } else {
          setText(reset, isPendingEmpty || b.windowSeconds ? (b.remainingPct === 100 ? 'Ready' : 'Sync') : '');
        }

        const pctEl = row.querySelector('.bucket-pct');
        if (!pctEl) return false;
        const lvl = getLevelClass(b.remainingPct, b.blockedBy, b.unlimited);
        pctEl.className = `bucket-pct ${lvl}${isPendingEmpty ? ' is-pending' : ''}`;
        if (b.unlimited) {
          setText(pctEl, 'Unlim');
        } else if (isPendingEmpty) {
          const pendingTip = pendingQuotaTip(b);
          setText(pctEl, 'N/A');
          pctEl.dataset.tip = pendingTip.tip;
          pctEl.dataset.hint = pendingTip.hint;
          pctEl.dataset.tipDelay = '150';
        } else if (!hasNumericPct) {
          setText(pctEl, b.detail ? 'OK' : '--');
        } else {
          const shownVal = displayMode === 'used' ? b.usedPct : b.remainingPct;
          setText(pctEl, formatPct(shownVal));
        }

        if (hasNumericPct) {
          const fill = row.querySelector('.meter-fill');
          if (!fill) return false;
          fill.className = `meter-fill ${lvl}${b.blockedBy ? ' is-gated' : ''}`;
          const barVal = displayMode === 'used' ? b.usedPct : b.remainingPct;
          const nextWidth = `${Math.max(0, Math.min(100, barVal))}%`;
          if (fill.style.width !== nextWidth) fill.style.width = nextWidth;
        }

        const pace = row.querySelector('.meter-pace');
        if (pace && rate && rate.mode === 'timed' && !b.blockedBy && b.resetAt && rate.windowSeconds) {
          pace.className = `meter-pace${rate.paceStatus === 'fast' ? ' is-fast' : rate.paceStatus === 'exhausted' ? ' is-exhausted' : ''}`;
          pace.dataset.paceReset = b.resetAt;
          pace.dataset.paceWindow = String(rate.windowSeconds);
          pace.dataset.paceMode = displayMode;
          const pacePct = computeLivePacePct(b.resetAt, rate.windowSeconds, displayMode, now);
          if (pacePct === null || pacePct <= 0.5 || pacePct >= 99.5) {
            if (!pace.hidden) pace.hidden = true;
          } else {
            if (pace.hidden) pace.hidden = false;
            const rounded = String(Math.round(pacePct));
            if (pace.dataset.paceRounded !== rounded) {
              pace.dataset.paceRounded = rounded;
              pace.style.left = rounded + '%';
            }
          }
        }

        const subText = b.blockedBy || (b.pendingSync ? '' : (b.detail || ''));
        const detail = row.querySelector('.bucket-detail');
        if (detail) {
          detail.className = `bucket-detail${b.blockedBy ? ' is-gated' : ''}`;
          setText(detail, subText);
        }
      }
    }
  }
  return true;
}

function meterKey(fill) {
  return JSON.stringify([fill.closest('.account-entity').dataset.accountCardId,
    fill.closest('.section-block').dataset.sectionId, fill.closest('.bucket-row').dataset.bucketId]);
}

function animateMeters(previous, card) {
  if (reduceMotion.matches || state.settingsOpen || document.hidden) return;
  const widths = new Map();
  for (const fill of previous?.querySelectorAll('.meter-fill') || []) {
    widths.set(meterKey(fill), parseFloat(fill.style.width));
  }
  for (const fill of card.querySelectorAll('.meter-fill')) {
    const from = widths.get(meterKey(fill)) ?? 0;
    const to = parseFloat(fill.style.width);
    if (to === from || !to) continue;
    fill.animate([{ transform: 'scaleX(' + (from / to) + ')' }, { transform: 'scaleX(1)' }],
      { duration: previous ? 260 : 400, easing: 'cubic-bezier(.22,.76,.2,1)' });
  }
}

function attachInlineAccountRename(parentEl, handleEl, pType, prov) {
  const startInlineRename = (e) => {
    e.stopPropagation();
    if (!prov.accountKey) return;
    const inp = document.createElement('input');
    inp.type = 'text';
    inp.className = 'hud-inline-nick';
    inp.value = prov.accountLabel || '';
    inp.maxLength = 48;
    handleEl.replaceWith(inp);
    inp.focus();
    inp.select();
    let done = false;
    const commit = async () => {
      if (done) return;
      done = true;
      const val = inp.value.trim();
      inp.replaceWith(handleEl);
      await window.usageWatch.renameAccount(pType, prov.accountKey, val);
      renderProviders();
      flashSaved();
    };
    inp.addEventListener('blur', commit);
    inp.addEventListener('keydown', (ev) => {
      if (ev.key === 'Enter') { ev.preventDefault(); inp.blur(); }
      if (ev.key === 'Escape') { done = true; inp.replaceWith(handleEl); renderProviders(); }
    });
  };
  handleEl.dataset.tip = handleEl.textContent;
  if (prov.accountKey) {
    handleEl.classList.add('is-renamable');
    handleEl.dataset.hint = 'Double-click to rename';
    handleEl.addEventListener('dblclick', startInlineRename);
  }
  parentEl.appendChild(handleEl);

  if (prov.accountKey) {
    const editBtn = document.createElement('button');
    editBtn.type = 'button';
    editBtn.className = 'account-edit-btn';
    editBtn.dataset.tip = `Rename ${prov.accountLabel || prov.name}`;
    editBtn.setAttribute('aria-label', `Rename ${prov.accountLabel || prov.name}`);
    editBtn.appendChild(glyph('pencil', 11));
    editBtn.addEventListener('click', startInlineRename);
    parentEl.appendChild(editBtn);
  }
}

function attachInlineProviderRename(parentEl, nameEl, providerType, defaultName) {
  const startProviderRename = (e) => {
    e.stopPropagation();
    const curLabel = state.config?.ui?.providerLabels?.[providerType] || defaultName;
    const inp = document.createElement('input');
    inp.type = 'text';
    inp.className = 'hud-inline-nick provider-inline-nick';
    inp.value = curLabel;
    inp.placeholder = defaultName;
    inp.maxLength = 48;
    nameEl.replaceWith(inp);
    inp.focus();
    inp.select();
    let done = false;
    const commit = async () => {
      if (done) return;
      done = true;
      const raw = inp.value.trim();
      const nextVal = (!raw || raw === defaultName) ? '' : raw;
      inp.replaceWith(nameEl);
      if (nextVal === (state.config?.ui?.providerLabels?.[providerType] || '')) return;
      await saveConfigAuto({ ui: { providerLabels: { [providerType]: nextVal } } });
      renderProviders();
    };
    inp.addEventListener('blur', commit);
    inp.addEventListener('keydown', (ev) => {
      if (ev.key === 'Enter') { ev.preventDefault(); inp.blur(); }
      if (ev.key === 'Escape') { done = true; inp.replaceWith(nameEl); renderProviders(); }
    });
  };
  nameEl.classList.add('is-renamable');
  nameEl.dataset.hint = 'Double-click to rename';
  nameEl.addEventListener('dblclick', startProviderRename);
  parentEl.appendChild(nameEl);
  return startProviderRename;
}

function isEmptyRecoveryMode() {
  const enabled = AUTO_PROVIDERS.filter(p => state.config?.providers?.[p.id]?.enabled !== false);
  const hasRemoved = (state.snapshot?.removedAccounts || []).length > 0 || state.availableAccounts.length > 0;
  return enabled.length === 0 || hasRemoved;
}

function renderEmptyState() {
  if (state.snapshot?.providers?.length && state.snapshot.providers.every(p =>
    p.accountKey && state.config.ui.hiddenAccounts?.includes((p.providerType || p.id) + ':' + p.accountKey))) {
    els.emptyState.querySelector('.state-title').textContent = 'All accounts are hidden';
    els.emptyState.querySelector('.state-sub').textContent = 'Show an account in Settings → Accounts.';
    els.btnEmptyRetry.hidden = true;
    return;
  }
  const enabled = AUTO_PROVIDERS.filter(p => state.config?.providers?.[p.id]?.enabled !== false);
  const removedProviders = state.config?.ui?.removedProviders || [];
  const removedAccounts = state.snapshot?.removedAccounts || [];
  const busy = state.loading || state.retrying;
  const allProvidersOff = !enabled.length;
  const allAccountsRemoved = !allProvidersOff && (removedAccounts.length > 0 || state.availableAccounts.length > 0);

  if (allProvidersOff) {
    const allRemoved = removedProviders.length >= AUTO_PROVIDERS.length;
    els.emptyState.querySelector('.state-title').textContent = allRemoved ? 'All providers removed' : 'All providers are hidden';
    els.emptyState.querySelector('.state-sub').textContent = 'Rescan in Accounts to add local accounts, or enable a provider.';
    els.btnEmptyRetry.hidden = false;
    els.btnEmptyRetry.disabled = state.rescanning;
    els.btnEmptyRetry.textContent = 'Rescan';
    return;
  }

  if (allAccountsRemoved) {
    els.emptyState.querySelector('.state-title').textContent = 'No visible accounts';
    els.emptyState.querySelector('.state-sub').textContent = 'Rescan in Accounts to add back signed-in local accounts.';
    els.btnEmptyRetry.hidden = false;
    els.btnEmptyRetry.disabled = state.rescanning;
    els.btnEmptyRetry.textContent = 'Rescan';
    return;
  }

  els.emptyState.querySelector('.state-title').textContent = busy ? 'Checking local sessions…'
    : state.refreshFailed ? 'Refresh failed' : 'No connected tools found';
  els.emptyState.querySelector('.state-sub').textContent = busy ? 'Looking for connected AI tools.'
    : state.refreshFailed ? 'Check your connection and try refreshing again.'
    : 'Sign in on this computer, then refresh. Enabled tools: ' + enabled.map(p => p.label).join(', ') + '.';
  els.btnEmptyRetry.hidden = false;
  els.btnEmptyRetry.disabled = busy;
  els.btnEmptyRetry.textContent = busy ? 'Checking…' : state.refreshFailed ? 'Try again' : 'Refresh';
}

async function refreshQuotas(manual = true) {
  if (state.retrying || state.loading) return;
  state.retrying = true;
  state.refreshFailed = false;
  renderEmptyState();
  try {
    const snapshot = await window.usageWatch.refresh(true, manual);
    if (!Array.isArray(snapshot?.providers)) throw new Error('Missing quota snapshot');
    state.snapshot = snapshot;
  } catch {
    state.refreshFailed = true;
  } finally {
    state.retrying = false;
    renderProviders();
    flushSessionRefresh();
  }
}

// Remember the deadline across polls: a fresh snapshot may already contain
// the next window by the time the widget wakes up.
const hiddenResets = new Map();
function renderReturnNotices(accounts, hidden, now) {
  const host = document.getElementById('return-notices');
  const rows = [];
  for (const id of hiddenResets.keys()) if (!hidden.has(id)) hiddenResets.delete(id);
  for (const p of accounts) {
    const id = (p.providerType || p.id) + ':' + p.accountKey;
    if (!hidden.has(id)) continue;
    const tracked = hiddenResets.get(id) || {};
    hiddenResets.set(id, tracked);
    const projected = projectQuota(p, now);
    const pause = pauseWindow(projected, now);
    const ticket = p.resetCredits;
    const expiry = Date.parse(ticket?.expiresAt);
    const available = ticket?.available > 0 && (!Number.isFinite(expiry) || expiry > now);
    if (available && expiry > now) nextReset = Math.min(nextReset, expiry);
    if (pause) {
      tracked.deadline = Date.parse(pause.resetAt);
      tracked.bucket = pause.id;
      tracked.message = null;
    } else if (tracked.deadline) {
      const current = projected.sections?.[0]?.buckets?.find(b => b.id === tracked.bucket);
      if (current?.remainingPct >= 1 && !current.pendingSync && !current.estimatedReset) {
        tracked.message = 'Usage available again';
        delete tracked.deadline;
      } else if (now >= tracked.deadline) {
        tracked.message = 'Reset due';
      }
    }
    const key = available ? 'ticket-' + ticket.expiresAt + '-' + ticket.available : tracked.message;
    if (!key) { tracked.dismissed = null; continue; }
    if (tracked.dismissed === key) continue;
    const row = document.createElement('div');
    row.className = 'return-notice';
    const label = document.createElement('span');
    label.textContent = (p.accountLabel || accountName(p)) + ' · ' + (available ? 'Reset ticket available' : tracked.message);
    const show = document.createElement('button');
    show.textContent = 'Show account';
    show.onclick = () => {
      changeList('hiddenAccounts', id, false);
      renderProviders();
    };
    const dismiss = document.createElement('button');
    dismiss.textContent = '×';
    dismiss.setAttribute('aria-label', 'Dismiss ' + label.textContent);
    dismiss.onclick = () => { tracked.dismissed = key; renderProviders(); };
    row.append(label, show, dismiss);
    rows.push(row);
  }
  host.hidden = !rows.length;
  host.replaceChildren(...rows);
}

function renderProviders() {
  const snap = state.snapshot;
  const displayMode = state.config?.ui?.displayMode || 'remaining';
  const perfectRateEnabled = state.config?.ui?.perfectRate !== false;
  const subscriptionDueEnabled = state.config?.ui?.subscriptionDue !== false;

  if (!snap && !state.refreshFailed) {
    els.loadingState.hidden = false;
    els.providerList.hidden = true;
    els.emptyState.hidden = true;
    return;
  }

  if (!els.loadingState.hidden) els.loadingState.hidden = true;
  updateSyncTimestamp();
  const hidden = new Set(state.config?.ui?.hiddenAccounts || []);
  const now = Date.now();
  nextReset = Infinity;
  if (snap) {
    renderReturnNotices(snap.providers || [], hidden, now);
    observeResetQuotaSnapshot(snap);
  }
  const providers = (snap?.providers || []).filter(p =>
    !p.accountKey || !hidden.has((p.providerType || p.id) + ':' + p.accountKey));

  if (providers.length === 0) {
    renderEmptyState();
    els.providerList.hidden = true;
    els.emptyState.hidden = false;
    els.providerList.replaceChildren();
    refreshLiveNodeCache();
    if (!els.accountPrompt.hidden) renderAccountPrompt();
    renderClaimOverlay();
    updateOverflowBar();
    scheduleAutoFit();
    return;
  }

  if (!els.emptyState.hidden) els.emptyState.hidden = true;
  if (els.providerList.hidden) els.providerList.hidden = false;
  const previous = new Map(Array.from(els.providerList.children, slot => [slot.dataset.providerId, slot.querySelector('.provider-card')]));
  const nextCards = [];

  // Group accounts by providerType into ONE unified section per provider
  const groups = [];
  const groupMap = new Map();
  for (const prov of providers) {
    const pType = prov.providerType || prov.id;
    let grp = groupMap.get(pType);
    if (!grp) {
      grp = { providerType: pType, name: prov.name, iconSvg: prov.iconSvg, accounts: [] };
      groupMap.set(pType, grp);
      groups.push(grp);
    }
    grp.accounts.push(prov);
  }

  // Apply user's persisted drag-and-drop provider order
  const savedProvOrder = Array.isArray(state.config?.ui?.providerOrder) ? state.config.ui.providerOrder : [];
  if (savedProvOrder.length > 0) {
    groups.sort((a, b) => {
      const ia = savedProvOrder.indexOf(a.providerType);
      const ib = savedProvOrder.indexOf(b.providerType);
      if (ia === -1 && ib === -1) return 0;
      if (ia === -1) return 1;
      if (ib === -1) return -1;
      return ia - ib;
    });
  }


  let patchedAny = false;
  for (const grp of groups) {
    grp.accounts = grp.accounts.map(p => projectQuota(p, now));
    // Apply user's persisted drag-and-drop account order within this provider
    const savedAcctOrder = state.config?.ui?.accountOrder?.[grp.providerType];
    if (Array.isArray(savedAcctOrder) && savedAcctOrder.length > 0 && grp.accounts.length > 1) {
      grp.accounts.sort((a, b) => {
        const ka = a.accountKey || a.id;
        const kb = b.accountKey || b.id;
        const ia = savedAcctOrder.indexOf(ka);
        const ib = savedAcctOrder.indexOf(kb);
        if (ia === -1 && ib === -1) return 0;
        if (ia === -1) return 1;
        if (ib === -1) return -1;
        return ia - ib;
      });
    }

    const first = grp.accounts[0];
    const hasMultiAccounts = grp.accounts.length > 1;
    const groupAccountKeys = grp.accounts.map((a) => a.accountKey || a.id);
    const acctLayoutMode = state.config?.ui?.accountLayout?.[grp.providerType] || 'grid';
    const provTint = getProviderTint(grp.providerType);
    const hasTint = Boolean(provTint);
    const old = previous.get(grp.providerType);
    const adviceHidden = state.config?.ui?.dismissedAdvice?.includes(grp.providerType) || false;
    const advice = !adviceHidden && computeSwitchAdvice(grp.accounts);
    const provLabel = state.config?.ui?.providerLabels?.[grp.providerType] || '';
    const sharedMeta = [state.config?.ui?.compact, acctLayoutMode, provTint, provLabel, displayMode, adviceHidden,
      advice ? [advice.urgent, advice.text] : null,
      perfectRateEnabled, subscriptionDueEnabled, groups.length > 1,
      providerMarks[grp.providerType] ? null : grp.iconSvg];
    const dataKey = JSON.stringify([grp.accounts.map(accountView), sharedMeta]);
    const structureKey = JSON.stringify([grp.accounts.map(p => accountStructure(p, perfectRateEnabled)), sharedMeta]);
    const prevMeta = old && cardMeta.get(old);
    if (old && (prevMeta?.dataKey === dataKey || old.querySelector('.hud-inline-nick:focus'))) {
      nextCards.push(old);
      continue;
    }
    if (old && prevMeta?.structureKey === structureKey && patchCardInPlace(old, grp, displayMode, perfectRateEnabled, now)) {
      prevMeta.dataKey = dataKey;
      patchedAny = true;
      nextCards.push(old);
      continue;
    }
    const grpAct = state.activity?.[grp.providerType] || state.activity?.[first.id];
    const isWorking = !hasMultiAccounts
      ? isAccountWorking(first, grpAct)
      : grp.accounts.some((a) => isAccountWorking(a, grpAct));

    const card = document.createElement('article');
    card.dataset.providerId = grp.providerType;
    card.dataset.providerName = grp.name;
    card.className = `provider-card${hasMultiAccounts ? ' has-multi-accounts' : ''}${hasTint ? ' has-tint' : ''}${isWorking ? ' is-working' : ''}`;
    if (hasTint) {
      card.style.setProperty('--prov-tint', provTint);
    }

    const head = document.createElement('div');
    head.className = 'provider-head';

    const ident = document.createElement('div');
    ident.className = 'provider-ident';

    // Top-left drag handle to reorder providers freely
    if (groups.length > 1) {
      const provGrip = document.createElement('span');
      provGrip.className = 'drag-handle';
      provGrip.dataset.tip = 'Drag to reorder provider';
      provGrip.setAttribute('aria-label', `Reorder ${grp.name}`);
      provGrip.appendChild(glyph('grip-vertical', 13));
      ident.appendChild(provGrip);

      provGrip.addEventListener('pointerdown', () => { card.draggable = true; });
      provGrip.addEventListener('pointerup', () => { card.draggable = false; });
      card.addEventListener('dragstart', (e) => {
        if (activeDrag && activeDrag.kind === 'account') return;
        if (!card.draggable) { e.preventDefault(); return; }
        activeDrag = { kind: 'provider', providerType: grp.providerType };
        card.classList.add('is-dragging');
        window.UsageWatchMascot?.setDragging(true);
        try { e.dataTransfer.effectAllowed = 'move'; e.dataTransfer.setData('text/plain', grp.providerType); } catch {}
      });
      card.addEventListener('dragend', () => {
        card.draggable = false;
        card.classList.remove('is-dragging');
        activeDrag = null;
        window.UsageWatchMascot?.setDragging(false);
        clearDropIndicators();
      });
      card.addEventListener('dragover', (e) => {
        if (!activeDrag || activeDrag.kind !== 'provider' || activeDrag.providerType === grp.providerType) return;
        e.preventDefault();
        const rect = card.getBoundingClientRect();
        const isTop = (e.clientY - rect.top) < rect.height / 2;
        clearDropIndicators();
        card.classList.add(isTop ? 'drop-before' : 'drop-after');
      });
      card.addEventListener('dragleave', () => {
        card.classList.remove('drop-before', 'drop-after');
      });
      card.addEventListener('drop', (e) => {
        if (!activeDrag || activeDrag.kind !== 'provider' || activeDrag.providerType === grp.providerType) return;
        e.preventDefault();
        const pos = card.classList.contains('drop-before') ? 'before' : 'after';
        const order = Array.from(els.providerList.children, el => el.dataset.providerId);
        const nextOrder = reorderList(order, activeDrag.providerType, grp.providerType, pos);
        clearDropIndicators();
        activeDrag = null;
        window.UsageWatchMascot?.setDragging(false);
        saveConfigAuto({ ui: { providerOrder: nextOrder } });
      });
    }

    const logoNode = providerMark(grp.providerType, grp.iconSvg);
    if (logoNode) ident.appendChild(logoNode);

    const customProvLabel = state.config?.ui?.providerLabels?.[grp.providerType] || '';
    const displayProvName = customProvLabel || grp.name;
    const name = document.createElement('span');
    name.className = 'provider-name';
    name.textContent = displayProvName;
    name.dataset.tip = displayProvName;
    const short = !customProvLabel ? AUTO_PROVIDERS.find(p => p.id === grp.providerType)?.shortLabel : null;
    if (short && short !== grp.name) {
      const compact = document.createElement('span');
      compact.className = 'short-name';
      compact.textContent = short;
      const full = document.createElement('span');
      full.className = 'full-name';
      full.textContent = grp.name;
      name.replaceChildren(full, compact);
    }
    const startProvRename = attachInlineProviderRename(ident, name, grp.providerType, grp.name);

    if (hasMultiAccounts) {
      const cntBadge = document.createElement('span');
      cntBadge.className = 'account-count-badge';
      cntBadge.textContent = String(grp.accounts.length);
      ident.appendChild(cntBadge);

      const provEditBtn = document.createElement('button');
      provEditBtn.type = 'button';
      provEditBtn.className = 'account-edit-btn';
      provEditBtn.dataset.tip = `Rename ${displayProvName}`;
      provEditBtn.setAttribute('aria-label', `Rename ${displayProvName}`);
      provEditBtn.appendChild(glyph('pencil', 11));
      provEditBtn.addEventListener('click', startProvRename);
      ident.appendChild(provEditBtn);
    } else {
      // Merge single-account nickname + plan into ONE compact header line
      if (first.accountLabel) {
        const sep = document.createElement('span');
        sep.className = 'provider-head-sep';
        sep.textContent = '·';
        ident.appendChild(sep);

        const handle = document.createElement('span');
        handle.className = 'provider-head-handle';
        handle.textContent = first.accountLabel;
        attachInlineAccountRename(ident, handle, grp.providerType, first);
      } else {
        const provEditBtn = document.createElement('button');
        provEditBtn.type = 'button';
        provEditBtn.className = 'account-edit-btn';
        provEditBtn.dataset.tip = `Rename ${displayProvName}`;
        provEditBtn.setAttribute('aria-label', `Rename ${displayProvName}`);
        provEditBtn.appendChild(glyph('pencil', 11));
        provEditBtn.addEventListener('click', startProvRename);
        ident.appendChild(provEditBtn);
      }
      if (first.plan) {
        const plan = document.createElement('span');
        plan.className = 'provider-plan';
        plan.textContent = first.plan;
        ident.appendChild(plan);
      }
    }

    head.appendChild(ident);

    const headRight = document.createElement('div');
    headRight.className = 'provider-head-right';

    if (!hasMultiAccounts) {
      const pingBtn = buildAccountPingButton(first);
      if (pingBtn) headRight.appendChild(pingBtn);

      const ticketBtn = buildResetTicketButton(first, now);
      if (ticketBtn) headRight.appendChild(ticketBtn);

      if (subscriptionDueEnabled && state.config?.ui?.compact && first.subscription) {
        headRight.appendChild(buildHeaderSubBadge(first));
      } else if (!first.subscription && AUTO_PROVIDERS.some((p) => p.id === grp.providerType)) {
        const calBtn = document.createElement('button');
        calBtn.type = 'button';
        calBtn.className = 'account-date-btn';
        calBtn.dataset.tip = `Set billing date for ${first.accountLabel || grp.name}`;
        calBtn.setAttribute('aria-label', `Set billing date for ${first.accountLabel || grp.name}`);
        calBtn.appendChild(glyph('calendar-days', 13));
        calBtn.addEventListener('click', (e) => {
          e.stopPropagation();
          openSubOverlay(first.id, first.accountKey || null);
        });
        headRight.appendChild(calBtn);
      }

      if (first.status && first.status !== 'live' && first.status !== 'cached') {
        const status = document.createElement('span');
        status.className = `provider-status ${first.status === 'error' ? 'is-error' : ''}`;
        status.textContent = first.status === 'rate_limited' ? 'Rate limit' : 'Offline';
        if (first.statusDetail) status.dataset.tip = first.statusDetail;
        headRight.appendChild(status);
      }

      const workingDot = document.createElement('span');
      workingDot.className = 'working-dot';
      workingDot.setAttribute('role', 'status');
      const workTip = isWorking
        ? (grpAct.detail ? `${grp.name} is working · ${grpAct.detail}` : `${grp.name} is working`)
        : '';
      workingDot.dataset.tip = 'Working';
      workingDot.setAttribute('aria-label', workTip);
      workingDot.hidden = !isWorking;
      headRight.appendChild(workingDot);
    }

    // Instant 1-click Hide button for this provider section (re-enable anytime in Settings)
    const isBuiltin = AUTO_PROVIDERS.some((p) => p.id === grp.providerType);
    if (isBuiltin || grp.providerType.startsWith('acp:')) {
      const hideBtn = document.createElement('button');
      hideBtn.type = 'button';
      hideBtn.className = 'provider-hide-btn';
      hideBtn.setAttribute('aria-label', `Hide ${grp.name}`);
      hideBtn.dataset.tip = 'Hide ' + grp.name;
      hideBtn.dataset.hint = 'Re-enable in Settings';
      hideBtn.appendChild(glyph('eye-off', 14));
      hideBtn.addEventListener('click', () => hideProviderInstantly(grp.providerType));
      headRight.appendChild(hideBtn);
    }

    headRight.hidden = !Array.from(headRight.children).some((el) => !el.hidden);
    head.appendChild(headRight);
    card.appendChild(head);

    if (advice) {
      const banner = document.createElement('div');
      banner.className = `switch-advice-banner${advice.urgent ? '' : ' is-ok'}`;
      const txt = document.createElement('span');
      txt.className = 'switch-advice-text';
      txt.textContent = `↗ ${advice.text}`;
      const dismiss = document.createElement('button');
      dismiss.type = 'button';
      dismiss.setAttribute('aria-label', 'Hide account suggestions for this provider');
      dismiss.dataset.tip = 'Hide suggestions for this provider. Restore in Preferences.';
      dismiss.textContent = '×';
      dismiss.onclick = () => {
        rememberNotice({ dismissedAdvice: [...(state.config.ui.dismissedAdvice || []), grp.providerType] });
        banner.remove();
        scheduleAutoFit();
      };
      banner.append(txt, dismiss);
      card.appendChild(banner);
    }

    const accList = document.createElement('div');
    accList.className = `account-list${hasMultiAccounts ? (acctLayoutMode === 'stack' ? ' is-stack' : ' is-grid') : ''}`;
    for (const acc of grp.accounts) {
      accList.appendChild(
        renderAccountEntity(acc, hasMultiAccounts, groupAccountKeys, displayMode, perfectRateEnabled, subscriptionDueEnabled, now, acctLayoutMode)
      );
    }
    card.appendChild(accList);

    if (!old && !reduceMotion.matches && !state.settingsOpen) {
      card.classList.add('is-new');
      card.style.setProperty('--delay', Math.min(3, nextCards.length) * 32 + 'ms');
      card.addEventListener('animationend', function entered(e) {
        if (e.target !== card) return;
        card.classList.remove('is-new');
        card.removeEventListener('animationend', entered);
      });
    }
    cardMeta.set(card, { structureKey, dataKey });
    nextCards.push(card);
    animateMeters(old, card);
  }

  const moved = nextCards.some((el, i) => el.isConnected && els.providerList.children[i] !== el.parentElement);
  const oldPositions = new Map();
  if (moved && !state.settingsOpen && !reduceMotion.matches) {
    for (const el of previous.values()) oldPositions.set(el, el.getBoundingClientRect());
  }
  let changed = false;
  for (const [id, old] of previous) {
    if (!groupMap.has(id)) { old.parentElement.remove(); changed = true; }
  }
  nextCards.forEach((card, index) => {
    const at = els.providerList.children[index];
    let slot = previous.get(card.dataset.providerId)?.parentElement;
    if (!slot) {
      slot = document.createElement('div');
      slot.className = 'provider-slot';
      slot.dataset.providerId = card.dataset.providerId;
    }
    if (slot === at && card.parentElement === slot) return;
    if (card.parentElement !== slot) {
      const old = slot.querySelector('.provider-card');
      if (old) old.replaceWith(card);
      else slot.append(card);
    }
    if (slot !== at) els.providerList.insertBefore(slot, at || null);
    changed = true;
  });
  while (els.providerList.childElementCount > nextCards.length) els.providerList.lastElementChild.remove();
  if (changed || patchedAny) refreshLiveNodeCache();
  if (!els.accountPrompt.hidden) renderAccountPrompt();
  if (changed && state.openClaimProvider) renderClaimOverlay();
  if (changed) {
    updateSpaceAwareLayout();
    for (const [el, before] of oldPositions) {
      if (!el.isConnected) continue;
      const after = el.getBoundingClientRect();
      const dx = before.left - after.left;
      const dy = before.top - after.top;
      if (dx || dy) el.animate([{ transform: 'translate(' + dx + 'px,' + dy + 'px)' }, { transform: 'none' }],
        { duration: 220, easing: 'cubic-bezier(.23,1,.32,1)' });
    }
    scheduleAutoFit();
  }
  if (!document.hidden && !inTick && (changed || patchedAny)) tickCountdowns();
  syncMascotSnapshot();
  window.UsageWatchMascot?.refreshAnchors();
}

function formatBytesMb(bytes) {
  if (!bytes || bytes <= 0) return '';
  if (bytes < 1024 * 1024) return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

const WHATS_NEW_KINDS = {
  feature: { icon: 'sparkles', badge: 'New', fallbackTitle: 'New feature' },
  fix: { icon: 'wrench', badge: 'Fix', fallbackTitle: 'Fix' },
  improvement: { icon: 'layers', badge: '', fallbackTitle: 'Overall improvements' }
};

const RELEASE_HISTORY = [
  ['1.6.9', [
    { kind:'feature', title:'Animated update tour', detail:'Gold Pip visits four sample accounts. Preview Send Request, Live Extra Resets and Mini View without sending a real request.' },
    { kind:'improvement', title:'Explore at your own pace', detail:'Select an account or a dot to jump to a feature. Close the tour to dismiss it for this version, or open What’s new for the release notes.' },
  ]],
  ['1.6.8', [
    { kind:'feature', title:'Multi-account sign-in & Send Request', detail:'Sign in to multiple Antigravity, Codex, and Claude accounts in an OS-encrypted vault, and trigger a 1-token Send Request warm-up to start an idle 5-hour window early.' },
    { kind:'feature', title:'Mini View', detail:'Switch to a compact single-row view with inline 5h and weekly meters, Send Request bolts, working dots, and limit countdowns.' },
    { kind:'feature', title:'Live Extra Resets', detail:'Extra resets now show live second-by-second countdown rings, progress bars, local reset times, a topbar countdown chip, manual refresh, per-row dismiss, and early landed detection.' },
    { kind:'feature', title:'Pixel Mascot', detail:'Optional reactive pixel companion with five characters, five palettes, and three vibes in Preferences.' },
    { kind:'fix', title:'Reset alerts & polling', detail:'Announced, unannounced landed, and claimable resets trigger desktop alerts with 60 to 90 second conditional background checks.' },
    { kind:'fix', title:'Working dot & 5h reliability', detail:'Exhausted accounts never show the working dot, resumed Codex and T3 Code threads attribute to the active account, and Antigravity OAuth auto-discovers local IDE credentials.' }
  ]],
  ['1.6.7', [
    { kind:'fix', title:'Desktop activity', detail:'The working dot and light sweep follow local ChatGPT Work sessions.' },
    { kind:'fix', title:'Signed-out resets', detail:'Saved Antigravity five-hour deadlines show an estimated refill after reset.' }
  ]],
  ['1.6.6', [
    { kind:'feature', title:'Limit countdowns', detail:'See which limit you reached and how much time remains. Hover over the badge to see both usage rows.' },
    { kind:'fix', title:'Antigravity accounts', detail:'Partial responses preserve recent readings and no longer turn an unconfirmed plan into Free.' },
    { kind:'improvement', title:'Reset alerts', detail:'Usage Watch waits for a fresh reading after a limit is reached before celebrating restored usage.' },
    { kind:'fix', title:'Activity indicator', detail:'Quota refreshes no longer overwrite newer activity updates.' }
  ]],
  ['1.6.4', [
    { kind:'feature', title:'Reset alerts', detail:'A small ticket appears below your accounts at reset time. Windows also plays a chime and shows a notification without your account name.' },
    { kind:'fix', title:'Saved countdowns', detail:'Known reset times keep counting down when you switch accounts. Reset ~ marks an estimated refill until the next sync.' },
    { kind:'improvement', title:'Account layout', detail:'Compare aligned percentages, check days until renewal, and hover over the calendar for the exact date.' },
    { kind:'improvement', title:'Mac installation', detail:'Drag Usage Watch to Applications or choose Install when opening it from the disk image.' },
    { kind:'fix', title:'Settings', detail:'The About page keeps update controls together. Settings adjusts its height after opening.' }
  ]],
  ['1.6.2', [
    { kind:'fix', title:'Account emails', detail:'Emails are blurred again. Hover to reveal or click to keep them visible.' },
    { kind:'fix', title:'Windows updates', detail:'Future updates run cleanup without opening a command window.' }
  ]],
  ['1.6.1', [
    { kind:'feature', title:'Mac updates', detail:'Sparkle checks for new versions and can download and install updates on your Mac.' },
    { kind:'improvement', title:'Update controls', detail:'Check for updates from About or the Mac menu bar.' }
  ]],
  ['1.6.0', [
    { kind:'fix', title:'Mac update recovery', detail:'Download a replacement from About if the automatic update fails.' },
    { kind:'feature', title:'Returning accounts', detail:'New sign-ins appear automatically. Hidden or removed accounts ask before returning to the dashboard.' },
    { kind:'fix', title:'Usage after switching', detail:'Saved readings stay with their account. Expired windows wait for fresh data.' },
    { kind:'improvement', title:'Shorter alerts', detail:'Low quota alerts show the remaining percentage and quota window.' }
  ]],
  ['1.5.9', [
    { kind:'feature', title:'Account discovery', detail:'Rescan local providers and restore removed accounts from Settings.' },
    { kind:'fix', title:'Antigravity usage', detail:'Improved Gemini 4 refreshes and CLI activity tracking.' }
  ]],
  ['1.5.8', [
    { kind:'improvement', title:'Updates in About', detail:'Find the installed version and update controls in one place.' },
    { kind:'fix', title:'Quieter reminders', detail:'Dismissed notices stay out of the way.' }
  ]],
  ['1.5.7', [
    { kind:'fix', title:'Mac installation checks', detail:'Usage Watch checks the replacement app before closing the installed copy.' },
    { kind:'improvement', title:'Installer help', detail:'The Mac disk image includes an offline guide to Privacy & Security.' }
  ]]
];

function cleanReleaseText(raw) {
  return String(raw || '')
    .replace(/\[([^\]]+)\]\([^)]+\)/g, '$1')
    .replace(/https?:\/\/\S+/gi, '')
    .replace(/\*\*|__|`/g, '')
    .replace(/\s+/g, ' ')
    .trim();
}

function splitReleaseEntry(rawLine) {
  const stripped = String(rawLine || '').replace(/^\s*(?:[-*•]|\d+\.)\s+/, '').trim();
  const boldMatch = stripped.match(/^\*\*([^*]+?)\*\*\s*(?:[:\-–—]\s*)?(.*)$/);
  if (boldMatch) {
    const title = cleanReleaseText(boldMatch[1]).replace(/[:\-–—\s]+$/, '');
    const detail = cleanReleaseText(boldMatch[2]);
    if (title && detail) return { title, detail };
    if (title) return { title: '', detail: title };
  }
  const clean = cleanReleaseText(stripped);
  const colonIdx = clean.indexOf(':');
  if (colonIdx >= 3 && colonIdx <= 44) {
    const lead = clean.slice(0, colonIdx).trim();
    const rest = clean.slice(colonIdx + 1).trim();
    if (rest && !/[.!?]/.test(lead)) {
      return { title: lead, detail: rest };
    }
  }
  return { title: '', detail: clean };
}

function classifyReleaseEntry(title, detail, sectionKind) {
  if (sectionKind) return sectionKind;
  const text = `${title} ${detail}`.trim();
  if (/^(?:overall\s+improvements?|improv(?:ed|es|ement)|polish(?:ed)?|refin(?:ed|e|ement)|clean(?:ed)?\s*up|tweak(?:ed)?|adjust(?:ed)?|minor\b|small\b|smoother\b|better\b|quiet(?:er)?\b|updated?\s+(?:spacing|layout|padding|copy|styles?))/i.test(text)
    || /\b(?:small\s+(?:ui|removal|cleanup|tweak|change)|ui\s+(?:cleanup|polish|tweak|refinement)|minor\s+(?:tweak|cleanup|polish|refinement)|(?:removed?|moved?|hid(?:e|den)?)\s+(?:the\s+)?(?:(?:redundant|unused|extra|small|inline|cached)\b|(?:[\w-]+\s+){0,4}(?:label|badge|icon|tag|hint|tooltip|dropdown|notice)\b)|overall\s+improvement)\b/i.test(text)) {
    return 'improvement';
  }
  if (/^(?:fix(?:ed|es)?|patch(?:ed|es)?|resolv(?:ed|es)?|repair(?:ed)?|prevent(?:ed|s)?|avoid(?:ed|s)?|correct(?:ed|s)?|handl(?:ed|es))\b/i.test(text)
    || /\b(?:bug\s*fix|regression|crash|patch(?:ed|es)?|fixed\b|verif(?:y|ication)|macos\s+update)\b/i.test(text)) {
    return 'fix';
  }
  return 'feature';
}

function summarizeImprovements(items) {
  const texts = items
    .map(item => (item.title && item.title.toLowerCase() !== 'overall improvements'
      ? `${item.title}: ${item.detail}`
      : item.detail))
    .map(text => text.replace(/\.+$/, '').trim())
    .filter(Boolean);
  if (texts.length === 0) {
    return 'Small UI cleanups, polish, and minor refinements across Usage Watch.';
  }
  if (texts.length === 1) {
    return /[.!?]$/.test(texts[0]) ? texts[0] : `${texts[0]}.`;
  }
  const combined = texts.slice(0, 2).join('; ');
  if (texts.length === 2 && combined.length <= 135) {
    return /[.!?]$/.test(combined) ? combined : `${combined}.`;
  }
  return 'UI cleanups, layout refinements, and minor improvements across Usage Watch.';
}

function parseReleaseNotes(raw) {
  const lines = String(raw || '').replace(/\r\n?/g, '\n').split('\n');
  let sectionKind = null;
  let skipSection = false;
  const bullets = [];
  const paragraphs = [];

  for (const rawLine of lines) {
    const trimmed = rawLine.trim();
    if (!trimmed || /^[-*_]{3,}$/.test(trimmed)) continue;
    if (/full changelog|github\.com\/[^\s]+\/compare\//i.test(trimmed)) continue;

    const headingMatch = trimmed.match(/^#{1,4}\s+(.+)$/);
    if (headingMatch) {
      const heading = cleanReleaseText(headingMatch[1]);
      if (/^(?:updates?|installing\b|installation|downloads?|checksums?|verification|sha256|notes on mac)/i.test(heading)) {
        skipSection = true;
        continue;
      }
      skipSection = false;
      if (/\b(?:fix\w*|patch\w*|bug\w*|reliability|security)\b/i.test(heading)) {
        sectionKind = 'fix';
      } else if (/\b(?:improv\w*|polish\w*|refin\w*|minor|clean\s*up\w*|overall|other)\b/i.test(heading)) {
        sectionKind = 'improvement';
      } else if (/\b(?:new|feature\w*|added|highlight\w*)\b/i.test(heading) && !/what['’]?s\s+new/i.test(heading)) {
        sectionKind = 'feature';
      } else {
        sectionKind = null;
      }
      continue;
    }

    if (skipSection) continue;
    if (/^(?:[-*•]|\d+\.)\s+/.test(trimmed)) {
      const entry = splitReleaseEntry(trimmed);
      if (entry.detail || entry.title) {
        bullets.push({ ...entry, sectionKind });
      }
    } else if (bullets.length === 0) {
      const clean = cleanReleaseText(trimmed);
      if (clean && !/^use settings\b/i.test(clean)) {
        paragraphs.push({ title: '', detail: clean, sectionKind });
      }
    }
  }

  const rawItems = bullets.length > 0 ? bullets : paragraphs;
  const features = [];
  const fixes = [];
  const improvements = [];

  for (const entry of rawItems) {
    const kind = classifyReleaseEntry(entry.title, entry.detail, entry.sectionKind);
    if (kind === 'feature') features.push({ kind, title: entry.title, detail: entry.detail });
    else if (kind === 'fix') fixes.push({ kind, title: entry.title, detail: entry.detail });
    else improvements.push({ kind: 'improvement', title: entry.title, detail: entry.detail });
  }

  const curated = [];
  for (const item of [...features, ...fixes]) {
    if (curated.length < 4) curated.push(item);
    else improvements.push({ kind: 'improvement', title: item.title, detail: item.detail });
  }

  if (improvements.length > 0) {
    curated.push({
      kind: 'improvement',
      title: 'Overall improvements',
      detail: summarizeImprovements(improvements)
    });
  }

  if (curated.length === 0) {
    return [{
      kind: 'feature',
      title: 'New version available',
      detail: 'A new release of Usage Watch is ready to install.'
    }];
  }

  return curated;
}

const MAC_DMG_URL = 'https://github.com/Bil8l/usage-watch/releases/latest/download/UsageWatch-macOS.dmg';

function isMacPlatform() {
  return (state.platform || window.usageWatch?.platform) === 'darwin';
}

function isMacDmgUpdate(u) {
  return Boolean(
    isMacPlatform() &&
    u &&
    ((u.status === 'available' && !u.canAutoUpdate && ['dmg', 'macos-app-zip'].includes(u.assetKind)) ||
      (u.status === 'error' && u.latestVersion && u.latestVersion !== u.currentVersion))
  );
}

function updateActionLabel(u) {
  if (u.canAutoUpdate) return isMacPlatform() ? 'Update' : 'Update & restart';
  return isMacDmgUpdate(u) || u.assetKind === 'dmg' ? 'Download' : 'GitHub';
}

async function openMacExternal(url, errorNode) {
  try {
    const ok = await window.usageWatch.openExternal(url);
    if (errorNode) errorNode.hidden = ok !== false;
    return ok !== false;
  } catch {
    if (errorNode) errorNode.hidden = false;
    return false;
  }
}

let lastWhatsNewKey = '';
function renderWhatsNewPage() {
  if (!els.whatsNewList || !els.whatsNewVersion || !els.whatsNewStatus) return;
  const u = state.updater || {};
  const macDmg = isMacDmgUpdate(u);
  const hasUpcoming = Boolean(
    u.latestVersion && (['available', 'downloading', 'verifying', 'applying'].includes(u.status) || u.status === 'error')
  );
  const version = (hasUpcoming ? u.latestVersion : u.currentVersion) || '';
  setText(els.whatsNewVersion, version ? `v${version}` : '');
  els.whatsNewVersion.hidden = !version;
  els.whatsNewVersion.classList.toggle('is-available', hasUpcoming);

  els.whatsNewStatus.classList.remove('is-ok', 'is-error');
  if (els.btnWhatsNewUpdate) {
    els.btnWhatsNewUpdate.hidden = true;
    els.btnWhatsNewUpdate.disabled = false;
  }
  if (els.whatsNewProgress) els.whatsNewProgress.hidden = true;

  if (u.status === 'available') {
    setText(els.whatsNewStatus, macDmg ? 'Update available' : 'Ready to install');
    els.whatsNewStatus.classList.add('is-ok');
    if (els.btnWhatsNewUpdate) {
      els.btnWhatsNewUpdate.hidden = false;
      els.btnWhatsNewUpdate.textContent = updateActionLabel(u);
    }
  } else if (u.status === 'downloading') {
    const pct = u.progress?.percent || 0;
    setText(els.whatsNewStatus, `Downloading · ${pct}%`);
    if (els.whatsNewProgress && els.whatsNewProgressFill) {
      els.whatsNewProgress.hidden = false;
      els.whatsNewProgressFill.style.width = `${pct}%`;
    }
    if (els.btnWhatsNewUpdate) {
      els.btnWhatsNewUpdate.hidden = false;
      els.btnWhatsNewUpdate.textContent = 'Cancel';
    }
  } else if (u.status === 'verifying') {
    setText(els.whatsNewStatus, `Verifying v${u.latestVersion}…`);
    if (els.whatsNewProgress && els.whatsNewProgressFill) {
      els.whatsNewProgress.hidden = false;
      els.whatsNewProgressFill.style.width = '100%';
    }
  } else if (u.status === 'applying') {
    setText(els.whatsNewStatus, `Restarting with v${u.latestVersion}…`);
    if (els.whatsNewProgress && els.whatsNewProgressFill) {
      els.whatsNewProgress.hidden = false;
      els.whatsNewProgressFill.style.width = '100%';
    }
  } else if (u.status === 'error' && hasUpcoming) {
    setText(els.whatsNewStatus, macDmg ? 'Update failed' : u.error || 'Update failed.');
    els.whatsNewStatus.classList.add('is-error');
    if (els.btnWhatsNewUpdate) {
      els.btnWhatsNewUpdate.hidden = false;
      els.btnWhatsNewUpdate.hidden = false;
      els.btnWhatsNewUpdate.textContent = macDmg ? 'Download' : 'Retry';
    }
  } else if (u.status === 'updated' || u.status === 'up-to-date') {
    setText(els.whatsNewStatus, 'Installed · up to date');
    els.whatsNewStatus.classList.add('is-ok');
  } else {
    setText(els.whatsNewStatus, 'Installed release');
  }

  if (els.btnWhatsNewGithub) {
    const label = els.btnWhatsNewGithub.querySelector('span');
    if (label) setText(label, hasUpcoming && u.releaseUrl ? `View v${u.latestVersion} on GitHub` : 'All releases on GitHub');
  }

  const items = hasUpcoming ? parseReleaseNotes(u.releaseNotes) :
    RELEASE_HISTORY.find(([v]) => v === version)?.[1] || [];
  const key = JSON.stringify([hasUpcoming, version, items]);
  if (key === lastWhatsNewKey) {
    return;
  }
  lastWhatsNewKey = key;

  renderReleaseItems(els.whatsNewList, items);
  const history = document.getElementById('version-history');
  history.replaceChildren();
  for (const [v, notes] of RELEASE_HISTORY) {
    if (v === version) continue;
    const heading = document.createElement('h3');
    heading.textContent = 'v' + v + (v === u.currentVersion ? ' · Installed' : '');
    const list = document.createElement('ul');
    list.className = 'whats-new-list';
    renderReleaseItems(list, notes);
    history.append(heading, list);
  }
  if (state.whatsNewOpen) fitSettings();
}

function renderReleaseItems(list, items) {
  list.replaceChildren();
  for (const item of items) {
    const meta = WHATS_NEW_KINDS[item.kind] || WHATS_NEW_KINDS.improvement;
    const li = document.createElement('li');
    li.className = `whats-new-item is-${item.kind}`;
    li.dataset.whatsNewKind = item.kind;

    const iconWrap = document.createElement('span');
    iconWrap.className = `whats-new-icon is-${item.kind}`;
    iconWrap.setAttribute('aria-hidden', 'true');
    iconWrap.appendChild(glyph(meta.icon, 14));
    li.appendChild(iconWrap);

    const copy = document.createElement('div');
    copy.className = 'whats-new-copy';

    const head = document.createElement('div');
    head.className = 'whats-new-item-head';
    const titleText = item.title || meta.fallbackTitle;
    const titleEl = document.createElement('span');
    titleEl.className = 'whats-new-item-title';
    titleEl.textContent = titleText;
    head.appendChild(titleEl);

    if (meta.badge
      && titleText.toLowerCase() !== meta.badge.toLowerCase()
      && titleText.toLowerCase() !== meta.fallbackTitle.toLowerCase()) {
      const kindEl = document.createElement('span');
      kindEl.className = `whats-new-kind is-${item.kind}`;
      kindEl.textContent = meta.badge;
      head.appendChild(kindEl);
    }
    copy.appendChild(head);

    if (item.detail) {
      const detailEl = document.createElement('p');
      detailEl.className = 'whats-new-item-detail';
      detailEl.textContent = item.detail;
      copy.appendChild(detailEl);
    }

    li.appendChild(copy);
    list.appendChild(li);
  }
}

function openWhatsNew() {
  if (!els.whatsNewView) return;
  if (!state.settingsOpen) setSettingsOpen(true, 'about');
  state.whatsNewOpen = true;
  if (els.settingsBody) state.tabScroll[state.activeSettingsTab] = els.settingsBody.scrollTop;
  els.settingsView.hidden = true;
  els.whatsNewView.hidden = false;
  if (els.whatsNewLinkError) els.whatsNewLinkError.hidden = true;
  if (els.whatsNewBody && els.whatsNewContent) {
    const gutter = els.whatsNewBody.offsetWidth - els.whatsNewBody.clientWidth;
    els.whatsNewContent.style.setProperty('--scrollbar-width', gutter + 'px');
    els.whatsNewBody.scrollTop = 0;
  }
  if (state.whatsNewOpen) renderWhatsNewPage();
  syncMascotObscured();
  fitSettings();
  els.btnWhatsNewBack?.focus({ preventScroll: true });
}

function closeWhatsNew({ restoreFocus = true } = {}) {
  if (!state.whatsNewOpen) return;
  state.whatsNewOpen = false;
  if (els.whatsNewView) els.whatsNewView.hidden = true;
  if (els.whatsNewList) els.whatsNewList.replaceChildren();
  const history = document.getElementById('version-history');
  if (history) history.replaceChildren();
  lastWhatsNewKey = '';
  if (state.settingsOpen) {
    els.settingsView.hidden = false;
    if (els.settingsBody) els.settingsBody.scrollTop = state.tabScroll[state.activeSettingsTab] || 0;
    fitSettings();
    if (restoreFocus) els.btnReleaseNotes?.focus({ preventScroll: true });
  }
  syncMascotObscured();
}

// This tour uses simulated readings only. It never sends a request or changes a session.
function runIntroPreview(dialog) {
  const rows = dialog.querySelector('.intro-rows');
  const pip = dialog.querySelector('canvas');
  const nav = Array.from(dialog.querySelectorAll('.intro-nav button'));
  const title = dialog.querySelector('h2');
  const reduced = matchMedia('(prefers-reduced-motion: reduce)');
  const samples = [
    ['Codex 1', 'openai', 82, 64],
    ['Codex 2', 'openai', 100, 89],
    ['Claude', 'claude-color', 68, 24],
    ['Antigravity', 'antigravity-color', 94, 76],
  ];
  rows.replaceChildren();
  const accounts = samples.map(([name, logo, five, week], i) => {
    const row = document.createElement('button');
    row.type = 'button';
    row.className = 'intro-account';
    row.innerHTML = '<img alt="" width="15" height="15"><b></b><span class="intro-five">5h <meter max="100"></meter><em></em></span>' +
      '<span class="intro-week">Weekly <meter max="100"></meter><em></em></span><span class="intro-state"></span>';
    row.querySelector('img').src = 'media/' + logo + '.svg';
    row.querySelector('b').textContent = name;
    row.querySelector('.intro-five meter').value = five;
    row.querySelector('.intro-week meter').value = week;
    row.querySelector('.intro-week em').textContent = week + '%';
    row.onclick = () => { selected = i; time = 0; paint(); };
    rows.append(row);
    return row;
  });
  const lengths = [1600, 3200, 3800, 3000, 3200];
  let scene = 0, time = 0, selected = -1, lastTarget = -1, lastScene = -1;
  function paint() {
    const mini = scene === 4;
    const target = selected >= 0 ? selected : scene === 1 ? Math.floor(time/800) :
      mini ? Math.floor(time/800) : scene === 2 ? Math.min(3,Math.floor(time/800)) : scene === 3 ? 2 : 0;
    const landed = scene === 3 && (time >= 2000 || reduced.matches);
    if (scene !== lastScene) {
      title.textContent = nav[scene].getAttribute('aria-label');
      nav.forEach((button,i)=>button.setAttribute('aria-pressed', String(scene === i)));
      dialog.classList.toggle('intro-mini',mini);
      lastScene = scene;
    }
    const changed = lastTarget !== target;
    lastTarget = target;
    accounts.forEach((row,i) => {
      const active = i === target;
      row.classList.toggle('intro-active', active);
      row.setAttribute('aria-pressed',String(active));
      let value = scene===2 ? 100 : samples[i][2];
      if (active && (mini || scene===1)) value -= Math.min(8,Math.floor(time%(mini?1000:800)/80));
      if (active && scene===3) value = landed ? 100 : 0;
      row.querySelector('.intro-five meter').value = value;
      row.querySelector('.intro-five em').textContent = value + '%';
      const status = row.querySelector('.intro-state');
      if (scene===2) {
        const age = reduced.matches ? 600 : time - (selected>=0 ? (i===selected ? 0 : 4000) : i*800);
        const seconds = Math.floor((age-400)/1000);
        status.textContent = age < 0 ? 'Start 5h timer' : age < 400 ? 'Sending…' :
          seconds===0 ? '5:00:00' : '4:59:'+(60-seconds);
        return;
      }
      status.textContent = !active ? '' : scene===0 ? 'Pip · Gold' :
        scene===3 ? (landed ? 'Landed' : '00:0'+Math.ceil((2000-time)/1000)) : window.UsageWatchMascot.greetingLabel(i);
    });
    const row = accounts[target];
    const x = row.querySelector('.intro-five').offsetLeft - pip.offsetWidth + 1;
    const y = row.offsetTop + (row.offsetHeight-pip.offsetHeight)/2;
    pip.style.transform = 'translate('+x+'px,'+y+'px)';
    const pose = scene===0 ? 'wave' : landed ? 'happy' : changed ? 'jump' : scene===3 ? 'alert' : 'pump';
    window.UsageWatchMascot.drawGreeting(pip, Math.floor(time/200), pose);
  }
  function select(i) {
    scene = i;
    selected = -1;
    time = 0;
    paint();
  }
  nav.forEach((button,i)=>button.onclick = () => select(i));
  paint();
  const resize = new ResizeObserver(paint);
  resize.observe(rows);
  const timer = setInterval(() => {
    if (reduced.matches || !dialog.open) return;
    time += 200;
    if (time >= lengths[scene]) select((scene+1)%nav.length);
    else paint();
  },200);
  return () => { clearInterval(timer); resize.disconnect(); };
}

let greetedVersion = '';
function showUpdateIntro() {
  const u = state.updater;
  const upcoming = u?.status === 'available' && u.latestVersion;
  const version = upcoming || u?.currentVersion;
  const dialog = document.getElementById('update-intro');
  if (!version || greetedVersion === version || !dialog?.showModal || state.settingsOpen ||
      els.shell.classList.contains('is-mini') || document.querySelector('dialog[open]') ||
      !els.subOverlay.hidden || !els.claimOverlay.hidden) return;
  const key = 'uw-intro:' + version;
  try { if (localStorage.getItem(key)) return; } catch {}
  dialog.querySelector('.intro-version').textContent = 'Usage Watch  ·  v' + version + (upcoming ? ' available' : ' installed');
  const dismiss = dialog.querySelector('.intro-close');
  const details = dialog.querySelector('.intro-details');
  dismiss.onclick = () => dialog.close();
  details.onclick = () => { dialog.close(); openWhatsNew(); };
  dialog.onkeydown = event => event.stopPropagation();
  dialog.showModal();
  greetedVersion = version;
  const stopPreview = runIntroPreview(dialog);
  dialog.onclose = () => {
    stopPreview();
    try { localStorage.setItem(key, 'seen'); } catch {}
  };
}

function renderUpdaterUi() {
  const u = state.updater;
  if (!u) return;

  const macDmg = isMacDmgUpdate(u);
  if (u.status === 'available') showUpdateIntro();
  if (els.appVersion && u.currentVersion) {
    els.appVersion.textContent = `v${u.currentVersion}`;
  }

  const busy = u.status === 'checking' || u.status === 'downloading' || u.status === 'verifying' || u.status === 'applying';
  if (els.btnCheckUpdates) {
    els.btnCheckUpdates.disabled = busy;
    els.btnCheckUpdates.hidden = ['available', 'downloading', 'verifying', 'applying'].includes(u.status) ||
      (u.status === 'error' && Boolean(u.latestVersion));
    els.btnCheckUpdates.textContent = u.status === 'checking' ? 'Checking…' : u.status === 'error' ? 'Retry' : 'Check for updates';
    els.btnCheckUpdates.setAttribute('aria-label', els.btnCheckUpdates.textContent);
  }

  // Settings panel status & button
  if (els.updaterSettingsMsg && els.btnSettingsUpdate) {
    delete els.updaterSettingsMsg.dataset.tip;
    delete els.btnSettingsUpdate.dataset.tip;
    els.updaterSettingsMsg.classList.remove('is-error', 'is-ok');
    els.btnSettingsUpdate.hidden = true;
    els.btnSettingsUpdate.disabled = false;

    if (u.status === 'checking') {
      els.updaterSettingsMsg.textContent = 'Checking for updates…';
    } else if (u.status === 'updated' || u.status === 'up-to-date') {
      els.updaterSettingsMsg.textContent = 'Up to date';
      els.updaterSettingsMsg.classList.add('is-ok');
    } else if (u.status === 'available') {
      els.updaterSettingsMsg.textContent = `v${u.latestVersion} is available`;
      els.btnSettingsUpdate.hidden = false;
      els.btnSettingsUpdate.textContent = updateActionLabel(u);
    } else if (u.status === 'downloading') {
      const pct = u.progress?.percent || 0;
      els.updaterSettingsMsg.textContent = `Downloading · ${pct}%`;
      if (u.progress?.totalBytes) {
        els.updaterSettingsMsg.dataset.tip = `${formatBytesMb(u.progress.receivedBytes)} of ${formatBytesMb(u.progress.totalBytes)}`;
      }
      els.btnSettingsUpdate.hidden = false;
      els.btnSettingsUpdate.textContent = 'Cancel';
    } else if (u.status === 'verifying') {
      els.updaterSettingsMsg.textContent = `Verifying v${u.latestVersion}...`;
    } else if (u.status === 'applying') {
      els.updaterSettingsMsg.textContent = `Restarting with v${u.latestVersion}…`;
    } else if (u.status === 'error') {
      els.updaterSettingsMsg.textContent = macDmg ? 'Update failed' : u.error || 'Update check failed.';
      els.updaterSettingsMsg.dataset.tip = u.error || '';
      els.updaterSettingsMsg.classList.add('is-error');
      if (u.latestVersion) {
        els.btnSettingsUpdate.hidden = false;
        els.btnSettingsUpdate.textContent = macDmg ? 'Download' : 'Retry';
      }
    } else {
      els.updaterSettingsMsg.textContent = u.sparkleLab ? 'Sparkle · Local test' : 'Software updates';
    }
  }

  // Inline HUD update banner (shown on main view when actionable/in-progress)
  if (!els.updateBanner) return;
  const available = u.status === 'available';
  if (state.whatsNewOpen) renderWhatsNewPage();
  const dismissed = u.latestVersion && state.config?.ui?.dismissedUpdate === u.latestVersion
    && ['available', 'error'].includes(u.status);
  const pill = document.getElementById('release-pill');
  const update = document.getElementById('pill-update');
  pill.hidden = !available || dismissed || state.settingsOpen;
  if (!pill.hidden) {
    const action = u.canAutoUpdate || macDmg ? 'Update' : u.assetKind === 'dmg' ? 'Download' : 'View';
    update.textContent = action + ' · v' + u.latestVersion;
    update.dataset.tip = u.canAutoUpdate
      ? 'Update and restart Usage Watch'
      : macDmg
        ? 'Download Mac update'
        : 'View update options';
  }
  const showBanner = !state.settingsOpen && !dismissed && (
    u.status === 'downloading' ||
    u.status === 'verifying' ||
    u.status === 'applying' ||
    (u.status === 'error' && Boolean(u.latestVersion))
  );

  const wasHidden = els.updateBanner.hidden;
  els.updateBanner.hidden = !showBanner;
  els.updateBanner.classList.toggle('is-error', u.status === 'error');

  if (showBanner) {
    delete els.btnUpdateAction.dataset.tip;
    delete els.updateBannerText.dataset.tip;
    els.updateProgress.hidden = true;
    els.btnUpdateAction.hidden = false;
    els.btnUpdateAction.disabled = false;
    els.btnUpdateDismiss.hidden = false;

    if (u.status === 'downloading') {
      const pct = u.progress?.percent || 0;
      els.updateBannerText.textContent = `Downloading · ${pct}%`;
      els.updateBannerText.dataset.tip = u.progress?.totalBytes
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
      els.updateBannerText.textContent = `Restarting with v${u.latestVersion}…`;
      els.updateProgress.hidden = false;
      els.updateProgressFill.style.width = '100%';
      els.btnUpdateAction.hidden = true;
      els.btnUpdateDismiss.hidden = true;
    } else if (u.status === 'error') {
      els.updateBannerText.textContent = macDmg ? 'Update failed' : u.error || 'Update failed';
      els.updateBannerText.dataset.tip = u.error || '';
      els.btnUpdateAction.textContent = macDmg ? 'Download' : 'Retry';
    }
  }

  if (wasHidden !== els.updateBanner.hidden) {
    updateSpaceAwareLayout();
    scheduleAutoFit();
  }
}

async function downloadMacInstaller() {
  if (!isMacPlatform()) return;
  const u = state.updater || {};
  const target = u.latestVersion || 'latest';
  const pinned = /^\d+\.\d+\.\d+$/.test(target) && target !== u.currentVersion;
  const url = pinned ? MAC_DMG_URL.replace('/latest/download/', '/download/v' + target + '/') : MAC_DMG_URL;
  if (!state.settingsOpen) {
    state.tabScroll.about = 0;
    setSettingsOpen(true, 'about');
  }
  const errorNode = state.whatsNewOpen ? els.whatsNewLinkError : document.getElementById('link-error');
  await openMacExternal(url, errorNode);
}

async function handlePrimaryUpdateAction() {
  const u = state.updater;
  if (!u) return;
  if (u.status === 'downloading') {
    state.updater = await window.usageWatch.cancelUpdate();
    renderUpdaterUi();
    return;
  }
  if (isMacDmgUpdate(u)) return downloadMacInstaller();
  if (u.status === 'error' && !u.canAutoUpdate) {
    await window.usageWatch.checkForUpdates();
    return;
  }
  if (u.status === 'available' || u.status === 'error') {
    if (u.canAutoUpdate) {
      if (isMacPlatform() && state.config.ui.dismissedUpdate === u.latestVersion) {
        rememberNotice({dismissedUpdate:''});
      }
      try {
        await window.usageWatch.applyUpdate();
      } catch {
        state.updater = {...u, status:'error', error:'Could not start the update.'};
        renderUpdaterUi();
      }
    } else if (u.releaseUrl) {
      await window.usageWatch.openExternal(u.releaseUrl);
    }
  }
}

function applyActivityToDom() {
  const activity = state.activity || {};

  els.providerList.querySelectorAll('.account-entity[data-provider-type]').forEach((entity) => {
    const pType = entity.dataset.providerType;
    const name = entity.dataset.providerName || pType;
    const isActiveAcc = entity.dataset.isActiveAccount !== 'false';
    const acctKey = entity.dataset.accountKey || '';
    const act = activity[pType] || activity[entity.dataset.accountCardId];
    const snapProv = (state.snapshot?.providers || []).find(p =>
      p.id === entity.dataset.accountCardId ||
      ((p.providerType || p.id) === pType && (p.accountKey || p.id) === acctKey)
    );
    const isWorking = isAccountWorking({
      providerType: pType,
      status: entity.dataset.readingStatus,
      accountKey: acctKey,
      isActiveAccount: isActiveAcc,
      sections: snapProv?.sections,
      exhausted: entity.classList.contains('weekly-paused')
    }, act);
    entity.classList.toggle('is-working', isWorking);

    const dot = entity.querySelector('.account-head .working-dot');
    if (dot) {
      dot.hidden = !isWorking;
      const tip = isWorking
        ? (act.detail ? `${name} is working · ${act.detail}` : `${name} is working`)
        : '';
      dot.dataset.tip = 'Working';
      dot.setAttribute('aria-label', tip);
    }
  });

  els.providerList.querySelectorAll('.provider-card[data-provider-id]').forEach((card) => {
    const pid = card.dataset.providerId;
    const name = card.dataset.providerName || pid;
    const act = activity[pid];
    const entities = Array.from(card.querySelectorAll('.account-entity[data-provider-type]'));
    const anyEntityWorking = entities.length > 0
      ? entities.some((el) => el.classList.contains('is-working'))
      : Boolean(act && act.working);
    card.classList.toggle('is-working', anyEntityWorking);

    const headDot = card.querySelector(':scope > .provider-head .working-dot');
    if (headDot) {
      headDot.hidden = !anyEntityWorking;
      const tip = anyEntityWorking
        ? (act?.detail ? `${name} is working · ${act.detail}` : `${name} is working`)
        : '';
      headDot.dataset.tip = 'Working';
      headDot.setAttribute('aria-label', tip);
    }

    const headRight = card.querySelector(':scope > .provider-head .provider-head-right');
    if (headRight) {
      headRight.hidden = !Array.from(headRight.children).some((el) => !el.hidden);
    }
  });
  const workingKeys = [];
  let totalActiveRuns = 0;
  els.providerList.querySelectorAll('.provider-card.is-working[data-provider-id]').forEach((card) => {
    const pid = card.dataset.providerId;
    const act = activity[pid];
    const workingEntities = card.querySelectorAll('.account-entity.is-working');
    if (workingEntities.length > 0) {
      workingEntities.forEach((ent) => {
        workingKeys.push(`${ent.dataset.providerType || pid}:${ent.dataset.accountKey || ent.dataset.accountCardId || ''}`);
      });
    } else if (!card.querySelector('.account-entity')) {
      workingKeys.push(pid);
    }
    const cnt = Number(act?.activeCount);
    totalActiveRuns += Number.isFinite(cnt) && cnt > 0 ? cnt : Math.max(1, workingEntities.length);
  });
  window.UsageWatchMascot?.onActivity(workingKeys, Math.max(workingKeys.length, totalActiveRuns));
}

function closeClaimOverlay() {
  if (!state.openClaimProvider) return;
  const pid = state.openClaimProvider;
  state.openClaimProvider = null;
  delete state.claimStatus[pid];
  renderClaimOverlay();
}

function renderClaimOverlay() {
  const pid = state.openClaimProvider;
  for (const btn of els.providerList.querySelectorAll('.reset-ticket')) {
    btn.setAttribute('aria-expanded', String(btn.dataset.claimId === pid));
  }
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
  closeX.appendChild(glyph('x'));
  closeX.addEventListener('click', closeClaimOverlay);
  head.appendChild(closeX);
  els.claimSheet.appendChild(head);

  const now = Date.now();
  const expInfo = formatTicketExpiry(rc.expiresAt, now);
  const subParts = [`${prov.name}`, `${rc.available} available`];
  if (rc.expiresAt) {
    subParts.push(`Expires ${formatShortDate(rc.expiresAt)} (${formatCountdown(rc.expiresAt, now)})`);
  }
  const sub = document.createElement('div');
  sub.className = 'claim-sub';
  sub.textContent = subParts.join(' · ');
  els.claimSheet.appendChild(sub);

  if (expInfo && expInfo.expiringSoon && !st.message) {
    const warnEl = document.createElement('div');
    warnEl.className = `claim-msg${expInfo.urgent ? ' is-urgent' : ''}`;
    warnEl.textContent = expInfo.diffMs <= 0
      ? 'This reset credit may have just expired.'
      : `Expiring soon: ${formatCountdown(rc.expiresAt, now)} left before this ticket expires.`;
    els.claimSheet.appendChild(warnEl);
  }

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
    const res = await window.usageWatch.claimReset(pid, rc.creditId, prov.accountKey || null);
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
  const content = els.mainView;
  if (state.settingsOpen || els.providerList.hidden) {
    if (!els.overflowBar.hidden) els.overflowBar.hidden = true;
    return;
  }
  const overflow = content.scrollHeight - content.clientHeight;
  if (overflow <= els.overflowBar.offsetHeight + 2 || overflow - content.scrollTop <= 2) {
    if (!els.overflowBar.hidden) els.overflowBar.hidden = true;
    return;
  }
  let hiddenBelow = 0;
  const bottom = content.getBoundingClientRect().bottom;
  for (const card of els.providerList.children) {
    if (card.getBoundingClientRect().top >= bottom - 10) hiddenBelow++;
  }
  setText(els.overflowText, hiddenBelow ? hiddenBelow + ' more below' : 'More below');
  if (els.overflowBar.hidden) els.overflowBar.hidden = false;
}

function updateSpaceAwareLayout() {
  const w = els.shell.clientWidth;
  const h = els.shell.clientHeight;
  if (!w || !h) return;

  if (!state.settingsOpen && !els.providerList.hidden) {
    const count = els.providerList.childElementCount;
    const columnWidth = els.providerList.querySelector('.has-multi-accounts') ? 330 : 255;
    const cols = Math.max(1, Math.min(count, Math.floor((w - 8) / columnWidth)));
    els.providerList.style.setProperty('--cols', String(cols));
  }
  updateOverflowBar();
}

function measureDesiredWindowHeight() {
  const topH = document.querySelector('.topbar').offsetHeight;
  if (state.settingsOpen) {
    if (state.whatsNewOpen && els.whatsNewView && !els.whatsNewView.hidden) {
      const headerH = els.whatsNewHeader ? els.whatsNewHeader.offsetHeight : 35;
      const contentRectH = els.whatsNewContent ? els.whatsNewContent.getBoundingClientRect().height : 0;
      const contentScrollH = els.whatsNewContent ? els.whatsNewContent.scrollHeight : 0;
      const contentH = Math.ceil(Math.max(contentRectH, contentScrollH));
      const cs = els.whatsNewBody ? getComputedStyle(els.whatsNewBody) : null;
      const padH = cs ? (parseFloat(cs.paddingTop || '4') + parseFloat(cs.paddingBottom || '12')) : 16;
      const desired = Math.min(600, topH + headerH + contentH + padH + 4);
      updateOverflowBar();
      return desired;
    }
    const headerH = els.settingsHeader.offsetHeight || 37;
    const tabsH = els.settingsTabs ? els.settingsTabs.offsetHeight : 0;
    const gridRectH = els.settingsGrid ? els.settingsGrid.getBoundingClientRect().height : 0;
    const gridScrollH = els.settingsGrid ? els.settingsGrid.scrollHeight : 0;
    const gridH = Math.ceil(Math.max(gridRectH, gridScrollH));
    const cs = els.settingsBody ? getComputedStyle(els.settingsBody) : null;
    const padH = cs ? (parseFloat(cs.paddingTop || '12') + parseFloat(cs.paddingBottom || '12')) : 24;
    const desired = topH + headerH + tabsH + gridH + padH + 4;
    updateOverflowBar();
    return desired;
  }

  const bannerH = els.updateBanner.hidden ? 0 : els.updateBanner.offsetHeight + 6;
  const mcs = getComputedStyle(els.mainView);
  const padH = parseFloat(mcs.paddingTop || '6') + parseFloat(mcs.paddingBottom || '6');
  let bodyH = 0;
  if (!els.providerList.hidden) {
    bodyH = Math.ceil(els.providerList.getBoundingClientRect().height);
  } else if (!els.emptyState.hidden) {
    bodyH = Math.ceil(els.emptyState.getBoundingClientRect().height);
  } else {
    bodyH = Math.ceil(els.loadingState.getBoundingClientRect().height);
  }
  if (els.accountPrompt.parentNode === els.mainView) bodyH += els.accountPrompt.offsetHeight;
  bodyH += document.getElementById('return-notices').offsetHeight;
  bodyH += document.getElementById('reset-checker').offsetHeight;
  const desired = topH + bannerH + bodyH + padH + 4;
  updateOverflowBar();
  return desired;
}

// An empty startup snapshot can precede the first accounts by several seconds.
// Fit the first populated layout even when ongoing auto-fit is disabled.
function fitInitialAccounts() {
  if (!initialFitPending || document.hidden || state.settingsOpen) return false;
  if (!state.snapshot?.providers?.length) {
    if (emptyLaunchFitted || els.emptyState.hidden || !els.emptyState.offsetHeight) return false;
    emptyLaunchFitted = true;
    requestFitHeight(false, true);
    return true;
  }
  if (els.providerList.hidden || !els.providerList.offsetHeight) return false;
  initialFitPending = false;
  updateSpaceAwareLayout();
  requestFitHeight(false, true);
  // The host can restore saved bounds after the first renderer measurement.
  document.fonts.ready.then(() => setTimeout(() => {
    if (state.settingsOpen || document.hidden || els.providerList.hidden) return;
    updateSpaceAwareLayout();
    if (Math.abs(innerHeight - measureDesiredWindowHeight()) > 2) requestFitHeight(false, true);
  }, 300));
  return true;
}

function requestFitHeight(auto = false, instant = false) {
  if (refillFooter) return;
  if (!els.subOverlay.hidden) return;
  if (auto && (state.settingsOpen || state.config?.ui?.autoFit === false || !state.snapshot)) return;
  // setSecondaryOpen has already fitted the final layout. A simultaneous quota
  // update or ResizeObserver callback must not save an intermediate height.
  if (auto && [...els.providerList.querySelectorAll('.secondary-body')].some(body => body.getAnimations().length)) return;
  const desired = measureDesiredWindowHeight();
  // Returning from Settings reveals the same list to ResizeObserver. Preserve
  // manual sizing unless the content itself has changed since the last fit.
  if (auto && lastFittedHeight === desired) return;
  if (!state.settingsOpen) lastFittedHeight = desired;
  if (desired > 40) {
    window.usageWatch.fitHeight(desired, { auto, instant: instant || reduceMotion.matches || document.documentElement.classList.contains('keyboard') });
  }
}

function scheduleAutoFit() {
  if (state.settingsOpen || autoFitFrame !== null) return;
  if (state.config?.ui?.autoFit === false && !initialFitPending) return;
  autoFitFrame = requestAnimationFrame(() => {
    autoFitFrame = null;
    if (!fitInitialAccounts()) requestFitHeight(true);
  });
}

async function runDiscover() {
  if (state.discovering) return;
  const prevIds = new Set((state.acpDiscovery?.detected || []).map(a => a.id));
  state.discovering = true;
  showAcpScanStatus('');
  renderAcpSection();
  try {
    const disc = await window.usageWatch.discoverAcp(true);
    state.acpDiscovery = disc;
    const all = Array.isArray(disc?.detected) ? disc.detected : [];
    const removed = new Set(state.config?.ui?.removedAgents || []);
    const removedDetected = all.filter(a => removed.has(a.id));
    const newlyFound = all.filter(a => !removed.has(a.id) && !prevIds.has(a.id));
    if (removedDetected.length > 0 && els.removedAgents) {
      els.removedAgents.open = true;
    }
    const availableCount = newlyFound.length + removedDetected.length;
    if (availableCount > 0) {
      showAcpScanStatus(availableCount === 1 ? '1 agent found' : `${availableCount} agents found`, 'ok');
    } else {
      showAcpScanStatus('No new agents found');
    }
  } catch {
    showAcpScanStatus('Scan failed', 'error');
  } finally {
    state.discovering = false;
    renderAcpSection();
    if (state.settingsOpen) fitSettings();
  }
}

function fitSettings() {
  if (!els.subOverlay.hidden) return;
  if (checkoutReturnHeight !== null || !state.settingsOpen || state.config?.ui?.autoFit === false) return;
  const minHeight = state.whatsNewOpen ? 260 : 480;
  const height = Math.max(minHeight, measureDesiredWindowHeight());
  if (Math.abs(window.innerHeight - height) > 1) {
    window.usageWatch.fitHeight(height, { auto: true, instant: reduceMotion.matches });
  }
}

let settingsOpenRefit = null;
function setSettingsOpen(open, targetTab = null) {
  const changingView = Boolean(open) !== state.settingsOpen;
  if (changingView && open) {
    widgetHeightBeforeSettings = refillFooter?.base ?? window.innerHeight;
    closeRefill();
  }
  if (open) {
    for (const body of els.providerList.querySelectorAll('.secondary-body')) {
      for (const animation of body.getAnimations()) animation.cancel();
    }
  }
  state.settingsOpen = Boolean(open);
  document.getElementById('btn-mini').hidden = state.settingsOpen;
  document.getElementById('btn-resets').hidden = state.settingsOpen;
  if (state.settingsOpen) closeResetChecker();
  if (!open && !refillFooter) showNextRefill();
  if (!state.settingsOpen || targetTab) {
    state.whatsNewOpen = false;
    if (els.whatsNewView) els.whatsNewView.hidden = true;
  }
  if (!state.settingsOpen) {
    lastSettingsKey = null;
    state.openTintPicker = null;
    state.tabScroll[state.activeSettingsTab] = els.settingsBody.scrollTop;
    if (els.removedAgents) els.removedAgents.open = false;
    showRescanStatus('');
    showAcpScanStatus('');
  }
  els.settingsView.hidden = !state.settingsOpen || state.whatsNewOpen;
  els.mainView.hidden = state.settingsOpen;
  els.btnSettings.classList.toggle('is-active', state.settingsOpen);
  const modKey = (window.usageWatch && window.usageWatch.platform === 'darwin') ? '⌘' : 'Ctrl+';
  els.btnSettings.dataset.tip = open ? 'Close settings (Esc)' : `Settings (${modKey},)`;
  els.btnSettings.setAttribute('aria-expanded', String(state.settingsOpen));
  els.btnSettings.setAttribute('aria-label', open ? 'Close settings' : 'Open settings');
  if (state.settingsOpen && state.config) {
    // Mirror only the space occupied by the native scrollbar (zero on overlay scrollbars).
    const gutter = els.settingsBody.offsetWidth - els.settingsBody.clientWidth;
    els.settingsGrid.style.setProperty('--scrollbar-width', gutter + 'px');
    applyConfigToDom(state.config);
    setActiveSettingsTab(targetTab || state.activeSettingsTab || 'accounts');
    if (changingView) checkLocalSessions(30000);
  }
  if (!state.settingsOpen) tickCountdowns();
  if (document.documentElement.classList.contains('keyboard')) {
    (open ? els.settingsTabs.querySelector('.is-active') : els.btnSettings).focus({ preventScroll: true });
  }
  renderClaimOverlay();
  renderSubOverlay();
  renderUpdaterUi();
  syncMascotObscured();
  updateSpaceAwareLayout();
  if (changingView) clearTimeout(settingsOpenRefit);
  if (changingView && open) {
    fitSettings();
    // Recheck once after the compact header expands, even if the WebView
    // delayed ResizeObserver while another window covered the widget.
    settingsOpenRefit = setTimeout(fitSettings, 300);
  } else if (changingView && !open && widgetHeightBeforeSettings !== null) {
    const previous = widgetHeightBeforeSettings;
    widgetHeightBeforeSettings = null;
    if (state.config?.ui?.autoFit !== false && measureDesiredWindowHeight() > previous + 2) {
      requestFitHeight();
    } else {
      window.usageWatch.fitHeight(previous, { instant: reduceMotion.matches });
    }
  }
  scheduleAutoFit();
}

function wireTips() {
  const tip = document.getElementById('control-tip');
  const heading = document.createElement('strong');
  const hint = document.createElement('span');
  tip.append(heading, hint);
  let timer;
  let target;
  const observer = new MutationObserver(() => {
    if (target && !target.isConnected) hide();
  });

  function hide() {
    clearTimeout(timer);
    observer.disconnect();
    tip.hidden = true;
    if (target?.getAttribute('aria-describedby') === tip.id) target.removeAttribute('aria-describedby');
    target = null;
  }

  function show(node) {
    if (!node.isConnected || !node.getClientRects().length || node.closest('[inert]')) return hide();
    const [label, shortcut] = node.dataset.tip.split(/\s+\(((?:Ctrl\+|⌘).+|Esc)\)$/);
    const saved = node.closest('.bucket-row')?.closest('.is-saved');
    heading.textContent = saved ? 'Saved reading · ' + label : label;
    hint.textContent = node.dataset.hint || shortcut || '';
    hint.hidden = !hint.textContent;
    tip.classList.toggle('has-shortcut', Boolean(shortcut));
    tip.style.left = '0px';
    tip.style.top = '0px';
    tip.hidden = false;
    node.setAttribute('aria-describedby', tip.id);
    observer.observe(els.shell, { childList: true, subtree: true });
    const rect = node.getBoundingClientRect();
    const width = tip.offsetWidth;
    const height = tip.offsetHeight;
    const left = rect.left + (rect.width - width) / 2;
    const top = rect.top >= height + 12 ? rect.top - height - 7 : rect.bottom + 7;
    tip.style.left = Math.round(Math.max(5, Math.min(innerWidth - width - 7, left))) + 'px';
    tip.style.top = Math.round(Math.max(5, Math.min(innerHeight - height - 7, top))) + 'px';
  }

  function enter(event) {
    const node = event.target.closest('[data-tip]');
    if (node === target) return;
    hide();
    if (!node?.dataset.tip || node.closest('.settings-header') || (node.matches('.provider-name,.provider-head-handle') &&
        node.scrollWidth <= node.clientWidth && !node.querySelector('.short-name'))) return;
    target = node;
    const customDelay = node.dataset.tipDelay !== undefined ? Number(node.dataset.tipDelay) : NaN;
    const delay = event.type === 'focusin' && Number.isFinite(customDelay)
      ? 0
      : Number.isFinite(customDelay) ? customDelay : 650;
    if (delay <= 0) show(node);
    else timer = setTimeout(() => show(node), delay);
  }

  document.addEventListener('pointerover', enter);
  document.addEventListener('pointerout', e => {
    if (target && (!(e.relatedTarget instanceof Node) || !target.contains(e.relatedTarget))) hide();
  });
  document.addEventListener('focusin', e => {
    if (e.target.matches(':focus-visible')) enter(e);
  });
  for (const event of ['pointerdown', 'keydown', 'scroll', 'focusout']) {
    document.addEventListener(event, hide, true);
  }
  window.addEventListener('blur', hide);
  window.addEventListener('resize', hide);
}

function billingTip(node, sub, editable = true) {
  const date = billingDate(sub.endsAt);
  const label = sub.status === 'past_due' ? 'Payment overdue'
    : sub.status === 'expired' ? 'Subscription ended'
      : sub.status === 'canceling' || sub.willRenew === false ? 'Ends'
        : sub.willRenew ? 'Renews' : 'Billing date';
  node.dataset.tip = date ? label + ' ' + date : label;
  const cycle = { weekly: 'Weekly', monthly: 'Monthly', yearly: 'Yearly', once: 'One-time' }[sub.billingPeriod];
  node.dataset.hint = [sub.estimated ? 'Estimated' : cycle, editable && 'Click to edit'].filter(Boolean).join(' · ');
}

function pendingQuotaTip(bucket) {
  if (bucket.expiredWindow) return {tip:'Waiting for the current window', hint:bucket.detail};
  if (bucket.id === 'gemini-weekly') {
    return {
      tip: 'No weekly data from Google',
      hint: 'Sign in to Antigravity and refresh.'
    };
  }
  return {
    tip: `${shortenHudBucketLabel(bucket.label) || 'Quota'} data unavailable`,
    hint: bucket.detail || 'Sign in and refresh.'
  };
}

function quotaTip(row, bucket, rate, mode) {
  if (bucket.pendingSync) {
    if (bucket.lastVerifiedAt) {
      row.dataset.tip = 'Last synced ' + resetFormat.format(bucket.lastVerifiedAt) + ' · ' + clockFormat.format(bucket.lastVerifiedAt);
      row.dataset.hint = 'Open Antigravity with this account, then refresh.';
    } else {
      const pending = pendingQuotaTip(bucket);
      row.dataset.tip = pending.tip;
      row.dataset.hint = pending.hint;
    }
    return;
  }
  const reset = bucket.resetAt && formatClockTarget(bucket.resetAt);
  const target = mode === 'used' ? rate?.idealUsedPct : rate?.idealRemainingPct;
  const pace = { fast: 'Above pace', ahead: 'Below pace', exhausted: 'Limit reached', on_pace: 'On pace' }[rate?.paceStatus];
  row.dataset.tip = bucket.blockedBy || reset || bucket.label || 'Quota';
  if (bucket.blockedBy) row.dataset.hint = reset || '';
  else if (Number.isFinite(target)) {
    const scale = mode === 'used' ? 'used' : 'left';
    row.dataset.hint = [pace, 'Target ' + formatPct(target) + ' ' + scale].filter(Boolean).join(' · ');
  } else row.dataset.hint = rate?.shortNote || bucket.detail || '';
}


function wireDialogFocus() {
  let opener;
  let active = null;
  let compactHeight = null;
  const bar = els.topbarDrag.closest('.topbar');
  const actions = bar.querySelector('.topbar-actions');
  const sync = () => {
    const dialog = [els.subOverlay, els.claimOverlay, els.manageOverlay].find(el => !el.hidden);
    if (dialog === active && (!dialog || dialog.contains(document.activeElement))) return;
    if (!active && dialog) opener = document.activeElement;
    if (dialog === els.subOverlay && active !== dialog && innerHeight < 280) {
      compactHeight = innerHeight;
      window.usageWatch.fitHeight(280, { instant: reduceMotion.matches });
    } else if (dialog !== els.subOverlay && compactHeight !== null) {
      window.usageWatch.fitHeight(compactHeight, { instant: reduceMotion.matches });
      compactHeight = null;
    }
    active = dialog;
    // Keep the native drag target reachable without enabling background commands.
    for (const child of els.shell.children) child.inert = Boolean(dialog && child !== dialog && child !== bar);
    actions.inert = Boolean(dialog);
    if (dialog) dialog.querySelector('button')?.focus({ preventScroll: true });
    else if (opener?.isConnected) opener.focus({ preventScroll: true });
    syncMascotObscured();
  };
  const observer = new MutationObserver(sync);
  for (const overlay of [els.subOverlay, els.claimOverlay, els.manageOverlay]) {
    observer.observe(overlay, { attributes: true, attributeFilter: ['hidden'] });
  }
  const helpDialog = document.getElementById('help');
  if (helpDialog) {
    new MutationObserver(syncMascotObscured).observe(helpDialog, { attributes: true, attributeFilter: ['open'] });
  }
}

function syncMascotObscured() {
  const helpOpen = Boolean(document.getElementById('help')?.open);
  const modalOpen = [els.subOverlay, els.claimOverlay, els.manageOverlay].some((el) => el && !el.hidden);
  window.UsageWatchMascot?.setObscured(Boolean(state.settingsOpen || state.whatsNewOpen || modalOpen || helpOpen));
}

function syncMascotSnapshot() {
  if (!window.UsageWatchMascot) return;
  const threshold = Number(state.config?.ui?.alertThreshold) || 0;
  let lowestPct = 100;
  let hasFastPace = false;
  const providers = state.snapshot?.providers || [];
  for (const prov of providers) {
    if (prov.enabled === false || prov.status !== 'live') continue;
    for (const sec of prov.sections || []) {
      for (const b of sec.buckets || []) {
        if (b.unlimited || b.pendingSync || b.blockedBy) continue;
        const pct = Number(b.remainingPct);
        if (Number.isFinite(pct) && pct >= 0 && pct <= 100) {
          if (pct < lowestPct) lowestPct = pct;
        }
        if (b.rate?.paceStatus === 'fast') hasFastPace = true;
      }
    }
  }
  const pausedNotices = els.providerList
    ? Array.from(els.providerList.querySelectorAll('.account-entity.weekly-paused .weekly-notice'))
    : [];
  const stageRank = { green: 0, yellow: 1, orange: 2, red: 3 };
  let minRingStage = null;
  for (const n of pausedNotices) {
    const s = n.dataset.stage;
    if (s && (minRingStage === null || (stageRank[s] ?? 9) < (stageRank[minRingStage] ?? 9))) {
      minRingStage = s;
    }
  }
  window.UsageWatchMascot.onSnapshot({
    lowestPct,
    alertThreshold: threshold,
    hasFastPace,
    pausedCount: pausedNotices.length,
    minRingStage,
    empty: !els.emptyState.hidden,
  });
}

let lastActivityJson = '';
function wireEvents() {
  wireTips();
  wireManagement();
  wireDialogFocus();

  els.shell.addEventListener('click', (e) => {
    const btn = e.target instanceof Element ? e.target.closest('[data-action]') : null;
    if (!btn || btn.disabled) return;
    const action = btn.dataset.action;
    if (action === 'ping-account') {
      e.stopPropagation();
      triggerAccountPing(btn.dataset.providerType, btn.dataset.accountKey);
    } else if (action === 'dismiss-ping') {
      e.stopPropagation();
      dismissPingFeedback(btn.dataset.pingKey);
    } else if (action === 'signin-provider') {
      e.stopPropagation();
      startProviderSignIn(btn.dataset.providerType);
    } else if (action === 'cancel-signin') {
      e.stopPropagation();
      cancelProviderSignIn();
    } else if (action === 'dismiss-auth') {
      e.stopPropagation();
      if (authBannerTimer) {
        clearTimeout(authBannerTimer);
        authBannerTimer = null;
      }
      state.authFlow = null;
      syncAuthFlowUi();
    }
  });
  reduceMotion.addEventListener('change', () => {
    if (!reduceMotion.matches) return;
    for (const animation of document.getAnimations()) animation.cancel();
    scheduleAutoFit();
  });
  const pendingHidden = {
    quota: false,
    activity: false,
    config: false,
    updater: false,
    acp: false,
    loading: false,
    configEnabledFit: false,
    configSecondaryChanged: false
  };

  function applyLoadingToDom() {
    flushSessionRefresh();
    if (!els.emptyState.hidden) renderEmptyState();
    els.btnRefresh.classList.toggle('is-loading', state.loading);
    els.btnRefresh.setAttribute('aria-busy', String(state.loading));
    window.UsageWatchMascot?.setLoading(state.loading, state.refreshFailed);
  }

  function flushPendingWhenVisible() {
    if (document.hidden) return;
    if (pendingHidden.config && state.config) {
      const enabledFit = pendingHidden.configEnabledFit;
      const secondaryChanged = pendingHidden.configSecondaryChanged;
      pendingHidden.config = false;
      pendingHidden.configEnabledFit = false;
      pendingHidden.configSecondaryChanged = false;
      if (secondaryChanged) setSecondaryOpen(Boolean(state.config.ui.showSecondarySections));
      applyConfigToDom(state.config);
      renderUpdaterUi();
      renderProviders();
      if (enabledFit) { lastFittedHeight = null; fitSettings(); scheduleAutoFit(); }
      pendingHidden.quota = false;
      pendingHidden.updater = false;
    }
    if (pendingHidden.quota) {
      pendingHidden.quota = false;
      renderProviders();
      if (state.availableAccounts.length > 0) renderAvailableAccounts();
      if (state.settingsOpen && state.config && !document.activeElement?.matches('.va-nick-input:focus')) {
        applyConfigToDom(state.config);
      }
    }
    if (pendingHidden.activity) {
      pendingHidden.activity = false;
      applyActivityToDom();
    }
    if (pendingHidden.updater) {
      pendingHidden.updater = false;
      renderUpdaterUi();
    }
    if (pendingHidden.acp) {
      pendingHidden.acp = false;
      renderAcpSection();
    }
    if (pendingHidden.loading) {
      pendingHidden.loading = false;
      applyLoadingToDom();
    }
  }

  document.documentElement.classList.toggle('is-hidden', document.hidden);
  window.addEventListener('focus', syncFocusClock);
  window.addEventListener('blur', syncFocusClock);
  document.addEventListener('visibilitychange', () => {
    document.documentElement.classList.toggle('is-hidden', document.hidden);
    syncFocusClock();
    if (document.hidden) {
      closeRefill();
      stopCountdownTimer();
      return;
    }
    flushPendingWhenVisible();
    if (!refillFooter) showNextRefill();
    tickCountdowns();
    if (initialFitPending) scheduleAutoFit();
  });
  document.addEventListener('keydown', () => document.documentElement.classList.add('keyboard'), true);
  document.addEventListener('pointerdown', () => document.documentElement.classList.remove('keyboard'), true);
  const miniButton = document.getElementById('btn-mini');
  let previousWidth = 0;
  function setMini(enabled) {
    els.shell.classList.toggle('is-mini', enabled);
    miniButton.classList.toggle('is-active', enabled);
    miniButton.setAttribute('aria-pressed', String(enabled));
    miniButton.dataset.tip = enabled ? 'Restore full view' : 'Mini view';
    window.UsageWatchMascot?.setMini(enabled);
  }
  try {
    previousWidth = Number(localStorage.getItem('miniRestoreWidth'));
    if (previousWidth > 0) setMini(true);
  } catch {}
  miniButton.addEventListener('click', async () => {
    if (state.settingsOpen || refillFooter) return;
    const enabled = !els.shell.classList.contains('is-mini');
    if (enabled) previousWidth = innerWidth;
    setMini(enabled);
    try {
      if (enabled) localStorage.setItem('miniRestoreWidth', String(previousWidth));
      else localStorage.removeItem('miniRestoreWidth');
    } catch {}
    updateSpaceAwareLayout();
    await window.usageWatch.fitHeight(measureDesiredWindowHeight(), {
      width: enabled ? Math.min(288, previousWidth) : previousWidth, instant: true
    });
    requestAnimationFrame(() => requestFitHeight(false, true));
  });
  els.btnPin.addEventListener('click', () => window.usageWatch.togglePin());

  els.btnRefresh.addEventListener('click', () => refreshQuotas());

  els.btnSettings.addEventListener('click', () => {
    setSettingsOpen(!state.settingsOpen);
  });

  els.btnSettingsClose.addEventListener('click', () => {
    setSettingsOpen(false);
  });

  els.btnHide.addEventListener('click', () => {
    window.usageWatch.hideToTray();
  });

  if (els.settingsTabs) {
    const tabBtns = Array.from(els.settingsTabs.querySelectorAll('.settings-tab[data-settings-tab]'));
    tabBtns.forEach((btn, idx) => {
      btn.addEventListener('click', () => {
        setActiveSettingsTab(btn.dataset.settingsTab);
      });
      btn.addEventListener('keydown', (e) => {
        if (e.key === 'ArrowRight' || e.key === 'ArrowLeft') {
          e.preventDefault();
          const nextIdx = (idx + (e.key === 'ArrowRight' ? 1 : -1) + tabBtns.length) % tabBtns.length;
          tabBtns[nextIdx].focus();
          setActiveSettingsTab(tabBtns[nextIdx].dataset.settingsTab);
        }
      });
    });
  }

  els.btnEmptyRetry.addEventListener('click', () => {
    if (isEmptyRecoveryMode()) {
      setSettingsOpen(true, 'accounts');
      runAccountRescan();
      return;
    }
    refreshQuotas();
  });

  if (els.btnEmptySettings) {
    els.btnEmptySettings.addEventListener('click', () => {
      setSettingsOpen(true, 'accounts');
    });
  }


  if (els.btnAccountRescan) {
    els.btnAccountRescan.addEventListener('click', async (e) => {
      e.preventDefault();
      e.stopPropagation();
      await runAccountRescan();
    });
  }

  if (els.removedAgents) {
    els.removedAgents.addEventListener('toggle', () => {
      if (state.settingsOpen) fitSettings();
    });
  }

  if (els.btnAcpDiscover) {
    els.btnAcpDiscover.addEventListener('click', async (e) => {
      e.preventDefault();
      e.stopPropagation();
      await runDiscover();
    });
  }

  if (els.btnCheckUpdates) {
    els.btnCheckUpdates.addEventListener('click', async () => {
      state.updater = await window.usageWatch.checkForUpdates();
      renderUpdaterUi();
    });
  }

  els.btnUpdateAction.addEventListener('click', handlePrimaryUpdateAction);
  document.getElementById('pill-update').onclick = () => {
    if (state.updater?.status !== 'available') return;
    if (state.updater.canAutoUpdate || isMacDmgUpdate(state.updater) || state.updater.assetKind === 'dmg') return handlePrimaryUpdateAction();
    state.tabScroll.about = 0;
    setSettingsOpen(true, 'about');
  };
  document.getElementById('pill-dismiss').onclick = () => els.btnUpdateDismiss.click();

  if (els.btnSettingsUpdate) {
    els.btnSettingsUpdate.addEventListener('click', () => {
      handlePrimaryUpdateAction();
    });
  }

  if (els.btnUpdateDismiss) {
    els.btnUpdateDismiss.addEventListener('click', () => {
      const u = state.updater;
      if (u?.latestVersion) rememberNotice({ dismissedUpdate: u.latestVersion });
      renderUpdaterUi();
    });
  }

  document.getElementById('restore-advice').onclick = () => rememberNotice({ dismissedAdvice: [] });
  if (els.btnReleaseNotes) {
    els.btnReleaseNotes.addEventListener('click', () => openWhatsNew());
  }
  if (els.btnWhatsNewBack) {
    els.btnWhatsNewBack.addEventListener('click', () => closeWhatsNew());
  }
  if (els.btnWhatsNewClose) {
    els.btnWhatsNewClose.addEventListener('click', () => closeWhatsNew());
  }
  if (els.btnWhatsNewUpdate) {
    els.btnWhatsNewUpdate.addEventListener('click', () => handlePrimaryUpdateAction());
  }
  if (els.btnWhatsNewGithub) {
    els.btnWhatsNewGithub.addEventListener('click', async () => {
      const u = state.updater || {};
      const hasUpcoming = Boolean(
        u.latestVersion && (['available', 'downloading', 'verifying', 'applying'].includes(u.status) || u.status === 'error')
      );
      const url = (hasUpcoming && u.releaseUrl)
        ? u.releaseUrl
        : 'https://github.com/Bil8l/usage-watch/releases';
      try {
        const ok = await window.usageWatch.openExternal(url);
        if (els.whatsNewLinkError) els.whatsNewLinkError.hidden = ok;
      } catch {
        if (els.whatsNewLinkError) els.whatsNewLinkError.hidden = false;
      }
    });
  }

  els.btnScrollMore.addEventListener('click', () => {
    const scroller = state.whatsNewOpen ? els.whatsNewBody : state.settingsOpen ? els.settingsBody : els.mainView;
    if (!scroller) return;
    scroller.scrollBy({ top: Math.max(80, scroller.clientHeight * 0.75), behavior: reduceMotion.matches ? 'instant' : 'smooth' });
  });

  document.getElementById('btn-settings-fit').addEventListener('click', () => requestFitHeight());
  els.btnFitHeight.addEventListener('click', () => {
    requestFitHeight();
  });

  if (els.topbarDrag) {
    els.topbarDrag.addEventListener('dblclick', () => {
      requestFitHeight();
    });
  }

  els.mainView.addEventListener('scroll', updateOverflowBar, { passive: true });

  const resizeObserver = new ResizeObserver(() => {
    const w = els.shell.clientWidth;
    updateSpaceAwareLayout();
    if (w && lastObservedWidth && w !== lastObservedWidth) {
      if (widthRefitTimer) clearTimeout(widthRefitTimer);
      widthRefitTimer = setTimeout(() => {
        scheduleAutoFit();
      }, 120);
    }
    if (w) lastObservedWidth = w;
  });
  resizeObserver.observe(els.shell);

  // Observe content rather than the resizing viewport to avoid a feedback loop.
  const settingsObserver = new ResizeObserver(fitSettings);
  settingsObserver.observe(els.settingsGrid);
  // Crossing the compact breakpoint changes the header, tabs and body padding
  // without necessarily resizing the active tab's content.
  settingsObserver.observe(els.settingsHeader);
  settingsObserver.observe(els.settingsTabs);
  if (els.whatsNewContent) settingsObserver.observe(els.whatsNewContent);
  if (els.whatsNewHeader) settingsObserver.observe(els.whatsNewHeader);

  // Observe HUD provider list so live provider changes smoothly auto-fit.
  let contentFitTimer = null;
  const contentObserver = new ResizeObserver(() => {
    if (state.settingsOpen) return;
    if (state.config?.ui?.autoFit === false) { updateOverflowBar(); return; }
    if (contentFitTimer) clearTimeout(contentFitTimer);
    contentFitTimer = setTimeout(() => {
      contentFitTimer = null;
      scheduleAutoFit();
    }, 32);
  });
  if (els.providerList) contentObserver.observe(els.providerList);

  document.querySelectorAll('.seg-btn[data-setting]').forEach((btn) => {
    btn.addEventListener('click', () => {
      const key = btn.dataset.setting;
      let val = btn.dataset.value;
      if (val === 'true') val = true;
      else if (val === 'false') val = false;
      saveConfigAuto({ ui: { [key]: val } });
    });
  });

  if (els.checkAutofit) {
    els.checkAutofit.addEventListener('change', () => {
      const enabled = els.checkAutofit.checked;
      els.checkAutofit.setAttribute('aria-checked', String(enabled));
      saveConfigAuto({ ui: { autoFit: enabled } });
    });
  }

  if (els.checkMascot) {
    els.checkMascot.addEventListener('change', () => {
      const enabled = els.checkMascot.checked;
      els.checkMascot.setAttribute('aria-checked', String(enabled));
      if (els.mascotOptions) els.mascotOptions.hidden = !enabled;
      window.UsageWatchMascot?.setEnabled(enabled);
      saveConfigAuto({ ui: { mascot: enabled } });
      if (state.settingsOpen) fitSettings();
    });
  }
  if (els.selectMascotChar) {
    els.selectMascotChar.addEventListener('change', () => {
      const mascotCharacter = els.selectMascotChar.value;
      window.UsageWatchMascot?.setCharacter?.(mascotCharacter);
      saveConfigAuto({ ui: { mascotCharacter } });
    });
  }
  if (els.selectMascotPalette) {
    els.selectMascotPalette.addEventListener('change', () => {
      const mascotPalette = els.selectMascotPalette.value;
      if (els.mascotPaletteDot) els.mascotPaletteDot.dataset.palette = mascotPalette;
      window.UsageWatchMascot?.setPalette?.(mascotPalette);
      saveConfigAuto({ ui: { mascotPalette } });
    });
  }

  els.checkAgModels.addEventListener('change', () => {
    saveConfigAuto({ ui: { showAntigravityClaudeGpt: els.checkAgModels.checked } });
  });

  els.inputOpacity.addEventListener('input', () => {
    const pct = Number(els.inputOpacity.value);
    els.opacityVal.textContent = `${pct}%`;
    syncOpacityTrack(pct);
    if (opacityDebounceTimer) clearTimeout(opacityDebounceTimer);
    opacityDebounceTimer = setTimeout(() => {
      saveConfigAuto({ ui: { opacity: pct / 100 } });
    }, 120);
  });

  els.selectAlert.addEventListener('change', () => {
    saveConfigAuto({ ui: { alertThreshold: Number(els.selectAlert.value) } });
  });
  els.checkUpdates.addEventListener('change', () => {
    saveConfigAuto({ ui: { autoCheckUpdates: els.checkUpdates.checked } });
  });
  els.selectPoll.addEventListener('change', () => {
    saveConfigAuto({ ui: { pollSeconds: Number(els.selectPoll.value) } });
  });

  if (els.checkLogin) {
    els.checkLogin.addEventListener('change', () => {
      const enabled = els.checkLogin.checked;
      els.checkLogin.setAttribute('aria-checked', String(enabled));
      saveConfigAuto({ ui: { launchAtLogin: enabled } });
    });
  }

  els.claimOverlay.addEventListener('click', (e) => {
    if (e.target === els.claimOverlay) closeClaimOverlay();
  });

  if (els.subOverlay) {
    els.subOverlay.addEventListener('click', (e) => {
      if (e.target === els.subOverlay) closeSubOverlay();
    });
  }

  document.addEventListener('keydown', (e) => {
    if (document.getElementById('help').open) return;
    if (!els.manageOverlay.hidden) {
      if (e.key === 'Escape') closeManagement();
      return;
    }
    if (e.key !== 'Escape' && (!els.subOverlay.hidden || !els.claimOverlay.hidden)) return;
    if (e.key === 'Escape') {
      if (state.openSubModalProvider) closeSubOverlay();
      else if (state.openClaimProvider) closeClaimOverlay();
      else if (state.whatsNewOpen) closeWhatsNew();
      else if (state.settingsOpen) setSettingsOpen(false);
      else closeResetChecker();
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'r') {
      e.preventDefault();
      refreshQuotas();
    } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'p') {
      e.preventDefault();
      window.usageWatch.togglePin();
    } else if ((e.ctrlKey || e.metaKey) && e.key === ',') {
      e.preventDefault();
      setSettingsOpen(!state.settingsOpen);
    }
  });

  window.usageWatch.onQuotaUpdate((snap) => {
    state.snapshot = snap;
    state.refreshFailed = false;
    // Quota snapshots can be replayed after a newer activity event.
    // Only the initial payload and the live activity channel own the dots.
    if (document.hidden) {
      pendingHidden.quota = true;
      return;
    }
    renderProviders();
    if (!state.updater?.sparkleLab) checkLocalSessions(45000);
    applyActivityToDom();
    if (state.availableAccounts.length > 0) renderAvailableAccounts();
    if (state.settingsOpen && state.config && !document.activeElement?.matches('.va-nick-input:focus')) {
      applyConfigToDom(state.config);
    }
  });

  window.usageWatch.onActivityUpdate((activity) => {
    const next = activity || {};
    const nextJson = JSON.stringify(next);
    if (nextJson === lastActivityJson) return;
    lastActivityJson = nextJson;
    state.activity = next;
    if (document.hidden) {
      pendingHidden.activity = true;
      return;
    }
    applyActivityToDom();
  });

  window.usageWatch.onUpdaterState((updaterState) => {
    state.updater = updaterState;
    if (document.hidden) {
      pendingHidden.updater = true;
      return;
    }
    renderUpdaterUi();
  });

  window.usageWatch.onConfigUpdate((cfg) => {
    const enabledFit = !state.config?.ui?.autoFit && cfg.ui.autoFit;
    const secondaryChanged = state.config?.ui?.showSecondarySections !== cfg.ui.showSecondarySections;
    state.config = cfg;
    if (document.hidden) {
      pendingHidden.config = true;
      pendingHidden.configEnabledFit = pendingHidden.configEnabledFit || Boolean(enabledFit);
      pendingHidden.configSecondaryChanged = pendingHidden.configSecondaryChanged || Boolean(secondaryChanged);
      return;
    }
    if (secondaryChanged) setSecondaryOpen(Boolean(cfg.ui.showSecondarySections));
    applyConfigToDom(cfg);
    renderUpdaterUi();
    renderProviders();
    if (enabledFit) { lastFittedHeight = null; fitSettings(); scheduleAutoFit(); }
  });

  window.usageWatch.onAcpUpdate((disc) => {
    state.acpDiscovery = disc;
    if (document.hidden) {
      pendingHidden.acp = true;
      return;
    }
    renderAcpSection();
  });

  window.usageWatch.onRefill?.(celebrateRefill);
  window.usageWatch.onQuotaAlert?.((payload) => {
    window.UsageWatchMascot?.onQuotaAlert(payload);
  });
  window.usageWatch.onAuthState?.((evt) => {
    if (!evt || typeof evt !== 'object') return;
    const providerType = evt.providerType || state.authFlow?.providerType || '';
    const rawStatus = String(evt.status || '').toLowerCase();
    const isDoneOk = ['success', 'ok', 'completed', 'done', 'signed_in'].includes(rawStatus);
    const isCancelled = ['cancelled', 'canceled'].includes(rawStatus);
    const isError = ['error', 'failed'].includes(rawStatus);
    const busy = !(isDoneOk || isCancelled || isError);
    if (authBannerTimer && busy) {
      clearTimeout(authBannerTimer);
      authBannerTimer = null;
    }
    state.authFlow = {
      providerType,
      busy,
      status: isDoneOk ? 'success' : isCancelled ? 'cancelled' : isError ? 'error' : 'waiting',
      message: evt.message || (
        isDoneOk ? `Signed in${evt.email ? ' ' + evt.email : ''}`
        : isCancelled ? 'Sign-in cancelled.'
        : isError ? (evt.error || 'Sign-in failed.')
        : 'Waiting for browser sign-in…'
      ),
      email: evt.email || null,
      accountKey: evt.accountKey || null
    };
    if (!busy) {
      scheduleAuthFlowClear(isDoneOk ? 6000 : isCancelled ? 3500 : 10000);
    }
    if (document.hidden) {
      pendingHidden.config = true;
      return;
    }
    syncAuthFlowUi();
  });
  window.usageWatch.onLoadingState((loading) => {
    state.loading = Boolean(loading);
    if (document.hidden) {
      pendingHidden.loading = true;
      return;
    }
    applyLoadingToDom();
  });
}

function wireProjectLinks(supportUrl) {
  const byId = id => document.getElementById(id);
  const dialog = byId('help');
  const checkoutViewport = dialog.querySelector('.checkout-viewport');
  const checkout = 'https://ko-fi.com/bil8l/?hidefeed=true&widget=true&embed=true';
  byId('support-row').hidden = !supportUrl;
  byId('close-help').onclick = () => dialog.close();
  dialog.onclose = () => {
    if (dialog.open) return;
    checkoutViewport?.replaceChildren();
    if (checkoutReturnHeight === null) return;
    const height = checkoutReturnHeight;
    checkoutReturnHeight = null;
    if (state.settingsOpen) window.usageWatch.fitHeight(height, { instant: true });
  };
  for (const [button, panel] of [['guide','guide'], ['privacy','privacy'], ['issues','feedback'], ['support','donate']]) {
    byId('btn-' + button).onclick = e => {
      if (panel === 'donate') {
        if (window.usageWatch.platform !== 'win32') {
          location.href = 'usagewatch://app/donate';
          return;
        }
        checkoutReturnHeight = innerHeight;
        window.usageWatch.fitHeight(Math.max(innerHeight, 600), { instant: true });
        if (checkoutViewport) {
          const frame = document.createElement('iframe');
          frame.title = 'Ko-fi checkout';
          frame.referrerPolicy = 'no-referrer';
          frame.allow = 'payment';
          frame.sandbox = 'allow-scripts allow-forms allow-same-origin allow-popups allow-popups-to-escape-sandbox';
          frame.src = checkout;
          checkoutViewport.replaceChildren(frame);
        }
      }
      for (const node of dialog.querySelectorAll('section,form')) node.hidden = node.id !== panel;
      byId('help-title').textContent = e.currentTarget.textContent;
      dialog.showModal();
    };
  }
  const report = byId('report');
  const receipt = byId('receipt');
  report.oninput = () => { receipt.textContent = ''; };
  byId('feedback').onsubmit = async event => {
    event.preventDefault();
    const message = report.value.trim();
    if (message.length < 5) { receipt.textContent = 'Please add more detail.'; return; }
    const send = event.currentTarget.querySelector('button');
    send.disabled = report.disabled = true;
    receipt.textContent = 'Sending…';
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), 15000);
    try {
      const res = await fetch('https://usagewatch.de/api/feedback', {
        method: 'POST', body: message, credentials: 'omit', referrerPolicy: 'no-referrer', signal: controller.signal
      });
      if (!res.ok || !(await res.json()).received) throw new Error();
      report.value = '';
      receipt.textContent = 'Report received. Thank you.';
    } catch {
      receipt.textContent = 'Couldn’t confirm delivery. Try again later.';
    } finally {
      clearTimeout(timeout);
      send.disabled = report.disabled = false;
    }
  };
  const repo = 'https://github.com/Bil8l/usage-watch';
  const error = document.getElementById('link-error');
  for (const [id, url] of [
    ['btn-releases', repo + '/releases'],
    ['btn-security', repo + '/security/advisories/new'],
    ['checkout-link', supportUrl]
  ]) {
    const button = document.getElementById(id);
    if (!button) continue;
    button.hidden = false;
    button.addEventListener('click', async () => {
      try {
        const ok = await window.usageWatch.openExternal(url);
        if (error) error.hidden = ok;
      } catch {
        if (error) error.hidden = false;
      }
    });
  }
}

const resetProviders = { codex: 'Codex', claude: 'Claude', antigravity: 'Antigravity' };
const FRESH_RESET_MS = 6 * 3_600_000;
const FRESH_MASCOT_MS = 2 * 3_600_000;
const DISMISSED_RESETS_KEY = 'uw.dismissedResets';
const LOCAL_LANDED_RESETS_KEY = 'uw.localLandedResets';
const DEFAULT_ANNOUNCE_WINDOW_MS = 6 * 3_600_000;
let observeResetQuotaSnapshot = () => {};

function loadResetStorageMap(storageKey) {
  try {
    const raw = JSON.parse(localStorage.getItem(storageKey) || '{}');
    return raw && typeof raw === 'object' && !Array.isArray(raw) ? raw : {};
  } catch {
    return {};
  }
}

function saveResetStorageMap(storageKey, map) {
  try {
    localStorage.setItem(storageKey, JSON.stringify(map));
  } catch {}
}

function loadDismissedResets() {
  return loadResetStorageMap(DISMISSED_RESETS_KEY);
}

function saveDismissedResets(map) {
  saveResetStorageMap(DISMISSED_RESETS_KEY, map);
}

function extractProviderQuotaSummary(providers, providerKey) {
  const out = [];
  for (const p of providers || []) {
    if (!p || p.status !== 'live') continue;
    const pt = p.providerType || (p.id?.includes(':') ? p.id.split(':')[0] : p.id);
    if (pt !== providerKey) continue;
    let fiveH = null, weekly = null;
    for (const sec of p.sections || []) {
      for (const b of sec.buckets || []) {
        if (!Number.isFinite(b?.remainingPct) || b.pendingSync) continue;
        const id = String(b.id || '').toLowerCase();
        const label = String(b.label || '').toLowerCase();
        const ws = Number(b.windowSeconds || 0);
        const isWeekly = id.includes('weekly') || id.includes('secondary') || label.includes('weekly') || ws >= 500_000;
        const is5h = isFiveHourBucket(b);
        const hasReset = Boolean(b.resetAt && Date.parse(b.resetAt) > Date.now());
        if (isWeekly && weekly === null) weekly = { pct: b.remainingPct, ready: !hasReset };
        else if (is5h && fiveH === null) fiveH = { pct: b.remainingPct, ready: !hasReset };
      }
    }
    out.push({ key: p.accountKey || p.id || 'default', fiveH, weekly });
  }
  return out;
}

function resetEventId(entry, kind) {
  if (!entry) return '';
  if (kind === 'announced') return 'a|' + (entry.next_source || entry.next || entry.last?.day || 'pending');
  if (kind === 'claim') return 'c|' + (entry.claim?.until || '') + '|' + (entry.claim?.source || entry.claim?.url || '');
  if (kind === 'recent') return 'r|' + (entry.last?.day || '') + '|' + (entry.last?.source || entry.last?.at || '');
  return '';
}

function formatResetLiveCountdown(targetMs, now) {
  const diffSec = Math.max(0, Math.ceil((targetMs - now) / 1000));
  if (diffSec <= 0) return 'Now';
  const p2 = n => String(n).padStart(2, '0');
  if (diffSec >= 86400) {
    const days = Math.floor(diffSec / 86400);
    const hours = Math.floor((diffSec % 86400) / 3600);
    const mins = Math.floor((diffSec % 3600) / 60);
    return hours ? `${days}d ${hours}h ${p2(mins)}m` : `${days}d ${p2(mins)}m`;
  }
  if (diffSec >= 3600) {
    const hours = Math.floor(diffSec / 3600);
    const mins = Math.floor((diffSec % 3600) / 60);
    const secs = diffSec % 60;
    return `${hours}h ${p2(mins)}m ${p2(secs)}s`;
  }
  if (diffSec >= 60) {
    const mins = Math.floor(diffSec / 60);
    const secs = diffSec % 60;
    return `${mins}m ${p2(secs)}s`;
  }
  return `${diffSec}s`;
}

function formatResetCompactPill(targetMs, now) {
  const diffSec = Math.max(0, Math.ceil((targetMs - now) / 1000));
  if (diffSec <= 0) return 'Now';
  const p2 = n => String(n).padStart(2, '0');
  if (diffSec >= 86400) return `${Math.floor(diffSec / 86400)}d ${Math.floor((diffSec % 86400) / 3600)}h`;
  if (diffSec >= 3600) {
    const h = Math.floor(diffSec / 3600);
    const m = Math.floor((diffSec % 3600) / 60);
    return `${h}h ${p2(m)}m`;
  }
  const m = Math.floor(diffSec / 60);
  const s = diffSec % 60;
  return `${m}:${p2(s)}`;
}

function formatResetAgo(ms) {
  if (ms < 60000) return 'just now';
  const mins = Math.floor(ms / 60000);
  if (mins < 60) return mins + 'm ago';
  const hours = Math.floor(mins / 60);
  const rem = mins % 60;
  return rem ? `${hours}h ${rem}m ago` : `${hours}h ago`;
}

function sourceHostLabel(url) {
  try {
    const host = new URL(url).hostname.replace(/^www\./, '');
    if (host === 'x.com' || host === 'twitter.com') return ['Post', 'Open post on X'];
    if (host.includes('claude') || host.includes('anthropic')) return ['Notice', 'Open Claude notice'];
    return ['Source', 'Open source on ' + host];
  } catch {
    return ['Source', 'Open source'];
  }
}

function resetDisplay(entry, now, skipRecent = false, firstSeenAt = null, forceLast = false) {
  const { status, next, estimate, last, claim } = entry || {};
  const stamp = Date.parse(next);
  const clock = date => date.toLocaleTimeString(undefined, {hour: 'numeric', minute: '2-digit'});
  const shortDay = date => date.toLocaleDateString(undefined, {month: 'short', day: 'numeric'});
  const localTime = value => {
    const date = new Date(value);
    const nowDay = new Date(now);
    const tmrw = new Date(now + 86_400_000);
    const prefix = date.toDateString() === nowDay.toDateString()
      ? 'Today'
      : date.toDateString() === tmrw.toDateString() ? 'Tomorrow' : shortDay(date);
    return prefix + ' ' + clock(date);
  };
  if (!forceLast) {
    if (status === 'overdue' || (status === 'announced' && stamp <= now)) {
      const meta = Number.isFinite(stamp) ? 'Expected ' + localTime(stamp) : 'Promised window passed';
      return {
        kind: 'overdue',
        label: 'Awaiting confirmation',
        source: entry.next_source,
        badge: 'Overdue',
        meta,
        targetMs: null,
        startMs: null,
      };
    }
    if (status === 'announced') {
      const hasTime = Number.isFinite(stamp);
      const startMs = hasTime
        ? (Number.isFinite(firstSeenAt) && firstSeenAt < stamp
            ? firstSeenAt
            : Math.min(now, stamp - Math.min(DEFAULT_ANNOUNCE_WINDOW_MS, Math.max(3_600_000, stamp - now))))
        : null;
      return {
        kind: 'announced',
        label: hasTime ? 'In ' + formatResetLiveCountdown(stamp, now) : 'Time pending',
        source: entry.next_source,
        badge: 'Announced',
        meta: hasTime ? `${localTime(stamp)} · Extra refill` : 'Official post · ETA not given yet',
        targetMs: hasTime ? stamp : null,
        startMs,
      };
    }
    if (claim && typeof claim === 'object') {
      const claimUntil = Date.parse(claim.until);
      if (!(claimUntil <= now)) {
        const hasUntil = Number.isFinite(claimUntil);
        const startMs = hasUntil
          ? (Number.isFinite(firstSeenAt) && firstSeenAt < claimUntil
              ? firstSeenAt
              : claimUntil - 48 * 3_600_000)
          : null;
        return {
          kind: 'claim',
          label: hasUntil ? 'Claim · ' + formatResetLiveCountdown(claimUntil, now) : 'Claim now',
          source: claim.source || claim.url || last?.source,
          badge: 'Claim',
          meta: hasUntil ? `Claim before ${localTime(claimUntil)}` : 'Manual claim required',
          targetMs: hasUntil ? claimUntil : null,
          startMs,
        };
      }
    }
    if (status === 'estimate' && Date.parse(estimate?.from) <= Date.parse(estimate?.to)) {
      if (Date.parse(estimate.to) <= now) {
        return { kind: 'overdue', label: 'Estimate passed', source: null, badge: '', meta: 'Unconfirmed forecast', targetMs: null, startMs: null };
      }
      const from = new Date(estimate.from), to = new Date(estimate.to);
      const end = from.toDateString() === to.toDateString() ? clock(to) : localTime(to);
      return {
        kind: 'estimate',
        label: 'Est. ' + localTime(from) + (+from === +to ? '' : ' – ' + end),
        source: null,
        badge: 'Guess',
        meta: 'Unconfirmed forecast',
        targetMs: null,
        startMs: null,
      };
    }
  }
  const lastAt = Date.parse(last?.at);
  if (!skipRecent && !forceLast) {
    if (Number.isFinite(lastAt) && lastAt <= now + 300_000 && now - lastAt < FRESH_RESET_MS) {
      const age = Math.max(0, now - lastAt);
      const isBanked = last.type === 'banked';
      return {
        kind: 'recent',
        label: (isBanked ? 'Banked · ' : 'New · ') + formatResetAgo(age),
        source: last.source,
        badge: isBanked ? 'Banked' : 'Live',
        meta: (isBanked ? 'Banked credit · ' : 'Automatic refill · ') + localTime(lastAt),
        targetMs: null,
        startMs: null,
        lastAtMs: lastAt,
        isBanked,
      };
    }
    const utcToday = new Date(now).toISOString().slice(0, 10);
    if (!Number.isFinite(lastAt) && last?.day === utcToday) {
      const isBanked = last.type === 'banked';
      return {
        kind: 'recent',
        label: isBanked ? 'Banked · Today' : 'New · Today',
        source: last.source,
        badge: isBanked ? 'Banked' : 'Live',
        meta: isBanked ? 'Banked credit · waits until used' : 'Automatic refill · today',
        targetMs: null,
        startMs: null,
      };
    }
  }
  // Day-only values in the feed are UTC calendar dates, without a local time.
  const day = Number.isFinite(lastAt) ? new Date(lastAt) : new Date(last?.day + 'T12:00:00');
  if (Number.isNaN(+day)) {
    return { kind: 'none', label: 'No announcement', source: null, badge: '', meta: '', targetMs: null, startMs: null };
  }
  return {
    kind: 'none',
    label: (last.type === 'banked' ? 'Banked ' : 'Last ') + shortDay(day),
    source: last.source,
    badge: '',
    meta: '',
    targetMs: null,
    startMs: null,
  };
}

function initResetChecker() {
  const toggle = document.getElementById('btn-resets');
  const btnTimer = document.getElementById('reset-btn-timer');
  const panel = document.getElementById('reset-checker');
  const status = document.getElementById('reset-status');
  const activeBadge = document.getElementById('reset-active-badge');
  const refreshBtn = document.getElementById('reset-refresh');
  const rows = document.getElementById('reset-rows');
  const checked = document.getElementById('reset-checked');
  document.getElementById('reset-credit').onclick = () => window.usageWatch.openExternal('https://theresetcompany.ai');
  let data = {}, tickTimer = null, refreshing = false;
  let dismissed = loadDismissedResets();
  let locallyLanded = loadResetStorageMap(LOCAL_LANDED_RESETS_KEY);
  const lastQuotaReadings = new Map();
  let liveTrackers = [];
  let soonestTarget = null;
  let lastAutoRefreshAt = 0;

  function checkLocalResetLandings(snap) {
    const providers = snap?.providers;
    const feed = data?.feed;
    if (!Array.isArray(providers) || !providers.length) return false;
    const now = Date.now();
    let changed = false;

    for (const key of Object.keys(resetProviders)) {
      const summaries = extractProviderQuotaSummary(providers, key);
      const entry = feed?.[key];
      const base = entry ? resetDisplay(entry, now) : null;
      const watchKind = base && (base.kind === 'announced' || base.kind === 'overdue') ? base.kind : null;
      const annId = watchKind ? resetEventId(entry, 'announced') : '';

      let detected = false;
      if (watchKind && annId && locallyLanded[key]?.id !== annId && summaries.length > 0) {
        const withinEarlyWindow = watchKind === 'overdue'
          || !base.targetMs
          || (base.targetMs - now <= 6 * 3_600_000);
        const withinReadyWindow = watchKind === 'overdue'
          || !base.targetMs
          || (base.targetMs - now <= 2 * 3_600_000);

        let simultaneousFiveHJumps = 0;
        for (const s of summaries) {
          const prevKey = `${key}:${s.key}`;
          const prev = lastQuotaReadings.get(prevKey);
          if (withinEarlyWindow && prev) {
            // A weekly quota jump >= 20% cannot come from a routine 5h rollover.
            const weeklyJump = prev.weekly !== null && s.weekly !== null && (s.weekly.pct - prev.weekly) >= 20;
            if (weeklyJump) {
              detected = true;
              break;
            }
            const fiveHJump = prev.fiveH !== null && s.fiveH !== null
              && prev.fiveH <= 50 && s.fiveH.pct >= 99 && s.fiveH.ready;
            if (fiveHJump) simultaneousFiveHJumps += 1;
          }
        }
        if (!detected && simultaneousFiveHJumps >= 2) {
          detected = true;
        }
        // Already refilled near the promised deadline: require ALL accounts with a weekly
        // bucket to be >= 90% AND at least one account at 100% Ready on both 5h and Weekly,
        // so one untouched spare account cannot kill the countdown while active ones are depleted.
        if (!detected && withinReadyWindow) {
          const withWeekly = summaries.filter(s => s.weekly !== null);
          const allWeeklyHigh = withWeekly.length > 0 && withWeekly.every(s => s.weekly.pct >= 90);
          const anyFullReady = summaries.some(s =>
            s.fiveH && s.weekly && s.fiveH.pct >= 99 && s.fiveH.ready && s.weekly.pct >= 99 && s.weekly.ready
          );
          if (allWeeklyHigh && anyFullReady) {
            detected = true;
          }
        }
        if (detected) {
          locallyLanded = { ...locallyLanded, [key]: { id: annId, at: now } };
          saveResetStorageMap(LOCAL_LANDED_RESETS_KEY, locallyLanded);
          changed = true;
        }
      }

      for (const s of summaries) {
        lastQuotaReadings.set(`${key}:${s.key}`, {
          fiveH: s.fiveH ? s.fiveH.pct : null,
          weekly: s.weekly ? s.weekly.pct : null,
        });
      }
    }
    return changed;
  }

  observeResetQuotaSnapshot = snap => {
    if (checkLocalResetLandings(snap)) {
      render();
    }
  };

  async function triggerRefresh(force = false) {
    if (refreshing || typeof window.usageWatch?.refreshResets !== 'function') return;
    const now = Date.now();
    if (!force && data.checkedAt && now - data.checkedAt < 25_000) return;
    if (!force && now - lastAutoRefreshAt < 25_000) return;
    lastAutoRefreshAt = now;
    refreshing = true;
    refreshBtn?.classList.add('is-loading');
    if (refreshBtn) refreshBtn.disabled = true;
    try {
      const updated = await window.usageWatch.refreshResets();
      if (updated && typeof updated === 'object') accept(updated);
    } catch {} finally {
      refreshing = false;
      refreshBtn?.classList.remove('is-loading');
      if (refreshBtn) refreshBtn.disabled = false;
    }
  }

  if (refreshBtn) {
    refreshBtn.onclick = e => {
      e.stopPropagation();
      triggerRefresh(true);
    };
  }

  function dismissProvider(key, eventId) {
    if (!eventId) return;
    dismissed = { ...dismissed, [key]: eventId };
    saveDismissedResets(dismissed);
    render();
  }

  function updateCheckedFoot(now) {
    if (!checked || panel.hidden) return;
    const { checkedAt, nextCheck, failed } = data;
    if (!checkedAt) {
      checked.textContent = '';
      checked.title = '';
      return;
    }
    const atStr = new Date(checkedAt).toLocaleTimeString(undefined, {hour: 'numeric', minute: '2-digit'});
    let nextStr = '';
    if (!failed && nextCheck && nextCheck > now) {
      const sec = Math.max(1, Math.ceil((nextCheck - now) / 1000));
      nextStr = sec < 60 ? ` · Next ${sec}s` : ` · Next ${Math.ceil(sec / 60)}m`;
    }
    const text = `As of ${atStr}${nextStr}`;
    if (checked.textContent !== text) checked.textContent = text;
    checked.title = new Date(checkedAt).toLocaleString();
  }

  function applyRingProgress(ringEl, progressEl, rowEl, startMs, targetMs, now) {
    const total = Math.max(1, targetMs - startMs);
    const left = Math.max(0, Math.min(1, (targetMs - now) / total));
    if (ringEl) ringEl.style.strokeDashoffset = String(100 * (1 - left));
    if (progressEl) progressEl.style.transform = `scaleX(${left.toFixed(4)})`;
    if (rowEl) {
      rowEl.dataset.stage = left > 0.5 ? 'green' : left > 0.18 ? 'yellow' : 'orange';
    }
  }

  function scheduleTick() {
    clearTimeout(tickTimer);
    if (document.hidden) return;
    const hasLiveCountdown = Boolean(soonestTarget) || liveTrackers.some(t => t.targetMs);
    const hasOpenPanel = !panel.hidden && Boolean(data.feed);
    if (!hasLiveCountdown && !hasOpenPanel) return;
    const delay = hasLiveCountdown ? (1000 - (Date.now() % 1000) + 15) : 15000;
    tickTimer = setTimeout(tick, delay);
  }

  function tick() {
    if (document.hidden) return;
    const now = Date.now();
    let needsFullRender = false;
    if (soonestTarget) {
      if (now >= soonestTarget.targetMs) {
        needsFullRender = true;
      } else {
        if (btnTimer && !btnTimer.hidden) {
          const pill = formatResetCompactPill(soonestTarget.targetMs, now);
          if (btnTimer.textContent !== pill) btnTimer.textContent = pill;
        }
        toggle.dataset.tip = `${soonestTarget.name} reset · ${formatResetLiveCountdown(soonestTarget.targetMs, now)}`;
      }
    }
    for (const item of liveTrackers) {
      if (item.targetMs) {
        if (now >= item.targetMs) {
          needsFullRender = true;
        } else {
          const nextText = (item.kind === 'claim' ? 'Claim · ' : 'In ') + formatResetLiveCountdown(item.targetMs, now);
          if (item.timeEl && item.timeEl.textContent !== nextText) item.timeEl.textContent = nextText;
          applyRingProgress(item.ringEl, item.progressEl, item.rowEl, item.startMs, item.targetMs, now);
        }
      } else if (item.lastAtMs) {
        const age = Math.max(0, now - item.lastAtMs);
        if (age >= FRESH_RESET_MS) {
          needsFullRender = true;
        } else if (item.timeEl) {
          const prefix = item.kind === 'landed' ? 'Landed · ' : (item.isBanked ? 'Banked · ' : 'New · ');
          const nextText = prefix + formatResetAgo(age);
          if (item.timeEl.textContent !== nextText) item.timeEl.textContent = nextText;
        }
      }
    }
    updateCheckedFoot(now);
    if (needsFullRender) {
      render();
      triggerRefresh(false);
    } else {
      scheduleTick();
    }
  }

  function render() {
    clearTimeout(tickTimer);
    liveTrackers = [];
    soonestTarget = null;
    const now = Date.now();
    const { feed, failed, checkedAt, nextCheck, announcedFirstSeen, claimFirstSeen } = data;
    const stale = failed || (nextCheck && now > nextCheck + 30_000);
    const entries = Object.entries(resetProviders);
    const computed = feed ? entries.map(([key, name]) => {
      const entry = feed[key];
      const annAt = announcedFirstSeen?.[key]?.at ?? null;
      const clmAt = claimFirstSeen?.[key]?.at ?? null;
      let base = resetDisplay(entry, now, false, entry?.status === 'announced' ? annAt : clmAt);
      const annId = (base.kind === 'announced' || base.kind === 'overdue') ? resetEventId(entry, 'announced') : '';
      const landedRec = annId && locallyLanded[key]?.id === annId ? locallyLanded[key] : null;
      if (landedRec) {
        const landedAt = Number(landedRec.at) || now;
        const age = Math.max(0, now - landedAt);
        if (age < FRESH_RESET_MS) {
          base = {
            kind: 'landed',
            label: 'Landed · ' + formatResetAgo(age),
            source: entry.next_source || entry.last?.source,
            badge: 'Landed',
            meta: 'Confirmed on your accounts · 100% refilled',
            targetMs: null,
            startMs: null,
            lastAtMs: landedAt,
            isBanked: false,
          };
        }
      }
      const eventId = landedRec ? ('l|' + annId) : resetEventId(entry, base.kind);
      const isDismissed = Boolean(eventId && dismissed[key] === eventId);
      const display = (isDismissed && base.kind === 'landed')
        ? resetDisplay(entry, now, true, null, true)
        : (isDismissed && base.kind === 'recent')
          ? resetDisplay(entry, now, true)
          : base;
      return { key, name, entry, display, eventId, isDismissed };
    }) : [];

    const activeItems = computed.filter(c =>
      !c.isDismissed && (c.display.kind === 'announced' || c.display.kind === 'claim' || c.display.kind === 'recent' || c.display.kind === 'landed')
    );
    const hasAnnounced = activeItems.some(c => c.display.kind === 'announced');
    const hasClaim = activeItems.some(c => c.display.kind === 'claim');
    const hasLanded = activeItems.some(c => c.display.kind === 'landed');
    const hasRecent = activeItems.some(c => c.display.kind === 'recent');
    const active = activeItems.length > 0;

    for (const c of activeItems) {
      if (c.display.targetMs && c.display.targetMs > now) {
        if (!soonestTarget || c.display.targetMs < soonestTarget.targetMs) {
          soonestTarget = { name: c.name, kind: c.display.kind, targetMs: c.display.targetMs };
        }
      }
    }

    const hasFreshMascot = Boolean(feed && computed.some(c => {
      if (c.isDismissed) return false;
      if (c.display.kind === 'landed') return true;
      const at = Date.parse(c.entry?.last?.at);
      return Number.isFinite(at) && at <= now + 300_000 && now - at < FRESH_MASCOT_MS;
    }));

    const showLandedPill = !soonestTarget && hasLanded;
    toggle.classList.toggle('has-announcement', active);
    toggle.classList.toggle('has-timer', Boolean(soonestTarget));
    toggle.classList.toggle('has-landed', showLandedPill);
    if (btnTimer) {
      btnTimer.hidden = !soonestTarget && !showLandedPill;
      if (soonestTarget) {
        btnTimer.textContent = formatResetCompactPill(soonestTarget.targetMs, now);
      } else if (showLandedPill) {
        btnTimer.textContent = 'Reset!';
      }
    }
    toggle.dataset.tip = soonestTarget
      ? `${soonestTarget.name} reset · ${formatResetLiveCountdown(soonestTarget.targetMs, now)}`
      : hasLanded ? 'Reset landed on your accounts'
      : hasAnnounced ? 'Reset announced'
      : hasClaim ? 'Reset ready to claim'
      : hasRecent ? 'New reset'
      : 'Reset checker';

    window.UsageWatchMascot?.onResetIndex({
      hasAnnouncement: hasAnnounced || hasClaim || hasFreshMascot,
      kinds: computed.map(c => c.isDismissed ? 'none' : c.display.kind),
      panelOpen: !panel.hidden,
    });

    if (panel.hidden) {
      scheduleTick();
      return;
    }

    if (activeBadge) {
      activeBadge.hidden = activeItems.length === 0;
      if (activeItems.length > 0) {
        activeBadge.textContent = hasLanded
          ? 'Landed'
          : hasAnnounced || hasClaim
            ? `${activeItems.length} active`
            : `${activeItems.length} live`;
      }
    }
    status.classList.toggle('stale', Boolean(stale));
    status.textContent = stale
      ? (feed ? 'Cached · retrying' : 'Offline · retrying')
      : feed ? 'Live' : 'Checking…';
    updateCheckedFoot(now);

    if (!feed) {
      scheduleTick();
      return;
    }

    computed.forEach(({ key, name, entry, display, eventId, isDismissed }, index) => {
      const { kind, label, source, badge, meta, targetMs, startMs, lastAtMs, isBanked } = display;
      const highlighted = !isDismissed && (kind === 'announced' || kind === 'claim' || kind === 'recent' || kind === 'landed');
      const link = typeof source === 'string' && /^https:\/\//i.test(source);
      const hasRing = highlighted && (Boolean(targetMs) || kind === 'recent' || kind === 'landed');
      const hasProgress = highlighted && Boolean(targetMs && startMs);

      let row = rows.children[index];
      if (!row) {
        row = document.createElement('div');
        row.className = 'reset-row';
        rows.append(row);
      }
      row.dataset.kind = kind;
      if (isDismissed && (kind === 'announced' || kind === 'claim')) {
        row.dataset.dismissed = 'true';
      } else {
        delete row.dataset.dismissed;
      }
      delete row.dataset.stage;
      row.replaceChildren();

      const main = document.createElement('div');
      main.className = 'reset-row-main';

      const ident = document.createElement('div');
      ident.className = 'reset-row-ident';
      let ringEl = null;
      if (hasRing) {
        const wrap = document.createElement('span');
        wrap.className = 'reset-ring-wrap';
        wrap.innerHTML =
          '<svg class="reset-ring-svg" viewBox="0 0 36 36" aria-hidden="true">' +
          '<circle cx="18" cy="18" r="16" opacity=".2"/>' +
          '<circle class="reset-row-ring" cx="18" cy="18" r="16" pathLength="100" stroke-dasharray="100" transform="rotate(-90 18 18)"/>' +
          '</svg>';
        ringEl = wrap.querySelector('.reset-row-ring');
        if (kind === 'recent' || kind === 'landed') ringEl.style.strokeDashoffset = '0';
        const mark = providerMark(key);
        if (mark) wrap.append(mark);
        ident.append(wrap);
      } else {
        const mark = providerMark(key);
        if (mark) ident.append(mark);
      }

      const title = document.createElement('strong');
      title.textContent = name;
      ident.append(title);

      if (badge && (highlighted || kind === 'overdue' || kind === 'estimate')) {
        const pill = document.createElement('span');
        pill.className = 'reset-badge';
        pill.textContent = badge;
        ident.append(pill);
      }
      main.append(ident);

      const actions = document.createElement('div');
      actions.className = 'reset-row-actions';
      const time = document.createElement('span');
      time.className = 'reset-time';
      time.textContent = label;
      time.title = kind === 'announced' && Date.parse(entry.next)
        ? new Date(entry.next).toLocaleString()
        : kind === 'claim' && Date.parse(entry.claim?.until)
          ? 'Claim by ' + new Date(entry.claim.until).toLocaleString()
        : kind === 'recent' && Date.parse(entry.last?.at)
          ? 'Reset · ' + new Date(entry.last.at).toLocaleString()
        : kind === 'recent' && entry.last?.day
          ? 'Reset · ' + entry.last.day + ' UTC'
        : kind === 'estimate' ? 'Estimated reset · unconfirmed'
        : kind === 'none' && Date.parse(entry.last?.at)
          ? 'Last reset · ' + new Date(entry.last.at).toLocaleString()
        : kind === 'none' && entry.last?.day ? 'Last reset · ' + entry.last.day + ' UTC' : '';
      actions.append(time);

      // For quiet/idle rows (without a meta strip), put a clean compact link icon right beside the date.
      const showMeta = Boolean(meta) && (highlighted || kind === 'overdue' || kind === 'estimate');
      if (!showMeta && link) {
        const [ , srcTip ] = sourceHostLabel(source);
        const srcIcon = document.createElement('button');
        srcIcon.type = 'button';
        srcIcon.className = 'reset-source-icon';
        srcIcon.title = srcTip;
        srcIcon.setAttribute('aria-label', `${srcTip} for ${name}`);
        srcIcon.append(glyph('arrow-up-right', 12));
        srcIcon.onclick = e => {
          e.stopPropagation();
          window.usageWatch.openExternal(source);
        };
        actions.append(srcIcon);
      }

      if (highlighted) {
        const dismissBtn = document.createElement('button');
        dismissBtn.type = 'button';
        dismissBtn.className = 'reset-dismiss';
        dismissBtn.textContent = '×';
        dismissBtn.setAttribute('aria-label', 'Dismiss ' + name + ' reset highlight');
        dismissBtn.title = 'Dismiss';
        dismissBtn.onclick = e => {
          e.stopPropagation();
          dismissProvider(key, eventId);
        };
        actions.append(dismissBtn);
      }

      main.append(actions);
      row.append(main);

      if (showMeta) {
        const metaBar = document.createElement('div');
        metaBar.className = 'reset-row-meta';
        const metaText = document.createElement('span');
        metaText.className = 'reset-meta-text';
        metaText.textContent = meta;
        metaText.title = meta;
        metaBar.append(metaText);
        if (link) {
          const [srcLabel, srcTip] = sourceHostLabel(source);
          const srcBtn = document.createElement('button');
          srcBtn.type = 'button';
          srcBtn.className = 'reset-source-btn';
          srcBtn.title = srcTip;
          srcBtn.setAttribute('aria-label', `${srcTip} for ${name}`);
          srcBtn.append(document.createTextNode(srcLabel), glyph('arrow-up-right', 11));
          srcBtn.onclick = e => {
            e.stopPropagation();
            window.usageWatch.openExternal(source);
          };
          metaBar.append(srcBtn);
        }
        row.append(metaBar);
      }

      let progressEl = null;
      if (hasProgress) {
        const track = document.createElement('div');
        track.className = 'reset-progress-track';
        progressEl = document.createElement('div');
        progressEl.className = 'reset-progress-fill';
        track.append(progressEl);
        row.append(track);
        applyRingProgress(ringEl, progressEl, row, startMs, targetMs, now);
      }

      if (highlighted && (targetMs || lastAtMs)) {
        liveTrackers.push({ kind, targetMs, startMs, lastAtMs, isBanked, timeEl: time, ringEl, progressEl, rowEl: row });
      }
    });

    scheduleAutoFit();
    scheduleTick();
  }

  toggle.onclick = () => {
    panel.hidden = !panel.hidden;
    toggle.setAttribute('aria-expanded', String(!panel.hidden));
    if (!panel.hidden) {
      els.mainView.scrollTop = 0;
      triggerRefresh(false);
    }
    render();
    scheduleAutoFit();
  };
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden) render();
    else clearTimeout(tickTimer);
  });
  function accept(update) {
    if (!update || (update.checkedAt || 0) < (data.checkedAt || 0)) return;
    data = update;
    checkLocalResetLandings(state.snapshot);
    render();
  }
  window.usageWatch.onResetIndex(accept);
  return accept;
}

function closeResetChecker() {
  if (!document.getElementById('reset-checker').hidden) document.getElementById('btn-resets').click();
}

async function init() {
  const acceptResetIndex = initResetChecker();
  const plat = (window.usageWatch && window.usageWatch.platform) || 'win32';
  const loginLabel = document.getElementById('label-login');
  if (loginLabel) {
    loginLabel.textContent = plat === 'darwin'
      ? 'Launch at login'
      : (plat === 'linux' ? 'Start at login' : 'Start with Windows');
  }
  if (plat === 'darwin') {
    if (els.btnRefresh) els.btnRefresh.dataset.tip = 'Refresh now (⌘R)';
    if (els.btnSettings) els.btnSettings.dataset.tip = 'Settings (⌘,)';
    if (els.btnHide) els.btnHide.dataset.tip = 'Hide to menu bar';
  }
  wireEvents();
  const initial = await window.usageWatch.getState();
  acceptResetIndex(initial.resetIndex);
  if (plat === 'darwin') {
    if (initial.temporaryMacCopy) {
      els.checkLogin.disabled = true;
      loginLabel.textContent = 'Move to Applications to enable login';
    }
  }
  state.config = initial.config;
  state.snapshot = initial.snapshot || state.snapshot;
  if (!lastActivityJson) state.activity = initial.activity || initial.snapshot?.activity || {};
  state.updater = initial.updater || null;
  if (state.updater?.sparkleLab) {
    els.checkLogin.disabled = true;
    els.btnRefresh.disabled = true;
    setSettingsOpen(true, 'about');
  }
  if (!state.updater?.sparkleLab) {
    checkLocalSessions(0);
    window.addEventListener('focus', () => checkLocalSessions(15000));
  }
  wireProjectLinks(initial.supportUrl);
  wireAnalytics(initial.analytics);
  state.acpDiscovery = initial.acpDiscovery || null;
  window.UsageWatchMascot?.init(els.shell, els.mainView, {
    onPreferenceChange: (uiPatch) => saveConfigAuto({ ui: uiPatch }),
  });
  syncMascotObscured();
  applyConfigToDom(state.config);
  renderProviders();
  applyActivityToDom();
  renderUpdaterUi();
  scheduleAutoFit();
  // WKWebView can defer animation frames while the native window first appears.
  document.fonts.ready.then(() => { if (!fitInitialAccounts()) requestFitHeight(true); });
  tickCountdowns();
  setTimeout(showUpdateIntro, 900);
}

init();
