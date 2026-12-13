const path = require('path');
const { app, BrowserWindow, Tray, Menu, ipcMain, screen, nativeImage, shell, safeStorage } = require('electron');
const { loadConfig, updateConfig } = require('../core/config');
const { QuotaEngine } = require('../core/engine');
const { AccountWatcher } = require('../core/account_watcher');
const { AppUpdater } = require('../core/updater');
const { createQuotaAlerts } = require('../core/quota_alerts');
const collectAlerts = createQuotaAlerts();
const { supportUrl } = require('../project.json');
const { createTrayIconPng } = require('./tray-icon');

let mainWindow = null;
let tray = null;
let pollTimer = null;
let activityTimer = null;
let activityInFlight = false;
let postWorkRefreshTimer = null;
let updateStartupTimer = null;
let updateIntervalTimer = null;
let saveBoundsTimer = null;
let resizeAnimTimer = null;
let resizeTarget = null;
let programmaticResizeUntil = 0;
let verticalAnchor = null; // 'top' | 'bottom' — remembered from user drag/snap so auto-fit never drifts off a docked corner
let isQuitting = false;
let latestSnapshot = null;
let latestActivity = {};
let lastActivityJson = '';

const ACTIVITY_POLL_MS = 500;
const UPDATE_STARTUP_DELAY_MS = 4000;
const UPDATE_INTERVAL_MS = 6 * 60 * 60 * 1000;

const engine = new QuotaEngine({
  accountRegistryOpts: { storage: process.platform === 'win32' ? safeStorage : null }
});
const accountWatcher = new AccountWatcher();
const updater = new AppUpdater({
  isPackaged: app.isPackaged,
  onStateChange: (st) => {
    if (mainWindow && !mainWindow.isDestroyed()) {
      mainWindow.webContents.send('updater:state', st);
    }
    rebuildTrayMenu();
  }
});

const DEFAULT_WIDTH = 344;
const DEFAULT_HEIGHT = 380;
const MIN_WIDTH = 240;
const MIN_HEIGHT = 96;
const MARGIN = 14;

function clampBoundsToDisplay(bounds) {
  const display = screen.getDisplayMatching({
    x: Math.round(bounds.x || 0),
    y: Math.round(bounds.y || 0),
    width: Math.max(MIN_WIDTH, Math.round(bounds.width || DEFAULT_WIDTH)),
    height: Math.max(MIN_HEIGHT, Math.round(bounds.height || DEFAULT_HEIGHT))
  }) || screen.getPrimaryDisplay();
  const wa = display.workArea;

  const width = Math.max(MIN_WIDTH, Math.min(wa.width - MARGIN, Math.round(bounds.width || DEFAULT_WIDTH)));
  const height = Math.max(MIN_HEIGHT, Math.min(wa.height - MARGIN, Math.round(bounds.height || DEFAULT_HEIGHT)));
  const x = Math.max(wa.x, Math.min(wa.x + wa.width - width, Math.round(bounds.x)));
  const y = Math.max(wa.y, Math.min(wa.y + wa.height - height, Math.round(bounds.y)));
  return { x, y, width, height };
}

function isBoundsVisible(bounds) {
  if (!bounds || typeof bounds.x !== 'number' || typeof bounds.y !== 'number') return false;
  const displays = screen.getAllDisplays();
  const cx = bounds.x + Math.min(bounds.width || DEFAULT_WIDTH, 120) / 2;
  const cy = bounds.y + 40;
  return displays.some((d) => {
    const wa = d.workArea;
    return cx >= wa.x && cx <= wa.x + wa.width && cy >= wa.y && cy <= wa.y + wa.height;
  });
}

