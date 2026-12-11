use super::*;
use serde_json::{json, Map, Value};
use seshctl_core::controller::SessionController;
use seshctl_core::errors::ControlError;
use seshctl_core::models::{ControlEvent, RunResult, RunState, SessionHandle};

struct FakeController {
    supports_mcp: bool,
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
    fn events(&self, _run_id: &str, _after: i64, _limit: usize) -> Result<Value, ControlError> {
        Ok(json!({"events": [], "next_cursor": 0, "has_more": false}))
    }
    fn wait(&self, run_id: &str, _timeout_secs: Option<f64>) -> Result<RunResult, ControlError> {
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
        Ok(())
    }
    fn list_sessions(
        &self,
        _cwd: Option<&str>,
        _cursor: Option<&str>,
    ) -> Result<Value, ControlError> {
        Ok(json!({"sessions": [{"id": "ses_test1", "cwd": "/tmp"}], "next_cursor": null}))
    }
    fn load_history(&self, session_id: &str) -> Result<Vec<ControlEvent>, ControlError> {
        let mut data = Map::new();
        data.insert("text".into(), Value::String("replayed hi".into()));
        Ok(vec![ControlEvent {
            seq: 1,
            kind: "assistant_message".into(),
            session_id: session_id.into(),
            run_id: None,
            data,
            evidence: "native".into(),
            generation: "g1".into(),
        }])
    }
}

#[test]
fn baseline_refuses_non_mcp_runtime() {
    let ctrl = FakeController {
        supports_mcp: false,
    };
    let err = require_stdio_mcp_baseline(&ctrl, "pi").expect_err("must refuse pi");
    assert_eq!(err.code, "unsupported");
}

#[test]
fn v1_initialize_prompt_and_load_flow() {
    let ctrl = FakeController { supports_mcp: true };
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

    // v1 session/prompt blocks and returns stopReason + agent_message_chunk
    let (notifs, resp) = agent.handle_message(&json!({
        "jsonrpc": "2.0", "id": 3, "method": "session/prompt",
        "params": {"sessionId": "ses_test1", "prompt": [{"type": "text", "text": "ping"}]}
    }));
    assert_eq!(resp.unwrap()["result"]["stopReason"], "end_turn");
    assert_eq!(notifs.len(), 1);
    assert_eq!(
        notifs[0]["params"]["update"]["sessionUpdate"],
        "agent_message_chunk"
    );
}

#[test]
fn v2_negotiation_prompt_ack_resume_replay_and_errors() {
    let ctrl = FakeController { supports_mcp: true };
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
