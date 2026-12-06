//! Best-effort session creation: ordered candidates, bounded exponential
//! backoff, first-prompt confirm window, and fallback.
//!
//! Mirrors Python `seshctl.besteffort`.

use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::controller::SessionController;
use crate::errors::ControlError;
use crate::models::{RunState, SessionHandle};
use crate::runtime::BUILTIN_RUNTIME_IDS;

pub const DEFAULT_ATTEMPTS_PER_RUNTIME: usize = 2;
pub const DEFAULT_BACKOFF_BASE: f64 = 0.5;
pub const DEFAULT_BACKOFF_CAP: f64 = 4.0;
pub const DEFAULT_CONFIRM_WINDOW: f64 = 45.0;

fn is_abort_code(code: &str) -> bool {
    matches!(
        code,
        "usage_error" | "not_found" | "not_authorized" | "idempotency_conflict" | "store_too_new"
    )
}

fn is_skip_code(code: &str) -> bool {
    matches!(
        code,
        "unavailable" | "unsupported" | "model_selection_unsupported"
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BestEffortAttempt {
    pub runtime: String,
    pub attempt: usize,
    pub outcome: String,
    pub code: Option<String>,
    pub message: Option<String>,
    pub session_id: Option<String>,
    pub run_id: Option<String>,
    pub run_state: Option<String>,
    pub backoff_seconds: Option<f64>,
    pub cleanup: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BestEffortResult {
    pub session: SessionHandle,
    pub run_id: Option<String>,
    pub request_id: Option<String>,
    pub run_state: Option<String>,
    pub final_response: Option<String>,
    pub attempts: Vec<BestEffortAttempt>,
}

impl BestEffortResult {
    pub fn to_json(&self) -> Value {
        let run_data = self.run_id.as_ref().map(|rid| {
            json!({
                "run_id": rid,
                "request_id": self.request_id,
                "state": self.run_state,
            })
        });
        json!({
            "runtime": self.session.runtime,
            "session": self.session,
            "run": run_data,
            "final_response": self.final_response,
            "attempts": self.attempts,
        })
    }
}

#[derive(Debug, Clone)]
pub struct BestEffortOptions<'a> {
    pub prompt: Option<&'a str>,
    pub model: Option<&'a str>,
    pub mcp_servers: &'a [Value],
    pub runtimes: Option<&'a [String]>,
    pub attempts_per_runtime: usize,
    pub backoff_base: f64,
    pub backoff_cap: f64,
    pub confirm_window: f64,
    pub request_id: Option<&'a str>,
    pub actor: &'a str,
}

impl<'a> Default for BestEffortOptions<'a> {
    fn default() -> Self {
        Self {
            prompt: None,
            model: None,
            mcp_servers: &[],
            runtimes: None,
            attempts_per_runtime: DEFAULT_ATTEMPTS_PER_RUNTIME,
            backoff_base: DEFAULT_BACKOFF_BASE,
            backoff_cap: DEFAULT_BACKOFF_CAP,
            confirm_window: DEFAULT_CONFIRM_WINDOW,
            request_id: None,
            actor: "local-user",
        }
    }
}

fn backoff_delay(base: f64, cap: f64, prior_failures: usize) -> f64 {
    let shift = prior_failures.saturating_sub(1).min(20) as u32;
    (base * (1u64 << shift) as f64).min(cap)
}

fn close_quietly(controller: &dyn SessionController, session_id: &str, actor: &str) -> String {
    match controller.close_session(session_id, actor) {
        Ok(()) => "closed".into(),
        Err(err) => format!("close_failed:{}", err.code),
    }
}

pub fn create_session_best_effort(
    controller: &dyn SessionController,
    cwd: &str,
    opts: &BestEffortOptions<'_>,
) -> Result<BestEffortResult, ControlError> {
    let candidates: Vec<String> = match opts.runtimes {
        Some(list) => {
            let mut order = Vec::new();
            for item in list {
                let trimmed = item.trim();
                if !trimmed.is_empty() && !order.iter().any(|x| x == trimmed) {
                    order.push(trimmed.to_string());
                }
            }
            if order.is_empty() {
                return Err(ControlError::usage(
                    "runtimes must list at least one runtime id.",
                ));
            }
            order
        }
        None => BUILTIN_RUNTIME_IDS
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
    };

    let max_attempts = opts.attempts_per_runtime.max(1);
    let mut attempts = Vec::new();

    for runtime in &candidates {
        match controller.capabilities(runtime) {
            Ok(caps) => {
                if caps.get("available").and_then(Value::as_bool) == Some(false) {
                    attempts.push(BestEffortAttempt {
                        runtime: runtime.clone(),
                        attempt: 0,
                        outcome: "skipped_unavailable".into(),
                        code: Some("unavailable".into()),
                        message: Some("runtime executable is not installed".into()),
                        session_id: None,
                        run_id: None,
                        run_state: None,
                        backoff_seconds: None,
                        cleanup: None,
                    });
                    continue;
                }
            }
            Err(err) if is_skip_code(&err.code) || err.code == "not_found" => {
                attempts.push(BestEffortAttempt {
                    runtime: runtime.clone(),
                    attempt: 0,
                    outcome: "skipped_unavailable".into(),
                    code: Some(err.code),
                    message: Some(err.message),
                    session_id: None,
                    run_id: None,
                    run_state: None,
                    backoff_seconds: None,
                    cleanup: None,
                });
                continue;
            }
            Err(err) => return Err(err),
        }

        for attempt in 1..=max_attempts {
            let handle =
                match controller.create(runtime, cwd, opts.model, opts.mcp_servers, opts.actor) {
                    Ok(h) => h,
                    Err(err) => {
                        if is_abort_code(&err.code) {
                            return Err(err);
                        }
                        let skip = is_skip_code(&err.code);
                        let delay = if !skip && attempt < max_attempts {
                            Some(backoff_delay(opts.backoff_base, opts.backoff_cap, attempt))
                        } else {
                            None
                        };
                        attempts.push(BestEffortAttempt {
                            runtime: runtime.clone(),
                            attempt,
                            outcome: "create_failed".into(),
                            code: Some(err.code),
                            message: Some(err.message),
                            session_id: None,
                            run_id: None,
                            run_state: None,
                            backoff_seconds: delay,
                            cleanup: None,
                        });
                        if skip {
                            break;
                        }
                        if let Some(secs) = delay {
                            thread::sleep(Duration::from_secs_f64(secs));
                        }
                        continue;
                    }
                };

            let Some(prompt_str) = opts.prompt else {
                attempts.push(BestEffortAttempt {
                    runtime: runtime.clone(),
                    attempt,
                    outcome: "started".into(),
                    code: None,
                    message: None,
                    session_id: Some(handle.id.clone()),
                    run_id: None,
                    run_state: None,
                    backoff_seconds: None,
                    cleanup: None,
                });
                return Ok(BestEffortResult {
                    session: handle,
                    run_id: None,
                    request_id: None,
                    run_state: None,
                    final_response: None,
                    attempts,
                });
            };

            let req_id = opts
                .request_id
                .map(str::to_string)
                .unwrap_or_else(|| Uuid::new_v4().simple().to_string());
            let blocks = vec![json!({"type": "text", "text": prompt_str})];
            let run_id =
                match controller.start_turn(&handle.id, &blocks, &req_id, "queue", opts.actor) {
                    Ok(rid) => rid,
                    Err(err) => {
                        let cleanup = close_quietly(controller, &handle.id, opts.actor);
                        if is_abort_code(&err.code) {
                            return Err(err);
                        }
                        let skip = is_skip_code(&err.code);
                        let delay = if !skip && attempt < max_attempts {
                            Some(backoff_delay(opts.backoff_base, opts.backoff_cap, attempt))
                        } else {
                            None
                        };
                        attempts.push(BestEffortAttempt {
                            runtime: runtime.clone(),
                            attempt,
                            outcome: "submit_failed".into(),
                            code: Some(err.code),
                            message: Some(err.message),
                            session_id: Some(handle.id),
                            run_id: None,
                            run_state: None,
                            backoff_seconds: delay,
                            cleanup: Some(cleanup),
                        });
                        if skip {
                            break;
                        }
                        if let Some(secs) = delay {
                            thread::sleep(Duration::from_secs_f64(secs));
                        }
                        continue;
                    }
                };

            match controller.wait(&run_id, Some(opts.confirm_window)) {
                Ok(res) if res.state == RunState::Failed => {
                    let cleanup = close_quietly(controller, &handle.id, opts.actor);
                    attempts.push(BestEffortAttempt {
                        runtime: runtime.clone(),
                        attempt,
                        outcome: "turn_failed".into(),
                        code: res
                            .error
                            .as_ref()
                            .and_then(|e| e.get("code"))
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        message: res
                            .error
                            .as_ref()
                            .and_then(|e| e.get("message"))
                            .and_then(Value::as_str)
                            .map(str::to_string),
                        session_id: Some(handle.id),
                        run_id: Some(run_id),
                        run_state: Some("failed".into()),
                        backoff_seconds: None,
                        cleanup: Some(cleanup),
                    });
                    break;
                }
                Ok(res) => {
                    let state_str = match res.state {
                        RunState::Completed => "completed",
                        RunState::Interrupted => "interrupted",
                        RunState::Unknown => "unknown",
                        RunState::Failed => unreachable!(),
                    };
                    attempts.push(BestEffortAttempt {
                        runtime: runtime.clone(),
                        attempt,
                        outcome: "started".into(),
                        code: None,
                        message: None,
                        session_id: Some(handle.id.clone()),
                        run_id: Some(run_id.clone()),
                        run_state: Some(state_str.into()),
                        backoff_seconds: None,
                        cleanup: None,
                    });
                    return Ok(BestEffortResult {
                        session: handle,
                        run_id: Some(run_id),
                        request_id: Some(req_id),
                        run_state: Some(state_str.into()),
                        final_response: res.final_response,
                        attempts,
                    });
                }
                Err(err) if err.code == "wait_timeout" => {
                    attempts.push(BestEffortAttempt {
                        runtime: runtime.clone(),
                        attempt,
                        outcome: "started".into(),
                        code: None,
                        message: None,
                        session_id: Some(handle.id.clone()),
                        run_id: Some(run_id.clone()),
                        run_state: Some("running".into()),
                        backoff_seconds: None,
                        cleanup: None,
                    });
                    return Ok(BestEffortResult {
                        session: handle,
                        run_id: Some(run_id),
                        request_id: Some(req_id),
                        run_state: Some("running".into()),
                        final_response: None,
                        attempts,
                    });
                }
                Err(err) => {
                    let cleanup = close_quietly(controller, &handle.id, opts.actor);
                    if is_abort_code(&err.code) {
                        return Err(err);
                    }
                    attempts.push(BestEffortAttempt {
                        runtime: runtime.clone(),
                        attempt,
                        outcome: "turn_failed".into(),
                        code: Some(err.code),
                        message: Some(err.message),
                        session_id: Some(handle.id),
                        run_id: Some(run_id),
                        run_state: None,
                        backoff_seconds: None,
                        cleanup: Some(cleanup),
                    });
                    break;
                }
            }
        }
    }

    let mut details = Map::new();
    details.insert("attempts".into(), json!(attempts));
    Err(
        ControlError::create_exhausted("All candidate runtimes failed to start a session.")
            .with_details(details),
    )
}
