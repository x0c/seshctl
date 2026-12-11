//! Opt-in inbound ACP v1 stdio client backend.
//!
//! Speaks line-delimited JSON-RPC 2.0 over stdio to an upstream ACP runtime
//! entrypoint (Phase 1 pilot: native `opencode acp`), keeping run locks,
//! idempotency, audit logging, approval policy, and cancellation in SeshCtl.

use std::env;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};

use crate::errors::ControlError;
use crate::VERSION;

pub const ACP_PANE_PREFIX: &str = "acp:";

/// Honest per-runtime capability descriptor for the opt-in inbound ACP client backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct AcpRuntimeSpec {
    pub runtime: &'static str,
    pub enabled: bool,
    pub default_command: &'static [&'static str],
    pub supports_silent_resume: bool,
    pub supports_load: bool,
    pub supports_stdio_mcp: bool,
    pub notes: &'static str,
}

const ACP_RUNTIME_SPECS: &[AcpRuntimeSpec] = &[
    AcpRuntimeSpec {
        runtime: "opencode",
        enabled: true,
        default_command: &["opencode", "acp"],
        supports_silent_resume: true,
        supports_load: true,
        supports_stdio_mcp: true,
        notes: "Native OpenCode ACP entrypoint; verified with loopback inference.",
    },
    AcpRuntimeSpec {
        runtime: "codex",
        enabled: true,
        default_command: &["codex-acp"],
        supports_silent_resume: true,
        supports_load: true,
        supports_stdio_mcp: true,
        notes: "Uses codex-acp adapter; filters adapter model-metadata warning chunks.",
    },
    AcpRuntimeSpec {
        runtime: "claude",
        enabled: true,
        default_command: &["claude-agent-acp"],
        supports_silent_resume: true,
        supports_load: true,
        supports_stdio_mcp: true,
        notes: "Uses claude-agent-acp adapter; supports approval round-trips.",
    },
    AcpRuntimeSpec {
        runtime: "pi",
        enabled: true,
        default_command: &["pi-acp"],
        supports_silent_resume: false,
        supports_load: true,
        supports_stdio_mcp: false,
        notes: "Uses pi-acp adapter; resumes via session/load only, refuses per-session stdio MCP, and filters startup version banners.",
    },
    AcpRuntimeSpec {
        runtime: "cursor",
        enabled: false,
        default_command: &["agent", "acp"],
        supports_silent_resume: false,
        supports_load: true,
        supports_stdio_mcp: false,
        notes: "Requires interactive 'agent login' and ACP authenticate(cursor_login); remains gated until authenticated cross-process verification passes.",
    },
    AcpRuntimeSpec {
        runtime: "antigravity",
        enabled: true,
        default_command: &["agy", "acp"],
        supports_silent_resume: true,
        supports_load: true,
        supports_stdio_mcp: false,
        notes: "Native Antigravity ACP entrypoint (agy acp); verified cross-process exact resume and recall, refuses per-session stdio MCP.",
    },
];

/// Return the static inbound ACP capability table across all active runtimes.
pub fn acp_runtime_specs() -> &'static [AcpRuntimeSpec] {
    ACP_RUNTIME_SPECS
}

/// Look up the inbound ACP capability descriptor for `runtime`.
pub fn acp_runtime_spec(runtime: &str) -> Option<&'static AcpRuntimeSpec> {
    ACP_RUNTIME_SPECS.iter().find(|s| s.runtime == runtime)
}

/// Returns true when a stored session `pane` marker belongs to the inbound ACP backend.
pub fn is_acp_pane(pane: Option<&str>) -> bool {
    pane.is_some_and(|p| p.starts_with(ACP_PANE_PREFIX))
}

/// Returns true when `runtime` is enabled for the opt-in inbound ACP client backend.
pub fn supports_inbound_acp(runtime: &str) -> bool {
    acp_runtime_spec(runtime).is_some_and(|s| s.enabled)
}

/// Reject per-session stdio MCP servers for runtimes whose ACP adapter does not
/// actually launch configured servers (e.g., `pi-acp`).
pub fn validate_acp_mcp_support(runtime: &str, mcp_servers: &[Value]) -> Result<(), ControlError> {
    if mcp_servers.is_empty() {
        return Ok(());
    }
    let Some(spec) = acp_runtime_spec(runtime) else {
        return Err(ControlError::unsupported(format!(
            "Inbound ACP backend does not recognize runtime {runtime:?}."
        )));
    };
    if !spec.supports_stdio_mcp {
        return Err(ControlError::unsupported(format!(
            "Inbound ACP for {runtime:?} does not support per-session stdio MCP servers."
        ))
        .with_hint(spec.notes));
    }
    Ok(())
}

