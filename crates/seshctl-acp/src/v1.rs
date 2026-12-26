//! ACP v1 (stable) session load, full-fidelity history replay, live run streaming,
//! and lossless turn outcome encoding.

use std::collections::{HashMap, HashSet};

use serde_json::{json, Map, Value};
use seshctl_core::controller::SessionController;
use seshctl_core::errors::ControlError;
use seshctl_core::models::{ControlEvent, RunResult, RunState};

use crate::agent::ControlAgent;
use crate::protocol::{
    build_v1_prompt_response, control_err_to_rpc, extract_raw_input, extract_raw_output,
    map_tool_status_and_content, normalize_acp_mcp_servers, reject_additional_directories,
    strip_truncation_suffix, validate_cwd, RpcError, ERR_INTERNAL, ERR_INVALID_PARAMS,
};

fn make_session_update(session_id: &str, update: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": {
            "sessionId": session_id,
            "update": update,
        }
    })
}

fn build_tool_call_start(
    call_id: &str,
    title: &str,
    raw_input: Option<Value>,
    raw_output: Option<Value>,
) -> Value {
    let mut obj = Map::new();
    obj.insert("sessionUpdate".into(), Value::String("tool_call".into()));
    obj.insert("toolCallId".into(), Value::String(call_id.to_string()));
    obj.insert("title".into(), Value::String(title.to_string()));
    if let Some(ri) = raw_input {
        obj.insert("rawInput".into(), ri);
    }
    if let Some(ro) = raw_output {
        obj.insert("rawOutput".into(), ro);
    }
    Value::Object(obj)
}

fn build_tool_call_update(
    call_id: &str,
    status: &str,
    content: Vec<Value>,
    raw_input: Option<Value>,
    raw_output: Option<Value>,
) -> Value {
    let mut obj = Map::new();
    obj.insert(
        "sessionUpdate".into(),
        Value::String("tool_call_update".into()),
    );
    obj.insert("toolCallId".into(), Value::String(call_id.to_string()));
    obj.insert("status".into(), Value::String(status.to_string()));
    if !content.is_empty() {
        obj.insert("content".into(), Value::Array(content));
    }
    if let Some(ri) = raw_input {
        obj.insert("rawInput".into(), ri);
    }
    if let Some(ro) = raw_output {
        obj.insert("rawOutput".into(), ro);
    }
    Value::Object(obj)
}

/// Incremental live event streamer for one active run (shared by v1 & v2).
pub(crate) struct LiveRunStreamer {
    session_id: String,
    run_id: String,
    version: u64,
    cursor: i64,
    seen_tools: HashSet<String>,
    /// Cumulative text seen per `(is_thought, generation, native_key)`.
    last_text: HashMap<(bool, String, String), String>,
    /// Accumulated text streamed via incremental `assistant_delta` events.
    streamed_deltas: String,
    assistant_updates: usize,
}

