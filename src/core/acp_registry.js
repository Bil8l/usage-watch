/**
 * ACP (Agent Client Protocol) Registry, Logo Fetcher & Local Agent/CLI Discovery
 *
 * References pingdotgg/t3code's `packages/provider-acp-registry/src/server/AcpRegistrySupport.ts`
 * and `probe.ts`:
 * - Strict bounded schema & HTTPS-only URL validation on registry entries.
 * - Preserves official `icon` SVG URLs from `registry.json` and auto-fetches/caches
 *   sanitized monochrome SVG logos for built-in and newly discovered agents.
 * - Scans local binaries/home dirs and supports live ACP JSON-RPC 2.0 `initialize`
 *   capability probing over stdio.
 */

const fs = require('fs');
const os = require('os');
const path = require('path');
const { execFileSync } = require('child_process');
const { CACHE_DIR } = require('./config');
const { readJsonSafe, writeJsonSafe, httpJsonRequest } = require('./utils');
const { IconCache, isSafeHttpsUrl, BUILTIN_TO_ACP_ID } = require('./icon_cache');
const { probeAcpAgent } = require('./acp_probe');

const ACP_REGISTRY_HOST = 'cdn.agentclientprotocol.com';
const ACP_REGISTRY_PATH = '/registry/v1/latest/registry.json';
const REGISTRY_CACHE_TTL_MS = 6 * 60 * 60 * 1000;
const BOUNDED_ID_RE = /^[a-z0-9][a-z0-9._-]{0,127}$/u;

const BUILTIN_ACP_MAP = {
  'antigravity-acp': 'antigravity',
  'claude-acp': 'claude',
  'codex-acp': 'codex',
  'github-copilot-cli': 'copilot',
  'cursor': 'cursor'
};

const AGENT_HINTS = {
  'antigravity-acp': { bins: ['antigravity', 'agy'], dirs: ['.gemini/antigravity/daemon'] },
  'claude-acp': { bins: ['claude'], dirs: ['.claude'] },
  'codex-acp': { bins: ['codex'], dirs: ['.codex'] },
  'github-copilot-cli': { bins: ['copilot', 'github-copilot-cli'], dirs: ['.config/github-copilot'] },
  'cursor': { bins: ['cursor', 'cursor-agent'], dirs: ['.cursor'] },
  'opencode': { bins: ['opencode'], dirs: ['.config/opencode', '.local/share/opencode'] },
  'opencode-v2': { bins: ['opencode-v2'], dirs: [] },
  'gemini': { bins: ['gemini'], dirs: ['.gemini/settings.json'] },
  'cline': { bins: ['cline'], dirs: ['.cline'] },
  'goose': { bins: ['goose'], dirs: ['.config/goose'] },
  'kiro': { bins: ['kiro', 'kiro-cli'], dirs: ['.kiro'] },
  'kimi-code': { bins: ['kimi'], dirs: ['.kimi'] },
  'qwen-code': { bins: ['qwen'], dirs: ['.qwen'] },
  'mistral-vibe': { bins: ['vibe'], dirs: ['.vibe'] },
  'amp-acp': { bins: ['amp'], dirs: ['.config/amp'] },
  'auggie': { bins: ['auggie'], dirs: ['.augment'] },
  'factory-droid': { bins: ['droid'], dirs: ['.factory'] },
  'kilo': { bins: ['kilo', 'kilocode'], dirs: ['.kilocode'] },
  'pi-acp': { bins: ['pi'], dirs: ['.pi'] },
  'junie': { bins: ['junie'], dirs: ['.junie'] },
  'qoder': { bins: ['qoder'], dirs: ['.qoder'] }
};

function validateAgentEntry(raw) {
  if (!raw || typeof raw !== 'object') return null;
  const id = typeof raw.id === 'string' ? raw.id.trim() : '';
  if (!BOUNDED_ID_RE.test(id)) return null;
  const name = typeof raw.name === 'string' && raw.name.trim() ? raw.name.trim().slice(0, 160) : id;
  const version = typeof raw.version === 'string' ? raw.version.trim().slice(0, 128) : '';
  const description = typeof raw.description === 'string' ? raw.description.trim().slice(0, 512) : '';
  const repository = isSafeHttpsUrl(raw.repository) ? raw.repository : '';
  const website = isSafeHttpsUrl(raw.website) ? raw.website : '';
  const icon = isSafeHttpsUrl(raw.icon) ? raw.icon : '';
  return {
    id,
    name,
    version,
    description,
    repository,
    website,
    icon,
    distribution: (raw.distribution && typeof raw.distribution === 'object') ? raw.distribution : {}
  };
}

