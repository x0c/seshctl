//! Run/message identity and native-evidence correlation.
//!
//! Mirrors Python `seshctl.correlation`. Only native
//! `user_message` evidence can establish input recording; markers quoted in
//! assistant or tool output never count. Usage observations are deduplicated
//! by native event identity plus usage evidence origin.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use serde_json::{json, Map, Value};

use crate::errors::ControlError;

pub const DEFAULT_NAMESPACE: &str = "session-control";
pub const MAX_PROMPT_CHARS: usize = 100_000;
const EVENT_TEXT_LIMIT: usize = 1_200;
const RESULT_TEXT_LIMIT: usize = 20_000;
const ERROR_TEXT_LIMIT: usize = 400;

const SHORT_RUN_LEN: usize = 8;
const MIN_GENERIC_HEX_LEN: usize = 4;

/// Derive a short, deterministic lowercase tag from a marker namespace.
///
/// Multi-segment names (split on `-`, `_`, or ASCII whitespace) collapse to
/// their initials (e.g. `"session-control"` -> `"sc"`). Single-word names
/// lowercase verbatim (e.g. `"demo"` -> `"demo"`).
pub fn compact_namespace(namespace: &str) -> String {
    let parts: Vec<&str> = namespace
        .split(|c: char| c == '-' || c == '_' || c.is_ascii_whitespace())
        .filter(|part| !part.is_empty())
        .collect();
    match parts.len() {
        0 => "sc".to_string(),
        1 => parts[0].to_ascii_lowercase(),
        _ => parts
            .iter()
            .filter_map(|part| part.chars().next())
            .map(|c| c.to_ascii_lowercase())
            .collect(),
    }
}

fn short_run_token(run_id: &str) -> &str {
    let body = run_id.strip_prefix("run_").unwrap_or(run_id);
    match body.char_indices().nth(SHORT_RUN_LEN) {
        Some((idx, _)) => &body[..idx],
        None => body,
    }
}

fn is_valid_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_valid_message_id(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
}

pub fn marker(run_id: &str, message_id: &str, namespace: &str) -> String {
    let tag = compact_namespace(namespace);
    let short_run = short_run_token(run_id);
    if message_id == "initial" {
        format!("[{tag}:{short_run}]")
    } else {
        format!("[{tag}:{short_run}.{message_id}]")
    }
}

pub fn wire_prompt(run_id: &str, message_id: &str, prompt: &str, namespace: &str) -> String {
    format!("{prompt}\n\n{}", marker(run_id, message_id, namespace))
}

pub fn validate_prompt(text: &str, max_chars: usize) -> Result<&str, ControlError> {
    if text.trim().is_empty() {
        return Err(ControlError::usage("The prompt is empty."));
    }
    if text.contains('\0') {
        return Err(ControlError::usage("The prompt contains a NUL byte."));
    }
    if text.chars().count() > max_chars {
        return Err(
            ControlError::usage(format!("The prompt exceeds {max_chars} characters.")).with_hint(
                "Write long material to a file in the project and reference its path in the brief.",
            ),
        );
    }
    Ok(text)
}

fn parse_compact_marker<'a>(text: &'a str, tag: &str) -> Vec<(&'a str, &'a str)> {
    let prefix = format!("[{tag}:");
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find(&prefix) {
        let after_prefix = &rest[pos + prefix.len()..];
        let Some(close_idx) = after_prefix.find(']') else {
            break;
        };
        let inner = &after_prefix[..close_idx];
        let (run_tok, msg_id) = match inner.split_once('.') {
            Some((r, m)) => (r, m),
            None => (inner, "initial"),
        };
        if is_valid_hex(run_tok) && is_valid_message_id(msg_id) {
            found.push((run_tok, msg_id));
            rest = &after_prefix[close_idx + 1..];
        } else {
            rest = after_prefix;
        }
    }
    found
}

fn parse_legacy_marker<'a>(text: &'a str, namespace: &str) -> Vec<(&'a str, &'a str)> {
    let prefix = format!("[{namespace} run=");
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find(&prefix) {
        let after_prefix = &rest[pos + prefix.len()..];
        let Some(space_idx) = after_prefix.find(" message=") else {
            rest = after_prefix;
            continue;
        };
        let found_run = &after_prefix[..space_idx];
        let after_msg = &after_prefix[space_idx + " message=".len()..];
        let Some(close_idx) = after_msg.find(']') else {
            rest = after_prefix;
            continue;
        };
        let found_msg = &after_msg[..close_idx];
        let valid_run = found_run.strip_prefix("run_").is_some_and(is_valid_hex);
        if valid_run && is_valid_message_id(found_msg) {
            found.push((found_run, found_msg));
            rest = &after_msg[close_idx + 1..];
        } else {
            rest = after_prefix;
        }
    }
    found
}

