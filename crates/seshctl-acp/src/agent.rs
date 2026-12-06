//! Dual-stack ACP `ControlAgent` state machine and shared JSON-RPC dispatch.

use std::collections::HashMap;
use std::path::Path;

use serde_json::{json, Map, Value};
use seshctl_core::controller::SessionController;
use seshctl_core::models::RunState;
use seshctl_core::{PACKAGE_NAME, VERSION};
use uuid::Uuid;

use crate::protocol::{
    control_err_to_rpc, normalize_acp_mcp_servers, validate_prompt_blocks, RpcError, ERR_INTERNAL,
    ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_UNSUPPORTED_VERSION,
    SUPPORTED_PROTOCOL_VERSIONS,
};

/// Dual-stack ACP v1/v2 agent over a shared `SessionController`.
pub struct ControlAgent<'a> {
    pub(crate) controller: &'a dyn SessionController,
    pub(crate) runtime: String,
    pub(crate) actor: String,
    pub(crate) negotiated_version: Option<u64>,
    pub(crate) saw_non_init_request: bool,
    pub(crate) active_runs: HashMap<String, String>,
    pub(crate) v2_idempotency: HashMap<(String, String), String>,
}

impl<'a> ControlAgent<'a> {
    pub fn new(
        controller: &'a dyn SessionController,
        runtime: impl Into<String>,
        actor: impl Into<String>,
    ) -> Self {
        Self {
            controller,
            runtime: runtime.into(),
            actor: actor.into(),
            negotiated_version: None,
            saw_non_init_request: false,
            active_runs: HashMap::new(),
            v2_idempotency: HashMap::new(),
        }
    }

    pub fn negotiated_version(&self) -> Option<u64> {
        self.negotiated_version
    }

    fn runtime_supports_stdio_mcp(&self) -> bool {
        self.controller
            .capabilities(&self.runtime)
            .ok()
            .and_then(|c| c.get("mcp_configuration").and_then(Value::as_bool))
            .unwrap_or(false)
    }

