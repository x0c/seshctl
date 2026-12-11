//! Direct in-process SeshKit observation via `seshkit-core`.
//!
//! Eliminates subprocess CLI spawning and JSON pipe overhead while preserving
//! full-fidelity `seshkit.activity/v1` events, native turn outcomes, and
//! correlation through the sole `crate::correlation` implementation.

use std::env;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::correlation::{correlate, DEFAULT_NAMESPACE};
use crate::errors::ControlError;

pub(crate) fn same_native_path(a: &Path, b: &Path) -> bool {
    a == b
        || a.canonicalize()
            .ok()
            .zip(b.canonicalize().ok())
            .is_some_and(|(a, b)| a == b)
}

fn history_home() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

/// Reject missing or mismatched native OpenCode sessions before a create-capable launch.
/// Keep pure launch plans separate; this check uses SeshKit's exact catalog lookup.
pub fn verify_resume_source(
    runtime: &str,
    native_id: Option<&str>,
    history_path: Option<&str>,
    cwd: &str,
) -> Result<(), ControlError> {
    if runtime != "opencode" {
        return Ok(());
    }
    let id = native_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| {
            ControlError::not_found("OpenCode resume requires an existing full session ID.")
        })?;
    let path = history_path
        .filter(|path| !path.is_empty())
        .ok_or_else(|| {
            ControlError::not_found("OpenCode resume requires a verified native history path.")
        })?;
    if !Path::new(path).is_file() {
        return Err(ControlError::not_found(
            "OpenCode's recorded native history file is missing.",
        ));
    }
    let opts = seshkit_core::parsers::ScanOptions {
        home: history_home(),
        limit: 1,
        include_missing_cwd: false,
    };
    let exact = seshkit_core::parsers::parser_by_id(runtime)
        .and_then(|parser| parser.find_exact(id, &opts))
        .filter(|session| session.id == id)
        .ok_or_else(|| {
            ControlError::not_found(
                "OpenCode session does not exist in the current native history store.",
            )
        })?;
    if !same_native_path(Path::new(path), Path::new(&exact.path))
        || !same_native_path(Path::new(cwd), Path::new(&exact.cwd))
    {
        return Err(ControlError::conflict(
            "OpenCode session no longer matches its recorded history path and workspace.",
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityObservation {
    pub schema: String,
    pub runtime: String,
    pub id: String,
    pub state: String,
    pub revision: String,
    pub events: Vec<Value>,
    pub turns: Vec<Value>,
}

#[derive(Debug, Clone)]
pub struct HistoryObserver {
    pub namespace: String,
}

impl Default for HistoryObserver {
    fn default() -> Self {
        Self {
            namespace: DEFAULT_NAMESPACE.to_string(),
        }
    }
}

impl HistoryObserver {
    pub fn new(namespace: impl Into<String>) -> Self {
        Self {
            namespace: namespace.into(),
        }
    }

    /// Read a full-fidelity `seshkit.activity/v1` snapshot directly in-process
    /// via `seshkit_core::activity::read_activity`.
    pub fn read_activity(
        &self,
        runtime: &str,
        native_id: &str,
        history_path: &Path,
    ) -> Result<ActivityObservation, ControlError> {
        let snapshot = seshkit_core::activity::read_activity(runtime, native_id, history_path)
            .map_err(|err| {
                ControlError::unavailable(format!(
                    "SeshKit failed to read {runtime} activity for {native_id}: {}",
                    err.message
                ))
            })?;
        let raw = serde_json::to_value(&snapshot).map_err(|e| {
            ControlError::unavailable(format!("Cannot serialize SeshKit snapshot: {e}"))
        })?;
        serde_json::from_value(raw).map_err(|e| {
            ControlError::unavailable(format!("Unexpected SeshKit snapshot shape: {e}"))
        })
    }

    /// List native sessions via `seshkit_core::commands::run_list` directly in-process.
    pub fn list_native_sessions(
        &self,
        runtime: Option<&str>,
        cwd: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Value>, ControlError> {
        let query = seshkit_core::commands::ListQuery {
            home: history_home(),
            runtime: runtime.map(str::to_string),
            status: None,
            cwd: cwd.map(str::to_string),
            live_only: false,
            limit,
            top: None,
            include_missing_cwd: false,
            compact: false,
            fields: None,
        };
        let value = seshkit_core::commands::run_list(&query).map_err(|err| {
            ControlError::unavailable(format!("SeshKit list failed: {}", err.message))
        })?;
        Ok(value
            .get("sessions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    /// Correlate one `ActivityObservation` against a delegated run using the
    /// sole shared `crate::correlation::correlate` implementation.
    pub fn correlate_observation(
        &self,
        observation: &ActivityObservation,
        run_id: &str,
        baseline_seq: i64,
    ) -> Value {
        correlate(
            &observation.events,
            &observation.turns,
            run_id,
            baseline_seq,
            &self.namespace,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_observer_correlates_via_shared_correlation_module() {
        let obs = ActivityObservation {
            schema: "seshkit.activity/v1".into(),
            runtime: "codex".into(),
            id: "sess-1".into(),
            state: "ready".into(),
            revision: "rev1".into(),
            events: vec![
                serde_json::json!({
                    "seq": 1,
                    "type": "user_message",
                    "text": "hello\n\n[session-control run=run_abcd message=m1]"
                }),
                serde_json::json!({
                    "seq": 2,
                    "type": "assistant_message",
                    "text": "world"
                }),
            ],
            turns: vec![serde_json::json!({
                "turn_id": "t1",
                "start_seq": 1,
                "end_seq": 2,
                "outcome": {"status": "completed", "stop_reason": "end_turn", "evidence": {"origin": "native"}}
            })],
        };
        let observer = HistoryObserver::default();
        let correlated = observer.correlate_observation(&obs, "run_abcd", 0);
        assert_eq!(correlated["recorded"], true);
        assert_eq!(correlated["outcome"], "completed");
        assert_eq!(correlated["attribution"], "correlated");
    }
}