pub fn own_message(text: Option<&str>, run_id: &str, namespace: &str) -> Option<String> {
    let text = text?;
    let tag = compact_namespace(namespace);
    let expected_short = short_run_token(run_id);
    let expected_full = run_id.strip_prefix("run_").unwrap_or(run_id);
    for (run_tok, msg_id) in parse_compact_marker(text, &tag) {
        if run_tok == expected_short || run_tok == expected_full {
            return Some(msg_id.to_string());
        }
    }
    for (found_run, found_msg) in parse_legacy_marker(text, namespace) {
        if found_run == run_id {
            return Some(found_msg.to_string());
        }
    }
    None
}

/// Return `true` when `text` contains any well-formed compact or legacy
/// correlation marker for `namespace`.
pub fn has_marker(text: &str, namespace: &str) -> bool {
    let tag = compact_namespace(namespace);
    if parse_compact_marker(text, &tag)
        .iter()
        .any(|(run_tok, _)| run_tok.len() >= MIN_GENERIC_HEX_LEN)
    {
        return true;
    }
    !parse_legacy_marker(text, namespace).is_empty()
}

fn trim_text(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        text.to_string()
    } else {
        let prefix: String = text.chars().take(limit).collect();
        format!("{prefix}… [{} more chars]", count - limit)
    }
}

/// Lossless shared projection of one native event JSON object.
pub fn project_event(event: &Value, text_limit: Option<usize>) -> Value {
    let mut out = Map::new();
    out.insert(
        "type".into(),
        event.get("type").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "seq".into(),
        event.get("seq").cloned().unwrap_or(Value::Null),
    );
    out.insert("ts".into(), event.get("ts").cloned().unwrap_or(Value::Null));

    if let Some(text) = event.get("text").and_then(Value::as_str) {
        let projected = match text_limit {
            Some(limit) => trim_text(text, limit),
            None => text.to_string(),
        };
        out.insert("text".into(), Value::String(projected));
    }
    for key in [
        "message_id",
        "turn_id",
        "name",
        "call_id",
        "origin",
        "stop_reason",
        "evidence",
        "result",
        "error",
        "interaction",
        "usage",
        "compaction",
        "raw_input",
        "raw_output",
    ] {
        if let Some(val) = event.get(key) {
            if !val.is_null() {
                out.insert(key.into(), val.clone());
            }
        }
    }
    Value::Object(out)
}

/// Bounded compatibility projection of a native typed event (1,200 char text cap).
pub fn compact_event(event: &Value) -> Value {
    let mut out = Map::new();
    out.insert(
        "type".into(),
        event.get("type").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "native_seq".into(),
        event.get("seq").cloned().unwrap_or(Value::Null),
    );
    out.insert("ts".into(), event.get("ts").cloned().unwrap_or(Value::Null));

    if let Some(text) = event.get("text").and_then(Value::as_str) {
        if !text.is_empty() {
            out.insert(
                "text".into(),
                Value::String(trim_text(text, EVENT_TEXT_LIMIT)),
            );
        }
    }
    if let Some(name) = event.get("name").and_then(Value::as_str) {
        if !name.is_empty() {
            out.insert("tool".into(), Value::String(name.to_string()));
        }
    }
    if let Some(call_id) = event.get("call_id").and_then(Value::as_str) {
        if !call_id.is_empty() {
            out.insert("call_id".into(), Value::String(call_id.to_string()));
        }
    }
    if let Some(result) = event.get("result") {
        if !result.is_null() {
            out.insert(
                "result".into(),
                result.get("status").cloned().unwrap_or(Value::Null),
            );
        }
    }
    if let Some(error) = event.get("error") {
        if !error.is_null() {
            let msg = error
                .get("message")
                .and_then(Value::as_str)
                .map(|m| Value::String(trim_text(m, ERROR_TEXT_LIMIT)))
                .unwrap_or(Value::Null);
            out.insert(
                "error".into(),
                json!({
                    "kind": error.get("kind").cloned().unwrap_or(Value::Null),
                    "message": msg,
                }),
            );
        }
    }
    if let Some(interaction) = event.get("interaction") {
        if !interaction.is_null() {
            out.insert(
                "interaction".into(),
                json!({
                    "purpose": interaction.get("purpose").cloned().unwrap_or(Value::Null),
                    "resolution": interaction.get("resolution").cloned().unwrap_or(Value::Null),
                    "request_id": interaction.get("request_id").cloned().unwrap_or(Value::Null),
                }),
            );
        }
    }
    Value::Object(out)
}