impl LiveRunStreamer {
    pub(crate) fn new(
        session_id: impl Into<String>,
        run_id: impl Into<String>,
        version: u64,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            run_id: run_id.into(),
            version,
            cursor: 0,
            seen_tools: HashSet::new(),
            last_text: HashMap::new(),
            streamed_deltas: String::new(),
            assistant_updates: 0,
        }
    }

    /// Poll `controller.events(run_id, cursor, 100)` and collect newly emitted `session/update` notifications.
    pub(crate) fn drain(&mut self, controller: &dyn SessionController) -> Vec<Value> {
        let mut out = Vec::new();
        while let Ok(page) = controller.events(&self.run_id, self.cursor, 100) {
            let events = page
                .get("events")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let next_cursor = page
                .get("next_cursor")
                .and_then(Value::as_i64)
                .unwrap_or(self.cursor);
            let has_more = page
                .get("has_more")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if events.is_empty() {
                self.cursor = next_cursor;
                break;
            }
            for ev in &events {
                self.process_event(ev, &mut out);
            }
            if next_cursor <= self.cursor {
                break;
            }
            self.cursor = next_cursor;
            if !has_more {
                break;
            }
        }
        out
    }

    fn process_event(&mut self, ev: &Value, out: &mut Vec<Value>) {
        let Some(obj) = ev.as_object() else {
            return;
        };
        let seq = obj.get("seq").and_then(Value::as_i64).unwrap_or(0);
        let kind = obj
            .get("kind")
            .or_else(|| obj.get("type"))
            .and_then(Value::as_str)
            .unwrap_or_default();

        // Direct incremental delta from inbound ACP streaming (`record_event(..., "assistant_delta", ...)`).
        if kind == "assistant_delta" {
            if let Some(delta) = obj
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                self.streamed_deltas.push_str(delta);
                self.assistant_updates += 1;
                if self.version < 2 {
                    out.push(make_session_update(
                        &self.session_id,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "messageId": format!("{}:stream", self.run_id),
                            "content": { "type": "text", "text": delta },
                        }),
                    ));
                }
            }
            return;
        }

        // Unwrap nested `data` object if present, otherwise use top-level object.
        let data: &Map<String, Value> = obj.get("data").and_then(Value::as_object).unwrap_or(obj);
        let inner_kind = data.get("type").and_then(Value::as_str).unwrap_or(kind);
        let generation = obj
            .get("generation")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let native_key = data
            .get("message_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                data.get("native_seq")
                    .or_else(|| data.get("seq"))
                    .and_then(Value::as_i64)
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| seq.to_string());

        match inner_kind {
            "assistant_message" => {
                if let Some(text) = data
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let (clean, _) = strip_truncation_suffix(text);
                    if !clean.is_empty() {
                        self.emit_text_delta(false, &generation, &native_key, clean, out);
                    }
                }
            }
            "thinking" | "assistant_thinking" => {
                if let Some(text) = data
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    let (clean, _) = strip_truncation_suffix(text);
                    if !clean.is_empty() {
                        self.emit_text_delta(true, &generation, &native_key, clean, out);
                    }
                }
            }
            "tool_call" => {
                let call_id = data
                    .get("call_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{}:{}:{}", self.run_id, generation, native_key));
                let title = data
                    .get("tool")
                    .or_else(|| data.get("name"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("tool");
                let raw_in = extract_raw_input(data);
                let raw_out = extract_raw_output(data);
                if self.seen_tools.insert(call_id.clone()) {
                    out.push(make_session_update(
                        &self.session_id,
                        build_tool_call_start(&call_id, title, raw_in.clone(), raw_out.clone()),
                    ));
                }
                if data.get("result").is_some_and(|v| !v.is_null())
                    || data.get("error").is_some_and(|v| !v.is_null())
                {
                    let (status, content) = map_tool_status_and_content(data);
                    out.push(make_session_update(
                        &self.session_id,
                        build_tool_call_update(&call_id, status, content, raw_in, raw_out),
                    ));
                }
            }
            "tool_result" => {
                let call_id = data
                    .get("call_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{}:{}:{}", self.run_id, generation, native_key));
                let title = data
                    .get("tool")
                    .or_else(|| data.get("name"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("tool");
                let raw_in = extract_raw_input(data);
                let raw_out = extract_raw_output(data);
                let (status, content) = map_tool_status_and_content(data);
                if self.seen_tools.insert(call_id.clone()) {
                    out.push(make_session_update(
                        &self.session_id,
                        build_tool_call_start(&call_id, title, raw_in.clone(), raw_out.clone()),
                    ));
                }
                out.push(make_session_update(
                    &self.session_id,
                    build_tool_call_update(&call_id, status, content, raw_in, raw_out),
                ));
            }
            _ => {}
        }
    }

    fn emit_text_delta(
        &mut self,
        thought: bool,
        generation: &str,
        native_key: &str,
        clean_text: &str,
        out: &mut Vec<Value>,
    ) {
        let map_key = (thought, generation.to_string(), native_key.to_string());
        let delta = match self.last_text.get(&map_key) {
            Some(prev) if prev == clean_text => return,
            Some(prev) if clean_text.starts_with(prev.as_str()) => &clean_text[prev.len()..],
            _ => clean_text,
        };
        if delta.is_empty() {
            return;
        }
        let delta_owned = delta.to_string();
        self.last_text.insert(map_key, clean_text.to_string());
        if !thought {
            self.assistant_updates += 1;
        }
        if self.version < 2 {
            let update_kind = if thought {
                "agent_thought_chunk"
            } else {
                "agent_message_chunk"
            };
            let tag = if thought { "thought" } else { "msg" };
            out.push(make_session_update(
                &self.session_id,
                json!({
                    "sessionUpdate": update_kind,
                    "messageId": format!("{}:{}:{}:{}", self.run_id, tag, generation, native_key),
                    "content": { "type": "text", "text": delta_owned },
                }),
            ));
        }
    }

    /// Reconcile terminal `RunResult` against what was already streamed (v1 lossless tail or error note).
    pub(crate) fn terminal_updates_v1(&self, result: &RunResult) -> Vec<Value> {
        let mut out = Vec::new();
        match result.state {
            RunState::Failed | RunState::Unknown => {
                let state_str = match result.state {
                    RunState::Failed => "failed",
                    _ => "unknown",
                };
                let detail = result
                    .error
                    .as_ref()
                    .map(|e| {
                        let code = e
                            .get("code")
                            .or_else(|| e.get("kind"))
                            .and_then(Value::as_str)
                            .unwrap_or("error");
                        let msg = e.get("message").and_then(Value::as_str).unwrap_or_default();
                        if msg.is_empty() {
                            code.to_string()
                        } else {
                            format!("{code}: {msg}")
                        }
                    })
                    .unwrap_or_else(|| "no recorded error".to_string());
                out.push(make_session_update(
                    &self.session_id,
                    json!({
                        "sessionUpdate": "agent_message_chunk",
                        "content": { "type": "text", "text": format!("[run {state_str}: {detail}]") },
                    }),
                ));
                return out;
            }
            RunState::Interrupted => return out,
            RunState::Completed => {}
        }

        let Some(final_text) = result.final_response.as_deref().filter(|s| !s.is_empty()) else {
            return out;
        };

        // Check if streamed_deltas already covered final_text or is a strict prefix.
        if !self.streamed_deltas.is_empty() {
            if final_text == self.streamed_deltas {
                return out;
            }
            if let Some(tail) = final_text.strip_prefix(self.streamed_deltas.as_str()) {
                if !tail.is_empty() {
                    out.push(make_session_update(
                        &self.session_id,
                        json!({
                            "sessionUpdate": "agent_message_chunk",
                            "messageId": format!("{}:stream", self.run_id),
                            "content": { "type": "text", "text": tail },
                        }),
                    ));
                }
                return out;
            }
        }

        // Check cumulative native assistant messages for exact match or strict prefix.
        for ((thought, generation, native_key), seen) in &self.last_text {
            if *thought {
                continue;
            }
            let (stripped, claimed) = strip_truncation_suffix(seen);
            for (candidate, exact) in [(stripped, claimed), (seen.as_str(), None)] {
                if final_text == candidate {
                    return out;
                }
                if let Some(tail) = final_text.strip_prefix(candidate) {
                    if !tail.is_empty() && exact.is_none_or(|n| tail.len() == n) {
                        out.push(make_session_update(
                            &self.session_id,
                            json!({
                                "sessionUpdate": "agent_message_chunk",
                                "messageId": format!("{}:msg:{}:{}", self.run_id, generation, native_key),
                                "content": { "type": "text", "text": tail },
                            }),
                        ));
                        return out;
                    }
                }
            }
        }

        // Nothing streamed for assistant text yet: deliver full final_response once.
        if self.assistant_updates == 0 {
            out.push(make_session_update(
                &self.session_id,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": format!("{}:result", self.run_id),
                    "content": { "type": "text", "text": final_text },
                }),
            ));
        }
        out
    }
}

