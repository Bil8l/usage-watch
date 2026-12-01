/**
 * Local High-Frequency Provider Activity Tracker
 *
 * Detects whether each AI provider is actively working right now using
 * 100% local, zero-rate-limit signals (local RPC runState, JSONL session tails,
 * and mtime-gated read-only SQLite checks). Designed to run safely at 1Hz+
 * with sub-10ms overhead and zero external network traffic.
 */

const fs = require('fs');
const os = require('os');
const path = require('path');
const { AntigravityProvider } = require('./providers/antigravity');
const { readJsonSafe, isPidAlive, httpJsonRequest } = require('./utils');

const DEFAULT_STALE_MS = 120 * 1000;
const CLAUDE_LIVE_PID_STALE_MS = 5 * 60 * 1000;
const TAIL_READ_BYTES = 8192;
const DIR_RESCAN_MS = 5000;
const HUB_RESCAN_MS = 3000;
const RPC_CONVERSATIONS_PATH = '/product.v1.ConversationService/ListConversations';

const CLAUDE_TERMINAL_SYSTEM_SUBTYPES = new Set([
  'turn_duration',
  'stop_hook_summary',
  'compact_boundary'
]);

const CLAUDE_TERMINAL_STOP_REASONS = new Set([
  'end_turn',
  'stop_sequence',
  'max_tokens'
]);

const CLAUDE_SKIP_TYPES = new Set([
  'attachment',
  'queue-operation',
  'file-history-snapshot',
  'custom-title',
  'summary',
  'data-flow-records'
]);

const CODEX_TERMINAL_EVENTS = new Set([
  'task_complete',
  'turn_aborted',
  'turn_complete',
  'agent_turn_complete'
]);

const CODEX_ACTIVE_EVENTS = new Set([
  'task_started',
  'user_message',
  'agent_reasoning',
  'agent_reasoning_delta',
  'item_started',
  'item_completed',
  'exec_command_begin',
  'exec_command_end',
  'patch_apply_begin',
  'patch_apply_end',
  'mcp_tool_call_begin',
  'mcp_tool_call_end',
  'web_search_begin',
  'web_search_end',
  'token_count'
]);

const COPILOT_TERMINAL_EVENTS = new Set([
  'assistant.turn_end',
  'session.idle',
  'session.shutdown',
  'abort',
  'session.error'
]);

const COPILOT_ACTIVE_EVENTS = new Set([
  'user.message',
  'assistant.turn_start',
  'assistant.message_delta',
  'assistant.reasoning',
  'assistant.reasoning_delta',
  'tool.execution_start',
  'tool.execution_progress',
  'tool.execution_complete'
]);

function readTailLines(filePath, maxBytes = TAIL_READ_BYTES) {
  let fd = null;
  try {
    fd = fs.openSync(filePath, 'r');
    const st = fs.fstatSync(fd);
    if (!st.isFile() || st.size === 0) return [];
    const readSize = Math.min(st.size, maxBytes);
    const offset = st.size - readSize;
    const buf = Buffer.allocUnsafe(readSize);
    const bytesRead = fs.readSync(fd, buf, 0, readSize, offset);
    let text = buf.subarray(0, bytesRead).toString('utf8');
    if (offset > 0) {
      const nl = text.indexOf('\n');
      if (nl !== -1) text = text.slice(nl + 1);
    }
    return text.split(/\r?\n/).filter((l) => l.trim().length > 0);
  } catch {
    return [];
  } finally {
    if (fd !== null) {
      try { fs.closeSync(fd); } catch {}
    }
  }
}

function statSafe(filePath) {
  try {
    return fs.statSync(filePath);
  } catch {
    return null;
  }
}

function newestMtimeMs(paths) {
  let max = 0;
  for (const p of paths) {
    const st = statSafe(p);
    if (st && st.mtimeMs > max) max = st.mtimeMs;
  }
  return max;
}

function classifyAntigravityConversations(conversations) {
  if (!Array.isArray(conversations) || conversations.length === 0) {
    return { working: false };
  }
  const running = conversations.filter((c) => {
    const rs = c?.state?.runState;
    return rs === 'RUN_STATE_RUNNING' || rs === 'RUN_STATE_CANCELLING';
  });
  if (running.length === 0) return { working: false };
  return {
    working: true,
    activeCount: running.length,
    detail: running.length > 1 ? `${running.length} active runs` : 'Agent running'
  };
}