function getDefaultCornerBounds(width = DEFAULT_WIDTH, height = DEFAULT_HEIGHT, corner = 'top-right') {
  const cursor = screen.getCursorScreenPoint();
  const display = screen.getDisplayNearestPoint(cursor) || screen.getPrimaryDisplay();
  const wa = display.workArea;

  const w = Math.max(MIN_WIDTH, Math.min(wa.width - MARGIN * 2, width));
  const h = Math.max(MIN_HEIGHT, Math.min(wa.height - MARGIN * 2, height));

  let x = wa.x + wa.width - w - MARGIN;
  let y = wa.y + MARGIN;
  if (corner === 'top-left') {
    x = wa.x + MARGIN;
    y = wa.y + MARGIN;
  } else if (corner === 'bottom-left') {
    x = wa.x + MARGIN;
    y = wa.y + wa.height - h - MARGIN;
  } else if (corner === 'bottom-right') {
    x = wa.x + wa.width - w - MARGIN;
    y = wa.y + wa.height - h - MARGIN;
  }
  return { x: Math.round(x), y: Math.round(y), width: Math.round(w), height: Math.round(h) };
}

function getWindowBoundsForConfig(cfg) {
  const saved = cfg.ui?.bounds;
  if (saved && isBoundsVisible(saved)) {
    return clampBoundsToDisplay(saved);
  }
  return getDefaultCornerBounds(DEFAULT_WIDTH, DEFAULT_HEIGHT, 'top-right');
}

function getLowestRemainingPct(snapshot) {
  if (!snapshot || !Array.isArray(snapshot.providers)) return null;
  let lowest = null;
  for (const p of snapshot.providers) {
    for (const s of p.sections || []) {
      for (const b of s.buckets || []) {
        if (typeof b.remainingPct === 'number' && !b.blockedBy) {
          if (lowest === null || b.remainingPct < lowest) lowest = b.remainingPct;
        }
      }
    }
  }
  return lowest;
}

function getPastDueCount(snapshot) {
  if (!snapshot || !Array.isArray(snapshot.providers)) return 0;
  let count = 0;
  for (const p of snapshot.providers) {
    if (p.subscription && p.subscription.status === 'past_due') count += 1;
  }
  return count;
}

function updateTrayAppearance(snapshot) {
  if (!tray) return;
  const lowest = getLowestRemainingPct(snapshot);
  const pastDue = getPastDueCount(snapshot);
  let accent = '#70EBC0';
  if (pastDue > 0 || (lowest !== null && lowest < 20)) accent = '#FF828C';
  else if (lowest !== null && lowest < 50) accent = '#FFC471';

  const img = nativeImage.createFromBuffer(createTrayIconPng(accent));
  tray.setImage(img.resize({ width: 16, height: 16 }));

  const count = snapshot?.providers?.length || 0;
  const parts = [];
  if (lowest !== null) {
    parts.push(`${count} provider${count === 1 ? '' : 's'} (lowest ${Math.round(lowest)}% left)`);
  } else if (count > 0) {
    parts.push(`${count} provider${count === 1 ? '' : 's'}`);
  }
  if (pastDue > 0) {
    parts.push(`${pastDue} payment due`);
  }
  tray.setToolTip(parts.length > 0 ? `Usage Watch: ${parts.join(' · ')}` : 'Usage Watch');
}

function rebuildTrayMenu() {
  if (!tray) return;
  const cfg = loadConfig();
  const visible = Boolean(mainWindow && mainWindow.isVisible());

  const menu = Menu.buildFromTemplate([
    {
      label: visible ? 'Hide Window' : 'Show Window',
      click: () => toggleWindowVisibility()
    },
    {
      label: 'Pin on Top',
      type: 'checkbox',
      checked: Boolean(cfg.ui.pinned),
      click: () => togglePin()
    },
    {
      label: 'Snap to Corner',
      submenu: [
        { label: 'Top Right', click: () => snapWindowToCorner('top-right') },
        { label: 'Bottom Right', click: () => snapWindowToCorner('bottom-right') },
        { label: 'Top Left', click: () => snapWindowToCorner('top-left') },
        { label: 'Bottom Left', click: () => snapWindowToCorner('bottom-left') }
      ]
    },
    { type: 'separator' },
    {
      label: 'Refresh Now',
      click: () => runPoll({ force: true })
    },
    {
      label: 'Discover Agents (ACP)',
      click: () => runAcpDiscovery(true)
    },
    (() => {
      const u = updater.getState();
      if (u.status === 'available' && u.latestVersion) {
        return {
          label: `Update to v${u.latestVersion}…`,
          click: () => {
            if (mainWindow && !mainWindow.isDestroyed()) {
              mainWindow.show();
              mainWindow.focus();
            }
            if (u.canAutoUpdate) {
              updater.downloadAndApply(() => {
                isQuitting = true;
                app.quit();
              });
            } else if (u.releaseUrl) {
              shell.openExternal(u.releaseUrl);
            }
          }
        };
      }
      return {
        label: u.status === 'checking' ? 'Checking for Updates…' : 'Check for Updates',
        enabled: u.status !== 'checking' && u.status !== 'downloading' && u.status !== 'applying',
        click: () => updater.checkForUpdates()
      };
    })(),
    { type: 'separator' },
    {
      label: 'Quit Usage Watch',
      click: () => {
        isQuitting = true;
        app.quit();
      }
    }
  ]);
  tray.setContextMenu(menu);
}

