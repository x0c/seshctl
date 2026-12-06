//! ACP v1 (stable) session load, history replay, and turn outcome encoding.

use serde_json::{json, Value};
use seshctl_core::errors::ControlError;
use seshctl_core::models::{ControlEvent, RunState};

use crate::agent::ControlAgent;
use crate::protocol::{
    control_err_to_rpc, normalize_acp_mcp_servers, RpcError, ERR_INTERNAL, ERR_INVALID_PARAMS,
};

impl<'a> ControlAgent<'a> {
    pub(crate) fn replay_events(
        session_id: &str,
        events: &[ControlEvent],
        version: u64,
        notifications: &mut Vec<Value>,
    ) {
        for ev in events {
            let text = ev
                .data
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if text.is_empty() {
                continue;
            }
            let msg_id = ev
                .data
                .get("message_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("msg_{}", ev.seq));
            let update = match (ev.kind.as_str(), version) {
                ("user_message", 2..) => json!({
                    "sessionUpdate": "user_message",
                    "messageId": msg_id,
                    "content": [{"type": "text", "text": text}],
                }),
                ("user_message", _) => json!({
                    "sessionUpdate": "user_message_chunk",
                    "content": {"type": "text", "text": text},
                }),
                ("assistant_message", 2..) => json!({
                    "sessionUpdate": "agent_message",
                    "messageId": msg_id,
                    "content": [{"type": "text", "text": text}],
                }),
                ("assistant_message", _) => json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": text},
                }),
                _ => continue,
            };
            notifications.push(json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": update,
                }
            }));
        }
    }

    pub(crate) fn handle_session_load(
        &mut self,
        params: &Value,
        notifications: &mut Vec<Value>,
    ) -> Result<Value, RpcError> {
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::new(ERR_INVALID_PARAMS, "session/load requires sessionId"))?;
        let cwd = params.get("cwd").and_then(Value::as_str);
        let mcp = normalize_acp_mcp_servers(params.get("mcpServers"), 1)?;
        self.controller
            .resume(session_id, cwd, &mcp, &self.actor)
            .map_err(|e| control_err_to_rpc(&e, Some(session_id)))?;
        let events = self
            .controller
            .load_history(session_id)
            .map_err(|e| control_err_to_rpc(&e, Some(session_id)))?;
        Self::replay_events(session_id, &events, 1, notifications);
        Ok(json!({}))
    }
}

pub(crate) fn v1_turn_outcome_messages(
    session_id: &str,
    req_id: Option<Value>,
    wait_res: Result<seshctl_core::models::RunResult, ControlError>,
) -> Vec<Value> {
    let mut out = Vec::new();
    match wait_res {
        Ok(result) => {
            if let Some(ref text) = result.final_response {
                if !text.is_empty() {
                    out.push(json!({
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
            let outcome = match result.state {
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
            };
            if let Some(id) = req_id {
                let resp = match outcome {
                    Ok(res) => json!({"jsonrpc": "2.0", "id": id, "result": res}),
                    Err(err) => json!({"jsonrpc": "2.0", "id": id, "error": err.to_json()}),
                };
                out.push(resp);
            }
        }
        Err(err) => {
            if let Some(id) = req_id {
                let rpc_err = control_err_to_rpc(&err, Some(session_id));
                out.push(json!({"jsonrpc": "2.0", "id": id, "error": rpc_err.to_json()}));
            }
        }
    }
    out
}
