/**
 * ACP JSON-RPC 2.0 Stdio Capability Prober
 *
 * Inspired by pingdotgg/t3code's `packages/provider-acp-registry/src/server/probe.ts`.
 * Spawns an installed ACP-compatible CLI agent briefly with bounded timeouts, sends a
 * standard ACP `initialize` handshake over NDJSON stdio, extracts real agentInfo
 * (name, version), protocolVersion, agentCapabilities, and authMethods, and cleanly
 * terminates the child process without leaving orphans.
 */

const { spawn } = require('child_process');

const DEFAULT_PROBE_TIMEOUT_MS = 5500;
const MAX_LINE_BYTES = 128 * 1024;

function summarizeCapabilities(caps) {
  if (!caps || typeof caps !== 'object') return [];
  const out = [];
  if (caps.loadSession) out.push('loadSession');
  if (caps.promptCapabilities?.image) out.push('image');
  if (caps.promptCapabilities?.audio) out.push('audio');
  if (caps.promptCapabilities?.embeddedContext) out.push('context');
  if (caps.mcpCapabilities?.http || caps.mcpCapabilities?.sse) out.push('mcp');
  return out;
}

function resolveAcpArgs(agent) {
  const args = [];
  if (agent.distribution?.binary) {
    const platKey = process.platform === 'win32'
      ? 'windows-x86_64'
      : (process.platform === 'darwin'
        ? (process.arch === 'arm64' ? 'darwin-aarch64' : 'darwin-x86_64')
        : (process.arch === 'arm64' ? 'linux-aarch64' : 'linux-x86_64'));
    const entry = agent.distribution.binary[platKey] || Object.values(agent.distribution.binary)[0];
    if (Array.isArray(entry?.args)) return entry.args.slice(0, 8);
  }
  if (Array.isArray(agent.distribution?.npx?.args)) {
    return agent.distribution.npx.args.slice(0, 8);
  }
  // Known standard CLI flags for ACP stdio mode
  if (agent.id === 'opencode' || agent.id === 'opencode-v2') return ['acp'];
  if (agent.id === 'kiro') return ['acp'];
  if (agent.id === 'gemini') return ['--experimental-acp'];
  return args;
}

function probeAcpAgent(exePath, agent, timeoutMs = DEFAULT_PROBE_TIMEOUT_MS) {
  return new Promise((resolve) => {
    if (!exePath) {
      resolve({ ok: false, reason: 'no_executable' });
      return;
    }

    const args = resolveAcpArgs(agent);
    let settled = false;
    let buffer = '';
    let child = null;

    const finish = (result) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      if (child) {
        try { child.stdin?.end(); } catch {}
        try { child.kill(); } catch {}
      }
      resolve(result);
    };

    const timer = setTimeout(() => {
      finish({ ok: false, reason: 'timeout' });
    }, timeoutMs);

    try {
      const isBatch = process.platform === 'win32' && /\.(cmd|bat)$/i.test(exePath);
      child = spawn(exePath, args, {
        stdio: ['pipe', 'pipe', 'ignore'],
        shell: isBatch,
        windowsHide: true
      });
    } catch (err) {
      finish({ ok: false, reason: err.code || 'spawn_failed' });
      return;
    }

    child.on('error', () => finish({ ok: false, reason: 'spawn_error' }));
    child.on('exit', () => finish({ ok: false, reason: 'exited_before_init' }));

    child.stdout.on('data', (chunk) => {
      if (settled) return;
      buffer += chunk.toString('utf8');
      if (buffer.length > MAX_LINE_BYTES * 4) {
        buffer = buffer.slice(-MAX_LINE_BYTES);
      }

      const lines = buffer.split(/\r?\n/);
      buffer = lines.pop() || '';

      for (const line of lines) {
        const trimmed = line.trim();
        if (!trimmed.startsWith('{')) continue;
        try {
          const msg = JSON.parse(trimmed);
          if (msg && msg.id === 1 && (msg.result || msg.error)) {
            if (msg.error) {
              finish({ ok: false, reason: msg.error.message || 'rpc_error' });
              return;
            }
            const res = msg.result || {};
            const authMethods = Array.isArray(res.authMethods)
              ? res.authMethods.slice(0, 12).map((m) => ({
                  id: String(m?.id || '').slice(0, 64),
                  name: String(m?.name || m?.id || '').slice(0, 80),
                  type: String(m?.type || 'agent').slice(0, 32)
                }))
              : [];
            finish({
              ok: true,
              protocolVersion: res.protocolVersion ?? 1,
              agentName: res.agentInfo?.name || agent.name || '',
              agentVersion: res.agentInfo?.version || '',
              capabilities: summarizeCapabilities(res.agentCapabilities),
              authMethods
            });
            return;
          }
        } catch {}
      }
    });

    const initMsg = JSON.stringify({
      jsonrpc: '2.0',
      id: 1,
      method: 'initialize',
      params: {
        protocolVersion: 1,
        clientInfo: { name: 'live-usage-watch', version: '1.0.0' },
        clientCapabilities: { fs: { readTextFile: false, writeTextFile: false } }
      }
    }) + '\n';

    try {
      child.stdin.write(initMsg);
    } catch {
      finish({ ok: false, reason: 'stdin_failed' });
    }
  });
}

module.exports = {
  probeAcpAgent,
  summarizeCapabilities,
  resolveAcpArgs
};