function applyWindowConfig(cfg, prev) {
  if (!mainWindow || mainWindow.isDestroyed()) return;
  if (cfg.ui.pinned !== prev.ui.pinned) {
    mainWindow.setAlwaysOnTop(Boolean(cfg.ui.pinned), 'floating');
    rebuildTrayMenu();
  }
  if (cfg.ui.opacity !== prev.ui.opacity) mainWindow.setOpacity(cfg.ui.opacity);
  if (cfg.ui.theme !== prev.ui.theme) {
    mainWindow.setBackgroundColor(cfg.ui.theme === 'light' ? '#EFF2F6' : '#0E1014');
  }
  if (cfg.ui.launchAtLogin !== prev.ui.launchAtLogin) {
    try {
      app.setLoginItemSettings({
        openAtLogin: Boolean(cfg.ui.launchAtLogin),
        path: process.env.PORTABLE_EXECUTABLE_FILE || process.execPath
      });
    } catch {}
  }
}

function rendererConfig(cfg) {
  const providers = {};
  for (const [id, { enabled, tint, subscription }] of Object.entries(cfg.providers)) {
    providers[id] = { enabled, tint, subscription };
  }
  return { ...cfg, providers };
}

function toggleWindowVisibility() {
  if (!mainWindow || mainWindow.isDestroyed()) return;
  if (mainWindow.isVisible()) {
    mainWindow.hide();
  } else {
    mainWindow.show();
    mainWindow.focus();
  }
  rebuildTrayMenu();
}

function togglePin() {
  const cfg = loadConfig();
  const next = updateConfig({ ui: { pinned: !cfg.ui.pinned } });
  applyWindowConfig(next, cfg);
  if (mainWindow && !mainWindow.isDestroyed()) {
    mainWindow.webContents.send('config:updated', rendererConfig(next));
  }
  return rendererConfig(next);
}

function snapWindowToCorner(corner) {
  if (!mainWindow || mainWindow.isDestroyed()) return;
  const cur = mainWindow.getBounds();
  const display = screen.getDisplayMatching(cur) || screen.getPrimaryDisplay();
  const wa = display.workArea;
  const w = Math.min(cur.width, wa.width - MARGIN * 2);
  const h = Math.min(cur.height, wa.height - MARGIN * 2);

  let x = wa.x + wa.width - w - MARGIN;
  let y = wa.y + MARGIN;
  verticalAnchor = 'top';
  if (corner === 'top-left') { x = wa.x + MARGIN; y = wa.y + MARGIN; verticalAnchor = 'top'; }
  else if (corner === 'bottom-left') { x = wa.x + MARGIN; y = wa.y + wa.height - h - MARGIN; verticalAnchor = 'bottom'; }
  else if (corner === 'bottom-right') { x = wa.x + wa.width - w - MARGIN; y = wa.y + wa.height - h - MARGIN; verticalAnchor = 'bottom'; }

  const nextBounds = clampBoundsToDisplay({ x, y, width: w, height: h });
  mainWindow.setBounds(nextBounds);
  updateConfig({ ui: { bounds: nextBounds } });
}