function getSearchDirs() {
  const home = os.homedir();
  const pathDirs = (process.env.PATH || '').split(path.delimiter).filter(Boolean);
  const extras = process.platform === 'win32'
    ? [
        path.join(home, '.local', 'bin'),
        path.join(process.env.APPDATA || path.join(home, 'AppData', 'Roaming'), 'npm'),
        path.join(process.env.LOCALAPPDATA || path.join(home, 'AppData', 'Local'), 'Programs', 'OpenAI', 'Codex', 'bin'),
        path.join(home, '.cargo', 'bin'),
        path.join(home, '.bun', 'bin')
      ]
    : [
        path.join(home, '.local', 'bin'),
        '/usr/local/bin',
        '/opt/homebrew/bin',
        path.join(home, '.cargo', 'bin'),
        path.join(home, '.bun', 'bin')
      ];
  return Array.from(new Set([...pathDirs, ...extras])).filter((d) => {
    try { return fs.existsSync(d); } catch { return false; }
  });
}

function findExecutableInDirs(binName, dirs) {
  if (!binName) return null;
  const exts = process.platform === 'win32' ? ['.exe', '.cmd', '.bat', ''] : [''];
  for (const dir of dirs) {
    for (const ext of exts) {
      const candidate = path.join(dir, binName + ext);
      try {
        if (fs.existsSync(candidate) && fs.statSync(candidate).isFile()) return candidate;
      } catch {}
    }
  }
  return null;
}

function deriveBinaryNames(agent) {
  const names = new Set();
  const hint = AGENT_HINTS[agent.id];
  if (hint && Array.isArray(hint.bins)) hint.bins.forEach((b) => names.add(b));

  const binDist = agent.distribution?.binary;
  if (binDist && typeof binDist === 'object') {
    for (const entry of Object.values(binDist)) {
      if (entry && typeof entry.cmd === 'string') {
        const base = path.basename(entry.cmd).replace(/\.(exe|cmd|bat)$/i, '');
        if (base && base.length >= 2) names.add(base);
      }
    }
  }
  const npxPkg = agent.distribution?.npx?.package;
  if (typeof npxPkg === 'string') {
    const clean = npxPkg.replace(/^@[^/]+\//, '').replace(/@[^@]+$/, '');
    if (clean && clean.length >= 2) names.add(clean);
  }
  const baseId = (agent.id || '').replace(/-acp$/i, '');
  if (baseId && baseId.length >= 2) names.add(baseId);
  return Array.from(names);
}

function checkHomeHints(agentId) {
  const hint = AGENT_HINTS[agentId];
  if (!hint || !Array.isArray(hint.dirs)) return null;
  const home = os.homedir();
  for (const rel of hint.dirs) {
    const full = path.join(home, rel);
    try { if (fs.existsSync(full)) return full; } catch {}
  }
  return null;
}

function readLocalModelHint(agentId) {
  const home = os.homedir();
  if (agentId === 'opencode') {
    const cfg = readJsonSafe(path.join(home, '.config', 'opencode', 'opencode.json'))
      || readJsonSafe(path.join(home, '.config', 'opencode', 'config.json'));
    if (cfg && typeof cfg.model === 'string') return cfg.model;
  }
  if (agentId === 'gemini') {
    const cfg = readJsonSafe(path.join(home, '.gemini', 'settings.json'));
    if (cfg && typeof cfg.model === 'string') return cfg.model;
  }
  if (agentId === 'goose') {
    const p = path.join(home, '.config', 'goose', 'config.yaml');
    try {
      if (fs.existsSync(p)) {
        const m = fs.readFileSync(p, 'utf8').match(/GOOSE_MODEL:\s*([^\r\n]+)/);
        if (m) return m[1].trim();
      }
    } catch {}
  }
  return '';
}

function tryReadCliVersion(exePath) {
  if (!exePath) return '';
  try {
    const isBatch = process.platform === 'win32' && /\.(cmd|bat)$/i.test(exePath);
    const out = execFileSync(exePath, ['--version'], {
      timeout: 1800,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'ignore'],
      shell: isBatch,
      windowsHide: true
    }).trim();
    const m = out.match(/\d+\.\d+\.\d+(?:-[a-z0-9.]+)?/i);
    return m ? m[0] : '';
  } catch {
    return '';
  }
}

