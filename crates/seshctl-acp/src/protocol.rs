//! ACP JSON-RPC 2.0 protocol constants, error mapping, and parameter validation.

use std::collections::HashSet;
use std::path::Path;

use serde_json::{json, Map, Value};
use seshctl_core::controller::SessionController;
use seshctl_core::errors::ControlError;
use seshctl_core::models::{RunResult, RunState};

/// Latest stable ACP wire major version.
pub const ACP_WIRE_MAJOR: u32 = 1;
/// Preview ACP wire major version supported side-by-side via `initialize` negotiation.
pub const ACP_PREVIEW_MAJOR: u32 = 2;
/// Pinned released ACP v1 schema baseline.
pub const ACP_SCHEMA_BASELINE: &str = "schema-v1.27.0";
/// Supported negotiated protocol versions in ascending order.
pub const SUPPORTED_PROTOCOL_VERSIONS: &[u64] = &[1, 2];

pub const MCP_BASELINE_URL: &str =
    "https://agentclientprotocol.com/protocol/v1/session-setup#mcp-servers";

// JSON-RPC 2.0 & ACP standard error codes
pub const ERR_INVALID_REQUEST: i64 = -32600;
pub const ERR_METHOD_NOT_FOUND: i64 = -32601;
pub const ERR_INVALID_PARAMS: i64 = -32602;
pub const ERR_INTERNAL: i64 = -32603;
pub const ERR_SESSION_NOT_FOUND: i64 = -32002;
pub const ERR_UNSUPPORTED_VERSION: i64 = -32022;

#[derive(Debug, Clone)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }

    pub fn to_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("code".into(), json!(self.code));
        obj.insert("message".into(), Value::String(self.message.clone()));
        if let Some(ref data) = self.data {
            obj.insert("data".into(), data.clone());
        }
        Value::Object(obj)
    }
}

/// Enforce the ACP v1 stdio MCP baseline before opening stdio for a runtime.
///
/// Profiles that cannot honor per-session stdio MCP (`cursor`, `pi`, `antigravity`)
/// are refused before any protocol bytes reach stdout.
pub fn require_stdio_mcp_baseline(
    controller: &dyn SessionController,
    runtime: &str,
) -> Result<(), ControlError> {
    let caps = controller.capabilities(runtime).map_err(|exc| {
        ControlError::unsupported(format!(
            "Runtime {runtime:?} cannot be served over ACP: the stdio MCP baseline could not be verified (backend probe refused: {}). {MCP_BASELINE_URL}",
            exc.code
        ))
        .with_hint("Serve a baseline-conformant runtime (claude, codex, opencode) instead.")
    })?;
    let supported = caps
        .get("mcp_configuration")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || caps.get("mcp").and_then(Value::as_str) == Some("supported");
    if !supported {
        return Err(ControlError::unsupported(format!(
            "Runtime {runtime:?} cannot be served over ACP: stable v1 requires stdio MCP support, but this runtime/controller reports no stdio MCP baseline. {MCP_BASELINE_URL}"
        ))
        .with_hint(
            "Serve a baseline-conformant runtime (claude, codex, opencode) instead; direct SDK/CLI control is unaffected.",
        ));
    }
    Ok(())
}

pub(crate) fn control_err_to_rpc(err: &ControlError, session_id: Option<&str>) -> RpcError {
    let (code, data) = match err.code.as_str() {
        "usage_error" | "unsupported" | "model_selection_unsupported" => {
            (ERR_INVALID_PARAMS, json!({"code": err.code}))
        }
        "not_found" => {
            let mut d = Map::new();
            d.insert("code".into(), Value::String(err.code.clone()));
            if let Some(sid) = session_id {
                d.insert("sessionId".into(), Value::String(sid.to_string()));
            }
            (ERR_SESSION_NOT_FOUND, Value::Object(d))
        }
        _ => (ERR_INTERNAL, json!({"code": err.code})),
    };
    RpcError::new(code, err.message.clone()).with_data(data)
}

