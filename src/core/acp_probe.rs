//! ACP JSON-RPC 2.0 Stdio Capability Prober
//!
//! Spawns an installed ACP-compatible CLI agent briefly with bounded timeouts, sends a
//! standard ACP `initialize` handshake over NDJSON stdio, extracts real `agentInfo`
//! (name, version), `protocolVersion`, `agentCapabilities`, and `authMethods`, and cleanly
//! terminates the child process without leaving orphans.

use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use crate::json::Json;
use crate::json_obj;
use crate::platform::process::spawn_in_job;

pub const DEFAULT_PROBE_TIMEOUT_MS: u32 = 5500;
const MAX_LINE_BYTES: usize = 128 * 1024;

fn is_truthy(val: Option<&Json>) -> bool {
    match val {
        None | Some(Json::Null) => false,
        Some(Json::Bool(b)) => *b,
        Some(Json::Num(n)) => *n != 0.0 && n.is_finite(),
        Some(Json::Str(s)) => !s.is_empty(),
        Some(Json::Arr(_)) | Some(Json::Obj(_)) => true,
    }
}

fn json_to_string_lossy(v: &Json) -> String {
    match v {
        Json::Null => String::new(),
        Json::Str(s) => s.clone(),
        Json::Bool(b) => b.to_string(),
        Json::Num(n) => {
            if n.is_finite() && n.fract() == 0.0 && n.abs() < 9007199254740992.0 {
                (*n as i64).to_string()
            } else {
                n.to_string()
            }
        }
        other => other.to_string_compact(),
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

pub fn summarize_capabilities(caps: Option<&Json>) -> Vec<String> {
    let Some(caps) = caps else {
        return Vec::new();
    };
    if !caps.is_object() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if is_truthy(caps.get("loadSession")) {
        out.push("loadSession".to_string());
    }
    if let Some(prompt_caps) = caps.get("promptCapabilities") {
        if is_truthy(prompt_caps.get("image")) {
            out.push("image".to_string());
        }
        if is_truthy(prompt_caps.get("audio")) {
            out.push("audio".to_string());
        }
        if is_truthy(prompt_caps.get("embeddedContext")) {
            out.push("context".to_string());
        }
    }
    if let Some(mcp_caps) = caps.get("mcpCapabilities") {
        if is_truthy(mcp_caps.get("http")) || is_truthy(mcp_caps.get("sse")) {
            out.push("mcp".to_string());
        }
    }
    out
}

pub fn resolve_acp_args(agent: &Json) -> Vec<String> {
    if let Some(binary) = agent.get("distribution").and_then(|d| d.get("binary")) {
        if let Some(entries) = binary.as_object() {
            let plat_key = current_platform_key();
            let entry = binary
                .get(plat_key)
                .or_else(|| entries.first().map(|(_, v)| v));
            if let Some(arr) = entry.and_then(|e| e.get("args")).and_then(|a| a.as_array()) {
                return arr
                    .iter()
                    .take(8)
                    .map(json_to_string_lossy)
                    .collect();
            }
        }
    }

    if let Some(arr) = agent
        .get("distribution")
        .and_then(|d| d.get("npx"))
        .and_then(|n| n.get("args"))
        .and_then(|a| a.as_array())
    {
        return arr
            .iter()
            .take(8)
            .map(json_to_string_lossy)
            .collect();
    }

    // Known standard CLI flags for ACP stdio mode
    match agent.get_str("id").unwrap_or("") {
        "antigravity-acp" | "opencode" | "opencode-v2" | "kiro" => vec!["acp".to_string()],
        "gemini" => vec!["--experimental-acp".to_string()],
        _ => Vec::new(),
    }
}

fn current_platform_key() -> &'static str {
    #[cfg(windows)]
    {
        "windows-x86_64"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "darwin-aarch64"
    }
    #[cfg(all(target_os = "macos", not(target_arch = "aarch64")))]
    {
        "darwin-x86_64"
    }
    #[cfg(all(not(windows), not(target_os = "macos"), target_arch = "aarch64"))]
    {
        "linux-aarch64"
    }
    #[cfg(all(not(windows), not(target_os = "macos"), not(target_arch = "aarch64")))]
    {
        "linux-x86_64"
    }
}

fn is_batch_script(exe_path: &str) -> bool {
    #[cfg(windows)]
    {
        let lower = exe_path.to_ascii_lowercase();
        lower.ends_with(".cmd") || lower.ends_with(".bat")
    }
    #[cfg(not(windows))]
    {
        let _ = exe_path;
        false
    }
}

#[cfg(windows)]
fn quote_cmd_arg(arg: &str) -> String {
    if arg.is_empty()
        || arg
            .bytes()
            .any(|b| matches!(b, b' ' | b'\t' | b'"' | b'&' | b'|' | b'<' | b'>' | b'^'))
    {
        format!("\"{}\"", arg.replace('"', "\"\""))
    } else {
        arg.to_string()
    }
}

fn parse_initialize_response(line: &str, fallback_agent_name: &str) -> Option<Json> {
    let trimmed = line.trim();
    if !trimmed.starts_with('{') {
        return None;
    }
    let msg = Json::parse(trimmed).ok()?;
    if msg.get_i64("id") != Some(1) {
        return None;
    }
    let has_result = is_truthy(msg.get("result"));
    let has_error = is_truthy(msg.get("error"));
    if !has_result && !has_error {
        return None;
    }

    if has_error {
        let reason = msg
            .get("error")
            .and_then(|e| e.get_str("message"))
            .filter(|s| !s.is_empty())
            .unwrap_or("rpc_error");
        return Some(json_obj! {
            "ok" => false,
            "reason" => reason,
        });
    }

    let empty = Json::object();
    let res = msg.get("result").unwrap_or(&empty);
    let protocol_version = match res.get("protocolVersion") {
        Some(v) if !v.is_null() => v.clone(),
        _ => Json::from(1i64),
    };
    let agent_name = res
        .get("agentInfo")
        .and_then(|i| i.get_str("name"))
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_agent_name)
        .to_string();
    let agent_version = res
        .get("agentInfo")
        .and_then(|i| i.get_str("version"))
        .unwrap_or("")
        .to_string();
    let capabilities = summarize_capabilities(res.get("agentCapabilities"));

    let auth_methods: Vec<Json> = res
        .get("authMethods")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .take(12)
                .map(|m| {
                    let id_raw = m
                        .get("id")
                        .map(json_to_string_lossy)
                        .unwrap_or_default();
                    let name_raw = m
                        .get("name")
                        .map(json_to_string_lossy)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| id_raw.clone());
                    let type_raw = m
                        .get("type")
                        .map(json_to_string_lossy)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "agent".to_string());
                    json_obj! {
                        "id" => truncate_chars(&id_raw, 64),
                        "name" => truncate_chars(&name_raw, 80),
                        "type" => truncate_chars(&type_raw, 32),
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    Some(json_obj! {
        "ok" => true,
        "protocolVersion" => protocol_version,
        "agentName" => agent_name,
        "agentVersion" => agent_version,
        "capabilities" => capabilities,
        "authMethods" => auth_methods,
    })
}

pub fn probe_acp_agent(exe_path: &str, agent: &Json, timeout_ms: u32) -> Json {
    if exe_path.trim().is_empty() {
        return json_obj! {
            "ok" => false,
            "reason" => "no_executable",
        };
    }

    let timeout = if timeout_ms == 0 {
        DEFAULT_PROBE_TIMEOUT_MS
    } else {
        timeout_ms
    };
    let args = resolve_acp_args(agent);

    let mut cmd = if is_batch_script(exe_path) {
        #[cfg(windows)]
        {
            let mut c = Command::new("cmd.exe");
            let mut full = String::new();
            full.push_str(&quote_cmd_arg(exe_path));
            for a in &args {
                full.push(' ');
                full.push_str(&quote_cmd_arg(a));
            }
            c.raw_arg(format!("/d /s /c \"{}\"", full));
            c
        }
        #[cfg(not(windows))]
        {
            let mut c = Command::new(exe_path);
            c.args(&args);
            c
        }
    } else {
        let mut c = Command::new(exe_path);
        c.args(&args);
        c
    };

    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let (mut child, mut job) = match spawn_in_job(&mut cmd) {
        Ok(pair) => pair,
        Err(_) => {
            return json_obj! {
                "ok" => false,
                "reason" => "spawn_failed",
            };
        }
    };

    let Some(mut stdin) = child.stdin.take() else {
        job.terminate();
        let _ = child.kill();
        let _ = child.wait();
        return json_obj! {
            "ok" => false,
            "reason" => "stdin_failed",
        };
    };

    let Some(mut stdout) = child.stdout.take() else {
        drop(stdin);
        job.terminate();
        let _ = child.kill();
        let _ = child.wait();
        return json_obj! {
            "ok" => false,
            "reason" => "spawn_error",
        };
    };

    let fallback_name = agent.get_str("name").unwrap_or("").to_string();
    let (tx, rx) = mpsc::channel::<Json>();

    thread::spawn(move || {
        let mut buffer = String::new();
        let mut chunk = [0u8; 4096];
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) => {
                    // Process any trailing line without newline
                    if !buffer.is_empty() {
                        if let Some(parsed) = parse_initialize_response(&buffer, &fallback_name) {
                            let _ = tx.send(parsed);
                            return;
                        }
                    }
                    let _ = tx.send(json_obj! {
                        "ok" => false,
                        "reason" => "exited_before_init",
                    });
                    return;
                }
                Ok(n) => {
                    buffer.push_str(&String::from_utf8_lossy(&chunk[..n]));
                    if buffer.len() > MAX_LINE_BYTES * 4 {
                        let start = buffer.len() - MAX_LINE_BYTES;
                        let safe_start = buffer
                            .char_indices()
                            .find(|(idx, _)| *idx >= start)
                            .map(|(idx, _)| idx)
                            .unwrap_or(buffer.len());
                        buffer.drain(..safe_start);
                    }

                    while let Some(nl_pos) = buffer.find('\n') {
                        let line = buffer[..nl_pos].trim_end_matches('\r').to_string();
                        buffer.drain(..=nl_pos);
                        if let Some(parsed) = parse_initialize_response(&line, &fallback_name) {
                            let _ = tx.send(parsed);
                            return;
                        }
                    }
                }
                Err(_) => {
                    let _ = tx.send(json_obj! {
                        "ok" => false,
                        "reason" => "exited_before_init",
                    });
                    return;
                }
            }
        }
    });

    let init_msg = format!(
        "{}\n",
        json_obj! {
            "jsonrpc" => "2.0",
            "id" => 1i64,
            "method" => "initialize",
            "params" => json_obj! {
                "protocolVersion" => 1i64,
                "clientInfo" => json_obj! {
                    "name" => "live-usage-watch",
                    "version" => "1.0.0",
                },
                "clientCapabilities" => json_obj! {
                    "fs" => json_obj! {
                        "readTextFile" => false,
                        "writeTextFile" => false,
                    },
                },
            },
        }
        .to_string_compact()
    );

    if stdin.write_all(init_msg.as_bytes()).is_err() || stdin.flush().is_err() {
        drop(stdin);
        job.terminate();
        let _ = child.kill();
        let _ = child.wait();
        return json_obj! {
            "ok" => false,
            "reason" => "stdin_failed",
        };
    }

    let result = match rx.recv_timeout(Duration::from_millis(timeout as u64)) {
        Ok(res) => res,
        Err(RecvTimeoutError::Timeout) => json_obj! {
            "ok" => false,
            "reason" => "timeout",
        },
        Err(RecvTimeoutError::Disconnected) => json_obj! {
            "ok" => false,
            "reason" => "exited_before_init",
        },
    };

    drop(stdin);
    // Kill entire process tree (e.g. cmd.exe -> node/agent -> MCP servers) so reader thread
    // sees EOF immediately and zero orphan processes survive.
    job.terminate();
    let _ = child.kill();
    let _ = child.wait();
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_capabilities_cleanly() {
        let caps = json_obj! {
            "loadSession" => true,
            "promptCapabilities" => json_obj! {
                "image" => true,
                "audio" => false,
                "embeddedContext" => true,
            },
            "mcpCapabilities" => json_obj! {
                "http" => true,
            },
        };
        assert_eq!(
            summarize_capabilities(Some(&caps)),
            vec!["loadSession", "image", "context", "mcp"]
        );
        assert!(summarize_capabilities(None).is_empty());
        assert!(summarize_capabilities(Some(&Json::Null)).is_empty());
    }

    #[test]
    fn resolves_acp_args_from_distribution_and_known_ids() {
        let binary_agent = json_obj! {
            "id" => "custom",
            "distribution" => json_obj! {
                "binary" => json_obj! {
                    "windows-x86_64" => json_obj! {
                        "args" => vec!["--acp", "--stdio"],
                    },
                },
            },
        };
        assert_eq!(resolve_acp_args(&binary_agent), vec!["--acp", "--stdio"]);

        let npx_agent = json_obj! {
            "id" => "custom-npx",
            "distribution" => json_obj! {
                "npx" => json_obj! {
                    "args" => vec!["serve"],
                },
            },
        };
        assert_eq!(resolve_acp_args(&npx_agent), vec!["serve"]);

        assert_eq!(
            resolve_acp_args(&json_obj! { "id" => "antigravity-acp" }),
            vec!["acp"]
        );
        assert_eq!(
            resolve_acp_args(&json_obj! { "id" => "opencode" }),
            vec!["acp"]
        );
        assert_eq!(
            resolve_acp_args(&json_obj! { "id" => "opencode-v2" }),
            vec!["acp"]
        );
        assert_eq!(
            resolve_acp_args(&json_obj! { "id" => "kiro" }),
            vec!["acp"]
        );
        assert_eq!(
            resolve_acp_args(&json_obj! { "id" => "gemini" }),
            vec!["--experimental-acp"]
        );
        assert!(resolve_acp_args(&json_obj! { "id" => "unknown" }).is_empty());
    }

    #[test]
    fn parses_initialize_responses() {
        let ok_line = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"name":"DemoAgent","version":"2.1.0"},"agentCapabilities":{"loadSession":true,"mcpCapabilities":{"sse":true}},"authMethods":[{"id":"oauth","name":"OAuth Login","type":"oauth"}]}}"#;
        let parsed = parse_initialize_response(ok_line, "Fallback").unwrap();
        assert_eq!(parsed.get_bool("ok"), Some(true));
        assert_eq!(parsed.get_i64("protocolVersion"), Some(1));
        assert_eq!(parsed.get_str("agentName"), Some("DemoAgent"));
        assert_eq!(parsed.get_str("agentVersion"), Some("2.1.0"));
        assert_eq!(
            parsed
                .get("capabilities")
                .and_then(|c| c.as_array())
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            parsed
                .get("authMethods")
                .and_then(|a| a.as_array())
                .unwrap()
                .len(),
            1
        );

        let err_line = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"unsupported"}}"#;
        let parsed_err = parse_initialize_response(err_line, "Fallback").unwrap();
        assert_eq!(parsed_err.get_bool("ok"), Some(false));
        assert_eq!(parsed_err.get_str("reason"), Some("unsupported"));

        assert!(parse_initialize_response("not json", "Fallback").is_none());
        assert!(parse_initialize_response(r#"{"jsonrpc":"2.0","id":2,"result":{}}"#, "Fallback").is_none());
    }

    #[test]
    fn probe_rejects_empty_executable() {
        let res = probe_acp_agent("", &json_obj! { "id" => "demo" }, 500);
        assert_eq!(res.get_bool("ok"), Some(false));
        assert_eq!(res.get_str("reason"), Some("no_executable"));
    }
}
