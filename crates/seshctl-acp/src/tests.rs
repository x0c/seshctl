use std::sync::Mutex;

use super::*;
use serde_json::{json, Map, Value};
use seshctl_core::controller::SessionController;
use seshctl_core::errors::ControlError;
use seshctl_core::models::{ControlEvent, RunResult, RunState, SessionHandle};

struct FakeController {
    supports_mcp: bool,
    history: Mutex<Vec<ControlEvent>>,
    stream_events: Mutex<Vec<Value>>,
    wait_result: Mutex<Option<RunResult>>,
    close_err: Mutex<Option<ControlError>>,
}

impl FakeController {
    fn new(supports_mcp: bool) -> Self {
        let mut data = Map::new();
        data.insert("text".into(), Value::String("replayed hi".into()));
        Self {
            supports_mcp,
            history: Mutex::new(vec![ControlEvent {
                seq: 1,
                kind: "assistant_message".into(),
                session_id: "ses_test1".into(),
                run_id: None,
                data,
                evidence: "native".into(),
                generation: "g1".into(),
            }]),
            stream_events: Mutex::new(Vec::new()),
            wait_result: Mutex::new(None),
            close_err: Mutex::new(None),
        }
    }
}

impl SessionController for FakeController {
    fn capabilities(&self, runtime: &str) -> Result<Value, ControlError> {
        Ok(json!({
            "id": runtime,
            "mcp_configuration": self.supports_mcp,
            "available": true,
        }))
    }
    fn create(
        &self,
        runtime: &str,
        cwd: &str,
        _model: Option<&str>,
        _mcp_servers: &[Value],
        _actor: &str,
    ) -> Result<SessionHandle, ControlError> {
        Ok(SessionHandle {
            id: "ses_test1".into(),
            runtime: runtime.into(),
            cwd: cwd.into(),
            native_id: None,
            instance_id: None,
            backend: "tmux".into(),
        })
    }
    fn resume(
        &self,
        session_id: &str,
        cwd: Option<&str>,
        _mcp_servers: &[Value],
        _actor: &str,
    ) -> Result<SessionHandle, ControlError> {
        Ok(SessionHandle {
            id: session_id.into(),
            runtime: "codex".into(),
            cwd: cwd.unwrap_or("/tmp").into(),
            native_id: None,
            instance_id: None,
            backend: "tmux".into(),
        })
    }
    fn start_turn(
        &self,
        _session_id: &str,
        _prompt: &[Value],
        _request_id: &str,
        _on_busy: &str,
        _actor: &str,
    ) -> Result<String, ControlError> {
        Ok("run_1234abcd".into())
    }
    fn events(&self, _run_id: &str, after: i64, limit: usize) -> Result<Value, ControlError> {
        let all = self.stream_events.lock().unwrap();
        let filtered: Vec<Value> = all
            .iter()
            .filter(|e| e.get("seq").and_then(Value::as_i64).unwrap_or(0) > after)
            .take(limit)
            .cloned()
            .collect();
        let next_cursor = filtered
            .last()
            .and_then(|e| e.get("seq").and_then(Value::as_i64))
            .unwrap_or(after);
        Ok(json!({
            "events": filtered,
            "next_cursor": next_cursor,
            "has_more": false,
        }))
    }
    fn wait(&self, run_id: &str, _timeout_secs: Option<f64>) -> Result<RunResult, ControlError> {
        if let Some(custom) = self.wait_result.lock().unwrap().clone() {
            return Ok(custom);
        }
        Ok(RunResult {
            run_id: run_id.into(),
            state: RunState::Completed,
            final_response: Some("hello from agent".into()),
            stop_reason: Some("end_turn".into()),
            error: None,
            evidence: "native".into(),
        })
    }
    fn interrupt(&self, _run_id: &str, _actor: &str) -> Result<(), ControlError> {
        Ok(())
    }
    fn close_session(&self, _session_id: &str, _actor: &str) -> Result<(), ControlError> {
        if let Some(err) = self.close_err.lock().unwrap().clone() {
            return Err(err);
        }
        Ok(())
    }
    fn list_sessions(
        &self,
        _cwd: Option<&str>,
        _cursor: Option<&str>,
    ) -> Result<Value, ControlError> {
        Ok(json!({"sessions": [{"id": "ses_test1", "cwd": "/tmp"}], "next_cursor": null}))
    }
    fn load_history(&self, _session_id: &str) -> Result<Vec<ControlEvent>, ControlError> {
        Ok(self.history.lock().unwrap().clone())
    }
}

#[test]
fn baseline_refuses_non_mcp_runtime() {
    let ctrl = FakeController::new(false);
    let err = require_stdio_mcp_baseline(&ctrl, "pi").expect_err("must refuse pi");
    assert_eq!(err.code, "unsupported");
}