/// Refuse non-empty `additionalDirectories` (unadvertised optional capability).
pub(crate) fn reject_additional_directories(params: &Value) -> Result<(), RpcError> {
    let Some(val) = params.get("additionalDirectories") else {
        return Ok(());
    };
    if val.is_null() {
        return Ok(());
    }
    match val.as_array() {
        Some(arr) if arr.is_empty() => Ok(()),
        Some(_) => Err(RpcError::new(
            ERR_INVALID_PARAMS,
            "additionalDirectories is not supported by this ACP adapter",
        )),
        None => Err(RpcError::new(
            ERR_INVALID_PARAMS,
            "additionalDirectories must be an array",
        )),
    }
}

/// Validate an absolute `cwd` parameter.
pub(crate) fn validate_cwd(
    params: &Value,
    method: &str,
    required: bool,
) -> Result<Option<String>, RpcError> {
    match params.get("cwd") {
        None | Some(Value::Null) => {
            if required {
                Err(RpcError::new(
                    ERR_INVALID_PARAMS,
                    format!("{method} requires an absolute cwd"),
                ))
            } else {
                Ok(None)
            }
        }
        Some(Value::String(s)) if !s.is_empty() => {
            if !Path::new(s).is_absolute() {
                return Err(RpcError::new(
                    ERR_INVALID_PARAMS,
                    format!("{method} cwd must be an absolute path"),
                ));
            }
            Ok(Some(s.clone()))
        }
        _ => Err(RpcError::new(
            ERR_INVALID_PARAMS,
            format!("{method} cwd must be a nonempty absolute path string"),
        )),
    }
}

/// Normalize ACP `mcpServers` entries into neutral `seshctl-core` stdio server objects.
///
/// Supports both v1 (`type` omitted, `env` as `[{name, value}]`) and v2
/// (`type: "stdio"`, `args`/`env` optional). Rejects duplicates, relative
/// commands, and unsupported transports with `-32602`.
pub(crate) fn normalize_acp_mcp_servers(
    raw: Option<&Value>,
    version: u64,
) -> Result<Vec<Value>, RpcError> {
    let Some(val) = raw else {
        return Ok(Vec::new());
    };
    if val.is_null() {
        return Ok(Vec::new());
    }
    let arr = val
        .as_array()
        .ok_or_else(|| RpcError::new(ERR_INVALID_PARAMS, "mcpServers must be an array"))?;

    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let obj = entry.as_object().ok_or_else(|| {
            RpcError::new(
                ERR_INVALID_PARAMS,
                "Each mcpServers entry must be an object",
            )
        })?;
        let transport = obj.get("type").and_then(Value::as_str);
        if version >= 2 && transport.is_none() {
            return Err(RpcError::new(
                ERR_INVALID_PARAMS,
                "ACP v2 requires an explicit 'type' discriminator on every mcpServers entry",
            ));
        }
        if let Some(t) = transport {
            if t != "stdio" {
                return Err(RpcError::new(
                    ERR_INVALID_PARAMS,
                    format!("Unsupported MCP transport {t:?}; only 'stdio' is supported"),
                ));
            }
        }
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                RpcError::new(ERR_INVALID_PARAMS, "MCP server requires a nonempty name")
            })?;
        if !seen.insert(name.to_string()) {
            return Err(RpcError::new(
                ERR_INVALID_PARAMS,
                format!("Duplicate MCP server name: {name:?}"),
            ));
        }
        let command = obj
            .get("command")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                RpcError::new(ERR_INVALID_PARAMS, "MCP server requires a nonempty command")
            })?;
        if !Path::new(command).is_absolute() {
            return Err(RpcError::new(
                ERR_INVALID_PARAMS,
                format!("MCP stdio command must be an absolute path: {command:?}"),
            ));
        }
        let args: Vec<Value> = match obj.get("args") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(a)) => a.clone(),
            _ => {
                return Err(RpcError::new(
                    ERR_INVALID_PARAMS,
                    "MCP server args must be an array of strings",
                ))
            }
        };
        let mut env_map = Map::new();
        if let Some(raw_env) = obj.get("env") {
            match raw_env {
                Value::Null => {}
                Value::Array(items) => {
                    for item in items {
                        let eobj = item.as_object().ok_or_else(|| {
                            RpcError::new(
                                ERR_INVALID_PARAMS,
                                "MCP env entries must be {name, value} objects",
                            )
                        })?;
                        let k = eobj.get("name").and_then(Value::as_str).ok_or_else(|| {
                            RpcError::new(ERR_INVALID_PARAMS, "MCP env entry requires 'name'")
                        })?;
                        let v = eobj.get("value").and_then(Value::as_str).ok_or_else(|| {
                            RpcError::new(ERR_INVALID_PARAMS, "MCP env entry requires 'value'")
                        })?;
                        env_map.insert(k.to_string(), Value::String(v.to_string()));
                    }
                }
                Value::Object(map) => {
                    for (k, v) in map {
                        let s = v.as_str().ok_or_else(|| {
                            RpcError::new(ERR_INVALID_PARAMS, "MCP env values must be strings")
                        })?;
                        env_map.insert(k.clone(), Value::String(s.to_string()));
                    }
                }
                _ => {
                    return Err(RpcError::new(
                        ERR_INVALID_PARAMS,
                        "MCP env must be an array of {name, value} entries",
                    ))
                }
            }
        }
        out.push(json!({
            "type": "stdio",
            "name": name,
            "command": command,
            "args": args,
            "env": env_map,
        }));
    }
    Ok(out)
}

