//! Local High-Frequency Provider Activity Tracker
//!
//! Detects whether each AI provider is actively working right now using
//! 100% local, zero-rate-limit signals:
//! - Antigravity: all live daemon hubs (`ConversationService/ListConversations`)
//!   + mtime-gated IDE & CLI `conversation_summaries.db` (`CASCADE_RUN_STATUS_RUNNING` / `not_fully_idle`,
//!   covering nested child tasks & subagents) + T3 Code `statev2.sqlite`.
//! - Claude Code: recursive directory watches + top-level & `subagents/*.jsonl` transcripts
//!   + daemon-era live session status files.
//! - ChatGPT / Codex: mtime-gated `codex.db` (`active_chat_turns` & `automation_runs`),
//!   `state_5.sqlite` (`threads.rollout_path` across all thread dates), and recursive
//!   watches on `~/.codex/sessions`.
//! - GitHub Copilot, Cursor, OpenCode: mtime-gated SQLite + JSONL tail checks.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use crate::json::Json;
use crate::json_obj;
use crate::time::{civil_from_days, now_ms, parse_date_ms};
use crate::utils::{home_dir, read_json_safe, short_hash, strip_win_extended_prefix};
use crate::platform::http::json_request;
use crate::platform::paths::{user_config_root, user_local_data_root};
use crate::platform::process::{get_listening_tcp_port_pids, is_pid_alive};
use crate::platform::sqlite::{SqlParam, SqlValue, SqliteDb};
use crate::platform::watcher::{watch_dir, DirWatcher};

pub const DEFAULT_STALE_MS: i64 = 300_000;
const CLAUDE_LIVE_PID_STALE_MS: i64 = 10 * 60 * 1000;
const AG_DB_STALE_MS: i64 = 10 * 60 * 1000;
const T3_DB_MAX_IDLE_MS: i64 = 24 * 60 * 60 * 1000;
const T3_TURN_MAX_AGE_MS: i64 = 2 * 60 * 60 * 1000;
const CODEX_STATE_REFRESH_MS: i64 = 4_000;
const TAIL_READ_BYTES: usize = 16 * 1024;
const TAIL_FALLBACK_BYTES: usize = 64 * 1024;
const DIR_RESCAN_WATCHED_MS: i64 = 20_000;
const DIR_RESCAN_UNWATCHED_MS: i64 = 8_000;
const HUB_RESCAN_ACTIVE_MS: i64 = 10_000;
const HUB_RESCAN_EMPTY_MS: i64 = 15_000;
const HUB_RPC_ACTIVE_MS: i64 = 4_000;
const HUB_RPC_IDLE_MS: i64 = 10_000;
const PID_RECHECK_MS: i64 = 5_000;
const HOT_WATCH_TTL_MS: i64 = 15 * 60 * 1000;

const RPC_CONVERSATIONS_PATH: &str = "/product.v1.ConversationService/ListConversations";
const RPC_USER_STATUS_PATH: &str = "/exa.language_server_pb.LanguageServerService/GetUserStatus";

const CLAUDE_TERMINAL_SYSTEM_SUBTYPES: &[&str] = &[
    "turn_duration",
    "stop_hook_summary",
    "compact_boundary",
];

const CLAUDE_TERMINAL_STOP_REASONS: &[&str] = &["end_turn", "stop_sequence", "max_tokens"];

const CLAUDE_ACTIVE_SESSION_STATUSES: &[&str] =
    &["working", "running", "busy", "processing", "active"];

const CODEX_TERMINAL_EVENTS: &[&str] = &[
    "task_complete",
    "turn_aborted",
    "turn_complete",
    "agent_turn_complete",
];

const CODEX_ACTIVE_EVENTS: &[&str] = &[
    "task_started",
    "user_message",
    "agent_reasoning",
    "agent_reasoning_delta",
    "item_started",
    "item_completed",
    "exec_command_begin",
    "exec_command_end",
    "patch_apply_begin",
    "patch_apply_end",
    "mcp_tool_call_begin",
    "mcp_tool_call_end",
    "web_search_begin",
    "web_search_end",
    "token_count",
];

const COPILOT_TERMINAL_EVENTS: &[&str] = &[
    "assistant.turn_end",
    "session.idle",
    "session.shutdown",
    "abort",
    "session.error",
];

const COPILOT_ACTIVE_EVENTS: &[&str] = &[
    "user.message",
    "assistant.turn_start",
    "assistant.message_delta",
    "assistant.reasoning",
    "assistant.reasoning_delta",
    "tool.execution_start",
    "tool.execution_progress",
    "tool.execution_complete",
];

fn is_truthy(val: Option<&Json>) -> bool {
    match val {
        None | Some(Json::Null) => false,
        Some(Json::Bool(b)) => *b,
        Some(Json::Num(n)) => *n != 0.0 && n.is_finite(),
        Some(Json::Str(s)) => !s.is_empty(),
        Some(Json::Arr(_)) | Some(Json::Obj(_)) => true,
    }
}

fn json_as_num(val: Option<&Json>) -> Option<f64> {
    match val {
        Some(Json::Num(n)) if n.is_finite() => Some(*n),
        Some(Json::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        Some(Json::Str(s)) => s.trim().parse::<f64>().ok().filter(|n| n.is_finite()),
        _ => None,
    }
}

fn sql_value_to_json(val: &SqlValue) -> Json {
    match val {
        SqlValue::Null => Json::Null,
        SqlValue::Int(n) => Json::from(*n),
        SqlValue::Float(f) => Json::from(*f),
        SqlValue::Text(s) => Json::Str(s.clone()),
        SqlValue::Blob(_) => Json::Null,
    }
}

fn sql_row_to_json(row: &[(String, SqlValue)]) -> Json {
    let entries = row
        .iter()
        .map(|(k, v)| (k.clone(), sql_value_to_json(v)))
        .collect();
    Json::Obj(entries)
}

#[derive(Clone, Copy)]
struct FileStat {
    mtime_ms: i64,
    size: u64,
}

fn stat_safe(path: &Path) -> Option<FileStat> {
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    Some(FileStat {
        mtime_ms,
        size: meta.len(),
    })
}

fn newest_mtime_and_size_fp(paths: &[PathBuf]) -> (i64, u64) {
    let mut max = 0i64;
    let mut fp = 0u64;
    for (idx, p) in paths.iter().enumerate() {
        if let Some(st) = stat_safe(p) {
            if st.mtime_ms > max {
                max = st.mtime_ms;
            }
            let shift = ((idx * 17) % 64) as u32;
            fp ^= st.size.wrapping_add(1).rotate_left(shift);
        }
    }
    (max, fp)
}

pub fn parse_sql_timestamp_ms(raw: &Json) -> Option<i64> {
    match raw {
        Json::Num(n) if n.is_finite() => {
            if *n > 1e12 {
                Some(*n as i64)
            } else {
                Some((*n * 1000.0) as i64)
            }
        }
        Json::Str(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            parse_date_ms(trimmed)
        }
        _ => None,
    }
}

fn read_tail_lines_with_buf(
    file_path: &Path,
    max_bytes: usize,
    scratch: &mut Vec<u8>,
) -> Vec<String> {
    let Ok(mut file) = File::open(file_path) else {
        return Vec::new();
    };
    let Ok(meta) = file.metadata() else {
        return Vec::new();
    };
    if !meta.is_file() || meta.len() == 0 {
        return Vec::new();
    }
    let file_len = meta.len();
    let read_size = (file_len as usize).min(max_bytes);
    let offset = file_len.saturating_sub(read_size as u64);
    if file.seek(SeekFrom::Start(offset)).is_err() {
        return Vec::new();
    }
    if scratch.len() < read_size {
        scratch.resize(read_size, 0);
    }
    let buf = &mut scratch[..read_size];
    let mut total_read = 0usize;
    while total_read < read_size {
        match file.read(&mut buf[total_read..]) {
            Ok(0) => break,
            Ok(n) => total_read += n,
            Err(_) => return Vec::new(),
        }
    }
    let text = String::from_utf8_lossy(&buf[..total_read]);
    let slice = if offset > 0 {
        match text.find('\n') {
            Some(nl) => &text[nl + 1..],
            None => &text[..],
        }
    } else {
        &text[..]
    };
    slice
        .split('\n')
        .map(|l| l.trim_end_matches('\r'))
        .filter(|l| !l.trim().is_empty())
        .map(str::to_string)
        .collect()
}

pub fn read_tail_lines(file_path: &Path, max_bytes: usize) -> Vec<String> {
    let mut scratch = Vec::new();
    read_tail_lines_with_buf(file_path, max_bytes, &mut scratch)
}

pub fn classify_antigravity_conversations(conversations: &[Json]) -> Json {
    if conversations.is_empty() {
        return json_obj! { "working" => false };
    }
    let running_count = conversations
        .iter()
        .filter(|c| {
            matches!(
                c.get("state").and_then(|s| s.get_str("runState")),
                Some("RUN_STATE_RUNNING") | Some("RUN_STATE_CANCELLING")
            )
        })
        .count();
    if running_count == 0 {
        return json_obj! { "working" => false };
    }
    let detail = if running_count > 1 {
        format!("{} active runs", running_count)
    } else {
        "Agent running".to_string()
    };
    json_obj! {
        "working" => true,
        "activeCount" => running_count as i64,
        "detail" => detail,
    }
}

pub fn classify_antigravity_summary_rows(rows: &[Json], now: i64, stale_ms: i64) -> Json {
    if rows.is_empty() {
        return json_obj! { "working" => false };
    }
    let mut active_count: i64 = 0;
    let mut has_subagent = false;

    for r in rows {
        if !r.is_object() {
            continue;
        }
        if json_as_num(r.get("killed")) == Some(1.0) {
            continue;
        }
        let status = r.get_str("status").unwrap_or("");
        let not_fully_idle = json_as_num(r.get("not_fully_idle")) == Some(1.0);
        let is_running = status == "CASCADE_RUN_STATUS_RUNNING"
            || status == "CASCADE_RUN_STATUS_CANCELLING"
            || not_fully_idle;
        if !is_running {
            continue;
        }
        if let Some(ts) = r.get("last_modified_time").and_then(parse_sql_timestamp_ms) {
            if (now - ts) > stale_ms {
                continue;
            }
        }
        active_count += 1;
        if json_as_num(r.get("nesting_depth")).unwrap_or(0.0) > 0.0 {
            has_subagent = true;
        }
    }

    if active_count == 0 {
        return json_obj! { "working" => false };
    }
    let detail = if active_count > 1 {
        format!("{} active runs", active_count)
    } else if has_subagent {
        "Task running".to_string()
    } else {
        "Agent running".to_string()
    };
    json_obj! {
        "working" => true,
        "activeCount" => active_count,
        "detail" => detail,
    }
}

pub fn classify_claude_tail(
    lines: &[String],
    mtime_ms: i64,
    now: i64,
    has_live_session_pid: bool,
    stale_ms: Option<i64>,
) -> Json {
    let effective_stale = if has_live_session_pid {
        CLAUDE_LIVE_PID_STALE_MS
    } else {
        stale_ms.unwrap_or(DEFAULT_STALE_MS)
    };
    if mtime_ms <= 0 || (now - mtime_ms) > effective_stale {
        return json_obj! { "working" => false, "decisive" => true };
    }
    if lines.is_empty() {
        return json_obj! { "working" => false, "decisive" => false };
    }

    for line in lines.iter().rev() {
        let Ok(entry) = Json::parse(line) else {
            continue;
        };
        if !entry.is_object() {
            continue;
        }

        let typ = entry.get_str("type").unwrap_or("");

        // True end-of-turn markers
        if typ == "result"
            || (typ == "system"
                && entry
                    .get_str("subtype")
                    .map(|s| CLAUDE_TERMINAL_SYSTEM_SUBTYPES.contains(&s))
                    .unwrap_or(false))
        {
            return json_obj! { "working" => false, "decisive" => true };
        }

        if typ == "progress" {
            return json_obj! { "working" => true, "detail" => "Running tool", "decisive" => true };
        }

        if typ == "api-request" || typ == "api-request-blob" {
            return json_obj! { "working" => true, "detail" => "Streaming response", "decisive" => true };
        }

        if typ == "assistant" {
            let msg = entry.get("message");
            let stop_reason_val = msg.and_then(|m| m.get("stop_reason"));
            let stop_reason = stop_reason_val.and_then(|v| v.as_str());
            let content = msg
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())
                .unwrap_or(&[]);
            let has_tool_use = content.iter().any(|c| {
                matches!(
                    c.get_str("type"),
                    Some("tool_use") | Some("server_tool_use")
                )
            });
            if stop_reason == Some("tool_use") || has_tool_use {
                return json_obj! { "working" => true, "detail" => "Running tool", "decisive" => true };
            }
            let is_thinking_only = !content.is_empty()
                && content.iter().all(|c| {
                    matches!(
                        c.get_str("type"),
                        Some("thinking") | Some("redacted_thinking")
                    )
                });
            if is_thinking_only {
                return json_obj! { "working" => true, "detail" => "Thinking", "decisive" => true };
            }
            if let Some(sr) = stop_reason {
                if CLAUDE_TERMINAL_STOP_REASONS.contains(&sr) {
                    return json_obj! { "working" => false, "decisive" => true };
                }
            }
            if stop_reason_val.is_none() || stop_reason_val == Some(&Json::Null) {
                return json_obj! { "working" => true, "detail" => "Generating", "decisive" => true };
            }
            return json_obj! { "working" => false, "decisive" => true };
        }

        if typ == "user" {
            let content = entry
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_array())
                .unwrap_or(&[]);
            let is_tool_result = content
                .iter()
                .any(|c| c.get_str("type") == Some("tool_result"));
            return json_obj! {
                "working" => true,
                "detail" => if is_tool_result { "Processing tool output" } else { "Thinking" },
                "decisive" => true,
            };
        }
    }

    json_obj! { "working" => false, "decisive" => false }
}

// Desktop Work can leave active_chat_turns empty for the entire turn.
fn work_routes_active(lines: &[String], now: i64, signed_in: i64) -> bool {
    let mut open = HashSet::new();
    for line in lines {
        let Some((stamp, event)) = line.split_once(" info [browser-session-registry] IAB_LIFECYCLE ") else {continue};
        let Some((action, rest)) = event.split_once(" local Work session route conversationId=") else {continue};
        let Some(id) = rest.split_whitespace().next() else {continue};
        let Some(at) = parse_date_ms(stamp) else {continue};
        if at < signed_in || !(0..=3600000).contains(&(now - at)) {continue}
        match action {
            "prepared" => {open.insert(id);}
            "canceled" => {open.remove(id);}
            _ => {}
        }
    }
    !open.is_empty()
}

#[cfg(windows)]
fn desktop_work_active(now: i64, signed_in: i64) -> bool {
    let root = user_local_data_root(None).join("Codex/Logs");
    let mut logs = Vec::new();
    for offset in [-1, 0, 1] {
        let (y,m,d) = civil_from_days(now.div_euclid(86400000) + offset);
        let Ok(entries) = fs::read_dir(root.join(format!("{y:04}/{m:02}/{d:02}"))) else {continue};
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str().filter(|n| n.starts_with("codex-desktop-") && n.ends_with(".log")) else {continue};
            let Some(pid) = name.split("-t0-").next().and_then(|s| s.rsplit('-').next()?.parse::<u32>().ok()) else {continue};
            logs.push((entry.path(),pid));
        }
    }
    logs.into_iter().any(|(path,pid)| is_pid_alive(pid) &&
        work_routes_active(&read_tail_lines(&path, 65536), now, signed_in))
}

#[test]
fn desktop_work_routes_clear_and_expire() {
    let stamp = "2026-12-22T16:20:44.642Z";
    let now = parse_date_ms(stamp).unwrap();
    let event = |action: &str| format!("{stamp} info [browser-session-registry] IAB_LIFECYCLE {action} local Work session route conversationId=local-chatgpt:test");
    let mut lines = vec![event("prepared")];
    assert!(work_routes_active(&lines,now,0));
    assert!(!work_routes_active(&lines,now+3600001,0));
    assert!(!work_routes_active(&lines,now+2,now+1));
    lines.push(event("canceled"));
    assert!(!work_routes_active(&lines,now,0));
}