function classifyClaudeTail(lines, mtimeMs, now = Date.now(), opts = {}) {
  const staleMs = opts.hasLiveSessionPid ? CLAUDE_LIVE_PID_STALE_MS : (opts.staleMs || DEFAULT_STALE_MS);
  if (!mtimeMs || (now - mtimeMs) > staleMs) return { working: false };
  if (!Array.isArray(lines) || lines.length === 0) return { working: false };

  for (let i = lines.length - 1; i >= 0; i -= 1) {
    let entry;
    try {
      entry = JSON.parse(lines[i]);
    } catch {
      continue;
    }
    if (!entry || typeof entry !== 'object') continue;

    const type = entry.type;
    if (CLAUDE_SKIP_TYPES.has(type)) continue;

    if (
      type === 'last-prompt' ||
      type === 'cost-state' ||
      type === 'result' ||
      (type === 'system' && CLAUDE_TERMINAL_SYSTEM_SUBTYPES.has(entry.subtype))
    ) {
      return { working: false };
    }

    if (type === 'progress') {
      return { working: true, detail: 'Running tool' };
    }

    if (type === 'api-request' || type === 'api-request-blob') {
      return { working: true, detail: 'Streaming response' };
    }

    if (type === 'assistant') {
      const stopReason = entry.message?.stop_reason;
      const content = Array.isArray(entry.message?.content) ? entry.message.content : [];
      const hasToolUse = content.some((c) => c && (c.type === 'tool_use' || c.type === 'server_tool_use'));
      if (stopReason === 'tool_use' || hasToolUse) {
        return { working: true, detail: 'Running tool' };
      }
      if (stopReason && CLAUDE_TERMINAL_STOP_REASONS.has(stopReason)) {
        return { working: false };
      }
      if (stopReason === null || stopReason === undefined) {
        return { working: true, detail: 'Generating' };
      }
      return { working: false };
    }

    if (type === 'user') {
      const content = Array.isArray(entry.message?.content) ? entry.message.content : [];
      const isToolResult = content.some((c) => c && c.type === 'tool_result');
      return { working: true, detail: isToolResult ? 'Processing tool output' : 'Thinking' };
    }

    // Unknown terminal-like entry; stop walking rather than misclassifying old lines
    return { working: false };
  }

  return { working: false };
}

function classifyCodexTail(lines, mtimeMs, now = Date.now(), staleMs = DEFAULT_STALE_MS) {
  if (!mtimeMs || (now - mtimeMs) > staleMs) return { working: false };
  if (!Array.isArray(lines) || lines.length === 0) return { working: false };

  const ageMs = now - mtimeMs;
  for (let i = lines.length - 1; i >= 0; i -= 1) {
    let entry;
    try {
      entry = JSON.parse(lines[i]);
    } catch {
      continue;
    }
    if (!entry || typeof entry !== 'object') continue;

    if (entry.type === 'event_msg') {
      const pType = entry.payload?.type;
      if (CODEX_TERMINAL_EVENTS.has(pType)) {
        return { working: false };
      }
      if (CODEX_ACTIVE_EVENTS.has(pType)) {
        const detail = pType.includes('exec') || pType.includes('patch') || pType.includes('mcp')
          ? 'Running tool'
          : pType.includes('reason')
            ? 'Reasoning'
            : 'Working';
        return { working: true, detail };
      }
      continue;
    }

    if (entry.type === 'response_item') {
      const pType = entry.payload?.type;
      const role = entry.payload?.role;
      if (pType === 'message' && role === 'assistant') {
        // Final assistant messages are normally followed immediately by `task_complete`.
        // Guard against stale crashes by keeping a short window here.
        return ageMs <= 15_000 ? { working: true, detail: 'Generating' } : { working: false };
      }
      if (
        pType === 'function_call' ||
        pType === 'function_call_output' ||
        pType === 'custom_tool_call' ||
        pType === 'custom_tool_call_output'
      ) {
        return { working: true, detail: 'Running tool' };
      }
      if (pType === 'reasoning') {
        return { working: true, detail: 'Reasoning' };
      }
      return { working: true, detail: 'Working' };
    }

    if (entry.type === 'turn_context' || entry.type === 'token_usage_record') {
      return ageMs <= 30_000 ? { working: true, detail: 'Working' } : { working: false };
    }
  }

  return { working: false };
}

