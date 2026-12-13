const { contextBridge, ipcRenderer } = require('electron');

contextBridge.exposeInMainWorld('usageWatch', {
  getState: () => ipcRenderer.invoke('app:get-state'),
  refresh: (force = true) => ipcRenderer.invoke('quota:refresh', { force }),
  discoverAcp: (force = true) => ipcRenderer.invoke('acp:discover', { force }),
  probeAcpAgent: (agentId) => ipcRenderer.invoke('acp:probe-agent', agentId),
  claimReset: (providerId, creditId, accountKey = null) => ipcRenderer.invoke('quota:claim-reset', { providerId, creditId, accountKey }),
  dismissAccount: (providerType, accountKey) => ipcRenderer.invoke('account:dismiss', { providerType, accountKey }),
  restoreAccount: (providerType, accountKey) => ipcRenderer.invoke('account:restore', { providerType, accountKey }),
  renameAccount: (providerType, accountKey, alias) => ipcRenderer.invoke('account:rename', { providerType, accountKey, alias }),
  openExternal: (url) => ipcRenderer.invoke('shell:open-external', url),
  updateConfig: (patch) => ipcRenderer.invoke('config:update', patch),
  togglePin: () => ipcRenderer.invoke('window:toggle-pin'),
  hideToTray: () => ipcRenderer.invoke('window:hide'),
  snapCorner: (corner) => ipcRenderer.invoke('window:snap-corner', corner),
  fitHeight: (height, opts) => ipcRenderer.invoke('window:fit-height', { height, ...(opts || {}) }),
  onQuotaUpdate: (cb) => {
    const handler = (_e, data) => cb(data);
    ipcRenderer.on('quota:update', handler);
    return () => ipcRenderer.removeListener('quota:update', handler);
  },
  onConfigUpdate: (cb) => {
    const handler = (_e, cfg) => cb(cfg);
    ipcRenderer.on('config:updated', handler);
    return () => ipcRenderer.removeListener('config:updated', handler);
  },
  onAcpUpdate: (cb) => {
    const handler = (_e, disc) => cb(disc);
    ipcRenderer.on('acp:updated', handler);
    return () => ipcRenderer.removeListener('acp:updated', handler);
  },
  onLoadingState: (cb) => {
    const handler = (_e, loading) => cb(loading);
    ipcRenderer.on('quota:loading', handler);
    return () => ipcRenderer.removeListener('quota:loading', handler);
  },
  onActivityUpdate: (cb) => {
    const handler = (_e, activity) => cb(activity);
    ipcRenderer.on('activity:update', handler);
    return () => ipcRenderer.removeListener('activity:update', handler);
  },
  checkForUpdates: () => ipcRenderer.invoke('updater:check'),
  applyUpdate: () => ipcRenderer.invoke('updater:apply'),
  cancelUpdate: () => ipcRenderer.invoke('updater:cancel'),
  onUpdaterState: (cb) => {
    const handler = (_e, st) => cb(st);
    ipcRenderer.on('updater:state', handler);
    return () => ipcRenderer.removeListener('updater:state', handler);
  }
});