#[test]
fn v1_initialize_session_attachment_prompt_and_load_flow() {
    let ctrl = FakeController::new(true);
    let mut agent = ControlAgent::new(&ctrl, "codex", "acp-test");

    // Pre-init request rejected with -32600
    let (_, pre) =
        agent.handle_message(&json!({"jsonrpc": "2.0", "id": 1, "method": "session/list"}));
    assert_eq!(pre.unwrap()["error"]["code"], ERR_INVALID_REQUEST);

    // Initialize v1
    let (_, init) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 2, "method": "initialize",
        "params": {"protocolVersion": 1}
    }));
    let init_res = init.unwrap();
    assert_eq!(init_res["result"]["protocolVersion"], 1);
    assert_eq!(init_res["result"]["agentCapabilities"]["loadSession"], true);

    // Unattached session/prompt must fail with -32002 (no auto-resume)
    let (_, unattached) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/prompt",
        "params": {"sessionId": "ses_unknown", "prompt": [{"type": "text", "text": "ping"}]}
    }));
    assert_eq!(unattached.unwrap()["error"]["code"], ERR_SESSION_NOT_FOUND);

    // Create session attaches ses_test1
    let (_, created) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 4, "method": "session/new",
        "params": {"cwd": "/tmp", "mcpServers": []}
    }));
    assert_eq!(created.unwrap()["result"]["sessionId"], "ses_test1");

    // v1 session/prompt blocks and returns stopReason + _meta + agent_message_chunk
    let (notifs, resp) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 5, "method": "session/prompt",
        "params": {"sessionId": "ses_test1", "prompt": [{"type": "text", "text": "ping"}]}
    }));
    let r = resp.unwrap();
    assert_eq!(r["result"]["stopReason"], "end_turn");
    assert_eq!(r["result"]["_meta"]["evidence"], "native");
    assert_eq!(notifs.len(), 1);
    assert_eq!(
        notifs[0]["params"]["update"]["sessionUpdate"],
        "agent_message_chunk"
    );
}

#[test]
fn v1_rejects_additional_directories_and_non_stdio_mcp() {
    let ctrl = FakeController::new(true);
    let mut agent = ControlAgent::new(&ctrl, "codex", "acp-test");
    agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": 1}
    }));

    let (_, add_dir_err) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/new",
        "params": {"cwd": "/tmp", "mcpServers": [], "additionalDirectories": ["/var"]}
    }));
    assert_eq!(add_dir_err.unwrap()["error"]["code"], ERR_INVALID_PARAMS);

    let (_, http_mcp_err) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/new",
        "params": {
            "cwd": "/tmp",
            "mcpServers": [{"type": "http", "name": "remote", "url": "https://example.com"}]
        }
    }));
    assert_eq!(http_mcp_err.unwrap()["error"]["code"], ERR_INVALID_PARAMS);
}

#[test]
fn v1_live_streaming_thought_tools_and_lossless_tail_reconciliation() {
    let ctrl = FakeController::new(true);
    *ctrl.stream_events.lock().unwrap() = vec![
        json!({
            "seq": 1,
            "kind": "thinking",
            "generation": "g1",
            "data": {"type": "thinking", "seq": 1, "text": "step 1"}
        }),
        json!({
            "seq": 2,
            "kind": "tool_call",
            "generation": "g1",
            "data": {
                "type": "tool_call",
                "seq": 2,
                "call_id": "call_1",
                "name": "bash",
                "raw_input": {"cmd": "echo 0", "dry_run": false, "count": 0}
            }
        }),
        json!({
            "seq": 3,
            "kind": "tool_result",
            "generation": "g1",
            "data": {
                "type": "tool_result",
                "seq": 3,
                "call_id": "call_1",
                "name": "bash",
                "result": {"status": "ok"},
                "text": "0",
                "raw_output": ""
            }
        }),
        json!({
            "seq": 4,
            "kind": "assistant_delta",
            "text": "hello "
        }),
    ];
    *ctrl.wait_result.lock().unwrap() = Some(RunResult {
        run_id: "run_1234abcd".into(),
        state: RunState::Completed,
        final_response: Some("hello world".into()),
        stop_reason: Some("end_turn".into()),
        error: None,
        evidence: "native".into(),
    });

    let mut agent = ControlAgent::new(&ctrl, "codex", "acp-test");
    agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": 1}
    }));
    agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/new",
        "params": {"cwd": "/tmp", "mcpServers": []}
    }));

    let (notifs, resp) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/prompt",
        "params": {"sessionId": "ses_test1", "prompt": [{"type": "text", "text": "go"}]}
    }));
    assert_eq!(resp.unwrap()["result"]["stopReason"], "end_turn");

    let kinds: Vec<&str> = notifs
        .iter()
        .map(|n| n["params"]["update"]["sessionUpdate"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        vec![
            "agent_thought_chunk",
            "tool_call",
            "tool_call_update",
            "agent_message_chunk",
            "agent_message_chunk",
        ]
    );
    // Verify falsy rawInput/rawOutput preserved
    assert_eq!(notifs[1]["params"]["update"]["rawInput"]["dry_run"], false);
    assert_eq!(notifs[1]["params"]["update"]["rawInput"]["count"], 0);
    assert_eq!(notifs[2]["params"]["update"]["rawOutput"], "");
    assert_eq!(notifs[2]["params"]["update"]["status"], "completed");
    // Verify lossless tail reconciliation: "hello " + "world" == "hello world" (no duplication)
    assert_eq!(notifs[3]["params"]["update"]["content"]["text"], "hello ");
    assert_eq!(notifs[4]["params"]["update"]["content"]["text"], "world");
}

