//! Stable control errors and `{ok, data, error, meta}` CLI envelope semantics.
//!
//! Mirrors Python `seshctl.errors` so exit codes, error codes,
//! and JSON envelopes remain identical during and after the Rust rewrite.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

pub const EXIT_ERROR: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_NOT_FOUND: i32 = 3;
pub const EXIT_AUTH: i32 = 4;
pub const EXIT_CONFLICT: i32 = 5;
pub const EXIT_TIMEOUT: i32 = 6;

pub const CODE_USAGE: &str = "usage_error";
pub const CODE_NOT_FOUND: &str = "not_found";
pub const CODE_CONFLICT: &str = "conflict";
pub const CODE_IDEMPOTENCY_CONFLICT: &str = "idempotency_conflict";
pub const CODE_TERMINAL_RUN: &str = "terminal_run";
pub const CODE_UNSUPPORTED: &str = "unsupported";
pub const CODE_UNAVAILABLE: &str = "unavailable";
pub const CODE_NOT_AUTHORIZED: &str = "not_authorized";
pub const CODE_TIMEOUT: &str = "wait_timeout";
pub const CODE_UNCERTAIN_DELIVERY: &str = "uncertain_delivery";
pub const CODE_LOST_OWNERSHIP: &str = "lost_ownership";
pub const CODE_UPSTREAM_FAILURE: &str = "upstream_failure";
pub const CODE_STORE_TOO_NEW: &str = "store_too_new";
pub const CODE_MODEL_UNSUPPORTED: &str = "model_selection_unsupported";
pub const CODE_CREATE_EXHAUSTED: &str = "create_exhausted";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorPayload {
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
    pub next_commands: Vec<String>,
    pub details: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Envelope<T = Value> {
    pub ok: bool,
    pub data: Option<T>,
    pub error: Option<ErrorPayload>,
    pub meta: Map<String, Value>,
}

#[derive(Debug, Clone, Error, PartialEq, Eq)]
#[error("{message}")]
pub struct ControlError {
    pub code: String,
    pub message: String,
    pub exit_code: i32,
    pub hint: Option<String>,
    pub next_commands: Vec<String>,
    pub details: Option<Box<Map<String, Value>>>,
}

impl ControlError {
    pub fn new(code: impl Into<String>, message: impl Into<String>, exit_code: i32) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            exit_code,
            hint: None,
            next_commands: Vec::new(),
            details: None,
        }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn with_next_commands(mut self, next_commands: Vec<String>) -> Self {
        self.next_commands = next_commands;
        self
    }

    pub fn with_details(mut self, details: Map<String, Value>) -> Self {
        self.details = Some(Box::new(details));
        self
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self::new(CODE_USAGE, message, EXIT_USAGE)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(CODE_NOT_FOUND, message, EXIT_NOT_FOUND)
    }

    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new(CODE_CONFLICT, message, EXIT_CONFLICT)
    }

    pub fn idempotency_conflict(message: impl Into<String>) -> Self {
        Self::new(CODE_IDEMPOTENCY_CONFLICT, message, EXIT_CONFLICT)
    }

    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new(CODE_UNSUPPORTED, message, EXIT_USAGE)
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(CODE_UNAVAILABLE, message, EXIT_ERROR)
    }

    pub fn wait_timeout(message: impl Into<String>) -> Self {
        Self::new(CODE_TIMEOUT, message, EXIT_TIMEOUT)
    }

    pub fn uncertain_delivery(message: impl Into<String>) -> Self {
        Self::new(CODE_UNCERTAIN_DELIVERY, message, EXIT_ERROR)
    }

    pub fn lost_ownership(message: impl Into<String>) -> Self {
        Self::new(CODE_LOST_OWNERSHIP, message, EXIT_CONFLICT)
    }

    pub fn upstream_failure(message: impl Into<String>) -> Self {
        Self::new(CODE_UPSTREAM_FAILURE, message, EXIT_ERROR)
    }

    pub fn create_exhausted(message: impl Into<String>) -> Self {
        Self::new(CODE_CREATE_EXHAUSTED, message, EXIT_ERROR)
    }

    /// Resolve CLI exit code matching Python `cli.EXIT_BY_CODE` precedence.
    pub fn cli_exit_code(&self) -> i32 {
        match self.code.as_str() {
            CODE_USAGE => EXIT_USAGE,
            CODE_NOT_FOUND => EXIT_NOT_FOUND,
            CODE_NOT_AUTHORIZED => EXIT_AUTH,
            CODE_CONFLICT => EXIT_CONFLICT,
            CODE_TIMEOUT => EXIT_TIMEOUT,
            _ if (1..=6).contains(&self.exit_code) => self.exit_code,
            _ => EXIT_ERROR,
        }
    }

    pub fn to_payload(&self) -> ErrorPayload {
        ErrorPayload {
            code: self.code.clone(),
            message: self.message.clone(),
            hint: self.hint.clone(),
            next_commands: self.next_commands.clone(),
            details: self.details.as_deref().cloned(),
        }
    }

    pub fn to_envelope(&self, meta: Map<String, Value>) -> Envelope<Value> {
        Envelope {
            ok: false,
            data: None,
            error: Some(self.to_payload()),
            meta,
        }
    }
}

pub fn ok_envelope<T: Serialize>(data: T, meta: Map<String, Value>) -> Envelope<T> {
    Envelope {
        ok: true,
        data: Some(data),
        error: None,
        meta,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_exit_codes_match_python_contract() {
        assert_eq!(ControlError::usage("bad").cli_exit_code(), 2);
        assert_eq!(ControlError::not_found("missing").cli_exit_code(), 3);
        assert_eq!(
            ControlError::new(CODE_NOT_AUTHORIZED, "denied", 1).cli_exit_code(),
            4
        );
        assert_eq!(ControlError::conflict("busy").cli_exit_code(), 5);
        assert_eq!(ControlError::idempotency_conflict("dup").cli_exit_code(), 5);
        assert_eq!(ControlError::wait_timeout("slow").cli_exit_code(), 6);
        assert_eq!(ControlError::unavailable("gone").cli_exit_code(), 1);
    }

    #[test]
    fn envelope_serialization_preserves_required_keys() {
        let mut meta = Map::new();
        meta.insert(
            "version".into(),
            Value::String(env!("CARGO_PKG_VERSION").into()),
        );
        let env = ControlError::usage("bad flag")
            .with_hint("check describe")
            .to_envelope(meta);
        let json = serde_json::to_value(&env).expect("serialize envelope");
        assert_eq!(json["ok"], Value::Bool(false));
        assert!(json["data"].is_null());
        assert_eq!(json["error"]["code"], "usage_error");
        assert_eq!(json["error"]["hint"], "check describe");
        assert_eq!(json["error"]["next_commands"], serde_json::json!([]));
        assert!(json["error"]["details"].is_null());
    }
}
