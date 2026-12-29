//! Unified JS preload bridge shared across WebView2 (Windows), WKWebView (macOS),
//! and WebKit2GTK (Linux). Exposes the `window.usageWatch` IPC methods plus
//! `platform` and frameless drag/resize gesture handling.

pub const PLATFORM_NAME: &str = if cfg!(target_os = "macos") {
    "darwin"
} else if cfg!(windows) {
    "win32"
} else {
    "linux"
};

pub fn build_preload_script() -> String {
    PRELOAD_SCRIPT_TEMPLATE.replace("__UW_PLATFORM__", PLATFORM_NAME)
}

const PRELOAD_SCRIPT_TEMPLATE: &str = r#"(function () {
  if (window !== window.top || window.__usageWatchBridgeInstalled) return;
  window.__usageWatchBridgeInstalled = true;

  const wvChrome = window.chrome && window.chrome.webview;
  const wvWebkit = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.usageWatch;
  let nextId = 1;
  const pending = new Map();
  const listeners = new Map();

  function post(msg) {
    if (wvChrome) {
      wvChrome.postMessage(msg);
    } else if (wvWebkit) {
      wvWebkit.postMessage(JSON.stringify(msg));
    }
  }

  function handleIncoming(msg) {
    if (!msg || typeof msg !== 'object') return;
    if (msg.type === 'response') {
      const entry = pending.get(msg.id);
      if (entry) {
        pending.delete(msg.id);
        if (msg.ok === false || (msg.error !== undefined && msg.error !== null)) {
          entry.reject(new Error(String(msg.error || 'IPC error')));
        } else {
          entry.resolve(msg.result);
        }
      }
    } else if (msg.type === 'event') {
      const set = listeners.get(msg.channel);
      if (set) {
        for (const cb of Array.from(set)) {
          try { cb(msg.data); } catch (_) {}
        }
      }
    }
  }

  window.__uwReceive = handleIncoming;

  if (wvChrome) {
    wvChrome.addEventListener('message', function (event) {
      handleIncoming(event && event.data);
    });
  }

  function invoke(channel, args) {
    return new Promise((resolve, reject) => {
      const id = nextId++;
      pending.set(id, { resolve, reject });
      post({ type: 'invoke', id, channel, args: args === undefined ? null : args });
    });
  }

  function subscribe(channel, cb) {
    if (typeof cb !== 'function') return function () {};
    let set = listeners.get(channel);
    if (!set) {
      set = new Set();
      listeners.set(channel, set);
    }
    set.add(cb);
    return function () {
      const cur = listeners.get(channel);
      if (cur) cur.delete(cb);
    };
  }

  Object.defineProperty(window, 'usageWatch', {
    value: Object.freeze({
      platform: '__UW_PLATFORM__',
      getState: () => invoke('app:get-state'),
      setAnalytics: enabled => invoke('analytics:consent', enabled),
      recordDisplay: day => invoke('analytics:display', day),
      refresh: (force = true, manual = false) => invoke('quota:refresh', { force, manual }),
      refreshResets: () => invoke('reset:refresh'),
      discoverAcp: (force = true) => invoke('acp:discover', { force }),
      probeAcpAgent: (agentId) => invoke('acp:probe-agent', agentId),
      claimReset: (providerId, creditId, accountKey = null) =>
        invoke('quota:claim-reset', { providerId, creditId, accountKey }),
      dismissAccount: (providerType, accountKey) =>
        invoke('account:dismiss', { providerType, accountKey }),
      restoreAccount: (providerType, accountKey) =>
        invoke('account:restore', { providerType, accountKey }),
      rescanAccounts: () => invoke('account:rescan'),
      addAccount: (providerType, accountKey) =>
        invoke('account:add', { providerType, accountKey }),
      renameAccount: (providerType, accountKey, alias) =>
        invoke('account:rename', { providerType, accountKey, alias }),
      pingAccount: (providerType, accountKey) =>
        invoke('account:ping', { providerType, accountKey }),
      signInAccount: (providerType) =>
        invoke('account:sign-in', { providerType }),
      cancelSignIn: () => invoke('account:sign-in-cancel'),
      openExternal: (url) => invoke('shell:open-external', url),
      updateConfig: (patch) => invoke('config:update', patch),
      togglePin: () => invoke('window:toggle-pin'),
      hideToTray: () => invoke('window:hide'),
      snapCorner: (corner) => invoke('window:snap-corner', corner),
      fitHeight: (height, opts) => invoke('window:fit-height', Object.assign({ height }, opts || {})),
      onQuotaUpdate: (cb) => subscribe('quota:update', cb),
      onConfigUpdate: (cb) => subscribe('config:updated', cb),
      onAcpUpdate: (cb) => subscribe('acp:updated', cb),
      onRefill: (cb) => subscribe('quota:refill', cb),
      onQuotaAlert: (cb) => subscribe('quota:alert', cb),
      onResetIndex: (cb) => subscribe('reset:index', cb),
      onLoadingState: (cb) => subscribe('quota:loading', cb),
      onActivityUpdate: (cb) => subscribe('activity:update', cb),
      onAuthState: (cb) => subscribe('account:auth-state', cb),
      checkForUpdates: () => invoke('updater:check'),
      applyUpdate: () => invoke('updater:apply'),
      cancelUpdate: () => invoke('updater:cancel'),
      onUpdaterState: (cb) => subscribe('updater:state', cb)
    }),
    writable: false,
    configurable: false
  });

  // Frameless window drag-on-move (.topbar-drag) + 6px edge resize hitzones
  const EDGE = 6;
  const CURSORS = {
    n: 'ns-resize',
    s: 'ns-resize',
    e: 'ew-resize',
    w: 'ew-resize',
    ne: 'nesw-resize',
    sw: 'nesw-resize',
    nw: 'nwse-resize',
    se: 'nwse-resize'
  };

  function detectEdge(clientX, clientY) {
    const w = window.innerWidth;
    const h = window.innerHeight;
    const top = clientY <= EDGE;
    const bottom = clientY >= h - EDGE;
    const left = clientX <= EDGE;
    const right = clientX >= w - EDGE;
    if (top && left) return 'nw';
    if (top && right) return 'ne';
    if (bottom && left) return 'sw';
    if (bottom && right) return 'se';
    if (top) return 'n';
    if (bottom) return 's';
    if (left) return 'w';
    if (right) return 'e';
    return '';
  }

  let dragArmed = null;
  let lastEdgeCursor = '';

  function setEdgeCursor(cur) {
    if (cur === lastEdgeCursor) return;
    lastEdgeCursor = cur;
    if (document.documentElement) {
      document.documentElement.style.cursor = cur;
    }
  }

  document.addEventListener('mousedown', function (e) {
    if (e.button !== 0) return;

    const edge = detectEdge(e.clientX, e.clientY);
    if (edge) {
      dragArmed = null;
      e.preventDefault();
      e.stopPropagation();
      post({ type: 'native', action: 'start-resize', edge });
      return;
    }

    const target = e.target;
    if (
      e.detail === 1 &&
      target &&
      typeof target.closest === 'function' &&
      target.closest('.topbar-drag') &&
      !target.closest('button, a, input, select, textarea, [role="button"], .no-drag')
    ) {
      dragArmed = { x: e.screenX, y: e.screenY };
    } else {
      dragArmed = null;
    }
  }, true);

  window.addEventListener('mousemove', function (e) {
    if (dragArmed) {
      if ((e.buttons & 1) === 0) {
        dragArmed = null;
      } else if (Math.hypot(e.screenX - dragArmed.x, e.screenY - dragArmed.y) > 3) {
        dragArmed = null;
        post({ type: 'native', action: 'start-drag' });
        return;
      }
    }

    if ((e.buttons & 1) === 0) {
      const edge = detectEdge(e.clientX, e.clientY);
      setEdgeCursor(edge ? CURSORS[edge] : '');
    } else if (lastEdgeCursor) {
      setEdgeCursor('');
    }
  }, true);

  window.addEventListener('mouseup', function () {
    dragArmed = null;
  }, true);

  window.addEventListener('blur', function () {
    dragArmed = null;
    setEdgeCursor('');
  });

  document.addEventListener('mouseleave', function () {
    setEdgeCursor('');
  });
})();
"#;
