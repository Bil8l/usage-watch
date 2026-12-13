const os = require('os');
const path = require('path');
const { readJsonSafe, writeJsonSafe } = require('./utils');

const APP_CONFIG_DIR = path.join(os.homedir(), '.config', 'LiveUsageWatch');
const CONFIG_PATH = path.join(APP_CONFIG_DIR, 'config.json');
const CACHE_DIR = path.join(APP_CONFIG_DIR, 'cache');

const DEFAULT_TINTS = {
  antigravity: '#60A5FA',
  claude: '#E08B67',
  codex: '#4ADE80',
  copilot: '#A78BFA',
  cursor: '#38BDF8'
};

const DEFAULT_CONFIG = {
  ui: {
    pinned: true,
    theme: 'dark',            // 'dark' | 'light'
    displayMode: 'remaining', // 'remaining' | 'used'
    compact: true,
    autoFit: true,
    showSecondarySections: false,
    showAntigravityClaudeGpt: true,
    providerTints: true,
    perfectRate: true,
    subscriptionDue: true,
    autoCheckUpdates: true,
    alertThreshold: 0,
    opacity: 0.96,
    pollSeconds: 45,
    launchAtLogin: false,
    providerOrder: [],        // ['antigravity', 'codex', ...]
    accountOrder: {},         // { [providerType]: [accountKey, ...] }
    accountLayout: {},        // { [providerType]: 'grid' | 'stack' }
    bounds: null              // { x, y, width, height }
  },
  providers: {
    antigravity: { enabled: true, tint: DEFAULT_TINTS.antigravity, subscription: null },
    claude: { enabled: true, tint: DEFAULT_TINTS.claude, subscription: null },
    codex: { enabled: true, tint: DEFAULT_TINTS.codex, subscription: null },
    copilot: { enabled: true, tint: DEFAULT_TINTS.copilot, subscription: null },
    cursor: { enabled: true, tint: DEFAULT_TINTS.cursor, subscription: null }
  },
  acp: {
    enabledAgents: {}, // { [acpAgentId]: boolean }
    tints: {}          // { [acpAgentId]: '#RRGGBB' | '' }
  },
  accountSubscriptions: {} // { ["codex:<accountKey>"]: { dueDate, cycle, autoRenew } }
};

function sanitizeHexColor(val, fallback = '') {
  if (val === '') return '';
  if (typeof val === 'string' && /^#[0-9a-fA-F]{6}$/.test(val.trim())) {
    return val.trim().toUpperCase();
  }
  return fallback;
}

function sanitizeSubscriptionConfig(val) {
  if (!val || typeof val !== 'object') return null;
  const dueDate = typeof val.dueDate === 'string' ? val.dueDate.trim() : '';
  const m = dueDate.match(/^(\d{4})-(\d{2})-(\d{2})$/);
  if (!m) return null;
  const year = Number(m[1]);
  const month = Number(m[2]) - 1;
  const day = Number(m[3]);
  const check = new Date(Date.UTC(year, month, day));
  if (
    Number.isNaN(check.getTime()) ||
    check.getUTCFullYear() !== year ||
    check.getUTCMonth() !== month ||
    check.getUTCDate() !== day
  ) {
    return null;
  }
  const cycle = ['monthly', 'yearly', 'once'].includes(val.cycle) ? val.cycle : 'monthly';
  const autoRenew = cycle === 'once' ? false : (val.autoRenew !== false);
  return { dueDate, cycle, autoRenew };
}