pub fn classify_codex_tail(lines: &[String], mtime_ms: i64, now: i64, stale_ms: i64) -> Json {
    if mtime_ms <= 0 || (now - mtime_ms) > stale_ms {
        return json_obj! { "working" => false, "decisive" => true };
    }
    if lines.is_empty() {
        return json_obj! { "working" => false, "decisive" => false };
    }

    let mut rate_limit_reset_sec: Option<i64> = None;
    let age_ms = now - mtime_ms;
    let mut found: Option<Json> = None;
    for line in lines.iter().rev() {
        let Ok(entry) = Json::parse(line) else {
            continue;
        };
        if !entry.is_object() {
            continue;
        }

        let typ = entry.get_str("type").unwrap_or("");
        if typ == "event_msg" {
            let payload = entry.get("payload");
            let p_type = payload.and_then(|p| p.get_str("type")).unwrap_or("");
            if rate_limit_reset_sec.is_none() && p_type == "token_count" {
                rate_limit_reset_sec = payload
                    .and_then(|p| p.get("rate_limits"))
                    .and_then(|r| r.get("primary"))
                    .and_then(|p| p.get_i64("resets_at"));
            }
            if found.is_some() {
                if rate_limit_reset_sec.is_some() {
                    break;
                }
                continue;
            }
            if CODEX_TERMINAL_EVENTS.contains(&p_type) {
                found = Some(json_obj! { "working" => false, "decisive" => true });
                continue;
            }
            if CODEX_ACTIVE_EVENTS.contains(&p_type) {
                let detail = if p_type.contains("exec")
                    || p_type.contains("patch")
                    || p_type.contains("mcp")
                {
                    "Running tool"
                } else if p_type.contains("reason") {
                    "Reasoning"
                } else {
                    "Working"
                };
                found = Some(json_obj! { "working" => true, "detail" => detail, "decisive" => true });
                continue;
            }
            continue;
        }

        if found.is_some() {
            continue;
        }

        if typ == "response_item" {
            let payload = entry.get("payload");
            let p_type = payload.and_then(|p| p.get_str("type")).unwrap_or("");
            let role = payload.and_then(|p| p.get_str("role")).unwrap_or("");
            if p_type == "message" && role == "assistant" {
                if age_ms <= 20_000 {
                    found = Some(json_obj! { "working" => true, "detail" => "Generating", "decisive" => true });
                }
                // If > 20s old, keep scanning backward to distinguish an in-progress turn
                // (open task_started) from a completed one (task_complete).
                continue;
            }
            if matches!(
                p_type,
                "function_call"
                    | "function_call_output"
                    | "custom_tool_call"
                    | "custom_tool_call_output"
            ) {
                found = Some(json_obj! { "working" => true, "detail" => "Running tool", "decisive" => true });
                continue;
            }
            if p_type == "reasoning" {
                found = Some(json_obj! { "working" => true, "detail" => "Reasoning", "decisive" => true });
                continue;
            }
            found = Some(json_obj! { "working" => true, "detail" => "Working", "decisive" => true });
            continue;
        }

        if matches!(
            typ,
            "turn_context"
                | "token_usage_record"
                | "world_state"
                | "inter_agent_communication_metadata"
        ) {
            if age_ms <= 45_000 {
                found = Some(json_obj! { "working" => true, "detail" => "Working", "decisive" => true });
            }
            // If > 45s old, continue scanning for an earlier active vs terminal event.
            continue;
        }
    }

    let mut out = found.unwrap_or_else(|| json_obj! { "working" => false, "decisive" => false });
    if let Some(rsec) = rate_limit_reset_sec {
        out.set("rateLimitResetSec", Json::from(rsec));
    }
    out
}

pub fn classify_opencode_message(
    msg_data: &Json,
    updated_ms: i64,
    now: i64,
    stale_ms: i64,
) -> Json {
    if !msg_data.is_object() || updated_ms <= 0 || (now - updated_ms) > stale_ms {
        return json_obj! { "working" => false };
    }
    match msg_data.get_str("role") {
        Some("assistant") => {
            let completed = is_truthy(msg_data.get("time").and_then(|t| t.get("completed")));
            let finish = is_truthy(msg_data.get("finish"));
            if completed || finish {
                json_obj! { "working" => false }
            } else {
                json_obj! { "working" => true, "detail" => "Generating" }
            }
        }
        Some("user") if (now - updated_ms) <= 25_000 => {
            json_obj! { "working" => true, "detail" => "Thinking" }
        }
        _ => json_obj! { "working" => false },
    }
}

pub fn classify_copilot_turn(turn: &Json, now: i64, stale_ms: i64) -> Json {
    if !turn.is_object() {
        return json_obj! { "working" => false };
    }
    let Some(ts_ms) = turn.get("timestamp").and_then(parse_sql_timestamp_ms) else {
        return json_obj! { "working" => false };
    };
    if (now - ts_ms) > stale_ms {
        return json_obj! { "working" => false };
    }
    let has_user = turn
        .get_str("user_message")
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    let has_assistant = turn
        .get_str("assistant_response")
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if has_user && !has_assistant {
        json_obj! { "working" => true, "detail" => "Generating" }
    } else {
        json_obj! { "working" => false }
    }
}

pub fn classify_copilot_events_tail(
    lines: &[String],
    mtime_ms: i64,
    now: i64,
    stale_ms: i64,
) -> Json {
    if mtime_ms <= 0 || (now - mtime_ms) > stale_ms {
        return json_obj! { "working" => false, "decisive" => true };
    }
    if lines.is_empty() {
        return json_obj! { "working" => false, "decisive" => false };
    }

    for line in lines.iter().rev() {
        let Ok(entry) = Json::parse(line) else {
            continue;
        };
        if !entry.is_object() {
            continue;
        }
        let typ = entry.get_str("type").unwrap_or("");
        if COPILOT_TERMINAL_EVENTS.contains(&typ) {
            return json_obj! { "working" => false, "decisive" => true };
        }
        if COPILOT_ACTIVE_EVENTS.contains(&typ) {
            let detail = if typ.starts_with("tool.") {
                "Running tool"
            } else {
                "Working"
            };
            return json_obj! { "working" => true, "detail" => detail, "decisive" => true };
        }
    }
    json_obj! { "working" => false, "decisive" => false }
}

#[derive(Clone, Debug)]
struct AgHubInfo {
    pid: u32,
    csrf_token: String,
    http_port: Option<u16>,
    https_port: Option<u16>,
}

#[derive(Clone)]
struct AgHubQueryResult {
    email: Option<String>,
    hub: AgHubInfo,
    conversations: Vec<Json>,
}

struct HubFileCacheEntry {
    mtime_ms: i64,
    size: u64,
    pid: u32,
    csrf_token: String,
    http_port: Option<u16>,
    https_port: Option<u16>,
    dead: bool,
}

struct ClaudeSessionCacheEntry {
    mtime_ms: i64,
    size: u64,
    pid: u32,
    session_id: String,
    status: String,
    status_updated_at: i64,
    dead: bool,
    last_pid_check_ms: i64,
}

#[derive(Clone)]
struct TailCacheEntry {
    mtime_ms: i64,
    size: u64,
    result: Json,
}

#[derive(Clone)]
struct ClaudeHotFile {
    path: PathBuf,
    mtime_ms: i64,
    session_id: String,
    is_subagent: bool,
}

#[derive(Clone)]
struct CursorHotFile {
    path: PathBuf,
    mtime_ms: i64,
}

struct ClaudeLiveStatus {
    status: String,
    status_updated_at: i64,
}

struct DbCheckCacheEntry {
    mtime_ms: i64,
    size_fp: u64,
    result: Json,
}

#[derive(Clone, Debug)]
struct T3ActiveRun {
    provider_kind: &'static str,
    instance_id: String,
    native_thread_id: Option<String>,
}

fn classify_t3_provider_kind(driver: &str, provider: &str, instance_id: &str) -> Option<&'static str> {
    let d = driver.trim();
    let p = provider.trim();
    let inst = instance_id.trim();
    if d.eq_ignore_ascii_case("antigravity")
        || p.eq_ignore_ascii_case("antigravity")
        || p.starts_with("antigravity_")
        || inst == "antigravity"
        || inst.starts_with("antigravity_")
    {
        return Some("antigravity");
    }
    if d.eq_ignore_ascii_case("codex")
        || p.eq_ignore_ascii_case("codex")
        || p.starts_with("codex_")
        || inst == "codex"
        || inst.starts_with("codex_")
    {
        return Some("codex");
    }
    if d.eq_ignore_ascii_case("claudeAgent")
        || d.eq_ignore_ascii_case("claude")
        || p.eq_ignore_ascii_case("claudeAgent")
        || p.eq_ignore_ascii_case("claude")
        || p.starts_with("claude_")
        || inst.eq_ignore_ascii_case("claudeAgent")
        || inst.starts_with("claude_")
    {
        return Some("claude");
    }
    if d.eq_ignore_ascii_case("opencode")
        || p.eq_ignore_ascii_case("opencode")
        || inst.eq_ignore_ascii_case("opencode")
    {
        return Some("acp:opencode");
    }
    let inst_lower = inst.to_ascii_lowercase();
    let p_lower = p.to_ascii_lowercase();
    if inst_lower.contains("copilot") || p_lower.contains("copilot") {
        return Some("copilot");
    }
    None
}