function cancelResizeAnim() {
  resizeTarget = null;
  if (resizeAnimTimer) {
    clearInterval(resizeAnimTimer);
    resizeAnimTimer = null;
  }
}

function fitWindowToHeight(desiredHeight, opts = {}) {
  if (!mainWindow || mainWindow.isDestroyed()) return;
  const cfg = loadConfig();
  if (opts.auto && cfg.ui.autoFit === false) return;

  const cur = mainWindow.getBounds();
  const display = screen.getDisplayMatching(cur) || screen.getPrimaryDisplay();
  const wa = display.workArea;
  const maxH = wa.height - MARGIN * 2;
  const nextH = Math.max(MIN_HEIGHT, Math.min(maxH, Math.ceil(desiredHeight)));

  if (resizeTarget?.height === nextH && resizeTarget.width === cur.width && !opts.instant) return;
  cancelResizeAnim();
  if (Math.abs(nextH - cur.height) < 2) return;

  // Keep docked corner anchored consistently across grow/shrink cycles
  if (!verticalAnchor) {
    const distTop = cur.y - wa.y;
    const distBottom = (wa.y + wa.height) - (cur.y + cur.height);
    verticalAnchor = distBottom < distTop ? 'bottom' : 'top';
  }
  const nextY = verticalAnchor === 'bottom' ? (cur.y + cur.height - nextH) : cur.y;

  const target = clampBoundsToDisplay({ x: cur.x, y: nextY, width: cur.width, height: nextH });
  const durationMs = Math.abs(nextH - cur.height) > 160 ? 180 : 135;
  const startTime = Date.now();
  const startY = cur.y;
  const startH = cur.height;
  const deltaY = target.y - startY;
  const deltaH = target.height - startH;

  programmaticResizeUntil = startTime + durationMs + 220;

  if (opts.instant || !mainWindow.isVisible() || (Math.abs(deltaH) <= 10 && Math.abs(deltaY) <= 10)) {
    mainWindow.setBounds(target);
    updateConfig({ ui: { bounds: target } });
    return;
  }

  resizeTarget = target;
  resizeAnimTimer = setInterval(() => {
    if (!mainWindow || mainWindow.isDestroyed()) {
      cancelResizeAnim();
      return;
    }
    const elapsed = Date.now() - startTime;
    const t = Math.min(1, elapsed / durationMs);
    const ease = 1 - Math.pow(1 - t, 3);
    const stepBounds = {
      x: target.x,
      y: Math.round(startY + deltaY * ease),
      width: target.width,
      height: Math.round(startH + deltaH * ease)
    };
    programmaticResizeUntil = Date.now() + 180;
    mainWindow.setBounds(stepBounds);
    if (t >= 1) {
      cancelResizeAnim();
      programmaticResizeUntil = Date.now() + 180;
      updateConfig({ ui: { bounds: target } });
    }
  }, 16);
}

function scheduleSaveBounds() {
  if (Date.now() < programmaticResizeUntil) return;
  if (saveBoundsTimer) clearTimeout(saveBoundsTimer);
  saveBoundsTimer = setTimeout(() => {
    if (!mainWindow || mainWindow.isDestroyed()) return;
    if (Date.now() < programmaticResizeUntil) return;
    const bounds = mainWindow.getBounds();
    updateConfig({ ui: { bounds } });
  }, 350);
}

function scheduleUpdateChecks() {
  if (updateStartupTimer) {
    clearTimeout(updateStartupTimer);
    updateStartupTimer = null;
  }
  if (updateIntervalTimer) {
    clearInterval(updateIntervalTimer);
    updateIntervalTimer = null;
  }
  const cfg = loadConfig();
  if (cfg.ui.autoCheckUpdates === false) return;

  updateStartupTimer = setTimeout(() => {
    updateStartupTimer = null;
    updater.checkForUpdates();
  }, UPDATE_STARTUP_DELAY_MS);

  updateIntervalTimer = setInterval(() => {
    updater.checkForUpdates();
  }, UPDATE_INTERVAL_MS);
}

