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
  cursor: '#38BDF8',
  capy: '#F59E0B'
};

const DEFAULT_CONFIG = {
  ui: {
    pinned: true,
    theme: 'dark',            // 'dark' | 'light'
    displayMode: 'remaining', // 'remaining' | 'used'
    compact: false,
    autoFit: true,
    providerTints: true,
    perfectRate: true,
    autoCheckUpdates: true,
    opacity: 0.96,
    pollSeconds: 45,
    launchAtLogin: false,
    bounds: null              // { x, y, width, height }
  },
  providers: {
    antigravity: { enabled: true, tint: DEFAULT_TINTS.antigravity },
    claude: { enabled: true, tint: DEFAULT_TINTS.claude },
    codex: { enabled: true, tint: DEFAULT_TINTS.codex },
    copilot: { enabled: true, tint: DEFAULT_TINTS.copilot },
    cursor: { enabled: true, tint: DEFAULT_TINTS.cursor },
    capy: { enabled: true, token: '', tint: DEFAULT_TINTS.capy }
  },
  acp: {
    enabledAgents: {}, // { [acpAgentId]: boolean }
    tints: {}          // { [acpAgentId]: '#RRGGBB' | '' }
  }
};

function sanitizeHexColor(val, fallback = '') {
  if (val === '') return '';
  if (typeof val === 'string' && /^#[0-9a-fA-F]{6}$/.test(val.trim())) {
    return val.trim().toUpperCase();
  }
  return fallback;
}

function mergeConfig(raw) {
  const src = raw && typeof raw === 'object' ? raw : {};
  const ui = { ...DEFAULT_CONFIG.ui, ...(src.ui || {}) };
  ui.theme = ui.theme === 'light' ? 'light' : 'dark';
  ui.displayMode = ui.displayMode === 'used' ? 'used' : 'remaining';
  ui.pinned = Boolean(ui.pinned);
  ui.compact = Boolean(ui.compact);
  ui.autoFit = ui.autoFit !== false;
  ui.providerTints = ui.providerTints !== false;
  ui.perfectRate = ui.perfectRate !== false;
  ui.autoCheckUpdates = ui.autoCheckUpdates !== false;
  ui.launchAtLogin = Boolean(ui.launchAtLogin);
  ui.opacity = Math.max(0.65, Math.min(1, Number(ui.opacity) || 0.96));
  ui.pollSeconds = Math.max(15, Math.min(600, Number(ui.pollSeconds) || 45));

  const providers = {};
  for (const [k, def] of Object.entries(DEFAULT_CONFIG.providers)) {
    const incoming = (src.providers && src.providers[k]) || {};
    const merged = { ...def, ...incoming };
    merged.tint = Object.prototype.hasOwnProperty.call(incoming, 'tint')
      ? sanitizeHexColor(incoming.tint, def.tint)
      : def.tint;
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

  return { ui, providers, acp: { enabledAgents, tints } };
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
    ui: { ...current.ui, ...(patch.ui || {}) },
    providers: { ...current.providers },
    acp: {
      enabledAgents: { ...current.acp.enabledAgents, ...(patch.acp?.enabledAgents || {}) },
      tints: { ...current.acp.tints, ...(patch.acp?.tints || {}) }
    }
  };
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