fn event_seq(event: &Value) -> i64 {
    event.get("seq").and_then(Value::as_i64).unwrap_or(0)
}

/// Bind this run's own inputs (marker after `baseline_seq`) to native turns.
pub fn correlate(
    events: &[Value],
    turns: &[Value],
    run_id: &str,
    baseline_seq: i64,
    namespace: &str,
) -> Value {
    let fresh: Vec<&Value> = events
        .iter()
        .filter(|e| event_seq(e) > baseline_seq)
        .collect();
    let mut own: BTreeMap<i64, String> = BTreeMap::new();
    for event in &fresh {
        if event.get("type").and_then(Value::as_str) != Some("user_message") {
            continue;
        }
        if let Some(msg_id) =
            own_message(event.get("text").and_then(Value::as_str), run_id, namespace)
        {
            own.insert(event_seq(event), msg_id);
        }
    }
    if own.is_empty() {
        return json!({ "recorded": false });
    }
    let first = *own.keys().next().expect("nonempty");
    let last_own = *own.keys().next_back().expect("nonempty");
    let turn = turns.iter().find(|t| {
        let start = t.get("start_seq").and_then(Value::as_i64).unwrap_or(0);
        let end = t.get("end_seq").and_then(Value::as_i64).unwrap_or(-1);
        start <= last_own && last_own <= end
    });
    let end = turn
        .and_then(|t| t.get("end_seq").and_then(Value::as_i64))
        .unwrap_or_else(|| fresh.iter().map(|e| event_seq(e)).max().unwrap_or(last_own));

    let selected: Vec<Value> = fresh
        .iter()
        .filter(|e| {
            let s = event_seq(e);
            s >= first && s <= end
        })
        .map(|e| (*e).clone())
        .collect();

    let foreign = selected.iter().any(|e| {
        e.get("type").and_then(Value::as_str) == Some("user_message")
            && !own.contains_key(&event_seq(e))
            && e.get("text")
                .and_then(Value::as_str)
                .is_some_and(|t| !t.trim().is_empty())
    });

    let pending = selected.iter().any(|e| {
        e.get("interaction")
            .and_then(|i| i.get("resolution"))
            .and_then(Value::as_str)
            == Some("pending")
    });

    let outcome = turn.and_then(|t| t.get("outcome")).filter(|v| !v.is_null());
    let outcome_status = outcome
        .and_then(|o| o.get("status").cloned())
        .unwrap_or_else(|| Value::String("in_progress".into()));
    let outcome_evidence = outcome
        .and_then(|o| o.get("evidence"))
        .and_then(|ev| ev.get("origin"))
        .cloned()
        .unwrap_or_else(|| Value::String("unknown".into()));
    let outcome_error = outcome
        .and_then(|o| o.get("error"))
        .and_then(|err| err.get("message"))
        .and_then(Value::as_str)
        .map(|m| Value::String(trim_text(m, ERROR_TEXT_LIMIT)))
        .unwrap_or(Value::Null);
    let stop_reason = outcome
        .and_then(|o| o.get("stop_reason"))
        .cloned()
        .unwrap_or(Value::Null);

    let current_turn = !fresh.iter().any(|e| {
        e.get("type").and_then(Value::as_str) == Some("user_message") && event_seq(e) > end
    });

    let messages: Vec<String> = own
        .values()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    json!({
        "recorded": true,
        "messages": messages,
        "first_seq": first,
        "end_seq": end,
        "turn_id": turn.and_then(|t| t.get("turn_id")).cloned().unwrap_or(Value::Null),
        "outcome": outcome_status,
        "outcome_evidence": outcome_evidence,
        "outcome_error": outcome_error,
        "stop_reason": stop_reason,
        "attribution": if foreign { "mixed" } else { "correlated" },
        "current_turn": current_turn,
        "pending_interaction": pending,
        "events": selected,
    })
}

