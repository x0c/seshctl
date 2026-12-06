//! Run supervision and observation-to-state transition rules.
//!
//! Mirrors Python `seshctl.supervisor`:
//! - Lossless `build_result(observation, None)` for terminal settlements.
//! - Superseded-turn settlement (`current_turn == false` with no unrecorded
//!   own follow-up settles `mixed` as `unknown`/`mixed_attribution` and
//!   unresolved turns as `unknown`/`turn_superseded`).
//! - Never fabricates `completed` from unknown or mixed evidence.

use serde_json::{json, Map, Value};

use crate::correlation::build_result;

/// Compute durable `RunStore` field updates from a correlated `observation`.
///
/// Returns an empty map when no state transition is warranted yet.
pub fn observation_changes(
    observation: &Value,
    has_unrecorded_followup: bool,
) -> Map<String, Value> {
    let mut changes = Map::new();
    if observation.get("recorded").and_then(Value::as_bool) != Some(true) {
        return changes;
    }

    let attribution = observation
        .get("attribution")
        .and_then(Value::as_str)
        .unwrap_or("correlated");
    let outcome = observation
        .get("outcome")
        .and_then(Value::as_str)
        .unwrap_or("in_progress");
    let current_turn = observation
        .get("current_turn")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let pending_interaction = observation
        .get("pending_interaction")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    changes.insert("attribution".into(), Value::String(attribution.to_string()));
    if let Some(turn_id) = observation.get("turn_id").filter(|v| !v.is_null()) {
        changes.insert("turn_id".into(), turn_id.clone());
    }

    // Native terminal outcome takes precedence when attribution is clean.
    if matches!(outcome, "completed" | "failed" | "interrupted") {
        let result = build_result(observation, None);
        if attribution == "mixed" {
            changes.insert("execution".into(), Value::String("unknown".into()));
            changes.insert(
                "error".into(),
                json!({
                    "code": "mixed_attribution",
                    "message": "Foreign user input occurred inside the correlated turn range."
                }),
            );
        } else {
            changes.insert("execution".into(), Value::String(outcome.to_string()));
            if let Some(sr) = observation.get("stop_reason").filter(|v| !v.is_null()) {
                changes.insert("stop_reason".into(), sr.clone());
            }
            if outcome == "failed" {
                let msg = observation
                    .get("outcome_error")
                    .and_then(Value::as_str)
                    .unwrap_or("native turn failed");
                changes.insert(
                    "error".into(),
                    json!({ "code": "upstream_failure", "message": msg }),
                );
            }
        }
        changes.insert("result".into(), result);
        return changes;
    }

    // Superseded turn settlement: a later user turn already started and no
    // unrecorded own follow-up remains.
    if !current_turn && !has_unrecorded_followup {
        let result = build_result(observation, None);
        changes.insert("execution".into(), Value::String("unknown".into()));
        let (code, message) = if attribution == "mixed" {
            (
                "mixed_attribution",
                "Foreign user input superseded the correlated turn.",
            )
        } else {
            (
                "turn_superseded",
                "A later user turn started before native finality was recorded.",
            )
        };
        changes.insert("error".into(), json!({ "code": code, "message": message }));
        changes.insert("result".into(), result);
        return changes;
    }

    if pending_interaction {
        changes.insert("execution".into(), Value::String("awaiting_input".into()));
    } else {
        changes.insert("execution".into(), Value::String("running".into()));
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn superseded_turn_settles_without_hanging() {
        let obs = json!({
            "recorded": true,
            "turn_id": "t1",
            "outcome": "in_progress",
            "attribution": "correlated",
            "current_turn": false,
            "pending_interaction": false,
            "events": [
                {"seq": 1, "type": "user_message", "text": "hi"},
                {"seq": 2, "type": "assistant_message", "text": "partial"}
            ]
        });
        let changes = observation_changes(&obs, false);
        assert_eq!(changes["execution"], "unknown");
        assert_eq!(changes["error"]["code"], "turn_superseded");
    }

    #[test]
    fn mixed_superseded_turn_settles_with_mixed_attribution() {
        let obs = json!({
            "recorded": true,
            "turn_id": "t1",
            "outcome": "in_progress",
            "attribution": "mixed",
            "current_turn": false,
            "pending_interaction": false,
            "events": []
        });
        let changes = observation_changes(&obs, false);
        assert_eq!(changes["execution"], "unknown");
        assert_eq!(changes["error"]["code"], "mixed_attribution");
    }

    #[test]
    fn completed_clean_turn_preserves_lossless_result() {
        let long_reply = "x".repeat(25_000);
        let obs = json!({
            "recorded": true,
            "turn_id": "t2",
            "outcome": "completed",
            "stop_reason": "end_turn",
            "attribution": "correlated",
            "current_turn": true,
            "pending_interaction": false,
            "events": [
                {"seq": 1, "type": "assistant_message", "text": long_reply}
            ]
        });
        let changes = observation_changes(&obs, false);
        assert_eq!(changes["execution"], "completed");
        assert_eq!(changes["stop_reason"], "end_turn");
        assert_eq!(
            changes["result"]["final_response"].as_str().map(str::len),
            Some(25_000)
        );
    }
}
