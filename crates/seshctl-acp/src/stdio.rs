//! Non-blocking ACP stdio JSON-RPC 2.0 transport loop.

use std::collections::HashMap;
use std::io::{self, BufRead, Write};

use serde_json::{json, Value};
use seshctl_core::controller::SessionController;
use seshctl_core::errors::ControlError;
use uuid::Uuid;

use crate::agent::ControlAgent;
use crate::protocol::{control_err_to_rpc, validate_prompt_blocks, RpcError, ERR_INVALID_PARAMS};
use crate::v1::v1_turn_outcome_messages;
use crate::v2::v2_turn_outcome_notifications;

/// Serve JSON-RPC 2.0 ACP v1/v2 over newline-delimited stdio until EOF.
///
/// Runs `controller.wait(...)` on scoped background threads so:
/// - ACP v1 stays responsive to `session/cancel` while a prompt turn is active.
/// - ACP v2 emits `agent_message` + `state_update: idle` when a turn settles.
pub fn serve_stdio(
    controller: &dyn SessionController,
    runtime: &str,
    actor: &str,
) -> Result<(), ControlError> {
    use std::sync::{mpsc, Arc, Mutex};

    let (out_tx, out_rx) = mpsc::channel::<Value>();
    let active_runs: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));

    std::thread::scope(|scope| -> Result<(), ControlError> {
        let writer_handle = scope.spawn(move || {
            let stdout = io::stdout();
            let mut out = stdout.lock();
            while let Ok(msg) = out_rx.recv() {
                let _ = writeln!(out, "{msg}");
                let _ = out.flush();
            }
        });

        let mut agent = ControlAgent::new(controller, runtime, actor);
        let stdin = io::stdin();

        for line_res in stdin.lock().lines() {
            let line = line_res
                .map_err(|e| ControlError::unavailable(format!("ACP stdin read failed: {e}")))?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let parsed: Value = match serde_json::from_str(trimmed) {
                Ok(v) => v,
                Err(e) => {
                    let _ = out_tx.send(json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": RpcError::new(-32700, format!("Parse error: {e}")).to_json(),
                    }));
                    continue;
                }
            };

            let is_prompt = parsed.get("method").and_then(Value::as_str) == Some("session/prompt");
            let is_cancel = parsed.get("method").and_then(Value::as_str) == Some("session/cancel");

            if is_cancel {
                if let Ok(guard) = active_runs.lock() {
                    agent.active_runs = guard.clone();
                }
            }

            if is_prompt && agent.negotiated_version() == Some(1) {
                let req_id = parsed.get("id").cloned();
                let params = parsed.get("params").cloned().unwrap_or_else(|| json!({}));
                let session_id = match params.get("sessionId").and_then(Value::as_str) {
                    Some(s) => s.to_string(),
                    None => {
                        if let Some(id) = req_id {
                            let err = RpcError::new(
                                ERR_INVALID_PARAMS,
                                "session/prompt requires sessionId",
                            );
                            let _ = out_tx
                                .send(json!({"jsonrpc": "2.0", "id": id, "error": err.to_json()}));
                        }
                        continue;
                    }
                };
                let blocks = match validate_prompt_blocks(params.get("prompt")) {
                    Ok(b) => b,
                    Err(err) => {
                        if let Some(id) = req_id {
                            let _ = out_tx
                                .send(json!({"jsonrpc": "2.0", "id": id, "error": err.to_json()}));
                        }
                        continue;
                    }
                };
                agent.saw_non_init_request = true;
                let req_uuid = Uuid::new_v4().simple().to_string();
                match controller.start_turn(&session_id, &blocks, &req_uuid, "queue", actor) {
                    Ok(run_id) => {
                        agent.active_runs.insert(session_id.clone(), run_id.clone());
                        if let Ok(mut guard) = active_runs.lock() {
                            guard.insert(session_id.clone(), run_id.clone());
                        }
                        let tx_w = out_tx.clone();
                        let active_w = Arc::clone(&active_runs);
                        scope.spawn(move || {
                            let wait_res = controller.wait(&run_id, Some(300.0));
                            if let Ok(mut guard) = active_w.lock() {
                                if guard.get(&session_id).map(String::as_str) == Some(&run_id) {
                                    guard.remove(&session_id);
                                }
                            }
                            for msg in v1_turn_outcome_messages(&session_id, req_id, wait_res) {
                                let _ = tx_w.send(msg);
                            }
                        });
                    }
                    Err(e) => {
                        if let Some(id) = req_id {
                            let err = control_err_to_rpc(&e, Some(&session_id));
                            let _ = out_tx
                                .send(json!({"jsonrpc": "2.0", "id": id, "error": err.to_json()}));
                        }
                    }
                }
                continue;
            }

            let (notifications, response) = agent.handle_message(&parsed);
            for notif in notifications {
                let _ = out_tx.send(notif);
            }
            if let Some(resp) = response {
                let _ = out_tx.send(resp);
            }

            if is_prompt && agent.negotiated_version().is_some_and(|v| v >= 2) {
                if let Some(session_id) = parsed
                    .get("params")
                    .and_then(|p| p.get("sessionId"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                {
                    if let Some(run_id) = agent.active_runs.get(&session_id).cloned() {
                        if let Ok(mut guard) = active_runs.lock() {
                            guard.insert(session_id.clone(), run_id.clone());
                        }
                        let tx_w = out_tx.clone();
                        let active_w = Arc::clone(&active_runs);
                        scope.spawn(move || {
                            let wait_res = controller.wait(&run_id, Some(300.0));
                            let still_active = active_w
                                .lock()
                                .ok()
                                .map(|mut guard| {
                                    if guard.get(&session_id).map(String::as_str) == Some(&run_id) {
                                        guard.remove(&session_id);
                                        true
                                    } else {
                                        false
                                    }
                                })
                                .unwrap_or(true);
                            if still_active {
                                for msg in
                                    v2_turn_outcome_notifications(&session_id, &run_id, wait_res)
                                {
                                    let _ = tx_w.send(msg);
                                }
                            }
                        });
                    }
                }
            } else if is_cancel {
                if let Ok(mut guard) = active_runs.lock() {
                    *guard = agent.active_runs.clone();
                }
            }
        }

        drop(out_tx);
        let _ = writer_handle.join();
        Ok(())
    })
}
