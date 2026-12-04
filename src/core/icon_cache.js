/**
 * Safe SVG Icon Fetcher & Local Disk Cache
 *
 * Fetches official monochrome 16x16 SVG icons from the ACP Registry CDN
 * (or validated HTTPS icon URLs), strips any unsafe tags/attributes,
 * normalizes sizing/currentColor, and caches locally so newly discovered
 * CLIs and providers automatically get crisp minimal logos.
 */

const fs = require('fs');
const path = require('path');
const https = require('https');
const { CACHE_DIR } = require('./config');

const MAX_SVG_BYTES = 64 * 1024;
const ALLOWED_ICON_ID = /^[a-z0-9][a-z0-9._-]{0,80}$/i;

// Built-in minimal monochrome fallback SVGs (used before registry sync or when offline)
const FALLBACK_ICONS = {
  antigravity: '<svg viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg"><path d="M8 1.8L13.4 13.6L8 10.6L2.6 13.6L8 1.8Z" stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/></svg>',
  claude: '<svg viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg"><path d="M8 1.6V14.4M1.6 8H14.4M3.5 3.5L12.5 12.5M12.5 3.5L3.5 12.5" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/></svg>',
  codex: '<svg viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg"><circle cx="8" cy="8" r="5.6" stroke="currentColor" stroke-width="1.35"/><path d="M6.2 5.6L4.2 8L6.2 10.4M9.8 5.6L11.8 8L9.8 10.4" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/></svg>',
  copilot: '<svg viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg"><rect x="2.2" y="4.2" width="11.6" height="7.6" rx="3" stroke="currentColor" stroke-width="1.35"/><circle cx="6" cy="8" r="1.1" fill="currentColor"/><circle cx="10" cy="8" r="1.1" fill="currentColor"/></svg>',
  cursor: '<svg viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg"><path d="M3 2.2L13.2 7.5L8.4 9L6.8 13.8L3 2.2Z" stroke="currentColor" stroke-width="1.35" stroke-linejoin="round"/></svg>',
  capy: '<svg viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg"><rect x="2.2" y="4.6" width="11.6" height="8" rx="3.4" stroke="currentColor" stroke-width="1.35"/><path d="M4.6 4.9V3.2M11.4 4.9V3.2" stroke="currentColor" stroke-width="1.35" stroke-linecap="round"/><circle cx="5.9" cy="8" r="0.9" fill="currentColor"/><circle cx="10.1" cy="8" r="0.9" fill="currentColor"/></svg>',
  default: '<svg viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg"><rect x="2.2" y="2.8" width="11.6" height="10.4" rx="2" stroke="currentColor" stroke-width="1.35"/><path d="M5 6.4L7.2 8.2L5 10M8.5 10H11" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/></svg>'
};

const BUILTIN_TO_ACP_ID = {
  antigravity: 'antigravity-acp',
  claude: 'claude-acp',
  codex: 'codex-acp',
  copilot: 'github-copilot-cli',
  cursor: 'cursor'
};

function isSafeHttpsUrl(raw) {
  if (typeof raw !== 'string' || raw.length > 1024) return false;
  try {
    const u = new URL(raw);
    return u.protocol === 'https:' && !u.username && !u.password;
  } catch {
    return false;
  }
}

