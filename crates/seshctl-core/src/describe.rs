//! Single-source machine-readable CLI command catalog for `describe`.
//!
//! Matches Python `seshctl.cli.COMMANDS` and `COMMAND_ORDER`
//! field-for-field so agents and parity tests observe identical metadata.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::errors::ControlError;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamSpec {
    pub flags: Vec<String>,
    pub required: bool,
    pub choices: Option<Vec<String>>,
    pub default: Value,
    pub help: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommandSpec {
    pub command: String,
    pub summary: String,
    pub risk: String,
    pub params: Vec<ParamSpec>,
    pub examples: Vec<String>,
}

fn param(
    flag: &str,
    required: bool,
    choices: Option<&[&str]>,
    default: Value,
    help: &str,
) -> ParamSpec {
    ParamSpec {
        flags: vec![flag.to_string()],
        required,
        choices: choices.map(|c| c.iter().map(|s| (*s).to_string()).collect()),
        default,
        help: help.to_string(),
    }
}

fn arg_json() -> ParamSpec {
    param(
        "--json",
        false,
        None,
        json!(false),
        "Force machine JSON output even on a TTY.",
    )
}

fn arg_root() -> ParamSpec {
    param(
        "--root",
        false,
        None,
        Value::Null,
        "Isolated state root for this consumer.",
    )
}

fn arg_namespace() -> ParamSpec {
    param(
        "--namespace",
        false,
        None,
        json!("default"),
        "Namespace inside the state root.",
    )
}

fn arg_cwd() -> ParamSpec {
    param(
        "--cwd",
        true,
        None,
        Value::Null,
        "Absolute project directory.",
    )
}

fn arg_model() -> ParamSpec {
    param(
        "--model",
        false,
        None,
        Value::Null,
        "Optional model for this launch only; omit to inherit runtime defaults.",
    )
}

fn arg_dry_run() -> ParamSpec {
    param(
        "--dry-run",
        false,
        None,
        json!(false),
        "Validate and preview without side effects; creates no state.",
    )
}

fn arg_mcp() -> ParamSpec {
    param(
        "--mcp-servers",
        false,
        None,
        Value::Null,
        "JSON array of stdio MCP servers for this session (default: none).",
    )
}

fn arg_mcp_file() -> ParamSpec {
    param(
        "--mcp-servers-file",
        false,
        None,
        Value::Null,
        "Path to a JSON array file of stdio MCP servers; '-' reads piped stdin. Mutually exclusive with --mcp-servers; prefer this file channel for secrets.",
    )
}

fn arg_session_id() -> ParamSpec {
    param(
        "--session-id",
        true,
        None,
        Value::Null,
        "Exact local control session id.",
    )
}

fn arg_run_id() -> ParamSpec {
    param(
        "--run-id",
        true,
        None,
        Value::Null,
        "Durable run id returned by run submit.",
    )
}

fn arg_actor() -> ParamSpec {
    param(
        "--actor",
        false,
        None,
        json!("local-user"),
        "Audit actor identity recorded for this operation.",
    )
}

fn arg_auto_approve() -> ParamSpec {
    param(
        "--auto-approve",
        false,
        None,
        json!(false),
        "Pass the runtime's non-interactive auto-approval flags on launch or resume.",
    )
}

fn arg_backend() -> ParamSpec {
    param(
        "--backend",
        false,
        Some(&["tmux", "acp"]),
        Value::Null,
        "Optional execution backend ('tmux' default, or opt-in 'acp' for supported runtimes).",
    )
}