/// Summarize the correlated range. Completion means the turn ended.
pub fn build_result(observation: &Value, text_limit: Option<usize>) -> Value {
    let events = observation
        .get("events")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let replies: Vec<&Value> = events
        .iter()
        .filter(|e| {
            e.get("type").and_then(Value::as_str) == Some("assistant_message")
                && e.get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|t| !t.trim().is_empty())
        })
        .collect();

    let tools: Vec<&Value> = events
        .iter()
        .filter(|e| e.get("type").and_then(Value::as_str) == Some("tool_call"))
        .collect();

    let mut errors: Vec<Value> = events
        .iter()
        .filter(|e| e.get("error").is_some_and(|v| !v.is_null()))
        .map(|e| {
            if text_limit.is_none() {
                project_event(e, None)
            } else {
                compact_event(e)
            }
        })
        .collect();
    if errors.len() > 10 {
        errors = errors.split_off(errors.len() - 10);
    }

    let mut usage_totals: BTreeMap<&str, i64> = BTreeMap::new();
    let mut models: BTreeSet<String> = BTreeSet::new();
    type UsageIdentity = (Option<i64>, Option<String>, Option<String>, Option<String>);
    let mut seen_usage: HashSet<UsageIdentity> = HashSet::new();
    let mut duplicates_skipped: usize = 0;

    for (idx, event) in events.iter().enumerate() {
        let Some(event_usage) = event.get("usage").filter(|v| !v.is_null()) else {
            continue;
        };
        let seq = event
            .get("seq")
            .or_else(|| event.get("native_seq"))
            .and_then(Value::as_i64);
        let msg_id = event
            .get("message_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        let turn_id = event
            .get("turn_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        let origin = event_usage
            .get("evidence")
            .and_then(|ev| ev.get("origin"))
            .and_then(Value::as_str)
            .map(str::to_string);

        let identity = if seq.is_none() && msg_id.is_none() && turn_id.is_none() && origin.is_none()
        {
            (Some(-(idx as i64) - 1), None, None, None)
        } else {
            (seq, msg_id, turn_id, origin)
        };
        if !seen_usage.insert(identity) {
            duplicates_skipped += 1;
            continue;
        }
        if let Some(model) = event_usage.get("model").and_then(Value::as_str) {
            if !model.is_empty() {
                models.insert(model.to_string());
            }
        }
        for field in [
            "input_tokens",
            "output_tokens",
            "cache_read_tokens",
            "cache_write_tokens",
        ] {
            if let Some(val) = event_usage.get(field).and_then(Value::as_i64) {
                *usage_totals.entry(field).or_insert(0) += val;
            }
        }
    }

    let tools_used: Vec<String> = tools
        .iter()
        .filter_map(|e| {
            e.get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .map(str::to_string)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let stamps: Vec<&str> = events
        .iter()
        .filter_map(|e| {
            e.get("ts")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .collect();
    let started_at = stamps.iter().min().copied();
    let finished_at = stamps.iter().max().copied();

    let final_response = replies
        .last()
        .and_then(|e| e.get("text").and_then(Value::as_str))
        .map(|text| match text_limit {
            Some(limit) => trim_text(text, limit),
            None => text.to_string(),
        });

    let mut out = Map::new();
    out.insert(
        "final_response".into(),
        final_response.map(Value::String).unwrap_or(Value::Null),
    );
    out.insert("assistant_messages".into(), json!(replies.len()));
    out.insert("tool_calls".into(), json!(tools.len()));
    out.insert("tools_used".into(), json!(tools_used));
    out.insert("errors".into(), Value::Array(errors));
    out.insert(
        "usage".into(),
        if usage_totals.is_empty() {
            Value::Null
        } else {
            json!(usage_totals)
        },
    );
    out.insert(
        "observed_models".into(),
        json!(models.into_iter().collect::<Vec<_>>()),
    );
    out.insert(
        "started_at".into(),
        started_at
            .map(|s| Value::String(s.to_string()))
            .unwrap_or(Value::Null),
    );
    out.insert(
        "finished_at".into(),
        finished_at
            .map(|s| Value::String(s.to_string()))
            .unwrap_or(Value::Null),
    );
    out.insert(
        "turn_id".into(),
        observation.get("turn_id").cloned().unwrap_or(Value::Null),
    );
    out.insert(
        "attribution".into(),
        observation
            .get("attribution")
            .cloned()
            .unwrap_or(Value::Null),
    );
    out.insert(
        "outcome_evidence".into(),
        observation
            .get("outcome_evidence")
            .cloned()
            .unwrap_or(Value::Null),
    );
    out.insert("acceptance".into(), Value::String("unverified".into()));
    if duplicates_skipped > 0 {
        out.insert("usage_duplicates_skipped".into(), json!(duplicates_skipped));
    }
    Value::Object(out)
}

pub fn default_result_text_limit() -> Option<usize> {
    Some(RESULT_TEXT_LIMIT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marker_and_own_message_ignore_other_runs() {
        let prompt = wire_prompt("run_abcd1234", "msg_1", "fix bug", DEFAULT_NAMESPACE);
        assert_eq!(
            marker("run_abcd1234", "initial", DEFAULT_NAMESPACE),
            "[sc:abcd1234]"
        );
        assert_eq!(
            marker("run_abcd1234", "msg_1", DEFAULT_NAMESPACE),
            "[sc:abcd1234.msg_1]"
        );
        assert_eq!(
            marker("run_17b3c837d04d488d9d3c2f98a2704c30", "initial", "demo"),
            "[demo:17b3c837]"
        );
        assert_eq!(
            own_message(Some(&prompt), "run_abcd1234", DEFAULT_NAMESPACE),
            Some("msg_1".into())
        );
        assert_eq!(
            own_message(Some(&prompt), "run_deadbeef", DEFAULT_NAMESPACE),
            None
        );

        let full_run = "run_17b3c837d04d488d9d3c2f98a2704c30";
        let initial_prompt = wire_prompt(full_run, "initial", "brief", "demo");
        assert_eq!(
            own_message(Some(&initial_prompt), full_run, "demo"),
            Some("initial".into())
        );
        // Namespaces stay isolated.
        assert_eq!(
            own_message(Some(&initial_prompt), full_run, DEFAULT_NAMESPACE),
            None
        );
        // Legacy long markers remain readable for existing histories.
        let legacy = format!("brief\n\n[demo run={full_run} message=initial]");
        assert_eq!(
            own_message(Some(&legacy), full_run, "demo"),
            Some("initial".into())
        );
        assert!(has_marker(&initial_prompt, "demo"));
        assert!(has_marker(&legacy, "demo"));
        assert!(!has_marker(&initial_prompt, DEFAULT_NAMESPACE));
        assert!(!has_marker("plain [demo:z1] text", "demo"));
    }

    #[test]
    fn correlate_ignores_assistant_quoted_markers_and_detects_foreign_user() {
        let events = vec![
            json!({"seq": 1, "type": "assistant_message", "text": "[session-control run=run_aa11 message=m0]"}),
            json!({"seq": 2, "type": "user_message", "text": "hi\n\n[session-control run=run_aa11 message=m1]"}),
            json!({"seq": 3, "type": "user_message", "text": "foreign interruption"}),
            json!({"seq": 4, "type": "assistant_message", "text": "done", "ts": "2026-12-04T00:00:01Z", "usage": {"input_tokens": 10, "output_tokens": 5, "model": "gpt-5", "evidence": {"origin": "native"}}}),
            json!({"seq": 4, "type": "assistant_message", "text": "done", "ts": "2026-12-04T00:00:01Z", "usage": {"input_tokens": 10, "output_tokens": 5, "model": "gpt-5", "evidence": {"origin": "native"}}}),
        ];
        let turns = vec![json!({
            "turn_id": "t1",
            "start_seq": 2,
            "end_seq": 4,
            "outcome": {"status": "completed", "stop_reason": "end_turn", "evidence": {"origin": "native"}}
        })];
        let obs = correlate(&events, &turns, "run_aa11", 0, DEFAULT_NAMESPACE);
        assert_eq!(obs["recorded"], true);
        assert_eq!(obs["first_seq"], 2);
        assert_eq!(obs["attribution"], "mixed");
        assert_eq!(obs["current_turn"], true);

        let res = build_result(&obs, None);
        assert_eq!(res["final_response"], "done");
        assert_eq!(res["usage"]["input_tokens"], 10);
        assert_eq!(res["usage_duplicates_skipped"], 1);
        assert_eq!(res["acceptance"], "unverified");
    }
}