function classifyOpenCodeMessage(msgData, updatedMs, now = Date.now(), staleMs = DEFAULT_STALE_MS) {
  if (!msgData || typeof msgData !== 'object') return { working: false };
  if (!updatedMs || (now - updatedMs) > staleMs) return { working: false };

  if (msgData.role === 'assistant') {
    const completed = msgData.time?.completed;
    const finished = Boolean(completed) || Boolean(msgData.finish);
    return finished ? { working: false } : { working: true, detail: 'Generating' };
  }
  if (msgData.role === 'user' && (now - updatedMs) <= 20_000) {
    return { working: true, detail: 'Thinking' };
  }
  return { working: false };
}

function classifyCopilotTurn(turn, now = Date.now(), staleMs = DEFAULT_STALE_MS) {
  if (!turn || typeof turn !== 'object') return { working: false };
  const rawTs = turn.timestamp;
  let tsMs = NaN;
  if (typeof rawTs === 'string' && rawTs.trim()) {
    const normalized = rawTs.includes('T') ? rawTs : `${rawTs.replace(' ', 'T')}Z`;
    tsMs = Date.parse(normalized);
  }
  if (!Number.isFinite(tsMs) || (now - tsMs) > staleMs) return { working: false };

  const hasUser = typeof turn.user_message === 'string' && turn.user_message.trim().length > 0;
  const hasAssistant = typeof turn.assistant_response === 'string' && turn.assistant_response.trim().length > 0;
  if (hasUser && !hasAssistant) {
    return { working: true, detail: 'Generating' };
  }
  return { working: false };
}

function classifyCopilotEventsTail(lines, mtimeMs, now = Date.now(), staleMs = DEFAULT_STALE_MS) {
  if (!mtimeMs || (now - mtimeMs) > staleMs) return { working: false };
  if (!Array.isArray(lines) || lines.length === 0) return { working: false };

  for (let i = lines.length - 1; i >= 0; i -= 1) {
    let entry;
    try {
      entry = JSON.parse(lines[i]);
    } catch {
      continue;
    }
    if (!entry || typeof entry !== 'object') continue;
    if (COPILOT_TERMINAL_EVENTS.has(entry.type)) return { working: false };
    if (COPILOT_ACTIVE_EVENTS.has(entry.type)) {
      const detail = entry.type.startsWith('tool.') ? 'Running tool' : 'Working';
      return { working: true, detail };
    }
  }
  return { working: false };
}

class ActivityTracker {
  constructor(opts = {}) {
    this.homeDir = opts.homeDir || os.homedir();
    this.antigravity = opts.antigravityProvider || new AntigravityProvider();
    this.cachedAgHub = null;
    this.lastAgHubScan = 0;

    // Hot-file caches to keep 1Hz polling near-zero CPU/IO
    this.tailCache = new Map(); // filePath -> { mtimeMs, size, result }
    this.claudeHotFiles = [];
    this.lastClaudeScan = 0;
    this.cursorHotFiles = [];
    this.lastCursorScan = 0;
    this.dbCheckCache = new Map(); // key -> { mtimeMs, result }
  }

  getCachedTail(filePath, st, classifier) {
    const hit = this.tailCache.get(filePath);
    if (hit && hit.mtimeMs === st.mtimeMs && hit.size === st.size) {
      return hit.result;
    }
    const lines = readTailLines(filePath);
    const result = classifier(lines);
    this.tailCache.set(filePath, { mtimeMs: st.mtimeMs, size: st.size, result });
    if (this.tailCache.size > 64) {
      const firstKey = this.tailCache.keys().next().value;
      this.tailCache.delete(firstKey);
    }
    return result;
  }