/// Resolve the argv used to launch the upstream ACP stdio server for `runtime`.
///
/// Supports an explicit `SESHCTL_ACP_CMD_<RUNTIME_UPPER>` override (JSON string
/// array or whitespace-separated argv) for deterministic isolated testing.
pub fn acp_command_for_runtime(runtime: &str) -> Result<Vec<String>, ControlError> {
    let Some(spec) = acp_runtime_spec(runtime) else {
        return Err(ControlError::unsupported(format!(
            "Inbound ACP backend does not support runtime {runtime:?}."
        ))
        .with_hint("Use --backend tmux (the default) for unsupported runtimes."));
    };
    if !spec.enabled {
        return Err(ControlError::unsupported(format!(
            "Inbound ACP backend is not yet enabled for {runtime:?}: {}",
            spec.notes
        ))
        .with_hint("Use --backend tmux (the default) until authenticated verification passes."));
    }
    let env_key = format!("SESHCTL_ACP_CMD_{}", runtime.to_ascii_uppercase());
    if let Ok(raw) = env::var(&env_key) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            if trimmed.starts_with('[') {
                let parsed: Vec<String> = serde_json::from_str(trimmed).map_err(|e| {
                    ControlError::usage(format!("Invalid JSON array in {env_key}: {e}"))
                })?;
                if !parsed.is_empty() {
                    return Ok(parsed);
                }
            } else {
                let parts: Vec<String> = trimmed.split_whitespace().map(str::to_string).collect();
                if !parts.is_empty() {
                    return Ok(parts);
                }
            }
        }
    }
    Ok(spec
        .default_command
        .iter()
        .map(|s| (*s).to_string())
        .collect())
}

/// Detect adapter-injected diagnostic or startup banner chunks that some ACP
/// bridges emit as `agent_message_chunk` notifications (not real model output).
pub fn is_adapter_diagnostic_chunk(runtime: &str, text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    match runtime {
        "codex" => {
            lower.contains("model metadata for")
                && (lower.contains("not found") || lower.contains("fallback"))
        }
        "pi" => {
            (lower.starts_with("pi v") || lower.starts_with("pi-acp v"))
                && !trimmed.contains('\n')
                && trimmed.len() <= 80
        }
        _ => false,
    }
}

#[derive(Debug)]
enum Incoming {
    Message(Value),
    Eof,
}

#[derive(Debug, Clone)]
pub struct AcpPromptOutcome {
    pub stop_reason: String,
    pub final_response: String,
    pub cancelled: bool,
}

/// Short-lived synchronous ACP v1 stdio client connection.
pub struct AcpClientProcess {
    runtime: String,
    child: Child,
    stdin: ChildStdin,
    rx: Receiver<Incoming>,
    next_id: u64,
}