function scheduleNextPoll() {
  if (pollTimer) clearInterval(pollTimer);
  const cfg = loadConfig();
  const ms = Math.max(15, cfg.ui.pollSeconds || 45) * 1000;
  pollTimer = setInterval(() => {
    runPoll({ force: false });
  }, ms);
}

function stopActivityPolling() {
  if (activityTimer) {
    clearInterval(activityTimer);
    activityTimer = null;
  }
  engine.activityTracker.dispose();
}

function startActivityPolling() {
  stopActivityPolling();
  engine.activityTracker.startWatchers(() => {
    runActivityPoll();
  });
  runActivityPoll();
  activityTimer = setInterval(() => {
    runActivityPoll();
  }, ACTIVITY_POLL_MS);
}

async function runActivityPoll() {
  if (activityInFlight || isQuitting) return latestActivity;
  activityInFlight = true;
  try {
    const providerIds = Array.isArray(latestSnapshot?.providers) && latestSnapshot.providers.length > 0
      ? Array.from(new Set(latestSnapshot.providers.map((p) => p.providerType || p.id)))
      : null;
    const prev = latestActivity;
    const next = await engine.pollActivity(providerIds);

    let finishedWork = false;
    for (const [id, prevState] of Object.entries(prev || {})) {
      if (prevState && prevState.working && !(next[id] && next[id].working)) {
        finishedWork = true;
        break;
      }
    }

    latestActivity = next;
    const serialized = JSON.stringify(next);
    if (serialized !== lastActivityJson) {
      lastActivityJson = serialized;
      if (mainWindow && !mainWindow.isDestroyed()) {
        mainWindow.webContents.send('activity:update', next);
      }
    }

    if (finishedWork) {
      if (postWorkRefreshTimer) clearTimeout(postWorkRefreshTimer);
      postWorkRefreshTimer = setTimeout(() => {
        postWorkRefreshTimer = null;
        runPoll({ force: false });
      }, 1200);
    }

    return next;
  } catch {
    return latestActivity;
  } finally {
    activityInFlight = false;
  }
}

function publishSnapshot(cfg = loadConfig()) {
  const snapshot = engine.visibleSnapshot(latestSnapshot, cfg);
  if (!snapshot) return null;
  updateTrayAppearance(snapshot);
  if (mainWindow && !mainWindow.isDestroyed()) mainWindow.webContents.send('quota:update', snapshot);
  return snapshot;
}

async function runPoll(opts = {}) {
  if (mainWindow && !mainWindow.isDestroyed()) {
    mainWindow.webContents.send('quota:loading', true);
  }
  try {
    const snap = await engine.poll(opts);
    latestSnapshot = snap;
    if (snap && snap.activity) {
      latestActivity = snap.activity;
      const serialized = JSON.stringify(snap.activity);
      if (serialized !== lastActivityJson) {
        lastActivityJson = serialized;
        if (mainWindow && !mainWindow.isDestroyed()) {
          mainWindow.webContents.send('activity:update', snap.activity);
        }
      }
    }
    const cfg = loadConfig();
    const visible = publishSnapshot(cfg);
    if (tray && process.platform === 'win32') {
      const content = collectAlerts(visible.providers, cfg.ui.alertThreshold);
      if (content) {
        try {
          tray.displayBalloon({ title: 'Usage Watch · Low quota', content, noSound: true });
        } catch (error) {
          console.warn('Unable to display quota alert', error.message);
        }
      }
    }
    return visible;
  } finally {
    if (mainWindow && !mainWindow.isDestroyed()) {
      mainWindow.webContents.send('quota:loading', false);
    }
  }
}