#[test]
fn v1_load_replays_thinking_tools_and_fails_on_unmappable_event() {
    let ctrl = FakeController::new(true);
    let mut tool_res_data = Map::new();
    tool_res_data.insert("type".into(), json!("tool_result"));
    tool_res_data.insert("call_id".into(), json!("c_missed"));
    tool_res_data.insert("name".into(), json!("read_file"));
    tool_res_data.insert("result".into(), json!({"status": "error"}));
    tool_res_data.insert("error".into(), json!({"kind": "io", "message": "enoent"}));
    tool_res_data.insert("raw_output".into(), json!(false));

    let mut think_data = Map::new();
    think_data.insert("type".into(), json!("thinking"));
    think_data.insert("text".into(), json!("pondering"));

    *ctrl.history.lock().unwrap() = vec![
        ControlEvent {
            seq: 1,
            kind: "thinking".into(),
            session_id: "ses_test1".into(),
            run_id: None,
            data: think_data,
            evidence: "native".into(),
            generation: "g1".into(),
        },
        ControlEvent {
            seq: 2,
            kind: "tool_result".into(),
            session_id: "ses_test1".into(),
            run_id: None,
            data: tool_res_data,
            evidence: "native".into(),
            generation: "g1".into(),
        },
    ];

    let mut agent = ControlAgent::new(&ctrl, "codex", "acp-test");
    agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": 1}
    }));

    let (notifs, resp) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/load",
        "params": {"sessionId": "ses_test1", "cwd": "/tmp", "mcpServers": []}
    }));
    assert!(resp.unwrap().get("result").is_some());
    // Missed tool_call start is announced before tool_call_update
    let kinds: Vec<&str> = notifs
        .iter()
        .map(|n| n["params"]["update"]["sessionUpdate"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        vec!["agent_thought_chunk", "tool_call", "tool_call_update"]
    );
    assert_eq!(notifs[2]["params"]["update"]["status"], "failed");
    assert_eq!(notifs[2]["params"]["update"]["rawOutput"], false);
    assert_eq!(
        notifs[2]["params"]["update"]["content"][0]["content"]["text"],
        "io: enoent"
    );

    // Unmappable event with content must fail load with -32603 (never silent loss)
    let mut bad_data = Map::new();
    bad_data.insert("type".into(), json!("exotic_widget"));
    bad_data.insert("text".into(), json!("cannot drop me"));
    *ctrl.history.lock().unwrap() = vec![ControlEvent {
        seq: 1,
        kind: "exotic_widget".into(),
        session_id: "ses_test1".into(),
        run_id: None,
        data: bad_data,
        evidence: "native".into(),
        generation: "g1".into(),
    }];
    let (_, bad_load) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/load",
        "params": {"sessionId": "ses_test1", "cwd": "/tmp", "mcpServers": []}
    }));
    assert_eq!(bad_load.unwrap()["error"]["code"], ERR_INTERNAL);
}

#[test]
fn v1_completed_without_evidence_or_bad_stop_reason_fails_closed() {
    let ctrl = FakeController::new(true);
    let mut agent = ControlAgent::new(&ctrl, "codex", "acp-test");
    agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": 1}
    }));
    agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/new",
        "params": {"cwd": "/tmp", "mcpServers": []}
    }));

    // Unknown evidence on Completed -> -32603
    *ctrl.wait_result.lock().unwrap() = Some(RunResult {
        run_id: "run_1".into(),
        state: RunState::Completed,
        final_response: Some("ok".into()),
        stop_reason: Some("end_turn".into()),
        error: None,
        evidence: "unknown".into(),
    });
    let (_, err_ev) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/prompt",
        "params": {"sessionId": "ses_test1", "prompt": [{"type": "text", "text": "hi"}]}
    }));
    assert_eq!(err_ev.unwrap()["error"]["code"], ERR_INTERNAL);

    // Unmapped stop_reason -> -32603
    *ctrl.wait_result.lock().unwrap() = Some(RunResult {
        run_id: "run_2".into(),
        state: RunState::Completed,
        final_response: Some("ok".into()),
        stop_reason: Some("weird_stop".into()),
        error: None,
        evidence: "native".into(),
    });
    let (_, err_sr) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 4, "method": "session/prompt",
        "params": {"sessionId": "ses_test1", "prompt": [{"type": "text", "text": "hi"}]}
    }));
    assert_eq!(err_sr.unwrap()["error"]["code"], ERR_INTERNAL);
}