impl AcpClientProcess {
    pub fn spawn(runtime: &str, argv: &[String], cwd: &str) -> Result<Self, ControlError> {
        let Some((program, args)) = argv.split_first() else {
            return Err(ControlError::usage("ACP command argv is empty."));
        };
        let mut child = Command::new(program)
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                ControlError::unavailable(format!("Unable to launch ACP runtime {program:?}: {e}"))
            })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| ControlError::unavailable("ACP runtime child did not expose stdin."))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ControlError::unavailable("ACP runtime child did not expose stdout."))?;

        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(raw) => {
                        let trimmed = raw.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                            if val.is_object() && tx.send(Incoming::Message(val)).is_err() {
                                return;
                            }
                        }
                        // Ignore non-JSON diagnostic noise on stdout so it never
                        // masquerades as protocol completion evidence.
                    }
                    Err(_) => break,
                }
            }
            let _ = tx.send(Incoming::Eof);
        });

        Ok(Self {
            runtime: runtime.to_string(),
            child,
            stdin,
            rx,
            next_id: 0,
        })
    }

    fn send_json(&mut self, value: &Value) -> Result<(), ControlError> {
        let line = serde_json::to_string(value)
            .map_err(|e| ControlError::unavailable(format!("ACP encode error: {e}")))?;
        writeln!(self.stdin, "{line}")
            .and_then(|()| self.stdin.flush())
            .map_err(|e| ControlError::unavailable(format!("ACP write error: {e}")))
    }

    fn handle_agent_request(
        &mut self,
        id: &Value,
        method: &str,
        params: &Value,
        auto_approve: bool,
    ) -> Result<(), ControlError> {
        if method == "session/request_permission" {
            let options = params
                .get("options")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let preferred_kinds: &[&str] = if auto_approve {
                &["allow_once", "allow_always"]
            } else {
                &["reject_once", "reject_always"]
            };
            let chosen = preferred_kinds.iter().find_map(|wanted| {
                options.iter().find_map(|opt| {
                    let kind = opt.get("kind").and_then(Value::as_str)?;
                    let opt_id = opt.get("optionId").and_then(Value::as_str)?;
                    if kind == *wanted {
                        Some(opt_id.to_string())
                    } else {
                        None
                    }
                })
            });
            let outcome = match chosen {
                Some(option_id) => json!({"outcome": "selected", "optionId": option_id}),
                None => json!({"outcome": "cancelled"}),
            };
            return self.send_json(&json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {"outcome": outcome},
            }));
        }
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32601, "message": format!("Client method not supported: {method}")},
        }))
    }

    fn call(
        &mut self,
        method: &str,
        params: Value,
        auto_approve: bool,
        timeout: Duration,
    ) -> Result<Result<Value, Value>, ControlError> {
        self.next_id += 1;
        let req_id = self.next_id;
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": method,
            "params": params,
        }))?;

        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ControlError::wait_timeout(format!(
                    "ACP {method} timed out after {}s.",
                    timeout.as_secs()
                )));
            }
            match self
                .rx
                .recv_timeout(remaining.min(Duration::from_millis(100)))
            {
                Ok(Incoming::Message(msg)) => {
                    let msg_method = msg.get("method").and_then(Value::as_str);
                    let msg_id = msg.get("id");
                    if let (Some(m), Some(id)) = (msg_method, msg_id) {
                        let req_params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
                        let _ = self.handle_agent_request(id, m, &req_params, auto_approve);
                        continue;
                    }
                    if msg_id.and_then(Value::as_u64) == Some(req_id) {
                        if let Some(err) = msg.get("error") {
                            return Ok(Err(err.clone()));
                        }
                        return Ok(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
                    }
                }
                Ok(Incoming::Eof) => {
                    return Err(ControlError::unavailable(format!(
                        "ACP runtime closed stdout before responding to {method}."
                    )));
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(ControlError::unavailable(format!(
                        "ACP runtime stdout channel disconnected during {method}."
                    )));
                }
            }
        }
    }

    pub fn initialize(&mut self, timeout: Duration) -> Result<Value, ControlError> {
        let resp = self.call(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": {},
                "clientInfo": {"name": "seshctl", "version": VERSION},
            }),
            false,
            timeout,
        )?;
        match resp {
            Ok(result) => Ok(result),
            Err(err) => Err(map_rpc_error("initialize", &err)),
        }
    }

    pub fn session_new(
        &mut self,
        cwd: &str,
        mcp_servers: &[Value],
        timeout: Duration,
    ) -> Result<String, ControlError> {
        let resp = self.call(
            "session/new",
            json!({
                "cwd": cwd,
                "mcpServers": mcp_servers,
            }),
            false,
            timeout,
        )?;
        match resp {
            Ok(result) => {
                let sid = result
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        ControlError::unavailable("ACP session/new returned no sessionId.")
                    })?;
                Ok(sid.to_string())
            }
            Err(err) => Err(map_rpc_error("session/new", &err)),
        }
    }

    /// Resume or load an exact existing session by `session_id`; never creates a
    /// replacement session when the ID is missing.
    pub fn session_resume_exact(
        &mut self,
        session_id: &str,
        cwd: &str,
        mcp_servers: &[Value],
        init_result: &Value,
        timeout: Duration,
    ) -> Result<(), ControlError> {
        validate_acp_mcp_support(&self.runtime, mcp_servers)?;
        let params = json!({
            "sessionId": session_id,
            "cwd": cwd,
            "mcpServers": mcp_servers,
        });
        let spec_allows_resume =
            acp_runtime_spec(&self.runtime).is_none_or(|s| s.supports_silent_resume);
        let supports_resume = spec_allows_resume
            && init_result
                .get("agentCapabilities")
                .and_then(|c| c.get("sessionCapabilities"))
                .and_then(|s| s.get("resume"))
                .is_some_and(|v| !v.is_null() && v != &Value::Bool(false));

        if supports_resume {
            match self.call("session/resume", params.clone(), false, timeout)? {
                Ok(_) => return Ok(()),
                Err(err) if err.get("code").and_then(Value::as_i64) == Some(-32601) => {
                    // Fall through to session/load only on method-not-found.
                }
                Err(err) => return Err(map_resume_rpc_error(session_id, &err)),
            }
        }

        match self.call("session/load", params, false, timeout)? {
            Ok(_) => Ok(()),
            Err(err) => Err(map_resume_rpc_error(session_id, &err)),
        }
    }

    pub fn session_prompt<FChunk, FCancel>(
        &mut self,
        session_id: &str,
        prompt_blocks: &[Value],
        auto_approve: bool,
        mut on_chunk: FChunk,
        mut should_cancel: FCancel,
        timeout: Duration,
    ) -> Result<AcpPromptOutcome, ControlError>
    where
        FChunk: FnMut(&str),
        FCancel: FnMut() -> bool,
    {
        self.next_id += 1;
        let req_id = self.next_id;
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "id": req_id,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": prompt_blocks,
            },
        }))?;

        let deadline = Instant::now() + timeout;
        let mut collected = String::new();
        let mut cancel_sent = false;
        let mut cancel_deadline: Option<Instant> = None;

        loop {
            if !cancel_sent && should_cancel() {
                let _ = self.send_json(&json!({
                    "jsonrpc": "2.0",
                    "method": "session/cancel",
                    "params": {"sessionId": session_id},
                }));
                cancel_sent = true;
                cancel_deadline = Some(Instant::now() + Duration::from_secs(5));
            }
            if let Some(cdl) = cancel_deadline {
                if Instant::now() >= cdl {
                    return Ok(AcpPromptOutcome {
                        stop_reason: "cancelled".into(),
                        final_response: collected,
                        cancelled: true,
                    });
                }
            }
            if Instant::now() >= deadline {
                return Err(ControlError::wait_timeout(format!(
                    "ACP session/prompt timed out after {}s.",
                    timeout.as_secs()
                )));
            }

            match self.rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Incoming::Message(msg)) => {
                    let msg_method = msg.get("method").and_then(Value::as_str);
                    let msg_id = msg.get("id");
                    if let (Some(m), Some(id)) = (msg_method, msg_id) {
                        let req_params = msg.get("params").cloned().unwrap_or_else(|| json!({}));
                        let _ = self.handle_agent_request(id, m, &req_params, auto_approve);
                        continue;
                    }
                    if msg_method == Some("session/update") {
                        if !cancel_sent {
                            if let Some(text) = extract_agent_chunk_text(&msg, session_id) {
                                if !is_adapter_diagnostic_chunk(&self.runtime, text) {
                                    collected.push_str(text);
                                    on_chunk(text);
                                }
                            }
                        }
                        continue;
                    }
                    if msg_id.and_then(Value::as_u64) == Some(req_id) {
                        if let Some(err) = msg.get("error") {
                            if cancel_sent {
                                return Ok(AcpPromptOutcome {
                                    stop_reason: "cancelled".into(),
                                    final_response: collected,
                                    cancelled: true,
                                });
                            }
                            return Err(map_rpc_error("session/prompt", err));
                        }
                        let stop_reason = msg
                            .get("result")
                            .and_then(|r| r.get("stopReason"))
                            .and_then(Value::as_str)
                            .unwrap_or(if cancel_sent { "cancelled" } else { "end_turn" })
                            .to_string();
                        let cancelled = cancel_sent || stop_reason == "cancelled";
                        return Ok(AcpPromptOutcome {
                            stop_reason,
                            final_response: collected,
                            cancelled,
                        });
                    }
                }
                Ok(Incoming::Eof) => {
                    if cancel_sent {
                        return Ok(AcpPromptOutcome {
                            stop_reason: "cancelled".into(),
                            final_response: collected,
                            cancelled: true,
                        });
                    }
                    return Err(ControlError::unavailable(
                        "ACP runtime closed stdout before completing session/prompt.",
                    ));
                }
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(ControlError::unavailable(
                        "ACP runtime stdout channel disconnected during session/prompt.",
                    ));
                }
            }
        }
    }
}