function createWindow() {
  const cfg = loadConfig();
  const bounds = getWindowBoundsForConfig(cfg);
  const icon = nativeImage.createFromBuffer(createTrayIconPng('#70EBC0'));

  mainWindow = new BrowserWindow({
    x: bounds.x,
    y: bounds.y,
    width: bounds.width,
    height: bounds.height,
    minWidth: MIN_WIDTH,
    minHeight: MIN_HEIGHT,
    frame: false,
    resizable: true,
    maximizable: false,
    fullscreenable: false,
    alwaysOnTop: Boolean(cfg.ui.pinned),
    backgroundColor: cfg.ui.theme === 'light' ? '#EFF2F6' : '#0E1014',
    opacity: cfg.ui.opacity,
    icon,
    title: 'Usage Watch',
    show: false,
    webPreferences: {
      preload: path.join(__dirname, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true
    }
  });

  mainWindow.setMenuBarVisibility(false);
  mainWindow.loadFile(path.join(__dirname, '..', 'renderer', 'index.html'));

  mainWindow.once('ready-to-show', () => {
    if (!mainWindow || mainWindow.isDestroyed()) return;
    mainWindow.setAlwaysOnTop(Boolean(cfg.ui.pinned), 'floating');
    mainWindow.show();
    rebuildTrayMenu();
    startActivityPolling();
  });

  mainWindow.on('show', () => startActivityPolling());
  mainWindow.on('restore', () => startActivityPolling());
  mainWindow.on('hide', () => stopActivityPolling());
  mainWindow.on('minimize', () => stopActivityPolling());

  mainWindow.on('will-resize', cancelResizeAnim);
  mainWindow.on('will-move', cancelResizeAnim);
  mainWindow.on('move', scheduleSaveBounds);
  mainWindow.on('resize', scheduleSaveBounds);

  const keepInsideWorkArea = () => {
    if (!mainWindow || mainWindow.isDestroyed()) return;
    if (Date.now() < programmaticResizeUntil) return;
    const cur = mainWindow.getBounds();
    const clamped = clampBoundsToDisplay(cur);
    const disp = screen.getDisplayMatching(clamped) || screen.getPrimaryDisplay();
    const wa = disp.workArea;
    const distTop = clamped.y - wa.y;
    const distBottom = (wa.y + wa.height) - (clamped.y + clamped.height);
    verticalAnchor = distBottom < distTop ? 'bottom' : 'top';
    if (
      clamped.x !== cur.x ||
      clamped.y !== cur.y ||
      clamped.width !== cur.width ||
      clamped.height !== cur.height
    ) {
      programmaticResizeUntil = Date.now() + 250;
      mainWindow.setBounds(clamped);
    }
    updateConfig({ ui: { bounds: clamped } });
  };
  mainWindow.on('moved', keepInsideWorkArea);
  mainWindow.on('resized', keepInsideWorkArea);

  mainWindow.on('close', (event) => {
    if (!isQuitting) {
      event.preventDefault();
      mainWindow.hide();
      rebuildTrayMenu();
    }
  });
}

function createTray() {
  const icon = nativeImage.createFromBuffer(createTrayIconPng('#70EBC0')).resize({ width: 16, height: 16 });
  tray = new Tray(icon);
  tray.setToolTip('Usage Watch');
  tray.on('click', () => toggleWindowVisibility());
  tray.on('balloon-click', () => {
    if (mainWindow && !mainWindow.isDestroyed()) {
      mainWindow.show();
      mainWindow.focus();
      rebuildTrayMenu();
    }
  });
  rebuildTrayMenu();
}

async function runAcpDiscovery(force = true) {
  const discovery = await engine.discoverAcp({ force });
  if (mainWindow && !mainWindow.isDestroyed()) {
    mainWindow.webContents.send('acp:updated', discovery);
  }
  await runPoll({ force: true });
  return discovery;
}

function registerIpc() {
  ipcMain.handle('app:get-state', async () => {
    const cfg = loadConfig();
    // Startup already owns the first poll. Let the renderer show preferences
    // immediately and receive the pending snapshot via quota:update.
    const acpDiscovery = engine.getAcpDiscovery();
    if (!acpDiscovery) {
      // Kick off background ACP discovery + official logo prefetch without delaying initial render
      engine.discoverAcp({ force: false }).then(async (d) => {
        if (mainWindow && !mainWindow.isDestroyed()) {
          mainWindow.webContents.send('acp:updated', d);
        }
        if (latestSnapshot) await runPoll({ force: false });
      }).catch(() => {});
    }
    return {
      config: rendererConfig(cfg),
      supportUrl: URL.canParse(supportUrl) && new URL(supportUrl).protocol === 'https:' ? supportUrl : null,
      snapshot: engine.visibleSnapshot(latestSnapshot, cfg),
      acpDiscovery,
      activity: latestActivity,
      updater: updater.getState()
    };
  });

  ipcMain.handle('updater:check', async () => {
    return updater.checkForUpdates();
  });

  ipcMain.handle('updater:apply', async () => {
    return updater.downloadAndApply(() => {
      isQuitting = true;
      app.quit();
    });
  });

  ipcMain.handle('updater:cancel', () => {
    return updater.cancelDownload();
  });

  ipcMain.handle('quota:refresh', async (_e, opts) => {
    return runPoll({ force: opts?.force !== false });
  });

  ipcMain.handle('acp:discover', async (_e, opts) => {
    return runAcpDiscovery(opts?.force !== false);
  });

  ipcMain.handle('acp:probe-agent', async (_e, agentId) => {
    const res = await engine.probeAcpAgent(agentId);
    if (res && res.discovery && mainWindow && !mainWindow.isDestroyed()) {
      mainWindow.webContents.send('acp:updated', res.discovery);
    }
    await runPoll({ force: false });
    return res;
  });

  ipcMain.handle('quota:claim-reset', async (_e, { providerId, creditId, accountKey }) => {
    const res = await engine.claimReset(providerId, creditId, accountKey || null);
    if (res && res.ok) {
      // Refresh immediately and re-check once after 1.5s (t3code refreshAfterRedemption pattern)
      await runPoll({ force: true });
      setTimeout(() => runPoll({ force: true }), 1500);
    }
    return res;
  });

  ipcMain.handle('account:dismiss', async (_e, { providerType, accountKey }) => {
    const known = latestSnapshot?.providers.some(p =>
      (p.providerType || p.id) === providerType && p.accountKey === accountKey
    ) || engine.accountRegistry.get(providerType, accountKey);
    if (!known || !engine.dismissAccount(providerType, accountKey)) return { ok: false };
    const order = loadConfig().ui.accountOrder[providerType] || [];
    const next = updateConfig({
      accountSubscriptions: { [providerType + ':' + accountKey]: null },
      ui: { accountOrder: { [providerType]: order.filter(id => id !== accountKey) } }
    });
    if (latestSnapshot) {
      latestSnapshot.providers = latestSnapshot.providers.filter(p =>
        (p.providerType || p.id) !== providerType || p.accountKey !== accountKey
      );
    }
    mainWindow.webContents.send('config:updated', rendererConfig(next));
    publishSnapshot(next);
    return { ok: true };
  });

  ipcMain.handle('account:restore', async (_e, { providerType, accountKey }) => {
    if (!engine.accountRegistry.restore(providerType, accountKey)) return { ok: false };
    publishSnapshot();
    await runPoll({ force: true });
    return { ok: true };
  });

  ipcMain.handle('account:rename', async (_e, { providerType, accountKey, alias }) => {
    const ok = engine.renameAccount(providerType, accountKey, alias);
    if (ok && latestSnapshot) {
      const cleanAlias = typeof alias === 'string' ? alias.trim().slice(0, 48) : '';
      latestSnapshot = {
        ...latestSnapshot,
        providers: (latestSnapshot.providers || []).map((p) => {
          if ((p.providerType || p.id) === providerType && p.accountKey === accountKey) {
            const fallback = p.accountEmail && p.accountEmail.includes('@')
              ? p.accountEmail.split('@')[0]
              : (p.accountLabel || p.name);
            return { ...p, accountLabel: cleanAlias || fallback, hasNickname: Boolean(cleanAlias) };
          }
          return p;
        }),
        accounts: engine.getKnownAccounts()
      };
      publishSnapshot();
    }
    return { ok };
  });

  ipcMain.handle('shell:open-external', async (_e, url) => {
    if (typeof url === 'string' && /^https:\/\//i.test(url)) {
      await shell.openExternal(url);
      return true;
    }
    return false;
  });

  ipcMain.handle('config:update', async (_e, patch) => {
    const prev = loadConfig();
    const next = updateConfig(patch);
    applyWindowConfig(next, prev);
    if (mainWindow && !mainWindow.isDestroyed()) {
      mainWindow.webContents.send('config:updated', rendererConfig(next));
    }
    if (prev.ui.pollSeconds !== next.ui.pollSeconds) {
      scheduleNextPoll();
    }
    if (prev.ui.autoCheckUpdates !== next.ui.autoCheckUpdates) {
      scheduleUpdateChecks();
    }
    if (prev.ui.alertThreshold !== next.ui.alertThreshold) {
      collectAlerts([], 0);
    }
    let needsPoll = false;
    let subscriptionChanged = false;
    let disabledIds = [];
    if (patch.providers) {
      for (const [k, v] of Object.entries(patch.providers)) {
        if (!v) continue;
        if ('enabled' in v) {
          if (v.enabled === false) {
            disabledIds.push(k);
          } else {
            needsPoll = true;
          }
        }
        if ('token' in v) needsPoll = true;
        if ('subscription' in v) subscriptionChanged = true;
      }
    }
    if (patch.accountSubscriptions) {
      subscriptionChanged = true;
    }
    if (patch.acp && patch.acp.enabledAgents) {
      needsPoll = true;
    }
    if (latestSnapshot) {
      if (subscriptionChanged) engine.reapplySubscriptions(latestSnapshot, next);
      if (disabledIds.length || subscriptionChanged || patch.acp?.enabledAgents ||
          next.ui.showAntigravityClaudeGpt !== prev.ui.showAntigravityClaudeGpt) {
        publishSnapshot(next);
      }
    }
    if (needsPoll) {
      runPoll({ force: false });
    }
    return rendererConfig(next);
  });

  ipcMain.handle('window:toggle-pin', () => togglePin());

  ipcMain.handle('window:hide', () => {
    if (mainWindow && !mainWindow.isDestroyed()) {
      mainWindow.hide();
      rebuildTrayMenu();
    }
  });

  ipcMain.handle('window:snap-corner', (_e, corner) => {
    snapWindowToCorner(corner);
  });

  ipcMain.handle('window:fit-height', (_e, payload) => {
    if (typeof payload === 'number') {
      fitWindowToHeight(payload, { auto: false });
    } else if (payload && typeof payload.height === 'number') {
      fitWindowToHeight(payload.height, { auto: Boolean(payload.auto), instant: Boolean(payload.instant) });
    }
  });
}

const gotLock = app.requestSingleInstanceLock();
if (!gotLock) {
  app.quit();
} else {
  app.on('second-instance', () => {
    if (mainWindow) {
      if (!mainWindow.isVisible()) mainWindow.show();
      if (mainWindow.isMinimized()) mainWindow.restore();
      mainWindow.focus();
    }
  });

  app.whenReady().then(() => {
    registerIpc();
    createTray();
    createWindow();
    runPoll({ force: false });
    scheduleNextPoll();
    scheduleUpdateChecks();
    accountWatcher.start(() => {
      runPoll({ force: true });
    });

    const ensureOnScreen = () => {
      if (!mainWindow || mainWindow.isDestroyed()) return;
      const cur = mainWindow.getBounds();
      if (!isBoundsVisible(cur)) {
        const safe = getDefaultCornerBounds(cur.width, cur.height, 'top-right');
        mainWindow.setBounds(safe);
        updateConfig({ ui: { bounds: safe } });
      }
    };
    screen.on('display-removed', ensureOnScreen);
    screen.on('display-metrics-changed', ensureOnScreen);
  });

  app.on('before-quit', () => {
    isQuitting = true;
    cancelResizeAnim();
    if (pollTimer) clearInterval(pollTimer);
    stopActivityPolling();
    accountWatcher.dispose();
    if (postWorkRefreshTimer) clearTimeout(postWorkRefreshTimer);
    if (updateStartupTimer) clearTimeout(updateStartupTimer);
    if (updateIntervalTimer) clearInterval(updateIntervalTimer);
    if (updater.getState().status === 'downloading') {
      updater.cancelDownload();
    }
  });

  app.on('window-all-closed', (e) => {
    e.preventDefault();
  });
}