  async queryAntigravityHub(hub) {
    const attempts = [];
    if (hub.httpPort) attempts.push({ port: hub.httpPort, https: false });
    if (hub.httpsPort) attempts.push({ port: hub.httpsPort, https: true });

    for (const target of attempts) {
      const res = await httpJsonRequest({
        protocol: target.https ? 'https:' : 'http:',
        hostname: '127.0.0.1',
        port: target.port,
        path: RPC_CONVERSATIONS_PATH,
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          'Connect-Protocol-Version': '1',
          'x-antigravity-csrf-token': hub.csrfToken,
          'x-codeium-csrf-token': hub.csrfToken
        },
        timeout: 650,
        rejectUnauthorized: false
      }, { pageSize: 20, includeArchived: false });

      if (res.ok && res.json && Array.isArray(res.json.conversations)) {
        return {
          ok: true,
          hub: {
            pid: hub.pid,
            csrfToken: hub.csrfToken,
            httpPort: target.https ? null : target.port,
            httpsPort: target.https ? target.port : null
          },
          conversations: res.json.conversations
        };
      }
    }
    return { ok: false };
  }

  async checkAntigravity(now = Date.now()) {
    // 1. Fast path: reuse last known working hub if its PID is still alive
    if (this.cachedAgHub && isPidAlive(this.cachedAgHub.pid)) {
      const res = await this.queryAntigravityHub(this.cachedAgHub);
      if (res.ok) {
        return classifyAntigravityConversations(res.conversations);
      }
      this.cachedAgHub = null;
    } else {
      this.cachedAgHub = null;
    }

    // 2. Discover active hub (throttled so dead hubs aren't spammed every second)
    if ((now - this.lastAgHubScan) < HUB_RESCAN_MS) {
      return { working: false };
    }
    this.lastAgHubScan = now;

    const liveHubs = this.antigravity.findLiveDaemonHubs();
    if (liveHubs.length === 0) return { working: false };

    const results = await Promise.all(liveHubs.slice(0, 4).map((h) => this.queryAntigravityHub(h)));
    const hit = results.find((r) => r && r.ok);
    if (!hit) return { working: false };

    this.cachedAgHub = hit.hub;
    return classifyAntigravityConversations(hit.conversations);
  }

  getLiveClaudeSessionIds() {
    const liveIds = new Set();
    const sessDir = path.join(this.homeDir, '.claude', 'sessions');
    let files;
    try {
      files = fs.readdirSync(sessDir);
    } catch {
      return liveIds;
    }
    for (const f of files) {
      if (!f.endsWith('.json')) continue;
      const data = readJsonSafe(path.join(sessDir, f));
      if (data && data.pid && data.sessionId && isPidAlive(data.pid)) {
        liveIds.add(String(data.sessionId));
      }
    }
    return liveIds;
  }

  refreshClaudeHotFiles(now, force = false) {
    if (!force && this.lastClaudeScan > 0 && (now - this.lastClaudeScan) < DIR_RESCAN_MS) {
      return this.claudeHotFiles;
    }
    this.lastClaudeScan = now;
    const projRoot = path.join(this.homeDir, '.claude', 'projects');
    const recent = [];
    let dirs;
    try {
      dirs = fs.readdirSync(projRoot, { withFileTypes: true });
    } catch {
      this.claudeHotFiles = [];
      return [];
    }

    const cutoff = now - CLAUDE_LIVE_PID_STALE_MS * 2;
    for (const d of dirs) {
      if (!d.isDirectory()) continue;
      const dp = path.join(projRoot, d.name);
      let files;
      try {
        files = fs.readdirSync(dp);
      } catch {
        continue;
      }
      for (const f of files) {
        if (!f.endsWith('.jsonl')) continue;
        const fp = path.join(dp, f);
        const st = statSafe(fp);
        if (st && st.mtimeMs >= cutoff) {
          recent.push({ path: fp, mtimeMs: st.mtimeMs, sessionId: f.slice(0, -6) });
        }
      }
    }
    recent.sort((a, b) => b.mtimeMs - a.mtimeMs);
    this.claudeHotFiles = recent.slice(0, 8);
    return this.claudeHotFiles;
  }

  checkClaude(now = Date.now()) {
    const liveSessionIds = this.getLiveClaudeSessionIds();
    const knownIds = new Set(this.claudeHotFiles.map((f) => f.sessionId));
    let hasUnseenLiveSession = false;
    for (const id of liveSessionIds) {
      if (!knownIds.has(id)) {
        hasUnseenLiveSession = true;
        break;
      }
    }
    const hot = this.refreshClaudeHotFiles(now, hasUnseenLiveSession);
    let activeCount = 0;
    let detail = '';

    for (const item of hot) {
      const st = statSafe(item.path);
      if (!st) continue;
      const hasLivePid = liveSessionIds.has(item.sessionId);
      const staleMs = hasLivePid ? CLAUDE_LIVE_PID_STALE_MS : DEFAULT_STALE_MS;
      if ((now - st.mtimeMs) > staleMs) continue;

      const res = this.getCachedTail(item.path, st, (lines) =>
        classifyClaudeTail(lines, st.mtimeMs, now, { hasLiveSessionPid: hasLivePid })
      );
      if (res.working) {
        activeCount += 1;
        if (!detail) detail = res.detail || 'Working';
      }
    }

    if (activeCount > 0) {
      return {
        working: true,
        activeCount,
        detail: activeCount > 1 ? `${activeCount} active sessions` : detail
      };
    }
    return { working: false };
  }

  checkCodex(now = Date.now()) {
    const sessionsRoot = path.join(this.homeDir, '.codex', 'sessions');
    if (!fs.existsSync(sessionsRoot)) return { working: false };

    // Check today and yesterday (handles sessions crossing UTC/local midnight)
    const dates = [new Date(now), new Date(now - 86400 * 1000)];
    const candidateDirs = new Set();
    for (const d of dates) {
      const yyyy = String(d.getFullYear());
      const mm = String(d.getMonth() + 1).padStart(2, '0');
      const dd = String(d.getDate()).padStart(2, '0');
      candidateDirs.add(path.join(sessionsRoot, yyyy, mm, dd));

      const uY = String(d.getUTCFullYear());
      const uM = String(d.getUTCMonth() + 1).padStart(2, '0');
      const uD = String(d.getUTCDate()).padStart(2, '0');
      candidateDirs.add(path.join(sessionsRoot, uY, uM, uD));
    }

    let activeCount = 0;
    let detail = '';
    for (const dir of candidateDirs) {
      let files;
      try {
        files = fs.readdirSync(dir);
      } catch {
        continue;
      }
      for (const f of files) {
        if (!f.endsWith('.jsonl')) continue;
        const fp = path.join(dir, f);
        const st = statSafe(fp);
        if (!st || (now - st.mtimeMs) > DEFAULT_STALE_MS) continue;

        const res = this.getCachedTail(fp, st, (lines) =>
          classifyCodexTail(lines, st.mtimeMs, now)
        );
        if (res.working) {
          activeCount += 1;
          if (!detail) detail = res.detail || 'Working';
        }
      }
    }

    if (activeCount > 0) {
      return {
        working: true,
        activeCount,
        detail: activeCount > 1 ? `${activeCount} active threads` : detail
      };
    }
    return { working: false };
  }

  checkCopilot(now = Date.now()) {
    const copDir = path.join(this.homeDir, '.copilot');
    if (!fs.existsSync(copDir)) return { working: false };

    // 1. Check recent session-state/*/events.jsonl
    const ssDir = path.join(copDir, 'session-state');
    if (fs.existsSync(ssDir)) {
      let dirs;
      try {
        dirs = fs.readdirSync(ssDir, { withFileTypes: true });
      } catch {
        dirs = [];
      }
      for (const d of dirs) {
        if (!d.isDirectory()) continue;
        const evPath = path.join(ssDir, d.name, 'events.jsonl');
        const st = statSafe(evPath);
        if (!st || (now - st.mtimeMs) > DEFAULT_STALE_MS) continue;
        const res = this.getCachedTail(evPath, st, (lines) =>
          classifyCopilotEventsTail(lines, st.mtimeMs, now)
        );
        if (res.working) return res;
      }
    }

    // 2. Check session-store.db only if recently modified (mtime-gated)
    const dbPath = path.join(copDir, 'session-store.db');
    const latestMtime = newestMtimeMs([dbPath, `${dbPath}-wal`]);
    if (!latestMtime || (now - latestMtime) > DEFAULT_STALE_MS) {
      return { working: false };
    }

    const cached = this.dbCheckCache.get('copilot');
    if (cached && cached.mtimeMs === latestMtime) {
      // Re-verify staleness on cached positive result
      if (cached.result.working && (now - latestMtime) > DEFAULT_STALE_MS) {
        return { working: false };
      }
      return cached.result;
    }

    let result = { working: false };
    try {
      const { DatabaseSync } = require('node:sqlite');
      const db = new DatabaseSync(dbPath, { readOnly: true });
      try {
        const row = db.prepare(
          'SELECT user_message, assistant_response, timestamp FROM turns ORDER BY id DESC LIMIT 1'
        ).get();
        result = classifyCopilotTurn(row, now);
      } finally {
        db.close();
      }
    } catch {
      result = { working: false };
    }

    this.dbCheckCache.set('copilot', { mtimeMs: latestMtime, result });
    return result;
  }

  refreshCursorHotFiles(now) {
    if (this.lastCursorScan > 0 && (now - this.lastCursorScan) < DIR_RESCAN_MS) {
      return this.cursorHotFiles;
    }
    this.lastCursorScan = now;
    const projRoot = path.join(this.homeDir, '.cursor', 'projects');
    const recent = [];
    let dirs;
    try {
      dirs = fs.readdirSync(projRoot, { withFileTypes: true });
    } catch {
      this.cursorHotFiles = [];
      return [];
    }

    const cutoff = now - DEFAULT_STALE_MS * 2;
    for (const d of dirs) {
      if (!d.isDirectory()) continue;
      const subCandidates = [
        path.join(projRoot, d.name, 'agent-transcripts'),
        path.join(projRoot, d.name)
      ];
      for (const dir of subCandidates) {
        let files;
        try {
          files = fs.readdirSync(dir);
        } catch {
          continue;
        }
        for (const f of files) {
          if (!f.endsWith('.jsonl')) continue;
          const fp = path.join(dir, f);
          const st = statSafe(fp);
          if (st && st.mtimeMs >= cutoff) {
            recent.push({ path: fp, mtimeMs: st.mtimeMs });
          }
        }
      }
    }
    recent.sort((a, b) => b.mtimeMs - a.mtimeMs);
    this.cursorHotFiles = recent.slice(0, 6);
    return this.cursorHotFiles;
  }

  checkCursor(now = Date.now()) {
    const hot = this.refreshCursorHotFiles(now);
    for (const item of hot) {
      const st = statSafe(item.path);
      if (!st || (now - st.mtimeMs) > DEFAULT_STALE_MS) continue;
      const res = this.getCachedTail(item.path, st, (lines) =>
        classifyClaudeTail(lines, st.mtimeMs, now)
      );
      if (res.working) return res;
    }
    return { working: false };
  }

  checkOpenCode(now = Date.now()) {
    const dbPath = path.join(this.homeDir, '.local', 'share', 'opencode', 'opencode.db');
    const latestMtime = newestMtimeMs([dbPath, `${dbPath}-wal`]);
    if (!latestMtime || (now - latestMtime) > DEFAULT_STALE_MS) {
      return { working: false };
    }

    const cached = this.dbCheckCache.get('acp:opencode');
    if (cached && cached.mtimeMs === latestMtime) {
      if (cached.result.working && (now - latestMtime) > DEFAULT_STALE_MS) {
        return { working: false };
      }
      return cached.result;
    }

    let result = { working: false };
    try {
      const { DatabaseSync } = require('node:sqlite');
      const db = new DatabaseSync(dbPath, { readOnly: true });
      try {
        const runningJob = db.prepare(
          "SELECT status, time_updated FROM job WHERE status IN ('running', 'in_progress') ORDER BY time_updated DESC LIMIT 1"
        ).get();
        if (runningJob && runningJob.time_updated && (now - Number(runningJob.time_updated)) <= DEFAULT_STALE_MS) {
          result = { working: true, detail: 'Job running' };
        } else {
          const row = db.prepare(
            'SELECT time_updated, data FROM message ORDER BY time_updated DESC LIMIT 1'
          ).get();
          if (row && row.data) {
            const parsed = JSON.parse(row.data);
            result = classifyOpenCodeMessage(parsed, Number(row.time_updated), now);
          }
        }
      } finally {
        db.close();
      }
    } catch {
      result = { working: false };
    }

    this.dbCheckCache.set('acp:opencode', { mtimeMs: latestMtime, result });
    return result;
  }

  async checkProvider(providerId, now = Date.now()) {
    switch (providerId) {
      case 'antigravity':
        return this.checkAntigravity(now);
      case 'claude':
        return this.checkClaude(now);
      case 'codex':
        return this.checkCodex(now);
      case 'copilot':
        return this.checkCopilot(now);
      case 'cursor':
        return this.checkCursor(now);
      case 'acp:opencode':
        return this.checkOpenCode(now);
      default:
        return { working: false };
    }
  }

  async poll(providerIds = ['antigravity', 'claude', 'codex', 'copilot', 'cursor'], now = Date.now()) {
    const uniqueIds = Array.from(new Set((providerIds || []).filter(Boolean)));
    const entries = await Promise.all(
      uniqueIds.map(async (id) => {
        try {
          const st = await this.checkProvider(id, now);
          return [id, st && st.working ? {
            working: true,
            activeCount: st.activeCount || 1,
            detail: st.detail || 'Working'
          } : { working: false }];
        } catch {
          return [id, { working: false }];
        }
      })
    );
    return Object.fromEntries(entries);
  }
}

module.exports = {
  ActivityTracker,
  DEFAULT_STALE_MS,
  classifyAntigravityConversations,
  classifyClaudeTail,
  classifyCodexTail,
  classifyOpenCodeMessage,
  classifyCopilotTurn,
  classifyCopilotEventsTail,
  readTailLines
};
