/**
 * Local High-Frequency Provider Activity Tracker
 *
 * Detects whether each AI provider is actively working right now using
 * 100% local, zero-rate-limit signals:
 * - Antigravity: all live daemon hubs (`ConversationService/ListConversations`)
 *   + mtime-gated `conversation_summaries.db` (`CASCADE_RUN_STATUS_RUNNING` / `not_fully_idle`,
 *   covering nested child tasks & subagents).
 * - Claude Code: recursive `fs.watch` + top-level & `subagents/*.jsonl` transcripts
 *   with accurate turn-state classification (skipping mid-turn metadata like `last-prompt`,
 *   `atis-latch`, `session-owner`, `agent-name`).
 * - ChatGPT / Codex: mtime-gated `codex.db` (`active_chat_turns` & `automation_runs`),
 *   `state_5.sqlite` (`threads.rollout_path` across all thread dates), and recursive
 *   `fs.watch` on `~/.codex/sessions`.
 * - GitHub Copilot, Cursor, OpenCode: mtime-gated SQLite + JSONL tail checks.
 */

const fs = require('fs');
const os = require('os');
const path = require('path');
const { AntigravityProvider } = require('./providers/antigravity');
const { readJsonSafe, isPidAlive, httpJsonRequest } = require('./utils');

const DEFAULT_STALE_MS = 5 * 60 * 1000;
const CLAUDE_LIVE_PID_STALE_MS = 10 * 60 * 1000;
const AG_DB_STALE_MS = 10 * 60 * 1000;
const TAIL_READ_BYTES = 64 * 1024;
const TAIL_FALLBACK_BYTES = 256 * 1024;
const DIR_RESCAN_MS = 4000;
const HUB_RESCAN_MS = 2500;
const HOT_WATCH_TTL_MS = 15 * 60 * 1000;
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