impl Drop for AcpClientProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn extract_agent_chunk_text<'a>(msg: &'a Value, expected_session_id: &str) -> Option<&'a str> {
    let params = msg.get("params")?;
    if let Some(sid) = params.get("sessionId").and_then(Value::as_str) {
        if sid != expected_session_id {
            return None;
        }
    }
    let update = params.get("update")?;
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("agent_message_chunk") {
        return None;
    }
    let content = update.get("content")?;
    if content.get("type").and_then(Value::as_str) == Some("text") {
        content.get("text").and_then(Value::as_str)
    } else {
        None
    }
}

fn map_rpc_error(method: &str, err: &Value) -> ControlError {
    let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32000);
    let message = err
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("ACP error");
    ControlError::unavailable(format!("ACP {method} failed ({code}): {message}"))
}

fn map_resume_rpc_error(session_id: &str, err: &Value) -> ControlError {
    let code = err.get("code").and_then(Value::as_i64).unwrap_or(-32000);
    let message = err
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("session not found");
    let lower = message.to_ascii_lowercase();
    if lower.contains("not found")
        || lower.contains("unknown")
        || lower.contains("no such")
        || lower.contains("missing")
        || lower.contains("failed to read session")
        || code == -32002
        || code == -32602
    {
        return ControlError::not_found(format!(
            "ACP session {session_id:?} was not found and will not be created: {message}"
        ));
    }
    ControlError::unavailable(format!(
        "ACP exact resume for {session_id:?} failed ({code}): {message}"
    ))
}