pub fn command_catalog() -> Vec<CommandSpec> {
    vec![
        CommandSpec {
            command: "version".into(),
            summary: "Print package and interpreter versions. Offline.".into(),
            risk: "read".into(),
            params: vec![arg_json()],
            examples: vec!["version --json".into()],
        },
        CommandSpec {
            command: "describe".into(),
            summary: "Machine-readable command/parameter reference from the live parser.".into(),
            risk: "read".into(),
            params: vec![
                arg_json(),
                param("--command", false, None, Value::Null, "Describe one command only."),
            ],
            examples: vec!["describe --json".into(), "describe --command run".into()],
        },
        CommandSpec {
            command: "doctor".into(),
            summary: "Read-only environment checks: interpreter, extras, runtimes, state root.".into(),
            risk: "read".into(),
            params: vec![arg_json(), arg_root(), arg_namespace()],
            examples: vec!["doctor --json".into()],
        },
        CommandSpec {
            command: "plan create".into(),
            summary: "Pure fresh-launch plan (argv/cwd); never launches or writes state.".into(),
            risk: "read".into(),
            params: vec![
                arg_json(),
                param("--runtime", true, None, Value::Null, "Runtime id."),
                arg_cwd(),
                arg_model(),
            ],
            examples: vec!["plan create --runtime codex --cwd /tmp/proj".into()],
        },
        CommandSpec {
            command: "plan resume".into(),
            summary: "Pure native-resume plan for an exact session mapping; never launches.".into(),
            risk: "read".into(),
            params: vec![
                arg_json(),
                param("--runtime", true, None, Value::Null, ""),
                param("--session-id", true, None, Value::Null, ""),
                param("--path", true, None, Value::Null, "Exact native history path."),
                arg_cwd(),
            ],
            examples: vec![
                "plan resume --runtime claude --session-id abc --path /h --cwd /tmp/proj".into(),
            ],
        },
        CommandSpec {
            command: "session create".into(),
            summary: "Create and host a controlled session; omit --runtime for best-effort selection with backoff and fallback.".into(),
            risk: "write_local".into(),
            params: vec![
                arg_json(),
                arg_root(),
                arg_namespace(),
                param(
                    "--runtime",
                    false,
                    None,
                    Value::Null,
                    "Runtime id; omit for best-effort selection with backoff and fallback.",
                ),
                arg_cwd(),
                arg_model(),
                param(
                    "--prompt",
                    false,
                    None,
                    Value::Null,
                    "First-turn brief; submitted once the session is hosted.",
                ),
                param(
                    "--prompt-file",
                    false,
                    None,
                    Value::Null,
                    "Path to a brief file; '-' reads piped stdin.",
                ),
                arg_dry_run(),
                arg_mcp(),
                arg_mcp_file(),
                arg_actor(),
                arg_auto_approve(),
                arg_backend(),
            ],
            examples: vec![
                "session create --runtime pi --cwd /tmp/proj".into(),
                "session create --cwd /tmp/proj --prompt 'fix the login retry'".into(),
            ],
        },
        CommandSpec {
            command: "session resume".into(),
            summary: "Resume an exact known session without rescanning or guessing.".into(),
            risk: "write_local".into(),
            params: vec![
                arg_json(),
                arg_root(),
                arg_namespace(),
                arg_session_id(),
                param(
                    "--cwd",
                    false,
                    None,
                    Value::Null,
                    "Optional cwd; must match the stored session when given.",
                ),
                arg_dry_run(),
                arg_mcp(),
                arg_mcp_file(),
                arg_actor(),
                arg_auto_approve(),
                arg_backend(),
                param(
                    "--runtime",
                    false,
                    None,
                    Value::Null,
                    "Runtime id when importing an existing native session via --backend acp.",
                ),
            ],
            examples: vec!["session resume --session-id ses_abc".into()],
        },
        CommandSpec {
            command: "session close".into(),
            summary: "Cancel owned work and release resources; never deletes history.".into(),
            risk: "write_local".into(),
            params: vec![
                arg_json(),
                arg_root(),
                arg_namespace(),
                arg_session_id(),
                arg_actor(),
            ],
            examples: vec!["session close --session-id ses_abc".into()],
        },
        CommandSpec {
            command: "session list".into(),
            summary: "List controlled sessions, optionally filtered by cwd.".into(),
            risk: "read".into(),
            params: vec![
                arg_json(),
                arg_root(),
                arg_namespace(),
                param("--cwd", false, None, Value::Null, ""),
                param("--cursor", false, None, Value::Null, ""),
            ],
            examples: vec!["session list --json".into()],
        },
        CommandSpec {
            command: "run submit".into(),
            summary: "Submit one prompt turn; returns a durable run id immediately.".into(),
            risk: "write_local".into(),
            params: vec![
                arg_json(),
                arg_root(),
                arg_namespace(),
                arg_session_id(),
                param("--prompt", false, None, Value::Null, ""),
                param(
                    "--prompt-file",
                    false,
                    None,
                    Value::Null,
                    "Path to a brief file; '-' reads piped stdin.",
                ),
                param(
                    "--request-id",
                    false,
                    None,
                    Value::Null,
                    "Immutable idempotency key (default: generated).",
                ),
                param(
                    "--on-busy",
                    false,
                    Some(&["queue", "steer", "reject"]),
                    json!("queue"),
                    "Disposition when the session is busy.",
                ),
                arg_dry_run(),
                arg_actor(),
                arg_auto_approve(),
            ],
            examples: vec![
                "run submit --session-id ses_abc --prompt 'fix the login retry'".into(),
            ],
        },
        CommandSpec {
            command: "run wait".into(),
            summary: "Block until the run settles. A timeout never cancels the work.".into(),
            risk: "read".into(),
            params: vec![
                arg_json(),
                arg_root(),
                arg_namespace(),
                arg_run_id(),
                param(
                    "--timeout",
                    false,
                    None,
                    json!(300.0),
                    "Seconds to wait (default 300, max 3600).",
                ),
            ],
            examples: vec!["run wait --run-id run_abc --timeout 120".into()],
        },
        CommandSpec {
            command: "run events".into(),
            summary: "Read buffered run events, or follow them as JSONL.".into(),
            risk: "read".into(),
            params: vec![
                arg_json(),
                arg_root(),
                arg_namespace(),
                arg_run_id(),
                param("--after", false, None, json!(0), ""),
                param("--limit", false, None, json!(50), ""),
                param(
                    "--follow",
                    false,
                    None,
                    json!(false),
                    "Stream JSONL until settled or the budget expires.",
                ),
                param("--timeout", false, None, json!(60.0), ""),
                param(
                    "--unbounded",
                    false,
                    None,
                    json!(false),
                    "Lift the follow budget (rows/time).",
                ),
            ],
            examples: vec![
                "run events --run-id run_abc --after 0".into(),
                "run events --run-id run_abc --follow --timeout 30".into(),
            ],
        },
        CommandSpec {
            command: "run interrupt".into(),
            summary: "Request cancellation of exactly this run; never unrelated work.".into(),
            risk: "write_local".into(),
            params: vec![
                arg_json(),
                arg_root(),
                arg_namespace(),
                arg_run_id(),
                arg_actor(),
            ],
            examples: vec!["run interrupt --run-id run_abc".into()],
        },
        CommandSpec {
            command: "run list".into(),
            summary: "List durable runs in the control store (unsettled by default; read-only).".into(),
            risk: "read".into(),
            params: vec![
                arg_json(),
                arg_root(),
                arg_namespace(),
                param(
                    "--session-id",
                    false,
                    None,
                    Value::Null,
                    "Filter by session_id or session_ref.",
                ),
                param(
                    "--execution",
                    false,
                    Some(&["queued", "running", "completed", "failed", "interrupted", "unknown"]),
                    Value::Null,
                    "Filter by execution state.",
                ),
                param(
                    "--all",
                    false,
                    None,
                    json!(false),
                    "Include settled runs in addition to unsettled runs.",
                ),
                param(
                    "--limit",
                    false,
                    None,
                    json!(50),
                    "Maximum runs to return per page (1-500).",
                ),
                param(
                    "--cursor",
                    false,
                    None,
                    Value::Null,
                    "Pagination cursor from a previous run list response.",
                ),
            ],
            examples: vec![
                "run list --json".into(),
                "run list --root ~/.config/corral/control --json".into(),
                "run list --all --limit 20 --json".into(),
            ],
        },
        CommandSpec {
            command: "run status".into(),
            summary: "Inspect the current stored status record for one durable run (read-only).".into(),
            risk: "read".into(),
            params: vec![arg_json(), arg_root(), arg_namespace(), arg_run_id()],
            examples: vec!["run status --run-id run_abc --json".into()],
        },
        CommandSpec {
            command: "run result".into(),
            summary: "Read the projected outcome/result for one durable run (read-only).".into(),
            risk: "read".into(),
            params: vec![arg_json(), arg_root(), arg_namespace(), arg_run_id()],
            examples: vec!["run result --run-id run_abc --json".into()],
        },
        CommandSpec {
            command: "acp".into(),
            summary: "Serve one runtime as an ACP agent over stdio (protocol-only stdout).".into(),
            risk: "serve".into(),
            params: vec![
                param("--runtime", true, None, Value::Null, ""),
                arg_root(),
                arg_namespace(),
                param("--actor", false, None, json!("acp-client"), ""),
            ],
            examples: vec!["acp --runtime codex".into()],
        },
    ]
}

pub fn describe_commands(wanted: Option<&str>) -> Result<Value, ControlError> {
    let catalog = command_catalog();
    if let Some(name) = wanted {
        let found = catalog.iter().find(|c| c.command == name);
        match found {
            Some(spec) => Ok(json!({ "commands": spec })),
            None => {
                let names: Vec<&str> = catalog.iter().map(|c| c.command.as_str()).collect();
                Err(ControlError::usage(format!("Unknown command: {name}."))
                    .with_hint(format!("Available: {}.", names.join(", "))))
            }
        }
    } else {
        Ok(json!({ "commands": catalog }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_has_17_commands() {
        assert_eq!(command_catalog().len(), 17);
    }

    #[test]
    fn describe_unknown_command_returns_usage_error() {
        let err = describe_commands(Some("nope")).expect_err("must fail");
        assert_eq!(err.code, "usage_error");
        assert_eq!(err.cli_exit_code(), 2);
    }
}