// Live session-file statuses (Claude Code >= 2.1 sdk-cli) that mean a turn is
// actually in flight. Deliberately excludes 'idle', 'waiting' (permission
// prompt pending — the turn is paused, not working) and 'shell'.
const CLAUDE_ACTIVE_SESSION_STATUSES = new Set([
  'working',
  'running',
  'busy',
  'processing',
  'active'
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

function stripWinExtendedPrefix(p) {
  if (typeof p !== 'string') return '';
  return p.replace(/^\\\\\?\\/, '');
}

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

function parseSqlTimestampMs(raw) {
  if (typeof raw === 'number' && Number.isFinite(raw)) {
    return raw > 1e12 ? raw : raw * 1000;
  }
  if (typeof raw !== 'string' || !raw.trim()) return NaN;
  const s = raw.trim();
  const normalized = s.includes('T')
    ? s
    : s.replace(' ', 'T') + (/[zZ]|[+-]\d{2}:?\d{2}$/.test(s) ? '' : 'Z');
  return Date.parse(normalized);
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

function classifyAntigravitySummaryRows(rows, now = Date.now(), staleMs = AG_DB_STALE_MS) {
  if (!Array.isArray(rows) || rows.length === 0) return { working: false };
  let activeCount = 0;
  let hasSubagent = false;
  for (const r of rows) {
    if (!r || Number(r.killed) === 1) continue;
    const isRunning =
      r.status === 'CASCADE_RUN_STATUS_RUNNING' ||
      r.status === 'CASCADE_RUN_STATUS_CANCELLING' ||
      Number(r.not_fully_idle) === 1;
    if (!isRunning) continue;
    const ts = parseSqlTimestampMs(r.last_modified_time);
    if (Number.isFinite(ts) && (now - ts) > staleMs) continue;
    activeCount += 1;
    if (Number(r.nesting_depth) > 0) hasSubagent = true;
  }
  if (activeCount === 0) return { working: false };
  return {
    working: true,
    activeCount,
    detail: activeCount > 1
      ? `${activeCount} active runs`
      : hasSubagent
        ? 'Task running'
        : 'Agent running'
  };
}

function classifyClaudeTail(lines, mtimeMs, now = Date.now(), opts = {}) {
  const staleMs = opts.hasLiveSessionPid ? CLAUDE_LIVE_PID_STALE_MS : (opts.staleMs || DEFAULT_STALE_MS);
  if (!mtimeMs || (now - mtimeMs) > staleMs) return { working: false, decisive: true };
  if (!Array.isArray(lines) || lines.length === 0) return { working: false, decisive: false };

  for (let i = lines.length - 1; i >= 0; i -= 1) {
    let entry;
    try {
      entry = JSON.parse(lines[i]);
    } catch {
      continue;
    }
    if (!entry || typeof entry !== 'object') continue;

    const type = entry.type;

    // True end-of-turn markers
    if (
      type === 'result' ||
      (type === 'system' && CLAUDE_TERMINAL_SYSTEM_SUBTYPES.has(entry.subtype))
    ) {
      return { working: false, decisive: true };
    }

    if (type === 'progress') {
      return { working: true, detail: 'Running tool', decisive: true };
    }

    if (type === 'api-request' || type === 'api-request-blob') {
      return { working: true, detail: 'Streaming response', decisive: true };
    }

    if (type === 'assistant') {
      const stopReason = entry.message?.stop_reason;
      const content = Array.isArray(entry.message?.content) ? entry.message.content : [];
      const hasToolUse = content.some((c) => c && (c.type === 'tool_use' || c.type === 'server_tool_use'));
      if (stopReason === 'tool_use' || hasToolUse) {
        return { working: true, detail: 'Running tool', decisive: true };
      }
      const isThinkingOnly = content.length > 0 && content.every((c) => c && (c.type === 'thinking' || c.type === 'redacted_thinking'));
      if (isThinkingOnly) {
        return { working: true, detail: 'Thinking', decisive: true };
      }
      if (stopReason && CLAUDE_TERMINAL_STOP_REASONS.has(stopReason)) {
        return { working: false, decisive: true };
      }
      if (stopReason === null || stopReason === undefined) {
        return { working: true, detail: 'Generating', decisive: true };
      }
      return { working: false, decisive: true };
    }

    if (type === 'user') {
      const content = Array.isArray(entry.message?.content) ? entry.message.content : [];
      const isToolResult = content.some((c) => c && c.type === 'tool_result');
      return { working: true, detail: isToolResult ? 'Processing tool output' : 'Thinking', decisive: true };
    }

    // All bookkeeping / metadata records (last-prompt, custom-title, agent-name,
    // session-owner, atis-latch, attachment, cost-state, data-flow-records, mode,
    // frame-link, tools-used, queue-operation, etc.) are written mid-turn AND
    // post-turn; keep walking backwards to the actual turn event.
  }

  return { working: false, decisive: false };
}

function classifyCodexTail(lines, mtimeMs, now = Date.now(), staleMs = DEFAULT_STALE_MS) {
  if (!mtimeMs || (now - mtimeMs) > staleMs) return { working: false, decisive: true };
  if (!Array.isArray(lines) || lines.length === 0) return { working: false, decisive: false };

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
        return { working: false, decisive: true };
      }
      if (CODEX_ACTIVE_EVENTS.has(pType)) {
        const detail = pType.includes('exec') || pType.includes('patch') || pType.includes('mcp')
          ? 'Running tool'
          : pType.includes('reason')
            ? 'Reasoning'
            : 'Working';
        return { working: true, detail, decisive: true };
      }
      continue;
    }

    if (entry.type === 'response_item') {
      const pType = entry.payload?.type;
      const role = entry.payload?.role;
      if (pType === 'message' && role === 'assistant') {
        // Final assistant messages are normally followed immediately by `task_complete`.
        return ageMs <= 20_000
          ? { working: true, detail: 'Generating', decisive: true }
          : { working: false, decisive: true };
      }
      if (
        pType === 'function_call' ||
        pType === 'function_call_output' ||
        pType === 'custom_tool_call' ||
        pType === 'custom_tool_call_output'
      ) {
        return { working: true, detail: 'Running tool', decisive: true };
      }
      if (pType === 'reasoning') {
        return { working: true, detail: 'Reasoning', decisive: true };
      }
      return { working: true, detail: 'Working', decisive: true };
    }

    if (
      entry.type === 'turn_context' ||
      entry.type === 'token_usage_record' ||
      entry.type === 'world_state' ||
      entry.type === 'inter_agent_communication_metadata'
    ) {
      return ageMs <= 45_000
        ? { working: true, detail: 'Working', decisive: true }
        : { working: false, decisive: true };
    }
  }

  return { working: false, decisive: false };
}