fn extract_t3_native_thread_id(payload_json: &str) -> Option<String> {
    if payload_json.is_empty() || !payload_json.contains("nativeThreadRef") {
        return None;
    }
    let parsed = Json::parse(payload_json).ok()?;
    parsed
        .get("nativeThreadRef")
        .and_then(|r| r.get_str("nativeId"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn normalize_path_key(p: &Path) -> String {
    let lossy = p.to_string_lossy();
    let raw = strip_win_extended_prefix(&lossy);
    #[cfg(windows)]
    {
        raw.replace('/', "\\").to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        raw.to_string()
    }
}

fn read_codex_auth_account_id(auth_path: &Path) -> Option<String> {
    let parsed = read_json_safe(auth_path)?;
    if let Some(id) = parsed
        .get("tokens")
        .and_then(|t| t.get_str("account_id"))
        .or_else(|| parsed.get_str("accountId"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(id.to_ascii_lowercase());
    }
    for tok in [
        parsed.get("tokens").and_then(|t| t.get_str("id_token")),
        parsed.get("tokens").and_then(|t| t.get_str("access_token")),
        parsed.get_str("access_token"),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(claims) = crate::utils::decode_jwt_payload(tok) {
            if let Some(id) = claims
                .get("https://api.openai.com/auth")
                .and_then(|a| a.get_str("chatgpt_account_id"))
                .or_else(|| claims.get_str("chatgpt_account_id"))
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return Some(id.to_ascii_lowercase());
            }
        }
    }
    None
}

#[derive(Clone, Debug)]
pub struct CodexAccountHint {
    pub account_key: String,
    pub reset_at_sec: Option<i64>,
    pub exhausted: bool,
}

struct WatchedFileList {
    entries: Vec<(PathBuf, i64)>,
}

impl WatchedFileList {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    fn record(&mut self, full_path: PathBuf) {
        let now = now_ms();
        if let Some(pos) = self.entries.iter().position(|(p, _)| *p == full_path) {
            self.entries.remove(pos);
        }
        self.entries.push((full_path, now));
        if self.entries.len() > 32 {
            self.entries.remove(0);
        }
    }

    fn prune_and_keys(&mut self, now: i64) -> Vec<PathBuf> {
        self.entries.retain(|(_, ts)| (now - *ts) <= HOT_WATCH_TTL_MS);
        self.entries.iter().map(|(p, _)| p.clone()).collect()
    }
}

pub struct ActivityTracker {
    home_dir: PathBuf,
    custom_home: bool,
    cached_ag_hubs: Vec<AgHubInfo>,
    hub_file_cache: HashMap<PathBuf, HubFileCacheEntry>,
    dead_pids: HashSet<u32>,
    last_ag_rpc_at: i64,
    last_ag_rpc_results: Vec<AgHubQueryResult>,
    last_ag_rpc_working: bool,
    last_ag_db_fp: (i64, u64, i64, u64),
    t3_profiles: HashMap<String, String>,
    ag_cli_account: Option<String>,
    ag_cli_oauth_cache: (i64, Option<String>),
    last_ag_hub_scan: i64,

    // Hot-file & directory caches to keep polling near-zero CPU/IO
    tail_scratch: Vec<u8>,
    tail_cache: HashMap<PathBuf, TailCacheEntry>,
    tail_cache_order: Vec<PathBuf>,
    claude_session_cache: HashMap<PathBuf, ClaudeSessionCacheEntry>,
    seen_live_claude_ids: HashSet<String>,
    claude_hot_files: Vec<ClaudeHotFile>,
    last_claude_scan: i64,
    cursor_hot_files: Vec<CursorHotFile>,
    last_cursor_scan: i64,
    codex_dir_files: Vec<PathBuf>,
    last_codex_dir_scan: i64,
    codex_thread_paths: Vec<PathBuf>,
    codex_path_accounts: HashMap<String, String>,
    codex_id_accounts: HashMap<String, String>,
    codex_account_hints: Vec<CodexAccountHint>,
    last_codex_state_fp: (i64, u64),
    last_codex_state_read_ms: i64,
    codex_auth_cache: (i64, u64, Option<String>),
    copilot_event_files: Vec<PathBuf>,
    last_copilot_dir_scan: i64,
    db_check_cache: HashMap<String, DbCheckCacheEntry>,
    t3_poll_cache: Option<(i64, Vec<T3ActiveRun>)>,
    t3_disk_ag_profiles: HashMap<String, (i64, Option<String>)>,
    t3_codex_instance_accounts: HashMap<String, (i64, Option<String>)>,

    // Real-time watcher hint tracking (zero thread-per-event spawning)
    watched_claude_files: Arc<Mutex<WatchedFileList>>,
    watched_codex_files: Arc<Mutex<WatchedFileList>>,
    watched_cursor_files: Arc<Mutex<WatchedFileList>>,
    hinted_providers: Arc<Mutex<HashSet<&'static str>>>,
    watchers: Vec<DirWatcher>,
    disposed: Arc<AtomicBool>,
}

impl ActivityTracker {
    pub fn new(home_dir_opt: Option<PathBuf>) -> Self {
        let custom_home = home_dir_opt.is_some();
        Self {
            home_dir: home_dir_opt.unwrap_or_else(home_dir),
            custom_home,
            cached_ag_hubs: Vec::new(),
            hub_file_cache: HashMap::new(),
            dead_pids: HashSet::new(),
            last_ag_rpc_at: 0,
            last_ag_rpc_results: Vec::new(),
            last_ag_rpc_working: false,
            last_ag_db_fp: (0, 0, 0, 0),
            t3_profiles: HashMap::new(),
            ag_cli_account: None,
            ag_cli_oauth_cache: (0, None),
            last_ag_hub_scan: 0,
            tail_scratch: Vec::new(),
            tail_cache: HashMap::new(),
            tail_cache_order: Vec::new(),
            claude_session_cache: HashMap::new(),
            seen_live_claude_ids: HashSet::new(),
            claude_hot_files: Vec::new(),
            last_claude_scan: 0,
            cursor_hot_files: Vec::new(),
            last_cursor_scan: 0,
            codex_dir_files: Vec::new(),
            last_codex_dir_scan: 0,
            codex_thread_paths: Vec::new(),
            codex_path_accounts: HashMap::new(),
            codex_id_accounts: HashMap::new(),
            codex_account_hints: Vec::new(),
            last_codex_state_fp: (0, 0),
            last_codex_state_read_ms: 0,
            codex_auth_cache: (0, 0, None),
            copilot_event_files: Vec::new(),
            last_copilot_dir_scan: 0,
            db_check_cache: HashMap::new(),
            t3_poll_cache: None,
            t3_disk_ag_profiles: HashMap::new(),
            t3_codex_instance_accounts: HashMap::new(),
            watched_claude_files: Arc::new(Mutex::new(WatchedFileList::new())),
            watched_codex_files: Arc::new(Mutex::new(WatchedFileList::new())),
            watched_cursor_files: Arc::new(Mutex::new(WatchedFileList::new())),
            hinted_providers: Arc::new(Mutex::new(HashSet::new())),
            watchers: Vec::new(),
            disposed: Arc::new(AtomicBool::new(false)),
        }
    }

    fn dir_rescan_ms(&self) -> i64 {
        if self.watchers.is_empty() {
            DIR_RESCAN_UNWATCHED_MS
        } else {
            DIR_RESCAN_WATCHED_MS
        }
    }

    pub fn take_hinted_providers(&self) -> Vec<&'static str> {
        if let Ok(mut set) = self.hinted_providers.lock() {
            set.drain().collect()
        } else {
            Vec::new()
        }
    }

    fn record_hint(
        hinted: &Arc<Mutex<HashSet<&'static str>>>,
        disposed: &Arc<AtomicBool>,
        provider: &'static str,
        on_hint: &Arc<dyn Fn() + Send + Sync>,
    ) {
        if disposed.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut set) = hinted.lock() {
            set.insert(provider);
        }
        on_hint();
    }

    fn add_watcher<F>(&mut self, dir_path: &Path, recursive: bool, on_event: F)
    where
        F: Fn(&str) + Send + 'static,
    {
        if !dir_path.exists() {
            return;
        }
        if let Some(watcher) = watch_dir(dir_path.to_path_buf(), recursive, move |rel: &str| {
            if !rel.is_empty() {
                on_event(rel);
            }
        }) {
            self.watchers.push(watcher);
        }
    }

    pub fn start_watchers(&mut self, on_hint: Arc<dyn Fn() + Send + Sync>) {
        self.dispose();
        self.disposed = Arc::new(AtomicBool::new(false));
        if let Ok(mut set) = self.hinted_providers.lock() {
            set.clear();
        }

        let supports_recursive = cfg!(windows) || cfg!(target_os = "macos") || cfg!(target_os = "linux");

        if supports_recursive {
            let claude_proj = self.home_dir.join(".claude").join("projects");
            {
                let base = claude_proj.clone();
                let watched = Arc::clone(&self.watched_claude_files);
                let hinted = Arc::clone(&self.hinted_providers);
                let disposed = Arc::clone(&self.disposed);
                let cb = Arc::clone(&on_hint);
                self.add_watcher(&claude_proj, true, move |rel| {
                    if rel.ends_with(".jsonl") {
                        if let Ok(mut list) = watched.lock() {
                            list.record(base.join(rel));
                        }
                        Self::record_hint(&hinted, &disposed, "claude", &cb);
                    }
                });
            }

            let codex_sessions = self.home_dir.join(".codex").join("sessions");
            {
                let base = codex_sessions.clone();
                let watched = Arc::clone(&self.watched_codex_files);
                let hinted = Arc::clone(&self.hinted_providers);
                let disposed = Arc::clone(&self.disposed);
                let cb = Arc::clone(&on_hint);
                self.add_watcher(&codex_sessions, true, move |rel| {
                    if rel.ends_with(".jsonl") {
                        if let Ok(mut list) = watched.lock() {
                            list.record(base.join(rel));
                        }
                        Self::record_hint(&hinted, &disposed, "codex", &cb);
                    }
                });
            }

            let cursor_proj = self.home_dir.join(".cursor").join("projects");
            {
                let base = cursor_proj.clone();
                let watched = Arc::clone(&self.watched_cursor_files);
                let hinted = Arc::clone(&self.hinted_providers);
                let disposed = Arc::clone(&self.disposed);
                let cb = Arc::clone(&on_hint);
                self.add_watcher(&cursor_proj, true, move |rel| {
                    if rel.ends_with(".jsonl") {
                        if let Ok(mut list) = watched.lock() {
                            list.record(base.join(rel));
                        }
                        Self::record_hint(&hinted, &disposed, "cursor", &cb);
                    }
                });
            }
        }

        // Watch SQLite WAL directories for instant Codex, Antigravity, Copilot, OpenCode, and T3 Code updates
        {
            let dir = self.home_dir.join(".codex").join("sqlite");
            let hinted = Arc::clone(&self.hinted_providers);
            let disposed = Arc::clone(&self.disposed);
            let cb = Arc::clone(&on_hint);
            self.add_watcher(&dir, false, move |name| {
                if name.starts_with("codex.db") {
                    Self::record_hint(&hinted, &disposed, "codex", &cb);
                }
            });
        }
        {
            let dir = self.home_dir.join(".codex");
            let hinted = Arc::clone(&self.hinted_providers);
            let disposed = Arc::clone(&self.disposed);
            let cb = Arc::clone(&on_hint);
            self.add_watcher(&dir, false, move |name| {
                if name.starts_with("state_5.sqlite") {
                    Self::record_hint(&hinted, &disposed, "codex", &cb);
                }
            });
        }
        {
            let dir = self.home_dir.join(".t3").join("userdata");
            let hinted = Arc::clone(&self.hinted_providers);
            let disposed = Arc::clone(&self.disposed);
            let cb = Arc::clone(&on_hint);
            self.add_watcher(&dir, false, move |name| {
                if name.starts_with("statev2.sqlite") {
                    if disposed.load(Ordering::Acquire) {
                        return;
                    }
                    if let Ok(mut set) = hinted.lock() {
                        for prov in ["antigravity", "codex", "claude", "copilot", "acp:opencode"] {
                            set.insert(prov);
                        }
                    }
                    cb();
                }
            });
        }
        {
            let dir = self.home_dir.join(".gemini").join("antigravity");
            let hinted = Arc::clone(&self.hinted_providers);
            let disposed = Arc::clone(&self.disposed);
            let cb = Arc::clone(&on_hint);
            self.add_watcher(&dir, false, move |name| {
                if name.starts_with("conversation_summaries.db")
                    || name == "agyhub_summaries_proto.pb"
                {
                    Self::record_hint(&hinted, &disposed, "antigravity", &cb);
                }
            });
        }
        {
            let dir = self.home_dir.join(".gemini").join("antigravity-cli");
            let hinted = Arc::clone(&self.hinted_providers);
            let disposed = Arc::clone(&self.disposed);
            let cb = Arc::clone(&on_hint);
            self.add_watcher(&dir, false, move |name| {
                if name.starts_with("conversation_summaries.db")
                    || name == "jetbox_summaries_proto.pb"
                {
                    Self::record_hint(&hinted, &disposed, "antigravity", &cb);
                }
            });
        }
        {
            let dir = self.home_dir.join(".copilot");
            let hinted = Arc::clone(&self.hinted_providers);
            let disposed = Arc::clone(&self.disposed);
            let cb = Arc::clone(&on_hint);
            self.add_watcher(&dir, false, move |name| {
                if name.starts_with("session-store.db") {
                    Self::record_hint(&hinted, &disposed, "copilot", &cb);
                }
            });
        }
        {
            let dir = self
                .home_dir
                .join(".local")
                .join("share")
                .join("opencode");
            let hinted = Arc::clone(&self.hinted_providers);
            let disposed = Arc::clone(&self.disposed);
            let cb = Arc::clone(&on_hint);
            self.add_watcher(&dir, false, move |name| {
                if name.starts_with("opencode.db") {
                    Self::record_hint(&hinted, &disposed, "acp:opencode", &cb);
                }
            });
        }
    }

    pub fn dispose(&mut self) {
        self.disposed.store(true, Ordering::Release);
        self.watchers.clear();
        if let Ok(mut set) = self.hinted_providers.lock() {
            set.clear();
        }
    }

    pub fn set_t3_profiles(&mut self, profiles: HashMap<String, String>) {
        self.t3_profiles = profiles;
        self.t3_poll_cache = None;
    }

    pub fn set_ag_cli_account(&mut self, email: Option<String>) {
        self.ag_cli_account = email
            .map(|e| e.trim().to_ascii_lowercase())
            .filter(|e| e.contains('@'));
    }

    pub fn set_codex_accounts(&mut self, hints: Vec<CodexAccountHint>) {
        self.codex_account_hints = hints
            .into_iter()
            .filter(|h| !h.account_key.trim().is_empty())
            .map(|mut h| {
                h.account_key = h.account_key.trim().to_ascii_lowercase();
                h
            })
            .collect();
    }

    fn is_codex_account_exhausted(&self, key: &str) -> bool {
        self.codex_account_hints
            .iter()
            .any(|h| h.account_key.eq_ignore_ascii_case(key) && h.exhausted)
    }

    fn match_codex_account_by_reset(&self, reset_sec: i64) -> Option<String> {
        let mut matched: Option<&str> = None;
        for h in &self.codex_account_hints {
            if h.exhausted {
                continue;
            }
            if let Some(rs) = h.reset_at_sec {
                if (rs - reset_sec).abs() <= 15 {
                    if matched.is_some() {
                        return None; // ambiguous
                    }
                    matched = Some(h.account_key.as_str());
                }
            }
        }
        matched.map(str::to_string)
    }

    fn get_cached_tail<F>(&mut self, file_path: &Path, st: FileStat, classifier: F) -> Json
    where
        F: Fn(&[String]) -> Json,
    {
        if let Some(hit) = self.tail_cache.get(file_path) {
            if hit.mtime_ms == st.mtime_ms && hit.size == st.size {
                return hit.result.clone();
            }
        }
        let mut lines = read_tail_lines_with_buf(file_path, TAIL_READ_BYTES, &mut self.tail_scratch);
        let mut result = classifier(&lines);
        if result.get_bool("decisive") != Some(true) && (st.size as usize) > TAIL_READ_BYTES {
            lines =
                read_tail_lines_with_buf(file_path, TAIL_FALLBACK_BYTES, &mut self.tail_scratch);
            result = classifier(&lines);
        }
        let key = file_path.to_path_buf();
        if !self.tail_cache.contains_key(&key) {
            self.tail_cache_order.push(key.clone());
        }
        self.tail_cache.insert(
            key,
            TailCacheEntry {
                mtime_ms: st.mtime_ms,
                size: st.size,
                result: result.clone(),
            },
        );
        if self.tail_cache.len() > 96 && !self.tail_cache_order.is_empty() {
            let oldest = self.tail_cache_order.remove(0);
            self.tail_cache.remove(&oldest);
        }
        result
    }

    fn get_antigravity_daemon_dirs(&self) -> Vec<PathBuf> {
        let mut candidates = vec![
            self.home_dir
                .join(".gemini")
                .join("antigravity")
                .join("daemon"),
            self.home_dir.join(".antigravity").join("daemon"),
        ];
        if !self.custom_home {
            let user_profile = std::env::var("USERPROFILE")
                .ok()
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| self.home_dir.clone());
            let local_app = user_local_data_root(None);
            let app_data = user_config_root(None);
            candidates.extend([
                user_profile
                    .join(".gemini")
                    .join("antigravity")
                    .join("daemon"),
                local_app.join("Antigravity").join("daemon"),
                local_app.join("antigravity").join("daemon"),
                app_data.join("Antigravity").join("daemon"),
                app_data.join("antigravity").join("daemon"),
            ]);
        }

        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for d in candidates {
            if seen.insert(d.clone()) && d.exists() {
                out.push(d);
            }
        }
        out
    }

    fn find_live_antigravity_hubs(&mut self) -> Vec<AgHubInfo> {
        use crate::core::providers::antigravity::{
            hub_port_might_be_listening, parse_hub_filename_port,
        };

        let mut raw_files: Vec<(String, PathBuf)> = Vec::new();
        for dir in self.get_antigravity_daemon_dirs() {
            let Ok(read_dir) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in read_dir.flatten() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if !name_str.starts_with("hub_") || !name_str.ends_with(".json") {
                    continue;
                }
                raw_files.push((name_str.into_owned(), entry.path()));
            }
        }
        if raw_files.is_empty() {
            self.hub_file_cache.clear();
            return Vec::new();
        }

        // Fetch listening TCP ports once and pre-filter `hub_<port>.json` BEFORE stat/read/OpenProcess.
        let listening = get_listening_tcp_port_pids();
        let port_owned_by = |port: u16, pid: u32| -> bool {
            match &listening {
                Some(map) => map.get(&port).map(|pids| pids.contains(&pid)).unwrap_or(false),
                None => true,
            }
        };

        let mut entries: Vec<(i64, AgHubInfo)> = Vec::new();
        let mut seen_paths: HashSet<PathBuf> = HashSet::with_capacity(raw_files.len());

        for (name_str, full) in raw_files {
            seen_paths.insert(full.clone());
            if let (Some(port), Some(map)) = (parse_hub_filename_port(&name_str), &listening) {
                if !hub_port_might_be_listening(port, map) {
                    continue;
                }
            }
            let Some(st) = stat_safe(&full) else {
                continue;
            };

            let (pid, csrf, hp, hsp) = if let Some(cached) = self.hub_file_cache.get_mut(&full) {
                if cached.mtime_ms == st.mtime_ms && cached.size == st.size {
                    if cached.dead || self.dead_pids.contains(&cached.pid) {
                        cached.dead = true;
                        continue;
                    }
                    if !is_pid_alive(cached.pid) {
                        cached.dead = true;
                        if self.dead_pids.len() >= 256 {
                            self.dead_pids.clear();
                        }
                        self.dead_pids.insert(cached.pid);
                        continue;
                    }
                    (
                        cached.pid,
                        cached.csrf_token.clone(),
                        cached.http_port,
                        cached.https_port,
                    )
                } else {
                    let Some(data) = read_json_safe(&full) else {
                        continue;
                    };
                    let Some(csrf) = data
                        .get_str("csrfToken")
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                    else {
                        continue;
                    };
                    let Some(pid) = data.get_i64("pid").filter(|&p| p > 0).map(|p| p as u32) else {
                        continue;
                    };
                    let http_port = data
                        .get_i64("httpPort")
                        .filter(|&p| p > 0 && p <= 65535)
                        .map(|p| p as u16);
                    let https_port = data
                        .get_i64("httpsPort")
                        .filter(|&p| p > 0 && p <= 65535)
                        .map(|p| p as u16);
                    let dead = self.dead_pids.contains(&pid) || !is_pid_alive(pid);
                    if dead {
                        if self.dead_pids.len() >= 256 {
                            self.dead_pids.clear();
                        }
                        self.dead_pids.insert(pid);
                    }
                    *cached = HubFileCacheEntry {
                        mtime_ms: st.mtime_ms,
                        size: st.size,
                        pid,
                        csrf_token: csrf.clone(),
                        http_port,
                        https_port,
                        dead,
                    };
                    if dead {
                        continue;
                    }
                    (pid, csrf, http_port, https_port)
                }
            } else {
                let Some(data) = read_json_safe(&full) else {
                    continue;
                };
                let Some(csrf) = data
                    .get_str("csrfToken")
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                else {
                    continue;
                };
                let Some(pid) = data.get_i64("pid").filter(|&p| p > 0).map(|p| p as u32) else {
                    continue;
                };
                let http_port = data
                    .get_i64("httpPort")
                    .filter(|&p| p > 0 && p <= 65535)
                    .map(|p| p as u16);
                let https_port = data
                    .get_i64("httpsPort")
                    .filter(|&p| p > 0 && p <= 65535)
                    .map(|p| p as u16);
                let dead = self.dead_pids.contains(&pid) || !is_pid_alive(pid);
                if dead {
                    if self.dead_pids.len() >= 256 {
                        self.dead_pids.clear();
                    }
                    self.dead_pids.insert(pid);
                }
                self.hub_file_cache.insert(
                    full,
                    HubFileCacheEntry {
                        mtime_ms: st.mtime_ms,
                        size: st.size,
                        pid,
                        csrf_token: csrf.clone(),
                        http_port,
                        https_port,
                        dead,
                    },
                );
                if dead {
                    continue;
                }
                (pid, csrf, http_port, https_port)
            };

            let http_port = hp.filter(|&p| port_owned_by(p, pid));
            let https_port = hsp.filter(|&p| port_owned_by(p, pid));
            if http_port.is_none() && https_port.is_none() {
                continue;
            }
            entries.push((
                st.mtime_ms,
                AgHubInfo {
                    pid,
                    csrf_token: csrf,
                    http_port,
                    https_port,
                },
            ));
        }
        self.hub_file_cache.retain(|p, _| seen_paths.contains(p));
        entries.sort_by(|a, b| b.0.cmp(&a.0));
        entries.into_iter().map(|(_, h)| h).collect()
    }

    fn query_antigravity_hub(&self, hub: &AgHubInfo, db_active: bool) -> Option<AgHubQueryResult> {
        let mut attempts: Vec<(u16, bool)> = Vec::new();
        if let Some(p) = hub.http_port {
            attempts.push((p, false));
        }
        if let Some(p) = hub.https_port {
            attempts.push((p, true));
        }

        let list_body = json_obj! {
            "pageSize" => 25i64,
            "includeArchived" => false,
        };

        for (port, use_https) in attempts {
            let scheme = if use_https { "https" } else { "http" };
            let url = format!("{}://127.0.0.1:{}{}", scheme, port, RPC_CONVERSATIONS_PATH);
            let headers = [
                ("Content-Type", "application/json"),
                ("Connect-Protocol-Version", "1"),
                ("x-antigravity-csrf-token", hub.csrf_token.as_str()),
                ("x-codeium-csrf-token", hub.csrf_token.as_str()),
            ];
            let res = json_request("POST", &url, &headers, Some(&list_body), 650, false);
            if !res.ok {
                continue;
            }
            let parsed = res.json();
            let Some(convs) = parsed
                .as_ref()
                .and_then(|j| j.get("conversations"))
                .and_then(|c| c.as_array())
                .map(|a| a.to_vec())
            else {
                continue;
            };

            // Signing out and back in does not necessarily restart the daemon.
            // Resolve identity alongside each active sample, never from a PID.
            let mut email = None;
            if db_active || classify_antigravity_conversations(&convs).get_bool("working") == Some(true) {
                let user_url = format!("{}://127.0.0.1:{}{}", scheme, port, RPC_USER_STATUS_PATH);
                let user_body = json_obj! {
                    "metadata" => json_obj! {
                        "ideName" => "antigravity",
                        "extensionName" => "live-usage-watch",
                        "locale" => "en",
                    },
                };
                let response = json_request("POST", &user_url, &headers, Some(&user_body), 650, false);
                if response.ok {
                    email = response.json()
                        .as_ref()
                        .and_then(|j| j.get("userStatus"))
                        .and_then(|u| u.get_str("email"))
                        .map(str::trim)
                        .filter(|s| s.contains('@'))
                        .map(str::to_ascii_lowercase);
                }
            }

            return Some(AgHubQueryResult {
                email,
                hub: AgHubInfo {
                    pid: hub.pid,
                    csrf_token: hub.csrf_token.clone(),
                    http_port: if use_https { None } else { Some(port) },
                    https_port: if use_https { Some(port) } else { None },
                },
                conversations: convs,
            });
        }
        None
    }

    fn check_antigravity_summary_db(&mut self, cache_key: &str, db_path: &Path, now: i64) -> Json {
        let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
        let (latest_mtime, size_fp) = newest_mtime_and_size_fp(&[db_path.to_path_buf(), wal_path]);
        if latest_mtime == 0 || (now - latest_mtime) > AG_DB_STALE_MS {
            return json_obj! { "working" => false };
        }

        if let Some(cached) = self.db_check_cache.get(cache_key) {
            if cached.mtime_ms == latest_mtime && cached.size_fp == size_fp {
                if cached.result.get_bool("working") == Some(true)
                    && (now - latest_mtime) > AG_DB_STALE_MS
                {
                    return json_obj! { "working" => false };
                }
                return cached.result.clone();
            }
        }

        let mut result = json_obj! { "working" => false };
        if let Some(db) = SqliteDb::open_readonly(db_path) {
            let sql = "SELECT status, not_fully_idle, killed, nesting_depth, last_modified_time \
                       FROM conversation_summaries \
                       WHERE killed = 0 \
                         AND (status IN ('CASCADE_RUN_STATUS_RUNNING', 'CASCADE_RUN_STATUS_CANCELLING') \
                              OR not_fully_idle = 1) \
                       ORDER BY last_modified_time DESC \
                       LIMIT 25";
            if let Ok(rows) = db.query_rows(sql, &[]) {
                let json_rows: Vec<Json> = rows.iter().map(|r| sql_row_to_json(r)).collect();
                result = classify_antigravity_summary_rows(&json_rows, now, AG_DB_STALE_MS);
            }
        }

        self.db_check_cache.insert(
            cache_key.to_string(),
            DbCheckCacheEntry {
                mtime_ms: latest_mtime,
                size_fp,
                result: result.clone(),
            },
        );
        result
    }

    fn get_antigravity_cli_oauth_email(&mut self) -> Option<String> {
        let tok_path = self
            .home_dir
            .join(".gemini")
            .join("antigravity-cli")
            .join("antigravity-oauth-token");
        let Some(st) = stat_safe(&tok_path) else {
            self.ag_cli_oauth_cache = (0, None);
            return None;
        };
        if self.ag_cli_oauth_cache.0 == st.mtime_ms {
            return self.ag_cli_oauth_cache.1.clone();
        }
        let email = read_json_safe(&tok_path).and_then(|parsed| {
            parsed
                .get_str("id_token_email")
                .or_else(|| parsed.get_str("email"))
                .map(str::trim)
                .filter(|s| s.contains('@'))
                .map(|s| s.to_ascii_lowercase())
        });
        self.ag_cli_oauth_cache = (st.mtime_ms, email.clone());
        email
    }

    fn unique_hub_email(live_responding: &[AgHubQueryResult]) -> Option<String> {
        let first = live_responding.first()?.email.as_ref()?;
        live_responding.iter()
            .all(|r| r.email.as_ref() == Some(first))
            .then(|| first.clone())
    }

    fn resolve_antigravity_cli_account(&mut self) -> Option<String> {
        // A unified session file can survive a switch to another IDE account.
        // Use only the CLI identity reported by the CLI or provider.
        self.get_antigravity_cli_oauth_email().or_else(|| self.ag_cli_account.clone())
    }

    fn merge_antigravity_hub_results(
        &mut self,
        live_responding: &[AgHubQueryResult],
        now: i64,
    ) -> Json {
        let mut all_convs: HashMap<String, Json> = HashMap::new();
        let mut active_accounts: Vec<String> = Vec::new();
        let mut seen_accounts: HashSet<String> = HashSet::new();

        for r in live_responding {
            let hub_res = classify_antigravity_conversations(&r.conversations);
            if hub_res.get_bool("working") == Some(true) {
                if let Some(ref email) = r.email {
                    if seen_accounts.insert(email.clone()) {
                        active_accounts.push(email.clone());
                    }
                }
            }
            for c in &r.conversations {
                if let Some(id) = c.get_str("id") {
                    all_convs.insert(id.to_string(), c.clone());
                }
            }
        }

        let conv_list: Vec<Json> = all_convs.into_values().collect();
        let rpc_res = classify_antigravity_conversations(&conv_list);

        let ide_db_path = self
            .home_dir
            .join(".gemini")
            .join("antigravity")
            .join("conversation_summaries.db");
        let ide_db_res = self.check_antigravity_summary_db("antigravity_ide_db", &ide_db_path, now);

        let cli_db_path = self
            .home_dir
            .join(".gemini")
            .join("antigravity-cli")
            .join("conversation_summaries.db");
        let cli_db_res = self.check_antigravity_summary_db("antigravity_cli_db", &cli_db_path, now);

        let rpc_working = rpc_res.get_bool("working") == Some(true);
        let ide_db_working = ide_db_res.get_bool("working") == Some(true);
        let cli_db_working = cli_db_res.get_bool("working") == Some(true);

        let unique_ide_email = Self::unique_hub_email(live_responding);
        if ide_db_working && active_accounts.is_empty() {
            if let Some(ref pe) = unique_ide_email {
                if seen_accounts.insert(pe.clone()) {
                    active_accounts.push(pe.clone());
                }
            }
        }

        if cli_db_working {
            if let Some(cli_email) = self.resolve_antigravity_cli_account() {
                if seen_accounts.insert(cli_email.clone()) {
                    active_accounts.push(cli_email);
                }
            }
        }

        let ide_count = if rpc_working || ide_db_working {
            let rpc_c = if rpc_working {
                rpc_res.get_i64("activeCount").unwrap_or(1)
            } else {
                0
            };
            let db_c = if ide_db_working {
                ide_db_res.get_i64("activeCount").unwrap_or(1)
            } else {
                0
            };
            rpc_c.max(db_c)
        } else {
            0
        };
        let cli_count = if cli_db_working {
            cli_db_res.get_i64("activeCount").unwrap_or(1)
        } else {
            0
        };
        let total_count = ide_count + cli_count;

        if total_count == 0 {
            return json_obj! { "working" => false };
        }

        let detail = if total_count > 1 {
            format!("{} active runs", total_count)
        } else if rpc_working {
            rpc_res
                .get_str("detail")
                .unwrap_or("Agent running")
                .to_string()
        } else if ide_db_working {
            ide_db_res
                .get_str("detail")
                .unwrap_or("Agent running")
                .to_string()
        } else {
            cli_db_res
                .get_str("detail")
                .unwrap_or("Agent running")
                .to_string()
        };

        let mut out = json_obj! {
            "working" => true,
            "activeCount" => total_count,
            "detail" => detail,
        };
        // Explicitly empty keys mean the provider is busy but the identity is unknown.
        out.set("activeAccountKeys", Json::from(active_accounts));
        out
    }

    fn get_t3_active_runs(&mut self, now: i64) -> Vec<T3ActiveRun> {
        if let Some((cached_at, ref runs)) = self.t3_poll_cache {
            if cached_at == now {
                return runs.clone();
            }
        }

        let file = self
            .home_dir
            .join(".t3")
            .join("userdata")
            .join("statev2.sqlite");
        let wal = PathBuf::from(format!("{}-wal", file.display()));
        let (mtime, _) = newest_mtime_and_size_fp(&[file.clone(), wal]);
        if mtime == 0 || (now - mtime) > T3_DB_MAX_IDLE_MS {
            self.t3_poll_cache = Some((now, Vec::new()));
            return Vec::new();
        }
        let db_recent = (now - mtime) <= AG_DB_STALE_MS;

        let Some(db) = SqliteDb::open_readonly(&file) else {
            return self
                .t3_poll_cache
                .as_ref()
                .map(|(_, runs)| runs.clone())
                .unwrap_or_default();
        };

        let turns_sql = "SELECT COALESCE(p.driver, '') AS driver, \
                                COALESCE(p.provider, '') AS provider, \
                                COALESCE(p.provider_instance_id, '') AS instance, \
                                p.provider_thread_id AS thread_id, \
                                COALESCE(p.payload_json, '') AS thread_payload, \
                                t.status AS status, \
                                COALESCE(t.started_at, '') AS started_at, \
                                COALESCE(p.updated_at, '') AS updated_at \
                         FROM orchestration_v2_projection_provider_turns t \
                         JOIN orchestration_v2_projection_provider_threads p \
                           ON p.provider_thread_id = t.provider_thread_id \
                         WHERE t.status IN ('starting', 'running', 'waiting') \
                           AND t.completed_at IS NULL";
        let turns_fallback_sql = "SELECT COALESCE(p.driver, '') AS driver, \
                                         '' AS provider, \
                                         COALESCE(p.provider_instance_id, '') AS instance, \
                                         p.provider_thread_id AS thread_id, \
                                         '' AS thread_payload, \
                                         t.status AS status, \
                                         '' AS started_at, \
                                         '' AS updated_at \
                                  FROM orchestration_v2_projection_provider_turns t \
                                  JOIN orchestration_v2_projection_provider_threads p \
                                    ON p.provider_thread_id = t.provider_thread_id \
                                  WHERE t.status IN ('starting', 'running', 'waiting') \
                                    AND t.completed_at IS NULL";

        let mut runs: Vec<T3ActiveRun> = Vec::new();
        let mut seen_keys: HashSet<(&'static str, String, String)> = HashSet::new();
        let mut waiting_threads: HashSet<String> = HashSet::new();

        let is_row_fresh = |row: &[(String, SqlValue)]| -> bool {
            let started_ms = SqliteDb::row_get(row, "started_at")
                .map(sql_value_to_json)
                .and_then(|v| parse_sql_timestamp_ms(&v))
                .unwrap_or(0);
            let updated_ms = SqliteDb::row_get(row, "updated_at")
                .map(sql_value_to_json)
                .and_then(|v| parse_sql_timestamp_ms(&v))
                .unwrap_or(0);
            let latest_ts = started_ms.max(updated_ms);
            if latest_ts > 0 {
                if (now - latest_ts) > T3_TURN_MAX_AGE_MS {
                    return false;
                }
                db_recent || (now - latest_ts) <= AG_DB_STALE_MS
            } else {
                db_recent
            }
        };

        let turn_rows = db
            .query_rows(turns_sql, &[])
            .or_else(|_| db.query_rows(turns_fallback_sql, &[]));
        if let Ok(rows) = turn_rows {
            for row in &rows {
                let status = SqliteDb::row_get(row, "status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let thread_id = SqliteDb::row_get(row, "thread_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if status == "waiting" {
                    if !thread_id.is_empty() {
                        waiting_threads.insert(thread_id);
                    }
                    continue;
                }
                if !matches!(status, "starting" | "running") || !is_row_fresh(row) {
                    continue;
                }
                let driver = SqliteDb::row_get(row, "driver")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let provider = SqliteDb::row_get(row, "provider")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let instance_raw = SqliteDb::row_get(row, "instance")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let Some(kind) = classify_t3_provider_kind(driver, provider, instance_raw) else {
                    continue;
                };
                let instance_id = if !instance_raw.is_empty() {
                    instance_raw.to_string()
                } else if !provider.is_empty() {
                    provider.to_string()
                } else {
                    driver.to_string()
                };
                if !seen_keys.insert((kind, instance_id.clone(), thread_id.clone())) {
                    continue;
                }
                let payload = SqliteDb::row_get(row, "thread_payload")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                runs.push(T3ActiveRun {
                    provider_kind: kind,
                    instance_id,
                    native_thread_id: extract_t3_native_thread_id(payload),
                });
            }
        }

        // Also check active runs to cover the startup window before a provider turn is created.
        let runs_sql = "SELECT COALESCE(p.driver, '') AS driver, \
                               COALESCE(r.provider, '') AS provider, \
                               COALESCE(r.provider_instance_id, p.provider_instance_id, r.provider, '') AS instance, \
                               COALESCE(r.provider_thread_id, r.thread_id, '') AS thread_id, \
                               COALESCE(p.payload_json, '') AS thread_payload, \
                               r.status AS status, \
                               COALESCE(r.requested_at, '') AS started_at, \
                               COALESCE(p.updated_at, r.requested_at, '') AS updated_at \
                        FROM orchestration_v2_projection_runs r \
                        LEFT JOIN orchestration_v2_projection_provider_threads p \
                          ON p.provider_thread_id = r.provider_thread_id \
                        WHERE r.status IN ('queued', 'preparing', 'starting', 'running', 'waiting') \
                          AND r.completed_at IS NULL";
        if let Ok(rows) = db.query_rows(runs_sql, &[]) {
            for row in &rows {
                let status = SqliteDb::row_get(row, "status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if !matches!(status, "preparing" | "starting" | "running") || !is_row_fresh(row) {
                    continue;
                }
                let thread_id = SqliteDb::row_get(row, "thread_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if !thread_id.is_empty() && waiting_threads.contains(&thread_id) {
                    continue;
                }
                let driver = SqliteDb::row_get(row, "driver")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let provider = SqliteDb::row_get(row, "provider")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let instance_raw = SqliteDb::row_get(row, "instance")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let Some(kind) = classify_t3_provider_kind(driver, provider, instance_raw) else {
                    continue;
                };
                let instance_id = if !instance_raw.is_empty() {
                    instance_raw.to_string()
                } else if !provider.is_empty() {
                    provider.to_string()
                } else {
                    driver.to_string()
                };
                if !seen_keys.insert((kind, instance_id.clone(), thread_id.clone())) {
                    continue;
                }
                let payload = SqliteDb::row_get(row, "thread_payload")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                runs.push(T3ActiveRun {
                    provider_kind: kind,
                    instance_id,
                    native_thread_id: extract_t3_native_thread_id(payload),
                });
            }
        }

        self.t3_poll_cache = Some((now, runs.clone()));
        runs
    }

    fn resolve_t3_antigravity_account(&mut self, instance_id: &str) -> Option<String> {
        if instance_id.is_empty() {
            return None;
        }
        let h = short_hash(instance_id, 64);
        if let Some(acct_key) = self.t3_profiles.get(&h) {
            return Some(acct_key.clone());
        }
        let sub_dir = self
            .home_dir
            .join(".t3")
            .join("userdata")
            .join("providers")
            .join("antigravity")
            .join(&h);
        let candidates = [
            sub_dir.join("antigravity-acp").join("antigravity-oauth-token"),
            sub_dir
                .join("usage-home")
                .join(".gemini")
                .join("antigravity-cli")
                .join("antigravity-oauth-token"),
        ];
        for tok_path in candidates {
            let Some(st) = stat_safe(&tok_path) else {
                continue;
            };
            if let Some((cached_mtime, cached_email)) = self.t3_disk_ag_profiles.get(&h) {
                if *cached_mtime == st.mtime_ms {
                    if cached_email.is_some() {
                        return cached_email.clone();
                    }
                    continue;
                }
            }
            let email = read_json_safe(&tok_path).and_then(|parsed| {
                parsed
                    .get_str("id_token_email")
                    .or_else(|| parsed.get_str("email"))
                    .map(str::trim)
                    .filter(|s| s.contains('@'))
                    .map(str::to_ascii_lowercase)
            });
            self.t3_disk_ag_profiles.insert(h.clone(), (st.mtime_ms, email.clone()));
            if email.is_some() {
                return email;
            }
        }
        None
    }

    fn resolve_t3_codex_account(
        &mut self,
        instance_id: &str,
        native_thread_id: Option<&str>,
    ) -> Option<String> {
        // 1. Dedicated non-default T3 instance has its own CODEX_HOME / auth.json.
        if !instance_id.is_empty() && instance_id != "codex" {
            let t3_userdata = self.home_dir.join(".t3").join("userdata");
            let mut auth_candidates = Vec::new();
            let prov_root = t3_userdata.join("providers").join("codex");
            for dir_name in [instance_id.to_string(), short_hash(instance_id, 64)] {
                let sub = prov_root.join(dir_name);
                auth_candidates.push(sub.join("auth.json"));
                auth_candidates.push(sub.join(".codex").join("auth.json"));
                auth_candidates.push(sub.join("shadow").join("auth.json"));
            }
            if let Some(settings) = read_json_safe(&t3_userdata.join("settings.json")) {
                if let Some(inst) = settings
                    .get("providerInstances")
                    .and_then(|p| p.get(instance_id))
                {
                    if let Some(val) = inst
                        .get("config")
                        .and_then(|c| c.get_str("codexHome"))
                        .filter(|s| !s.is_empty())
                    {
                        auth_candidates.push(PathBuf::from(val).join("auth.json"));
                    }
                    if let Some(envs) = inst.get("environment").and_then(|e| e.as_array()) {
                        for env_var in envs {
                            if env_var.get_str("name") == Some("CODEX_HOME") {
                                if let Some(val) =
                                    env_var.get_str("value").filter(|s| !s.is_empty())
                                {
                                    auth_candidates.push(PathBuf::from(val).join("auth.json"));
                                }
                            }
                        }
                    }
                }
            }
            for cand in auth_candidates {
                let Some(st) = stat_safe(&cand) else {
                    continue;
                };
                if let Some((cached_mtime, cached_acct)) =
                    self.t3_codex_instance_accounts.get(instance_id)
                {
                    if *cached_mtime == st.mtime_ms {
                        if cached_acct.is_some() {
                            return cached_acct.clone();
                        }
                        continue;
                    }
                }
                let acct = read_codex_auth_account_id(&cand);
                self.t3_codex_instance_accounts
                    .insert(instance_id.to_string(), (st.mtime_ms, acct.clone()));
                if acct.is_some() {
                    return acct;
                }
            }
        }
        // 2. Thread creator_account_id from state_5.sqlite — UNLESS that account is
        //    exhausted (0% limit reached), which happens when a thread is resumed after
        //    switching ~/.codex/auth.json to a healthy account.
        let active_key = self.get_codex_active_account_key();
        if let Some(tid) = native_thread_id {
            if let Some(acct) = self.codex_id_accounts.get(tid) {
                if !self.is_codex_account_exhausted(acct) {
                    return Some(acct.clone());
                }
                if let Some(ak) = active_key.as_ref().filter(|k| !self.is_codex_account_exhausted(k)) {
                    return Some(ak.clone());
                }
            }
        }
        active_key.filter(|k| !self.is_codex_account_exhausted(k))
    }

    fn active_t3_accounts(&mut self, now: i64) -> (Vec<String>, i64) {
        let runs = self.get_t3_active_runs(now);
        let mut keys = Vec::new();
        let mut seen = HashSet::new();
        let mut count = 0i64;
        for run in runs {
            if run.provider_kind != "antigravity" {
                continue;
            }
            count += 1;
            if let Some(acct_key) = self.resolve_t3_antigravity_account(&run.instance_id) {
                if seen.insert(acct_key.clone()) {
                    keys.push(acct_key);
                }
            }
        }
        (keys, count)
    }

    fn check_antigravity_ide(&mut self, now: i64) -> Json {
        let hubs: Vec<AgHubInfo> = self
            .cached_ag_hubs
            .iter()
            .filter(|h| is_pid_alive(h.pid))
            .cloned()
            .collect();

        // Always honor rescan backoff â€” never bypass HUB_RESCAN_EMPTY_MS when hubs.is_empty()!
        let rescan_interval = if hubs.is_empty() {
            HUB_RESCAN_EMPTY_MS
        } else {
            HUB_RESCAN_ACTIVE_MS
        };
        let to_query =
            if self.last_ag_hub_scan == 0 || (now - self.last_ag_hub_scan) >= rescan_interval {
                self.last_ag_hub_scan = now;
                let discovered: Vec<AgHubInfo> = self
                    .find_live_antigravity_hubs()
                    .into_iter()
                    .take(6)
                    .collect();
                if discovered.is_empty() {
                    self.cached_ag_hubs.clear();
                }
                discovered
            } else {
                hubs
            };

        if to_query.is_empty() {
            self.last_ag_rpc_results.clear();
            self.last_ag_rpc_working = false;
            return self.merge_antigravity_hub_results(&[], now);
        }

        // Check local summary DB fingerprints first so we only fire HTTP RPCs on DB change or slow cadence.
        let ide_db = self
            .home_dir
            .join(".gemini")
            .join("antigravity")
            .join("conversation_summaries.db");
        let ide_wal = PathBuf::from(format!("{}-wal", ide_db.display()));
        let cli_db = self
            .home_dir
            .join(".gemini")
            .join("antigravity-cli")
            .join("conversation_summaries.db");
        let cli_wal = PathBuf::from(format!("{}-wal", cli_db.display()));
        let (im, isz) = newest_mtime_and_size_fp(&[ide_db.clone(), ide_wal]);
        let (cm, csz) = newest_mtime_and_size_fp(&[cli_db.clone(), cli_wal]);
        let cur_db_fp = (im, isz, cm, csz);
        let db_changed = cur_db_fp != self.last_ag_db_fp;
        let rpc_interval = if self.last_ag_rpc_working {
            HUB_RPC_ACTIVE_MS
        } else {
            HUB_RPC_IDLE_MS
        };

        // WAL writes during streaming should not force an HTTP request per token.
        let hubs_changed = !to_query.iter().map(|h| (h.pid, &h.csrf_token))
            .eq(self.last_ag_rpc_results.iter().map(|r| (r.hub.pid, &r.hub.csrf_token)));
        let should_rpc = hubs_changed || (db_changed && now - self.last_ag_rpc_at >= 1000)
            || self.last_ag_rpc_at == 0
            || self.last_ag_rpc_results.is_empty()
            || (now - self.last_ag_rpc_at) >= rpc_interval;

        let live_responding = if should_rpc {
            let mut results = Vec::new();
            let db_active = self.check_antigravity_summary_db("antigravity_ide_db", &ide_db, now)
                .get_bool("working") == Some(true)
                || self.check_antigravity_summary_db("antigravity_cli_db", &cli_db, now)
                    .get_bool("working") == Some(true);
            for h in &to_query {
                if let Some(res) = self.query_antigravity_hub(h, db_active) {
                    results.push(res);
                }
            }
            self.cached_ag_hubs = results.iter().map(|r| r.hub.clone()).collect();
            self.last_ag_rpc_at = now;
            self.last_ag_db_fp = cur_db_fp;
            self.last_ag_rpc_working = results.iter().any(|r| {
                classify_antigravity_conversations(&r.conversations).get_bool("working")
                    == Some(true)
            });
            self.last_ag_rpc_results = results.clone();
            results
        } else {
            self.last_ag_rpc_results.clone()
        };

        self.merge_antigravity_hub_results(&live_responding, now)
    }

    pub fn check_antigravity(&mut self, now: i64) -> Json {
        let ide = self.check_antigravity_ide(now);
        let (t3_keys, t3_count) = self.active_t3_accounts(now);
        if t3_count == 0 {
            return ide;
        }
        let mut keys: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        if let Some(arr) = ide.get("activeAccountKeys").and_then(|v| v.as_array()) {
            for k in arr {
                if let Some(s) = k.as_str() {
                    if seen.insert(s.to_string()) {
                        keys.push(s.to_string());
                    }
                }
            }
        }
        for k in &t3_keys {
            if seen.insert(k.clone()) {
                keys.push(k.clone());
            }
        }
        let ide_count = if ide.get_bool("working") == Some(true) {
            ide.get_i64("activeCount").unwrap_or(0)
        } else {
            0
        };
        let active_count = ide_count + t3_count;
        let detail = if active_count == 1 {
            "Agent running".to_string()
        } else {
            format!("{} active runs", active_count)
        };
        json_obj! {
            "working" => true,
            "activeAccountKeys" => keys,
            "activeCount" => active_count,
            "detail" => detail,
        }
    }

    fn get_claude_session_states(
        &mut self,
        now: i64,
    ) -> (HashSet<String>, HashSet<String>, HashMap<String, ClaudeLiveStatus>) {
        let mut live_ids = HashSet::new();
        let mut dead_ids = HashSet::new();
        let mut live_statuses = HashMap::new();

        let sess_dir = self.home_dir.join(".claude").join("sessions");
        let Ok(entries) = fs::read_dir(&sess_dir) else {
            self.claude_session_cache.clear();
            return (live_ids, dead_ids, live_statuses);
        };
        let mut seen_paths: HashSet<PathBuf> = HashSet::new();
        for entry in entries.flatten() {
            let name = entry.file_name();
            if !name.to_string_lossy().ends_with(".json") {
                continue;
            }
            let path = entry.path();
            seen_paths.insert(path.clone());
            let Some(st) = stat_safe(&path) else {
                continue;
            };

            let cache_hit = self.claude_session_cache.get_mut(&path).and_then(|c| {
                let same_file = c.mtime_ms == st.mtime_ms && c.size == st.size;
                // Re-read files modified within the last 50ms to handle rapid same-size rewrites.
                if same_file && (c.dead || (now - st.mtime_ms).abs() >= 50) {
                    if !c.dead && (now - c.last_pid_check_ms) >= PID_RECHECK_MS {
                        c.last_pid_check_ms = now;
                        if !is_pid_alive(c.pid) {
                            c.dead = true;
                        }
                    }
                    Some((c.dead, c.session_id.clone(), c.status.clone(), c.status_updated_at))
                } else {
                    None
                }
            });

            if let Some((dead, sid, status, status_updated_at)) = cache_hit {
                if dead {
                    dead_ids.insert(sid);
                } else {
                    live_ids.insert(sid.clone());
                    live_statuses.insert(
                        sid,
                        ClaudeLiveStatus {
                            status,
                            status_updated_at,
                        },
                    );
                }
                continue;
            }

            let Some(data) = read_json_safe(&path) else {
                continue;
            };
            let Some(pid) = data.get_i64("pid").filter(|&p| p > 0).map(|p| p as u32) else {
                continue;
            };
            let sid = match data.get("sessionId") {
                Some(Json::Str(s)) if !s.is_empty() => s.clone(),
                Some(Json::Num(n)) if n.is_finite() => (*n as i64).to_string(),
                _ => continue,
            };
            let status = data.get_str("status").unwrap_or("").to_string();
            let status_updated_at = data.get_i64("statusUpdatedAt").unwrap_or(0);
            let alive = is_pid_alive(pid);
            self.claude_session_cache.insert(
                path,
                ClaudeSessionCacheEntry {
                    mtime_ms: st.mtime_ms,
                    size: st.size,
                    pid,
                    session_id: sid.clone(),
                    status: status.clone(),
                    status_updated_at,
                    dead: !alive,
                    last_pid_check_ms: now,
                },
            );
            if alive {
                live_ids.insert(sid.clone());
                live_statuses.insert(
                    sid,
                    ClaudeLiveStatus {
                        status,
                        status_updated_at,
                    },
                );
            } else {
                dead_ids.insert(sid);
            }
        }
        self.claude_session_cache.retain(|p, _| seen_paths.contains(p));
        (live_ids, dead_ids, live_statuses)
    }

    fn refresh_claude_hot_files(&mut self, now: i64, force: bool) -> Vec<ClaudeHotFile> {
        let rescan_ms = self.dir_rescan_ms();
        if !force && self.last_claude_scan > 0 && (now - self.last_claude_scan) < rescan_ms {
            return self.claude_hot_files.clone();
        }
        self.last_claude_scan = now;
        let proj_root = self.home_dir.join(".claude").join("projects");
        let Ok(dirs) = fs::read_dir(&proj_root) else {
            self.claude_hot_files.clear();
            return Vec::new();
        };

        let cutoff = now - CLAUDE_LIVE_PID_STALE_MS * 2;
        let mut recent: Vec<ClaudeHotFile> = Vec::new();

        for d in dirs.flatten() {
            let Ok(ft) = d.file_type() else { continue };
            if !ft.is_dir() {
                continue;
            }
            let dp = d.path();
            let Ok(entries) = fs::read_dir(&dp) else {
                continue;
            };
            for e in entries.flatten() {
                let Ok(eft) = e.file_type() else { continue };
                let ename = e.file_name().to_string_lossy().into_owned();
                if eft.is_file() && ename.ends_with(".jsonl") {
                    let fp = e.path();
                    if let Some(st) = stat_safe(&fp) {
                        if st.mtime_ms >= cutoff {
                            let sid = ename.strip_suffix(".jsonl").unwrap_or(&ename).to_string();
                            recent.push(ClaudeHotFile {
                                path: fp,
                                mtime_ms: st.mtime_ms,
                                session_id: sid,
                                is_subagent: false,
                            });
                        }
                    }
                } else if eft.is_dir() {
                    let sub_dir = e.path().join("subagents");
                    let Ok(sub_files) = fs::read_dir(&sub_dir) else {
                        continue;
                    };
                    for sf in sub_files.flatten() {
                        let sf_name = sf.file_name().to_string_lossy().into_owned();
                        if !sf_name.ends_with(".jsonl") {
                            continue;
                        }
                        let sfp = sf.path();
                        if let Some(st) = stat_safe(&sfp) {
                            if st.mtime_ms >= cutoff {
                                recent.push(ClaudeHotFile {
                                    path: sfp,
                                    mtime_ms: st.mtime_ms,
                                    session_id: ename.clone(),
                                    is_subagent: true,
                                });
                            }
                        }
                    }
                }
            }
        }

        recent.sort_by(|a, b| b.mtime_ms.cmp(&a.mtime_ms));
        recent.truncate(16);
        self.claude_hot_files = recent.clone();
        recent
    }

    pub fn check_claude(&mut self, now: i64) -> Json {
        let watched_paths = self
            .watched_claude_files
            .lock()
            .map(|mut l| l.prune_and_keys(now))
            .unwrap_or_default();

        let (live_ids, dead_ids, live_statuses) = self.get_claude_session_states(now);
        // Only force a project directory rescan when a *newly discovered* live session appears
        // (never loop-rescan on every tick for a live session whose jsonl isn't in top-16).
        let has_new_live = live_ids
            .iter()
            .any(|id| !self.seen_live_claude_ids.contains(id));
        self.seen_live_claude_ids
            .retain(|id| live_ids.contains(id));
        for id in &live_ids {
            self.seen_live_claude_ids.insert(id.clone());
        }

        let scanned = self.refresh_claude_hot_files(now, has_new_live);

        let mut candidate_map: HashMap<PathBuf, ClaudeHotFile> = HashMap::new();
        for item in scanned {
            candidate_map.insert(item.path.clone(), item);
        }
        for wp in watched_paths {
            if !candidate_map.contains_key(&wp) {
                let path_str = wp.to_string_lossy();
                let is_subagent =
                    path_str.contains("\\subagents\\") || path_str.contains("/subagents/");
                let session_id = if is_subagent {
                    wp.parent()
                        .and_then(|p| p.parent())
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                } else {
                    wp.file_stem()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                };
                candidate_map.insert(
                    wp.clone(),
                    ClaudeHotFile {
                        path: wp,
                        mtime_ms: 0,
                        session_id,
                        is_subagent,
                    },
                );
            }
        }

        let mut active_count: i64 = 0;
        let mut detail = String::new();
        let mut counted_sessions: HashSet<String> = HashSet::new();

        for item in candidate_map.values() {
            let has_live_pid = live_ids.contains(&item.session_id);
            if !has_live_pid && dead_ids.contains(&item.session_id) {
                continue;
            }
            let Some(st) = stat_safe(&item.path) else {
                continue;
            };
            let stale_ms = if has_live_pid {
                CLAUDE_LIVE_PID_STALE_MS
            } else {
                DEFAULT_STALE_MS
            };
            if (now - st.mtime_ms) > stale_ms {
                continue;
            }

            let res = self.get_cached_tail(&item.path, st, |lines| {
                classify_claude_tail(lines, st.mtime_ms, now, has_live_pid, None)
            });
            if res.get_bool("working") == Some(true) {
                active_count += 1;
                if detail.is_empty() {
                    detail = if item.is_subagent {
                        "Subagent running".to_string()
                    } else {
                        res.get_str("detail").unwrap_or("Working").to_string()
                    };
                }
                counted_sessions.insert(item.session_id.clone());
            }
        }

        // Daemon-era sessions (Claude Code >= 2.1 sdk-cli) report live turn state in their session file
        for (sid, info) in &live_statuses {
            if counted_sessions.contains(sid) {
                continue;
            }
            if !CLAUDE_ACTIVE_SESSION_STATUSES.contains(&info.status.as_str()) {
                continue;
            }
            if info.status_updated_at > 0
                && (now - info.status_updated_at) > CLAUDE_LIVE_PID_STALE_MS
            {
                continue;
            }
            active_count += 1;
            if detail.is_empty() && !info.status.is_empty() {
                let mut chars = info.status.chars();
                if let Some(first) = chars.next() {
                    detail = format!("{}{}", first.to_uppercase(), chars.as_str());
                }
            }
        }

        let t3_claude_count = self
            .get_t3_active_runs(now)
            .into_iter()
            .filter(|r| r.provider_kind == "claude")
            .count() as i64;
        active_count = active_count.max(t3_claude_count);

        if active_count > 0 {
            let final_detail = if active_count > 1 {
                format!("{} active sessions", active_count)
            } else if detail.is_empty() {
                "Working".to_string()
            } else {
                detail
            };
            return json_obj! {
                "working" => true,
                "activeCount" => active_count,
                "detail" => final_detail,
            };
        }
        json_obj! { "working" => false }
    }

    fn check_codex_sqlite_active(&mut self, now: i64, account: Option<&str>) -> Json {
        let db_path = self.home_dir.join(".codex").join("sqlite").join("codex.db");
        let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
        let (latest_mtime, _) = newest_mtime_and_size_fp(&[db_path.clone(), wal_path]);
        if latest_mtime == 0 || (now - latest_mtime) > DEFAULT_STALE_MS {
            return json_obj! { "working" => false };
        }

        // Desktop ChatGPT turns can change in the WAL without a size change.
        // Read the current account on each activity poll, including completion.
        let mut result = json_obj! { "working" => false };
        if let Some(db) = SqliteDb::open_readonly(&db_path) {
            let cutoff_ms = now - DEFAULT_STALE_MS;
            let turn_rows = db
                .query_rows(
                    "SELECT account_id FROM active_chat_turns WHERE observed_at_ms >= ?",
                    &[SqlParam::Int(cutoff_ms)],
                )
                .or_else(|_| {
                    db.query_rows(
                        "SELECT '' as account_id FROM active_chat_turns WHERE observed_at_ms >= ?",
                        &[SqlParam::Int(cutoff_ms)],
                    )
                })
                .unwrap_or_default();
            let active_turns = turn_rows.len() as i64;
            let mut db_turn_accounts: Vec<String> = Vec::new();
            for row in &turn_rows {
                if let Some(aid) = SqliteDb::row_get(row, "account_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let lower = aid.to_ascii_lowercase();
                    if !db_turn_accounts.contains(&lower) {
                        db_turn_accounts.push(lower);
                    }
                }
            }

            let active_autos = db
                .query_rows(
                    "SELECT COUNT(*) as cnt FROM automation_runs WHERE status IN ('running', 'in_progress') AND updated_at >= ?",
                    &[SqlParam::Int(cutoff_ms / 1000)],
                )
                .ok()
                .and_then(|rows| {
                    rows.first()
                        .and_then(|r| SqliteDb::row_get(r, "cnt"))
                        .and_then(|v| v.as_i64())
                })
                .unwrap_or(0);

            let desktop = if active_turns == 0 {
                account.filter(|key| !key.is_empty()).and_then(|key| {
                    let prefix = format!("chatgpt:{}:", key);
                    db.query_rows(
                        "SELECT 1 AS busy FROM local_thread_catalog
                         WHERE source_kind='chatgpt' AND chatgpt_async_status=3
                           AND source_updated_at BETWEEN ? AND ?
                           AND substr(host_id,1,length(?)) = ? COLLATE NOCASE LIMIT 1",
                        &[SqlParam::Int(cutoff_ms / 1000), SqlParam::Int(now / 1000 + 1),
                          SqlParam::Text(&prefix), SqlParam::Text(&prefix)],
                    ).ok()
                }).is_some_and(|rows| !rows.is_empty())
            } else { false };
            let total = active_turns + active_autos + i64::from(desktop);
            if total > 0 {
                let detail = if total > 1 {
                    format!("{} active threads", total)
                } else if active_autos > 0 {
                    "Automation running".to_string()
                } else {
                    "Working".to_string()
                };
                result = json_obj! {
                    "working" => true,
                    "activeCount" => total,
                    "detail" => detail,
                };
                if !db_turn_accounts.is_empty() {
                    result.set("turnAccounts", Json::from(db_turn_accounts));
                }
            }
        }

        result
    }

    fn get_codex_recent_thread_paths(&mut self, now: i64) -> Vec<PathBuf> {
        let state_db_path = self.home_dir.join(".codex").join("state_5.sqlite");
        let wal_path = PathBuf::from(format!("{}-wal", state_db_path.display()));
        let fp = newest_mtime_and_size_fp(&[state_db_path.clone(), wal_path]);
        if fp.0 == 0 {
            return Vec::new();
        }
        if fp == self.last_codex_state_fp
            && self.last_codex_state_read_ms > 0
            && (now - self.last_codex_state_read_ms) < CODEX_STATE_REFRESH_MS
        {
            return self.codex_thread_paths.clone();
        }
        self.last_codex_state_fp = fp;
        self.last_codex_state_read_ms = now;

        let mut paths = Vec::new();
        let mut path_accounts = HashMap::new();
        let mut id_accounts = HashMap::new();
        if let Some(db) = SqliteDb::open_readonly(&state_db_path) {
            // Prefer indexed `updated_at DESC` over `COALESCE(...)` which defeats SQLite indexes.
            let rows_res = db
                .query_rows(
                    "SELECT id, rollout_path, creator_account_id FROM threads ORDER BY updated_at DESC LIMIT 24",
                    &[],
                )
                .or_else(|_| {
                    db.query_rows(
                        "SELECT id, rollout_path FROM threads ORDER BY updated_at DESC LIMIT 24",
                        &[],
                    )
                })
                .or_else(|_| {
                    db.query_rows(
                        "SELECT rollout_path FROM threads ORDER BY updated_at DESC LIMIT 24",
                        &[],
                    )
                })
                .or_else(|_| {
                    db.query_rows(
                        "SELECT rollout_path FROM threads ORDER BY COALESCE(updated_at_ms, updated_at * 1000) DESC LIMIT 24",
                        &[],
                    )
                });
            if let Ok(rows) = rows_res {
                for row in &rows {
                    let acct = SqliteDb::row_get(row, "creator_account_id")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_ascii_lowercase);
                    if let (Some(id), Some(ref a)) = (
                        SqliteDb::row_get(row, "id")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty()),
                        &acct,
                    ) {
                        id_accounts.insert(id.to_string(), a.clone());
                    }
                    if let Some(raw) =
                        SqliteDb::row_get(row, "rollout_path").and_then(|v| v.as_str())
                    {
                        let clean = strip_win_extended_prefix(raw);
                        if !clean.is_empty() {
                            let pb = PathBuf::from(clean);
                            if let Some(ref a) = acct {
                                path_accounts.insert(normalize_path_key(&pb), a.clone());
                            }
                            paths.push(pb);
                        }
                    }
                }
            }
        }
        self.codex_thread_paths = paths.clone();
        self.codex_path_accounts = path_accounts;
        self.codex_id_accounts = id_accounts;
        paths
    }

    fn get_codex_active_account_key(&mut self) -> Option<String> {
        let auth_path = self.home_dir.join(".codex").join("auth.json");
        let st = stat_safe(&auth_path)?;
        if self.codex_auth_cache.0 == st.mtime_ms && self.codex_auth_cache.1 == st.size {
            return self.codex_auth_cache.2.clone();
        }
        let account_key = read_codex_auth_account_id(&auth_path);
        self.codex_auth_cache = (st.mtime_ms, st.size, account_key.clone());
        account_key
    }

    pub fn check_codex(&mut self, now: i64) -> Json {
        let watched_paths = self
            .watched_codex_files
            .lock()
            .map(|mut l| l.prune_and_keys(now))
            .unwrap_or_default();

        let active_key = self.get_codex_active_account_key();

        let mut db_active = self.check_codex_sqlite_active(now, active_key.as_deref());
        #[cfg(windows)]
        if active_key.is_some() && db_active.get_bool("working") != Some(true)
            && desktop_work_active(now, self.codex_auth_cache.0) {
            db_active = json_obj! { "working" => true, "activeCount" => 1, "detail" => "ChatGPT Work" };
        }
        let db_working = db_active.get_bool("working") == Some(true);

        let mut candidate_paths: HashMap<String, PathBuf> = HashMap::new();
        for p in watched_paths {
            candidate_paths.entry(normalize_path_key(&p)).or_insert(p);
        }
        for p in self.get_codex_recent_thread_paths(now) {
            candidate_paths.entry(normalize_path_key(&p)).or_insert(p);
        }

        let rescan_ms = self.dir_rescan_ms();
        if self.last_codex_dir_scan == 0 || (now - self.last_codex_dir_scan) >= rescan_ms {
            self.last_codex_dir_scan = now;
            self.codex_dir_files.clear();
            let sessions_root = self.home_dir.join(".codex").join("sessions");
            if sessions_root.exists() {
                // Cover local today/yesterday + UTC today/yesterday across all UTC-12..UTC+14 offsets
                let base_days = now.div_euclid(86_400_000);
                let mut candidate_dirs: HashSet<PathBuf> = HashSet::new();
                for offset in [-2i64, -1, 0, 1] {
                    let (y, m, d) = civil_from_days(base_days + offset);
                    candidate_dirs.insert(
                        sessions_root
                            .join(format!("{:04}", y))
                            .join(format!("{:02}", m))
                            .join(format!("{:02}", d)),
                    );
                }
                for dir in candidate_dirs {
                    let Ok(entries) = fs::read_dir(&dir) else {
                        continue;
                    };
                    for e in entries.flatten() {
                        if e.file_name().to_string_lossy().ends_with(".jsonl") {
                            self.codex_dir_files.push(e.path());
                        }
                    }
                }
            }
        }
        for p in &self.codex_dir_files {
            candidate_paths
                .entry(normalize_path_key(p))
                .or_insert_with(|| p.clone());
        }

        let mut active_accounts: Vec<String> = Vec::new();
        let mut seen_accounts: HashSet<String> = HashSet::new();
        fn push_account(
            active_accounts: &mut Vec<String>,
            seen_accounts: &mut HashSet<String>,
            acct: Option<String>,
        ) {
            if let Some(k) = acct {
                if !k.is_empty() && seen_accounts.insert(k.clone()) {
                    active_accounts.push(k);
                }
            }
        }

        let mut active_count: i64 = 0;
        let mut detail = String::new();
        let mut active_rollout_names: Vec<String> = Vec::new();

        for (norm_fp, fp) in candidate_paths {
            let Some(st) = stat_safe(&fp) else { continue };
            if (now - st.mtime_ms) > DEFAULT_STALE_MS {
                continue;
            }
            let res = self.get_cached_tail(&fp, st, |lines| {
                classify_codex_tail(lines, st.mtime_ms, now, DEFAULT_STALE_MS)
            });
            if res.get_bool("working") == Some(true) {
                active_count += 1;
                if detail.is_empty() {
                    detail = res.get_str("detail").unwrap_or("Working").to_string();
                }
                if let Some(name) = fp.file_name().and_then(|n| n.to_str()) {
                    active_rollout_names.push(name.to_string());
                }
                // 1. Prefer live rate_limits.primary.resets_at match (proves which account
                //    is actively being billed even if the thread was resumed after switching accounts).
                let by_rate = res
                    .get_i64("rateLimitResetSec")
                    .and_then(|rsec| self.match_codex_account_by_reset(rsec));
                let creator = self.codex_path_accounts.get(&norm_fp).cloned();
                let healthy_active = active_key
                    .as_ref()
                    .filter(|k| !self.is_codex_account_exhausted(k))
                    .cloned();
                let thread_acct = by_rate
                    .or_else(|| {
                        creator
                            .as_ref()
                            .filter(|k| !self.is_codex_account_exhausted(k))
                            .cloned()
                    })
                    .or(healthy_active);
                push_account(&mut active_accounts, &mut seen_accounts, thread_acct);
            }
        }

        // Merge live T3 Code Codex turns/runs (covers startup window, subagents writing only to
        // SQLite, mid-turn pauses, and isolated T3 CODEX_HOME instances).
        let t3_runs = self.get_t3_active_runs(now);
        for run in t3_runs {
            if run.provider_kind != "codex" {
                continue;
            }
            let already_counted = run
                .native_thread_id
                .as_deref()
                .is_some_and(|tid| active_rollout_names.iter().any(|name| name.contains(tid)));
            if !already_counted {
                active_count += 1;
                if detail.is_empty() {
                    detail = "Working".to_string();
                }
            }
            if !already_counted || active_accounts.is_empty() {
                let t3_acct = self.resolve_t3_codex_account(
                    &run.instance_id,
                    run.native_thread_id.as_deref(),
                );
                push_account(&mut active_accounts, &mut seen_accounts, t3_acct);
            }
        }

        if db_working {
            let db_count = db_active.get_i64("activeCount").unwrap_or(1);
            active_count = active_count.max(db_count);
            if detail.is_empty() {
                detail = db_active
                    .get_str("detail")
                    .unwrap_or("Working")
                    .to_string();
            }
            let mut had_turn_accts = false;
            if let Some(arr) = db_active.get("turnAccounts").and_then(Json::as_array) {
                for v in arr {
                    if let Some(aid) = v.as_str().filter(|s| !s.is_empty()) {
                        had_turn_accts = true;
                        if !self.is_codex_account_exhausted(aid) {
                            push_account(&mut active_accounts, &mut seen_accounts, Some(aid.to_string()));
                        }
                    }
                }
            }
            if !had_turn_accts {
                push_account(
                    &mut active_accounts,
                    &mut seen_accounts,
                    active_key
                        .as_ref()
                        .filter(|k| !self.is_codex_account_exhausted(k))
                        .cloned(),
                );
            }
        }

        if active_count > 0 {
            let mut out = json_obj! {
                "working" => true,
                "activeCount" => active_count,
                "detail" => if active_count > 1 {
                    format!("{} active threads", active_count)
                } else if detail.is_empty() {
                    "Working".to_string()
                } else {
                    detail
                },
            };
            if !active_accounts.is_empty() {
                out.set("activeAccountKeys", Json::from(active_accounts));
            }
            return out;
        }
        json_obj! { "working" => false }
    }

    pub fn check_copilot(&mut self, now: i64) -> Json {
        let cop_dir = self.home_dir.join(".copilot");
        let mut result = json_obj! { "working" => false };

        if cop_dir.exists() {
            // 1. Check recent session-state/*/events.jsonl (throttled directory walk)
            let rescan_ms = self.dir_rescan_ms();
            if self.last_copilot_dir_scan == 0 || (now - self.last_copilot_dir_scan) >= rescan_ms {
                self.last_copilot_dir_scan = now;
                self.copilot_event_files.clear();
                let ss_dir = cop_dir.join("session-state");
                if let Ok(entries) = fs::read_dir(&ss_dir) {
                    for d in entries.flatten() {
                        if !d.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                            continue;
                        }
                        let ev_path = d.path().join("events.jsonl");
                        if let Some(st) = stat_safe(&ev_path) {
                            if (now - st.mtime_ms) <= DEFAULT_STALE_MS * 2 {
                                self.copilot_event_files.push(ev_path);
                            }
                        }
                    }
                }
            }
            let cop_paths = self.copilot_event_files.clone();
            for ev_path in cop_paths {
                let Some(st) = stat_safe(&ev_path) else {
                    continue;
                };
                if (now - st.mtime_ms) > DEFAULT_STALE_MS {
                    continue;
                }
                let res = self.get_cached_tail(&ev_path, st, |lines| {
                    classify_copilot_events_tail(lines, st.mtime_ms, now, DEFAULT_STALE_MS)
                });
                if res.get_bool("working") == Some(true) {
                    return res;
                }
            }

            // 2. Check session-store.db only if recently modified (mtime-gated)
            let db_path = cop_dir.join("session-store.db");
            let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
            let (latest_mtime, size_fp) = newest_mtime_and_size_fp(&[db_path.clone(), wal_path]);
            if latest_mtime > 0 && (now - latest_mtime) <= DEFAULT_STALE_MS {
                let cached_hit = self.db_check_cache.get("copilot").and_then(|cached| {
                    if cached.mtime_ms == latest_mtime && cached.size_fp == size_fp {
                        Some(cached.result.clone())
                    } else {
                        None
                    }
                });
                if let Some(hit) = cached_hit {
                    result = hit;
                } else {
                    if let Some(db) = SqliteDb::open_readonly(&db_path) {
                        if let Ok(rows) = db.query_rows(
                            "SELECT user_message, assistant_response, timestamp FROM turns ORDER BY id DESC LIMIT 1",
                            &[],
                        ) {
                            if let Some(row) = rows.first() {
                                let row_json = sql_row_to_json(row);
                                result = classify_copilot_turn(&row_json, now, DEFAULT_STALE_MS);
                            }
                        }
                    }
                    self.db_check_cache.insert(
                        "copilot".to_string(),
                        DbCheckCacheEntry {
                            mtime_ms: latest_mtime,
                            size_fp,
                            result: result.clone(),
                        },
                    );
                }
            }
        }

        if result.get_bool("working") == Some(true) {
            return result;
        }
        let t3_count = self
            .get_t3_active_runs(now)
            .into_iter()
            .filter(|r| r.provider_kind == "copilot")
            .count() as i64;
        if t3_count > 0 {
            return json_obj! {
                "working" => true,
                "activeCount" => t3_count,
                "detail" => if t3_count > 1 { format!("{} active runs", t3_count) } else { "Working".to_string() },
            };
        }
        result
    }

    fn refresh_cursor_hot_files(&mut self, now: i64) -> Vec<CursorHotFile> {
        let rescan_ms = self.dir_rescan_ms();
        if self.last_cursor_scan > 0 && (now - self.last_cursor_scan) < rescan_ms {
            return self.cursor_hot_files.clone();
        }
        self.last_cursor_scan = now;
        let proj_root = self.home_dir.join(".cursor").join("projects");
        let Ok(dirs) = fs::read_dir(&proj_root) else {
            self.cursor_hot_files.clear();
            return Vec::new();
        };

        let cutoff = now - DEFAULT_STALE_MS * 2;
        let mut recent: Vec<CursorHotFile> = Vec::new();

        for d in dirs.flatten() {
            if !d.file_type().map(|ft| ft.is_dir()).unwrap_or(false) {
                continue;
            }
            let sub_candidates = [d.path().join("agent-transcripts"), d.path()];
            for dir in sub_candidates {
                let Ok(files) = fs::read_dir(&dir) else {
                    continue;
                };
                for f in files.flatten() {
                    if !f.file_name().to_string_lossy().ends_with(".jsonl") {
                        continue;
                    }
                    let fp = f.path();
                    if let Some(st) = stat_safe(&fp) {
                        if st.mtime_ms >= cutoff {
                            recent.push(CursorHotFile {
                                path: fp,
                                mtime_ms: st.mtime_ms,
                            });
                        }
                    }
                }
            }
        }

        recent.sort_by(|a, b| b.mtime_ms.cmp(&a.mtime_ms));
        recent.truncate(8);
        self.cursor_hot_files = recent.clone();
        recent
    }

    pub fn check_cursor(&mut self, now: i64) -> Json {
        let watched_paths = self
            .watched_cursor_files
            .lock()
            .map(|mut l| l.prune_and_keys(now))
            .unwrap_or_default();

        let mut paths: HashSet<PathBuf> = self
            .refresh_cursor_hot_files(now)
            .into_iter()
            .map(|i| i.path)
            .collect();
        for p in watched_paths {
            paths.insert(p);
        }

        for fp in paths {
            let Some(st) = stat_safe(&fp) else { continue };
            if (now - st.mtime_ms) > DEFAULT_STALE_MS {
                continue;
            }
            let res = self.get_cached_tail(&fp, st, |lines| {
                classify_claude_tail(lines, st.mtime_ms, now, false, None)
            });
            if res.get_bool("working") == Some(true) {
                return res;
            }
        }
        json_obj! { "working" => false }
    }

    pub fn check_opencode(&mut self, now: i64) -> Json {
        let db_path = self
            .home_dir
            .join(".local")
            .join("share")
            .join("opencode")
            .join("opencode.db");
        let wal_path = PathBuf::from(format!("{}-wal", db_path.display()));
        let (latest_mtime, size_fp) = newest_mtime_and_size_fp(&[db_path.clone(), wal_path]);
        let mut result = json_obj! { "working" => false };

        if latest_mtime > 0 && (now - latest_mtime) <= DEFAULT_STALE_MS {
            let cached_hit = self.db_check_cache.get("acp:opencode").and_then(|cached| {
                if cached.mtime_ms == latest_mtime && cached.size_fp == size_fp {
                    Some(cached.result.clone())
                } else {
                    None
                }
            });
            if let Some(hit) = cached_hit {
                result = hit;
            } else {
                if let Some(db) = SqliteDb::open_readonly(&db_path) {
                    let running_job = db
                        .query_rows(
                            "SELECT status, time_updated FROM job WHERE status IN ('running', 'in_progress') ORDER BY time_updated DESC LIMIT 1",
                            &[],
                        )
                        .ok()
                        .and_then(|rows| rows.into_iter().next());

                    let job_active = running_job
                        .as_ref()
                        .and_then(|r| SqliteDb::row_get(r, "time_updated"))
                        .and_then(|v| v.as_i64())
                        .map(|tu| tu > 0 && (now - tu) <= DEFAULT_STALE_MS)
                        .unwrap_or(false);

                    if job_active {
                        result = json_obj! { "working" => true, "detail" => "Job running" };
                    } else if let Ok(rows) = db.query_rows(
                        "SELECT time_updated, data FROM message ORDER BY time_updated DESC LIMIT 1",
                        &[],
                    ) {
                        if let Some(row) = rows.first() {
                            let time_updated = SqliteDb::row_get(row, "time_updated")
                                .and_then(|v| v.as_i64())
                                .unwrap_or(0);
                            if let Some(data_str) =
                                SqliteDb::row_get(row, "data").and_then(|v| v.as_str())
                            {
                                if let Ok(parsed) = Json::parse(data_str) {
                                    result = classify_opencode_message(
                                        &parsed,
                                        time_updated,
                                        now,
                                        DEFAULT_STALE_MS,
                                    );
                                }
                            }
                        }
                    }
                }

                self.db_check_cache.insert(
                    "acp:opencode".to_string(),
                    DbCheckCacheEntry {
                        mtime_ms: latest_mtime,
                        size_fp,
                        result: result.clone(),
                    },
                );
            }
        }

        if result.get_bool("working") == Some(true) {
            return result;
        }
        let t3_count = self
            .get_t3_active_runs(now)
            .into_iter()
            .filter(|r| r.provider_kind == "acp:opencode")
            .count() as i64;
        if t3_count > 0 {
            return json_obj! {
                "working" => true,
                "activeCount" => t3_count,
                "detail" => if t3_count > 1 { format!("{} active runs", t3_count) } else { "Working".to_string() },
            };
        }
        result
    }

    pub fn check_provider(&mut self, provider_id: &str, now: i64) -> Json {
        match provider_id {
            "antigravity" => self.check_antigravity(now),
            "claude" => self.check_claude(now),
            "codex" => self.check_codex(now),
            "copilot" => self.check_copilot(now),
            "cursor" => self.check_cursor(now),
            "acp:opencode" => self.check_opencode(now),
            _ => json_obj! { "working" => false },
        }
    }

    pub fn poll(&mut self, provider_ids: &[String], now: i64) -> Json {
        let mut seen = HashSet::new();
        let mut out = Json::object();

        for id in provider_ids {
            if id.is_empty() || !seen.insert(id.clone()) {
                continue;
            }
            let st = self.check_provider(id, now);
            if st.get_bool("working") == Some(true) {
                let active_count = st.get_i64("activeCount").filter(|&c| c > 0).unwrap_or(1);
                let detail = st
                    .get_str("detail")
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Working");
                let mut payload = json_obj! {
                    "working" => true,
                    "activeCount" => active_count,
                    "detail" => detail,
                };
                if let Some(keys) = st.get("activeAccountKeys").and_then(|v| v.as_array()) {
                    payload.set("activeAccountKeys", Json::Arr(keys.to_vec()));
                }
                out.set(id.clone(), payload);
            } else {
                out.set(id.clone(), json_obj! { "working" => false });
            }
        }
        out
    }
}