function mergeConfig(raw) {
  const src = raw && typeof raw === 'object' ? raw : {};
  const ui = { ...DEFAULT_CONFIG.ui, ...(src.ui || {}) };
  ui.theme = ui.theme === 'light' ? 'light' : 'dark';
  ui.displayMode = ui.displayMode === 'used' ? 'used' : 'remaining';
  ui.pinned = Boolean(ui.pinned);
  ui.compact = ui.compact !== false;
  ui.autoFit = ui.autoFit !== false;
  ui.showSecondarySections = Boolean(ui.showSecondarySections);
  ui.showAntigravityClaudeGpt = ui.showAntigravityClaudeGpt !== false;
  ui.providerTints = ui.providerTints !== false;
  ui.perfectRate = ui.perfectRate !== false;
  ui.subscriptionDue = ui.subscriptionDue !== false;
  ui.autoCheckUpdates = ui.autoCheckUpdates !== false;
  ui.alertThreshold = [10, 20, 30].includes(ui.alertThreshold) ? ui.alertThreshold : 0;
  ui.launchAtLogin = Boolean(ui.launchAtLogin);
  ui.opacity = Math.max(0.2, Math.min(1, Number(ui.opacity) || 0.96));
  ui.pollSeconds = Math.max(15, Math.min(600, Number(ui.pollSeconds) || 45));
  ui.providerOrder = Array.isArray(ui.providerOrder)
    ? ui.providerOrder.filter((x) => typeof x === 'string' && x.trim().length > 0)
    : [];
  const rawAcctOrder = (ui.accountOrder && typeof ui.accountOrder === 'object') ? ui.accountOrder : {};
  const cleanAcctOrder = {};
  for (const [k, arr] of Object.entries(rawAcctOrder)) {
    if (Array.isArray(arr)) {
      cleanAcctOrder[k] = arr.filter((x) => typeof x === 'string' && x.trim().length > 0);
    }
  }
  ui.accountOrder = cleanAcctOrder;
  const rawAcctLayout = (ui.accountLayout && typeof ui.accountLayout === 'object') ? ui.accountLayout : {};
  const cleanAcctLayout = {};
  for (const [k, v] of Object.entries(rawAcctLayout)) {
    if (v === 'grid' || v === 'stack') cleanAcctLayout[k] = v;
  }
  ui.accountLayout = cleanAcctLayout;

  const providers = {};
  for (const [k, def] of Object.entries(DEFAULT_CONFIG.providers)) {
    const incoming = (src.providers && src.providers[k]) || {};
    const merged = { ...def, ...incoming };
    merged.tint = Object.prototype.hasOwnProperty.call(incoming, 'tint')
      ? sanitizeHexColor(incoming.tint, def.tint)
      : def.tint;
    merged.subscription = Object.prototype.hasOwnProperty.call(incoming, 'subscription')
      ? sanitizeSubscriptionConfig(incoming.subscription)
      : null;
    providers[k] = merged;
  }

  const rawAcp = (src.acp && typeof src.acp === 'object') ? src.acp : {};
  const enabledAgents = {};
  if (rawAcp.enabledAgents && typeof rawAcp.enabledAgents === 'object') {
    for (const [k, v] of Object.entries(rawAcp.enabledAgents)) {
      enabledAgents[k] = Boolean(v);
    }
  }
  const tints = {};
  if (rawAcp.tints && typeof rawAcp.tints === 'object') {
    for (const [k, v] of Object.entries(rawAcp.tints)) {
      tints[k] = sanitizeHexColor(v, '');
    }
  }

  const accountSubscriptions = {};
  if (src.accountSubscriptions && typeof src.accountSubscriptions === 'object') {
    for (const [k, v] of Object.entries(src.accountSubscriptions)) {
      const cleaned = sanitizeSubscriptionConfig(v);
      if (cleaned) accountSubscriptions[k] = cleaned;
    }
  }

  return { ui, providers, acp: { enabledAgents, tints }, accountSubscriptions };
}

function loadConfig(filePath = CONFIG_PATH) {
  return mergeConfig(readJsonSafe(filePath));
}

function saveConfig(cfg, filePath = CONFIG_PATH) {
  const merged = mergeConfig(cfg);
  writeJsonSafe(filePath, merged, 0o600);
  return merged;
}

function updateConfig(patch, filePath = CONFIG_PATH) {
  const current = loadConfig(filePath);
  const next = {
    ui: {
      ...current.ui,
      ...(patch.ui || {}),
      accountOrder: {
        ...(current.ui.accountOrder || {}),
        ...(patch.ui?.accountOrder || {})
      },
      accountLayout: {
        ...(current.ui.accountLayout || {}),
        ...(patch.ui?.accountLayout || {})
      }
    },
    providers: { ...current.providers },
    acp: {
      enabledAgents: { ...current.acp.enabledAgents, ...(patch.acp?.enabledAgents || {}) },
      tints: { ...current.acp.tints, ...(patch.acp?.tints || {}) }
    },
    accountSubscriptions: { ...(current.accountSubscriptions || {}) }
  };
  if (patch.accountSubscriptions && typeof patch.accountSubscriptions === 'object') {
    for (const [k, v] of Object.entries(patch.accountSubscriptions)) {
      if (v === null) {
        delete next.accountSubscriptions[k];
      } else {
        next.accountSubscriptions[k] = v;
      }
    }
  }
  if (patch.providers) {
    for (const [k, v] of Object.entries(patch.providers)) {
      next.providers[k] = { ...(next.providers[k] || {}), ...v };
    }
  }
  return saveConfig(next, filePath);
}

module.exports = {
  APP_CONFIG_DIR,
  CONFIG_PATH,
  CACHE_DIR,
  DEFAULT_TINTS,
  DEFAULT_CONFIG,
  loadConfig,
  saveConfig,
  updateConfig,
  mergeConfig
};