pub(crate) fn validate_prompt_blocks(raw: Option<&Value>) -> Result<Vec<Value>, RpcError> {
    let arr = raw
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| {
            RpcError::new(
                ERR_INVALID_PARAMS,
                "prompt must be a nonempty array of content blocks",
            )
        })?;
    let mut blocks = Vec::with_capacity(arr.len());
    for item in arr {
        let obj = item.as_object().ok_or_else(|| {
            RpcError::new(
                ERR_INVALID_PARAMS,
                "Each prompt content block must be an object",
            )
        })?;
        match obj.get("type").and_then(Value::as_str) {
            Some("text") => {
                let text = obj.get("text").and_then(Value::as_str).ok_or_else(|| {
                    RpcError::new(ERR_INVALID_PARAMS, "text block requires string 'text'")
                })?;
                blocks.push(json!({"type": "text", "text": text}));
            }
            Some("resource_link") => {
                let uri = obj
                    .get("uri")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        RpcError::new(
                            ERR_INVALID_PARAMS,
                            "resource_link block requires nonempty 'uri'",
                        )
                    })?;
                let mut link = Map::new();
                link.insert("type".into(), Value::String("resource_link".into()));
                link.insert("uri".into(), Value::String(uri.to_string()));
                if let Some(title) = obj
                    .get("title")
                    .or_else(|| obj.get("name"))
                    .and_then(Value::as_str)
                {
                    link.insert("title".into(), Value::String(title.to_string()));
                }
                if let Some(mime) = obj.get("mimeType").and_then(Value::as_str) {
                    link.insert("mimeType".into(), Value::String(mime.to_string()));
                }
                blocks.push(Value::Object(link));
            }
            other => {
                return Err(RpcError::new(
                    ERR_INVALID_PARAMS,
                    format!(
                        "Unsupported prompt content block type {other:?}; only baseline 'text' and 'resource_link' are advertised"
                    ),
                ));
            }
        }
    }
    Ok(blocks)
}

/// Strip a compact-event omission marker (`"... [truncated N chars]"` or `"... (N chars omitted)"`)
/// so terminal reconciliation never treats transport truncation markers as native text.
pub(crate) fn strip_truncation_suffix(text: &str) -> (&str, Option<usize>) {
    if let Some(idx) = text.rfind("... [truncated ") {
        let tail = &text[idx + "... [truncated ".len()..];
        if let Some(num_str) = tail.strip_suffix(" chars]") {
            if let Ok(n) = num_str.parse::<usize>() {
                return (&text[..idx], Some(n));
            }
        }
    }
    if let Some(idx) = text.rfind("\u{2026} (") {
        let tail = &text[idx + "\u{2026} (".len()..];
        if let Some(num_str) = tail.strip_suffix(" chars omitted)") {
            if let Ok(n) = num_str.parse::<usize>() {
                return (&text[..idx], Some(n));
            }
        }
    }
    (text, None)
}