class AcpRegistry {
  constructor(opts = {}) {
    this.cacheDir = opts.cacheDir || CACHE_DIR;
    this.registryCachePath = path.join(this.cacheDir, 'acp_registry.json');
    this.discoveryCachePath = path.join(this.cacheDir, 'acp_discovered.json');
    this.iconCache = opts.iconCache || new IconCache(this.cacheDir);
  }

  async fetchRegistry(force = false) {
    const now = Date.now();
    if (!force) {
      const cached = readJsonSafe(this.registryCachePath);
      const hasIcons = Array.isArray(cached?.agents) && cached.agents.some((a) => Boolean(a.icon));
      if (cached && hasIcons && cached.fetchedAt && (now - cached.fetchedAt) < REGISTRY_CACHE_TTL_MS) {
        return { ...cached, fromCache: true };
      }
    }

    const res = await httpJsonRequest({
      protocol: 'https:',
      hostname: ACP_REGISTRY_HOST,
      path: ACP_REGISTRY_PATH,
      method: 'GET',
      headers: {
        'Accept': 'application/json',
        'User-Agent': 'UsageWatch/1.0'
      },
      timeout: 6000
    });

    if (res.ok && res.json && Array.isArray(res.json.agents)) {
      const agents = res.json.agents.map(validateAgentEntry).filter(Boolean);
      const payload = {
        fetchedAt: now,
        version: res.json.version || '1.0.0',
        agents
      };
      writeJsonSafe(this.registryCachePath, payload);
      return { ...payload, fromCache: false };
    }

    const fallback = readJsonSafe(this.registryCachePath);
    if (fallback && Array.isArray(fallback.agents)) {
      return { ...fallback, fromCache: true };
    }

    return { fetchedAt: now, version: 'offline', agents: [], fromCache: true };
  }

  getCachedDiscovery() {
    return readJsonSafe(this.discoveryCachePath);
  }

  async prefetchIcons(agents) {
    const byId = new Map(agents.map((a) => [a.id, a]));
    const targets = new Map();

    // Always prefetch official logos for our 5 built-in providers
    for (const acpId of Object.values(BUILTIN_TO_ACP_ID)) {
      const a = byId.get(acpId);
      if (a?.icon) targets.set(acpId, a.icon);
    }
    // And for any detected agents passed in
    for (const a of agents) {
      if (a.icon && a._detected) targets.set(a.id, a.icon);
    }

    await Promise.allSettled(
      Array.from(targets.entries()).map(([id, url]) => this.iconCache.ensureIcon(id, url))
    );
  }

  async discover(opts = {}) {
    const forceRegistry = opts.force === true;
    const reg = await this.fetchRegistry(forceRegistry);
    const prevDisc = this.getCachedDiscovery();
    const prevById = new Map((prevDisc?.detected || []).map((d) => [d.id, d]));

    const searchDirs = getSearchDirs();
    const detected = [];
    const iconFetchList = [];

    for (const agent of reg.agents) {
      const binNames = deriveBinaryNames(agent);
      let foundBin = null;
      for (const b of binNames) {
        foundBin = findExecutableInDirs(b, searchDirs);
        if (foundBin) break;
      }
      const foundDir = checkHomeHints(agent.id);
      if (!foundBin && !foundDir) continue;
      if (agent.id === 'opencode-v2' && detected.some((d) => d.id === 'opencode')) continue;

      const builtinId = BUILTIN_ACP_MAP[agent.id] || null;
      const localModel = readLocalModelHint(agent.id);
      const localVersion = (!builtinId && foundBin) ? tryReadCliVersion(foundBin) : '';
      const prev = prevById.get(agent.id);

      const entry = {
        id: agent.id,
        name: agent.name,
        registryVersion: agent.version || '',
        localVersion,
        builtinProviderId: builtinId,
        executablePath: foundBin || null,
        configPath: foundDir || null,
        localModel,
        iconUrl: agent.icon || '',
        description: agent.description || '',
        probe: prev?.probe || null
      };
      detected.push(entry);
      if (agent.icon) iconFetchList.push({ ...agent, _detected: true });
    }

    // Fetch official SVG icons in parallel for all built-in + newly discovered agents
    await this.prefetchIcons([...reg.agents, ...iconFetchList]);

    const result = {
      discoveredAt: Date.now(),
      registryCount: reg.agents.length,
      registryVersion: reg.version,
      detected
    };
    writeJsonSafe(this.discoveryCachePath, result);
    return result;
  }