function classifyOpenCodeMessage(msgData, updatedMs, now = Date.now(), staleMs = DEFAULT_STALE_MS) {
  if (!msgData || typeof msgData !== 'object') return { working: false };
  if (!updatedMs || (now - updatedMs) > staleMs) return { working: false };

  if (msgData.role === 'assistant') {
    const completed = msgData.time?.completed;
    const finished = Boolean(completed) || Boolean(msgData.finish);
    return finished ? { working: false } : { working: true, detail: 'Generating' };
  }
  if (msgData.role === 'user' && (now - updatedMs) <= 25_000) {
    return { working: true, detail: 'Thinking' };
  }
  return { working: false };
}

function classifyCopilotTurn(turn, now = Date.now(), staleMs = DEFAULT_STALE_MS) {
  if (!turn || typeof turn !== 'object') return { working: false };
  const tsMs = parseSqlTimestampMs(turn.timestamp);
  if (!Number.isFinite(tsMs) || (now - tsMs) > staleMs) return { working: false };

  const hasUser = typeof turn.user_message === 'string' && turn.user_message.trim().length > 0;
  const hasAssistant = typeof turn.assistant_response === 'string' && turn.assistant_response.trim().length > 0;
  if (hasUser && !hasAssistant) {
    return { working: true, detail: 'Generating' };
  }
  return { working: false };
}

function classifyCopilotEventsTail(lines, mtimeMs, now = Date.now(), staleMs = DEFAULT_STALE_MS) {
  if (!mtimeMs || (now - mtimeMs) > staleMs) return { working: false, decisive: true };
  if (!Array.isArray(lines) || lines.length === 0) return { working: false, decisive: false };

  for (let i = lines.length - 1; i >= 0; i -= 1) {
    let entry;
    try {
      entry = JSON.parse(lines[i]);
    } catch {
      continue;
    }
    if (!entry || typeof entry !== 'object') continue;
    if (COPILOT_TERMINAL_EVENTS.has(entry.type)) return { working: false, decisive: true };
    if (COPILOT_ACTIVE_EVENTS.has(entry.type)) {
      const detail = entry.type.startsWith('tool.') ? 'Running tool' : 'Working';
      return { working: true, detail, decisive: true };
    }
  }
  return { working: false, decisive: false };
}

class ActivityTracker {
  constructor(opts = {}) {
    this.homeDir = opts.homeDir || os.homedir();
    this.antigravity = opts.antigravityProvider || new AntigravityProvider();
    this.cachedAgHubs = [];
    this.hubEmailCache = new Map(); // pid -> email
    this.lastAgHubScan = 0;

    // Hot-file caches to keep 2Hz polling near-zero CPU/IO
    this.tailCache = new Map(); // filePath -> { mtimeMs, size, result }
    this.claudeHotFiles = [];
    this.lastClaudeScan = 0;
    this.cursorHotFiles = [];
    this.lastCursorScan = 0;
    this.codexThreadPaths = [];
    this.lastCodexStateMtime = 0;
    this.codexAuthCache = { mtimeMs: 0, accountKey: null };
    this.dbCheckCache = new Map(); // key -> { mtimeMs, result }

    // Real-time fs.watch hint tracking (instant <100ms pickup for brand-new chats & threads)
    this.watchedClaudeFiles = new Map(); // filePath -> seenAtMs
    this.watchedCodexFiles = new Map();  // filePath -> seenAtMs
    this.watchedCursorFiles = new Map(); // filePath -> seenAtMs
    this.watchers = [];
    this.hintTimer = null;
    this.hintCallback = null;
  }