#[test]
fn close_is_idempotent_on_not_found_and_preserves_attachment_on_failure() {
    let ctrl = FakeController::new(true);
    let mut agent = ControlAgent::new(&ctrl, "codex", "acp-test");
    agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": 1}
    }));
    agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 2, "method": "session/new",
        "params": {"cwd": "/tmp", "mcpServers": []}
    }));

    // Backend unavailable on close -> error returned AND attachment preserved
    *ctrl.close_err.lock().unwrap() = Some(ControlError::unavailable("disk busy"));
    let (_, close_fail) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/close",
        "params": {"sessionId": "ses_test1"}
    }));
    assert_eq!(close_fail.unwrap()["error"]["code"], ERR_INTERNAL);
    assert!(agent.attached_sessions.contains("ses_test1"));

    // Unknown session close (not_found) -> idempotent success
    *ctrl.close_err.lock().unwrap() = Some(ControlError::not_found("missing"));
    let (_, close_missing) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 4, "method": "session/close",
        "params": {"sessionId": "ses_never_existed"}
    }));
    let res = close_missing.unwrap();
    assert_eq!(res["result"]["_meta"]["cancelConfirmed"], false);
}

#[test]
fn v2_negotiation_prompt_ack_resume_replay_and_errors() {
    let ctrl = FakeController::new(true);
    let mut agent = ControlAgent::new(&ctrl, "codex", "acp-test");

    // Unsupported version 0 -> -32022
    let (_, bad_ver) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": 0}
    }));
    assert_eq!(bad_ver.unwrap()["error"]["code"], ERR_UNSUPPORTED_VERSION);

    // Negotiate v2 (even when client asks for v3)
    let (_, init) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 2, "method": "initialize",
        "params": {"protocolVersion": 3, "info": {"name": "c", "version": "1"}, "capabilities": {}}
    }));
    let init_res = init.unwrap();
    assert_eq!(init_res["result"]["protocolVersion"], 2);
    assert_eq!(
        init_res["result"]["capabilities"]["session"]["mcp"]["stdio"],
        json!({})
    );

    // session/load removed in v2 -> -32601
    let (_, load_err) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/load",
        "params": {"sessionId": "ses_test1"}
    }));
    assert_eq!(load_err.unwrap()["error"]["code"], ERR_METHOD_NOT_FOUND);

    // v2 session/resume with replayFrom: start emits replay + replay_complete + state_update
    let (notifs, res) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 4, "method": "session/resume",
        "params": {"sessionId": "ses_test1", "cwd": "/tmp", "replayFrom": {"type": "start"}}
    }));
    assert!(res.unwrap()["result"]["configOptions"].is_array());
    assert_eq!(notifs.len(), 3);
    assert_eq!(
        notifs[0]["params"]["update"]["sessionUpdate"],
        "agent_message"
    );
    assert_eq!(
        notifs[1]["params"]["update"]["sessionUpdate"],
        "replay_complete"
    );
    assert_eq!(
        notifs[2]["params"]["update"]["sessionUpdate"],
        "state_update"
    );

    // v2 session/prompt returns immediate messageId + idempotencyKey convergence
    let (p_notifs, p_resp) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 5, "method": "session/prompt",
        "params": {
            "sessionId": "ses_test1",
            "idempotencyKey": "k1",
            "prompt": [{"type": "text", "text": "hello v2"}]
        }
    }));
    let msg_id = p_resp.unwrap()["result"]["messageId"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(msg_id.starts_with("msg_user_"));
    assert_eq!(
        p_notifs[0]["params"]["update"]["sessionUpdate"],
        "user_message"
    );
    assert_eq!(
        p_notifs[1]["params"]["update"]["sessionUpdate"],
        "state_update"
    );
    assert_eq!(p_notifs[1]["params"]["update"]["state"], "running");

    // Retry with same idempotencyKey returns original messageId without new updates
    let (retry_notifs, retry_resp) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 6, "method": "session/prompt",
        "params": {
            "sessionId": "ses_test1",
            "idempotencyKey": "k1",
            "prompt": [{"type": "text", "text": "hello v2"}]
        }
    }));
    assert!(retry_notifs.is_empty());
    assert_eq!(retry_resp.unwrap()["result"]["messageId"], msg_id);
}