function sanitizeSvg(rawSvg) {
  if (typeof rawSvg !== 'string') return null;
  let s = rawSvg.trim();
  if (!s || s.length > MAX_SVG_BYTES) return null;

  const start = s.search(/<svg[\s>]/i);
  const end = s.toLowerCase().lastIndexOf('</svg>');
  if (start === -1 || end === -1 || end <= start) return null;
  s = s.slice(start, end + 6);

  // Strip dangerous tags, event handlers, javascript: URIs, and external links
  s = s
    .replace(/<script[\s\S]*?<\/script>/gi, '')
    .replace(/<foreignObject[\s\S]*?<\/foreignObject>/gi, '')
    .replace(/<iframe[\s\S]*?<\/iframe>/gi, '')
    .replace(/<style[\s\S]*?<\/style>/gi, '')
    .replace(/\son[a-z]+\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+)/gi, '')
    .replace(/(?:xlink:)?href\s*=\s*(?:"[^"]*"|'[^']*')/gi, '')
    .replace(/javascript:/gi, '');

  // Normalize root <svg> width/height so CSS controls crisp 13x13 sizing
  s = s.replace(/<svg\b([^>]*)>/i, (_m, attrs) => {
    const cleaned = attrs
      .replace(/\s(?:width|height|class|style)\s*=\s*(?:"[^"]*"|'[^']*')/gi, '');
    return `<svg${cleaned} aria-hidden="true">`;
  });

  // Replace hard black/white fills/strokes with currentColor so monochrome icons adapt to Dark & Light themes
  s = s
    .replace(/(fill|stroke)\s*=\s*"(?:#000(?:000)?|#fff(?:fff)?|black|white)"/gi, '$1="currentColor"')
    .replace(/(fill|stroke)\s*=\s*'(?:#000(?:000)?|#fff(?:fff)?|black|white)'/gi, "$1='currentColor'");

  return s;
}

function fetchTextHttps(urlStr, redirects = 2) {
  return new Promise((resolve) => {
    if (!isSafeHttpsUrl(urlStr)) {
      resolve(null);
      return;
    }
    const req = https.get(urlStr, {
      timeout: 5000,
      headers: { 'User-Agent': 'UsageWatch/1.0', 'Accept': 'image/svg+xml,text/plain,*/*' }
    }, (res) => {
      if (res.statusCode >= 300 && res.statusCode < 400 && res.headers.location && redirects > 0) {
        res.resume();
        const nextUrl = new URL(res.headers.location, urlStr).href;
        resolve(fetchTextHttps(nextUrl, redirects - 1));
        return;
      }
      if (res.statusCode !== 200) {
        res.resume();
        resolve(null);
        return;
      }
      let data = '';
      let size = 0;
      res.on('data', (chunk) => {
        size += chunk.length;
        if (size > MAX_SVG_BYTES) {
          req.destroy();
          resolve(null);
          return;
        }
        data += chunk.toString('utf8');
      });
      res.on('end', () => resolve(data));
    });
    req.on('error', () => resolve(null));
    req.on('timeout', () => { req.destroy(); resolve(null); });
  });
}

class IconCache {
  constructor(cacheDir = CACHE_DIR) {
    this.iconsDir = path.join(cacheDir, 'icons');
    this.mem = new Map();
  }

  iconFilePath(iconId) {
    if (!ALLOWED_ICON_ID.test(iconId)) return null;
    return path.join(this.iconsDir, `${iconId}.svg`);
  }

  readCached(iconId) {
    if (this.mem.has(iconId)) return this.mem.get(iconId);
    const fp = this.iconFilePath(iconId);
    if (!fp) return null;
    try {
      if (fs.existsSync(fp)) {
        const svg = fs.readFileSync(fp, 'utf8');
        if (svg && svg.startsWith('<svg')) {
          this.mem.set(iconId, svg);
          return svg;
        }
      }
    } catch {}
    return null;
  }

  async ensureIcon(iconId, url) {
    const existing = this.readCached(iconId);
    if (existing) return existing;
    if (!url || !isSafeHttpsUrl(url)) return null;

    const raw = await fetchTextHttps(url);
    const clean = sanitizeSvg(raw);
    if (!clean) return null;

    const fp = this.iconFilePath(iconId);
    if (fp) {
      try {
        fs.mkdirSync(this.iconsDir, { recursive: true });
        fs.writeFileSync(fp, clean, 'utf8');
      } catch {}
    }
    this.mem.set(iconId, clean);
    return clean;
  }

  /**
   * Returns the best available safe SVG string for a provider ID (`antigravity`, `claude`,
   * `codex`, `copilot`, `cursor`, or `acp:<agentId>`).
   */
  getProviderIconSvg(providerId) {
    if (!providerId) return FALLBACK_ICONS.default;
    if (providerId.startsWith('acp:')) {
      const acpId = providerId.slice(4);
      return this.readCached(acpId) || FALLBACK_ICONS.default;
    }
    const mappedAcp = BUILTIN_TO_ACP_ID[providerId];
    if (mappedAcp) {
      const fetched = this.readCached(mappedAcp);
      if (fetched) return fetched;
    }
    return this.readCached(providerId) || FALLBACK_ICONS[providerId] || FALLBACK_ICONS.default;
  }
}

module.exports = {
  IconCache,
  sanitizeSvg,
  isSafeHttpsUrl,
  FALLBACK_ICONS,
  BUILTIN_TO_ACP_ID
};