  emitHint() {
    if (!this.hintCallback) return;
    if (this.hintTimer) return;
    this.hintTimer = setTimeout(() => {
      this.hintTimer = null;
      if (this.hintCallback) {
        try { this.hintCallback(); } catch {}
      }
    }, 70);
  }

  recordWatchedFile(map, fullPath) {
    map.set(fullPath, Date.now());
    if (map.size > 32) {
      const oldestKey = map.keys().next().value;
      map.delete(oldestKey);
    }
  }

  pruneWatchedFiles(map, now) {
    for (const [p, ts] of map.entries()) {
      if ((now - ts) > HOT_WATCH_TTL_MS) map.delete(p);
    }
  }

  addWatcher(dirPath, recursive, onEvent) {
    if (!dirPath || !fs.existsSync(dirPath)) return;
    try {
      const watcher = fs.watch(dirPath, { recursive, persistent: false }, (_eventType, filename) => {
        if (!filename) return;
        try { onEvent(String(filename)); } catch {}
      });
      watcher.on('error', () => {});
      this.watchers.push(watcher);
    } catch {}
  }

  startWatchers(onHint = null) {
    this.dispose();
    this.hintCallback = typeof onHint === 'function' ? onHint : null;
    const supportsRecursive = process.platform === 'win32' || process.platform === 'darwin';

    const claudeProj = path.join(this.homeDir, '.claude', 'projects');
    if (supportsRecursive) {
      this.addWatcher(claudeProj, true, (rel) => {
        if (rel.endsWith('.jsonl')) {
          this.recordWatchedFile(this.watchedClaudeFiles, path.join(claudeProj, rel));
          this.emitHint();
        }
      });

      const codexSessions = path.join(this.homeDir, '.codex', 'sessions');
      this.addWatcher(codexSessions, true, (rel) => {
        if (rel.endsWith('.jsonl')) {
          this.recordWatchedFile(this.watchedCodexFiles, path.join(codexSessions, rel));
          this.emitHint();
        }
      });

      const cursorProj = path.join(this.homeDir, '.cursor', 'projects');
      this.addWatcher(cursorProj, true, (rel) => {
        if (rel.endsWith('.jsonl')) {
          this.recordWatchedFile(this.watchedCursorFiles, path.join(cursorProj, rel));
          this.emitHint();
        }
      });
    }

    // Watch SQLite WAL directories for instant Codex, Antigravity, Copilot, OpenCode updates
    this.addWatcher(path.join(this.homeDir, '.codex', 'sqlite'), false, (name) => {
      if (name.startsWith('codex.db')) this.emitHint();
    });
    this.addWatcher(path.join(this.homeDir, '.gemini', 'antigravity'), false, (name) => {
      if (name.startsWith('conversation_summaries.db') || name === 'agyhub_summaries_proto.pb') {
        this.emitHint();
      }
    });
    this.addWatcher(path.join(this.homeDir, '.copilot'), false, (name) => {
      if (name.startsWith('session-store.db')) this.emitHint();
    });
    this.addWatcher(path.join(this.homeDir, '.local', 'share', 'opencode'), false, (name) => {
      if (name.startsWith('opencode.db')) this.emitHint();
    });
  }

  dispose() {
    if (this.hintTimer) {
      clearTimeout(this.hintTimer);
      this.hintTimer = null;
    }
    for (const w of this.watchers) {
      try { w.close(); } catch {}
    }
    this.watchers = [];
    this.hintCallback = null;
  }

  getCachedTail(filePath, st, classifier) {
    const hit = this.tailCache.get(filePath);
    if (hit && hit.mtimeMs === st.mtimeMs && hit.size === st.size) {
      return hit.result;
    }
    let lines = readTailLines(filePath, TAIL_READ_BYTES);
    let result = classifier(lines);
    if (!result.decisive && st.size > TAIL_READ_BYTES) {
      lines = readTailLines(filePath, TAIL_FALLBACK_BYTES);
      result = classifier(lines);
    }
    this.tailCache.set(filePath, { mtimeMs: st.mtimeMs, size: st.size, result });
    if (this.tailCache.size > 96) {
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
      }, { pageSize: 25, includeArchived: false });

