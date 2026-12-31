/* Usage Watch — Dial-to-11 Pixel-Art Mascot Engine
 * 5 Distinct Characters: Pip (Meter Sprite), Spark (Quota Cat), Bloop (Jelly Slime),
 *                        Tick (CRT Watch-Bot), Swoop (Flying Owl)
 * 5 Palettes: Chameleon (auto-matches active provider card!), Mint, Sunset, Gold, Retro
 * Strict Exclusion-Zone Solver: Never parks over timers, percentages, handles, or toolbar icons.
 * Parkour & Toybox: Wall-climb/slide, Wall-jump zig-zag, Ceiling hang/shimmy, Cyan->Amber portals,
 *                   Speed dash afterimages, S-curve owl flight, Flick-toss wall ricochets,
 *                   Working-bar pumping frenzy, Fire extinguisher, Paused-timer campfire,
 *                   Rocket fireworks, Parachute refill drop, Triple-click Chaos Party,
 *                   Right-click Treat drop, Shift+Right-click Character cycle, Alt+Right-click Palette cycle.
 * Zero external assets, CSP-safe ('self'), WebView2 --disable-gpu friendly, 0% CPU when hidden.
 */
(function () {
  'use strict';

  const GRID = 20;
  const EDGE_INSET = 6;
  const REFILL_PARTY_MS = 3800;
  const EXTRA_RESET_BURST_MS = 5200;
  const ALERT_BURST_MS = 4000;
  const POKE_DURATION_MS = 1400;
  const FLIP_DURATION_MS = 600;
  const CHAOS_DURATION_MS = 4600;
  const PING_DURATION_MS = 1600;
  const SPARK_POOL_SIZE = 20;
  const GHOST_POOL_SIZE = 3;
  const CRITTER_POOL_SIZE = 6;
  const ZZZ_POOL_SIZE = 4;
  const LAYOUT_CACHE_MS = 240;

  const CHARACTER_ORDER = ['pip', 'spark', 'bloop', 'tick', 'swoop'];
  const PALETTE_ORDER = ['chameleon', 'mint', 'sunset', 'gold', 'retro'];
  const ENERGY_ORDER = ['chill', 'lively', 'chaos'];

  const ENERGY_CFG = {
    chill:  { rafMs: 45, idleMul: 4.0, maxGhosts: 0, portals: false, parkourBonus: 0.15, allowZigZag: false, sleepMs: 18000 },
    lively: { rafMs: 42, idleMul: 2.6, maxGhosts: 1, portals: true,  parkourBonus: 0.32, allowZigZag: false, sleepMs: 28000 },
    chaos:  { rafMs: 33, idleMul: 0.9, maxGhosts: 3, portals: true,  parkourBonus: 1.25, allowZigZag: true,  sleepMs: 65000 },
  };

  const CHAR_TRAITS = {
    pip:   { name: 'Pip',   crouchMs: 100, canFly: false, arcMul: 1.0,  shadow: [5, 10], quip: 'pip!',   hatX: 0,  hatY: 0,  face: { lx: 7,  rx: 12, ey: 9,  my: 11, clearL: 6, clearR: 13, fill: 'M', darkBg: false } },
    spark: { name: 'Spark', crouchMs: 85,  canFly: false, arcMul: 0.88, shadow: [4, 9],  quip: 'nya!',   hatX: -3, hatY: 0,  face: { lx: 4,  rx: 9,  ey: 8,  my: 10, clearL: 3, clearR: 11, fill: 'M', darkBg: false } },
    bloop: { name: 'Bloop', crouchMs: 120, canFly: false, arcMul: 1.15, shadow: [3, 14], quip: 'bloop!', hatX: 0,  hatY: 1,  face: { lx: 7,  rx: 12, ey: 10, my: 12, clearL: 6, clearR: 13, fill: 'M', darkBg: false } },
    tick:  { name: 'Tick',  crouchMs: 95,  canFly: false, arcMul: 0.96, shadow: [6, 8],  quip: 'tick!',  hatX: 0,  hatY: -1, face: { lx: 7,  rx: 12, ey: 9,  my: 11, clearL: 6, clearR: 13, fill: 'S', darkBg: true  } },
    swoop: { name: 'Swoop', crouchMs: 0,   canFly: true,  arcMul: 1.1,  shadow: [6, 8],  quip: 'hoo!',   hatX: 0,  hatY: -1, face: { lx: 7,  rx: 12, ey: 7,  my: 9,  clearL: 6, clearR: 13, fill: 'M', darkBg: false } },
  };

  // Signature Hype Modes: expressive words + pixel hats/props + mini-swarm animations
  const HYPE_MODES = {
    start_cooking: {
      id: 'start_cooking',
      label: 'Start cooking',
      tone: 'cook',
      hat: 'chef',
      face: 'sparkle',
      prop: 'pan',
      critter: null,
      critterCount: 0,
      sparks: ['#fb923c', '#fde047', '#ffffff'],
      sparkKind: 'rise',
      durMs: 3400,
    },
    cook: {
      id: 'cook',
      label: 'Cook',
      tone: 'cook',
      hat: 'chef',
      face: 'happy',
      prop: 'pan',
      critter: 'flamebit',
      critterCount: 2,
      sparks: ['#fb923c', '#fde047', '#ffffff'],
      sparkKind: 'rise',
      durMs: 3200,
    },
    megacook: {
      id: 'megacook',
      label: 'MegaCook',
      tone: 'mega',
      hat: 'megachef',
      face: 'fire',
      prop: 'megapan',
      critter: 'flamebit',
      critterCount: 4,
      sparks: ['#fde047', '#fb923c', '#ff6b8b', '#ffffff'],
      sparkKind: 'confetti',
      durMs: 4200,
      mega: true,
    },
    swarm: {
      id: 'swarm',
      label: 'Swarm it',
      tone: 'swarm',
      hat: 'visor',
      face: 'starry',
      prop: null,
      critter: 'drone',
      critterCount: 3,
      sparks: ['#7dd3fc', '#70ebc0', '#fde047'],
      sparkKind: 'spark',
      durMs: 3600,
    },
    zerg: {
      id: 'zerg',
      label: 'Zerg it',
      tone: 'zerg',
      hat: 'zerg',
      face: 'fierce',
      prop: null,
      critter: 'zergling',
      critterCount: 4,
      sparks: ['#e879f9', '#f472b6', '#fde047'],
      sparkKind: 'spark',
      durMs: 3600,
    },
    megaswarm: {
      id: 'megaswarm',
      label: 'Mega Swarm it',
      tone: 'mega',
      hat: 'commander',
      face: 'hyper',
      prop: null,
      critter: 'mixed',
      critterCount: 6,
      sparks: ['#7dd3fc', '#e879f9', '#fde047', '#70ebc0'],
      sparkKind: 'confetti',
      durMs: 4400,
      mega: true,
    },
  };

  const HYPE_START_POOL = ['start_cooking', 'cook', 'swarm', 'zerg'];
  const HYPE_MEGA_POOL = ['megacook', 'megaswarm'];
  const HYPE_ALL_POOL = ['start_cooking', 'cook', 'swarm', 'zerg', 'megacook', 'megaswarm'];

  // Strict exclusion selector: timers, percentages, paused countdowns, identities, controls & topbar chrome
  const EXCLUSION_SELECTOR = [
    '.bucket-reset',
    '.bucket-pct',
    '.bucket-label',
    '.bucket-detail',
    '.reset-summary',
    '.weekly-notice',
    '#reset-checker:not([hidden]) .reset-head',
    '#reset-checker:not([hidden]) .reset-row',
    '#reset-checker:not([hidden]) .reset-foot',
    '.account-handle',
    '.provider-name',
    '.provider-head-handle',
    '.provider-plan',
    '.account-count-badge',
    '.mini-identity',
    '.account-ping-btn',
    '.reset-ticket',
    '.account-head-sub',
    '.account-head-right',
    '.provider-head-right',
    '.secondary-toggle',
    '.sub-strip',
    '.ping-feedback',
    '.provider-free-note',
    '.provider-error-note',
    '.topbar-actions',
    '.brand-logo',
    '.app-title',
    '.sync-meta',
    '.release-pill:not([hidden])',
    '.update-banner:not([hidden])',
    '#account-prompt:not([hidden])',
    '.return-notice',
    '.switch-advice-banner',
    '.overflow-bar:not([hidden])',
    '.refill-footer .refill-gift.visible',
  ].join(',');

  // Built-in provider tints for Chameleon mode (matches AUTO_PROVIDERS in app.js)
  const PROVIDER_TINTS = {
    antigravity: '#60A5FA',
    codex: '#4ADE80',
    claude: '#E08B67',
    copilot: '#A78BFA',
    cursor: '#38BDF8',
  };

  // Pre-tuned Dark/Light overrides for the 5 built-in providers in Chameleon mode
  const CHAMELEON_PRESETS = {
    '#60A5FA': {
      dark:  { M: '#60a5fa', m: '#2563eb', H: '#bfdbfe', P: '#dbeafe', E: '#93c5fd', sparks: ['#60a5fa', '#bfdbfe', '#38bdf8', '#fde047'] },
      light: { M: '#2563eb', m: '#1d4ed8', H: '#93c5fd', P: '#dbeafe', E: '#0284c7', sparks: ['#2563eb', '#0284c7', '#60a5fa', '#d97706'] },
    },
    '#4ADE80': {
      dark:  { M: '#4ade80', m: '#16a34a', H: '#bbf7d0', P: '#dcfce7', E: '#86efac', sparks: ['#4ade80', '#bbf7d0', '#70ebc0', '#fde047'] },
      light: { M: '#16a34a', m: '#15803d', H: '#86efac', P: '#dcfce7', E: '#059669', sparks: ['#16a34a', '#059669', '#4ade80', '#d97706'] },
    },
    '#E08B67': {
      dark:  { M: '#e08b67', m: '#b45334', H: '#fed7aa', P: '#ffedd5', E: '#fbbf24', sparks: ['#e08b67', '#fed7aa', '#fbbf24', '#f472b6'] },
      light: { M: '#c25934', m: '#9a3412', H: '#fdba74', P: '#ffedd5', E: '#d97706', sparks: ['#c25934', '#d97706', '#e08b67', '#ea580c'] },
    },
    '#A78BFA': {
      dark:  { M: '#a78bfa', m: '#7c3aed', H: '#ddd6fe', P: '#ede9fe', E: '#c4b5fd', sparks: ['#a78bfa', '#ddd6fe', '#f472b6', '#7dd3fc'] },
      light: { M: '#7c3aed', m: '#5b21b6', H: '#c4b5fd', P: '#ede9fe', E: '#6d28d9', sparks: ['#7c3aed', '#6d28d9', '#a78bfa', '#db2777'] },
    },
    '#38BDF8': {
      dark:  { M: '#38bdf8', m: '#0284c7', H: '#bae6fd', P: '#e0f2fe', E: '#7dd3fc', sparks: ['#38bdf8', '#bae6fd', '#70ebc0', '#fde047'] },
      light: { M: '#0284c7', m: '#0369a1', H: '#7dd3fc', P: '#e0f2fe', E: '#0ea5e9', sparks: ['#0284c7', '#0ea5e9', '#38bdf8', '#d97706'] },
    },
  };

  // 5 Curated Base Palettes (Dark & Light)
  const BASE_PALETTES = {
    mint: {
      dark: {
        K: '#0a0d12', M: '#70ebc0', m: '#34b88d', H: '#c9ffed', P: '#e2fff5', E: '#7dd3fc',
        S: '#1c2431', W: '#ffffff', C: '#7dd3fc', A: '#f59e0b', G: '#6ee7b7', Y: '#fde047',
        R: '#ff828c', D: '#94a3b8', B: '#093b30', O: '#fb923c', T: '#92400e', Q: '#f472b6',
        shadow: 'rgba(0,0,0,0.42)', sparks: ['#70ebc0', '#7dd3fc', '#fde047', '#f59e0b', '#f472b6'], dust: ['#94a3b8', '#64748b'],
      },
      light: {
        K: '#16202e', M: '#16a37f', m: '#00775b', H: '#6ee7b7', P: '#d1fae5', E: '#0284c7',
        S: '#1f2937', W: '#ffffff', C: '#0284c7', A: '#d97706', G: '#059669', Y: '#ca8a04',
        R: '#bd273e', D: '#64748b', B: '#064e3b', O: '#ea580c', T: '#78350f', Q: '#db2777',
        shadow: 'rgba(20,33,54,0.18)', sparks: ['#00775b', '#0284c7', '#d97706', '#059669', '#db2777'], dust: ['#94a3b8', '#cbd5e1'],
      },
    },
    sunset: {
      dark: {
        K: '#120914', M: '#ff6b8b', m: '#c2336b', H: '#ffbe76', P: '#ffe4b5', E: '#ff9f43',
        S: '#241326', W: '#ffffff', C: '#ff9f43', A: '#fde047', G: '#e879f9', Y: '#fde047',
        R: '#ff5252', D: '#a78bfa', B: '#581c4f', O: '#fb923c', T: '#92400e', Q: '#e879f9',
        shadow: 'rgba(0,0,0,0.44)', sparks: ['#ff6b8b', '#ff9f43', '#e879f9', '#fde047'], dust: ['#c084fc', '#fb7185'],
      },
      light: {
        K: '#1e0b20', M: '#e11d64', m: '#9d174d', H: '#fda4af', P: '#fef3c7', E: '#ea580c',
        S: '#2e102f', W: '#ffffff', C: '#ea580c', A: '#d97706', G: '#a21caf', Y: '#d97706',
        R: '#dc2626', D: '#7e22ce', B: '#701a75', O: '#ea580c', T: '#78350f', Q: '#a21caf',
        shadow: 'rgba(30,11,32,0.18)', sparks: ['#e11d64', '#ea580c', '#a21caf', '#d97706'], dust: ['#f472b6', '#c084fc'],
      },
    },
    gold: {
      dark: {
        K: '#090b10', M: '#f4c44e', m: '#b88218', H: '#fff2b2', P: '#2b3140', E: '#fde047',
        S: '#14171f', W: '#ffffff', C: '#fde047', A: '#f59e0b', G: '#fef08a', Y: '#fff2b2',
        R: '#ff828c', D: '#94a3b8', B: '#422006', O: '#fb923c', T: '#92400e', Q: '#fde047',
        shadow: 'rgba(0,0,0,0.48)', sparks: ['#f4c44e', '#fff2b2', '#94a3b8', '#f59e0b'], dust: ['#cbd5e1', '#94a3b8'],
      },
      light: {
        K: '#14171f', M: '#d49617', m: '#9a6408', H: '#fde68a', P: '#29303d', E: '#b45309',
        S: '#1c212c', W: '#ffffff', C: '#b45309', A: '#d97706', G: '#ca8a04', Y: '#f59e0b',
        R: '#bd273e', D: '#64748b', B: '#422006', O: '#ea580c', T: '#78350f', Q: '#d97706',
        shadow: 'rgba(20,23,31,0.18)', sparks: ['#d49617', '#9a6408', '#f59e0b', '#1c212c'], dust: ['#94a3b8', '#cbd5e1'],
      },
    },
    retro: {
      dark: {
        K: '#07190f', M: '#8bac0f', m: '#306230', H: '#c4e84c', P: '#9bbc0f', E: '#d8f878',
        S: '#0f380f', W: '#e0f8d0', C: '#9bbc0f', A: '#c4e84c', G: '#8bac0f', Y: '#c4e84c',
        R: '#e06c58', D: '#306230', B: '#0f380f', O: '#c4e84c', T: '#306230', Q: '#d8f878',
        shadow: 'rgba(7,25,15,0.48)', sparks: ['#c4e84c', '#8bac0f', '#9bbc0f', '#d8f878'], dust: ['#306230', '#8bac0f'],
      },
      light: {
        K: '#0f380f', M: '#5a7a14', m: '#2c4f1d', H: '#9bbc0f', P: '#c4d88c', E: '#0f380f',
        S: '#1c3b14', W: '#e0f8d0', C: '#306230', A: '#5a7a14', G: '#2c4f1d', Y: '#306230',
        R: '#a83226', D: '#2c4f1d', B: '#0f380f', O: '#5a7a14', T: '#2c4f1d', Q: '#306230',
        shadow: 'rgba(15,56,15,0.2)', sparks: ['#306230', '#5a7a14', '#8bac0f', '#0f380f'], dust: ['#5a7a14', '#9bbc0f'],
      },
    },
  };

  function hexToHsl(hex) {
    const m = /^#([0-9a-f]{6})$/i.exec(hex || '');
    if (!m) return null;
    const n = parseInt(m[1], 16);
    const r = ((n >> 16) & 255) / 255;
    const g = ((n >> 8) & 255) / 255;
    const b = (n & 255) / 255;
    const max = Math.max(r, g, b), min = Math.min(r, g, b);
    const l = (max + min) / 2;
    let h = 0, s = 0;
    if (max !== min) {
      const d = max - min;
      s = l > 0.5 ? d / (2 - max - min) : d / (max + min);
      if (max === r) h = ((g - b) / d + (g < b ? 6 : 0)) * 60;
      else if (max === g) h = ((b - r) / d + 2) * 60;
      else h = ((r - g) / d + 4) * 60;
    }
    return { h: Math.round(h), s: Math.round(s * 100), l: Math.round(l * 100) };
  }

  let cachedDerivedPal = { key: '', pal: null };

  function resolvePalette(paletteId, theme, tintHex, discoTint) {
    const base = (BASE_PALETTES[paletteId] || BASE_PALETTES.mint)[theme] || BASE_PALETTES.mint.dark;
    const activeHex = discoTint || (paletteId === 'chameleon' ? tintHex : '');
    if (!activeHex) return base;

    const normHex = activeHex.trim().toUpperCase();
    const cacheKey = `${paletteId}|${theme}|${normHex}`;
    if (cachedDerivedPal.key === cacheKey && cachedDerivedPal.pal) return cachedDerivedPal.pal;

    let derived = null;
    if (CHAMELEON_PRESETS[normHex]) {
      derived = Object.assign({}, base, CHAMELEON_PRESETS[normHex][theme]);
    } else {
      const hsl = hexToHsl(normHex);
      if (hsl) {
        const { h, s, l } = hsl;
        if (theme === 'dark') {
          const ml = Math.max(58, Math.min(74, l));
          const ms = Math.max(58, s);
          derived = Object.assign({}, base, {
            M: `hsl(${h},${ms}%,${ml}%)`,
            m: `hsl(${(h + 6) % 360},${Math.min(95, ms + 6)}%,${Math.max(24, ml - 22)}%)`,
            H: `hsl(${(h + 354) % 360},${Math.max(35, ms - 12)}%,${Math.min(92, ml + 22)}%)`,
            P: `hsl(${h},42%,86%)`,
            E: `hsl(${(h + 10) % 360},92%,76%)`,
            sparks: [`hsl(${h},${ms}%,${ml}%)`, `hsl(${h},80%,85%)`, '#fde047', '#ffffff'],
          });
        } else {
          const ml = Math.max(36, Math.min(46, l));
          const ms = Math.max(62, Math.min(84, s));
          derived = Object.assign({}, base, {
            M: `hsl(${h},${ms}%,${ml}%)`,
            m: `hsl(${(h + 6) % 360},${Math.min(88, ms + 4)}%,${Math.max(20, ml - 14)}%)`,
            H: `hsl(${(h + 354) % 360},${Math.max(55, ms - 6)}%,${Math.min(82, ml + 26)}%)`,
            P: `hsl(${h},35%,92%)`,
            E: `hsl(${(h + 8) % 360},88%,42%)`,
            sparks: [`hsl(${h},${ms}%,${ml}%)`, `hsl(${h},70%,32%)`, '#d97706'],
          });
        }
      }
    }
    const result = derived || base;
    cachedDerivedPal = { key: cacheKey, pal: result };
    return result;
  }

  // =========================================================================
  // 5-Character 20x20 Pixel Sprite Roster (Shared Token Contract)
  // =========================================================================
  const PIP_SPRITES = {
    idle: [
      ['....................','....................','....................','.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK....','....KMHMMMMMMMMK....','....KMMKMMMMKMMK....','....KMMKMMMMKMMK....','....KMMMMMMMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................'],
      ['....................','....................','.......C............','.......C..A..G......','..........A..G......','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK....','....KMMKMMMMKMMK....','....KMMKMMMMKMMK....','....KMMMMMMMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................','....................'],
      ['....................','....................','..........A.........','.......C..A..G......','.......C.....G......','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK....','....KMHMMMMMMMMK....','....KMMMMMMMMMMK....','....KMKKMMMMKKMK....','....KMMMMMMMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................'],
      ['....................','....................','.............G......','.......C..A..G......','.......C..A.........','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK....','....KMHMMMMMMMMK....','....KMMKMMMMKMMK....','....KMMKMMMMKMMK....','....KMMMMMMMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................'],
    ],
    walk: [
      ['....................','....................','....................','.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK....','....KMMKMMMMKMMK....','....KMMKMMMMKMMK....','....KMMMMMMMMMMK....','...KKmmMMMMMMmmKK...','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','.....KK......KK.....','....KK........KK....','....................','....................','....................','....................'],
      ['....................','....................','....................','........C..A..G.....','........C..A..G.....','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK....','....KMMKMMMMKMMK....','....KMMKMMMMKMMK....','....KMMMMMMMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','.......KK..KK.......','.......KK..KK.......','....................','....................','....................','....................'],
    ],
    crouch: [
      ['....................','....................','....................','....................','....................','.......C..A..G......','.......C..A..G......','....KKKKKKKKKKKK....','...KMMMMMMMMMMMMK...','...KMHHMMMMMMMMMK...','...KMMKMMMMMMKMMK...','...KMMMMMMMMMMMMK...','...KmmMMMMMMMMmmK...','...KmmmmmmmmmmmmK...','....KKKKKKKKKKKK....','.....KK......KK.....','....................','....................','....................','....................'],
    ],
    land: [
      ['....................','....................','....................','....................','.......C..A..G......','.......C..A..G......','....KKKKKKKKKKKK....','...KMMMMMMMMMMMMK...','...KMHHMMMMMMMMMK...','...KMKKMMMMMMKKMK...','...KMMMMMMMMMMMMK...','...KmmMMMMMMMMmmK...','...KmmmmmmmmmmmmK...','....KKKKKKKKKKKK....','..D..KK......KK..D..','.DD..............DD.','....................','....................','....................','....................'],
    ],
    jump: [
      ['....................','.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','...KKMMMMMMMMMMKK...','..KKKMHHMMMMMMMKKK..','....KMMKMMMMKMMK....','....KMMKMMMMKMMK....','....KMMMMMMMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','.....KK......KK.....','....................','....................','....................','....................','....................','....................','....................'],
    ],
    flip: [
      ['....................','.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK....','....KMKMKMMKMKMK....','....KMMMMMMMMMMK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
      ['....................','....................','....................','.....KKKKKKKKK......','....KmmMMMMMMMK.CC..','....KmmMMMMKMMK.....','....KmmMMMMMMMK.AA..','....KmmMMMMKMMK.....','....KmmMMMMMMMK.GG..','.....KKKKKKKKK......','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
      ['....................','....................','......KK....KK......','.....KKKKKKKKKK.....','....KmmmmmmmmmmK....','....KmmMMMMMMmmK....','....KMMMMMMMMMMK....','....KMMKMMMMKMMK....','....KMHHMMMMMMMK....','....KMMMMMMMMMMK....','.....KKKKKKKKKK.....','.......G..A..C......','.......G..A..C......','....................','....................','....................','....................','....................','....................','....................'],
      ['....................','....................','....................','......KKKKKKKKK.....','..GG.KMMMMMMMmmK....','.....KMMKMMMMmmK....','..AA.KMMMMMMMmmK....','.....KMMKMMMMmmK....','..CC.KMMMMMMMmmK....','......KKKKKKKKK.....','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    perch: [
      ['....................','....................','....................','....................','.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK....','....KMMKMMMMKMMK....','....KMMKMMMMKMMK....','....KMMMMMMMMMMK....','...KKmmMMMMMMmmKK...','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','.......KK..KK.......','........KK..........','....................','....................'],
      ['....................','....................','....................','....................','.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK....','....KMMKMMMMKMMK....','....KMMKMMMMKMMK....','....KMMMMMMMMMMK....','...KKmmMMMMMMmmKK...','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','.....KK......KK.....','............KK......','....................','....................'],
    ],
    wallCling: [
      ['....................','....................','...C..A..G..........','....C..A..G.........','..KKKKKKKK..........','.KMMMMMMMK..........','KKMHHMMMMK..........','.KMMKMMKMK..........','.KMMMMMMMK..........','.KmmMMMMmK..........','.KmmmmmmmK..........','..KKKKKKKK..........','KK....KK............','....................','....................','....................','....................','....................','....................','....................'],
      ['....................','....................','....................','...C..A..G..........','....C..A..G.........','..KKKKKKKK..........','.KMMMMMMMK..........','KKMHHMMMMK..........','.KMMKMMKMK..........','.KMMMMMMMK..........','.KmmMMMMmK..........','.KmmmmmmmK..........','..KKKKKKKK..........','KK...KK.............','....................','....................','....................','....................','....................','....................'],
    ],
    pump: [
      ['....................','....................','....................','....................','..C....C..A..G...Y..','.......C..A..G......','....KKKKKKKKKKKK....','...KMMMMMMMMMMMMK...','...KMHHMMMMMMMMMK...','...KMKKMMMMMMKKMK...','...KMMMMMMMMMMMMK...','...KmmMMMMMMMMmmK...','..KKmmmmmmmmmmmmKK..','....KKKKKKKKKKKK....','....KK........KK....','...KK..........KK...','....................','....................','....................','....................'],
      ['..............Y.....','...Y...C..A..G..C...','.......C..A..G......','.....KKKKKKKKKK.....','...KKMMMMMMMMMMKK...','....KMHHMMMMMMMK....','....KMYKMMMMKYMK....','....KMMMMMMMMMMK....','....KMMMMKKMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','.....KK......KK.....','....KK........KK....','....................','....................','....................','....................','....................','....................'],
    ],
    push: [
      ['....................','....................','..C....C..A..G......','.CC....C..A..G......','......KKKKKKKKKK....','.....KMMMMMMMMMMK...','.....KMHHMMMMMMMK...','.....KMMKKMMKKMMKK..','.....KMMMMMMMMMMKKK.','.....KmmMMMMMMmmKK..','.....KmmmmmmmmmmK...','......KKKKKKKKKK....','....KK......KK......','...KK........KK.....','....................','....................','....................','....................','....................','....................'],
      ['....................','.C..................','..C.....C..A..G.....','........C..A..G.....','.......KKKKKKKKKK...','......KMMMMMMMMMMK..','......KMHHMMMMMMMK..','......KMMKKMMKKMMKK.','......KMMMMMMMMMMKKK','......KmmMMMMMMmmKK.','......KmmmmmmmmmmK..','.......KKKKKKKKKK...','.....KK.......KK....','....KK.........KK...','....................','....................','....................','....................','....................','....................'],
    ],
    extinguish: [
      ['....................','....................','.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK.CC.','....KMMKKMMKKMMKRRC.','....KMMMMMMMMMMKRRCW','....KmmMMMMMMmmKRR..','....KmmmmmmmmmmKRR..','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................','....................','....................','....................'],
      ['....................','....................','.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','....KMMMMMMMMMMK.CW.','....KMHHMMMMMMMKCCC.','....KMMKKMMKKMMKRRW.','....KMMMMMMMMMMKRR..','....KmmMMMMMMmmKRR..','....KmmmmmmmmmmKRR..','.....KKKKKKKKKK.....','.....KK......KK.....','.....KK......KK.....','....................','....................','....................','....................','....................','....................'],
    ],
    kick: [
      ['....................','....................','.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK....','....KMMKMMMMKMMK....','....KMMMMMMMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................','....................','....................','....................'],
      ['....................','................Y...','.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK....','....KMMKMMMMKMMK....','....KMMMMMMMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK......KKY...','......KK.......KK...','....................','....................','....................','....................','....................','....................'],
    ],
    campfire: [
      ['....................','....................','....................','....................','....C..A..G....O....','....C..A..G.........','..KKKKKKKK..........','.KMMMMMMMMK.........','.KMHHMMMMMK...W.....','.KMMKMMKMMKKTTW.Y...','.KMMMMMMMMK....OYO..','.KmmMMMMmmK...OYYO..','.KmmmmmmmmK..TTOOTT.','..KKKKKKKK...TTTTTT.','...KK..KK...........','....................','....................','....................','....................','....................'],
      ['....................','....................','....................','...............Y....','....C..A..G.........','....C..A..G...O.....','..KKKKKKKK..........','.KMMMMMMMMK.........','.KMHHMMMMMK...W.O...','.KMKMKMKMMKKTTW.OY..','.KMMMMMMMMK....YYO..','.KmmMMMMmmK...OYYO..','.KmmmmmmmmK..TTOOTT.','..KKKKKKKK...TTTTTT.','...KK..KK...........','....................','....................','....................','....................','....................'],
    ],
    happy: [
      ['...Y.............C..','.......C..A..G......','..C....C..A..G...Y..','...K.KKKKKKKKKK.K...','...KKMMMMMMMMMMKK...','....KMHHMMMMMMMK....','....KMYKMMMMKYMK....','....KMMMMMMMMMMK....','....KMMMMKKMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','.....KK......KK.....','....................','....................','....................','....................','....................','....................','....................'],
      ['.............Y......','..Y....C..A..G..C...','.......C..A..G......','.....KKKKKKKKKK.....','...KKMMMMMMMMMMKK...','...KKMHHMMMMMMMKK...','....KMKMKMMKMKMK....','....KMMMMMMMMMMK....','....KMMMMKKMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','.....KK......KK.....','....................','....................','....................','....................','....................','....................'],
    ],
    trophy: [
      ['.............YYYYY..','.......C..A..YYWYY..','.......C..A...YYY...','.....KKKKKKKKKKY....','....KMMMMMMMMMMY....','....KMHHMMMMMMMK....','....KMYKMMMMKYMK....','....KMMMMMMMMMMKK...','....KMMMMKKMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................','....................','....................','....................'],
      ['............WYYYYY..','.......C..A..YYYYY..','.......C..A...YYY...','.....KKKKKKKKKKY....','....KMMMMMMMMMMY....','....KMHHMMMMMMMK....','....KMKMKMMKMKMK....','....KMMMMMMMMMMKK...','....KMMMMKKMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','.....KK......KK.....','.....KK......KK.....','....................','....................','....................','....................','....................','....................'],
    ],
    gift: [
      ['..............K.K...','.......C..A..KHBHK..','.......C..A.KHHBHHK.','.....KKKKKKKKBBBBBK.','....KMMMMMMMMKHBHK..','....KMHHMMMMMKKKKK..','....KMKMKMMKMKMK....','....KMMMMMMMMMMKK...','....KMMMMKKMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................','....................','....................','....................'],
      ['.............Y......','..............K.K...','.......C..A..KHBHK..','.....KKKKKKKKHHBHHK.','....KMMMMMMMMKBBBBK.','....KMHHMMMMMKHBHK..','....KMYKMMMMKYKKK...','....KMMMMMMMMMMKK...','....KMMMMKKMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','.....KK......KK.....','....................','....................','....................','....................','....................','....................','....................'],
    ],
    alert: [
      ['................R...','.......C..A..G..R...','.......C..A..G..R...','.....KKKKKKKKKK.....','....KMMMMMMMMMMKR...','..C.KMHHMMMMMMMK....','.CC.KMMKMMMMKMMK....','....KMMMMMMMMMMK.Y..','....KMMMMKKMMMMKYYY.','....KmmMKMMKMmmKYYY.','....KmmmmmmmmmmK.Y..','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................','....................','....................','....................'],
      ['....................','................R...','.......C..A..G..R...','.......C..A..G......','.....KKKKKKKKKK.R...','....KMMMMMMMMMMK....','..C.KMHHMMMMMMMK.Y..','....KMMKMMMMKMMKYYY.','....KMMMMMMMMMMKYYY.','....KMMMMKKMMMMK.Y..','....KmmMKMMKMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','.....KK......KK.....','....................','....................','....................','....................','....................','....................'],
    ],
    working: [
      ['................Y...','.......C..A..G.YY...','.......C..A..GYYC...','.....KKKKKKKKKKY....','....KMMMMMMMMMMK....','....KSSSSSSSSSSK....','....KSWSSSSSWSSK....','....KMMSSSSSSMMK....','....KMMMMKKMMMMKK...','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................','....................','....................','....................'],
      ['...............C....','.......C..A..G..Y...','.......C..A..G.YY...','.....KKKKKKKKKKC....','....KMMMMMMMMMMK....','....KSSSSSSSSSSK....','....KSWSSSSSWSSK....','....KMMSSSSSSMMK....','....KMMMMKKMMMMKK...','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................','....................','....................','....................'],
    ],
    paused: [
      ['....................','....................','....................','.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK.SSS','....KMKKMMMMKKMK.SY.','....KMMMMMMMMMMK..Y.','....KmmMMMMMMmmK.SY.','....KmmmmmmmmmmK.SSS','.....KKKKKKKKKK.....','.....KK......KK.....','....................','....................','....................','....................','....................','....................'],
      ['....................','....................','....................','.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK.SSS','....KMMKMMMMKMMK..Y.','....KMMMMMMMMMMK.SY.','....KmmMMMMMMmmK.YY.','....KmmmmmmmmmmK.SSS','.....KKKKKKKKKK.....','.....KK......KK.....','....................','....................','....................','....................','....................','....................'],
    ],
    wave: [
      ['....................','....................','.................KK.','.......C..A..G..KK..','.......C..A..G..K...','.....KKKKKKKKKKK....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK....','....KMKMKMMKMKMK....','....KMMMMMMMMMMK....','....KMMMMKKMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................','....................'],
      ['....................','...............KK...','................KK..','.......C..A..G...K..','.......C..A..G..KK..','.....KKKKKKKKKKK....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK....','....KMKMKMMKMKMK....','....KMMMMMMMMMMK....','....KMMMMKKMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................','....................'],
    ],
    coffee: [
      ['....................','................W...','...............W....','.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK.TTT','....KMKKMMMMKKMK.TWT','....KMMMMMMMMMMKKTTT','....KmmMMMMMMmmK.TT.','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................','....................','....................'],
      ['....................','...............W....','................W...','.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','....KMHHMMMMMMMK.TTT','....KMMKMMMMKMMK.TWT','....KMMMMMMMMMMKKTTT','....KmmMMMMMMmmK.TT.','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................','....................','....................'],
    ],
    quirk: [
      // Pip Juggling its 3 logo pips!
      ['..........A.........','.....C.........G....','....................','....................','...K.KKKKKKKKKK.K...','...KKMMMMMMMMMMKK...','....KMHHMMMMMMMK....','....KMMKMMMMKMMK....','....KMMMMKKMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................','....................','....................','....................'],
      ['.........C..........','...............A....','.....G..............','....................','...K.KKKKKKKKKK.K...','...KKMMMMMMMMMMKK...','....KMHHMMMMMMMK....','....KMMKMMMMKMMK....','....KMMMMKKMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................','....................','....................','....................'],
      ['..........G.........','.....A..............','...............C....','....................','...K.KKKKKKKKKK.K...','...KKMMMMMMMMMMKK...','....KMHHMMMMMMMK....','....KMKMKMMKMKMK....','....KMMMMKKMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','......KK....KK......','......KK....KK......','....................','....................','....................','....................','....................','....................'],
    ],
    drag: [
      ['.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','...KKMMMMMMMMMMKK...','....KMHHMMMMMMMK....','....KMWKMMMMKWMK....','....KMMKMMMMKMMK....','....KMMMMKKMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','.....KK......KK.....','....KK........KK....','....................','....................','....................','....................','....................','....................','....................'],
      ['.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','....KMMMMMMMMMMK....','...KKMHHMMMMMMMKK...','....KMWKMMMMKWMK....','....KMMKMMMMKMMK....','....KMMMMKKMMMMK....','....KmmMMMMMMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','.......KK..KK.......','......KK....KK......','....................','....................','....................','....................','....................','....................','....................'],
    ],
    startled: [
      ['.........Y..........','.......C..A..G......','.......C..A..G......','.....KKKKKKKKKK.....','...KKMMMMMMMMMMKK...','....KMHHMMMMMMMK....','....KMWKMMMMKWMK....','....KMMKMMMMKMMK....','....KMMMMKKMMMMK....','....KmmMKMMKMmmK....','....KmmmmmmmmmmK....','.....KKKKKKKKKK.....','.....KK......KK.....','....................','....................','....................','....................','....................','....................','....................'],
    ],
    sleep: [
      // Pip laying down flat on its belly/side (antennas tucked left, clear sleepy face!)
      ['....................','....................','....................','....................','....................','....................','....................','....................','....................','....KKKKKKKKKKKK....','..CCKHHMMMMMMMMMK...','...KKMMMMMMMMMMMMK..','.AAKMKKMMMMKKMMMMK..','...KQMMMPPMMMQmmmK..','.GGKmmMMMMMMMMmmmK..','...KmmmmmmmmmmmmmK..','....KKKKKKKKKKKKKK..','....................','....................','....................'],
      ['....................','....................','....................','....................','....................','....................','....................','....................','.....KKKKKKKKKKK....','....KHHMMMMMMMMMK...','..CCKMMMMMMMMMMMMK..','...KKMMMMMMMMMMMMK..','.AAKMKKMMMMKKMMMMK..','...KQMMMPPMMMQmmmK..','.GGKmmMMMMMMMMmmmK..','...KmmmmmmmmmmmmmK..','....KKKKKKKKKKKKKK..','....................','....................','....................'],
    ],
  };

  // Character 2: SPARK — Quota Cat with live 4-segment battery tail (tokens 1,2,3,4)!
  const SPARK_SPRITES = {
    idle: [
      ['....................','....................','....................','....K.....K....KK...','...KMK...KMK..K44K..','...KMEKKKEMK..K44K..','..KMMMMMMMMMK.K33K..','..KMHHMMMMMMK.K33K..','..KMMEMMMEMMK.K22K..','..KMMKMPMKMMK.K22K..','...KMMMPMMMK..K11K..','....KMMMMMK..KK11K..','...KMMMPMMMK.K11K...','...KmmMPMmmKK11K....','...KmmmmmmmKKK......','....KKKKKKKK........','....KPK..KPK........','....................','....................','....................'],
      ['....................','....................','....................','....K.....K.....KK..','...KMK...KMK...K44K.','...KMEKKKEMK...K44K.','..KMMMMMMMMMK..K33K.','..KMHHMMMMMMK..K33K.','..KMMEMMMEMMK..K22K.','..KMMKMPMKMMK..K22K.','...KMMMPMMMK...K11K.','....KMMMMMK..KK11K..','...KMMMPMMMK.K11K...','...KmmMPMmmKK11K....','...KmmmmmmmKKK......','....KKKKKKKK........','....KPK..KPK........','....................','....................','....................'],
      ['....................','....................','....................','....K.....K....KK...','...KMK...KMK..K44K..','...KMEKKKEMK..K44K..','..KMMMMMMMMMK.K33K..','..KMHHMMMMMMK.K33K..','..KMMMMMMMMMK.K22K..','..KMKKMPMKKMK.K22K..','...KMMMPMMMK..K11K..','....KMMMMMK..KK11K..','...KMMMPMMMK.K11K...','...KmmMPMmmKK11K....','...KmmmmmmmKKK......','....KKKKKKKK........','....KPK..KPK........','....................','....................','....................'],
    ],
    walk: [
      ['....................','....................','....................','....................','...K....K......KK...','..KMK..KMK....K44K..','..KMEKKEMK....K33K..','.KMMMMMMMMK...K22K..','.KMMEMMEMMK..K11K...','.KMMKMPKMMKKK11K....','..KMMMMMMMMMMMK.....','..KmmMMMMMMMmmK.....','..KmmmmmmmmmmmK.....','..KKK..KKK..KKK.....','..KPK.......KPK.....','....................','....................','....................','....................','....................'],
      ['....................','....................','....................','....................','....K....K......KK..','...KMK..KMK....K44K.','...KMEKKEMK....K33K.','..KMMMMMMMMK...K22K.','..KMMEMMEMMK..K11K..','..KMMKMPKMMKKK11K...','...KMMMMMMMMMMK.....','...KmmMMMMMMmmK.....','...KmmmmmmmmmmK.....','.....KKK..KKK.......','.....KPK..KPK.......','....................','....................','....................','....................','....................'],
    ],
    jump: [
      ['....................','...K.....K..........','..KMK...KMK.........','..KMEKKKEMK.....KK..','.KMMMMMMMMMK...K44K.','.KMMEMMMEMMK..K33K..','.KMMKMPMKMMK.K22K...','..KMMMMMMMMKK11K....','..KmmMMMMMMK11K.....','...KmmmmmmmKK.......','..KPK.....KPK.......','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    crouch: [
      ['....................','....................','....................','....................','....................','....................','...K.....K.....KK...','..KMK...KMK...K44K..','..KMEKKKEMK...K33K..','.KMMMMMMMMMK..K22K..','.KMMEMMMEMMK.K11K...','.KMMKMPMKMMKK11K....','..KmmMMMMMMmKKK.....','..KmmmmmmmmmmK......','...KKKKKKKKKK.......','...KPK....KPK.......','....................','....................','....................','....................'],
    ],
    pump: [
      ['....................','....................','....................','...K.....K....WKKW..','..KMK...KMK...K44K..','..KMEKKKEMK...K33K..','.KMMMMMMMMMK..K22K..','.KMKKMMMKKMK.K11K...','.KMMMMPMMMMKK11K....','..KmmMMMMMMKKK......','.KPKmmmmmmmKPK......','..KKKKKKKKKK........','...KPK..KPK.........','....................','....................','....................','....................','....................','....................','....................'],
      ['.............Y......','...K.....K....KKY...','..KMK...KMK..K44K...','..KMEKKKEMK..K33K...','.KMMMMMMMMMK.K22K...','.KMYEMMMYEMK.K11K...','.KMMMMPMMMMKK11K....','..KMMMMMMMMKKK......','..KmmMMMMMMmK.......','..KmmmmmmmmmK.......','...KKKKKKKKK........','..KPK.....KPK.......','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    wallCling: [
      ['....................','..K..K..............','.KMKKMK.............','.KMMMMK.............','KKMEMMK.............','.KMPMMK.............','.KMMMMK.............','.KmmMmK.............','KKmmmmK.............','..KKKKK.............','..K11K..............','..K22K..............','..K33K..............','..K44K..............','...KK...............','....................','....................','....................','....................','....................'],
      ['....................','....................','..K..K..............','.KMKKMK.............','.KMMMMK.............','KKMEMMK.............','.KMPMMK.............','.KMMMMK.............','.KmmMmK.............','KKmmmmK.............','..KKKKK.............','..K11K..............','..K22K..............','..K33K..............','..K44K..............','...KK...............','....................','....................','....................','....................'],
    ],
    happy: [
      ['..Y.K.....K....KK.Y.','...KMK...KMK..K44K..','...KMEKKKEMK..K33K..','..KMMMMMMMMMK.K22K..','.KKMHHMMMMMMKK11K...','.KPKMKMMKMKMPK11K...','...KMMMPMMMK.KK.....','...KmmMMMMmK........','...KmmmmmmmK........','....KKKKKKK.........','....KPK.KPK.........','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
      ['....K.....K...YKK...','..YKMKK..KMK..K44K..','...KMEKKKEMK..K33K..','..KMMMMMMMMMK.K22K..','..KMHHMMMMMMK.K11K..','..KMYKMMKYMMKK11K...','..KKMMMPMMMKKK......','...KmmMMMMmK........','...KmmmmmmmK........','....KKKKKKK.........','...KPK...KPK........','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    push: [
      ['....................','....................','..C..K....K....KK...','....KMK..KMK..K44K..','....KMEKKEMK..K33K..','...KMMMMMMMMK.K22K..','...KMKKMMKKMKK11K...','...KMMMMMMMMKK11K...','...KmmMMMMMmmKKK....','...KmmmmmmmmmmKPK...','....KKKKKKKKKKK.....','...KPK....KPK.......','....................','....................','....................','....................','....................','....................','....................','....................'],
      ['....................','.C..................','.....K....K....KK...','....KMK..KMK..K44K..','....KMEKKEMK..K33K..','....KMMMMMMMK.K22K..','....KMKKMMKKMKK11K..','....KMMMMMMMMKK11K..','....KmmMMMMMmmKKK...','....KmmmmmmmmmmKPK..','.....KKKKKKKKKKK....','....KPK....KPK......','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    kick: [
      ['....................','....................','....K.....K....KK...','...KMK...KMK..K44K..','...KMEKKKEMK..K33K..','..KMMMMMMMMMK.K22K..','..KMMEMMMEMMK.K11K..','..KMMKMPMKMMKK11K...','...KMMMMMMMMKK......','...KmmmmmmmmK.......','....KKKKKKKK........','....KPK..KPK........','....................','....................','....................','....................','....................','....................','....................','....................'],
      ['....................','................Y...','....K.....K....KK...','...KMK...KMK..K44K..','...KMEKKKEMK..K33K..','..KMMMMMMMMMK.K22K..','..KMMEMMMEMMK.K11K..','..KMMKMPMKMMKK11K...','...KMMMMMMMMKKWWY...','...KmmmmmmmmKKPK....','....KKKKKKKK........','....KPK.............','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    quirk: [
      // Chasing its own glowing battery tail!
      ['....................','....................','....K.....K...YKK...','...KMK...KMK..K44K..','...KMEKKKEMK..K33K..','..KMMMMMMMMMK.K22K..','..KMMEMMMEMMK.K11K..','..KMMMMMPMMKKK11K...','...KmmmmmmmmKK......','....KPK...KPK.......','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
      ['....................','....................','...YKK....K.....K...','..K44K...KMK...KMK..','..K33K...KMEKKKEMK..','..K22K..KMMMMMMMMMK.','..K11K..KMMEMMMEMMK.','..K11KKKMMMPMMMMMMK.','....KKmmmmmmmmmmK...','......KPK...KPK.....','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    sleep: [
      // Spark curled/laying flat on its belly with chin on paw, clear sleepy face & horizontal battery tail!
      ['....................','....................','....................','....................','....................','....................','....................','..K.....K...........','.KMK...KMK..........','.KMEKKKEMK..........','KMMMMMMMMMK.KKKK....','KMHHMMMMMMKKHHMMKK..','KMKKMMMKKMKMMMMMMMK.','KQMMMPMMMQKMMMMMMMK.','KPKMMMMMMMKmm112234K','.KKmmmmmmmKmm112234K','..KKKKKKKKKKKKKKKKK.','....................','....................','....................'],
      ['....................','....................','....................','....................','....................','....................','....................','..K.....K...........','.KMK...KMK..........','.KMEKKKEMK..KKKKK...','KMMMMMMMMMKKHHMMMK..','KMHHMMMMMMKMMMMMMMK.','KMKKMMMKKMKMMMMMMMK.','KQMMMPMMMQKMMMMMMMK.','KPKMMMMMMMKmm112234K','.KKmmmmmmmKmm112234K','..KKKKKKKKKKKKKKKKK.','....................','....................','....................'],
    ],
  };

  // Character 3: BLOOP — Morphing Legless Jelly Slime!
  const BLOOP_SPRITES = {
    idle: [
      ['....................','....................','....................','....................','....................','.........KK.........','.......KKHHKK.......','......KHHMMMmK......','.....KHWMMMMMmK.....','....KHHMMMMMMMmK....','....KMMKWMMKWmmK....','...KMMMKKMMKKMMmK...','...KMMMMMPPMMMmmK...','...KMMmMPPPPMmmmK...','..KmmmMMMMMMmmmmmK..','..KmmmmmmmmmmmmmmK..','...KKKKKKKKKKKKKK...','....................','....................','....................'],
      ['....................','....................','....................','....................','....................','....................','........KKKK........','......KKHHMMKK......','.....KHWMMMMMmK.....','....KHHMMMMMMMmK....','...KMMMKWMMKWMMmK...','...KMMMKKMMKKMMmK...','..KMMMMMPPPPMMMmmK..','..KmmmMMMMMMMMmmmK..','..KmmmmmmmmmmmmmmK..','...KKKKKKKKKKKKKK...','....................','....................','....................','....................'],
      ['....................','....................','....................','....................','....................','.........KK.........','.......KKHHKK.......','......KHHMMMmK......','.....KHWMMMMMmK.....','....KHHMMMMMMMmK....','....KMMMMMMMMmmK....','...KMMKKMMMMKKMmK...','...KMMMMMPPMMMmmK...','...KMMmMPPPPMmmmK...','..KmmmMMMMMMmmmmmK..','..KmmmmmmmmmmmmmmK..','...KKKKKKKKKKKKKK...','....................','....................','....................'],
    ],
    walk: [
      ['....................','....................','....................','....................','........KK..........','.......KHHK.........','......KHWMmK........','.....KHHMMMmK.......','.....KMKWMKWK.......','.....KMKKMKKK.......','.....KMMMPMMK.......','.....KmmMPmmK.......','....KmmmmmmmmK......','....KmmmmmmmmK......','.....KKKKKKKK.......','....................','....................','....................','....................','....................'],
      ['....................','....................','....................','....................','....................','....................','....................','....................','......KKKKKKKK......','....KKHHMMMMmmKK....','...KHWMMMMMMMMmmK...','..KMMKWMMMMKWMMmmK..','.KMMMMMPPPPPPMMMmmK.','.KmmmmmmmmmmmmmmmmK.','..KKKKKKKKKKKKKKKK..','....................','....................','....................','....................','....................'],
    ],
    jump: [
      ['.........KK.........','........KHHK........','.......KHWMMK.......','......KHHMMMmK......','......KMMKWMmK......','......KMMKKMmK......','......KMMMPMmK......','......KmmMPmmK......','.......KmmmmK.......','.......KmmmmK.......','........KKKK........','....................','........KM..........','.........K..........','....................','....................','....................','....................','....................','....................'],
    ],
    crouch: [
      ['....................','....................','....................','....................','....................','....................','....................','....................','....................','....................','....KKKKKKKKKKKK....','..KKHHMMMMMMMMmmKK..','.KHWMMKWMMMMKWMMMmmK','.KmmmmMPPPPPPMmmmmK.','.KmmmmmmmmmmmmmmmmK.','..KKKKKKKKKKKKKKKK..','....................','....................','....................','....................'],
    ],
    land: [
      ['....................','....................','....................','....................','....................','....................','....................','....................','....................','....................','...KKKKKKKKKKKKKK...','.KKHHMMMMMMMMMMmmKK.','KHWMMKKMMMMMMKKMMMmmK'.slice(0,20),'.KmmmmMPPPPPPMmmmmK.','D.KmmmmmmmmmmmmmmK.D','...KKKKKKKKKKKKKK...','....................','....................','....................','....................'],
    ],
    pump: [
      ['....................','....................','....................','....................','....................','....................','....................','....................','....KKKKKKKKKKKK....','..KKHHMMMMMMMMmmKK..','.KHWMMKKMMMMKKMMMmmK','.KmmmmMPPPPPPMmmmmK.','.KmmmmmmmmmmmmmmmmK.','..KKKKKKKKKKKKKKKK..','....................','....................','....................','....................','....................','....................'],
      ['....H....KK....H....','........KHHK........','.......KHWMMK.......','......KHHMMMmK......','......KMYKMYmK......','......KMMMMMmK......','......KMMMPMmK......','......KmmMPmmK......','.......KmmmmK.......','.......KmmmmK.......','........KKKK........','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    wallCling: [
      ['....................','....................','....................','..KK................','.KHHK...............','KHWMMK..............','KHHMMK..............','KMKWMK..............','KMKKMK..............','KMMPMK..............','KmmMmK..............','KmmmmK..............','.KmmmK..............','..KKK...............','...M................','....................','....................','....................','....................','....................'],
      ['....................','....................','....................','....................','..KK................','.KHHK...............','KHWMMK..............','KHHMMK..............','KMKWMK..............','KMKKMK..............','KMMPMK..............','KmmMmK..............','KmmmmK..............','.KmmmK..............','..KKK...............','...M................','....................','....................','....................','....................'],
    ],
    push: [
      ['....................','....................','....................','....................','..C.....KKKKKK......','.......KHHMMMMK.....','......KHWMMMMMK.....','.....KHHMMKKMMK.....','.....KMMMMMMKKK.....','.....KMMMPPPPPK.....','.....KmmMMMMMMK.....','.....KmmmmmmmmK.....','......KKKKKKKKK.....','....................','....................','....................','....................','....................','....................','....................'],
      ['....................','.C..................','....................','....................','........KKKKKK......','.......KHHMMMMK.....','......KHWMMMMMK.....','......KHHMMKKMK.....','......KMMMMMMKK.....','......KMMMPPPPK.....','......KmmMMMMMK.....','......KmmmmmmmK.....','.......KKKKKKKK.....','....................','....................','....................','....................','....................','....................','....................'],
    ],
    kick: [
      ['....................','....................','....................','....................','....................','.......KKKKKK.......','.....KKHHMMmmKK.....','....KHWMMMMMMmmK....','...KMMKWMMKWMMmmK...','...KMMMMPPPPMMmmK...','...KmmmmmmmmmmmmK...','....KKKKKKKKKKKK....','....................','....................','....................','....................','....................','....................','....................','....................'],
      ['....................','....................','....................','....................','....................','.......KKKKKK.......','.....KKHHMMmmKK.....','....KHWMMMMMMmmK....','...KMMKWMMKWMMmmKKY.','...KMMMMPPPPMMMMMMMK','...KmmmmmmmmmmmmKKK.','....KKKKKKKKKKKK....','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    happy: [
      ['....H.........H.....','......KK....KK......','.....KHHKKKKHHK.....','....KHWMMMMMMMmK....','...KHHMKMMMMKMmmK...','...KMMKMKMMKMKmmK...','...KMMMMMPPMMMmmK...','..KmmmMMPPPPMmmmmK..','..KmmmmmmmmmmmmmmK..','...KKKKKKKKKKKKKK...','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
      ['..Y.............Y...','.....KK......KK.....','....KHHKKKKKKHHK....','...KHWMMMMMMMMMmK...','...KHHMYKMMKYMmmK...','...KMMMMMPPMMMmmK...','..KmmmMMPPPPMmmmmK..','..KmmmmmmmmmmmmmmK..','...KKKKKKKKKKKKKK...','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    quirk: [
      // Mini-Bloop Mitosis!
      ['....................','....................','....................','....................','....................','......KKKK..........','....KKHHMMKK........','...KHWMMMMmK........','..KMMKWMMKWmK..KK...','..KMMMPPPPMmK.KHHK..','..KmmmmmmmmmK.KMmK..','...KKKKKKKKK...KK...','....................','....................','....................','....................','....................','....................','....................','....................'],
      ['....................','....................','....................','....................','....................','......KKKK.....W....','....KKHHMMKK........','...KHWMMMMmK..KK....','..KMMKWMMKWmKKHHK...','..KMMMPPPPMmKKMmK...','..KmmmmmmmmmK.KK....','...KKKKKKKKK........','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    sleep: [
      // Bloop melted into a wide cozy sleeping puddle with clear sleepy face & slow breathing!
      ['....................','....................','....................','....................','....................','....................','....................','....................','....................','....................','.....KKKKKKKKKK.....','...KKHHMMMMMMmmKK...','..KHWMMMMMMMMMMmmK..','.KMMKKMMMMMMKKMmmK..','.KQMMMMMPPMMMMQmmK..','.KmmmmmmmmmmmmmmmK..','..KKKKKKKKKKKKKKK...','....................','....................','....................'],
      ['....................','....................','....................','....................','....................','....................','....................','....................','....................','......KKKKKKKK......','....KKHHMMMMmmKK....','...KHWMMMMMMMMmmK...','..KHHMMMMMMMMMMmmK..','.KMMKKMMMMMMKKMmmK..','.KQMMMMMPPMMMMQmmK..','.KmmmmmmmmmmmmmmmK..','..KKKKKKKKKKKKKKK...','....................','....................','....................'],
    ],
  };

  // Character 4: TICK — Retro Pocket Watch-Bot with CRT Kaomoji Visor & Gold Crown!
  const TICK_SPRITES = {
    idle: [
      ['....................','........KKKK........','.......KYYYYK.......','.......KYKKYK.......','........KYYK........','......KKKKKKKK......','.....KHHMMMMMMK.....','...KKMHKSSSSKMMKK...','...KMKSSSSSSSSKMK...','...KMKSWESSWESKMK...','...KMKSEESSEESKMK...','...KMKSSSEESSSKMK...','...KmmKSSSSSSKmmK...','....KmmKKKKKKmmK....','.....KmmmmmmmmK.....','......KKKKKKKK......','.......KK..KK.......','....................','....................','....................'],
      ['....................','........KKKK........','.......KYWWYK.......','.......KYKKYK.......','........KYYK........','......KKKKKKKK......','.....KHHMMMMMMK.....','...KKMHKSSSSKMMKK...','...KMKSSSSSSSSKMK...','...KMKSSSSSSSSKMK...','...KMKSEESSEESKMK...','...KMKSSSEESSSKMK...','...KmmKSSSSSSKmmK...','....KmmKKKKKKmmK....','.....KmmmmmmmmK.....','......KKKKKKKK......','.......KK..KK.......','....................','....................','....................'],
      ['....................','........KKKK........','.......KYYYYK.......','.......KYKKYK.......','........KYYK........','......KKKKKKKK......','.....KHHMMMMMMK.....','...KKMHKSSSSKMMKK...','...KMKSSSSSSSSKMK...','...KMKSSWESSWEKMK...','...KMKSSEESSEEKMK...','...KMKSSSEESSSKMK...','...KmmKSSSSSSKmmK...','....KmmKKKKKKmmK....','.....KmmmmmmmmK.....','......KKKKKKKK......','.......KK..KK.......','....................','....................','....................'],
    ],
    walk: [
      ['....................','........KKKK........','.......KYYYYK.......','.......KYKKYK.......','........KYYK........','......KKKKKKKK......','.....KHHMMMMMMK.....','...KKMHKSSSSKMMKK...','...KMKSSSSSSSSKMK...','...KMKSWESSWESKMK...','...KMKSEESSEESKMK...','...KMKSSSEESSSKMK...','...KmmKSSSSSSKmmK...','....KmmKKKKKKmmK....','.....KmmmmmmmmK.....','.....KKKKKKKKKK.....','.....KK......KK.....','....................','....................','....................'],
      ['....................','.........KKKK.......','........KYYYYK......','........KYKKYK......','.........KYYK.......','......KKKKKKKK......','.....KHHMMMMMMK.....','...KKMHKSSSSKMMKK...','...KMKSSSSSSSSKMK...','...KMKSWESSWESKMK...','...KMKSEESSEESKMK...','...KMKSSSEESSSKMK...','...KmmKSSSSSSKmmK...','....KmmKKKKKKmmK....','.....KmmmmmmmmK.....','......KKKKKKKK......','........KKKK........','....................','....................','....................'],
    ],
    jump: [
      ['........KKKK........','.......KYYYYK.......','.......KYKKYK.......','........KYYK........','......KKKKKKKK......','.....KHHMMMMMMK.....','...KKMHKSSSSKMMKK...','...KMKSSSSSSSSKMK...','...KMKSEKSSEKSKMK...','...KMKESKESKESKMK...','...KMKSSSEESSSKMK...','...KmmKSSSSSSKmmK...','....KmmKKKKKKmmK....','.....KmmmmmmmmK.....','......KKKKKKKK......','.....KK......KK.....','....................','....................','....................','....................'],
    ],
    pump: [
      ['....................','........KKKK........','.......KYWWYK.......','........KYYK........','......KKKKKKKK......','.....KHHMMMMMMK.....','...KKMHKSSSSKMMKK...','...KMKSSSSSSSSKMK...','...KMKESESESESKMK...','...KMKSESESESEKMK...','...KMKSSSEESSSKMK...','...KmmKSSSSSSKmmK...','....KmmKKKKKKmmK....','.....KmmmmmmmmK.....','.....KKKKKKKKKK.....','....KK........KK....','....................','....................','....................','....................'],
      ['..Y.....KKKK.....Y..','.......KYYYYK.......','.......KYKKYK.......','........KYYK........','......KKKKKKKK......','.....KHHMMMMMMK.....','...KKMHKSSSSKMMKK...','...KMKSSSSSSSSKMK...','...KMKSEESSEESKMK...','...KMKESSSEESSKMK...','...KMKSSSEESSSKMK...','...KmmKSSSSSSKmmK...','....KmmKKKKKKmmK....','.....KmmmmmmmmK.....','......KKKKKKKK......','.....KK......KK.....','....................','....................','....................','....................'],
    ],
    wallCling: [
      ['.KKKK...............','KYYYYK..............','KYKKYK..............','.KYYK...............','.KKKKKKK............','KHHMMMMMK...........','KMHSSSSMK...........','KMSEESEMK...........','KMSSESEMK...........','KmmSSSSmK...........','.KmmmmmmK...........','..KKKKKK............','...KK.KK............','....................','....................','....................','....................','....................','....................','....................'],
      ['.KKKK...............','KYWWYK..............','KYKKYK..............','.KYYK...............','.KKKKKKK............','KHHMMMMMK...........','KMHSSSSMK...........','KMSEESEMK...........','KMSSESEMK...........','KmmSSSSmK...........','.KmmmmmmK...........','..KKKKKK............','..KK...KK...........','....................','....................','....................','....................','....................','....................','....................'],
    ],
    happy: [
      ['..Y.....KKKK.....Y..','.......KYYYYK.......','.......KYKKYK.......','........KYYK........','......KKKKKKKK......','.....KHHMMMMMMK.....','...KKMHKSSSSKMMKK...','...KMKSSSSSSSSKMK...','...KMKSEKSSEKSKMK...','...KMKESKESKESKMK...','...KMKSSSEESSSKMK...','...KmmKSSSSSSKmmK...','....KmmKKKKKKmmK....','.....KmmmmmmmmK.....','......KKKKKKKK......','.....KK......KK.....','....................','....................','....................','....................'],
      ['....C...KKKK...C....','.......KYWWYK.......','.......KYKKYK.......','........KYYK........','......KKKKKKKK......','.....KHHMMMMMMK.....','...KKMHKSSSSKMMKK...','...KMKSSSSSSSSKMK...','...KMKSYKSSEYSKMK...','...KMKSYSSSSYSKMK...','...KMKSSSEESSSKMK...','...KmmKSSSSSSKmmK...','....KmmKKKKKKmmK....','.....KmmmmmmmmK.....','......KKKKKKKK......','......KK....KK......','....................','....................','....................','....................'],
    ],
    push: [
      ['....................','..C.....KKKK........','.......KYYYYK.......','........KYYK........','......KKKKKKKK......','.....KHHMMMMMMK.....','....KMHKSSSSKMMK....','....KMKSSSSSSKMK....','....KMKSESSEESKKK...','....KMKSESSEESKKK...','....KMKSSSSSSKMK....','.....KmmKKKKmmK.....','......KKKKKKKK......','.....KK....KK.......','....................','....................','....................','....................','....................','....................'],
      ['....................','.C.......KKKK.......','........KYYYYK......','.........KYYK.......','.......KKKKKKKK.....','......KHHMMMMMMK....','.....KMHKSSSSKMMK...','.....KMKSSSSSSKMK...','.....KMKSESSEESKKK..','.....KMKSESSEESKKK..','.....KMKSSSSSSKMK...','......KmmKKKKmmK....','.......KKKKKKKK.....','......KK....KK......','....................','....................','....................','....................','....................','....................'],
    ],
    kick: [
      ['....................','........KKKK........','.......KYYYYK.......','........KYYK........','......KKKKKKKK......','.....KHHMMMMMMK.....','...KKMHKSSSSKMMKK...','...KMKSSSSSSSSKMK...','...KMKSESSEESKKMK...','...KMKSSSSSSSSKMK...','...KmmKSSSSSSKmmK...','....KmmKKKKKKmmK....','.....KmmmmmmmmK.....','......KKKKKKKK......','.......KK..KK.......','....................','....................','....................','....................','....................'],
      ['....................','........KKKK....Y...','.......KYWWYK.......','........KYYK........','......KKKKKKKK......','.....KHHMMMMMMK.....','...KKMHKSSSSKMMKK...','...KMKSSSSSSSSKMK...','...KMKSESSEESKKMK...','...KMKSSSSSSSSKMK...','...KmmKSSSSSSKmmK...','....KmmKKKKKKmmK....','.....KmmmmmmmmK.....','......KKKKKKKK......','.......KK....KKY....','....................','....................','....................','....................','....................'],
    ],
    quirk: [
      // Pocket-watch alarm ring!
      ['..Y.....KKKK.....Y..','.Y.....KYWWYK.....Y.','.......KYKKYK.......','........KYYK........','......KKKKKKKK......','.....KHHMMMMMMK.....','...KKMHKSSSSKMMKK...','...KMKSSSSSSSSKMK...','...KMKSYSSSYSSKMK...','...KMKSYSSSYSSKMK...','...KMKSSSEESSSKMK...','...KmmKSSSSSSKmmK...','....KmmKKKKKKmmK....','.....KmmmmmmmmK.....','......KKKKKKKK......','......KK....KK......','....................','....................','....................','....................'],
      ['...Y....KKKK....Y...','..Y....KYYYYK....Y..','.......KYKKYK.......','........KYYK........','......KKKKKKKK......','.....KHHMMMMMMK.....','...KKMHKSSSSKMMKK...','...KMKSSSSSSSSKMK...','...KMKSEKSSEKSKMK...','...KMKESKESKESKMK...','...KMKSSSEESSSKMK...','...KmmKSSSSSSKmmK...','....KmmKKKKKKmmK....','.....KmmmmmmmmK.....','......KKKKKKKK......','.....KK......KK.....','....................','....................','....................','....................'],
    ],
    sleep: [
      // Tick laying flat on its side with crown to the left & glowing sleepy CRT face!
      ['....................','....................','....................','....................','....................','....................','....................','....................','....................','.....KKKKKKKKKKK....','..KKKHHMMMMMMMMMK...','.KYYKMKSSSSSSSSKMK..','.KYKKMKSEESSEESKMK..','.KYYKMKSQSSPPSSQMK..','..KKKmmKSSSSSSKmmK..','....KmmmmmmmmmmmmK..','.....KKKKKKKKKKKK...','....................','....................','....................'],
      ['....................','....................','....................','....................','....................','....................','....................','....................','......KKKKKKKKKK....','.....KHHMMMMMMMMK...','..KKKMKSSSSSSSSKMK..','.KYYKMKSSSSSSSSKMK..','.KYKKMKSEESSEESKMK..','.KYYKMKSQSSPPSSQMK..','..KKKmmKSSSSSSKmmK..','....KmmmmmmmmmmmmK..','.....KKKKKKKKKKKK...','....................','....................','....................'],
    ],
  };

  // Character 5: SWOOP — Tiny Pixel Owl with 18px Flapping Wings!
  const SWOOP_SPRITES = {
    idle: [
      ['....................','....................','....................','.....KK......KK.....','.....KMKKKKKKMK.....','....KHHMMMMMMMMK....','....KMWWWMMWWWmK....','....KMWKWMMWKWmK....','....KMWWWAAWWWmK....','...KmKMMMYYMMMKmK...','...KmKMPPPPPPMKmK...','...KmKMPmPPmPMKmK...','...KmKMPPPPPPMKmK...','....KKmmPPPPmmKK....','.....KmmmmmmmmK.....','......KKKKKKKK......','......AA....AA......','....................','....................','....................'],
      ['....................','....................','....................','.....KK......KK.....','.....KMKKKKKKMK.....','....KHHMMMMMMMMK....','....KMWWWMMWWWmK....','....KMKKKMMKKKmK....','....KMWWWAAWWWmK....','...KmKMMMYYMMMKmK...','...KmKMPPPPPPMKmK...','...KmKMPmPPmPMKmK...','...KmKMPPPPPPMKmK...','....KKmmPPPPmmKK....','.....KmmmmmmmmK.....','......KKKKKKKK......','......AA....AA......','....................','....................','....................'],
      ['....................','....................','....................','....................','.....KK......KK.....','.....KMKKKKKKMK.....','....KHHMMMMMMMMK....','....KMWWWMMWWWmK....','....KMWKWMMWKWmK....','....KMWWWAAWWWmK....','...KmKMPPPPPPMKmK...','...KmKMPmPPmPMKmK...','...KmKMPPPPPPMKmK...','....KKmmPPPPmmKK....','.....KmmmmmmmmK.....','......KKKKKKKK......','......AA....AA......','....................','....................','....................'],
    ],
    walk: [
      ['....................','....................','....................','.....KK......KK.....','.....KMKKKKKKMK.....','....KHHMMMMMMMMK....','....KMWWWMMWWWmK....','....KMWKWMMWKWmK....','....KMWWWAAWWWmK....','...KmKMPPPPPPMKmK...','...KmKMPmPPmPMKmK...','...KmKMPPPPPPMKmK...','....KKmmPPPPmmKK....','.....KmmmmmmmmK.....','......KKKKKKKK......','.....AA......AA.....','....................','....................','....................','....................'],
      ['....................','....................','....................','......KK......KK....','......KMKKKKKKMK....','.....KHHMMMMMMMMK...','.....KMWWWMMWWWmK...','.....KMWKWMMWKWmK...','.....KMWWWAAWWWmK...','....KmKMPPPPPPMKmK..','....KmKMPmPPmPMKmK..','....KmKMPPPPPPMKmK..','.....KKmmPPPPmmKK...','......KmmmmmmmmK....','.......KKKKKKKK.....','........AA..AA......','....................','....................','....................','....................'],
    ],
    fly: [
      // Upstroke (18px wingspan!)
      ['....................','....................','..KK............KK..','.KMMK..KKKKKK..KMMK.','.KHHMKMWWMMWWmKMHHK.','..KmmKMWKAAWKmKmmK..','...KKKMPPPPPPMKKK...','.....KMPmPPmPMK.....','......KmmmmmmK......','.......KKAAKK.......','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
      // Level Glide
      ['....................','....................','....................','....................','.......KKKKKK.......','.....KMWWMMWWmK.....','.KKKKKMWKAAWKmKKKKK.','KHHMMKMPPPPPPMKMMHHK','.KmmmKMPmPPmPMKmmmK.','..KKKKKmmmmmmKKKKK..','.......KKAAKK.......','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
      // Downstroke
      ['....................','....................','....................','.......KKKKKK.......','.....KMWWMMWWmK.....','....KKMWKAAWKmKK....','...KMMKPPPPPPKMMK...','..KHHMKPmPPmPKMHHK..','.KmmmKKmmmmmmKKmmmK.','.KKKK..KKAAKK..KKKK.','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    glide: [
      ['....................','....................','....................','....................','.......KKKKKK.......','.....KMWWMMWWmK.....','.KKKKKMWKAAWKmKKKKK.','KHHMMKMPPPPPPMKMMHHK','.KmmmKMPmPPmPMKmmmK.','..KKKKKmmmmmmKKKKK..','.......KKAAKK.......','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    jump: [
      ['....................','....................','..KK............KK..','.KMMK..KKKKKK..KMMK.','.KHHMKMWWMMWWmKMHHK.','..KmmKMWKAAWKmKmmK..','...KKKMPPPPPPMKKK...','.....KMPmPPmPMK.....','......KmmmmmmK......','.......KKAAKK.......','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    pump: [
      // Rapid Hover-Flap over active bar!
      ['..KK............KK..','.KMMK..KKKKKK..KMMK.','.KHHMKMWWMMWWmKMHHK.','..KmmKMWKAAWKmKmmK..','...KKKMPPPPPPMKKK...','.....KMPmPPmPMK.....','......KmmmmmmK......','.......KKAAKK.......','....C..........Y....','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
      ['....................','.......KKKKKK.......','.....KMWWMMWWmK.....','....KKMWKAAWKmKK....','...KMMKPPPPPPKMMK...','..KHHMKPmPPmPKMHHK..','.KmmmKKmmmmmmKKmmmK.','.KKKK..KKAAKK..KKKK.','......Y......C......','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    wallCling: [
      ['....................','....................','..KK..KK............','..KMKKMK............','.KHHMMMMK...........','.KMWWMWMK...........','AAKMWAAWK...........','.KMPPPPMK...........','AAKMPmPMK...........','.KmmmmmmK...........','..KKKKKK............','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
      ['....................','....................','..KK..KK............','..KMKKMK............','.KHHMMMMK...........','.KMKKMKKK...........','AAKMWAAWK...........','.KMPPPPMK...........','AAKMPmPMK...........','.KmmmmmmK...........','..KKKKKK............','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    happy: [
      ['..Y.............Y...','..KK...KKKKKK...KK..','.KMMKKMWWMMWWmKKMMK.','.KHHMKMKMAAMKmKMHHK.','..KmmKMPPPPPPMKmmK..','...KKKMPmPPmPMKKK...','.....KmmmmmmmmK.....','......KKKKKKKK......','......AA....AA......','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
      ['....E.........E.....','...KK..KKKKKK..KK...','..KMMKMWWMMWWmKMMK..','..KHHKMYMAAMYMKHHK..','...KKKMPPPPPPMKKK...','.....KMPmPPmPMK.....','.....KmmmmmmmmK.....','......KKKKKKKK......','.....AA......AA.....','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    push: [
      ['....................','....................','..C..KK....KK.......','.....KMKKKKMK.......','....KHHMMMMMMK......','...KmmMWKMMWKMK.....','..KmmKMWWMMWWAAK....','...KKKMPPPPPPMK.....','.....KmmmmmmmmK.....','......KKKKKKKK......','.....AA....AA.......','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
      ['....................','.C..................','......KK....KK......','......KMKKKKMK......','.....KHHMMMMMMK.....','....KmmMWKMMWKMK....','...KmmKMWWMMWWAAK...','....KKKMPPPPPPMK....','......KmmmmmmmmK....','.......KKKKKKKK.....','......AA....AA......','....................','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    kick: [
      ['....................','....................','.....KK......KK.....','.....KMKKKKKKMK.....','....KHHMMMMMMMMK....','....KMWWWMMWWWmK....','....KMWKWMMWKWmK....','....KMWWWAAWWWmK....','...KmKMPPPPPPMKmK...','....KmmmmmmmmmmK....','......KKKKKKKK......','......AA....AA......','....................','....................','....................','....................','....................','....................','....................','....................'],
      ['....................','....................','......KK......KK....','......KMKKKKKKMK....','.....KHHMMMMMMMMK...','.....KMWWWMMWWWmK...','.....KMWKWMMWKWmK...','.....KMWWWMMWWWAAY..','....KmKMPPPPPPMKmK..','.....KmmmmmmmmmmK...','.......KKKKKKKK.....','.......AA....AA.....','....................','....................','....................','....................','....................','....................','....................','....................'],
    ],
    quirk: [
      // Musical hoot!
      ['................EE..','...............E....','..............EE....','.....KK......KK.....','.....KMKKKKKKMK.....','....KHHMMMMMMMMK....','....KMWWWMMWWWmK....','....KMWKWMMWKWmK....','....KMWWWYYWWWmK....','..KKmKMPPPPPPMKmKK..','..KmmKMPmPPmPMKmmK..','...KKKmmPPPPmmKKK...','.....KmmmmmmmmK.....','......KKKKKKKK......','......AA....AA......','....................','....................','....................','....................','....................'],
      ['..............YY....','.............Y......','............YY..EE..','.....KK......KK.E...','.....KMKKKKKKMK.....','....KHHMMMMMMMMK....','....KMWWWMMWWWmK....','....KMKKKMMKKKmK....','....KMWWWAAWWWmK....','...KmKMPPPPPPMKmK...','...KmKMPmPPmPMKmK...','....KKmmPPPPmmKK....','.....KmmmmmmmmK.....','......KKKKKKKK......','......AA....AA......','....................','....................','....................','....................','....................'],
    ],
    sleep: [
      // Swoop loafing flat on its belly with wings tucked wide & clear sleeping owl face!
      ['....................','....................','....................','....................','....................','....................','....................','....................','....KK......KK......','...KMKKKKKKKKMK.....','..KHHMMMMMMMMMMKK...','.KMWWWMMWWWmMMMMMK..','.KMKKKMMKKKmMMMMMK..','.KQMMMAAMMMQmmmmmK..','.KKmmPPPPPPmmmmmKK..','..KmmmmmmmmmmmmmmK..','...KKKKKKKKKKKKKK...','....................','....................','....................'],
      ['....................','....................','....................','....................','....................','....................','....................','....KK......KK......','...KMKKKKKKKKMK.....','..KHHMMMMMMMMMMKK...','.KHHMMMMMMMMMMMMMK..','.KMWWWMMWWWmMMMMMK..','.KMKKKMMKKKmMMMMMK..','.KQMMMAAMMMQmmmmmK..','.KKmmPPPPPPmmmmmKK..','..KmmmmmmmmmmmmmmK..','...KKKKKKKKKKKKKK...','....................','....................','....................'],
    ],
  };

  const CHAR_SPRITES = {
    pip: PIP_SPRITES,
    spark: SPARK_SPRITES,
    bloop: BLOOP_SPRITES,
    tick: TICK_SPRITES,
    swoop: SWOOP_SPRITES,
  };

  // World-space mini props (12x12 pixel art drawn onto propCanvas when active)
  const WORLD_PROPS = {
    battery: [
      '....KKKK....',
      '...KYYYYK...',
      '..KKKKKKKK..',
      '..KMMMMMMK..',
      '..KMHHMMMK..',
      '..KMMMMMMK..',
      '..KmmMMmmK..',
      '..KmmmmmmK..',
      '..KKKKKKKK..',
      '............',
      '............',
      '............',
    ],
    donut: [
      '............',
      '...KKKKKK...',
      '..KQQQQQQK..',
      '.KQWQKKQYQK.',
      '.KQQK..KQQK.',
      '.KQCKKKKQQK.',
      '.KTTQQQQTTK.',
      '..KTTTTTTK..',
      '...KKKKKK...',
      '............',
      '............',
      '............',
    ],
    ball: [
      '............',
      '............',
      '....KKKK....',
      '...KCHHCK...',
      '..KCHWWCCK..',
      '..KCCCCCCK..',
      '...KCCmmK...',
      '....KKKK....',
      '............',
      '............',
      '............',
      '............',
    ],
    parachute: [
      '...KKKKKK...',
      '.KKCWWMWWKK.',
      'KCWWMMMWWWCK',
      'KCCMMMMMMCCK',
      'KKKKKKKKKKKK',
      '.K...KK...K.',
      '..K..KK..K..',
      '...K.KK.K...',
      '....KKKK....',
      '............',
      '............',
      '............',
    ],
    // Sizzling frying pan (2 frames: simmer + toss!)
    pan0: [
      '....W.......',
      '.....W..W...',
      '............',
      '....YYYY....',
      '...YYWWYY...',
      '..KKKKKKKK..',
      '.KSSDDDDSSKK',
      '..KKKKKKKKKK',
      '...O.YY.O...',
      '....OYYO....',
      '............',
      '............',
    ],
    pan1: [
      '.....YY.....',
      '....YWWY....',
      '..W..YY..W..',
      '............',
      '..KKKKKKKK..',
      '.KSSDDDDSSKK',
      '..KKKKKKKKKK',
      '............',
      '...O.OO.O...',
      '..OOYYYYOO..',
      '............',
      '............',
    ],
    // Blazing MegaCook golden wok (2 frames!)
    megapan0: [
      '..Y..OO..Y..',
      '...OOYYOO...',
      '..OYYWWYYO..',
      '...YWWWWY...',
      '.KKKKKKKKKK.',
      'KYYDDDDDDYYK',
      '.KKKKKKKKKKK',
      '..OOYYYYOO..',
      '.OYYWWWWYYO.',
      '..OOYYYYOO..',
      '............',
      '............',
    ],
    megapan1: [
      '.O..YYYY..O.',
      '..OYYWWYYO..',
      '.OYWW..WWYO.',
      '..OOYYYYOO..',
      '.KKKKKKKKKK.',
      'KYYWWWWWWYYK',
      '.KKKKKKKKKKK',
      '.OOYYYYYYOO.',
      '..OYWWWWYO..',
      '...OOYYOO...',
      '............',
      '............',
    ],
  };

  // 8x8 Mini-Critter Pixel Sprites (2 animation frames each!) for Swarm / Zerg / MegaCook
  const CRITTER_SPRITES = {
    drone: [
      [
        '.C....C.',
        'C.KKKK.C',
        '.KCCCCK.',
        '.KCWKCK.',
        '.KCCCCK.',
        '..KKKK..',
        '..Y..Y..',
        '........',
      ],
      [
        '........',
        '..KKKK..',
        'CKCCCCKC',
        '.KCWKCK.',
        '.KCCCCK.',
        '..KKKK..',
        '...YY...',
        '........',
      ],
    ],
    zergling: [
      [
        '.Q....Q.',
        '..KKKK..',
        '.KQQQQK.',
        'KQYKQYK.',
        '.KQQQQK.',
        '..KKKK..',
        '.K.KK.K.',
        'K......K',
      ],
      [
        'Q......Q',
        '..KKKK..',
        '.KQQQQK.',
        'KQYKQYK.',
        '.KQQQQK.',
        '..KKKK..',
        '..K..K..',
        '.K....K.',
      ],
    ],
    flamebit: [
      [
        '...OO...',
        '..OYYO..',
        '.OYWWYO.',
        '.OYKWYO.',
        '.OYYYYO.',
        '..OOOO..',
        '...YY...',
        '........',
      ],
      [
        '..O..Y..',
        '...OO...',
        '.OOYYOO.',
        '.OYWWYO.',
        '.OYKWYO.',
        '..OYYO..',
        '...OO...',
        '........',
      ],
    ],
  };

  // 20-wide Pixel Hat Overlays (rows 0..5, drawn on top of ANY character!)
  const HYPE_HATS = {
    chef: [
      [
        '......KK..KK........',
        '.....KWWKKWWK.......',
        '....KWWWWWWWWK......',
        '....KWWWWWWWWK......',
        '.....KYYYYYYK.......',
        '.....KKKKKKKK.......',
      ],
      [
        '.....KK..KK..W......',
        '....KWWKKWWK........',
        '....KWWWWWWWWK......',
        '....KWWWWWWWWK......',
        '.....KYYYYYYK.......',
        '.....KKKKKKKK.......',
      ],
    ],
    megachef: [
      [
        '....O.Y.OO.Y.O......',
        '.....KWWYYWWK.......',
        '....KWWWWWWWWK......',
        '....KWWYYYYWWK......',
        '.....KYYYYYYK.......',
        '.....KKKKKKKK.......',
      ],
      [
        '...Y.OO.YY.OO.Y.....',
        '....OKWWYYWWKO......',
        '....KWWWWWWWWK......',
        '....KWWYYYYWWK......',
        '.....KYYYYYYK.......',
        '.....KKKKKKKK.......',
      ],
    ],
    visor: [
      [
        '.........CC.........',
        '........KCCK........',
        '......KKKKKKKK......',
        '.....KCCWWWWCCK.....',
        '......KKKKKKKK......',
        '....................',
      ],
      [
        '........C..C........',
        '........KWWK........',
        '......KKKKKKKK......',
        '.....KWWCCCCWWK.....',
        '......KKKKKKKK......',
        '....................',
      ],
    ],
    zerg: [
      [
        '....QQ......QQ......',
        '.....KQ....QK.......',
        '......KQQQQK........',
        '.....KQQYYQQK.......',
        '......KKKKKK........',
        '....................',
      ],
      [
        '...QQ........QQ.....',
        '....KQ......QK......',
        '......KQQQQK........',
        '.....KQQWWQQK.......',
        '......KKKKKK........',
        '....................',
      ],
    ],
    commander: [
      [
        '....Y...YY...Y......',
        '....KY.KYYK.YK......',
        '....KYYKWWKYYK......',
        '....KYYYYYYYYK......',
        '.....KKKKKKKK.......',
        '....................',
      ],
      [
        '...C.Y..WW..Y.C.....',
        '....KY.KYYK.YK......',
        '....KYYKCCKYYK......',
        '....KYYYYYYYYK......',
        '.....KKKKKKKK.......',
        '....................',
      ],
    ],
  };

  // Pose fallback resolver: every character gets its native poses, falling back cleanly
  function getSpriteFrames(charId, pose) {
    const bank = CHAR_SPRITES[charId] || PIP_SPRITES;
    if (bank[pose]) return bank[pose];
    if (pose === 'fly' || pose === 'glide') return bank.jump || bank.idle;
    if (pose === 'crouch' || pose === 'land') return bank.crouch || bank.idle;
    if (pose === 'perch') return bank.perch || bank.idle;
    if (pose === 'wave') return bank.wave || bank.happy || bank.idle;
    if (pose === 'drag' || pose === 'startled') return bank.drag || bank.jump || bank.idle;
    if (pose === 'working') return bank.working || bank.pump || bank.happy || bank.idle;
    if (pose === 'paused') return bank.paused || bank.idle;
    if (pose === 'alert') return bank.alert || bank.kick || bank.push || bank.idle;
    if (pose === 'gift' || pose === 'trophy') return bank.gift || bank.happy || PIP_SPRITES[pose];
    if (pose === 'campfire' || pose === 'extinguish' || pose === 'coffee') return PIP_SPRITES[pose];
    if (pose === 'flip') return bank.flip || bank.jump || bank.idle;
    return bank.idle || PIP_SPRITES.idle;
  }

  let shellEl = null;
  let mainViewEl = null;
  let stageEl = null;
  let actorEl = null;
  let canvasEl = null;
  let ctx = null;
  let hitEl = null;
  let bubbleEl = null;
  let propCanvas = null;
  let propCtx = null;
  let portalInEl = null;
  let portalOutEl = null;
  let sparkNodes = [];
  let ghostNodes = [];
  let critterNodes = [];
  let zzzNodes = [];
  let onPrefChange = null;

  const reduceMotion = matchMedia('(prefers-reduced-motion: reduce)');

  const st = {
    initialized: false,
    enabled: true,
    theme: 'dark',
    character: 'pip',
    palette: 'chameleon',
    energy: 'lively',
    mini: false,
    obscured: false,
    loading: false,
    refreshFailed: false,
    dragging: false,
    activeTintHex: '',
    discoTint: '',

    // App reactive state
    hasExtraReset: false,
    extraResetPanelOpen: false,
    extraResetKinds: [],
    lowestPct: 100,
    alertThreshold: 0,
    hasFastPace: false,
    pausedCount: 0,
    minRingStage: null,
    workingProviders: [],
    workingRunCount: 0,
    empty: false,

    // Timed bursts
    refillUntil: 0,
    extraResetBurstUntil: 0,
    alertBurstUntil: 0,
    pokeUntil: 0,
    flipUntil: 0,
    chaosUntil: 0,
    pingUntil: 0,
    pingProvider: null,
    crouchTimer: null,
    landUntil: 0,
    hype: null, // { id, until, startedAt, sparkCd, propFrame }
    lastHypeId: '',
    critters: [], // [{ slotIdx, kind, phase, radius, speed, mode, x, y, vx, facing }]

    // Toybox & parkour active states
    stance: 'stand', // 'stand' | 'wall' | 'hang'
    wallSide: 'left',
    grab: null, // { pointerId, startX, startY, active, samples: [] }
    fall: null, // { vy, targetY, anchor }
    toss: null, // { vx, vy, bounces, maxBounces, startedAt }
    wallSlide: null, // { side, wallAnchor, phase, holdUntil, vy, targetY, sparkCd, chainZigZag }
    zigZag: null, // { queue: [] }
    shimmy: null, // { anchor, vx, until }
    portal: null, // { t, dur, sx, sy, tx, ty, dstAnchor, exited }
    dash: null, // { sx, tx, t, dur, anchor, ghostCd, skidded }
    swoop: null, // { sx, sy, tx, ty, t, dur, amp, wingCycles, onLand }
    parachute: null, // { x, y, targetY, targetAnchor, t }
    treat: null, // { kind, x, y, anchor, stage, stageUntil }
    keepy: null, // { bx, by, bvy, bounces, until }

    clickStreak: 0,
    lastPokeClickMs: 0,
    lastPointerUpMs: 0,

    // Position & rendering
    x: 120,
    y: 120,
    vx: 0,
    facing: 1,
    pose: 'idle',
    frame: 0,
    actorScale: 1,
    actorOpacity: 1,
    lastDrawKey: '',
    jump: null,
    anchor: null,
    lastActivityMs: Date.now(),
    nextActionAt: 0,
    hoverDodgeTimer: null,
    sparks: [],
    ghosts: [],
    zzz: [],
    zzzCd: 0,
    zzzCount: 0,
    bubbleText: '',
    bubbleTone: 'accent',
    bubbleUntil: 0,
    tourStep: 0,

    // Cached layout & exclusions
    layoutCache: null,
    layoutCacheAt: 0,
    shellRect: { left: 0, top: 0, width: 344, height: 380 },

    // Loop scheduling
    rafId: null,
    stepTimer: null,
    lastTickMs: 0,
    lastFrameStepMs: 0,
  };

  function backingScale() { return st.mini ? 1 : 2; }
  function displayPx() { return st.mini ? 32 : 40; }
  function footOffsetPx() { return Math.round((17 / GRID) * displayPx()); }
  function energyCfg() { return ENERGY_CFG[st.energy] || ENERGY_CFG.lively; }
  function charTrait() { return CHAR_TRAITS[st.character] || CHAR_TRAITS.pip; }

  function isActive() {
    return st.initialized && st.enabled && !st.obscured && !document.hidden;
  }

  function invalidateLayout() {
    st.layoutCache = null;
    st.layoutCacheAt = 0;
  }

  function clearMotionModes() {
    st.jump = null;
    st.fall = null;
    st.toss = null;
    st.wallSlide = null;
    st.zigZag = null;
    st.shimmy = null;
    st.portal = null;
    st.dash = null;
    st.swoop = null;
    st.parachute = null;
    st.keepy = null;
    st.actorScale = 1;
    st.actorOpacity = 1;
    st.stance = 'stand';
    if (st.crouchTimer !== null) {
      clearTimeout(st.crouchTimer);
      st.crouchTimer = null;
    }
    if (portalInEl) portalInEl.hidden = true;
    if (portalOutEl) portalOutEl.hidden = true;
    if (propCanvas && !st.treat && !(st.hype && HYPE_MODES[st.hype.id]?.prop)) propCanvas.hidden = true;
  }

  function clearHype() {
    st.hype = null;
    st.critters.length = 0;
    for (const c of critterNodes) c.el.hidden = true;
    if (propCanvas && !st.treat && !st.keepy && !st.parachute) propCanvas.hidden = true;
    st.lastDrawKey = '';
  }

  function stopLoops() {
    if (st.rafId !== null) {
      cancelAnimationFrame(st.rafId);
      st.rafId = null;
    }
    if (st.stepTimer !== null) {
      clearTimeout(st.stepTimer);
      st.stepTimer = null;
    }
    if (st.crouchTimer !== null) {
      clearTimeout(st.crouchTimer);
      st.crouchTimer = null;
    }
    if (st.hoverDodgeTimer !== null) {
      clearTimeout(st.hoverDodgeTimer);
      st.hoverDodgeTimer = null;
    }
  }

  function clearVisualPools() {
    st.sparks.length = 0;
    st.ghosts.length = 0;
    st.critters.length = 0;
    st.zzz.length = 0;
    for (const n of sparkNodes) n.hidden = true;
    for (const g of ghostNodes) g.el.hidden = true;
    for (const c of critterNodes) c.el.hidden = true;
    for (const z of zzzNodes) z.hidden = true;
    if (portalInEl) portalInEl.hidden = true;
    if (portalOutEl) portalOutEl.hidden = true;
    if (propCanvas) propCanvas.hidden = true;
  }

  // =========================================================================
  // Strict Exclusion-Zone & Safe-Lane Geometry Solver
  // =========================================================================
  function collectExclusions(sr) {
    const rects = [];
    if (!shellEl) return rects;
    const nodes = shellEl.querySelectorAll(EXCLUSION_SELECTOR);
    for (let i = 0; i < nodes.length; i++) {
      const r = nodes[i].getBoundingClientRect();
      if (r.width < 1 || r.height < 1) continue;
      const l = r.left - sr.left;
      const t = r.top - sr.top;
      const ri = r.right - sr.left;
      const b = r.bottom - sr.top;
      if (b < 0 || t > sr.height || ri < 0 || l > sr.width) continue;
      rects.push({ l, t, r: ri, b });
    }
    return rects;
  }

  function subtract1D(domainLeft, domainRight, intervals, minWidth) {
    if (domainRight - domainLeft < minWidth) return [];
    if (!intervals.length) return [{ left: Math.ceil(domainLeft), right: Math.floor(domainRight) }];
    intervals.sort((a, b) => a[0] - b[0]);
    const merged = [intervals[0]];
    for (let i = 1; i < intervals.length; i++) {
      const prev = merged[merged.length - 1];
      if (intervals[i][0] <= prev[1]) {
        if (intervals[i][1] > prev[1]) prev[1] = intervals[i][1];
      } else {
        merged.push(intervals[i]);
      }
    }
    const safe = [];
    let cursor = domainLeft;
    for (let i = 0; i < merged.length; i++) {
      const [ml, mr] = merged[i];
      if (ml - cursor >= minWidth) safe.push({ left: Math.ceil(cursor), right: Math.floor(ml) });
      if (mr > cursor) cursor = mr;
    }
    if (domainRight - cursor >= minWidth) safe.push({ left: Math.ceil(cursor), right: Math.floor(domainRight) });
    return safe;
  }

  function computeSafeHorizSpans(domainLeft, domainRight, y, stance, exclusions, minWidth) {
    const px = displayPx();
    const halfW = Math.ceil(px / 2);
    const expandX = halfW + 2;
    const footOff = footOffsetPx();
    const bandTop = stance === 'hang' ? (y - 2) : (y - footOff - 2);
    const bandBottom = stance === 'hang' ? (y + Math.round(px * 0.82) + 2) : (y + (px - footOff) + 2);
    const forbidden = [];
    for (let i = 0; i < exclusions.length; i++) {
      const e = exclusions[i];
      if (e.b <= bandTop || e.t >= bandBottom) continue;
      const fl = e.l - expandX;
      const fr = e.r + expandX;
      if (fr <= domainLeft || fl >= domainRight) continue;
      forbidden.push([Math.max(domainLeft, fl), Math.min(domainRight, fr)]);
    }
    return subtract1D(domainLeft, domainRight, forbidden, minWidth || 4);
  }

  function computeSafeWallSpans(side, wallTop, wallBottom, sw, exclusions) {
    const px = displayPx();
    const wallW = Math.ceil(px * 0.44);
    const bandL = side === 'left' ? 2 : (sw - 2 - wallW);
    const bandR = side === 'left' ? (2 + wallW) : (sw - 2);
    const footOff = footOffsetPx();
    const vForbidden = [];
    for (let i = 0; i < exclusions.length; i++) {
      const e = exclusions[i];
      if (e.r <= bandL - 1 || e.l >= bandR + 1) continue;
      const ft = e.t - (px - footOff) - 2;
      const fb = e.b + footOff + 2;
      if (fb <= wallTop || ft >= wallBottom) continue;
      vForbidden.push([Math.max(wallTop, ft), Math.min(wallBottom, fb)]);
    }
    return subtract1D(wallTop, wallBottom, vForbidden, 12);
  }

  function cardTintFor(el) {
    const card = el && el.closest ? el.closest('.provider-card[data-provider-id]') : null;
    if (!card) return '';
    const inlineTint = card.style.getPropertyValue('--prov-tint').trim();
    if (inlineTint) return inlineTint;
    return PROVIDER_TINTS[card.dataset.providerId] || '';
  }

  function getLayout(forceFresh) {
    const now = Date.now();
    if (!forceFresh && st.layoutCache && now - st.layoutCacheAt < LAYOUT_CACHE_MS) {
      return st.layoutCache;
    }
    const px = displayPx();
    const half = Math.ceil(px / 2);
    const minFootY = footOffsetPx() + 3;
    const sr = shellEl ? shellEl.getBoundingClientRect() : { left: 0, top: 0, width: 344, height: 380 };
    st.shellRect = sr;
    const mr = mainViewEl ? mainViewEl.getBoundingClientRect() : sr;
    const bounds = {
      left: Math.max(EDGE_INSET + half - 2, Math.round(mr.left - sr.left) + half),
      right: Math.min(sr.width - EDGE_INSET - half + 2, Math.round(mr.right - sr.left) - half),
      top: Math.max(minFootY, Math.round(mr.top - sr.top) - 2),
      bottom: Math.min(sr.height - 4, Math.round(mr.bottom - sr.top) - 2),
      minFootY,
      sw: sr.width,
      sh: sr.height,
    };
    if (bounds.right < bounds.left + 8) bounds.right = bounds.left + 8;
    if (bounds.bottom < bounds.top + 8) bounds.bottom = bounds.top + 8;

    const exclusions = collectExclusions(sr);
    const topbarEl = shellEl ? shellEl.querySelector('.topbar') : null;
    const tbBottom = topbarEl ? Math.round(topbarEl.getBoundingClientRect().bottom - sr.top) : 34;

    const layout = {
      bounds,
      tbBottom,
      exclusions,
      topbar: [],
      floor: [],
      walls: [],
      folds: [],
      ceilings: [],
      bars: [],
      working: null,
      workingBars: [],
      alert: null,
      paused: null,
      reset: null,
      refill: null,
      ping: null,
    };

    // 1. Topbar Runway (subtracting brand logo, title, sync meta, release pill, toolbar actions!)
    const tbY = Math.max(minFootY, tbBottom - 2);
    const tbSpans = computeSafeHorizSpans(half + 4, sr.width - half - 4, tbY, 'stand', exclusions, 6);
    for (const sp of tbSpans) {
      layout.topbar.push({ left: sp.left, right: sp.right, y: tbY, kind: 'topbar', stance: 'stand', tintHex: '' });
    }

    // 2. Bottom Floor Stage (strictly subtracting any bottom-row timers!)
    const floorSpans = computeSafeHorizSpans(bounds.left, bounds.right, bounds.bottom, 'stand', exclusions, 6);
    for (const sp of floorSpans) {
      layout.floor.push({ left: sp.left, right: sp.right, y: bounds.bottom, kind: 'floor', stance: 'stand', tintHex: '' });
    }
    // Always guarantee at least 1 fallback floor/topbar anchor even in ultra-cramped windows
    if (!layout.floor.length && !layout.topbar.length) {
      layout.floor.push({ left: bounds.left, right: bounds.right, y: bounds.bottom, kind: 'floor', stance: 'stand', tintHex: '' });
    }

    // 3. Left & Right Inner Window Walls (100% timer-free vertical parkour rails!)
    const wallTop = Math.max(minFootY + 4, tbBottom + Math.round(px * 0.45));
    const wallBottom = bounds.bottom - 4;
    if (wallBottom - wallTop >= 18) {
      for (const side of ['left', 'right']) {
        const x = side === 'left' ? (half + 2) : Math.round(sr.width - half - 2);
        const spans = computeSafeWallSpans(side, wallTop, wallBottom, sr.width, exclusions);
        // Even if Mini mode has tight gutters, the extreme outer 4px rim is safe for slim wall-cling
        const list = spans.length ? spans : [{ left: wallTop, right: wallBottom }];
        for (const sp of list) {
          layout.walls.push({
            side,
            x,
            left: x,
            right: x,
            topY: sp.left,
            bottomY: sp.right,
            y: Math.round((sp.left + sp.right) / 2),
            kind: 'wall',
            stance: 'wall',
            tintHex: '',
          });
        }
      }
    }

    // 4. Ceiling / Underside Hang under topbar
    const ceilSpans = computeSafeHorizSpans(bounds.left, bounds.right, tbBottom + 1, 'hang', exclusions, 14);
    for (const sp of ceilSpans) {
      layout.ceilings.push({ left: sp.left, right: sp.right, y: tbBottom + 1, kind: 'ceiling', stance: 'hang', tintHex: '' });
    }

    if (shellEl) {
      // 5. Inter-card Folds (between consecutive provider cards)
      const cards = Array.from(shellEl.querySelectorAll('.provider-card'));
      for (let i = 0; i < cards.length - 1; i++) {
        const r1 = cards[i].getBoundingClientRect();
        const r2 = cards[i + 1].getBoundingClientRect();
        if (r1.height < 4 || r2.height < 4) continue;
        const fy = Math.round(((r1.bottom + r2.top) / 2) - sr.top);
        if (fy < minFootY || fy > bounds.bottom) continue;
        const spans = computeSafeHorizSpans(bounds.left, bounds.right, fy, 'stand', exclusions, 10);
        const tint = cardTintFor(cards[i + 1]);
        for (const sp of spans) {
          layout.folds.push({ left: sp.left, right: sp.right, y: fy, kind: 'fold', stance: 'stand', tintHex: tint });
        }
      }

      // 6. Bar Safe Spans (ONLY non-text spans clear of .bucket-reset / .bucket-pct!)
      shellEl.querySelectorAll('.bucket-row.has-bar .meter-track').forEach((bar) => {
        const r = bar.getBoundingClientRect();
        if (r.width < 20 || r.height < 1) return;
        const by = Math.round(r.top - sr.top) + 1;
        if (by < minFootY || by > bounds.bottom) return;
        const bl = Math.max(bounds.left, Math.round(r.left - sr.left) + 4);
        const br = Math.min(bounds.right, Math.round(r.right - sr.left) - 4);
        const spans = computeSafeHorizSpans(bl, br, by, 'stand', exclusions, 6);
        const tint = cardTintFor(bar);
        for (const sp of spans) {
          layout.bars.push({ left: sp.left, right: sp.right, y: by, kind: 'bar', stance: 'stand', tintHex: tint });
        }
      });

      // 7. Contextual Target Anchors (always routed strictly to the EXACT working account!)
      const pickEntityBar = (root) =>
        root.querySelector('.bucket-row.has-bar:not(.is-pending) .meter-track') ||
        root.querySelector('.meter-track');

      const workingEntities = Array.from(shellEl.querySelectorAll('.account-entity.is-working'));
      for (const ent of workingEntities) {
        if (ent.classList.contains('weekly-paused')) continue;
        const bar = pickEntityBar(ent);
        if (!bar) continue;
        const target = resolveBarTarget(bar, sr, bounds, exclusions, layout);
        if (target) {
          target.accountId = `${ent.dataset.providerType || ''}:${ent.dataset.accountKey || ent.dataset.accountCardId || ''}`;
          layout.workingBars.push(target);
        }
      }
      if (!workingEntities.length) {
        shellEl.querySelectorAll('.provider-card.is-working[data-provider-id]').forEach((card) => {
          if (card.querySelector('.account-entity')) return;
          const bar = pickEntityBar(card);
          if (!bar) return;
          const target = resolveBarTarget(bar, sr, bounds, exclusions, layout);
          if (target) {
            target.accountId = card.dataset.providerId;
            layout.workingBars.push(target);
          }
        });
      }
      layout.working = layout.workingBars[0] || null;

      const critBar = shellEl.querySelector('.bucket-row.lvl-crit .meter-track, .bucket-row.lvl-warn .meter-track');
      if (critBar) {
        layout.alert = resolveBarTarget(critBar, sr, bounds, exclusions, layout);
      }

      const pausedCard = shellEl.querySelector('.account-entity.weekly-paused');
      if (pausedCard) {
        const pr = pausedCard.getBoundingClientRect();
        const py = Math.max(minFootY, Math.min(bounds.bottom, Math.round((pr.top + pr.bottom) / 2 - sr.top)));
        const tint = cardTintFor(pausedCard);
        // Prefer safe flank on same row, else nearest wall rail at paused row's height!
        const flankSpans = computeSafeHorizSpans(bounds.left, bounds.right, py, 'stand', exclusions, 6);
        if (flankSpans.length) {
          const sp = flankSpans[0];
          layout.paused = { left: sp.left, right: sp.right, y: py, kind: 'paused', stance: 'stand', tintHex: tint, targetX: sp.left };
        } else if (layout.walls.length) {
          const w = layout.walls[0];
          const wy = Math.max(w.topY, Math.min(w.bottomY, py));
          layout.paused = { left: w.x, right: w.x, y: wy, kind: 'wall', stance: 'wall', side: w.side, tintHex: tint, targetX: w.x };
        }
      }

      // Extra Resets anchor (topbar runway near clock icon, or wall beside #reset-rows)
      if (layout.topbar.length) {
        const tbSpan = layout.topbar[layout.topbar.length - 1];
        layout.reset = { left: tbSpan.left, right: tbSpan.right, y: tbSpan.y, kind: 'topbar', stance: 'stand', tintHex: '' };
      }

      // Refill celebration footer
      const refillGift = shellEl.querySelector('.refill-footer .refill-gift');
      if (refillGift) {
        const rr = refillGift.getBoundingClientRect();
        if (rr.width > 20) {
          const ry = Math.max(minFootY, Math.min(sr.height - 6, Math.round(rr.top - sr.top) + 2));
          layout.refill = {
            left: Math.max(bounds.left, Math.round(rr.left - sr.left) + 12),
            right: Math.min(bounds.right, Math.round(rr.right - sr.left) - 12),
            y: ry,
            kind: 'refill',
            stance: 'stand',
            tintHex: '',
          };
        }
      }

      if (st.pingProvider) {
        const pCard = shellEl.querySelector(`.provider-card[data-provider-id="${CSS.escape(st.pingProvider)}"]`);
        if (pCard && layout.walls.length) {
          const pr = pCard.getBoundingClientRect();
          const py = Math.round((pr.top + pr.bottom) / 2 - sr.top);
          const w = layout.walls[layout.walls.length - 1];
          layout.ping = { left: w.x, right: w.x, y: Math.max(w.topY, Math.min(w.bottomY, py)), kind: 'wall', stance: 'wall', side: w.side, tintHex: cardTintFor(pCard) };
        }
      }
    }

    st.layoutCache = layout;
    st.layoutCacheAt = now;
    return layout;
  }

  function resolveBarTarget(barEl, sr, bounds, exclusions, layout) {
    const r = barEl.getBoundingClientRect();
    if (r.width < 12) return null;
    const by = Math.max(bounds.minFootY, Math.min(bounds.bottom, Math.round(r.top - sr.top) + 1));
    const fill = barEl.querySelector('.meter-fill');
    const fr = fill ? fill.getBoundingClientRect() : r;
    const edgeX = Math.max(bounds.left, Math.min(bounds.right, Math.round(fr.right - sr.left)));
    const tint = cardTintFor(barEl);

    // 1. Try exact non-text safe span right on the bar!
    const bl = Math.max(bounds.left, Math.round(r.left - sr.left) + 4);
    const br = Math.min(bounds.right, Math.round(r.right - sr.left) - 4);
    const spans = computeSafeHorizSpans(bl, br, by, 'stand', exclusions, 4);
    if (spans.length) {
      let best = spans[0];
      let bestD = Infinity;
      for (const sp of spans) {
        const cx = Math.max(sp.left, Math.min(sp.right, edgeX));
        const d = Math.abs(cx - edgeX);
        if (d < bestD) { bestD = d; best = sp; }
      }
      return {
        left: best.left,
        right: best.right,
        y: by,
        targetX: Math.max(best.left, Math.min(best.right, edgeX)),
        kind: 'bar',
        stance: 'stand',
        tintHex: tint,
      };
    }

    // 2. If Mini row is cramped above the bar, allow pumping directly on the EXACT working account's bar fill edge,
    //    otherwise snap cleanly to the nearest Wall rail / Topbar / Floor aligned with it!
    const entity = barEl.closest('.account-entity');
    const isWorking = entity
      ? entity.classList.contains('is-working')
      : Boolean(barEl.closest('.provider-card.is-working'));
    if (isWorking) {
      return {
        left: bl,
        right: br,
        y: by,
        targetX: Math.max(bl, Math.min(br, edgeX)),
        kind: 'bar',
        stance: 'stand',
        tintHex: tint,
      };
    }

    if (layout.walls.length) {
      const w = edgeX < bounds.sw / 2 ? layout.walls[0] : layout.walls[layout.walls.length - 1];
      const wy = Math.max(w.topY, Math.min(w.bottomY, by));
      return { left: w.x, right: w.x, y: wy, targetX: w.x, kind: 'wall', stance: 'wall', side: w.side, tintHex: tint };
    }
    if (layout.topbar.length) {
      const sp = layout.topbar[0];
      return { left: sp.left, right: sp.right, y: sp.y, targetX: Math.max(sp.left, Math.min(sp.right, edgeX)), kind: 'topbar', stance: 'stand', tintHex: tint };
    }
    return null;
  }

  function isPositionSafe(x, y, stance, layout) {
    if (stance === 'wall') return true;
    const px = displayPx();
    const halfW = Math.ceil(px / 2);
    const footOff = footOffsetPx();
    const l = x - halfW;
    const r = x + halfW;
    const t = stance === 'hang' ? y : (y - footOff);
    const b = stance === 'hang' ? (y + Math.round(px * 0.82)) : (y + (px - footOff));
    for (let i = 0; i < layout.exclusions.length; i++) {
      const e = layout.exclusions[i];
      if (r > e.l + 1 && l < e.r - 1 && b > e.t + 1 && t < e.b - 1) return false;
    }
    return true;
  }

  function findNearestSafeLanding(x, y, layout, excludeCeilings) {
    const candidates = [
      ...layout.topbar,
      ...layout.floor,
      ...layout.walls,
      ...layout.folds,
      ...layout.bars,
      ...(excludeCeilings ? [] : layout.ceilings),
    ];
    let best = null;
    let bestScore = Infinity;
    for (const a of candidates) {
      let cx, cy;
      if (a.stance === 'wall') {
        cx = a.x;
        cy = Math.max(a.topY, Math.min(a.bottomY, y));
      } else {
        cx = Math.max(a.left, Math.min(a.right, x));
        cy = a.y;
      }
      const bonus = (a.kind === 'topbar' || a.kind === 'floor' || a.kind === 'wall') ? -14 : 0;
      const d = Math.hypot(cx - x, cy - y) + bonus;
      if (d < bestScore) {
        bestScore = d;
        best = { x: cx, y: cy, anchor: a, stance: a.stance || 'stand' };
      }
    }
    return best || {
      x: Math.max(layout.bounds.left, Math.min(layout.bounds.right, x)),
      y: layout.bounds.bottom,
      anchor: { left: layout.bounds.left, right: layout.bounds.right, y: layout.bounds.bottom, kind: 'floor', stance: 'stand', tintHex: '' },
      stance: 'stand',
    };
  }

  function applyAnchorTint(anchor) {
    const nextTint = (anchor && anchor.tintHex) || '';
    if (st.palette === 'chameleon' && nextTint !== st.activeTintHex) {
      const prevPal = resolvePalette(st.palette, st.theme, st.activeTintHex, '');
      st.activeTintHex = nextTint;
      st.lastDrawKey = '';
      const nextPal = resolvePalette(st.palette, st.theme, st.activeTintHex, '');
      if (stageEl) {
        if (nextTint) stageEl.style.setProperty('--mascot-accent', nextPal.M);
        else stageEl.style.removeProperty('--mascot-accent');
      }
      spawnSparks(st.x, st.y, 4, [prevPal.M, nextPal.M, nextPal.H], 'spark');
    } else if (st.palette !== 'chameleon') {
      st.activeTintHex = '';
      const pal = resolvePalette(st.palette, st.theme, '', '');
      if (stageEl) stageEl.style.setProperty('--mascot-accent', pal.M);
    }
  }

  // =========================================================================
  // Bubbles, Particles, Afterimages & World Props
  // =========================================================================
  function updateBubbleAlignment() {
    if (!bubbleEl || !shellEl) return;
    const layout = getLayout(false);
    const w = layout.bounds.sw || 344;
    const topPx = Math.round(st.y - footOffsetPx());

    if (st.stance === 'wall') {
      delete bubbleEl.dataset.align;
      bubbleEl.dataset.pos = st.wallSide === 'left' ? 'side-right' : 'side-left';
      return;
    }

    if (st.y <= layout.tbBottom + 8) {
      delete bubbleEl.dataset.align;
      const half = Math.ceil(displayPx() / 2);
      const tb = layout.topbar[0];
      const roomR = tb ? (tb.right + half - (st.x + half)) : (w - st.x);
      const roomL = tb ? ((st.x - half) - (tb.left - half)) : st.x;
      bubbleEl.dataset.pos = (roomR >= 44 || roomR >= roomL) ? 'side-right' : 'side-left';
      return;
    }

    if (st.x < 86) bubbleEl.dataset.align = 'left';
    else if (st.x > w - 86) bubbleEl.dataset.align = 'right';
    else delete bubbleEl.dataset.align;

    if (topPx < 26) bubbleEl.dataset.pos = 'below';
    else delete bubbleEl.dataset.pos;
  }

  function showBubble(text, tone, durationMs) {
    if (!bubbleEl) return;
    if (!text) {
      st.bubbleText = '';
      st.bubbleUntil = 0;
      bubbleEl.hidden = true;
      return;
    }
    st.bubbleText = text;
    st.bubbleTone = tone || 'accent';
    st.bubbleUntil = Date.now() + (durationMs || 2000);
    bubbleEl.textContent = text;
    bubbleEl.dataset.tone = st.bubbleTone;
    updateBubbleAlignment();
    bubbleEl.hidden = false;
  }

  function spawnSparks(x, y, count, customColors, preset) {
    if (reduceMotion.matches || !isActive()) return;
    const pal = resolvePalette(st.palette, st.theme, st.activeTintHex, st.discoTint);
    const colors = customColors || pal.sparks;
    const n = Math.min(count || 7, SPARK_POOL_SIZE);
    const kind = preset || 'spark';
    for (let i = 0; i < n; i++) {
      if (st.sparks.length >= SPARK_POOL_SIZE) st.sparks.shift();
      let vx, vy, gy, life;
      if (kind === 'spray') {
        vx = st.facing * (55 + Math.random() * 55);
        vy = (Math.random() - 0.5) * 32;
        gy = 35;
        life = 0.35 + Math.random() * 0.25;
      } else if (kind === 'rise') {
        vx = (Math.random() - 0.5) * 18;
        vy = -(20 + Math.random() * 24);
        gy = -28;
        life = 0.55 + Math.random() * 0.45;
      } else if (kind === 'confetti') {
        const ang = -Math.PI * (0.08 + Math.random() * 0.84);
        const spd = 42 + Math.random() * 78;
        vx = Math.cos(ang) * spd;
        vy = Math.sin(ang) * spd - 18;
        gy = 95;
        life = 0.75 + Math.random() * 0.55;
      } else {
        const ang = -Math.PI * (0.1 + Math.random() * 0.8);
        const spd = 28 + Math.random() * 64;
        vx = Math.cos(ang) * spd + (Math.random() - 0.5) * 20;
        vy = Math.sin(ang) * spd - 14;
        gy = 175;
        life = 0.38 + Math.random() * 0.4;
      }
      st.sparks.push({
        x,
        y: y - Math.round(displayPx() * 0.45),
        vx,
        vy,
        gy,
        kind,
        color: colors[i % colors.length],
        life,
        maxLife: life,
      });
    }
    ensureLoop();
  }

  function spawnDust(x, y) {
    if (reduceMotion.matches || !isActive()) return;
    const pal = resolvePalette(st.palette, st.theme, st.activeTintHex, '');
    for (let i = 0; i < 4; i++) {
      if (st.sparks.length >= SPARK_POOL_SIZE) st.sparks.shift();
      const dir = i % 2 === 0 ? -1 : 1;
      st.sparks.push({
        x: x + dir * (4 + Math.random() * 4),
        y: y - 2,
        vx: dir * (16 + Math.random() * 18),
        vy: -(8 + Math.random() * 12),
        gy: 140,
        kind: 'spark',
        color: pal.dust[i % pal.dust.length],
        life: 0.24 + Math.random() * 0.14,
        maxLife: 0.38,
      });
    }
    ensureLoop();
  }

  function stampGhost() {
    const maxG = st.mini ? 0 : energyCfg().maxGhosts;
    if (maxG <= 0 || reduceMotion.matches || !canvasEl || !ghostNodes.length) return;
    const slotIdx = st.ghosts.length % Math.min(maxG, ghostNodes.length);
    const slot = ghostNodes[slotIdx];
    const px = displayPx();
    const sw = st.shellRect.width || 344;
    const sh = st.shellRect.height || 380;
    const left = Math.max(2, Math.min(sw - px - 2, Math.round(st.x - px / 2)));
    const top = Math.max(2, Math.min(sh - px - 2, Math.round(st.y - footOffsetPx())));
    if (slot.el.width !== canvasEl.width) {
      slot.el.width = canvasEl.width;
      slot.el.height = canvasEl.height;
      slot.ctx.imageSmoothingEnabled = false;
    }
    slot.ctx.clearRect(0, 0, slot.el.width, slot.el.height);
    slot.ctx.drawImage(canvasEl, 0, 0);
    slot.el.style.transform = `translate(${left}px, ${top}px)`;
    slot.el.style.opacity = '0.45';
    slot.el.hidden = false;
    // Update or add active ghost entry
    const existing = st.ghosts.find((g) => g.slotIdx === slotIdx);
    if (existing) existing.alpha = 0.45;
    else st.ghosts.push({ slotIdx, alpha: 0.45 });
  }

  function drawWorldProp(kind, wx, wy) {
    if (!propCanvas || !propCtx) return;
    const grid = WORLD_PROPS[kind];
    if (!grid) { propCanvas.hidden = true; return; }
    const pal = resolvePalette(st.palette, st.theme, st.activeTintHex, '');
    const pScale = st.mini ? 1 : 2;
    const pPx = 12 * pScale;
    if (propCanvas.width !== pPx) {
      propCanvas.width = pPx;
      propCanvas.height = pPx;
      propCtx.imageSmoothingEnabled = false;
    }
    propCtx.clearRect(0, 0, pPx, pPx);
    for (let r = 0; r < 12; r++) {
      const line = grid[r];
      for (let c = 0; c < 12; c++) {
        const ch = line[c];
        if (ch === '.') continue;
        const col = pal[ch];
        if (!col) continue;
        propCtx.fillStyle = col;
        propCtx.fillRect(c * pScale, r * pScale, pScale, pScale);
      }
    }
    const disp = st.mini ? 20 : 24;
    propCanvas.style.transform = `translate(${Math.round(wx - disp / 2)}px, ${Math.round(wy - disp)}px)`;
    propCanvas.hidden = false;
  }

  function pickHypeMode(pool) {
    const list = (pool && pool.length) ? pool : HYPE_ALL_POOL;
    const filtered = list.length > 1 ? list.filter((id) => id !== st.lastHypeId) : list;
    const chosen = filtered[Math.floor(Math.random() * filtered.length)] || list[0];
    st.lastHypeId = chosen;
    return chosen;
  }

  function spawnHypeCritters(modeCfg) {
    st.critters.length = 0;
    for (const c of critterNodes) c.el.hidden = true;
    if (!modeCfg || !modeCfg.critter || !modeCfg.critterCount || reduceMotion.matches || !critterNodes.length) return;
    const count = Math.min(modeCfg.critterCount, critterNodes.length);
    for (let i = 0; i < count; i++) {
      let kind = modeCfg.critter;
      if (kind === 'mixed') kind = (i % 2 === 0) ? 'drone' : 'zergling';
      const isRush = kind === 'zergling' && (modeCfg.id === 'zerg' || (modeCfg.id === 'megaswarm' && i % 2 === 1));
      const baseR = st.mini ? 16 : 24;
      st.critters.push({
        slotIdx: i,
        kind,
        mode: isRush ? 'rush' : 'orbit',
        phase: (i / count) * Math.PI * 2,
        radius: baseR + (i % 2) * (st.mini ? 5 : 8),
        speed: (kind === 'flamebit' ? 4.4 : kind === 'zergling' ? 5.2 : 3.8) * (i % 2 === 0 ? 1 : -1),
        x: st.x,
        y: st.y - 10,
        offsetX: (i - (count - 1) / 2) * (st.mini ? 10 : 14),
        facing: i % 2 === 0 ? 1 : -1,
        drawKey: '',
      });
    }
  }

  function drawCritter(slot, kind, frameIdx, facing, pal) {
    if (!slot || !slot.ctx) return;
    const frames = CRITTER_SPRITES[kind] || CRITTER_SPRITES.drone;
    const grid = frames[frameIdx % frames.length];
    const scale = st.mini ? 1 : 2;
    const px = 8 * scale;
    if (slot.el.width !== px) {
      slot.el.width = px;
      slot.el.height = px;
      slot.ctx.imageSmoothingEnabled = false;
    }
    slot.ctx.clearRect(0, 0, px, px);
    for (let r = 0; r < 8; r++) {
      const line = grid[r];
      for (let c = 0; c < 8; c++) {
        const ch = line[c];
        if (ch === '.') continue;
        const col = pal[ch];
        if (!col) continue;
        const dc = facing === -1 ? (7 - c) : c;
        slot.ctx.fillStyle = col;
        slot.ctx.fillRect(dc * scale, r * scale, scale, scale);
      }
    }
  }

  function renderCritters(nowPerf) {
    if (!critterNodes.length) return;
    const sw = st.shellRect.width || 344;
    const sh = st.shellRect.height || 380;
    const disp = st.mini ? 14 : 16;
    const pal = resolvePalette(st.palette, st.theme, st.activeTintHex, st.discoTint);
    const frameIdx = Math.floor(nowPerf / 110) % 2;

    for (let i = 0; i < critterNodes.length; i++) {
      const cr = st.critters[i];
      const slot = critterNodes[i];
      if (!cr) { slot.el.hidden = true; continue; }
      const dKey = `${cr.kind}|${frameIdx}|${cr.facing}|${st.mini}|${st.theme}|${st.palette}|${st.activeTintHex}|${st.discoTint}`;
      if (cr.drawKey !== dKey) {
        cr.drawKey = dKey;
        drawCritter(slot, cr.kind, frameIdx, cr.facing, pal);
      }
      const cx = Math.max(2, Math.min(sw - disp - 2, Math.round(cr.x - disp / 2)));
      const cy = Math.max(2, Math.min(sh - disp - 2, Math.round(cr.y - disp / 2)));
      slot.el.hidden = false;
      slot.el.style.transform = `translate(${cx}px, ${cy}px)`;
    }
  }

  function triggerHype(modeId, opts) {
    const cfg = HYPE_MODES[modeId] || HYPE_MODES.cook;
    const now = Date.now();
    st.lastActivityMs = now;
    st.lastHypeId = cfg.id;
    const dur = (opts && opts.durMs) || cfg.durMs;
    st.hype = {
      id: cfg.id,
      startedAt: now,
      until: now + dur,
      sparkCd: 0.14,
      propFrame: 0,
    };
    st.lastDrawKey = '';
    showBubble(cfg.label, cfg.tone, Math.min(dur, 2600));
    spawnSparks(st.x, st.y, cfg.mega ? 14 : 9, cfg.sparks, cfg.sparkKind);
    spawnHypeCritters(cfg);
    if (cfg.mega && !reduceMotion.matches) stampGhost();
    if (!opts || !opts.keepPose) {
      st.pose = 'pump';
      st.frame = 0;
    }
    renderActor();
    ensureLoop();
  }

  // =========================================================================
  // Parkour & Movement Starters
  // =========================================================================
  function startJumpNow(tx, ty, anchor, onLand, opts) {
    const layout = getLayout(false);
    const bounds = layout.bounds;
    const cy = Math.max(bounds.minFootY, Math.min(bounds.bottom, Math.round(ty)));
    const cx = Math.max(bounds.left, Math.min(bounds.right, Math.round(tx)));

    if (reduceMotion.matches) {
      clearMotionModes();
      st.x = cx;
      st.y = cy;
      st.anchor = anchor || st.anchor;
      st.stance = (anchor && anchor.stance) || 'stand';
      applyAnchorTint(anchor);
      if (onLand) onLand();
      renderActor();
      return;
    }

    // Swoop the Owl flies in smooth S-curve swoops instead of plain hops!
    if (charTrait().canFly && !(opts && opts.forceHop) && !(opts && opts.flip) && Math.hypot(cx - st.x, cy - st.y) > 24) {
      startSwoop(cx, cy, anchor, onLand);
      return;
    }

    const dist = Math.hypot(cx - st.x, cy - st.y);
    if (dist < 6 && !(opts && opts.forceHop)) {
      st.x = cx;
      st.y = cy;
      st.anchor = anchor || st.anchor;
      st.stance = (anchor && anchor.stance) || 'stand';
      applyAnchorTint(anchor);
      st.jump = null;
      if (onLand) onLand();
      renderActor();
      return;
    }

    st.stance = 'stand';
    st.facing = cx >= st.x ? 1 : -1;
    st.pose = (opts && opts.flip) ? 'flip' : 'jump';
    st.frame = 0;
    st.vx = 0;
    const midY = (st.y + cy) / 2;
    const maxSafeArc = Math.max(6, Math.floor(midY - bounds.minFootY));
    const desiredArc = ((opts && opts.arc) || Math.max(16, Math.min(40, dist * 0.24 + 14))) * charTrait().arcMul;
    st.jump = {
      sx: st.x,
      sy: st.y,
      tx: cx,
      ty: cy,
      t: 0,
      dur: (opts && opts.dur) || Math.max(0.26, Math.min(0.56, dist / 340 + 0.2)),
      arc: Math.min(desiredArc, maxSafeArc),
      isFlip: Boolean(opts && opts.flip),
      ghostCd: 0,
      onLand: () => {
        st.anchor = anchor || st.anchor;
        st.stance = (anchor && anchor.stance) || 'stand';
        if (st.stance === 'wall' && anchor && anchor.side) {
          st.wallSide = anchor.side;
          st.facing = anchor.side === 'left' ? 1 : -1;
        }
        applyAnchorTint(anchor);
        st.landUntil = Date.now() + (st.character === 'bloop' ? 190 : 120);
        if (st.stance === 'stand') spawnDust(st.x, st.y);
        if (onLand) onLand();
      },
    };
    ensureLoop();
  }

  function jumpTo(tx, ty, anchor, onLand, opts) {
    if (st.crouchTimer !== null) {
      clearTimeout(st.crouchTimer);
      st.crouchTimer = null;
    }
    const cMs = charTrait().crouchMs;
    if (reduceMotion.matches || cMs === 0 || (opts && opts.instant)) {
      startJumpNow(tx, ty, anchor, onLand, opts);
      return;
    }
    st.vx = 0;
    st.facing = tx >= st.x ? 1 : -1;
    st.pose = 'crouch';
    st.frame = 0;
    renderActor();
    st.crouchTimer = setTimeout(() => {
      st.crouchTimer = null;
      if (!isActive() || (st.grab && st.grab.active)) return;
      startJumpNow(tx, ty, anchor, onLand, opts);
    }, cMs);
  }

  function startSwoop(tx, ty, anchor, onLand) {
    const dist = Math.hypot(tx - st.x, ty - st.y);
    st.stance = 'stand';
    st.facing = tx >= st.x ? 1 : -1;
    st.pose = 'fly';
    st.frame = 0;
    st.swoop = {
      sx: st.x,
      sy: st.y,
      tx,
      ty,
      t: 0,
      dur: Math.max(0.42, Math.min(0.9, dist / 240 + 0.3)),
      amp: Math.max(12, Math.min(30, dist * 0.15)),
      wingCycles: Math.max(3, Math.round(dist / 42)),
      onLand: () => {
        st.anchor = anchor || st.anchor;
        st.stance = (anchor && anchor.stance) || 'stand';
        if (st.stance === 'wall' && anchor && anchor.side) {
          st.wallSide = anchor.side;
          st.facing = anchor.side === 'left' ? 1 : -1;
        }
        applyAnchorTint(anchor);
        if (onLand) onLand();
      },
    };
    ensureLoop();
  }

  function startWallClimb(layout, chainZigZag) {
    if (!layout.walls.length) return false;
    const wall = layout.walls[Math.floor(Math.random() * layout.walls.length)];
    const startY = Math.round(wall.topY + Math.min(18, (wall.bottomY - wall.topY) * 0.25));
    const endY = Math.max(startY + 14, wall.bottomY - 4);
    jumpTo(wall.x, startY, wall, () => {
      st.stance = 'wall';
      st.wallSide = wall.side;
      st.facing = wall.side === 'left' ? 1 : -1;
      st.pose = 'wallCling';
      st.wallSlide = {
        side: wall.side,
        wallAnchor: wall,
        phase: 'cling',
        holdUntil: Date.now() + 360 + Math.random() * 420,
        vy: 0,
        targetY: endY,
        sparkCd: 0,
        chainZigZag: Boolean(chainZigZag),
      };
      ensureLoop();
    });
    return true;
  }

  function startWallJumpZigZag(layout) {
    const leftW = layout.walls.find((w) => w.side === 'left');
    const rightW = layout.walls.find((w) => w.side === 'right');
    if (!leftW || !rightW) return false;
    const hops = st.energy === 'chaos' ? 3 : 2;
    const startLeft = st.x > layout.bounds.sw / 2;
    const queue = [];
    for (let k = 0; k < hops; k++) {
      const w = ((k % 2 === 0) === startLeft) ? leftW : rightW;
      const frac = 1 - (k + 0.5) / (hops + 0.5);
      const wy = Math.round(w.topY + frac * (w.bottomY - w.topY));
      queue.push({ kind: 'wall', side: w.side, x: w.x, y: wy, anchor: w, flip: k % 2 === 1 });
    }
    const finishPool = layout.topbar.length ? layout.topbar : layout.floor;
    const fin = finishPool[Math.floor(Math.random() * finishPool.length)];
    if (fin) {
      queue.push({
        kind: 'finish',
        x: Math.round((fin.left + fin.right) / 2),
        y: fin.y,
        anchor: fin,
        flip: true,
      });
    }
    st.zigZag = { queue };
    stepZigZag();
    return true;
  }

  function stepZigZag() {
    if (!st.zigZag || !st.zigZag.queue.length) {
      st.zigZag = null;
      return;
    }
    const next = st.zigZag.queue.shift();
    if (st.stance === 'wall') {
      spawnSparks(st.x, st.y, 4, ['#fde047', '#ffffff'], 'spark');
    }
    startJumpNow(next.x, next.y, next.anchor, () => {
      if (next.kind === 'wall') {
        st.stance = 'wall';
        st.wallSide = next.side;
        st.facing = next.side === 'left' ? 1 : -1;
        st.pose = 'wallCling';
        setTimeout(() => {
          if (isActive() && st.zigZag) stepZigZag();
        }, 90);
      } else {
        st.zigZag = null;
        st.pose = 'happy';
        spawnSparks(st.x, st.y, 7);
        st.nextActionAt = Date.now() + Math.round(2400 * energyCfg().idleMul);
      }
    }, { flip: next.flip, instant: true, dur: 0.3 });
  }

  function startCeilingHang(layout) {
    if (!layout.ceilings.length) return false;
    const ceil = layout.ceilings[Math.floor(Math.random() * layout.ceilings.length)];
    const cx = Math.round(ceil.left + Math.random() * Math.max(4, ceil.right - ceil.left));
    jumpTo(cx, ceil.y + Math.round(displayPx() * 0.7), ceil, () => {
      st.stance = 'hang';
      st.y = ceil.y;
      st.anchor = ceil;
      st.pose = 'walk';
      const dir = cx > (ceil.left + ceil.right) / 2 ? -1 : 1;
      st.facing = dir;
      st.shimmy = {
        anchor: ceil,
        vx: dir * (st.mini ? 20 : 26),
        until: Date.now() + 1800 + Math.random() * 1200,
      };
      spawnSparks(st.x, st.y + 8, 3, ['#7dd3fc', '#ffffff'], 'spark');
      ensureLoop();
    });
    return true;
  }

  function startPortalWarp(layout) {
    if (!energyCfg().portals || !portalInEl || !portalOutEl || reduceMotion.matches) return false;
    const destinations = [...layout.topbar, ...layout.floor, ...layout.folds].filter(
      (a) => Math.hypot((a.left + a.right) / 2 - st.x, a.y - st.y) > 48
    );
    if (!destinations.length) return false;
    const dst = destinations[Math.floor(Math.random() * destinations.length)];
    const tx = Math.round(dst.left + (0.2 + Math.random() * 0.6) * Math.max(4, dst.right - dst.left));
    clearMotionModes();
    st.portal = {
      t: 0,
      dur: 0.9,
      sx: st.x,
      sy: st.y,
      tx,
      ty: dst.y,
      dstAnchor: dst,
      exited: false,
    };
    spawnSparks(st.x, st.y, 6, ['#7dd3fc', '#38bdf8', '#ffffff'], 'spark');
    ensureLoop();
    return true;
  }

  function startSpeedDash(layout) {
    const minSpan = st.mini ? 48 : 68;
    const runways = [...layout.topbar, ...layout.floor].filter((a) => (a.right - a.left) >= minSpan);
    if (!runways.length) return false;
    const r = runways[Math.floor(Math.random() * runways.length)];
    const startLeft = st.x < (r.left + r.right) / 2;
    const sx = startLeft ? r.left + 4 : r.right - 4;
    const tx = startLeft ? r.right - 4 : r.left + 4;
    const runDash = () => {
      st.stance = 'stand';
      st.anchor = r;
      st.facing = tx >= sx ? 1 : -1;
      st.pose = 'walk';
      st.dash = {
        sx: st.x,
        tx,
        t: 0,
        dur: Math.max(0.26, Math.min(0.46, Math.abs(tx - st.x) / 340 + 0.14)),
        anchor: r,
        ghostCd: 0,
        skidded: false,
      };
      ensureLoop();
    };
    if (Math.hypot(sx - st.x, r.y - st.y) > 20) {
      jumpTo(sx, r.y, r, runDash, { instant: true });
    } else {
      st.y = r.y;
      runDash();
    }
    return true;
  }

  function startRocketLaunch(layout) {
    const dst = layout.topbar[0] || layout.floor[0];
    if (!dst) return;
    const tx = Math.round((dst.left + dst.right) / 2);
    showBubble('extra reset!', 'accent', 3000);
    startJumpNow(tx, dst.y, dst, () => {
      st.pose = 'happy';
      spawnSparks(st.x, st.y, 16, ['#70ebc0', '#fde047', '#7dd3fc', '#f59e0b', '#f472b6'], 'confetti');
      setTimeout(() => {
        if (isActive()) spawnSparks(st.x, st.y, 12, ['#7dd3fc', '#fde047', '#f472b6'], 'confetti');
      }, 420);
      st.nextActionAt = Date.now() + Math.round(3200 * energyCfg().idleMul);
    }, { flip: true, forceHop: true, arc: 30, dur: 0.48 });
  }

  function startParachuteDrop(layout) {
    const target = layout.refill || layout.floor[0];
    if (!target) return;
    clearMotionModes();
    st.x = Math.round((target.left + target.right) / 2);
    st.y = layout.bounds.minFootY + 4;
    st.pose = 'gift';
    st.parachute = {
      baseX: st.x,
      targetY: target.y,
      targetAnchor: target,
      t: 0,
    };
    ensureLoop();
  }

  function triggerBackflip(bubbleText) {
    const now = Date.now();
    st.lastActivityMs = now;
    st.flipUntil = now + FLIP_DURATION_MS;
    if (bubbleText) showBubble(bubbleText, 'accent', 1500);
    spawnSparks(st.x, st.y, 10, null, 'confetti');
    const layout = getLayout(false);
    const a = st.anchor;
    let hopX = st.x;
    if (a && a.stance === 'stand' && a.right - a.left >= 18) {
      hopX = Math.max(a.left, Math.min(a.right, st.x + (Math.random() < 0.5 ? -14 : 14)));
    }
    startJumpNow(hopX, st.y, a, () => {
      st.pose = 'happy';
      st.nextActionAt = Date.now() + Math.round(2200 * energyCfg().idleMul);
      renderActor();
    }, { flip: true, forceHop: true, arc: 26, dur: 0.5 });
  }

  function triggerChaosParty() {
    const now = Date.now();
    st.lastActivityMs = now;
    st.chaosUntil = now + CHAOS_DURATION_MS;
    const megaId = pickHypeMode(HYPE_MEGA_POOL);
    triggerHype(megaId, { durMs: CHAOS_DURATION_MS, keepPose: true });
    const layout = getLayout(true);
    if (!startWallJumpZigZag(layout)) {
      triggerBackflip(HYPE_MODES[megaId].label);
    }
  }

  function spawnTreatDrop() {
    if (!isActive()) return;
    const layout = getLayout(true);
    const pools = [...layout.floor, ...layout.topbar].filter((a) => a.right - a.left >= 24);
    const target = pools[Math.floor(Math.random() * pools.length)] || layout.floor[0] || layout.topbar[0];
    if (!target) return;
    // Place treat far enough from mascot to make it sprint over!
    let tx = Math.round(target.left + (0.2 + Math.random() * 0.6) * (target.right - target.left));
    if (Math.abs(tx - st.x) < 34 && target.right - target.left >= 44) {
      tx = st.x > (target.left + target.right) / 2 ? target.left + 8 : target.right - 8;
    }
    const kind = Math.random() < 0.55 ? 'battery' : 'donut';
    clearMotionModes();
    st.lastActivityMs = Date.now();
    st.treat = { kind, x: tx, y: target.y, anchor: target, stage: 'spot', stageUntil: Date.now() + 260 };
    st.facing = tx >= st.x ? 1 : -1;
    st.pose = 'startled';
    showBubble('o_o!', 'accent', 700);
    drawWorldProp(kind, tx, target.y);
    renderActor();
    setTimeout(() => {
      if (!isActive() || !st.treat) return;
      st.treat.stage = 'chase';
      jumpTo(tx, target.y, target, () => {
        if (!st.treat) return;
        st.treat.stage = 'munch';
        st.pose = 'pump';
        showBubble(kind === 'battery' ? '+100%!' : 'nom!', 'accent', 1500);
        spawnSparks(tx, target.y, 10, ['#70ebc0', '#fde047', '#f472b6'], 'confetti');
        setTimeout(() => {
          st.treat = null;
          if (propCanvas) propCanvas.hidden = true;
          if (isActive()) {
            st.pose = 'happy';
            st.nextActionAt = Date.now() + 1800;
            renderActor();
          }
        }, 1100);
      }, { instant: true });
    }, 280);
  }

  function startKeepyUppy(layout) {
    if (reduceMotion.matches || !propCanvas) return false;
    const target = layout.topbar[0] || layout.floor[0];
    if (!target) return false;
    const cx = Math.max(target.left, Math.min(target.right, st.x));
    const go = () => {
      st.pose = 'happy';
      st.keepy = { bx: st.x, by: st.y - displayPx() - 4, bvy: -120, bounces: 0, until: Date.now() + 3400 };
      ensureLoop();
    };
    if (Math.hypot(cx - st.x, target.y - st.y) > 16) jumpTo(cx, target.y, target, go);
    else go();
    return true;
  }

  // =========================================================================
  // Master Autonomous Tour & Reactive Dispatcher (Dialed to 11!)
  // =========================================================================
  function resolveBurstMode(now) {
    if (st.grab && st.grab.active) return 'grab';
    if (st.fall || st.toss || st.wallSlide || st.zigZag || st.shimmy || st.portal || st.dash || st.swoop || st.parachute || st.treat || st.keepy) {
      return 'busy';
    }
    if (st.dragging) return 'dragging';
    if (now < st.refillUntil) return 'refill';
    if (now < st.chaosUntil) return 'chaos';
    if (now < st.flipUntil) return 'flip';
    if (now < st.pokeUntil) return 'poked';
    if (now < st.pingUntil) return 'ping';
    if (now < st.extraResetBurstUntil) return 'extraReset';
    if (now < st.alertBurstUntil) return 'alert';
    if (st.workingProviders.length === 0 && !st.hasExtraReset && (now - st.lastActivityMs > energyCfg().sleepMs)) {
      return 'sleep';
    }
    return 'tour';
  }

  function pickNextTourActivity(layout) {
    const cfg = energyCfg();
    const wait = (base) => Date.now() + Math.round((base + Math.random() * 1400) * cfg.idleMul);

    if (reduceMotion.matches) {
      const target = layout.topbar[0] || layout.floor[0];
      if (target) {
        st.x = Math.round((target.left + target.right) / 2);
        st.y = target.y;
        st.anchor = target;
        st.stance = target.stance || 'stand';
      }
      st.pose = st.hasExtraReset ? 'happy'
        : (st.alertThreshold > 0 && st.lowestPct <= st.alertThreshold) ? 'alert'
        : st.workingProviders.length > 0 ? 'working'
        : st.pausedCount > 0 ? 'paused'
        : 'idle';
      renderActor();
      return;
    }

    st.tourStep++;
    const roll = Math.random();
    const isLow = st.alertThreshold > 0 && st.lowestPct <= st.alertThreshold;
    const hour = new Date().getHours();
    const isLateNight = hour >= 22 || hour < 5;

    // 1. Live Working Account -> Bar-Pumping & Cook / Swarm / Zerg Hype on the EXACT working bar!
    if (st.workingProviders.length > 0 && layout.workingBars.length > 0 && roll < 0.68) {
      const t = layout.workingBars[Math.floor(Math.random() * layout.workingBars.length)];
      const isMega = st.workingRunCount >= 2 || st.workingProviders.length >= 2 || (st.tourStep % 3 === 0);
      const modeId = pickHypeMode(isMega ? HYPE_MEGA_POOL : HYPE_START_POOL);
      jumpTo(t.targetX ?? ((t.left + t.right) / 2), t.y, t, () => {
        st.pose = 'pump';
        st.facing = 1;
        triggerHype(modeId);
        st.nextActionAt = wait(3400);
      });
      return;
    }

    // 2. Extra Reset Announced -> Happy cheer on topbar!
    if (st.hasExtraReset && layout.reset && roll < 0.42) {
      const t = layout.reset;
      jumpTo((t.left + t.right) / 2, t.y, t, () => {
        st.pose = 'happy';
        spawnSparks(st.x, st.y, 9, null, 'confetti');
        st.nextActionAt = wait(2800);
      });
      return;
    }

    // 3. Low-Quota Alert -> Fire Extinguisher Spray / Bar Push (strictly safe!)
    if (isLow && layout.alert && roll < 0.50) {
      const t = layout.alert;
      const useExt = Math.random() < 0.5;
      jumpTo(t.targetX ?? t.left, t.y, t, () => {
        st.pose = useExt ? 'extinguish' : 'push';
        st.facing = t.side === 'right' ? -1 : 1;
        spawnSparks(st.x, st.y, 6, ['#7dd3fc', '#c9ffed', '#ffffff'], useExt ? 'spray' : 'spark');
        if (st.tourStep % 3 === 0) showBubble(useExt ? 'cooling!' : 'hold on!', 'crit', 1800);
        st.nextActionAt = wait(2600);
      });
      return;
    }

    // 4. Paused Timer -> Cozy Campfire or Impatient Flank Kick (NEVER covering timer digits!)
    if (st.pausedCount > 0 && layout.paused && roll < 0.58) {
      const t = layout.paused;
      jumpTo(t.targetX ?? t.left, t.y, t, () => {
        if (st.minRingStage === 'green') {
          st.pose = 'happy';
          if (st.tourStep % 3 === 0) showBubble('almost!', 'accent', 1600);
        } else {
          const doCamp = Math.random() < 0.55 && t.stance !== 'wall';
          st.pose = doCamp ? 'campfire' : (t.stance === 'wall' ? 'wallCling' : 'kick');
          if (doCamp) spawnSparks(st.x + 8, st.y, 4, ['#fb923c', '#fde047', '#94a3b8'], 'rise');
          if (st.tourStep % 3 === 0) showBubble(doCamp ? 'toasty...' : 'hurry!', 'warn', 1700);
        }
        st.nextActionAt = wait(2800);
      });
      return;
    }

    // 5. Gentle, unhurried antics (in-place quirks & cozy poses dominate; rare subtle parkour!)
    const pRoll = Math.random();
    if (pRoll < 0.06 * cfg.parkourBonus && startWallClimb(layout, false)) return;
    if (cfg.allowZigZag && pRoll < 0.14 * cfg.parkourBonus && startWallJumpZigZag(layout)) return;
    if (pRoll < 0.14 * cfg.parkourBonus && startPortalWarp(layout)) return;
    if (pRoll < 0.20 * cfg.parkourBonus && startSpeedDash(layout)) return;
    if (pRoll < 0.25 * cfg.parkourBonus && startCeilingHang(layout)) return;
    if (pRoll < 0.36 && startKeepyUppy(layout)) return;

    // 6. Signature Character Quirk / Cozy Coffee / Cute Hype Skit / Calm Rest (stay put!)
    if (pRoll < 0.72 && st.stance === 'stand') {
      if (!isLateNight && Math.random() < 0.28) {
        const idleHype = pickHypeMode(HYPE_START_POOL);
        triggerHype(idleHype, { durMs: 2600 });
        st.nextActionAt = wait(3600);
        return;
      }
      st.pose = isLateNight && Math.random() < 0.45 ? 'coffee' : (Math.random() < 0.65 ? 'quirk' : 'idle');
      st.frame = 0;
      st.vx = 0;
      if (st.pose === 'coffee') spawnSparks(st.x + 8, st.y, 2, ['#ffffff', '#94a3b8'], 'rise');
      else if (st.pose === 'quirk' && st.tourStep % 3 === 0) showBubble(charTrait().quip, 'accent', 1200);
      st.nextActionAt = wait(3600);
      renderActor();
      ensureLoop();
      return;
    }

    // 7. Gentle short stroll on the CURRENT ledge, or an occasional soft hop to a nearby safe spot
    if (st.anchor && st.anchor.stance === 'stand' && (st.anchor.right - st.anchor.left) >= 24 && Math.random() < 0.55) {
      st.pose = 'walk';
      const dir = st.x > (st.anchor.left + st.anchor.right) / 2 ? -1 : 1;
      st.facing = dir;
      st.vx = dir * (st.mini ? 13 : 16);
      st.nextActionAt = Date.now() + 1400 + Math.random() * 1000;
      ensureLoop();
      return;
    }

    const safePool = [...layout.topbar, ...layout.floor, ...layout.folds, ...layout.bars];
    const next = safePool[Math.floor(Math.random() * safePool.length)] || layout.floor[0] || layout.topbar[0];
    if (!next) return;
    const span = Math.max(4, next.right - next.left);
    const tx = Math.round(next.left + (0.2 + Math.random() * 0.6) * span);
    jumpTo(tx, next.y, next, () => {
      st.pose = Math.random() < 0.3 ? 'wave' : 'idle';
      st.vx = 0;
      st.nextActionAt = wait(3800);
    });
  }

  function dispatchBehavior(forceJump) {
    if (!isActive()) return;
    const now = Date.now();
    const mode = resolveBurstMode(now);
    if (mode === 'grab' || mode === 'busy' || mode === 'flip') return;

    const layout = getLayout(true);

    if (mode === 'dragging') {
      clearMotionModes();
      st.vx = 0;
      st.pose = 'startled';
      renderActor();
      return;
    }

    if (mode === 'refill') {
      startParachuteDrop(layout);
      return;
    }

    if (mode === 'chaos') {
      if (!startWallJumpZigZag(layout)) triggerBackflip('WOOO!');
      return;
    }

    if (mode === 'poked') {
      st.pose = 'happy';
      return;
    }

    if (mode === 'ping') {
      const t = layout.ping || layout.topbar[0] || layout.floor[0];
      if (t) {
        jumpTo((t.left + t.right) / 2, t.y, t, () => {
          st.pose = 'working';
          spawnSparks(st.x, st.y, 8, ['#7dd3fc', '#fde047'], 'spark');
        });
      }
      return;
    }

    if (mode === 'extraReset') {
      startRocketLaunch(layout);
      return;
    }

    if (mode === 'alert') {
      const t = layout.alert || layout.floor[0] || layout.topbar[0];
      if (t) {
        jumpTo(t.targetX ?? t.left, t.y, t, () => {
          st.pose = 'alert';
          spawnSparks(st.x, st.y, 7, ['#ff828c', '#ffc471'], 'spark');
        });
      }
      return;
    }

    if (mode === 'sleep') {
      if (st.pose === 'sleep') {
        st.vx = 0;
        return;
      }
      clearMotionModes();
      clearHype();
      st.vx = 0;
      const sleepX = layout.bounds.left + 2;
      const sleepY = layout.bounds.bottom;
      const sleepAnchor = {
        left: layout.bounds.left,
        right: Math.min(layout.bounds.right, layout.bounds.left + 12),
        y: sleepY,
        kind: 'floor',
        stance: 'stand',
        tintHex: '',
      };
      const enterSleep = () => {
        st.x = sleepX;
        st.y = sleepY;
        st.anchor = sleepAnchor;
        st.stance = 'stand';
        st.facing = 1;
        st.pose = 'sleep';
        st.frame = 0;
        st.vx = 0;
        st.zzzCd = 0.05;
        renderActor();
        ensureLoop();
      };
      // Settle cozily into the lower-left corner!
      if (Math.hypot(sleepX - st.x, sleepY - st.y) > 14 && !reduceMotion.matches) {
        jumpTo(sleepX, sleepY, sleepAnchor, enterSleep);
      } else {
        enterSleep();
      }
      return;
    }

    pickNextTourActivity(layout);
  }

  // =========================================================================
  // Crisp Pixel Renderer & Zero-Waste Tick Loop
  // =========================================================================
  function resolvePixelColor(ch, pal) {
    if (ch >= '1' && ch <= '4') {
      // Dynamic 4-segment battery tail for Spark!
      const seg = Number(ch);
      const pct = Number.isFinite(st.lowestPct) ? st.lowestPct : 100;
      const litSegs = pct <= 0 ? 0 : Math.ceil(pct / 25);
      if (seg > litSegs) return pal.S;
      if (pct <= Math.max(20, st.alertThreshold)) return pal.R;
      if (pct <= 45) return pal.A;
      return pal.E;
    }
    return pal[ch] || null;
  }

  function drawCurrentSprite() {
    if (!ctx || !canvasEl) return;
    const scale = backingScale();
    const px = GRID * scale;
    if (canvasEl.width !== px || canvasEl.height !== px) {
      canvasEl.width = px;
      canvasEl.height = px;
      ctx.imageSmoothingEnabled = false;
      st.lastDrawKey = '';
    }

    const activeHype = st.hype && Date.now() < st.hype.until ? HYPE_MODES[st.hype.id] : null;
    const isHypeFaceActive = Boolean(activeHype && st.stance === 'stand' && !st.jump && !st.fall && !st.toss && !st.swoop && !(st.grab && st.grab.active) && st.pose !== 'sleep' && st.pose !== 'flip');
    const activePose = isHypeFaceActive
      ? 'idle'
      : ((!st.jump && !st.fall && !st.toss && !st.swoop && !(st.grab && st.grab.active) && Date.now() < st.landUntil)
          ? 'land' : st.pose);
    const frames = getSpriteFrames(st.character, activePose);
    const idx = reduceMotion.matches ? 0 : (isHypeFaceActive ? 0 : (st.frame % frames.length));
    const hypeStep = reduceMotion.matches ? 0 : (st.frame % 2);
    const flipY = st.stance === 'hang' ? 1 : 0;
    const qKey = st.character === 'spark' ? Math.ceil((st.lowestPct || 0) / 25) : 0;
    const hypeKey = isHypeFaceActive ? `${activeHype.id}:${hypeStep}` : '';
    const drawKey = `${st.character}|${st.palette}|${st.activeTintHex}|${st.discoTint}|${scale}|${st.theme}|${activePose}|${idx}|${st.facing}|${flipY}|${qKey}|${hypeKey}`;
    if (drawKey === st.lastDrawKey) return;
    st.lastDrawKey = drawKey;

    const pal = resolvePalette(st.palette, st.theme, st.activeTintHex, st.discoTint);
    const grid = frames[idx];

    ctx.clearRect(0, 0, px, px);

    // Grounded shadow (omitted when airborne, clinging to wall, hanging, or swooping)
    if (st.stance === 'stand' && activePose !== 'jump' && activePose !== 'flip' && activePose !== 'drag' && activePose !== 'fly' && activePose !== 'glide') {
      const sh = charTrait().shadow;
      ctx.fillStyle = pal.shadow;
      ctx.fillRect(sh[0] * scale, 17 * scale, sh[1] * scale, scale);
    }

    for (let row = 0; row < GRID; row++) {
      const line = grid[row];
      const drawRow = flipY ? (GRID - 1 - row) : row;
      for (let col = 0; col < GRID; col++) {
        const ch = line[col];
        if (ch === '.') continue;
        const color = resolvePixelColor(ch, pal);
        if (!color) continue;
        const drawCol = st.facing === -1 ? (GRID - 1 - col) : col;
        ctx.fillStyle = color;
        ctx.fillRect(drawCol * scale, drawRow * scale, scale, scale);
      }
    }

    // Crisp pixel-art Hype Hat + Full Redrawn Facial Expression (tailored per character faceBox!)
    if (isHypeFaceActive) {
      const trait = charTrait();
      const putPx = (c, r, token) => {
        if (r < 0 || r >= GRID || c < 0 || c >= GRID) return;
        const col = pal[token];
        if (!col) return;
        const drawCol = st.facing === -1 ? (GRID - 1 - c) : c;
        const drawRow = flipY ? (GRID - 1 - r) : r;
        ctx.fillStyle = col;
        ctx.fillRect(drawCol * scale, drawRow * scale, scale, scale);
      };

      // 1. Character-aligned Pixel Hat Overlay
      const hFrames = HYPE_HATS[activeHype.hat];
      if (hFrames) {
        const hGrid = hFrames[hypeStep % hFrames.length];
        const xOff = trait.hatX || 0;
        const yOff = trait.hatY || 0;
        for (let r = 0; r < hGrid.length; r++) {
          const dr = r + yOff;
          if (dr < 0 || dr >= GRID) continue;
          const line = hGrid[r];
          for (let c = 0; c < line.length; c++) {
            const ch = line[c];
            if (ch === '.') continue;
            putPx(c + xOff, dr, ch);
          }
        }
      }

      // 2. Clear neutral eye/mouth area and paint unmistakable cute facial expressions!
      const fb = trait.face;
      if (fb) {
        const { lx, rx, ey, my, clearL, clearR, fill, darkBg } = fb;
        const ink = darkBg ? 'E' : 'K';
        const mx = Math.round((lx + rx + 1) / 2);

        // Clear existing neutral eyes & mouth band inside the character's head
        for (let r = ey - 1; r <= my; r++) {
          for (let c = clearL; c <= clearR; c++) {
            // Preserve outer outline on tight faces like Swoop's upper row or Spark's chin
            if ((r === ey - 1 || r === my) && (c === clearL || c === clearR)) continue;
            putPx(c, r, fill);
          }
        }

        if (activeHype.face === 'sparkle') {
          // "Start cooking": big excited gleaming eyes + rosy cheeks + cute :o / :D smile!
          for (const ex of [lx, rx]) {
            putPx(ex, ey, ink);
            putPx(ex + 1, ey, ink);
            putPx(ex, ey + 1, ink);
            putPx(ex + 1, ey + 1, ink);
            putPx(ex + (hypeStep === 0 ? 0 : 1), ey, 'W'); // twinkling catchlight!
          }
          putPx(clearL, ey + 2, 'Q');
          putPx(clearR, ey + 2, 'Q');
          // Cute excited open mouth (dead-center!)
          putPx(mx - 1, my, ink);
          putPx(mx, my, hypeStep === 0 ? 'Q' : ink);
          putPx(mx + 1, my, ink);
          // Cheeky sparkle outside head
          putPx(clearR + 2, ey - 1, hypeStep === 0 ? 'Y' : 'W');
        } else if (activeHype.face === 'happy') {
          // "Cook": cozy proud chef ^ ^ arch eyes + bright rosy cheeks + happy wide grin!
          for (const ex of [lx, rx]) {
            putPx(ex, ey, ink);
            putPx(ex + 1, ey, ink);
            putPx(ex - 1 >= clearL ? ex - 1 : ex, ey + 1, ink);
            putPx(ex + 2 <= clearR ? ex + 2 : ex + 1, ey + 1, ink);
          }
          putPx(clearL, ey + 2, 'Q');
          putPx(clearR, ey + 2, 'Q');
          putPx(mx - 1, my, ink);
          putPx(mx, my, 'W');
          putPx(mx + 1, my, ink);
          if (hypeStep === 1) putPx(mx, my - 1, 'Q');
        } else if (activeHype.face === 'fire') {
          // "MegaCook": BLAZING FIERY EYES + hyped wide shout grin + flame aura!
          const core = hypeStep === 0 ? 'Y' : 'W';
          const rim = hypeStep === 0 ? 'O' : 'Y';
          for (const ex of [lx, rx]) {
            putPx(ex, ey - 1, 'O');
            putPx(ex, ey, rim);
            putPx(ex + 1, ey, core);
            putPx(ex, ey + 1, core);
            putPx(ex + 1, ey + 1, rim);
          }
          putPx(clearL, ey + 2, 'O');
          putPx(clearR, ey + 2, 'O');
          // Hyped open :D mouth
          putPx(mx - 1, my, ink);
          putPx(mx, my, 'R');
          putPx(mx + 1, my, ink);
          putPx(mx, my - 1, 'W');
          // Dancing fire sparks outside face
          putPx(Math.max(0, clearL - 2), ey + hypeStep, 'O');
          putPx(Math.min(GRID - 1, clearR + 2), ey + (1 - hypeStep), 'Y');
        } else if (activeHype.face === 'starry') {
          // "Swarm it": BIG TWINKLING CYAN/WHITE STAR EYES + hyped grin!
          const s1 = hypeStep === 0 ? 'W' : 'C';
          const s2 = hypeStep === 0 ? 'C' : 'Y';
          for (const ex of [lx, rx]) {
            putPx(ex, ey - 1, s2);
            putPx(ex - 1 >= clearL ? ex - 1 : ex, ey, s2);
            putPx(ex, ey, s1);
            putPx(ex + 1, ey, s2);
            putPx(ex, ey + 1, s2);
          }
          putPx(clearL, ey + 2, 'Q');
          putPx(clearR, ey + 2, 'Q');
          putPx(mx - 1, my, ink);
          putPx(mx, my, 'W');
          putPx(mx + 1, my, ink);
          putPx(Math.min(GRID - 1, clearR + 2), ey - 1, s1);
        } else if (activeHype.face === 'fierce') {
          // "Zerg it": ADORABLE FIERCE \ / V-EYEBROWS + glowing eyes + cheeky fang grin!
          const brow = darkBg ? 'R' : 'K';
          // Slanted angry-cute brows pointing down toward the center!
          putPx(lx - 1 >= clearL ? lx - 1 : lx, ey - 1, brow);
          putPx(lx, ey - 1, brow);
          putPx(lx + 1, ey, brow);
          putPx(rx + 1 <= clearR ? rx + 1 : rx, ey - 1, brow);
          putPx(rx, ey - 1, brow);
          putPx(rx - 1, ey, brow);
          // Intense glowing magenta/yellow eyes under the brows
          const eyeGlow = hypeStep === 0 ? 'Y' : 'Q';
          putPx(lx, ey + 1, eyeGlow);
          putPx(lx + 1, ey + 1, ink);
          putPx(rx, ey + 1, ink);
          putPx(rx + 1 <= clearR ? rx + 1 : rx, ey + 1, eyeGlow);
          // Cheeky grin + tiny cute white fang!
          putPx(mx - 1, my, ink);
          putPx(mx, my, ink);
          putPx(mx + 1, my, 'W');
          // Pulsing anime fierce-hype spark near temple
          putPx(Math.min(GRID - 1, clearR + 2), ey - 1, hypeStep === 0 ? 'R' : 'Y');
          putPx(Math.min(GRID - 1, clearR + 3), ey, hypeStep === 0 ? 'Y' : 'R');
        } else if (activeHype.face === 'hyper') {
          // "Mega Swarm it": LASER STARBURST EYES + FIERCE BROWS + HYPED SHOUT GRIN!
          const brow = darkBg ? 'Y' : 'K';
          putPx(lx, ey - 1, brow);
          putPx(rx, ey - 1, brow);
          const g1 = hypeStep === 0 ? 'C' : 'Y';
          const g2 = hypeStep === 0 ? 'W' : 'Q';
          for (const ex of [lx, rx]) {
            putPx(ex, ey, g2);
            putPx(ex + 1, ey, g1);
            putPx(ex, ey + 1, g1);
            putPx(ex + 1, ey + 1, g2);
          }
          putPx(clearL, ey + 2, 'Q');
          putPx(clearR, ey + 2, 'Q');
          putPx(mx - 1, my, ink);
          putPx(mx, my, 'W');
          putPx(mx + 1, my, ink);
          putPx(Math.max(0, clearL - 2), ey - 1, g1);
          putPx(Math.min(GRID - 1, clearR + 2), ey - 1, g2);
        }
      }
    }
  }

  function renderActor() {
    if (!actorEl) return;
    const px = displayPx();
    const grounded = !reduceMotion.matches && !st.jump && !st.fall && !st.toss && !st.swoop && !(st.grab && st.grab.active) && st.stance === 'stand';
    const activeHype = st.hype && Date.now() < st.hype.until ? HYPE_MODES[st.hype.id] : null;
    const bounce = grounded && st.pose === 'pump'
      ? (st.frame % 2 === 0 ? 1 : (activeHype && activeHype.mega ? -6 : -5))
      : grounded && (st.pose === 'happy' || st.pose === 'alert' || st.pose === 'gift' || st.pose === 'trophy')
        ? (st.frame % 2 === 0 ? -2 : 0)
        : 0;
    const nudgeX = grounded && st.pose === 'push'
      ? (st.frame % 2 === 0 ? 0 : st.facing * 2)
      : (grounded && activeHype && (activeHype.mega || activeHype.id === 'zerg'))
        ? (st.frame % 2 === 0 ? -1 : 1)
        : (grounded && st.character === 'tick' && st.pose === 'quirk')
          ? (st.frame % 2 === 0 ? -1 : 1)
          : 0;

    const sw = st.shellRect.width || 344;
    const sh = st.shellRect.height || 380;
    let left, top;
    if (st.stance === 'wall') {
      left = st.wallSide === 'left' ? 2 : Math.max(2, Math.round(sw - px - 2));
      top = Math.max(2, Math.min(Math.max(2, sh - px - 2), Math.round(st.y - footOffsetPx())));
    } else if (st.stance === 'hang') {
      left = Math.max(2, Math.min(Math.max(2, sw - px - 2), Math.round(st.x - px / 2)));
      top = Math.max(2, Math.min(Math.max(2, sh - px - 2), Math.round(st.y - Math.round((3 / GRID) * px))));
    } else {
      left = Math.max(2, Math.min(Math.max(2, sw - px - 2), Math.round(st.x - px / 2 + nudgeX)));
      top = Math.max(2, Math.min(Math.max(2, sh - px - 2), Math.round(st.y - footOffsetPx() + bounce)));
    }

    const sc = st.actorScale !== 1 ? ` scale(${st.actorScale.toFixed(2)})` : '';
    actorEl.style.transform = `translate(${left}px, ${top}px)${sc}`;
    actorEl.style.opacity = String(st.actorOpacity);
    drawCurrentSprite();

    if (bubbleEl && !bubbleEl.hidden) {
      if (Date.now() > st.bubbleUntil) bubbleEl.hidden = true;
      else updateBubbleAlignment();
    }
  }

  function renderSparks() {
    const sw = st.shellRect.width || 344;
    const sh = st.shellRect.height || 380;
    for (let i = 0; i < SPARK_POOL_SIZE; i++) {
      const node = sparkNodes[i];
      const sp = st.sparks[i];
      if (!sp) { node.hidden = true; continue; }
      const sx = Math.max(2, Math.min(sw - 5, Math.round(sp.x)));
      const sy = Math.max(2, Math.min(sh - 5, Math.round(sp.y)));
      node.hidden = false;
      node.classList.toggle('is-confetti', sp.kind === 'confetti');
      node.style.backgroundColor = sp.color;
      node.style.opacity = String(Math.max(0, Math.min(1, sp.life / sp.maxLife)));
      node.style.transform = `translate(${sx}px, ${sy}px)`;
    }
  }

  function spawnZzz() {
    if (reduceMotion.matches || !isActive() || !zzzNodes.length) return;
    if (st.zzz.length >= ZZZ_POOL_SIZE) st.zzz.shift();
    st.zzzCount++;
    const px = displayPx();
    const big = st.zzzCount % 2 === 0;
    st.zzz.push({
      baseX: st.x + Math.round(px * 0.14),
      y: st.y - Math.round(px * 0.56),
      age: 0,
      maxLife: 2.35,
      phase: Math.random() * Math.PI * 2,
      glyph: big ? 'Z' : 'z',
      drift: 4 + Math.random() * 2.5,
      vy: st.mini ? 14 : 17,
    });
  }

  function renderZzz() {
    if (!zzzNodes.length) return;
    const sw = st.shellRect.width || 344;
    const sh = st.shellRect.height || 380;
    for (let i = 0; i < ZZZ_POOL_SIZE; i++) {
      const node = zzzNodes[i];
      const z = st.zzz[i];
      if (!z) { node.hidden = true; continue; }
      const p = z.age / z.maxLife;
      const x = Math.max(4, Math.min(sw - 14, Math.round(z.baseX + Math.sin(z.age * 2.6 + z.phase) * z.drift + p * 8)));
      const y = Math.max(4, Math.min(sh - 12, Math.round(z.y)));
      const alpha = p < 0.18 ? (p / 0.18) : Math.max(0, 1 - (p - 0.18) / 0.82);
      const scale = 0.72 + p * 0.45;
      node.hidden = false;
      if (node.textContent !== z.glyph) node.textContent = z.glyph;
      node.style.opacity = alpha.toFixed(2);
      node.style.transform = `translate(${x}px, ${y}px) scale(${scale.toFixed(2)})`;
    }
  }

  function needsContinuousRaf() {
    if (!isActive() || reduceMotion.matches) return false;
    return Boolean(
      st.jump || st.fall || st.toss || st.wallSlide || st.shimmy ||
      st.portal || st.dash || st.swoop || st.parachute || st.keepy ||
      st.hype || st.critters.length > 0 || st.pose === 'sleep' || st.zzz.length > 0 ||
      (st.grab && st.grab.active) || st.pose === 'walk' ||
      st.sparks.length > 0 || st.ghosts.length > 0
    );
  }

  function scheduleIdleStep() {
    if (st.stepTimer !== null) {
      clearTimeout(st.stepTimer);
      st.stepTimer = null;
    }
    if (!isActive() || reduceMotion.matches || needsContinuousRaf()) return;

    const now = Date.now();
    const isChaos = now < st.chaosUntil;
    const delay =
      st.pose === 'pump' ? 115
      : isChaos ? 140
      : st.pose === 'push' || st.pose === 'kick' || st.pose === 'extinguish' ? 185
      : st.pose === 'happy' || st.pose === 'alert' || st.pose === 'gift' || st.pose === 'trophy' ? 210
      : st.pose === 'quirk' || st.pose === 'wave' ? 190
      : st.pose === 'campfire' || st.pose === 'coffee' ? 360
      : st.pose === 'sleep' ? 920
      : 540;

    st.stepTimer = setTimeout(() => {
      st.stepTimer = null;
      if (!isActive()) return;
      const tNow = Date.now();
      const mode = resolveBurstMode(tNow);

      // Disco tint cycling during Chaos Party!
      if (tNow < st.chaosUntil) {
        const discoColors = ['#70ebc0', '#ff6b8b', '#fde047', '#60a5fa', '#a78bfa'];
        st.discoTint = discoColors[st.frame % discoColors.length];
        if (Math.random() < 0.5) spawnSparks(st.x, st.y, 4, discoColors, 'confetti');
      } else if (st.discoTint) {
        st.discoTint = '';
      }

      if (st.pose === 'pump' && Math.random() < 0.6) spawnSparks(st.x, st.y, 3, ['#7dd3fc', '#fde047', '#70ebc0'], 'spark');
      else if (st.pose === 'extinguish' && Math.random() < 0.75) spawnSparks(st.x + st.facing * 6, st.y, 3, ['#7dd3fc', '#c9ffed', '#ffffff'], 'spray');
      else if (st.pose === 'campfire' && Math.random() < 0.55) spawnSparks(st.x + 8, st.y, 2, ['#fb923c', '#fde047', '#94a3b8'], 'rise');
      else if (st.pose === 'coffee' && Math.random() < 0.45) spawnSparks(st.x + 8, st.y, 1, ['#ffffff', '#94a3b8'], 'rise');

      const frames = getSpriteFrames(st.character, st.pose);
      st.frame = (st.frame + 1) % frames.length;

      if (mode === 'tour' && tNow >= st.nextActionAt) {
        dispatchBehavior(false);
      } else if (mode === 'sleep' && st.pose !== 'sleep') {
        dispatchBehavior(false);
      }

      renderActor();
      ensureLoop();
    }, delay);
  }

  function rafStep(nowPerf) {
    st.rafId = null;
    if (!isActive()) return;

    const minMs = energyCfg().rafMs;
    const elapsed = nowPerf - st.lastTickMs;
    if (elapsed < minMs - 4) {
      st.rafId = requestAnimationFrame(rafStep);
      return;
    }
    const dt = Math.min(0.08, elapsed / 1000);
    st.lastTickMs = nowPerf;
    const now = Date.now();

    // Disco tint cleanup
    if (now < st.chaosUntil) {
      const discoColors = ['#70ebc0', '#ff6b8b', '#fde047', '#60a5fa', '#a78bfa'];
      st.discoTint = discoColors[Math.floor(now / 140) % discoColors.length];
    } else if (st.discoTint) {
      st.discoTint = '';
    }

    // Sprite frame cadence (keep sleeping slow & peaceful even while zzz sparks float!)
    const frameInterval = st.pose === 'sleep' ? 1100 : st.swoop ? 85 : (st.jump && st.jump.isFlip) || st.toss ? 95 : 135;
    if (nowPerf - st.lastFrameStepMs >= frameInterval) {
      st.lastFrameStepMs = nowPerf;
      const frames = getSpriteFrames(st.character, st.pose);
      st.frame = (st.frame + 1) % frames.length;
    }

    // 1. Portal Warp 5-phase timeline
    if (st.portal) {
      const pt = st.portal;
      pt.t += dt;
      const p = pt.t / pt.dur;
      const pw = st.mini ? 12 : 16, ph = st.mini ? 18 : 24;
      const setPortal = (el, x, y, sc) => {
        if (!el) return;
        el.hidden = sc <= 0.02;
        el.style.transform = `translate(${Math.round(x - pw / 2)}px, ${Math.round(y - ph)}px) scale(${sc.toFixed(2)})`;
      };
      if (p < 0.2) {
        const s = p / 0.2;
        setPortal(portalInEl, pt.sx, pt.sy, s);
        setPortal(portalOutEl, pt.tx, pt.ty, s);
      } else if (p < 0.42) {
        setPortal(portalInEl, pt.sx, pt.sy, 1);
        setPortal(portalOutEl, pt.tx, pt.ty, 1);
        st.actorScale = Math.max(0.15, 1 - 0.85 * ((p - 0.2) / 0.22));
      } else if (p < 0.52) {
        st.actorOpacity = 0;
        if (!pt.exited) {
          pt.exited = true;
          st.x = pt.tx;
          st.y = pt.ty;
          st.anchor = pt.dstAnchor;
          applyAnchorTint(pt.dstAnchor);
          spawnSparks(pt.tx, pt.ty, 8, ['#f59e0b', '#fde047', '#ffffff'], 'spark');
        }
      } else if (p < 0.78) {
        st.actorOpacity = 1;
        st.pose = 'flip';
        st.actorScale = 0.2 + 0.8 * ((p - 0.52) / 0.26);
      } else if (p < 1) {
        st.actorScale = 1;
        const s = Math.max(0, 1 - (p - 0.78) / 0.22);
        setPortal(portalInEl, pt.sx, pt.sy, s);
        setPortal(portalOutEl, pt.tx, pt.ty, s);
      } else {
        st.portal = null;
        st.actorScale = 1;
        st.actorOpacity = 1;
        st.pose = 'happy';
        if (portalInEl) portalInEl.hidden = true;
        if (portalOutEl) portalOutEl.hidden = true;
        st.nextActionAt = now + Math.round(2200 * energyCfg().idleMul);
      }
    }
    // 2. Flick-Toss ballistic ricochet physics!
    else if (st.toss) {
      const ts = st.toss;
      const layout = getLayout(false);
      const b = layout.bounds;
      const g = st.mini ? 900 : 1120;
      const drag = Math.pow(0.992, dt / 0.04);
      ts.vy += g * dt;
      ts.vx *= drag;
      ts.vy *= drag;
      st.x += ts.vx * dt;
      st.y += ts.vy * dt;
      st.pose = 'flip';
      st.facing = ts.vx >= 0 ? 1 : -1;
      if (Math.random() < 0.35) stampGhost();

      // Left / Right wall bounce
      if (st.x <= b.left || st.x >= b.right) {
        const hitSide = st.x <= b.left ? 'left' : 'right';
        st.x = hitSide === 'left' ? b.left : b.right;
        ts.vx = -ts.vx * 0.68;
        ts.bounces++;
        spawnSparks(st.x, st.y, 6, ['#fde047', '#ffffff', '#7dd3fc'], 'spark');
        showBubble('*bonk!*', 'warn', 900);
        // 45% chance to catch the wall into a cool wall-slide!
        if (ts.bounces >= 1 && Math.abs(ts.vx) < 170 && Math.random() < 0.45) {
          const wall = layout.walls.find((w) => w.side === hitSide);
          if (wall) {
            st.toss = null;
            st.stance = 'wall';
            st.wallSide = hitSide;
            st.facing = hitSide === 'left' ? 1 : -1;
            st.pose = 'wallCling';
            st.wallSlide = {
              side: hitSide,
              wallAnchor: wall,
              phase: 'slide',
              holdUntil: now,
              vy: 25,
              targetY: wall.bottomY - 4,
              sparkCd: 0,
              chainZigZag: false,
            };
          }
        }
      }
      // Ceiling bounce
      if (st.toss && st.y <= b.minFootY) {
        st.y = b.minFootY;
        ts.vy = Math.abs(ts.vy) * 0.68;
        ts.bounces++;
        spawnSparks(st.x, st.y, 5, ['#fde047', '#ffffff'], 'spark');
      }
      // Floor bounce / settle
      if (st.toss && st.y >= b.bottom) {
        st.y = b.bottom;
        if (Math.abs(ts.vy) > 135 && ts.bounces < ts.maxBounces) {
          ts.vy = -Math.abs(ts.vy) * 0.66;
          ts.vx *= 0.82;
          ts.bounces++;
          spawnDust(st.x, st.y);
        } else {
          st.toss = null;
          const safe = findNearestSafeLanding(st.x, st.y, layout, true);
          if (isPositionSafe(st.x, st.y, 'stand', layout)) {
            st.anchor = safe.anchor;
            st.pose = 'happy';
            st.landUntil = now + 180;
            spawnDust(st.x, st.y);
            showBubble('wheee!', 'accent', 1200);
            st.nextActionAt = now + 2200;
          } else {
            startJumpNow(safe.x, safe.y, safe.anchor, () => {
              st.pose = 'happy';
              st.nextActionAt = Date.now() + 2000;
            }, { instant: true });
          }
        }
      }
      if (st.toss && now - ts.startedAt > 2600) {
        st.toss = null;
        const safe = findNearestSafeLanding(st.x, st.y, layout, true);
        startJumpNow(safe.x, safe.y, safe.anchor, () => { st.pose = 'idle'; st.nextActionAt = Date.now() + 2000; }, { instant: true });
      }
    }
    // 3. Wall-Cling & Wall-Slide with friction sparks!
    else if (st.wallSlide) {
      const ws = st.wallSlide;
      if (ws.phase === 'cling') {
        if (now >= ws.holdUntil) ws.phase = 'slide';
      } else {
        ws.vy = Math.min(st.mini ? 64 : 80, ws.vy + 165 * dt);
        st.y += ws.vy * dt;
        ws.sparkCd -= dt;
        if (ws.sparkCd <= 0) {
          ws.sparkCd = 0.11;
          const sx = ws.side === 'left' ? 4 : (st.shellRect.width - 6);
          spawnSparks(sx, st.y, 2, ['#fde047', '#f59e0b', '#ffffff'], 'spark');
        }
        if (st.y >= ws.targetY) {
          st.y = ws.targetY;
          const chain = ws.chainZigZag;
          st.wallSlide = null;
          const layout = getLayout(false);
          if (chain && startWallJumpZigZag(layout)) {
            // chained into zig-zag!
          } else {
            const safe = findNearestSafeLanding(st.x, layout.bounds.bottom, layout, true);
            startJumpNow(safe.x, safe.y, safe.anchor, () => {
              st.pose = 'idle';
              st.nextActionAt = Date.now() + Math.round(2200 * energyCfg().idleMul);
            }, { instant: true });
          }
        }
      }
    }
    // 4. Ceiling Hang & Shimmy!
    else if (st.shimmy) {
      const sh = st.shimmy;
      st.x += sh.vx * dt;
      if (st.x <= sh.anchor.left) { st.x = sh.anchor.left; sh.vx = Math.abs(sh.vx); st.facing = 1; }
      else if (st.x >= sh.anchor.right) { st.x = sh.anchor.right; sh.vx = -Math.abs(sh.vx); st.facing = -1; }
      if (now >= sh.until) {
        st.shimmy = null;
        const layout = getLayout(false);
        const safe = findNearestSafeLanding(st.x, st.y + displayPx() + 14, layout, true);
        startJumpNow(safe.x, safe.y, safe.anchor, () => {
          st.pose = 'happy';
          st.nextActionAt = Date.now() + Math.round(2200 * energyCfg().idleMul);
        }, { flip: true, instant: true, arc: 8 });
      }
    }
    // 5. Speed Dash-Slide with pixel afterimages!
    else if (st.dash) {
      const d = st.dash;
      d.t += dt;
      const p = Math.min(1, d.t / d.dur);
      const ease = 1 - Math.pow(1 - p, 3);
      st.x = d.sx + (d.tx - d.sx) * ease;
      if (p < 0.72) {
        st.pose = 'walk';
        d.ghostCd -= dt;
        if (d.ghostCd <= 0) { d.ghostCd = 0.065; stampGhost(); }
      } else {
        st.pose = 'crouch';
        if (!d.skidded) { d.skidded = true; spawnDust(st.x, st.y); }
      }
      if (p >= 1) {
        st.dash = null;
        st.pose = 'idle';
        st.nextActionAt = now + Math.round(2000 * energyCfg().idleMul);
      }
    }
    // 6. S-Curve Swoop Flight (Swoop the Owl!)
    else if (st.swoop) {
      const sw = st.swoop;
      const b = getLayout(false).bounds;
      sw.t += dt;
      const p = Math.min(1, sw.t / sw.dur);
      const u = p < 0.5 ? 2 * p * p : 1 - Math.pow(-2 * p + 2, 2) / 2;
      const env = Math.sin(p * Math.PI);
      const bx = sw.sx + (sw.tx - sw.sx) * u;
      const by = sw.sy + (sw.ty - sw.sy) * u;
      const dip = Math.sin(p * Math.PI * 2) * sw.amp * env;
      const flap = Math.sin(p * Math.PI * sw.wingCycles) * 3.5 * env;
      const prevY = st.y;
      st.x = Math.max(b.left, Math.min(b.right, bx));
      st.y = Math.max(b.minFootY, Math.min(b.bottom, by + dip + flap));
      st.pose = (st.y - prevY) < -0.35 ? 'fly' : 'glide';
      if (p >= 1) {
        st.x = sw.tx;
        st.y = sw.ty;
        const cb = sw.onLand;
        st.swoop = null;
        if (cb) cb();
      }
    }
    // 7. Gift Parachute Drop (Refill unlock!)
    else if (st.parachute) {
      const pc = st.parachute;
      pc.t += dt;
      st.y += 48 * dt;
      st.x = pc.baseX + Math.sin(pc.t * 4.8) * 12;
      drawWorldProp('parachute', st.x, st.y - footOffsetPx() + 6);
      if (st.y >= pc.targetY) {
        st.y = pc.targetY;
        st.anchor = pc.targetAnchor;
        st.parachute = null;
        if (propCanvas) propCanvas.hidden = true;
        spawnSparks(st.x, st.y, 14, ['#70ebc0', '#ffc453', '#64ceff', '#eb87b3'], 'confetti');
        st.nextActionAt = now + 2600;
      }
    }
    // 8. Keepy-Uppy Bounce Ball!
    else if (st.keepy) {
      const kp = st.keepy;
      kp.bvy += 320 * dt;
      kp.by += kp.bvy * dt;
      const headY = st.y - footOffsetPx() + 4;
      if (kp.by >= headY) {
        kp.by = headY;
        kp.bvy = -(120 + Math.random() * 28);
        kp.bounces++;
        spawnSparks(st.x, headY, 3, ['#7dd3fc', '#fde047'], 'spark');
        if (kp.bounces === 3) showBubble('3x!', 'accent', 900);
      }
      drawWorldProp('ball', st.x, kp.by);
      if (now >= kp.until) {
        st.keepy = null;
        if (propCanvas) propCanvas.hidden = true;
        st.pose = 'idle';
        st.nextActionAt = now + Math.round(2000 * energyCfg().idleMul);
      }
    }
    // 9. Simple fall after gentle drag-drop
    else if (st.fall) {
      st.fall.vy += 680 * dt;
      st.y += st.fall.vy * dt;
      if (st.y >= st.fall.targetY) {
        st.y = st.fall.targetY;
        st.anchor = st.fall.anchor;
        st.stance = st.fall.anchor.stance || 'stand';
        applyAnchorTint(st.anchor);
        st.fall = null;
        st.landUntil = now + 170;
        st.pose = 'happy';
        st.nextActionAt = now + 2400;
        spawnDust(st.x, st.y);
        spawnSparks(st.x, st.y, 6);
      }
    }
    // 10. Parabolic Jump
    else if (st.jump) {
      st.jump.t += dt / st.jump.dur;
      if (st.jump.isFlip) {
        st.jump.ghostCd -= dt;
        if (st.jump.ghostCd <= 0) { st.jump.ghostCd = 0.08; stampGhost(); }
      }
      if (st.jump.t >= 1) {
        st.x = st.jump.tx;
        st.y = st.jump.ty;
        const cb = st.jump.onLand;
        st.jump = null;
        if (cb) cb();
      } else {
        const p = st.jump.t;
        st.x = st.jump.sx + (st.jump.tx - st.jump.sx) * p;
        const linearY = st.jump.sy + (st.jump.ty - st.jump.sy) * p;
        st.y = linearY - Math.sin(p * Math.PI) * st.jump.arc;
      }
    }
    // 11. Walk along safe span
    else if (st.pose === 'walk' && st.anchor && st.anchor.stance === 'stand') {
      const speedMul = st.character === 'bloop' ? (0.45 + 0.9 * Math.abs(Math.sin(nowPerf * 0.008))) : 1;
      st.x += st.vx * speedMul * dt;
      if (st.x <= st.anchor.left) { st.x = st.anchor.left; st.vx = Math.abs(st.vx); st.facing = 1; }
      else if (st.x >= st.anchor.right) { st.x = st.anchor.right; st.vx = -Math.abs(st.vx); st.facing = -1; }
      if (now >= st.nextActionAt) {
        st.vx = 0;
        st.pose = st.anchor.kind === 'bar' ? 'perch' : 'idle';
        st.nextActionAt = now + Math.round(2200 * energyCfg().idleMul);
      }
    }

    // Active Hype Modes (Cook / Start cooking / MegaCook / Swarm it / Zerg it / Mega Swarm it)
    if (st.hype) {
      const hCfg = HYPE_MODES[st.hype.id];
      if (!hCfg || now >= st.hype.until) {
        clearHype();
        if (st.pose === 'pump' && st.workingProviders.length === 0) st.pose = 'idle';
      } else {
        // Sizzling frying pan / blazing MegaCook wok prop right beside mascot
        if (hCfg.prop && !st.treat && !st.keepy && !st.parachute && !st.jump && !st.swoop) {
          const pFrame = Math.floor(nowPerf / (hCfg.mega ? 120 : 180)) % 2;
          const panOffX = st.facing * (st.mini ? 19 : 22);
          const panKey = `${hCfg.prop}${pFrame}`;
          const sw = st.shellRect.width || 344;
          const wx = Math.max(12, Math.min(sw - 12, st.x + panOffX));
          drawWorldProp(panKey, wx, st.y);
        }
        // Periodic hype sparks / embers / mini-afterimages
        st.hype.sparkCd -= dt;
        if (st.hype.sparkCd <= 0) {
          st.hype.sparkCd = hCfg.mega ? 0.19 : 0.30;
          const sx = hCfg.prop ? (st.x + st.facing * (st.mini ? 14 : 20)) : st.x;
          spawnSparks(sx, st.y, hCfg.mega ? 4 : 2, hCfg.sparks, hCfg.sparkKind);
          if (hCfg.mega && Math.random() < 0.35) stampGhost();
        }
        // Animate mini-swarm drones, scampering zerglings & orbiting flamebits!
        const sw = st.shellRect.width || 344;
        const sh = st.shellRect.height || 380;
        const anchorL = (st.anchor && st.anchor.stance === 'stand') ? st.anchor.left : Math.max(14, st.x - 42);
        const anchorR = (st.anchor && st.anchor.stance === 'stand') ? st.anchor.right : Math.min(sw - 14, st.x + 42);
        const spanW = Math.max(24, anchorR - anchorL);
        for (let i = 0; i < st.critters.length; i++) {
          const cr = st.critters[i];
          cr.phase += cr.speed * dt;
          if (cr.mode === 'rush') {
            // Cute Zergling pack rushing back-and-forth across the active bar with little hops!
            const u = 0.5 + 0.5 * Math.sin(cr.phase * 0.72 + i * 0.9);
            const prevX = cr.x;
            cr.x = Math.max(10, Math.min(sw - 10, anchorL + u * spanW));
            const hop = Math.abs(Math.sin(cr.phase * 2.8)) * (st.mini ? 4 : 6);
            cr.y = Math.max(12, Math.min(sh - 8, st.y - (st.mini ? 5 : 7) - hop));
            if (Math.abs(cr.x - prevX) > 0.15) cr.facing = cr.x >= prevX ? 1 : -1;
          } else {
            // Orbiting mini-drones / flamebits weaving a playful figure-8 around the mascot!
            const prevX = cr.x;
            const rx = cr.radius;
            const ry = cr.radius * 0.52;
            cr.x = st.x + Math.cos(cr.phase) * rx;
            cr.y = (st.y - (st.mini ? 12 : 18)) + Math.sin(cr.phase * 2) * ry * 0.65;
            if (Math.abs(cr.x - prevX) > 0.15) cr.facing = cr.x >= prevX ? 1 : -1;
          }
        }
      }
    }

    // Sparks integration
    for (let i = st.sparks.length - 1; i >= 0; i--) {
      const sp = st.sparks[i];
      if (sp.kind === 'confetti') sp.vx += Math.sin(nowPerf * 0.014 + i) * 38 * dt;
      sp.x += sp.vx * dt;
      sp.y += sp.vy * dt;
      sp.vy += sp.gy * dt;
      sp.life -= dt;
      if (sp.life <= 0) st.sparks.splice(i, 1);
    }

    // Ghost afterimage fade
    for (let i = st.ghosts.length - 1; i >= 0; i--) {
      const g = st.ghosts[i];
      g.alpha -= 2.3 * dt;
      const node = ghostNodes[g.slotIdx];
      if (g.alpha <= 0.02) {
        node.el.hidden = true;
        st.ghosts.splice(i, 1);
      } else {
        node.el.style.opacity = g.alpha.toFixed(2);
      }
    }

    // Flying Zzz animation while laying down sleeping
    if (st.pose === 'sleep') {
      st.zzzCd -= dt;
      if (st.zzzCd <= 0) {
        st.zzzCd = 0.85;
        spawnZzz();
      }
    }
    for (let i = st.zzz.length - 1; i >= 0; i--) {
      const z = st.zzz[i];
      z.age += dt;
      z.y -= z.vy * dt;
      if (z.age >= z.maxLife || st.pose !== 'sleep') {
        if (st.pose !== 'sleep') z.age += dt * 3;
        if (z.age >= z.maxLife) st.zzz.splice(i, 1);
      }
    }

    renderActor();
    renderSparks();
    renderCritters(nowPerf);
    renderZzz();

    if (needsContinuousRaf()) st.rafId = requestAnimationFrame(rafStep);
    else scheduleIdleStep();
  }

  function ensureLoop() {
    if (!isActive()) { stopLoops(); return; }
    if (needsContinuousRaf()) {
      if (st.stepTimer !== null) { clearTimeout(st.stepTimer); st.stepTimer = null; }
      if (st.rafId === null) {
        st.lastTickMs = performance.now();
        st.rafId = requestAnimationFrame(rafStep);
      }
    } else {
      if (st.rafId !== null) { cancelAnimationFrame(st.rafId); st.rafId = null; }
      scheduleIdleStep();
    }
  }

  function syncVisibility() {
    if (!stageEl) return;
    const shown = st.initialized && st.enabled && !st.obscured;
    const active = shown && !document.hidden;
    stageEl.hidden = !shown;
    if (!active) {
      stopLoops();
      clearMotionModes();
      clearHype();
      clearVisualPools();
      if (!shown) showBubble('', 'accent', 0);
      st.grab = null;
      st.treat = null;
      return;
    }
    invalidateLayout();
    ensureSafePosition(false);
    renderActor();
    ensureLoop();
  }

  function ensureSafePosition(hopIfUnsafe) {
    const layout = getLayout(false);
    // Keep a sleeping mascot tucked peacefully in its lower-left corner!
    if (st.pose === 'sleep') {
      st.x = layout.bounds.left + 2;
      st.y = layout.bounds.bottom;
      st.stance = 'stand';
      st.facing = 1;
      return;
    }
    if (isPositionSafe(st.x, st.y, st.stance, layout)) return;
    const safe = findNearestSafeLanding(st.x, st.y, layout, true);
    if (hopIfUnsafe && !reduceMotion.matches) {
      startJumpNow(safe.x, safe.y, safe.anchor, () => { st.pose = 'idle'; }, { instant: true });
    } else {
      st.x = safe.x;
      st.y = safe.y;
      st.anchor = safe.anchor;
      st.stance = safe.stance;
      applyAnchorTint(safe.anchor);
    }
  }

  // =========================================================================
  // Direct User Toybox Handlers
  // =========================================================================
  function handlePoke() {
    if (!st.initialized || !st.enabled || st.obscured) return;
    const now = Date.now();
    st.lastActivityMs = now;

    if (now - st.lastPokeClickMs < 380) st.clickStreak++;
    else st.clickStreak = 1;
    st.lastPokeClickMs = now;

    if (st.clickStreak >= 3 && !reduceMotion.matches) {
      st.clickStreak = 0;
      triggerChaosParty();
      return;
    }
    if (st.clickStreak === 2 && !reduceMotion.matches) {
      const megaId = pickHypeMode(HYPE_MEGA_POOL);
      triggerHype(megaId, { durMs: 3200, keepPose: true });
      triggerBackflip(HYPE_MODES[megaId].label);
      return;
    }

    st.pokeUntil = now + POKE_DURATION_MS;
    const isLow = st.alertThreshold > 0 && st.lowestPct <= st.alertThreshold;
    if (!st.hasExtraReset && !isLow) {
      const pokeHype = pickHypeMode(HYPE_ALL_POOL);
      triggerHype(pokeHype, { durMs: 2800 });
      if (!reduceMotion.matches && !st.jump && st.stance === 'stand') {
        const a = st.anchor;
        let hopX = st.x;
        if (a && a.right - a.left >= 18) {
          hopX = Math.max(a.left, Math.min(a.right, st.x + (Math.random() < 0.5 ? -14 : 14)));
        }
        startJumpNow(hopX, st.y, a, () => {
          st.pose = 'pump';
          st.nextActionAt = Date.now() + Math.round(2800 * energyCfg().idleMul);
          renderActor();
        }, { forceHop: true, arc: 18, dur: 0.30 });
      }
      ensureLoop();
      return;
    }

    const msg = st.hasExtraReset
      ? 'extra reset!'
      : `${Math.round(st.lowestPct)}% left!`;
    showBubble(msg, isLow ? 'crit' : 'accent', 1500);
    spawnSparks(st.x, st.y, 9, null, 'spark');

    if (!reduceMotion.matches && !st.jump && st.stance === 'stand') {
      const a = st.anchor;
      let hopX = st.x;
      if (a && a.right - a.left >= 18) {
        hopX = Math.max(a.left, Math.min(a.right, st.x + (Math.random() < 0.5 ? -16 : 16)));
      }
      startJumpNow(hopX, st.y, a, () => {
        st.pose = 'happy';
        st.nextActionAt = Date.now() + Math.round(2200 * energyCfg().idleMul);
        renderActor();
      }, { forceHop: true, arc: 20, dur: 0.32 });
    } else {
      st.pose = 'happy';
      renderActor();
    }
    ensureLoop();
  }

  function onHitPointerDown(e) {
    if (e.button !== 0 || !isActive()) return;
    e.stopPropagation();
    if (st.hoverDodgeTimer !== null) { clearTimeout(st.hoverDodgeTimer); st.hoverDodgeTimer = null; }
    st.lastActivityMs = Date.now();
    st.grab = {
      pointerId: e.pointerId,
      startX: e.clientX,
      startY: e.clientY,
      active: false,
      samples: [{ x: e.clientX, y: e.clientY, t: performance.now() }],
    };
    try { hitEl.setPointerCapture(e.pointerId); } catch {}
  }

  function onHitPointerMove(e) {
    if (!st.grab || st.grab.pointerId !== e.pointerId) return;
    e.stopPropagation();
    const dx = e.clientX - st.grab.startX;
    const dy = e.clientY - st.grab.startY;
    const nowP = performance.now();
    st.grab.samples.push({ x: e.clientX, y: e.clientY, t: nowP });
    if (st.grab.samples.length > 5) st.grab.samples.shift();

    if (!st.grab.active && Math.hypot(dx, dy) > 5) {
      clearMotionModes();
      st.grab.active = true;
      st.vx = 0;
      st.pose = 'drag';
      hitEl.classList.add('is-grabbed');
      showBubble('o_o', 'accent', 900);
      ensureLoop();
    }
    if (st.grab.active && shellEl) {
      const sr = st.shellRect;
      const b = getLayout(false).bounds;
      const nx = Math.max(b.left, Math.min(b.right, Math.round(e.clientX - sr.left)));
      const ny = Math.max(b.minFootY, Math.min(b.bottom, Math.round(e.clientY - sr.top + footOffsetPx() * 0.45)));
      if (Math.abs(nx - st.x) > 1) st.facing = nx >= st.x ? 1 : -1;
      st.x = nx;
      st.y = ny;
      renderActor();
    }
  }

  function onHitPointerUp(e) {
    if (!st.grab || st.grab.pointerId !== e.pointerId) return;
    e.stopPropagation();
    const grab = st.grab;
    st.grab = null;
    st.lastPointerUpMs = Date.now();
    hitEl.classList.remove('is-grabbed');
    try { hitEl.releasePointerCapture(e.pointerId); } catch {}

    if (!grab.active) {
      handlePoke();
      return;
    }

    // Compute flick velocity for wall-ricochet toss!
    const samples = grab.samples;
    const last = samples[samples.length - 1];
    let s0 = samples[0];
    for (let i = samples.length - 1; i >= 0; i--) {
      if (last.t - samples[i].t >= 40) { s0 = samples[i]; break; }
    }
    const dtS = Math.max(0.015, (last.t - s0.t) / 1000);
    let vx = (last.x - s0.x) / dtS;
    let vy = (last.y - s0.y) / dtS;
    const spd = Math.hypot(vx, vy);

    if (spd >= 150 && !reduceMotion.matches) {
      const maxSpd = st.mini ? 620 : 800;
      if (spd > maxSpd) { vx = (vx / spd) * maxSpd; vy = (vy / spd) * maxSpd; }
      st.toss = { vx, vy, bounces: 0, maxBounces: 5, startedAt: Date.now() };
      st.pose = 'flip';
      showBubble('weee!', 'accent', 900);
      ensureLoop();
      return;
    }

    // Gentle drop onto nearest verified safe landing
    const layout = getLayout(true);
    const safe = findNearestSafeLanding(st.x, st.y, layout, true);
    if (safe.y <= st.y + 6 || reduceMotion.matches) {
      startJumpNow(safe.x, safe.y, safe.anchor, () => {
        st.pose = 'happy';
        st.nextActionAt = Date.now() + 2200;
      }, { instant: true });
    } else {
      st.x = safe.x;
      st.pose = 'jump';
      st.fall = { vy: 20, targetY: safe.y, anchor: safe.anchor };
      ensureLoop();
    }
  }

  function onHitContextMenu(e) {
    e.preventDefault();
    e.stopPropagation();
    if (!isActive()) return;

    // Shift + Right-click -> quick-cycle Character!
    if (e.shiftKey) {
      const next = CHARACTER_ORDER[(CHARACTER_ORDER.indexOf(st.character) + 1) % CHARACTER_ORDER.length];
      setCharacter(next);
      showBubble(`${CHAR_TRAITS[next].name}!`, 'accent', 1500);
      if (onPrefChange) onPrefChange({ mascotCharacter: next });
      return;
    }
    // Alt + Right-click -> quick-cycle Palette!
    if (e.altKey) {
      const next = PALETTE_ORDER[(PALETTE_ORDER.indexOf(st.palette) + 1) % PALETTE_ORDER.length];
      setPalette(next);
      showBubble(`${next}!`, 'accent', 1500);
      if (onPrefChange) onPrefChange({ mascotPalette: next });
      return;
    }
    // Plain Right-click -> drop a pixel treat!
    spawnTreatDrop();
  }

  function handleHoverEnter() {
    if (!isActive() || reduceMotion.matches || st.jump || st.fall || st.toss || (st.grab && st.grab.active) || st.dragging) return;
    if (st.pose === 'sleep') {
      st.lastActivityMs = Date.now();
      st.pose = 'wave';
      showBubble('hi!', 'accent', 1200);
      st.nextActionAt = Date.now() + 2000;
      renderActor();
      ensureLoop();
      return;
    }
    if (st.hoverDodgeTimer !== null) clearTimeout(st.hoverDodgeTimer);
    st.hoverDodgeTimer = setTimeout(() => {
      st.hoverDodgeTimer = null;
      if (!isActive() || st.jump || st.fall || st.toss || (st.grab && st.grab.active)) return;
      const layout = getLayout(false);
      const safe = findNearestSafeLanding(st.x > layout.bounds.sw / 2 ? st.x - 58 : st.x + 58, st.y, layout, true);
      jumpTo(safe.x, safe.y, safe.anchor, () => {
        st.pose = 'idle';
        st.nextActionAt = Date.now() + 2600;
      });
    }, 680);
  }

  function handleHoverLeave() {
    if (st.hoverDodgeTimer !== null) {
      clearTimeout(st.hoverDodgeTimer);
      st.hoverDodgeTimer = null;
    }
  }

  function handleShellPointerMove(e) {
    if (!isActive() || reduceMotion.matches || st.jump || st.fall || st.toss || st.swoop || (st.grab && st.grab.active) || st.pose === 'walk' || st.pose === 'sleep' || st.stance === 'wall') return;
    const sr = st.shellRect;
    const mx = e.clientX - sr.left;
    const my = e.clientY - sr.top;
    if (Math.hypot(mx - st.x, my - (st.y - 12)) < 90) {
      const nextFacing = mx >= st.x ? 1 : -1;
      if (nextFacing !== st.facing) {
        st.facing = nextFacing;
        renderActor();
      }
    }
  }

  // =========================================================================
  // Initialization & Public API
  // =========================================================================
  function init(shell, mainView, opts) {
    if (st.initialized || !shell || !mainView) return;
    shellEl = shell;
    mainViewEl = mainView;
    onPrefChange = (opts && typeof opts.onPreferenceChange === 'function') ? opts.onPreferenceChange : null;
    stageEl = document.getElementById('mascot-stage');
    if (!stageEl) return;

    stageEl.textContent = '';

    // 1. Pooled portals
    portalInEl = document.createElement('div');
    portalInEl.className = 'mascot-portal is-cyan';
    portalInEl.hidden = true;
    portalOutEl = document.createElement('div');
    portalOutEl.className = 'mascot-portal is-amber';
    portalOutEl.hidden = true;
    stageEl.append(portalInEl, portalOutEl);

    // 2. Pooled afterimage canvases
    ghostNodes = [];
    for (let i = 0; i < GHOST_POOL_SIZE; i++) {
      const gc = document.createElement('canvas');
      gc.className = 'mascot-ghost';
      gc.width = GRID;
      gc.height = GRID;
      gc.hidden = true;
      const gctx = gc.getContext('2d');
      if (gctx) gctx.imageSmoothingEnabled = false;
      stageEl.appendChild(gc);
      ghostNodes.push({ el: gc, ctx: gctx });
    }

    // 3. World-space prop canvas
    propCanvas = document.createElement('canvas');
    propCanvas.className = 'mascot-prop';
    propCanvas.width = 24;
    propCanvas.height = 24;
    propCanvas.hidden = true;
    propCtx = propCanvas.getContext('2d');
    if (propCtx) propCtx.imageSmoothingEnabled = false;
    stageEl.appendChild(propCanvas);

    // 4. Main mascot actor
    actorEl = document.createElement('div');
    actorEl.className = 'mascot-actor no-drag';

    canvasEl = document.createElement('canvas');
    canvasEl.className = 'mascot-canvas';
    st.mini = shellEl.classList.contains('is-mini');
    stageEl.classList.toggle('is-mini', st.mini);
    const initPx = GRID * backingScale();
    canvasEl.width = initPx;
    canvasEl.height = initPx;
    ctx = canvasEl.getContext('2d');
    if (ctx) ctx.imageSmoothingEnabled = false;

    hitEl = document.createElement('button');
    hitEl.type = 'button';
    hitEl.className = 'mascot-hit no-drag';
    hitEl.tabIndex = -1;
    hitEl.setAttribute('aria-hidden', 'true');
    hitEl.addEventListener('pointerdown', onHitPointerDown);
    hitEl.addEventListener('pointermove', onHitPointerMove);
    hitEl.addEventListener('pointerup', onHitPointerUp);
    hitEl.addEventListener('pointercancel', onHitPointerUp);
    hitEl.addEventListener('contextmenu', onHitContextMenu);
    hitEl.addEventListener('click', (e) => {
      e.stopPropagation();
      if (Date.now() - st.lastPointerUpMs > 80) handlePoke();
    });
    hitEl.addEventListener('pointerenter', handleHoverEnter);
    hitEl.addEventListener('pointerleave', handleHoverLeave);

    bubbleEl = document.createElement('span');
    bubbleEl.className = 'mascot-bubble';
    bubbleEl.hidden = true;

    actorEl.append(canvasEl, hitEl, bubbleEl);
    stageEl.appendChild(actorEl);

    // 5. Pooled mini-swarm / zergling / flamebit critters
    critterNodes = [];
    for (let i = 0; i < CRITTER_POOL_SIZE; i++) {
      const cc = document.createElement('canvas');
      cc.className = 'mascot-critter';
      cc.width = 16;
      cc.height = 16;
      cc.hidden = true;
      const cctx = cc.getContext('2d');
      if (cctx) cctx.imageSmoothingEnabled = false;
      stageEl.appendChild(cc);
      critterNodes.push({ el: cc, ctx: cctx });
    }

    // 6. Pooled flying Zzz letters
    zzzNodes = [];
    for (let i = 0; i < ZZZ_POOL_SIZE; i++) {
      const zn = document.createElement('span');
      zn.className = 'mascot-zzz';
      zn.setAttribute('aria-hidden', 'true');
      zn.hidden = true;
      stageEl.appendChild(zn);
      zzzNodes.push(zn);
    }

    // 7. Pooled sparks
    sparkNodes = [];
    for (let i = 0; i < SPARK_POOL_SIZE; i++) {
      const sp = document.createElement('i');
      sp.className = 'mascot-spark';
      sp.hidden = true;
      stageEl.appendChild(sp);
      sparkNodes.push(sp);
    }

    st.initialized = true;
    st.theme = document.documentElement.dataset.theme === 'light' ? 'light' : 'dark';

    const layout = getLayout(true);
    const startA = layout.topbar[0] || layout.floor[0];
    if (startA) {
      st.x = Math.round((startA.left + startA.right) / 2);
      st.y = startA.y;
      st.anchor = startA;
    }
    st.nextActionAt = Date.now() + 900;

    shellEl.addEventListener('pointermove', handleShellPointerMove, { passive: true });

    document.addEventListener('visibilitychange', () => {
      if (!document.hidden) {
        st.lastActivityMs = Date.now();
        st.nextActionAt = Date.now() + 900;
      }
      syncVisibility();
      if (isActive()) requestAnimationFrame(() => dispatchBehavior(false));
    });

    reduceMotion.addEventListener('change', () => {
      st.lastDrawKey = '';
      if (reduceMotion.matches) {
        clearMotionModes();
        clearVisualPools();
      }
      syncVisibility();
    });

    mainViewEl.addEventListener('scroll', () => {
      invalidateLayout();
      if (!isActive() || st.jump || st.fall || st.toss || st.swoop) return;
      ensureSafePosition(false);
      renderActor();
    }, { passive: true });

    window.addEventListener('resize', () => {
      invalidateLayout();
      if (!isActive()) return;
      ensureSafePosition(false);
      renderActor();
    }, { passive: true });

    syncVisibility();
    if (isActive()) requestAnimationFrame(() => dispatchBehavior(false));
  }

  function setEnabled(enabled) {
    const next = Boolean(enabled);
    if (st.enabled === next) return;
    st.enabled = next;
    if (next) {
      st.lastActivityMs = Date.now();
      st.nextActionAt = Date.now() + 700;
    }
    syncVisibility();
    if (next && isActive()) dispatchBehavior(true);
  }

  function setTheme(theme) {
    const next = theme === 'light' ? 'light' : 'dark';
    if (st.theme === next) return;
    st.theme = next;
    st.lastDrawKey = '';
    cachedDerivedPal = { key: '', pal: null };
    if (isActive()) renderActor();
  }

  function setCharacter(charId) {
    const next = CHARACTER_ORDER.includes(charId) ? charId : 'pip';
    if (st.character === next) return;
    st.character = next;
    st.lastDrawKey = '';
    st.frame = 0;
    if (isActive()) {
      spawnSparks(st.x, st.y, 9, null, 'confetti');
      st.pose = 'happy';
      st.nextActionAt = Date.now() + 1400;
      renderActor();
      ensureLoop();
    }
  }

  function setPalette(palId) {
    const next = PALETTE_ORDER.includes(palId) ? palId : 'chameleon';
    if (st.palette === next) return;
    st.palette = next;
    st.lastDrawKey = '';
    cachedDerivedPal = { key: '', pal: null };
    applyAnchorTint(st.anchor);
    if (isActive()) {
      spawnSparks(st.x, st.y, 8, null, 'spark');
      renderActor();
    }
  }

  function setEnergy(energyId) {
    const next = ENERGY_ORDER.includes(energyId) ? energyId : 'lively';
    if (st.energy === next) return;
    st.energy = next;
    if (isActive()) {
      st.nextActionAt = Date.now() + Math.round(900 * energyCfg().idleMul);
      ensureLoop();
    }
  }

  function setMini(mini) {
    const next = Boolean(mini);
    if (st.mini === next) return;
    st.mini = next;
    st.lastDrawKey = '';
    invalidateLayout();
    if (stageEl) stageEl.classList.toggle('is-mini', next);
    if (canvasEl) {
      const px = GRID * backingScale();
      if (canvasEl.width !== px || canvasEl.height !== px) {
        canvasEl.width = px;
        canvasEl.height = px;
        if (ctx) ctx.imageSmoothingEnabled = false;
      }
    }
    clearMotionModes();
    syncVisibility();
    if (isActive()) requestAnimationFrame(() => dispatchBehavior(true));
  }

  function setObscured(obscured) {
    const next = Boolean(obscured);
    if (st.obscured === next) return;
    st.obscured = next;
    if (!next) {
      st.lastActivityMs = Date.now();
      st.nextActionAt = Date.now() + 900;
    }
    syncVisibility();
  }

  function setLoading(loading, failed) {
    st.loading = Boolean(loading);
    st.refreshFailed = Boolean(failed);
    // Routine background quota refreshes must NOT wake the mascot from its cozy nap!
    if (!isActive()) return;
    if (st.refreshFailed) {
      st.lastActivityMs = Date.now();
      showBubble('retry?', 'warn', 2000);
    }
    ensureLoop();
  }

  function setDragging(dragging) {
    const next = Boolean(dragging);
    if (st.dragging === next) return;
    st.dragging = next;
    st.lastActivityMs = Date.now();
    if (!isActive()) return;
    if (next) dispatchBehavior(false);
    else setTimeout(() => {
      invalidateLayout();
      if (isActive() && !st.dragging) dispatchBehavior(true);
    }, 240);
  }

  function onSnapshot(summary) {
    if (!summary || typeof summary !== 'object') return;
    const prevPaused = st.pausedCount;
    const prevStage = st.minRingStage;
    const wasAlert = st.alertThreshold > 0 && st.lowestPct <= st.alertThreshold;

    st.lowestPct = Number.isFinite(summary.lowestPct) ? summary.lowestPct : 100;
    st.alertThreshold = Number(summary.alertThreshold) || 0;
    st.hasFastPace = Boolean(summary.hasFastPace);
    st.pausedCount = Number(summary.pausedCount) || 0;
    st.minRingStage = summary.minRingStage || null;
    st.empty = Boolean(summary.empty);
    invalidateLayout();

    const isAlertNow = st.alertThreshold > 0 && st.lowestPct <= st.alertThreshold;
    if (isAlertNow && !wasAlert) {
      st.lastActivityMs = Date.now();
      st.alertBurstUntil = Date.now() + ALERT_BURST_MS;
      showBubble(`${Math.max(0, Math.round(st.lowestPct))}% left!`, 'crit', 2800);
      if (isActive()) dispatchBehavior(true);
      return;
    }

    if (st.pausedCount > 0 && (prevPaused === 0 || (st.minRingStage === 'green' && prevStage !== 'green'))) {
      st.lastActivityMs = Date.now();
      if (st.minRingStage === 'green') showBubble('almost!', 'accent', 2000);
      if (isActive()) dispatchBehavior(false);
      return;
    }

    if (isActive() && !needsContinuousRaf()) {
      ensureSafePosition(st.pose !== 'sleep');
      renderActor();
    }
  }

  function onActivity(workingKeys, activeRunCount) {
    const next = Array.isArray(workingKeys) ? workingKeys : [];
    const prevSet = new Set(st.workingProviders);
    const hadWorking = st.workingProviders.length > 0;
    const prevRunCount = st.workingRunCount || 0;
    const nextRunCount = Math.max(next.length, Number.isFinite(activeRunCount) ? activeRunCount : next.length);
    const newlyStarted = next.find((k) => !prevSet.has(k)) || null;
    const escalated = hadWorking && nextRunCount >= 2 && nextRunCount > prevRunCount;
    st.workingProviders = next;
    st.workingRunCount = nextRunCount;
    invalidateLayout();

    if (!isActive()) return;
    if (next.length > 0 && (!hadWorking || newlyStarted || escalated)) {
      st.lastActivityMs = Date.now();
      const layout = getLayout(true);
      const focusKey = newlyStarted || next[0];
      const t = layout.workingBars.find((b) => b.accountId === focusKey) || layout.workingBars[0];
      const useMega = nextRunCount >= 2 || next.length >= 2 || escalated;
      const modeId = pickHypeMode(useMega ? HYPE_MEGA_POOL : HYPE_START_POOL);
      if (t) {
        jumpTo(t.targetX ?? ((t.left + t.right) / 2), t.y, t, () => {
          st.pose = 'pump';
          st.facing = 1;
          triggerHype(modeId);
          st.nextActionAt = Date.now() + Math.round(3800 * energyCfg().idleMul);
        });
      } else {
        triggerHype(modeId);
      }
    } else if (hadWorking && next.length === 0) {
      clearHype();
      st.lastActivityMs = Date.now();
      triggerBackflip('GG!');
      setTimeout(() => {
        if (isActive()) {
          st.pose = 'trophy';
          renderActor();
        }
      }, 540);
    }
  }

  function onQuotaAlert(payload) {
    if (!payload) return;
    st.lastActivityMs = Date.now();
    st.alertBurstUntil = Date.now() + ALERT_BURST_MS;
    showBubble('low quota!', 'crit', 3000);
    if (isActive()) dispatchBehavior(true);
  }

  function onRefill(evt) {
    st.lastActivityMs = Date.now();
    st.refillUntil = Date.now() + REFILL_PARTY_MS;
    showBubble(evt && evt.unlocked ? 'unlocked!' : '+100%!', 'accent', 3000);
    if (isActive()) {
      setTimeout(() => {
        invalidateLayout();
        if (isActive()) dispatchBehavior(true);
      }, 340);
    }
  }

  function onResetIndex(info) {
    if (!info || typeof info !== 'object') return;
    const wasAnnounced = st.hasExtraReset;
    const wasOpen = st.extraResetPanelOpen;
    st.hasExtraReset = Boolean(info.hasAnnouncement);
    st.extraResetPanelOpen = Boolean(info.panelOpen);
    st.extraResetKinds = Array.isArray(info.kinds) ? info.kinds : [];
    invalidateLayout();

    if (!isActive()) return;
    if (st.hasExtraReset && (!wasAnnounced || (st.extraResetPanelOpen && !wasOpen))) {
      st.lastActivityMs = Date.now();
      st.extraResetBurstUntil = Date.now() + EXTRA_RESET_BURST_MS;
      requestAnimationFrame(() => dispatchBehavior(true));
    } else if (!st.hasExtraReset && wasAnnounced) {
      st.extraResetBurstUntil = 0;
      dispatchBehavior(false);
    } else if (st.extraResetPanelOpen !== wasOpen) {
      requestAnimationFrame(() => {
        ensureSafePosition(true);
        renderActor();
      });
    }
  }

  function onPing(providerType) {
    st.lastActivityMs = Date.now();
    st.pingProvider = providerType || null;
    st.pingUntil = Date.now() + PING_DURATION_MS;
    showBubble('zap!', 'accent', 1500);
    if (isActive()) dispatchBehavior(true);
  }

  function refreshAnchors() {
    invalidateLayout();
    if (!isActive()) return;
    if (!needsContinuousRaf()) ensureSafePosition(st.pose !== 'sleep');
    renderActor();
  }

  window.UsageWatchMascot = Object.freeze({
    greetingLabel(index) { return HYPE_MODES[HYPE_START_POOL[index]].label; },
    drawGreeting(canvas, frame, pose) {
      const ctx = canvas.getContext('2d');
      const poses = getSpriteFrames('pip', pose);
      ctx.clearRect(0, 0, 20, 20);
      poses[frame % poses.length].forEach((row, y) => {
        for (let x = 0; x < row.length; x++) {
          if (row[x] === '.') continue;
          ctx.fillStyle = BASE_PALETTES.gold.dark[row[x]];
          ctx.fillRect(x, y, 1, 1);
        }
      });
    },
    init,
    setEnabled,
    setTheme,
    setCharacter,
    setPalette,
    setEnergy,
    setMini,
    setObscured,
    setLoading,
    setDragging,
    onSnapshot,
    onActivity,
    onQuotaAlert,
    onRefill,
    onResetIndex,
    onPing,
    refreshAnchors,
  });
})();