    /// Process one incoming JSON-RPC message and return outgoing notifications + optional response.
    pub fn handle_message(&mut self, msg: &Value) -> (Vec<Value>, Option<Value>) {
        // ACP forbids JSON-RPC batch arrays.
        if msg.is_array() {
            return (
                Vec::new(),
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": RpcError::new(ERR_INVALID_REQUEST, "JSON-RPC batches are not supported by ACP").to_json(),
                })),
            );
        }
        let Some(obj) = msg.as_object() else {
            return (
                Vec::new(),
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": RpcError::new(ERR_INVALID_REQUEST, "JSON-RPC message must be an object").to_json(),
                })),
            );
        };
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            return (Vec::new(), None);
        };

        // ACP v2 forbids requests carrying explicit `id: null`.
        let has_id = obj.contains_key("id");
        let id = obj.get("id").cloned();
        if has_id && matches!(id, Some(Value::Null)) {
            return (
                Vec::new(),
                Some(json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": RpcError::new(ERR_INVALID_REQUEST, "Request id must not be null").to_json(),
                })),
            );
        }

        let params = obj.get("params").cloned().unwrap_or_else(|| json!({}));
        let mut notifications = Vec::new();
        let outcome = self.dispatch(method, &params, &mut notifications);

        let response = id.map(|req_id| match outcome {
            Ok(result) => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": result,
            }),
            Err(err) => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": err.to_json(),
            }),
        });
        (notifications, response)
    }

    fn dispatch(
        &mut self,
        method: &str,
        params: &Value,
        notifications: &mut Vec<Value>,
    ) -> Result<Value, RpcError> {
        if method == "initialize" {
            if self.saw_non_init_request {
                return Err(RpcError::new(
                    ERR_INVALID_REQUEST,
                    "initialize cannot be called again after other requests",
                ));
            }
            return self.handle_initialize(params);
        }

        let Some(version) = self.negotiated_version else {
            return Err(RpcError::new(
                ERR_INVALID_REQUEST,
                "Connection is not initialized; call initialize first",
            ));
        };
        self.saw_non_init_request = true;

        match method {
            "session/new" => self.handle_session_new(params, version),
            "session/list" => self.handle_session_list(params),
            "session/load" => {
                if version >= 2 {
                    return Err(RpcError::new(
                        ERR_METHOD_NOT_FOUND,
                        "session/load was removed in ACP v2; use session/resume with replayFrom",
                    ));
                }
                self.handle_session_load(params, notifications)
            }
            "session/resume" => self.handle_session_resume(params, version, notifications),
            "session/close" => self.handle_session_close(params, version, notifications),
            "session/prompt" => self.handle_session_prompt(params, version, notifications),
            "session/cancel" => {
                self.handle_session_cancel(params, version, notifications)?;
                Ok(json!({}))
            }
            "$/cancel_request" => Ok(json!({})),
            _ => Err(RpcError::new(
                ERR_METHOD_NOT_FOUND,
                format!("Method not implemented: {method}"),
            )),
        }
    }

    fn handle_initialize(&mut self, params: &Value) -> Result<Value, RpcError> {
        let requested = params
            .get("protocolVersion")
            .and_then(Value::as_u64)
            .ok_or_else(|| {
                RpcError::new(
                    ERR_INVALID_PARAMS,
                    "initialize requires an integer protocolVersion",
                )
            })?;
        let selected = SUPPORTED_PROTOCOL_VERSIONS
            .iter()
            .copied()
            .filter(|&v| v <= requested)
            .max();
        let Some(version) = selected else {
            return Err(RpcError::new(
                ERR_UNSUPPORTED_VERSION,
                format!("Unsupported protocol version: {requested}"),
            )
            .with_data(json!({
                "requested": requested,
                "supported": SUPPORTED_PROTOCOL_VERSIONS,
            })));
        };
        self.negotiated_version = Some(version);

        if version == 1 {
            Ok(json!({
                "protocolVersion": 1,
                "agentInfo": {
                    "name": PACKAGE_NAME,
                    "version": VERSION,
                },
                "agentCapabilities": {
                    "loadSession": true,
                    "promptCapabilities": {
                        "image": false,
                        "audio": false,
                        "embeddedContext": false,
                    },
                    "mcpCapabilities": {
                        "http": false,
                        "sse": false,
                    },
                    "sessionCapabilities": {
                        "list": {},
                        "resume": {},
                        "close": {},
                    },
                },
                "authMethods": [],
            }))
        } else {
            let mut mcp_caps = Map::new();
            if self.runtime_supports_stdio_mcp() {
                mcp_caps.insert("stdio".into(), json!({}));
            }
            Ok(json!({
                "protocolVersion": 2,
                "info": {
                    "name": PACKAGE_NAME,
                    "title": "SeshCtl",
                    "version": VERSION,
                },
                "capabilities": {
                    "session": {
                        "prompt": {},
                        "mcp": Value::Object(mcp_caps),
                    },
                },
                "authMethods": [],
            }))
        }
    }

    fn handle_session_new(&mut self, params: &Value, version: u64) -> Result<Value, RpcError> {
        let cwd = params
            .get("cwd")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                RpcError::new(ERR_INVALID_PARAMS, "session/new requires an absolute cwd")
            })?;
        if !Path::new(cwd).is_absolute() {
            return Err(RpcError::new(
                ERR_INVALID_PARAMS,
                "session/new cwd must be an absolute path",
            ));
        }
        let mcp = normalize_acp_mcp_servers(params.get("mcpServers"), version)?;
        let handle = self
            .controller
            .create(&self.runtime, cwd, None, &mcp, &self.actor)
            .map_err(|e| control_err_to_rpc(&e, None))?;
        if version >= 2 {
            Ok(json!({
                "sessionId": handle.id,
                "configOptions": [],
                "availableCommands": [],
            }))
        } else {
            Ok(json!({ "sessionId": handle.id }))
        }
    }

    fn handle_session_list(&self, params: &Value) -> Result<Value, RpcError> {
        let cwd = params.get("cwd").and_then(Value::as_str);
        let cursor = params.get("cursor").and_then(Value::as_str);
        if let Some(c) = cursor {
            if c.parse::<usize>().is_err() {
                return Err(RpcError::new(
                    ERR_INVALID_PARAMS,
                    "Invalid session/list cursor",
                ));
            }
        }
        let page = self
            .controller
            .list_sessions(cwd, cursor)
            .map_err(|e| control_err_to_rpc(&e, None))?;
        let sessions: Vec<Value> = page
            .get("sessions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|s| {
                json!({
                    "sessionId": s.get("id").cloned().unwrap_or(Value::Null),
                    "cwd": s.get("cwd").cloned().unwrap_or(Value::Null),
                })
            })
            .collect();
        let mut out = Map::new();
        out.insert("sessions".into(), Value::Array(sessions));
        if let Some(next) = page.get("next_cursor").filter(|v| !v.is_null()) {
            out.insert("nextCursor".into(), next.clone());
        }
        Ok(Value::Object(out))
    }

    fn handle_session_prompt(
        &mut self,
        params: &Value,
        version: u64,
        notifications: &mut Vec<Value>,
    ) -> Result<Value, RpcError> {
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                RpcError::new(ERR_INVALID_PARAMS, "session/prompt requires sessionId")
            })?;
        let blocks = validate_prompt_blocks(params.get("prompt"))?;

        if version >= 2 {
            let idem_key = match params.get("idempotencyKey") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
                _ => {
                    return Err(RpcError::new(
                        ERR_INVALID_PARAMS,
                        "idempotencyKey must be a nonempty string",
                    ))
                }
            };
            if let Some(ref key) = idem_key {
                if let Some(existing_msg_id) = self
                    .v2_idempotency
                    .get(&(session_id.to_string(), key.clone()))
                {
                    return Ok(json!({ "messageId": existing_msg_id }));
                }
            }
            let req_id = idem_key
                .clone()
                .unwrap_or_else(|| Uuid::new_v4().simple().to_string());
            let run_id = self
                .controller
                .start_turn(session_id, &blocks, &req_id, "queue", &self.actor)
                .map_err(|e| control_err_to_rpc(&e, Some(session_id)))?;
            let msg_id = format!("msg_user_{}", run_id.trim_start_matches("run_"));
            self.active_runs.insert(session_id.to_string(), run_id);
            if let Some(key) = idem_key {
                self.v2_idempotency
                    .insert((session_id.to_string(), key), msg_id.clone());
            }
            notifications.push(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": "user_message",
                        "messageId": msg_id,
                        "content": blocks,
                    },
                }
            }));
            notifications.push(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": "state_update",
                        "state": "running",
                    },
                }
            }));
            return Ok(json!({ "messageId": msg_id }));
        }

        // ACP v1: session/prompt blocks until the run settles and returns `{stopReason}`.
        let req_id = Uuid::new_v4().simple().to_string();
        let run_id = self
            .controller
            .start_turn(session_id, &blocks, &req_id, "queue", &self.actor)
            .map_err(|e| control_err_to_rpc(&e, Some(session_id)))?;
        self.active_runs
            .insert(session_id.to_string(), run_id.clone());
        let result = self
            .controller
            .wait(&run_id, Some(300.0))
            .map_err(|e| control_err_to_rpc(&e, Some(session_id)))?;
        self.active_runs.remove(session_id);

        if let Some(ref text) = result.final_response {
            if !text.is_empty() {
                notifications.push(json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": session_id,
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": text },
                        },
                    }
                }));
            }
        }

        match result.state {
            RunState::Completed => {
                let stop_reason = result
                    .stop_reason
                    .as_deref()
                    .filter(|s| {
                        matches!(
                            *s,
                            "end_turn" | "max_tokens" | "max_turn_requests" | "refusal"
                        )
                    })
                    .unwrap_or("end_turn");
                Ok(json!({ "stopReason": stop_reason }))
            }
            RunState::Interrupted => Ok(json!({ "stopReason": "cancelled" })),
            RunState::Failed | RunState::Unknown => {
                let msg = result
                    .error
                    .as_ref()
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .unwrap_or("Run did not complete with confirmed native finality");
                Err(RpcError::new(ERR_INTERNAL, msg).with_data(json!({
                    "run_id": result.run_id,
                    "state": result.state,
                    "evidence": result.evidence,
                })))
            }
        }
    }

    fn handle_session_cancel(
        &mut self,
        params: &Value,
        version: u64,
        notifications: &mut Vec<Value>,
    ) -> Result<(), RpcError> {
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                RpcError::new(ERR_INVALID_PARAMS, "session/cancel requires sessionId")
            })?;
        if let Some(run_id) = self.active_runs.remove(session_id) {
            self.controller
                .interrupt(&run_id, &self.actor)
                .map_err(|e| control_err_to_rpc(&e, Some(session_id)))?;
            if version >= 2 {
                notifications.push(json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": session_id,
                        "update": {
                            "sessionUpdate": "state_update",
                            "state": "idle",
                            "stopReason": "cancelled",
                        },
                    }
                }));
            }
        }
        Ok(())
    }
}