      if (res.ok && res.json && Array.isArray(res.json.conversations)) {
        let email = this.hubEmailCache.get(hub.pid) || null;
        if (!email) {
          try {
            const uRes = await this.antigravity.rpcCall(
              target.port,
              hub.csrfToken,
              '/exa.language_server_pb.LanguageServerService/GetUserStatus',
              target.https
            );
            const rawEmail = uRes?.json?.userStatus?.email;
            if (typeof rawEmail === 'string' && rawEmail.trim()) {
              email = rawEmail.trim().toLowerCase();
              this.hubEmailCache.set(hub.pid, email);
            }
          } catch {}
        }
        return {
          ok: true,
          email,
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

  checkAntigravitySummariesDb(now = Date.now()) {
    const dbPath = path.join(this.homeDir, '.gemini', 'antigravity', 'conversation_summaries.db');
    const latestMtime = newestMtimeMs([dbPath, `${dbPath}-wal`]);
    if (!latestMtime || (now - latestMtime) > AG_DB_STALE_MS) {
      return { working: false };
    }

    const cached = this.dbCheckCache.get('antigravity');
    if (cached && cached.mtimeMs === latestMtime) {
      if (cached.result.working && (now - latestMtime) > AG_DB_STALE_MS) {
        return { working: false };
      }
      return cached.result;
    }

    let result = { working: false };
    try {
      const { DatabaseSync } = require('node:sqlite');
      const db = new DatabaseSync(dbPath, { readOnly: true });
      try {
        const rows = db.prepare(`
          SELECT status, not_fully_idle, killed, nesting_depth, last_modified_time
          FROM conversation_summaries
          WHERE killed = 0
            AND (
              status IN ('CASCADE_RUN_STATUS_RUNNING', 'CASCADE_RUN_STATUS_CANCELLING')
              OR not_fully_idle = 1
            )
          ORDER BY last_modified_time DESC
          LIMIT 25
        `).all();
        result = classifyAntigravitySummaryRows(rows, now);
      } finally {
        db.close();
      }
    } catch {
      result = { working: false };
    }

    this.dbCheckCache.set('antigravity', { mtimeMs: latestMtime, result });
    return result;
  }

  mergeAntigravityHubResults(liveResponding, now) {
    const allConvs = new Map();
    const activeAccounts = new Set();
    for (const r of liveResponding) {
      const hubRes = classifyAntigravityConversations(r.conversations);
      if (hubRes.working && r.email) activeAccounts.add(r.email);
      for (const c of r.conversations) {
        if (c && c.id) allConvs.set(c.id, c);
      }
    }
    const rpcRes = classifyAntigravityConversations(Array.from(allConvs.values()));
    const dbRes = this.checkAntigravitySummariesDb(now);
    const primaryEmail = liveResponding.find((r) => r.email)?.email || null;
    if (dbRes.working && activeAccounts.size === 0 && primaryEmail) {
      activeAccounts.add(primaryEmail);
    }
    const activeAccountKeys = Array.from(activeAccounts);

    if (rpcRes.working && dbRes.working) {
      const count = Math.max(rpcRes.activeCount || 1, dbRes.activeCount || 1);
      return {
        working: true,
        activeCount: count,
        activeAccountKeys,
        detail: count > 1 ? `${count} active runs` : (rpcRes.detail || dbRes.detail)
      };
    }
    const base = rpcRes.working ? rpcRes : dbRes;
    return base.working ? { ...base, activeAccountKeys } : base;
  }

  async checkAntigravity(now = Date.now()) {
    // 1. Check live daemon hubs (refresh list periodically so newly opened windows are caught)
    let hubs = this.cachedAgHubs.filter((h) => isPidAlive(h.pid));
    if (hubs.length === 0 || (now - this.lastAgHubScan) >= HUB_RESCAN_MS) {
      this.lastAgHubScan = now;
      const discovered = this.antigravity.findLiveDaemonHubs().slice(0, 6);
      if (discovered.length > 0) {
        const results = await Promise.all(discovered.map((h) => this.queryAntigravityHub(h)));
        const liveResponding = results.filter((r) => r && r.ok);
        this.cachedAgHubs = liveResponding.map((r) => r.hub);
        return this.mergeAntigravityHubResults(liveResponding, now);
      }
      this.cachedAgHubs = [];
      return { working: false };
    }

    const results = await Promise.all(hubs.map((h) => this.queryAntigravityHub(h)));
    const liveResponding = results.filter((r) => r && r.ok);
    this.cachedAgHubs = liveResponding.map((r) => r.hub);
    return this.mergeAntigravityHubResults(liveResponding, now);
  }

  getClaudeSessionStates() {
    const liveIds = new Set();
    const deadIds = new Set();
    // sessionId -> { status, statusUpdatedAt } for live daemon-era sessions
    const liveStatuses = new Map();
    const sessDir = path.join(this.homeDir, '.claude', 'sessions');
    let files;
    try {
      files = fs.readdirSync(sessDir);
    } catch {
      return { liveIds, deadIds, liveStatuses };
    }
    for (const f of files) {
      if (!f.endsWith('.json')) continue;
      const data = readJsonSafe(path.join(sessDir, f));
      if (!data || !data.pid || !data.sessionId) continue;
      const sid = String(data.sessionId);
      if (isPidAlive(data.pid)) {
        liveIds.add(sid);
        liveStatuses.set(sid, {
          status: typeof data.status === 'string' ? data.status : '',
          statusUpdatedAt: Number(data.statusUpdatedAt) || 0
        });
      } else {
        deadIds.add(sid);
      }
    }
    return { liveIds, deadIds, liveStatuses };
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
      let entries;
      try {
        entries = fs.readdirSync(dp, { withFileTypes: true });
      } catch {
        continue;
      }
      for (const e of entries) {
        if (e.isFile() && e.name.endsWith('.jsonl')) {
          const fp = path.join(dp, e.name);
          const st = statSafe(fp);
          if (st && st.mtimeMs >= cutoff) {
            recent.push({ path: fp, mtimeMs: st.mtimeMs, sessionId: e.name.slice(0, -6) });
          }
        } else if (e.isDirectory()) {
          // Also scan nested subagent transcripts: <proj>/<sessionId>/subagents/*.jsonl
          const subDir = path.join(dp, e.name, 'subagents');
          let subFiles;
          try {
            subFiles = fs.readdirSync(subDir);
          } catch {
            continue;
          }
          for (const sf of subFiles) {
            if (!sf.endsWith('.jsonl')) continue;
            const sfp = path.join(subDir, sf);
            const st = statSafe(sfp);
            if (st && st.mtimeMs >= cutoff) {
              recent.push({ path: sfp, mtimeMs: st.mtimeMs, sessionId: e.name, isSubagent: true });
            }
          }
        }
      }
    }
    recent.sort((a, b) => b.mtimeMs - a.mtimeMs);
    this.claudeHotFiles = recent.slice(0, 16);
    return this.claudeHotFiles;
  }

  checkClaude(now = Date.now()) {
    this.pruneWatchedFiles(this.watchedClaudeFiles, now);
    const { liveIds: liveSessionIds, deadIds: deadSessionIds, liveStatuses } = this.getClaudeSessionStates();
    const knownIds = new Set(this.claudeHotFiles.map((f) => f.sessionId));
    let hasUnseenLiveSession = false;
    for (const id of liveSessionIds) {
      if (!knownIds.has(id)) {
        hasUnseenLiveSession = true;
        break;
      }
    }
    const scanned = this.refreshClaudeHotFiles(now, hasUnseenLiveSession);

    // Merge real-time fs.watch paths + periodically scanned hot files
    const candidateMap = new Map();
    for (const item of scanned) {
      candidateMap.set(item.path, item);
    }
    for (const watchedPath of this.watchedClaudeFiles.keys()) {
      if (!candidateMap.has(watchedPath)) {
        const isSubagent = watchedPath.includes(`${path.sep}subagents${path.sep}`);
        const base = path.basename(watchedPath, '.jsonl');
        const sessionId = isSubagent
          ? path.basename(path.dirname(path.dirname(watchedPath)))
          : base;
        candidateMap.set(watchedPath, { path: watchedPath, sessionId, isSubagent });
      }
    }

    let activeCount = 0;
    let detail = '';
    const countedSessions = new Set();

    for (const item of candidateMap.values()) {
      const hasLivePid = liveSessionIds.has(item.sessionId);
      if (!hasLivePid && deadSessionIds.has(item.sessionId)) continue;
      const st = statSafe(item.path);
      if (!st) continue;
      const staleMs = hasLivePid ? CLAUDE_LIVE_PID_STALE_MS : DEFAULT_STALE_MS;
      if ((now - st.mtimeMs) > staleMs) continue;

      const res = this.getCachedTail(item.path, st, (lines) =>
        classifyClaudeTail(lines, st.mtimeMs, now, { hasLiveSessionPid: hasLivePid })
      );
      if (res.working) {
        activeCount += 1;
        if (!detail) detail = item.isSubagent ? 'Subagent running' : (res.detail || 'Working');
        countedSessions.add(item.sessionId);
      }
    }

    // Daemon-era sessions (Claude Code >= 2.1 `sdk-cli`) report live turn state in
    // their session file and may never write a project transcript while running —
    // trust the status field for live PIDs the transcript scan couldn't see.
    for (const [sid, info] of liveStatuses) {
      if (countedSessions.has(sid)) continue;
      if (!CLAUDE_ACTIVE_SESSION_STATUSES.has(info.status)) continue;
      if (info.statusUpdatedAt && (now - info.statusUpdatedAt) > CLAUDE_LIVE_PID_STALE_MS) continue;
      activeCount += 1;
      if (!detail) detail = info.status.charAt(0).toUpperCase() + info.status.slice(1);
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

  checkCodexSqliteActive(now = Date.now()) {
    const dbPath = path.join(this.homeDir, '.codex', 'sqlite', 'codex.db');
    const latestMtime = newestMtimeMs([dbPath, `${dbPath}-wal`]);
    if (!latestMtime || (now - latestMtime) > DEFAULT_STALE_MS) {
      return { working: false };
    }

    const cached = this.dbCheckCache.get('codex_db');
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
        const cutoffMs = now - DEFAULT_STALE_MS;
        let activeTurns = 0;
        try {
          const row = db.prepare(
            'SELECT COUNT(*) as cnt FROM active_chat_turns WHERE observed_at_ms >= ?'
          ).get(cutoffMs);
          activeTurns = Number(row?.cnt) || 0;
        } catch {}

        let activeAutos = 0;
        try {
          const row = db.prepare(
            "SELECT COUNT(*) as cnt FROM automation_runs WHERE status IN ('running', 'in_progress') AND updated_at >= ?"
          ).get(Math.floor(cutoffMs / 1000));
          activeAutos = Number(row?.cnt) || 0;
        } catch {}

        const total = activeTurns + activeAutos;
        if (total > 0) {
          result = {
            working: true,
            activeCount: total,
            detail: total > 1 ? `${total} active threads` : (activeAutos > 0 ? 'Automation running' : 'Working')
          };
        }
      } finally {
        db.close();
      }
    } catch {
      result = { working: false };
    }

    this.dbCheckCache.set('codex_db', { mtimeMs: latestMtime, result });
    return result;
  }

  getCodexRecentThreadPaths() {
    const stateDbPath = path.join(this.homeDir, '.codex', 'state_5.sqlite');
    const latestMtime = newestMtimeMs([stateDbPath, `${stateDbPath}-wal`]);
    if (!latestMtime) return [];
    if (latestMtime === this.lastCodexStateMtime) {
      return this.codexThreadPaths;
    }
    this.lastCodexStateMtime = latestMtime;
    const paths = [];
    try {
      const { DatabaseSync } = require('node:sqlite');
      const db = new DatabaseSync(stateDbPath, { readOnly: true });
      try {
        const rows = db.prepare(
          'SELECT rollout_path FROM threads ORDER BY COALESCE(updated_at_ms, updated_at * 1000) DESC LIMIT 16'
        ).all();
        for (const r of rows) {
          const clean = stripWinExtendedPrefix(r?.rollout_path);
          if (clean) paths.push(clean);
        }
      } finally {
        db.close();
      }
    } catch {}
    this.codexThreadPaths = paths;
    return paths;
  }

  getCodexActiveAccountKey() {
    const authPath = path.join(this.homeDir, '.codex', 'auth.json');
    const st = statSafe(authPath);
    if (!st) return null;
    if (this.codexAuthCache && this.codexAuthCache.mtimeMs === st.mtimeMs) {
      return this.codexAuthCache.accountKey;
    }
    let accountKey = null;
    try {
      const parsed = readJsonSafe(authPath);
      const rawId = parsed?.tokens?.account_id || parsed?.accountId || null;
      if (typeof rawId === 'string' && rawId.trim()) {
        accountKey = rawId.trim().toLowerCase();
      }
    } catch {}
    this.codexAuthCache = { mtimeMs: st.mtimeMs, accountKey };
    return accountKey;
  }

  checkCodex(now = Date.now()) {
    this.pruneWatchedFiles(this.watchedCodexFiles, now);
    const activeKey = this.getCodexActiveAccountKey();
    const acctMeta = activeKey ? { activeAccountKeys: [activeKey] } : {};

    // 1. Check authoritative Codex Desktop / App Server active_chat_turns & automation_runs
    const dbActive = this.checkCodexSqliteActive(now);
    if (dbActive.working) return { ...dbActive, ...acctMeta };

    // 2. Collect candidate rollout JSONL paths from:
    //    - real-time fs.watch notifications (any thread date)
    //    - state_5.sqlite recently updated threads (catches resumed multi-day-old threads!)
    //    - today & yesterday's ~/.codex/sessions/YYYY/MM/DD/ folders (brand-new CLI sessions)
    const candidatePaths = new Set();
    for (const p of this.watchedCodexFiles.keys()) candidatePaths.add(p);
    for (const p of this.getCodexRecentThreadPaths()) candidatePaths.add(p);

    const sessionsRoot = path.join(this.homeDir, '.codex', 'sessions');
    if (fs.existsSync(sessionsRoot)) {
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

      for (const dir of candidateDirs) {
        let files;
        try {
          files = fs.readdirSync(dir);
        } catch {
          continue;
        }
        for (const f of files) {
          if (f.endsWith('.jsonl')) candidatePaths.add(path.join(dir, f));
        }
      }
    }

    let activeCount = 0;
    let detail = '';
    for (const fp of candidatePaths) {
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

    if (activeCount > 0) {
      return {
        working: true,
        activeCount,
        ...acctMeta,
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
    this.cursorHotFiles = recent.slice(0, 8);
    return this.cursorHotFiles;
  }

  checkCursor(now = Date.now()) {
    this.pruneWatchedFiles(this.watchedCursorFiles, now);
    const paths = new Set(this.refreshCursorHotFiles(now).map((i) => i.path));
    for (const p of this.watchedCursorFiles.keys()) paths.add(p);

    for (const fp of paths) {
      const st = statSafe(fp);
      if (!st || (now - st.mtimeMs) > DEFAULT_STALE_MS) continue;
      const res = this.getCachedTail(fp, st, (lines) =>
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
          if (st && st.working) {
            const payload = {
              working: true,
              activeCount: st.activeCount || 1,
              detail: st.detail || 'Working'
            };
            if (Array.isArray(st.activeAccountKeys) && st.activeAccountKeys.length > 0) {
              payload.activeAccountKeys = st.activeAccountKeys;
            }
            return [id, payload];
          }
          return [id, { working: false }];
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
  classifyAntigravitySummaryRows,
  classifyClaudeTail,
  classifyCodexTail,
  classifyOpenCodeMessage,
  classifyCopilotTurn,
  classifyCopilotEventsTail,
  readTailLines,
  stripWinExtendedPrefix
};