impl<'a> ControlAgent<'a> {
    /// Replay full stored history for `session/load` (v1) or `session/resume(replayFrom)` (v2).
    ///
    /// Maps user, assistant, thinking, compaction, tool_call, and tool_result events losslessly.
    /// Fails closed with `-32603` if an unknown event carries replayable content.
    pub(crate) fn replay_events(
        session_id: &str,
        events: &[ControlEvent],
        version: u64,
        notifications: &mut Vec<Value>,
    ) -> Result<(), RpcError> {
        let mut seen_tools: HashSet<String> = HashSet::new();

        for ev in events {
            let inner = ev
                .data
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or(ev.kind.as_str());
            let msg_id = ev
                .data
                .get("message_id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("{session_id}:load:{}:{}", ev.generation, ev.seq));
            let text = ev
                .data
                .get("text")
                .and_then(Value::as_str)
                .map(|s| strip_truncation_suffix(s).0)
                .filter(|s| !s.is_empty());

            match inner {
                "user_message" => {
                    if let Some(t) = text {
                        let update = if version >= 2 {
                            json!({
                                "sessionUpdate": "user_message",
                                "messageId": msg_id,
                                "content": [{"type": "text", "text": t}],
                            })
                        } else {
                            json!({
                                "sessionUpdate": "user_message_chunk",
                                "messageId": msg_id,
                                "content": {"type": "text", "text": t},
                            })
                        };
                        notifications.push(make_session_update(session_id, update));
                    }
                }
                "assistant_message" => {
                    if let Some(t) = text {
                        let update = if version >= 2 {
                            json!({
                                "sessionUpdate": "agent_message",
                                "messageId": msg_id,
                                "content": [{"type": "text", "text": t}],
                            })
                        } else {
                            json!({
                                "sessionUpdate": "agent_message_chunk",
                                "messageId": msg_id,
                                "content": {"type": "text", "text": t},
                            })
                        };
                        notifications.push(make_session_update(session_id, update));
                    }
                }
                "thinking" | "assistant_thinking" | "compaction" => {
                    if let Some(t) = text {
                        let update = if version >= 2 {
                            json!({
                                "sessionUpdate": "agent_thought",
                                "messageId": msg_id,
                                "content": [{"type": "text", "text": t}],
                            })
                        } else {
                            json!({
                                "sessionUpdate": "agent_thought_chunk",
                                "messageId": msg_id,
                                "content": {"type": "text", "text": t},
                            })
                        };
                        notifications.push(make_session_update(session_id, update));
                    }
                }
                "tool_call" => {
                    let call_id = ev
                        .data
                        .get("call_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("replay:{}:{}", ev.generation, ev.seq));
                    let title = ev
                        .data
                        .get("tool")
                        .or_else(|| ev.data.get("name"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("tool");
                    let raw_in = extract_raw_input(&ev.data);
                    let raw_out = extract_raw_output(&ev.data);
                    if seen_tools.insert(call_id.clone()) {
                        notifications.push(make_session_update(
                            session_id,
                            build_tool_call_start(&call_id, title, raw_in.clone(), raw_out.clone()),
                        ));
                    }
                    if ev.data.get("result").is_some_and(|v| !v.is_null())
                        || ev.data.get("error").is_some_and(|v| !v.is_null())
                    {
                        let (status, content) = map_tool_status_and_content(&ev.data);
                        notifications.push(make_session_update(
                            session_id,
                            build_tool_call_update(&call_id, status, content, raw_in, raw_out),
                        ));
                    }
                }
                "tool_result" => {
                    let call_id = ev
                        .data
                        .get("call_id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("replay:{}:{}", ev.generation, ev.seq));
                    let title = ev
                        .data
                        .get("tool")
                        .or_else(|| ev.data.get("name"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("tool");
                    let raw_in = extract_raw_input(&ev.data);
                    let raw_out = extract_raw_output(&ev.data);
                    let (status, content) = map_tool_status_and_content(&ev.data);
                    if seen_tools.insert(call_id.clone()) {
                        notifications.push(make_session_update(
                            session_id,
                            build_tool_call_start(&call_id, title, raw_in.clone(), raw_out.clone()),
                        ));
                    }
                    notifications.push(make_session_update(
                        session_id,
                        build_tool_call_update(&call_id, status, content, raw_in, raw_out),
                    ));
                }
                other => {
                    let has_content = text.is_some()
                        || ev.data.get("call_id").is_some_and(|v| !v.is_null())
                        || ev.data.get("result").is_some_and(|v| !v.is_null())
                        || ev.data.get("error").is_some_and(|v| !v.is_null())
                        || ev.data.get("interaction").is_some_and(|v| !v.is_null());
                    if has_content {
                        return Err(RpcError::new(
                            ERR_INTERNAL,
                            format!(
                                "Cannot faithfully replay history event type {other:?}; refusing lossy load."
                            ),
                        )
                        .with_data(json!({ "sessionId": session_id })));
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn handle_session_load(
        &mut self,
        params: &Value,
        notifications: &mut Vec<Value>,
    ) -> Result<Value, RpcError> {
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| RpcError::new(ERR_INVALID_PARAMS, "session/load requires sessionId"))?;
        let cwd = validate_cwd(params, "session/load", true)?;
        reject_additional_directories(params)?;
        let mcp = normalize_acp_mcp_servers(params.get("mcpServers"), 1)?;
        self.controller
            .resume(session_id, cwd.as_deref(), &mcp, &self.actor)
            .map_err(|e| control_err_to_rpc(&e, Some(session_id)))?;
        let events = self
            .controller
            .load_history(session_id)
            .map_err(|e| control_err_to_rpc(&e, Some(session_id)))?;
        Self::replay_events(session_id, &events, 1, notifications)?;
        self.attached_sessions.insert(session_id.to_string());
        Ok(json!({}))
    }
}

pub(crate) fn v1_turn_outcome_messages(
    session_id: &str,
    run_id: &str,
    req_id: Option<Value>,
    streamer: &LiveRunStreamer,
    cancel_requested: bool,
    wait_res: Result<RunResult, ControlError>,
) -> Vec<Value> {
    let mut out = Vec::new();
    match wait_res {
        Ok(result) => {
            out.extend(streamer.terminal_updates_v1(&result));
            let outcome = build_v1_prompt_response(run_id, &result, cancel_requested);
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