/// Extract optional human-readable error detail from a native event's `error` field.
pub(crate) fn extract_error_detail(data: &Map<String, Value>) -> Option<String> {
    let err = data.get("error").filter(|v| !v.is_null())?;
    if let Some(obj) = err.as_object() {
        let kind = obj
            .get("kind")
            .or_else(|| obj.get("code"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        let msg = obj
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim();
        match (kind.is_empty(), msg.is_empty()) {
            (false, false) => Some(format!("{kind}: {msg}")),
            (true, false) => Some(msg.to_string()),
            (false, true) => Some(kind.to_string()),
            (true, true) => None,
        }
    } else if let Some(s) = err.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    } else {
        None
    }
}

/// Extract `rawInput` / `raw_input` preserving falsy JSON values (`false`, `0`, `""`, `[]`, `{}`).
pub(crate) fn extract_raw_input(data: &Map<String, Value>) -> Option<Value> {
    data.get("raw_input")
        .or_else(|| data.get("rawInput"))
        .filter(|v| !v.is_null())
        .cloned()
}

/// Extract `rawOutput` / `raw_output` preserving falsy JSON values (`false`, `0`, `""`, `[]`, `{}`).
pub(crate) fn extract_raw_output(data: &Map<String, Value>) -> Option<Value> {
    data.get("raw_output")
        .or_else(|| data.get("rawOutput"))
        .filter(|v| !v.is_null())
        .cloned()
}

/// Map a native tool event's `result`/`error`/`text` into ACP `status` and `content` array.
pub(crate) fn map_tool_status_and_content(data: &Map<String, Value>) -> (&'static str, Vec<Value>) {
    let raw_status = match data.get("result") {
        Some(Value::Object(obj)) => obj.get("status").and_then(Value::as_str),
        Some(Value::String(s)) => Some(s.as_str()),
        _ => None,
    };
    let mut status = match raw_status.unwrap_or_default() {
        "ok" | "completed" | "success" => "completed",
        "error" | "failed" | "denied" | "rejected" => "failed",
        _ => "in_progress",
    };
    if data.get("error").is_some_and(|v| !v.is_null()) {
        status = "failed";
    }

    let mut content = Vec::new();
    if let Some(text) = data
        .get("text")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let (clean, _) = strip_truncation_suffix(text);
        if !clean.is_empty() {
            content.push(json!({
                "type": "content",
                "content": { "type": "text", "text": clean },
            }));
        }
    } else if let Some(detail) = extract_error_detail(data) {
        let (clean, _) = strip_truncation_suffix(&detail);
        if !clean.is_empty() {
            content.push(json!({
                "type": "content",
                "content": { "type": "text", "text": clean },
            }));
        }
    }
    (status, content)
}

/// Validate a settled `RunResult` into a compliant ACP v1 `PromptResponse` or `-32603` error.
pub(crate) fn build_v1_prompt_response(
    run_id: &str,
    result: &RunResult,
    cancel_requested: bool,
) -> Result<Value, RpcError> {
    let evidence = if result.evidence.is_empty() {
        "unknown"
    } else {
        result.evidence.as_str()
    };
    match result.state {
        RunState::Completed => {
            if !matches!(evidence, "native" | "inferred") {
                return Err(RpcError::new(
                    ERR_INTERNAL,
                    "Run completed with no confirmed evidence; refusing to report end_turn.",
                )
                .with_data(json!({
                    "runId": run_id,
                    "evidence": evidence,
                })));
            }
            let stop_reason = match result.stop_reason.as_deref() {
                None | Some("") => "end_turn",
                Some(s @ ("end_turn" | "max_tokens" | "max_turn_requests" | "refusal")) => s,
                Some(other) => {
                    return Err(RpcError::new(
                        ERR_INTERNAL,
                        format!("Run completed with an unmapped stop reason: {other:?}."),
                    )
                    .with_data(json!({
                        "runId": run_id,
                        "evidence": evidence,
                    })));
                }
            };
            Ok(json!({
                "stopReason": stop_reason,
                "_meta": {
                    "runId": run_id,
                    "evidence": evidence,
                    "cancelRequested": cancel_requested,
                },
            }))
        }
        RunState::Interrupted => Ok(json!({
            "stopReason": "cancelled",
            "_meta": {
                "runId": run_id,
                "evidence": evidence,
                "cancelRequested": true,
            },
        })),
        RunState::Failed | RunState::Unknown => {
            let msg = result
                .error
                .as_ref()
                .and_then(|e| e.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("Run did not complete with confirmed native finality");
            Err(RpcError::new(ERR_INTERNAL, msg).with_data(json!({
                "runId": result.run_id,
                "state": result.state,
                "evidence": evidence,
                "error": result.error,
            })))
        }
    }
}
