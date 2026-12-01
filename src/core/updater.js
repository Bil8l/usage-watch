/**
 * Self-Contained GitHub Releases App Updater
 *
 * Designed specifically for portable single-file `.exe` and unpacked Electron builds:
 * - Zero external dependencies, zero browser redirect required, zero reinstall wizard.
 * - Checks official GitHub Releases API (`releases/latest`) over strict HTTPS.
 * - Streams download with real progress, validates binary magic + GitHub SHA-256 digest.
 * - Atomically replaces the running executable (or `resources/app.asar` for unpacked builds)
 *   via a hidden detached PowerShell swap helper with rollback protection, then auto-relaunches.
 */

const fs = require('fs');
const os = require('os');
const path = require('path');
const https = require('https');
const crypto = require('crypto');
const { spawn } = require('child_process');
const { httpJsonRequest } = require('./utils');

const DEFAULT_OWNER = 'Bil8l';
const DEFAULT_REPO = 'usage-watch';
const MAX_REDIRECTS = 5;
const ALLOWED_DOWNLOAD_HOSTS = new Set([
  'github.com',
  'api.github.com',
  'objects.githubusercontent.com',
  'release-assets.githubusercontent.com',
  'github-releases.githubusercontent.com'
]);

function parseRepoSlug(repository) {
  const raw = typeof repository === 'string'
    ? repository
    : (repository && typeof repository.url === 'string' ? repository.url : '');
  const m = raw.match(/github\.com[:/]([a-zA-Z0-9_.-]+)\/([a-zA-Z0-9_.-]+?)(?:\.git)?(?:\/|#|$)/i);
  if (m) return { owner: m[1], repo: m[2] };
  const short = raw.match(/^([a-zA-Z0-9_.-]+)\/([a-zA-Z0-9_.-]+)$/);
  if (short) return { owner: short[1], repo: short[2] };
  return { owner: DEFAULT_OWNER, repo: DEFAULT_REPO };
}

function parseSemver(raw) {
  if (typeof raw !== 'string') return null;
  const cleaned = raw.trim().replace(/^v/i, '').split('+')[0];
  const m = cleaned.match(/^(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?$/);
  if (!m) return null;
  return {
    major: Number(m[1]),
    minor: Number(m[2]),
    patch: Number(m[3]),
    pre: m[4] ? m[4].split('.') : []
  };
}

function compareSemver(a, b) {
  const pa = parseSemver(a);
  const pb = parseSemver(b);
  if (!pa || !pb) return 0;

  if (pa.major !== pb.major) return pa.major > pb.major ? 1 : -1;
  if (pa.minor !== pb.minor) return pa.minor > pb.minor ? 1 : -1;
  if (pa.patch !== pb.patch) return pa.patch > pb.patch ? 1 : -1;

  // Release version > prerelease version (e.g., 1.1.0 > 1.1.0-beta.1)
  if (pa.pre.length === 0 && pb.pre.length === 0) return 0;
  if (pa.pre.length === 0) return 1;
  if (pb.pre.length === 0) return -1;

  const len = Math.max(pa.pre.length, pb.pre.length);
  for (let i = 0; i < len; i += 1) {
    const x = pa.pre[i];
    const y = pb.pre[i];
    if (x === undefined) return -1;
    if (y === undefined) return 1;
    const xNum = /^\d+$/.test(x);
    const yNum = /^\d+$/.test(y);
    if (xNum && yNum) {
      const diff = Number(x) - Number(y);
      if (diff !== 0) return diff > 0 ? 1 : -1;
    } else if (x !== y) {
      return x > y ? 1 : -1;
    }
  }
  return 0;
}

function isAllowedDownloadUrl(urlStr) {
  if (typeof urlStr !== 'string' || !urlStr.trim()) return false;
  try {
    const u = new URL(urlStr);
    if (u.protocol !== 'https:') return false;
    const host = u.hostname.toLowerCase();
    if (ALLOWED_DOWNLOAD_HOSTS.has(host)) return true;
    return host.endsWith('.githubusercontent.com');
  } catch {
    return false;
  }
}

function extractSha256Digest(digest) {
  if (typeof digest !== 'string') return null;
  const m = digest.trim().match(/^sha256:([0-9a-f]{64})$/i);
  return m ? m[1].toLowerCase() : null;
}

function normalizeAsset(a, kind) {
  if (!a || typeof a.browser_download_url !== 'string') return null;
  if (!isAllowedDownloadUrl(a.browser_download_url)) return null;
  return {
    name: String(a.name || ''),
    url: a.browser_download_url,
    size: Number(a.size) || 0,
    sha256: extractSha256Digest(a.digest),
    kind
  };
}

function selectReleaseAsset(release, runtimeMode = 'portable') {
  const assets = Array.isArray(release?.assets) ? release.assets : [];
  if (assets.length === 0) return null;

  const findExe = () => {
    const exact = assets.find((a) => /^UsageWatch\.exe$/i.test(a?.name || ''));
    if (exact) return normalizeAsset(exact, 'exe');
    const anyExe = assets.find((a) => /\.exe$/i.test(a?.name || '') && !/setup|installer/i.test(a?.name || ''));
    return anyExe ? normalizeAsset(anyExe, 'exe') : null;
  };

  const findAsar = () => {
    const exact = assets.find((a) => /^(?:UsageWatch-)?app\.asar$/i.test(a?.name || ''));
    if (exact) return normalizeAsset(exact, 'asar');
    const anyAsar = assets.find((a) => /\.asar$/i.test(a?.name || ''));
    return anyAsar ? normalizeAsset(anyAsar, 'asar') : null;
  };

  if (runtimeMode === 'unpacked') {
    return findAsar() || findExe();
  }
  return findExe() || findAsar();
}

function summarizeReleaseNotes(body) {
  if (typeof body !== 'string' || !body.trim()) return '';
  return body
    .replace(/\r\n/g, '\n')
    .split('\n')
    .map((l) => l.trim())
    .filter((l) => l && !l.startsWith('<!--'))
    .slice(0, 6)
    .join('\n')
    .slice(0, 420);
}

function psQuote(str) {
  return `'${String(str).replace(/'/g, "''")}'`;
}

function buildWindowsSwapScript({ pid, stagedPath, targetPath, launchPath, scriptPath }) {
  const backupPath = `${targetPath}.bak`;
  return [
    '$ErrorActionPreference = "Stop"',
    `$targetPid = ${Number(pid) || 0}`,
    `$stagedPath = ${psQuote(stagedPath)}`,
    `$targetPath = ${psQuote(targetPath)}`,
    `$backupPath = ${psQuote(backupPath)}`,
    `$launchPath = ${psQuote(launchPath)}`,
    `$scriptPath = ${psQuote(scriptPath)}`,
    '',
    '# Wait for the running Electron app to exit cleanly',
    'if ($targetPid -gt 0) {',
    '  for ($i = 0; $i -lt 80; $i++) {',
    '    if (-not (Get-Process -Id $targetPid -ErrorAction SilentlyContinue)) { break }',
    '    Start-Sleep -Milliseconds 250',
    '  }',
    '}',
    'Start-Sleep -Milliseconds 450',
    '',
    '# Ensure target directory exists',
    '$targetDir = Split-Path -Parent $targetPath',
    'if ($targetDir -and -not (Test-Path -LiteralPath $targetDir)) {',
    '  New-Item -ItemType Directory -Path $targetDir -Force | Out-Null',
    '}',
    '',
    '# Atomically swap with retries (portable wrapper or AV may hold the file briefly)',
    '$swapped = $false',
    'for ($attempt = 0; $attempt -lt 45; $attempt++) {',
    '  try {',
    '    if (Test-Path -LiteralPath $backupPath) {',
    '      Remove-Item -LiteralPath $backupPath -Force -ErrorAction SilentlyContinue',
    '    }',
    '    $hadTarget = Test-Path -LiteralPath $targetPath',
    '    if ($hadTarget) {',
    '      Move-Item -LiteralPath $targetPath -Destination $backupPath -Force',
    '    }',
    '    try {',
    '      Move-Item -LiteralPath $stagedPath -Destination $targetPath -Force',
    '      $swapped = $true',
    '      if ($hadTarget) {',
    '        Remove-Item -LiteralPath $backupPath -Force -ErrorAction SilentlyContinue',
    '      }',
    '      break',
    '    } catch {',
    '      if ($hadTarget -and (Test-Path -LiteralPath $backupPath) -and -not (Test-Path -LiteralPath $targetPath)) {',
    '        Move-Item -LiteralPath $backupPath -Destination $targetPath -Force -ErrorAction SilentlyContinue',
    '      }',
    '      throw',
    '    }',
    '  } catch {',
    '    Start-Sleep -Milliseconds 350',
    '  }',
    '}',
    '',
    'if ($swapped) {',
    '  Start-Sleep -Milliseconds 300',
    '  if (Test-Path -LiteralPath $launchPath) {',
    '    Start-Process -FilePath $launchPath',
    '  }',
    '}',
    '',
    'Remove-Item -LiteralPath $scriptPath -Force -ErrorAction SilentlyContinue'
  ].join('\r\n');
}

function verifyDownloadedBinary(filePath, asset) {
  const st = fs.statSync(filePath);
  if (!st.isFile() || st.size === 0) {
    throw new Error('Downloaded update file is empty.');
  }
  if (asset.size > 0 && st.size !== asset.size) {
    throw new Error(`Incomplete download (${st.size} of ${asset.size} bytes).`);
  }
  if (asset.kind === 'exe') {
    const fd = fs.openSync(filePath, 'r');
    try {
      const magic = Buffer.alloc(2);
      fs.readSync(fd, magic, 0, 2, 0);
      if (magic[0] !== 0x4d || magic[1] !== 0x5a) {
        throw new Error('Downloaded file is not a valid Windows executable.');
      }
    } finally {
      fs.closeSync(fd);
    }
  }
}

function canWriteDirectory(dirPath) {
  try {
    fs.mkdirSync(dirPath, { recursive: true });
    const probe = path.join(dirPath, `.luw-write-test-${process.pid}-${Date.now()}`);
    fs.writeFileSync(probe, '');
    fs.unlinkSync(probe);
    return true;
  } catch {
    return false;
  }
}

function detectRuntimeEnvironment(opts = {}) {
  const platform = opts.platform || process.platform;
  const env = opts.env || process.env;
  const isPackaged = opts.isPackaged !== undefined ? Boolean(opts.isPackaged) : false;
  const execPath = opts.execPath || process.execPath;
  const resourcesPath = opts.resourcesPath || process.resourcesPath || '';

  if (platform === 'win32' && env.PORTABLE_EXECUTABLE_FILE) {
    return {
      runtimeMode: 'portable',
      portableExePath: env.PORTABLE_EXECUTABLE_FILE,
      execPath,
      resourcesPath
    };
  }
  if (platform === 'win32' && isPackaged) {
    return {
      runtimeMode: 'unpacked',
      portableExePath: null,
      execPath,
      resourcesPath
    };
  }
  return {
    runtimeMode: 'source',
    portableExePath: null,
    execPath,
    resourcesPath
  };
}

class AppUpdater {
  constructor(opts = {}) {
    const pkg = opts.packageJson || require('../../package.json');
    const slug = parseRepoSlug(opts.repository || pkg.repository);
    this.owner = opts.owner || slug.owner;
    this.repo = opts.repo || slug.repo;
    this.currentVersion = opts.currentVersion || pkg.version || '1.0.0';
    this.envInfo = detectRuntimeEnvironment(opts);
    this.onStateChange = typeof opts.onStateChange === 'function' ? opts.onStateChange : null;
    this.stagingDir = opts.stagingDir || path.join(os.tmpdir(), 'usage-watch-updater');

    this.activeRequest = null;
    this.activeWriteStream = null;
    this.cancelled = false;
    this.selectedAsset = null;

    this.state = {
      status: 'idle',
      currentVersion: this.currentVersion,
      latestVersion: null,
      releaseName: '',
      releaseNotes: '',
      releaseUrl: `https://github.com/${this.owner}/${this.repo}/releases`,
      publishedAt: null,
      assetName: '',
      assetKind: null,
      runtimeMode: this.envInfo.runtimeMode,
      canAutoUpdate: false,
      progress: { percent: 0, receivedBytes: 0, totalBytes: 0 },
      error: '',
      checkedAt: null
    };
  }

  getState() {
    return { ...this.state, progress: { ...this.state.progress } };
  }

  setState(patch) {
    this.state = {
      ...this.state,
      ...patch,
      progress: patch.progress ? { ...patch.progress } : this.state.progress
    };
    if (this.onStateChange) {
      try { this.onStateChange(this.getState()); } catch {}
    }
    return this.getState();
  }

  resolveInstallTargets(asset) {
    if (!asset) return null;
    const { runtimeMode, portableExePath, execPath, resourcesPath } = this.envInfo;

    if (runtimeMode === 'portable' && portableExePath && asset.kind === 'exe') {
      return {
        targetPath: portableExePath,
        launchPath: portableExePath
      };
    }

    if (runtimeMode === 'unpacked') {
      if (asset.kind === 'asar' && resourcesPath) {
        return {
          targetPath: path.join(resourcesPath, 'app.asar'),
          launchPath: execPath
        };
      }
      if (asset.kind === 'exe') {
        const parentDir = path.dirname(path.dirname(execPath));
        const fallbackDir = path.join(process.env.LOCALAPPDATA || os.tmpdir(), 'UsageWatch');
        const destDir = canWriteDirectory(parentDir) ? parentDir : fallbackDir;
        const targetExe = path.join(destDir, 'UsageWatch.exe');
        return {
          targetPath: targetExe,
          launchPath: targetExe
        };
      }
    }

    return null;
  }

  async checkForUpdates() {
    if (
      this.state.status === 'checking' ||
      this.state.status === 'downloading' ||
      this.state.status === 'verifying' ||
      this.state.status === 'applying'
    ) {
      return this.getState();
    }

    this.setState({ status: 'checking', error: '' });

    const res = await httpJsonRequest({
      protocol: 'https:',
      hostname: 'api.github.com',
      path: `/repos/${encodeURIComponent(this.owner)}/${encodeURIComponent(this.repo)}/releases/latest`,
      method: 'GET',
      headers: {
        'Accept': 'application/vnd.github+json',
        'User-Agent': `UsageWatch/${this.currentVersion}`
      },
      timeout: 8000
    });

    const now = Date.now();

    if (!res.ok || !res.json || typeof res.json.tag_name !== 'string') {
      const msg = res.status === 404
        ? 'No GitHub releases published yet.'
        : res.status === 403
          ? 'GitHub API rate limit reached. Try again later.'
          : `Could not reach GitHub (HTTP ${res.status || 'network'}).`;
      return this.setState({
        status: 'error',
        error: msg,
        checkedAt: now
      });
    }

    const release = res.json;
    const latestVersion = release.tag_name.trim().replace(/^v/i, '');
    const releaseUrl = (typeof release.html_url === 'string' && /^https:\/\/github\.com\//i.test(release.html_url))
      ? release.html_url
      : `https://github.com/${this.owner}/${this.repo}/releases/latest`;
    const cmp = compareSemver(latestVersion, this.currentVersion);

    if (cmp <= 0) {
      this.selectedAsset = null;
      return this.setState({
        status: 'up-to-date',
        latestVersion,
        releaseName: release.name || `v${latestVersion}`,
        releaseNotes: summarizeReleaseNotes(release.body),
        releaseUrl,
        publishedAt: release.published_at || null,
        assetName: '',
        assetKind: null,
        canAutoUpdate: false,
        error: '',
        checkedAt: now
      });
    }

    const asset = selectReleaseAsset(release, this.envInfo.runtimeMode);
    this.selectedAsset = asset;
    const targets = this.resolveInstallTargets(asset);
    const canAutoUpdate = Boolean(targets && this.envInfo.runtimeMode !== 'source');

    return this.setState({
      status: 'available',
      latestVersion,
      releaseName: release.name || `v${latestVersion}`,
      releaseNotes: summarizeReleaseNotes(release.body),
      releaseUrl,
      publishedAt: release.published_at || null,
      assetName: asset ? asset.name : '',
      assetKind: asset ? asset.kind : null,
      canAutoUpdate,
      progress: { percent: 0, receivedBytes: 0, totalBytes: asset ? asset.size : 0 },
      error: '',
      checkedAt: now
    });
  }

  cancelDownload() {
    this.cancelled = true;
    if (this.activeRequest) {
      try { this.activeRequest.destroy(); } catch {}
      this.activeRequest = null;
    }
    if (this.activeWriteStream) {
      try { this.activeWriteStream.destroy(); } catch {}
      this.activeWriteStream = null;
    }
    if (this.state.status === 'downloading' || this.state.status === 'verifying') {
      this.setState({
        status: 'available',
        progress: { percent: 0, receivedBytes: 0, totalBytes: this.selectedAsset?.size || 0 },
        error: ''
      });
    }
    return this.getState();
  }

  downloadFile(urlStr, destPath, expectedSize, redirectsLeft = MAX_REDIRECTS) {
    return new Promise((resolve, reject) => {
      if (this.cancelled) {
        reject(new Error('Download cancelled.'));
        return;
      }
      if (!isAllowedDownloadUrl(urlStr)) {
        reject(new Error('Blocked unsafe download URL.'));
        return;
      }

      const parsed = new URL(urlStr);
      const req = https.get({
        hostname: parsed.hostname,
        port: parsed.port || 443,
        path: parsed.pathname + parsed.search,
        headers: {
          'User-Agent': `UsageWatch/${this.currentVersion}`,
          'Accept': 'application/octet-stream'
        },
        timeout: 30_000
      }, (res) => {
        const status = res.statusCode || 0;
        if ([301, 302, 303, 307, 308].includes(status) && res.headers.location) {
          res.resume();
          if (redirectsLeft <= 0) {
            reject(new Error('Too many redirects while downloading update.'));
            return;
          }
          const nextUrl = new URL(res.headers.location, urlStr).toString();
          this.downloadFile(nextUrl, destPath, expectedSize, redirectsLeft - 1).then(resolve, reject);
          return;
        }

        if (status < 200 || status >= 300) {
          res.resume();
          reject(new Error(`Download failed (HTTP ${status}).`));
          return;
        }

        const totalBytes = Number(res.headers['content-length']) || expectedSize || 0;
        const hash = crypto.createHash('sha256');
        const out = fs.createWriteStream(destPath);
        this.activeWriteStream = out;

        let receivedBytes = 0;
        let lastEmit = 0;

        res.on('data', (chunk) => {
          if (this.cancelled) return;
          receivedBytes += chunk.length;
          hash.update(chunk);
          const now = Date.now();
          if (now - lastEmit >= 100 || (totalBytes > 0 && receivedBytes >= totalBytes)) {
            lastEmit = now;
            const percent = totalBytes > 0
              ? Math.min(100, Math.round((receivedBytes / totalBytes) * 100))
              : 0;
            this.setState({
              status: 'downloading',
              progress: { percent, receivedBytes, totalBytes }
            });
          }
        });

        res.on('error', (err) => {
          try { out.destroy(); } catch {}
          reject(err);
        });

        out.on('error', (err) => {
          reject(err);
        });

        out.on('finish', () => {
          this.activeWriteStream = null;
          this.activeRequest = null;
          if (this.cancelled) {
            reject(new Error('Download cancelled.'));
            return;
          }
          resolve({
            size: receivedBytes,
            sha256: hash.digest('hex')
          });
        });

        res.pipe(out);
      });

      this.activeRequest = req;
      req.on('timeout', () => {
        req.destroy(new Error('Update download timed out.'));
      });
      req.on('error', (err) => {
        this.activeRequest = null;
        reject(err);
      });
    });
  }

  async downloadAndApply(quitAndRestartFn) {
    if (this.state.status === 'downloading' || this.state.status === 'verifying' || this.state.status === 'applying') {
      return this.getState();
    }

    if (!this.selectedAsset || this.state.status !== 'available') {
      await this.checkForUpdates();
    }

    const asset = this.selectedAsset;
    const targets = this.resolveInstallTargets(asset);
    if (!asset || !targets || !this.state.canAutoUpdate) {
      return this.setState({
        status: 'error',
        error: this.envInfo.runtimeMode === 'source'
          ? 'In-app binary updates require the packaged UsageWatch.exe.'
          : 'No compatible update asset found in this GitHub release.'
      });
    }

    const targetDir = path.dirname(targets.targetPath);
    if (!canWriteDirectory(targetDir)) {
      return this.setState({
        status: 'error',
        error: `Cannot write to ${targetDir}. Move UsageWatch.exe to a user folder or update manually.`
      });
    }

    this.cancelled = false;
    fs.mkdirSync(this.stagingDir, { recursive: true });
    const safeName = path.basename(asset.name).replace(/[^a-zA-Z0-9._-]/g, '_');
    const partPath = path.join(this.stagingDir, `${safeName}.part`);
    const stagedPath = path.join(this.stagingDir, safeName);

    try { fs.rmSync(partPath, { force: true }); } catch {}
    try { fs.rmSync(stagedPath, { force: true }); } catch {}

    this.setState({
      status: 'downloading',
      error: '',
      progress: { percent: 0, receivedBytes: 0, totalBytes: asset.size || 0 }
    });

    try {
      const dl = await this.downloadFile(asset.url, partPath, asset.size);
      if (this.cancelled) {
        try { fs.rmSync(partPath, { force: true }); } catch {}
        return this.getState();
      }

      this.setState({
        status: 'verifying',
        progress: { percent: 100, receivedBytes: dl.size, totalBytes: dl.size }
      });

      verifyDownloadedBinary(partPath, asset);
      if (asset.sha256 && dl.sha256.toLowerCase() !== asset.sha256.toLowerCase()) {
        throw new Error('SHA-256 checksum mismatch. Update aborted for safety.');
      }

      fs.renameSync(partPath, stagedPath);

      const scriptPath = path.join(this.stagingDir, `apply-update-${Date.now()}.ps1`);
      const scriptBody = buildWindowsSwapScript({
        pid: process.pid,
        stagedPath,
        targetPath: targets.targetPath,
        launchPath: targets.launchPath,
        scriptPath
      });
      fs.writeFileSync(scriptPath, scriptBody, 'utf8');

      this.setState({ status: 'applying', error: '' });

      const child = spawn('powershell.exe', [
        '-NoProfile',
        '-NonInteractive',
        '-ExecutionPolicy', 'Bypass',
        '-WindowStyle', 'Hidden',
        '-File', scriptPath
      ], {
        detached: true,
        stdio: 'ignore',
        windowsHide: true
      });
      child.unref();

      if (typeof quitAndRestartFn === 'function') {
        setTimeout(() => quitAndRestartFn(), 180);
      }

      return this.getState();
    } catch (err) {
      try { fs.rmSync(partPath, { force: true }); } catch {}
      if (this.cancelled) {
        return this.setState({
          status: 'available',
          error: '',
          progress: { percent: 0, receivedBytes: 0, totalBytes: asset.size || 0 }
        });
      }
      return this.setState({
        status: 'error',
        error: err && err.message ? err.message : 'Update failed.'
      });
    }
  }
}

module.exports = {
  AppUpdater,
  parseRepoSlug,
  parseSemver,
  compareSemver,
  isAllowedDownloadUrl,
  extractSha256Digest,
  selectReleaseAsset,
  summarizeReleaseNotes,
  buildWindowsSwapScript,
  detectRuntimeEnvironment
};