impl Drop for ActivityTracker {
    fn drop(&mut self) {
        self.dispose();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::parse_date_ms;

    #[test]
    fn classifies_antigravity_claude_codex_opencode_and_copilot() {
        let now = parse_date_ms("2026-12-01T18:30:00Z").unwrap();

        // Antigravity ConversationService runState
        assert_eq!(
            classify_antigravity_conversations(&[json_obj! {
                "id" => "1",
                "state" => json_obj! { "runState" => "RUN_STATE_IDLE" },
            }])
            .get_bool("working"),
            Some(false)
        );
        let ag_busy = classify_antigravity_conversations(&[
            json_obj! { "id" => "1", "state" => json_obj! { "runState" => "RUN_STATE_RUNNING" } },
            json_obj! { "id" => "2", "state" => json_obj! { "runState" => "RUN_STATE_RUNNING" } },
            json_obj! { "id" => "3", "state" => json_obj! { "runState" => "RUN_STATE_IDLE" } },
        ]);
        assert_eq!(ag_busy.get_bool("working"), Some(true));
        assert_eq!(ag_busy.get_i64("activeCount"), Some(2));

        // Claude JSONL tail: active tool_use followed by mid-turn metadata stays working
        let claude_mid_turn = vec![
            r#"{"type":"user","message":{"role":"user","content":"hi"}}"#.to_string(),
            r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use"}]}}"#.to_string(),
            r#"{"type":"last-prompt"}"#.to_string(),
            r#"{"type":"custom-title"}"#.to_string(),
            r#"{"type":"agent-name"}"#.to_string(),
            r#"{"type":"session-owner"}"#.to_string(),
            r#"{"type":"atis-latch"}"#.to_string(),
            r#"{"type":"attachment"}"#.to_string(),
        ];
        assert_eq!(
            classify_claude_tail(&claude_mid_turn, now - 2000, now, false, None).get_bool("working"),
            Some(true)
        );

        // Claude thinking-only assistant block stays working
        let claude_thinking = vec![
            r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"thinking"}]}}"#.to_string(),
        ];
        assert_eq!(
            classify_claude_tail(&claude_thinking, now - 1000, now, false, None).get_bool("working"),
            Some(true)
        );

        // Claude end_turn + stop_hook_summary + trailing metadata clears to idle
        let claude_done = vec![
            r#"{"type":"assistant","message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text"}]}}"#.to_string(),
            r#"{"type":"attachment"}"#.to_string(),
            r#"{"type":"system","subtype":"stop_hook_summary"}"#.to_string(),
            r#"{"type":"last-prompt"}"#.to_string(),
            r#"{"type":"cost-state"}"#.to_string(),
        ];
        assert_eq!(
            classify_claude_tail(&claude_done, now - 1000, now, false, None).get_bool("working"),
            Some(false)
        );

        // Claude staleness with vs without live PID
        let prog = vec![r#"{"type":"progress"}"#.to_string()];
        assert_eq!(
            classify_claude_tail(&prog, now - 6 * 60_000, now, false, None).get_bool("working"),
            Some(false)
        );
        assert_eq!(
            classify_claude_tail(&prog, now - 6 * 60_000, now, true, None).get_bool("working"),
            Some(true)
        );

        // Antigravity summary rows
        assert_eq!(
            classify_antigravity_summary_rows(
                &[json_obj! {
                    "status" => "CASCADE_RUN_STATUS_IDLE",
                    "not_fully_idle" => 0i64,
                    "killed" => 0i64,
                    "nesting_depth" => 0i64,
                    "last_modified_time" => "2026-12-01 18:29:59+00:00",
                }],
                now,
                AG_DB_STALE_MS
            )
            .get_bool("working"),
            Some(false)
        );
        let ag_sub = classify_antigravity_summary_rows(
            &[json_obj! {
                "status" => "CASCADE_RUN_STATUS_IDLE",
                "not_fully_idle" => 1i64,
                "killed" => 0i64,
                "nesting_depth" => 1i64,
                "last_modified_time" => "2026-12-01 18:29:59+00:00",
            }],
            now,
            AG_DB_STALE_MS,
        );
        assert_eq!(ag_sub.get_bool("working"), Some(true));
        assert_eq!(ag_sub.get_str("detail"), Some("Task running"));

        // Codex rollout JSONL tail
        let codex_active = vec![
            r#"{"type":"event_msg","payload":{"type":"task_started"}}"#.to_string(),
            r#"{"type":"response_item","payload":{"type":"function_call"}}"#.to_string(),
        ];
        assert_eq!(
            classify_codex_tail(&codex_active, now - 1500, now, DEFAULT_STALE_MS)
                .get_bool("working"),
            Some(true)
        );
        let codex_done = vec![
            r#"{"type":"response_item","payload":{"type":"message","role":"assistant"}}"#.to_string(),
            r#"{"type":"event_msg","payload":{"type":"task_complete"}}"#.to_string(),
        ];
        assert_eq!(
            classify_codex_tail(&codex_done, now - 500, now, DEFAULT_STALE_MS).get_bool("working"),
            Some(false)
        );

        // OpenCode message JSON
        assert_eq!(
            classify_opencode_message(
                &json_obj! { "role" => "assistant", "time" => json_obj! { "created" => now - 3000 } },
                now - 1000,
                now,
                DEFAULT_STALE_MS
            )
            .get_bool("working"),
            Some(true)
        );
        assert_eq!(
            classify_opencode_message(
                &json_obj! { "role" => "assistant", "time" => json_obj! { "created" => now - 3000, "completed" => now - 500 } },
                now - 500,
                now,
                DEFAULT_STALE_MS
            )
            .get_bool("working"),
            Some(false)
        );

        // Copilot turns & events
        assert_eq!(
            classify_copilot_turn(
                &json_obj! {
                    "user_message" => "fix bug",
                    "assistant_response" => Json::Null,
                    "timestamp" => "2026-12-01T18:29:58.000Z",
                },
                now,
                DEFAULT_STALE_MS
            )
            .get_bool("working"),
            Some(true)
        );
        assert_eq!(
            classify_copilot_turn(
                &json_obj! {
                    "user_message" => "fix bug",
                    "assistant_response" => "done",
                    "timestamp" => "2026-12-01T18:29:58.000Z",
                },
                now,
                DEFAULT_STALE_MS
            )
            .get_bool("working"),
            Some(false)
        );
        assert_eq!(
            classify_copilot_events_tail(
                &[r#"{"type":"tool.execution_start"}"#.to_string()],
                now - 1000,
                now,
                DEFAULT_STALE_MS
            )
            .get_bool("working"),
            Some(true)
        );
        assert_eq!(
            classify_copilot_events_tail(
                &[r#"{"type":"assistant.turn_end"}"#.to_string()],
                now - 1000,
                now,
                DEFAULT_STALE_MS
            )
            .get_bool("working"),
            Some(false)
        );
    }

    #[test]
    fn detects_live_claude_and_codex_files_and_clears_when_finished() {
        let tmp = std::env::temp_dir().join(format!("luw_act_test_{}", now_ms()));
        let now = now_ms();
        let (y, m, d) = civil_from_days(now.div_euclid(86_400_000));

        let claude_dir = tmp.join(".claude").join("projects").join("demo-proj");
        let codex_dir = tmp
            .join(".codex")
            .join("sessions")
            .join(format!("{:04}", y))
            .join(format!("{:02}", m))
            .join(format!("{:02}", d));
        fs::create_dir_all(&claude_dir).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();

        let claude_file = claude_dir.join("sess-1.jsonl");
        let codex_file = codex_dir.join("rollout-1.jsonl");
        fs::write(&claude_file, "{\"type\":\"progress\"}\n").unwrap();
        fs::write(
            &codex_file,
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n",
        )
        .unwrap();

        let mut tracker = ActivityTracker::new(Some(tmp.clone()));
        let ids = vec!["claude".to_string(), "codex".to_string()];
        let busy = tracker.poll(&ids, now_ms());
        assert_eq!(
            busy.get("claude").and_then(|v| v.get_bool("working")),
            Some(true)
        );
        assert_eq!(
            busy.get("codex").and_then(|v| v.get_bool("working")),
            Some(true)
        );

        // Append terminal events
        fs::write(
            &claude_file,
            "{\"type\":\"progress\"}\n{\"type\":\"system\",\"subtype\":\"turn_duration\"}\n",
        )
        .unwrap();
        fs::write(
            &codex_file,
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_complete\"}}\n",
        )
        .unwrap();

        let idle = tracker.poll(&ids, now_ms());
        assert_eq!(
            idle.get("claude").and_then(|v| v.get_bool("working")),
            Some(false)
        );
        assert_eq!(
            idle.get("codex").and_then(|v| v.get_bool("working")),
            Some(false)
        );

        // Live session status check
        let sess_dir = tmp.join(".claude").join("sessions");
        fs::create_dir_all(&sess_dir).unwrap();
        let sess_file = sess_dir.join("current.json");
        let write_sess = |status: &str| {
            let now2 = now_ms();
            let data = json_obj! {
                "pid" => std::process::id() as i64,
                "sessionId" => "live-status-1",
                "status" => status,
                "statusUpdatedAt" => now2,
            };
            fs::write(&sess_file, data.to_string_compact()).unwrap();
        };

        write_sess("working");
        let working = tracker.check_claude(now_ms());
        assert_eq!(working.get_bool("working"), Some(true));
        assert_eq!(working.get_str("detail"), Some("Working"));

        write_sess("waiting");
        assert_eq!(tracker.check_claude(now_ms()).get_bool("working"), Some(false));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn reads_tail_lines_truncating_partial_leading_line() {
        let tmp = std::env::temp_dir().join(format!("luw_tail_test_{}.jsonl", now_ms()));
        let content = "line-one-very-long\nline-two\nline-three\n";
        fs::write(&tmp, content).unwrap();
        let lines = read_tail_lines(&tmp, 22);
        assert_eq!(lines, vec!["line-two", "line-three"]);
        let all = read_tail_lines(&tmp, 1024);
        assert_eq!(all, vec!["line-one-very-long", "line-two", "line-three"]);
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn antigravity_switch_and_missing_identity_do_not_reuse_another_account() {
        let mut tracker = ActivityTracker::new(Some(std::env::temp_dir().join("uw-ag-no-session")));
        let mut hub = AgHubQueryResult {
            email: Some("first@example.org".into()),
            hub: AgHubInfo { pid: 1234, csrf_token: String::new(), http_port: None, https_port: None },
            conversations: vec![json_obj! {
                "id" => "active",
                "state" => json_obj! { "runState" => "RUN_STATE_RUNNING" },
            }],
        };
        for account in [Some("first@example.org"), Some("next@example.org"), None] {
            hub.email = account.map(String::from);
            let result = tracker.merge_antigravity_hub_results(std::slice::from_ref(&hub), now_ms());
            let keys = result.get("activeAccountKeys").unwrap().as_array().unwrap();
            assert_eq!(keys.len(), usize::from(account.is_some()));
            assert_eq!(keys.first().and_then(Json::as_str), account);
        }
        let mut other = hub.clone();
        other.email = Some("other@example.org".into());
        assert!(ActivityTracker::unique_hub_email(&[other, hub]).is_none());
    }

    #[test]
    fn detects_antigravity_cli_db_concurrent_agents_cache_and_account_attribution() {
        let tmp = std::env::temp_dir().join(format!(
            "luw_ag_cli_act_{}_{}",
            std::process::id(),
            now_ms()
        ));
        let ide_dir = tmp.join(".gemini").join("antigravity");
        let cli_dir = tmp.join(".gemini").join("antigravity-cli");
        fs::create_dir_all(&ide_dir).unwrap();
        fs::create_dir_all(&cli_dir).unwrap();

        let ide_db = ide_dir.join("conversation_summaries.db");
        let cli_db = cli_dir.join("conversation_summaries.db");

        let schema = "CREATE TABLE conversation_summaries (\
            conversation_id TEXT PRIMARY KEY,\
            status TEXT NOT NULL DEFAULT '',\
            not_fully_idle NUMERIC NOT NULL DEFAULT 0,\
            killed NUMERIC NOT NULL DEFAULT 0,\
            nesting_depth INTEGER NOT NULL DEFAULT 0,\
            last_modified_time DATETIME NOT NULL\
        );";

        let now = now_ms();
        let recent_ts = crate::time::format_iso_utc(now - 2_000);
        let stale_ts = crate::time::format_iso_utc(now - AG_DB_STALE_MS - 60_000);

        SqliteDb::exec_test_sql(&ide_db, &[schema]);
        SqliteDb::exec_test_sql(
            &cli_db,
            &[
                schema,
                &format!(
                    "INSERT INTO conversation_summaries VALUES \
                     ('cli-neon', 'CASCADE_RUN_STATUS_RUNNING', 1, 0, 0, '{}'),\
                     ('cli-killed', 'CASCADE_RUN_STATUS_RUNNING', 1, 1, 0, '{}'),\
                     ('cli-stale', 'CASCADE_RUN_STATUS_RUNNING', 1, 0, 0, '{}');",
                    recent_ts, recent_ts, stale_ts
                ),
            ],
        );

        let mut tracker = ActivityTracker::new(Some(tmp.clone()));
        tracker.set_ag_cli_account(Some("cli-user@example.com".to_string()));

        // 1. CLI running alone without any IDE hub running
        let busy1 = tracker.check_antigravity(now_ms());
        assert_eq!(busy1.get_bool("working"), Some(true));
        assert_eq!(busy1.get_i64("activeCount"), Some(1));
        assert_eq!(
            busy1
                .get("activeAccountKeys")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>()),
            Some(vec!["cli-user@example.com"])
        );
        // Both DBs are cached independently
        assert!(tracker.db_check_cache.contains_key("antigravity_ide_db"));
        assert!(tracker.db_check_cache.contains_key("antigravity_cli_db"));

        // 2. Concurrent IDE + CLI agents (both running simultaneously)
        SqliteDb::exec_test_sql(
            &ide_db,
            &[&format!(
                "INSERT INTO conversation_summaries VALUES \
                 ('ide-1', 'CASCADE_RUN_STATUS_RUNNING', 1, 0, 0, '{}');",
                recent_ts
            )],
        );
        SqliteDb::exec_test_sql(
            &cli_db,
            &[&format!(
                "INSERT INTO conversation_summaries VALUES \
                 ('cli-sub', 'CASCADE_RUN_STATUS_IDLE', 1, 0, 1, '{}');",
                recent_ts
            )],
        );
        // Ensure filesystem mtime/size changes are visible cleanly
        let busy_both = tracker.check_antigravity(now_ms() + 1_000);
        assert_eq!(busy_both.get_bool("working"), Some(true));
        assert_eq!(busy_both.get_i64("activeCount"), Some(3));
        assert_eq!(busy_both.get_str("detail"), Some("3 active runs"));

        // 3. Never attribute CLI activity to an unrelated IDE hub account when CLI identity is unknown
        let mut unattributed = ActivityTracker::new(Some(tmp.clone()));
        let fake_hub = AgHubQueryResult {
            email: Some("other-ide@example.com".to_string()),
            hub: AgHubInfo {
                pid: 999999,
                csrf_token: "tok".to_string(),
                http_port: Some(12345),
                https_port: None,
            },
            conversations: vec![json_obj! {
                "id" => "c1",
                "state" => json_obj! { "runState" => "RUN_STATE_IDLE" },
            }],
        };
        // Set IDE DB idle while CLI DB is still running
        SqliteDb::exec_test_sql(
            &ide_db,
            &["UPDATE conversation_summaries SET status = 'CASCADE_RUN_STATUS_IDLE', not_fully_idle = 0;"],
        );
        let merged = unattributed.merge_antigravity_hub_results(&[fake_hub], now_ms() + 2_000);
        assert_eq!(merged.get_bool("working"), Some(true));
        assert_eq!(
            merged
                .get("activeAccountKeys")
                .and_then(|v| v.as_array())
                .map(|a| a.len()),
            Some(0),
            "unknown CLI account must not be attributed to unrelated IDE hub account"
        );

        // 4. Stopping CLI transitions cleanly back to idle
        SqliteDb::exec_test_sql(
            &cli_db,
            &["UPDATE conversation_summaries SET status = 'CASCADE_RUN_STATUS_IDLE', not_fully_idle = 0;"],
        );
        // Bump file size/mtime deterministically via DELETE + VACUUM or extra row
        SqliteDb::exec_test_sql(
            &cli_db,
            &[&format!(
                "INSERT INTO conversation_summaries VALUES ('cli-done', 'CASCADE_RUN_STATUS_IDLE', 0, 0, 0, '{}');",
                recent_ts
            )],
        );
        let idle = tracker.check_antigravity(now_ms() + 3_000);
        assert_eq!(idle.get_bool("working"), Some(false));

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn detects_t3_code_codex_antigravity_claude_copilot_opencode_and_clears_on_idle() {
        let tmp = std::env::temp_dir().join(format!(
            "luw_t3_all_act_{}_{}",
            std::process::id(),
            now_ms()
        ));
        let t3_userdata = tmp.join(".t3").join("userdata");
        let codex_dir = tmp.join(".codex");
        let ag_hash = short_hash("antigravity_2", 64);
        let ag_profile_dir = t3_userdata
            .join("providers")
            .join("antigravity")
            .join(&ag_hash)
            .join("antigravity-acp");
        fs::create_dir_all(&t3_userdata).unwrap();
        fs::create_dir_all(&codex_dir).unwrap();
        fs::create_dir_all(&ag_profile_dir).unwrap();

        // Write default Codex auth.json & T3 Antigravity profile token (without calling set_t3_profiles)
        fs::write(
            codex_dir.join("auth.json"),
            r#"{"tokens":{"account_id":"acct-codex-default"}}"#,
        )
        .unwrap();
        fs::write(
            ag_profile_dir.join("antigravity-oauth-token"),
            r#"{"id_token_email":"T3User@Example.com"}"#,
        )
        .unwrap();

        let state_db = t3_userdata.join("statev2.sqlite");
        let schema_threads = "CREATE TABLE orchestration_v2_projection_provider_threads (\
            provider_thread_id TEXT PRIMARY KEY,\
            thread_id TEXT NOT NULL,\
            provider TEXT NOT NULL,\
            status TEXT NOT NULL,\
            updated_at TEXT NOT NULL,\
            payload_json TEXT NOT NULL DEFAULT '{}',\
            driver TEXT,\
            provider_instance_id TEXT\
        );";
        let schema_turns = "CREATE TABLE orchestration_v2_projection_provider_turns (\
            provider_turn_id TEXT PRIMARY KEY,\
            thread_id TEXT NOT NULL,\
            provider_thread_id TEXT NOT NULL,\
            status TEXT NOT NULL,\
            started_at TEXT,\
            completed_at TEXT\
        );";
        let schema_runs = "CREATE TABLE orchestration_v2_projection_runs (\
            run_id TEXT PRIMARY KEY,\
            thread_id TEXT NOT NULL,\
            provider TEXT NOT NULL,\
            provider_thread_id TEXT,\
            status TEXT NOT NULL,\
            requested_at TEXT NOT NULL,\
            completed_at TEXT,\
            provider_instance_id TEXT\
        );";

        let now = now_ms();
        let ts = crate::time::format_iso_utc(now - 2_000);
        SqliteDb::exec_test_sql(
            &state_db,
            &[
                schema_threads,
                schema_turns,
                schema_runs,
                &format!(
                    "INSERT INTO orchestration_v2_projection_provider_threads VALUES \
                     ('pt-codex', 'th-1', 'codex', 'active', '{ts}', '{{\"nativeThreadRef\":{{\"nativeId\":\"nat-codex-1\"}}}}', 'codex', 'codex'),\
                     ('pt-ag', 'th-2', 'antigravity_2', 'active', '{ts}', '{{}}', 'antigravity', 'antigravity_2'),\
                     ('pt-claude', 'th-3', 'claudeAgent', 'active', '{ts}', '{{}}', 'claudeAgent', 'claudeAgent'),\
                     ('pt-cop', 'th-4', 'acpRegistry_github_copilot', 'active', '{ts}', '{{}}', 'acpRegistry', 'acpRegistry_github_copilot'),\
                     ('pt-oc', 'th-5', 'opencode', 'active', '{ts}', '{{}}', 'opencode', 'opencode');",
                ),
                &format!(
                    "INSERT INTO orchestration_v2_projection_provider_turns VALUES \
                     ('turn-codex', 'th-1', 'pt-codex', 'running', '{ts}', NULL),\
                     ('turn-ag', 'th-2', 'pt-ag', 'starting', '{ts}', NULL),\
                     ('turn-claude', 'th-3', 'pt-claude', 'running', '{ts}', NULL),\
                     ('turn-cop', 'th-4', 'pt-cop', 'running', '{ts}', NULL),\
                     ('turn-oc', 'th-5', 'pt-oc', 'running', '{ts}', NULL);",
                ),
            ],
        );

        let mut tracker = ActivityTracker::new(Some(tmp.clone()));
        let ids = vec![
            "antigravity".to_string(),
            "codex".to_string(),
            "claude".to_string(),
            "copilot".to_string(),
            "acp:opencode".to_string(),
        ];

        // 1. All 5 T3 Code providers detected even with zero local JSONL/DB activity
        let busy = tracker.poll(&ids, now);
        assert_eq!(busy.get("codex").and_then(|v| v.get_bool("working")), Some(true));
        assert_eq!(
            busy.get("codex")
                .and_then(|v| v.get("activeAccountKeys"))
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>()),
            Some(vec!["acct-codex-default"])
        );
        assert_eq!(busy.get("antigravity").and_then(|v| v.get_bool("working")), Some(true));
        assert_eq!(
            busy.get("antigravity")
                .and_then(|v| v.get("activeAccountKeys"))
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>()),
            Some(vec!["t3user@example.com"])
        );
        assert_eq!(busy.get("claude").and_then(|v| v.get_bool("working")), Some(true));
        assert_eq!(busy.get("copilot").and_then(|v| v.get_bool("working")), Some(true));
        assert_eq!(busy.get("acp:opencode").and_then(|v| v.get_bool("working")), Some(true));

        // 2. Waiting turn (awaiting user approval) suppresses a still-running parent run
        SqliteDb::exec_test_sql(
            &state_db,
            &[
                "UPDATE orchestration_v2_projection_provider_turns SET status = 'waiting' WHERE provider_turn_id = 'turn-codex';",
                &format!(
                    "INSERT INTO orchestration_v2_projection_runs VALUES \
                     ('run-codex-wait', 'th-1', 'codex', 'pt-codex', 'running', '{ts}', NULL, 'codex'),\
                     ('run-codex-boot', 'th-boot', 'codex', NULL, 'starting', '{ts}', NULL, 'codex');",
                ),
            ],
        );
        // Only the starting run (th-boot) counts, not the waiting turn (pt-codex)
        let boot = tracker.check_codex(now + 1_000);
        assert_eq!(boot.get_bool("working"), Some(true));
        assert_eq!(boot.get_i64("activeCount"), Some(1));

        // 3. Completing all turns & runs transitions cleanly back to idle (even if DB size stays same)
        SqliteDb::exec_test_sql(
            &state_db,
            &[
                &format!(
                    "UPDATE orchestration_v2_projection_provider_turns SET status = 'completed', completed_at = '{ts}';"
                ),
                &format!(
                    "UPDATE orchestration_v2_projection_runs SET status = 'completed', completed_at = '{ts}';"
                ),
            ],
        );
        let idle = tracker.poll(&ids, now + 2_000);
        for id in &ids {
            assert_eq!(
                idle.get(id).and_then(|v| v.get_bool("working")),
                Some(false),
                "{id} should return to idle"
            );
        }

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn codex_multi_account_attributes_rollouts_and_t3_via_creator_account_id() {
        let tmp = std::env::temp_dir().join(format!(
            "luw_codex_multi_act_{}_{}",
            std::process::id(),
            now_ms()
        ));
        let now = now_ms();
        let (y, m, d) = civil_from_days(now.div_euclid(86_400_000));
        let codex_dir = tmp.join(".codex");
        let sessions_dir = codex_dir
            .join("sessions")
            .join(format!("{:04}", y))
            .join(format!("{:02}", m))
            .join(format!("{:02}", d));
        let t3_userdata = tmp.join(".t3").join("userdata");
        fs::create_dir_all(&sessions_dir).unwrap();
        fs::create_dir_all(&t3_userdata).unwrap();

        // auth.json belongs to Account A, while the active Desktop rollout belongs to Account B
        fs::write(
            codex_dir.join("auth.json"),
            r#"{"tokens":{"account_id":"acct-a"}}"#,
        )
        .unwrap();
        let rollout_b = sessions_dir.join("rollout-2026-12-28-thread-b.jsonl");
        fs::write(
            &rollout_b,
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"}}\n",
        )
        .unwrap();

        let state5 = codex_dir.join("state_5.sqlite");
        let rollout_str = rollout_b.to_string_lossy().replace('\'', "''");
        SqliteDb::exec_test_sql(
            &state5,
            &[
                "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL, updated_at INTEGER NOT NULL, creator_account_id TEXT);",
                &format!(
                    "INSERT INTO threads VALUES \
                     ('thread-b', '{rollout_str}', {}, 'acct-b'),\
                     ('thread-t3', '', {}, 'acct-c');",
                    now / 1000,
                    now / 1000
                ),
            ],
        );

        let mut tracker = ActivityTracker::new(Some(tmp.clone()));
        let only_b = tracker.check_codex(now);
        assert_eq!(only_b.get_bool("working"), Some(true));
        assert_eq!(only_b.get_i64("activeCount"), Some(1));
        assert_eq!(
            only_b
                .get("activeAccountKeys")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>()),
            Some(vec!["acct-b"]),
            "rollout owned by acct-b must not be attributed to auth.json acct-a"
        );

        // Now add a simultaneous T3 Code Codex turn for thread-t3 (owned by acct-c)
        let ts = crate::time::format_iso_utc(now - 1_000);
        let statev2 = t3_userdata.join("statev2.sqlite");
        SqliteDb::exec_test_sql(
            &statev2,
            &[
                "CREATE TABLE orchestration_v2_projection_provider_threads (provider_thread_id TEXT PRIMARY KEY, thread_id TEXT, provider TEXT, status TEXT, updated_at TEXT, payload_json TEXT, driver TEXT, provider_instance_id TEXT);",
                "CREATE TABLE orchestration_v2_projection_provider_turns (provider_turn_id TEXT PRIMARY KEY, thread_id TEXT, provider_thread_id TEXT, status TEXT, started_at TEXT, completed_at TEXT);",
                &format!(
                    "INSERT INTO orchestration_v2_projection_provider_threads VALUES \
                     ('pt-t3', 'th-t3', 'codex', 'active', '{ts}', '{{\"nativeThreadRef\":{{\"nativeId\":\"thread-t3\"}}}}', 'codex', 'codex');"
                ),
                &format!(
                    "INSERT INTO orchestration_v2_projection_provider_turns VALUES \
                     ('turn-t3', 'th-t3', 'pt-t3', 'running', '{ts}', NULL);"
                ),
            ],
        );

        let both = tracker.check_codex(now + 1_000);
        assert_eq!(both.get_bool("working"), Some(true));
        assert_eq!(both.get_i64("activeCount"), Some(2));
        let mut keys: Vec<&str> = both
            .get("activeAccountKeys")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        keys.sort();
        assert_eq!(keys, vec!["acct-b", "acct-c"]);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resumed_codex_thread_reattributes_from_exhausted_creator_to_live_account() {
        let tmp = std::env::temp_dir().join(format!(
            "luw_codex_resume_act_{}_{}",
            std::process::id(),
            now_ms()
        ));
        let now = now_ms();
        let (y, m, d) = civil_from_days(now.div_euclid(86_400_000));
        let codex_dir = tmp.join(".codex");
        let sessions_dir = codex_dir
            .join("sessions")
            .join(format!("{:04}", y))
            .join(format!("{:02}", m))
            .join(format!("{:02}", d));
        fs::create_dir_all(&sessions_dir).unwrap();

        // Active auth switched to acct-healthy after acct-exhausted hit 0% limit.
        fs::write(
            codex_dir.join("auth.json"),
            r#"{"tokens":{"account_id":"acct-healthy"}}"#,
        )
        .unwrap();
        let healthy_reset_sec = (now / 1000) + 17_500;
        let exhausted_reset_sec = (now / 1000) + 14_000;
        let rollout = sessions_dir.join("rollout-2026-12-28-resumed.jsonl");
        fs::write(
            &rollout,
            format!(
                "{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\"}}}}\n\
                 {{\"type\":\"event_msg\",\"payload\":{{\"type\":\"token_count\",\"rate_limits\":{{\"primary\":{{\"used_percent\":43,\"resets_at\":{healthy_reset_sec}}}}}}}}}\n"
            ),
        )
        .unwrap();

        let state5 = codex_dir.join("state_5.sqlite");
        let rollout_str = rollout.to_string_lossy().replace('\'', "''");
        SqliteDb::exec_test_sql(
            &state5,
            &[
                "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL, updated_at INTEGER NOT NULL, creator_account_id TEXT);",
                &format!(
                    "INSERT INTO threads VALUES ('thread-resumed', '{rollout_str}', {}, 'acct-exhausted');",
                    now / 1000
                ),
            ],
        );

        let mut tracker = ActivityTracker::new(Some(tmp.clone()));
        tracker.set_codex_accounts(vec![
            CodexAccountHint {
                account_key: "acct-exhausted".into(),
                reset_at_sec: Some(exhausted_reset_sec),
                exhausted: true,
            },
            CodexAccountHint {
                account_key: "acct-healthy".into(),
                reset_at_sec: Some(healthy_reset_sec),
                exhausted: false,
            },
        ]);

        let res = tracker.check_codex(now);
        assert_eq!(res.get_bool("working"), Some(true));
        let keys: Vec<&str> = res
            .get("activeAccountKeys")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
            .unwrap_or_default();
        assert_eq!(
            keys,
            vec!["acct-healthy"],
            "exhausted creator_account_id must not receive the working dot"
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
