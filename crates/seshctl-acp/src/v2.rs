//! ACP v2 (Preview) session resume/close handlers and turn outcome notifications.

use serde_json::{json, Value};
use seshctl_core::errors::ControlError;
use seshctl_core::models::RunState;

use crate::agent::ControlAgent;
use crate::protocol::{
    control_err_to_rpc, normalize_acp_mcp_servers, reject_additional_directories, validate_cwd,
    RpcError, ERR_INVALID_PARAMS,
};

impl<'a> ControlAgent<'a> {
    pub(crate) fn handle_session_resume(
        &mut self,
        params: &Value,
        version: u64,
        notifications: &mut Vec<Value>,
    ) -> Result<Value, RpcError> {
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                RpcError::new(ERR_INVALID_PARAMS, "session/resume requires sessionId")
            })?;
        let cwd = validate_cwd(params, "session/resume", version == 1)?;
        reject_additional_directories(params)?;
        let mcp = normalize_acp_mcp_servers(params.get("mcpServers"), version)?;

        let mut want_replay = false;
        if version >= 2 {
            if let Some(rf) = params.get("replayFrom").filter(|v| !v.is_null()) {
                let rf_type = rf.get("type").and_then(Value::as_str);
                if rf_type != Some("start") {
                    return Err(RpcError::new(
                        ERR_INVALID_PARAMS,
                        format!("Unsupported replayFrom cursor type: {rf_type:?}"),
                    ));
                }
                want_replay = true;
            }
        }

        self.controller
            .resume(session_id, cwd.as_deref(), &mcp, &self.actor)
            .map_err(|e| control_err_to_rpc(&e, Some(session_id)))?;
        self.attached_sessions.insert(session_id.to_string());

        if version >= 2 {
            if want_replay {
                let events = self
                    .controller
                    .load_history(session_id)
                    .map_err(|e| control_err_to_rpc(&e, Some(session_id)))?;
                Self::replay_events(session_id, &events, 2, notifications)?;
                notifications.push(json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": session_id,
                        "update": { "sessionUpdate": "replay_complete" },
                    }
                }));
            }
            let state = if self.active_runs.contains_key(session_id) {
                "running"
            } else {
                "idle"
            };
            notifications.push(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": { "sessionUpdate": "state_update", "state": state },
                }
            }));
            Ok(json!({
                "configOptions": [],
                "availableCommands": [],
            }))
        } else {
            Ok(json!({}))
        }
    }

    pub(crate) fn handle_session_close(
        &mut self,
        params: &Value,
        version: u64,
        notifications: &mut Vec<Value>,
    ) -> Result<Value, RpcError> {
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError::new(ERR_INVALID_PARAMS, "session/close requires sessionId"))?;

        let active_run = self.active_runs.get(session_id).cloned();
        let mut cancel_confirmed = false;
        if let Some(ref run_id) = active_run {
            if self.controller.interrupt(run_id, &self.actor).is_ok() {
                cancel_confirmed = true;
            }
        }

        match self.controller.close_session(session_id, &self.actor) {
            Ok(()) => {
                self.attached_sessions.remove(session_id);
                let had_active = self.active_runs.remove(session_id).is_some();
                if version >= 2 && had_active {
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
                Ok(json!({
                    "_meta": { "cancelConfirmed": cancel_confirmed }
                }))
            }
            Err(err) if err.code == "not_found" => {
                // Idempotent close: unknown session ids still succeed cleanly.
                self.attached_sessions.remove(session_id);
                self.active_runs.remove(session_id);
                Ok(json!({
                    "_meta": { "cancelConfirmed": false }
                }))
            }
            Err(err) => {
                // Failed close retains attachment and active_runs for cancel/recovery.
                Err(control_err_to_rpc(&err, Some(session_id)))
            }
        }
    }
}

pub(crate) fn v2_turn_outcome_notifications(
    session_id: &str,
    run_id: &str,
    wait_res: Result<seshctl_core::models::RunResult, ControlError>,
) -> Vec<Value> {
    let mut out = Vec::new();
    match wait_res {
        Ok(result) => {
            if let Some(ref text) = result.final_response {
                if !text.is_empty() {
                    let msg_id = format!("msg_agent_{}", run_id.trim_start_matches("run_"));
                    out.push(json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": session_id,
                            "update": {
                                "sessionUpdate": "agent_message",
                                "messageId": msg_id,
                                "content": [{"type": "text", "text": text}],
                            },
                        }
                    }));
                }
            }
            let stop_reason = match result.state {
                RunState::Completed => result
                    .stop_reason
                    .as_deref()
                    .filter(|s| {
                        matches!(
                            *s,
                            "end_turn" | "max_tokens" | "max_turn_requests" | "refusal"
                        )
                    })
                    .unwrap_or("end_turn"),
                RunState::Interrupted => "cancelled",
                RunState::Failed | RunState::Unknown => "error",
            };
            out.push(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": "state_update",
                        "state": "idle",
                        "stopReason": stop_reason,
                    },
                }
            }));
        }
        Err(_) => {
            out.push(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": "state_update",
                        "state": "idle",
                        "stopReason": "error",
                    },
                }
            }));
        }
    }
    out
}