  /**
   * Runs a real ACP JSON-RPC 2.0 `initialize` handshake against an installed CLI agent
   * (modeled after t3code's probe.ts) and persists its negotiated capabilities.
   */
  async probeAgent(agentId) {
    const disc = this.getCachedDiscovery();
    if (!disc || !Array.isArray(disc.detected)) {
      return { ok: false, reason: 'not_discovered' };
    }
    const idx = disc.detected.findIndex((d) => d.id === agentId);
    if (idx === -1) return { ok: false, reason: 'agent_not_found' };

    const reg = await this.fetchRegistry(false);
    const regAgent = reg.agents.find((a) => a.id === agentId) || { id: agentId, name: disc.detected[idx].name };
    const probeRes = await probeAcpAgent(disc.detected[idx].executablePath, regAgent);

    disc.detected[idx].probe = {
      probedAt: Date.now(),
      ...probeRes
    };
    if (probeRes.ok && probeRes.agentVersion) {
      disc.detected[idx].localVersion = probeRes.agentVersion;
    }
    writeJsonSafe(this.discoveryCachePath, disc);
    return { ok: probeRes.ok, probe: disc.detected[idx].probe, discovery: disc };
  }

  buildDiscoveredProviderCards(cfg) {
    const disc = this.getCachedDiscovery();
    if (!disc || !Array.isArray(disc.detected)) return [];
    const enabledMap = cfg.acp?.enabledAgents || {};
    const now = Date.now();
    const cards = [];

    for (const agent of disc.detected) {
      if (agent.builtinProviderId) continue;
      if (enabledMap[agent.id] !== true) continue;

      const stillInstalled = Boolean(
        (agent.executablePath && fs.existsSync(agent.executablePath)) ||
        (agent.configPath && fs.existsSync(agent.configPath))
      );

      const ver = agent.localVersion || agent.registryVersion;
      const detailParts = [];
      if (agent.localModel) detailParts.push(`Model: ${agent.localModel}`);
      if (agent.probe?.ok) {
        const capsCount = Array.isArray(agent.probe.capabilities) ? agent.probe.capabilities.length : 0;
        detailParts.push(`ACP v${agent.probe.protocolVersion || 1}${capsCount ? ` · ${capsCount} caps` : ''}`);
      }
      if (ver) detailParts.push(`v${ver}`);
      if (detailParts.length === 0) detailParts.push('Installed locally');

      const cardId = `acp:${agent.id}`;
      cards.push({
        id: cardId,
        name: agent.name,
        plan: agent.probe?.ok ? 'ACP Server' : 'ACP CLI',
        iconSvg: this.iconCache.getProviderIconSvg(cardId),
        status: stillInstalled ? 'live' : 'error',
        statusDetail: stillInstalled ? '' : 'Binary not found',
        fetchedAt: now,
        source: 'acp_registry',
        sections: [
          {
            id: `${agent.id}-status`,
            label: null,
            buckets: [
              {
                id: `${agent.id}-installed`,
                label: agent.localModel ? 'Active Model' : 'ACP Harness',
                remainingPct: null,
                usedPct: null,
                unlimited: false,
                resetAt: null,
                detail: detailParts.join(' · '),
                blockedBy: null
              }
            ]
          }
        ]
      });
    }

    return cards;
  }
}

module.exports = {
  AcpRegistry,
  BUILTIN_ACP_MAP,
  ACP_REGISTRY_HOST,
  ACP_REGISTRY_PATH,
  deriveBinaryNames,
  validateAgentEntry
};
