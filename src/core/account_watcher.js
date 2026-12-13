/**
 * Local Account Switch Watcher
 *
 * Watches local CLI / IDE auth & daemon directories with `fs.watch` so
 * switching accounts in Codex CLI, Antigravity IDE, Claude Code, or T3 Code
 * triggers an immediate quota refresh (<1s) instead of waiting for the next
 * background poll interval.
 */

const fs = require('fs');
const os = require('os');
const path = require('path');

const DEBOUNCE_MS = 450;

class AccountWatcher {
  constructor(opts = {}) {
    this.homeDir = opts.homeDir || os.homedir();
    this.watchers = [];
    this.timer = null;
    this.callback = null;
  }

  trigger(reason) {
    if (!this.callback) return;
    if (this.timer) clearTimeout(this.timer);
    this.timer = setTimeout(() => {
      this.timer = null;
      if (this.callback) {
        try { this.callback(reason); } catch {}
      }
    }, DEBOUNCE_MS);
  }

  watchDir(dirPath, filterFn, reason) {
    if (!dirPath || !fs.existsSync(dirPath)) return;
    try {
      const watcher = fs.watch(dirPath, { persistent: false }, (_eventType, filename) => {
        if (!filename) return;
        const name = String(filename);
        if (!filterFn || filterFn(name)) {
          this.trigger(reason);
        }
      });
      watcher.on('error', () => {});
      this.watchers.push(watcher);
    } catch {}
  }

  start(onChange) {
    this.dispose();
    this.callback = typeof onChange === 'function' ? onChange : null;
    if (!this.callback) return;

    const appData = process.env.APPDATA || path.join(this.homeDir, 'AppData', 'Roaming');

    // Codex CLI auth.json switch
    this.watchDir(
      path.join(this.homeDir, '.codex'),
      (name) => name === 'auth.json',
      'codex:auth'
    );

    // Claude Code credentials switch
    this.watchDir(
      path.join(this.homeDir, '.claude'),
      (name) => name === '.credentials.json',
      'claude:auth'
    );

    // Antigravity IDE daemon hub & user credential scope switch
    this.watchDir(
      path.join(this.homeDir, '.gemini', 'antigravity', 'daemon'),
      (name) => name.startsWith('hub_') && name.endsWith('.json'),
      'antigravity:hub'
    );
    this.watchDir(
      path.join(appData, 'Antigravity'),
      (name) => name === 'credential-user-scope' || name === 'window_state.json',
      'antigravity:scope'
    );

    // T3 Code settings / provider instances switch (including multi-account T3 providers)
    this.watchDir(
      path.join(this.homeDir, '.t3', 'userdata'),
      (name) => name === 'settings.json',
      't3:settings'
    );
    this.watchDir(
      path.join(this.homeDir, '.t3', 'userdata', 'providers', 'antigravity'),
      null,
      't3:antigravity'
    );
    this.watchDir(
      path.join(this.homeDir, '.t3', 'userdata', 'providers', 'codex'),
      null,
      't3:codex'
    );
  }

  dispose() {
    if (this.timer) {
      clearTimeout(this.timer);
      this.timer = null;
    }
    for (const w of this.watchers) {
      try { w.close(); } catch {}
    }
    this.watchers = [];
    this.callback = null;
  }
}

module.exports = { AccountWatcher };
