//! Standalone native JSON CLI for `seshctl`.
//!
//! Machine contract: non-TTY or `--json` prints exactly one
//! `{ok, data, error, meta}` envelope on stdout with a stable exit code (`0`–`6`);
//! diagnostics go to stderr. `run events --follow` speaks JSONL; `acp` keeps
//! stdout strictly protocol-only.

use std::env;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use clap::{error::ErrorKind, Parser, Subcommand};
use serde_json::{json, Map, Value};
use seshctl_core::besteffort::{
    create_session_best_effort, BestEffortOptions, DEFAULT_ATTEMPTS_PER_RUNTIME,
    DEFAULT_BACKOFF_BASE, DEFAULT_BACKOFF_CAP, DEFAULT_CONFIRM_WINDOW,
};
use seshctl_core::controller::{LocalController, SessionController};
use seshctl_core::describe::describe_commands;
use seshctl_core::errors::{ok_envelope, ControlError, EXIT_USAGE};
use seshctl_core::runtime::{
    build_create_plan, build_resume_plan, default_registry, describe_runtimes, is_available,
    CreatePlanOptions, ResumePlanOptions, ResumeSessionMapping,
};
use seshctl_core::store::is_settled;
use seshctl_core::{seshkit_core_linked, PACKAGE_NAME, VERSION};
use uuid::Uuid;

const MAX_PROMPT_CHARS: usize = 100_000;
const MAX_REQUEST_KEY: usize = 200;
const MAX_MCP_FILE_CHARS: usize = 1_000_000;
const WAIT_DEFAULT_TIMEOUT: f64 = 300.0;
const WAIT_MAX_TIMEOUT: f64 = 3600.0;
const FOLLOW_DEFAULT_TIMEOUT: f64 = 60.0;

#[derive(Debug, Parser)]
#[command(
    name = PACKAGE_NAME,
    about = "Reusable coding-agent session control: pure launch plans, durable audited runs, and evidence correlation.",
    disable_version_flag = true
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Print package and runtime versions. Offline.
    Version {
        #[arg(long)]
        json: bool,
    },
    /// Machine-readable command/parameter reference from the live parser.
    Describe {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        command: Option<String>,
    },
    /// Read-only environment checks: extras, runtimes, state root.
    Doctor {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        root: Option<String>,
        #[arg(long, default_value = "default")]
        namespace: String,
    },
    /// Pure launch/resume plan commands.
    Plan {
        #[command(subcommand)]
        command: PlanCommands,
    },
    /// Controlled session lifecycle commands.
    Session {
        #[command(subcommand)]
        command: SessionCommands,
    },
    /// Durable run submission and observation commands.
    Run {
        #[command(subcommand)]
        command: RunCommands,
    },
    /// Serve one runtime as an ACP agent over stdio (protocol-only stdout).
    Acp {
        #[arg(long)]
        runtime: String,
        #[arg(long)]
        root: Option<String>,
        #[arg(long, default_value = "default")]
        namespace: String,
        #[arg(long, default_value = "acp-client")]
        actor: String,
    },
    /// Internal detached worker that executes one inbound ACP run to settlement.
    #[command(name = "_acp-worker", hide = true)]
    AcpWorker {
        #[arg(long)]
        root: Option<String>,
        #[arg(long, default_value = "default")]
        namespace: String,
        #[arg(long = "run-id")]
        run_id: String,
        #[arg(long, default_value = "local-user")]
        actor: String,
    },
}

#[derive(Debug, Subcommand)]
enum PlanCommands {
    Create {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        runtime: String,
        #[arg(long)]
        cwd: String,
        #[arg(long)]
        model: Option<String>,
    },
    Resume {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        runtime: String,
        #[arg(long = "session-id")]
        session_id: String,
        #[arg(long)]
        path: String,
        #[arg(long)]
        cwd: String,
    },
}

#[derive(Debug, Subcommand)]
enum SessionCommands {
    Create {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        root: Option<String>,
        #[arg(long, default_value = "default")]
        namespace: String,
        #[arg(long)]
        runtime: Option<String>,
        #[arg(long)]
        cwd: String,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        prompt: Option<String>,
        #[arg(long = "prompt-file")]
        prompt_file: Option<String>,
        #[arg(long = "dry-run")]
        dry_run: bool,
        #[arg(long = "mcp-servers")]
        mcp_servers: Option<String>,
        #[arg(long = "mcp-servers-file")]
        mcp_servers_file: Option<String>,
        #[arg(long, default_value = "local-user")]
        actor: String,
        #[arg(long = "auto-approve")]
        auto_approve: bool,
        #[arg(long)]
        backend: Option<String>,
    },
    Resume {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        root: Option<String>,
        #[arg(long, default_value = "default")]
        namespace: String,
        #[arg(long = "session-id")]
        session_id: String,
        #[arg(long)]
        cwd: Option<String>,
        #[arg(long = "dry-run")]
        dry_run: bool,
        #[arg(long = "mcp-servers")]
        mcp_servers: Option<String>,
        #[arg(long = "mcp-servers-file")]
        mcp_servers_file: Option<String>,
        #[arg(long, default_value = "local-user")]
        actor: String,
        #[arg(long = "auto-approve")]
        auto_approve: bool,
        #[arg(long)]
        backend: Option<String>,
        #[arg(long)]
        runtime: Option<String>,
    },
    Close {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        root: Option<String>,
        #[arg(long, default_value = "default")]
        namespace: String,
        #[arg(long = "session-id")]
        session_id: String,
        #[arg(long, default_value = "local-user")]
        actor: String,
    },
    List {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        root: Option<String>,
        #[arg(long, default_value = "default")]
        namespace: String,
        #[arg(long)]
        cwd: Option<String>,
        #[arg(long)]
        cursor: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
enum RunCommands {
    Submit {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        root: Option<String>,
        #[arg(long, default_value = "default")]
        namespace: String,
        #[arg(long = "session-id")]
        session_id: String,
        #[arg(long)]
        prompt: Option<String>,
        #[arg(long = "prompt-file")]
        prompt_file: Option<String>,
        #[arg(long = "request-id")]
        request_id: Option<String>,
        #[arg(long = "on-busy", default_value = "queue")]
        on_busy: String,
        #[arg(long = "dry-run")]
        dry_run: bool,
        #[arg(long, default_value = "local-user")]
        actor: String,
        #[arg(long = "auto-approve")]
        auto_approve: bool,
    },
    Wait {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        root: Option<String>,
        #[arg(long, default_value = "default")]
        namespace: String,
        #[arg(long = "run-id")]
        run_id: String,
        #[arg(long, default_value_t = WAIT_DEFAULT_TIMEOUT)]
        timeout: f64,
    },
    Events {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        root: Option<String>,
        #[arg(long, default_value = "default")]
        namespace: String,
        #[arg(long = "run-id")]
        run_id: String,
        #[arg(long, default_value_t = 0)]
        after: i64,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        follow: bool,
        #[arg(long, default_value_t = FOLLOW_DEFAULT_TIMEOUT)]
        timeout: f64,
        #[arg(long)]
        unbounded: bool,
    },
    Interrupt {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        root: Option<String>,
        #[arg(long, default_value = "default")]
        namespace: String,
        #[arg(long = "run-id")]
        run_id: String,
        #[arg(long, default_value = "local-user")]
        actor: String,
    },
    List {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        root: Option<String>,
        #[arg(long, default_value = "default")]
        namespace: String,
        #[arg(long = "session-id")]
        session_id: Option<String>,
        #[arg(long)]
        execution: Option<String>,
        #[arg(long)]
        all: bool,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        #[arg(long)]
        cursor: Option<String>,
    },
    Status {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        root: Option<String>,
        #[arg(long, default_value = "default")]
        namespace: String,
        #[arg(long = "run-id")]
        run_id: String,
    },
    Result {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        root: Option<String>,
        #[arg(long, default_value = "default")]
        namespace: String,
        #[arg(long = "run-id")]
        run_id: String,
    },
}

fn meta_extra() -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("version".into(), Value::String(VERSION.to_string()));
    map.insert("package".into(), Value::String(PACKAGE_NAME.to_string()));
    map
}

fn wants_json(flag: bool) -> bool {
    flag || !io::stdout().is_terminal()
}

fn emit_ok(data: Value, json_flag: bool) -> i32 {
    if wants_json(json_flag) {
        let env = ok_envelope(data, meta_extra());
        if let Ok(line) = serde_json::to_string(&env) {
            let _ = writeln!(io::stdout(), "{line}");
        }
    } else if let Some(obj) = data.as_object() {
        for (k, v) in obj {
            if v.is_object() || v.is_array() {
                if let Ok(rendered) = serde_json::to_string(v) {
                    let _ = writeln!(io::stdout(), "{k}: {rendered}");
                }
            } else if let Some(s) = v.as_str() {
                let _ = writeln!(io::stdout(), "{k}: {s}");
            } else {
                let _ = writeln!(io::stdout(), "{k}: {v}");
            }
        }
    } else if let Ok(rendered) = serde_json::to_string(&data) {
        let _ = writeln!(io::stdout(), "{rendered}");
    }
    0
}

fn emit_error(err: &ControlError) -> i32 {
    let env = err.to_envelope(meta_extra());
    if let Ok(line) = serde_json::to_string(&env) {
        let _ = writeln!(io::stdout(), "{line}");
    }
    err.cli_exit_code()
}

fn default_state_root() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join(PACKAGE_NAME).join("control");
        }
    }
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    home.join(".config").join(PACKAGE_NAME).join("control")
}

fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        return env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(raw));
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        if let Some(home) = env::var_os("HOME") {
            return PathBuf::from(home).join(rest);
        }
    }
    PathBuf::from(raw)
}

fn validate_cwd(raw: &str) -> Result<String, ControlError> {
    let expanded = expand_tilde(raw);
    if !expanded.is_absolute() {
        return Err(ControlError::usage(
            "--cwd must be an absolute project path.",
        ));
    }
    let resolved = std::fs::canonicalize(&expanded).map_err(|_| {
        ControlError::not_found(format!(
            "The project directory does not exist: {}.",
            expanded.display()
        ))
    })?;
    if !resolved.is_dir() {
        return Err(ControlError::not_found(format!(
            "The project directory does not exist: {}.",
            resolved.display()
        )));
    }
    Ok(resolved.to_string_lossy().to_string())
}

fn guard_create_directory(cwd: &str) -> Result<(), ControlError> {
    let cwd_path = PathBuf::from(cwd);
    let root_path = std::fs::canonicalize("/").unwrap_or_else(|_| PathBuf::from("/"));
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .and_then(|p| std::fs::canonicalize(p).ok());
    let mut protected = vec![root_path];
    if let Some(h) = home {
        protected.push(h.join("Desktop"));
        protected.push(h.join("Documents"));
        protected.push(h);
    }
    if protected.iter().any(|p| p == &cwd_path) {
        return Err(ControlError::usage(
            "Agents are not launched in /, the home root, Desktop or Documents.",
        )
        .with_hint("Pass the project's own directory."));
    }
    Ok(())
}

fn validate_key(raw: &str, name: &str) -> Result<String, ControlError> {
    let text = raw.trim();
    if text.is_empty()
        || text.len() > MAX_REQUEST_KEY
        || text.chars().any(|c| (c as u32) < 32 || c.is_whitespace())
    {
        return Err(ControlError::usage(format!(
            "{name} must be 1-{MAX_REQUEST_KEY} printable characters without whitespace."
        )));
    }
    Ok(text.to_string())
}

fn read_prompt(inline: Option<&str>, file: Option<&str>) -> Result<String, ControlError> {
    if inline.is_some() == file.is_some() {
        return Err(ControlError::usage(
            "Pass exactly one of --prompt or --prompt-file.",
        ));
    }
    let text = if let Some(s) = inline {
        s.to_string()
    } else if let Some(path) = file {
        if path == "-" {
            if io::stdin().is_terminal() {
                return Err(ControlError::usage("--prompt-file - needs piped stdin."));
            }
            let mut buf = String::new();
            io::stdin()
                .read_to_string(&mut buf)
                .map_err(|e| ControlError::usage(format!("Cannot read --prompt-file: {e}.")))?;
            buf
        } else {
            std::fs::read_to_string(path)
                .map_err(|e| ControlError::usage(format!("Cannot read --prompt-file: {e}.")))?
        }
    } else {
        unreachable!()
    };
    if text.trim().is_empty() {
        return Err(ControlError::usage("The prompt is empty."));
    }
    if text.contains('\0') {
        return Err(ControlError::usage("The prompt contains a NUL byte."));
    }
    if text.chars().count() > MAX_PROMPT_CHARS {
        return Err(ControlError::usage(format!(
            "The prompt exceeds {MAX_PROMPT_CHARS} characters."
        ))
        .with_hint("Write long material to a file in the project and reference its path."));
    }
    Ok(text)
}

fn resolve_mcp_servers(
    inline: Option<&str>,
    file: Option<&str>,
) -> Result<Vec<Value>, ControlError> {
    if inline.is_some() && file.is_some() {
        return Err(ControlError::usage(
            "Pass exactly one of --mcp-servers or --mcp-servers-file.",
        ));
    }
    let (raw, flag_name) = if let Some(path) = file {
        let content = if path == "-" {
            if io::stdin().is_terminal() {
                return Err(ControlError::usage(
                    "--mcp-servers-file - needs piped stdin.",
                ));
            }
            let mut buf = String::new();
            io::stdin()
                .take((MAX_MCP_FILE_CHARS + 1) as u64)
                .read_to_string(&mut buf)
                .map_err(|_| ControlError::usage("Cannot read --mcp-servers-file from stdin."))?;
            buf
        } else {
            std::fs::read_to_string(path)
                .map_err(|_| ControlError::usage("Cannot read --mcp-servers-file."))?
        };
        if content.trim().is_empty() {
            return Err(ControlError::usage("--mcp-servers-file is empty."));
        }
        if content.contains('\0') {
            return Err(ControlError::usage(
                "--mcp-servers-file contains a NUL byte.",
            ));
        }
        if content.len() > MAX_MCP_FILE_CHARS {
            return Err(ControlError::usage(
                "--mcp-servers-file exceeds the size limit.",
            ));
        }
        (content, "--mcp-servers-file")
    } else if let Some(s) = inline {
        if s.is_empty() {
            return Ok(Vec::new());
        }
        (s.to_string(), "--mcp-servers")
    } else {
        return Ok(Vec::new());
    };

    let parsed: Value = serde_json::from_str(&raw)
        .map_err(|e| ControlError::usage(format!("{flag_name} is not valid JSON: {e}.")))?;
    let arr = parsed
        .as_array()
        .ok_or_else(|| ControlError::usage(format!("{flag_name} must be a JSON array.")))?;
    for entry in arr {
        let valid = entry
            .as_object()
            .and_then(|o| o.get("command"))
            .and_then(Value::as_str)
            .is_some_and(|c| !c.is_empty());
        if !valid {
            return Err(ControlError::usage(format!(
                "Each {flag_name} entry needs an object with a 'command' path."
            )));
        }
    }
    Ok(arr.clone())
}

fn path_writable(path: &Path) -> bool {
    let target = if path.exists() {
        path
    } else {
        match path.parent() {
            Some(p) => p,
            None => return false,
        }
    };
    let Ok(meta) = std::fs::metadata(target) else {
        return false;
    };
    !meta.permissions().readonly()
}

fn build_controller(root: Option<&str>, namespace: &str) -> LocalController {
    let resolved = root.map(expand_tilde);
    LocalController::new(resolved, Some(namespace))
}

fn validate_backend(raw: Option<&str>) -> Result<Option<String>, ControlError> {
    match raw {
        None => Ok(None),
        Some("tmux") => Ok(Some("tmux".to_string())),
        Some("acp") => Ok(Some("acp".to_string())),
        Some(other) => Err(ControlError::usage(format!(
            "Unknown --backend value {other:?}; expected 'tmux' or 'acp'."
        ))),
    }
}

fn build_controller_with_policy(
    root: Option<&str>,
    namespace: &str,
    auto_approve: bool,
    backend_override: Option<String>,
) -> LocalController {
    let mut ctrl = build_controller(root, namespace);
    ctrl.auto_approve = auto_approve;
    ctrl.backend_override = backend_override;
    ctrl
}

fn cmd_version() -> Value {
    json!({
        "package": PACKAGE_NAME,
        "version": VERSION,
        "implementation": "rust",
        "acp_baseline": seshctl_acp::ACP_SCHEMA_BASELINE,
    })
}

fn cmd_doctor(root: Option<&str>, namespace: &str) -> Value {
    let resolved_root = match root {
        Some(r) => expand_tilde(r),
        None => default_state_root().join(namespace),
    };
    let exists = resolved_root.exists();
    let writable = path_writable(&resolved_root);

    json!({
        "package": {
            "name": PACKAGE_NAME,
            "version": VERSION,
        },
        "implementation": "rust",
        "extras": {
            "acp": "installed",
            "history": if seshkit_core_linked() { "installed" } else { "missing" },
        },
        "engine": "available",
        "runtimes": describe_runtimes(),
        "inbound_acp": seshctl_core::describe_inbound_acp_specs(),
        "root": {
            "path": resolved_root.to_string_lossy(),
            "exists": exists,
            "writable": writable,
        },
    })
}

fn cmd_plan_create(runtime: &str, cwd: &str, model: Option<&str>) -> Result<Value, ControlError> {
    let resolved_cwd = validate_cwd(cwd)?;
    let plan = build_create_plan(
        runtime,
        Some(&resolved_cwd),
        &CreatePlanOptions {
            model,
            ..Default::default()
        },
    )?;
    Ok(json!({
        "dry_run": true,
        "status": "planned",
        "launch": plan.to_json(false),
    }))
}

fn cmd_plan_resume(
    runtime: &str,
    session_id: &str,
    path: &str,
    cwd: &str,
) -> Result<Value, ControlError> {
    let plan = build_resume_plan(
        runtime,
        &ResumeSessionMapping {
            id: Some(session_id),
            path: Some(path),
            cwd: Some(cwd),
        },
        &ResumePlanOptions::default(),
    )?;
    Ok(json!({
        "dry_run": true,
        "status": "planned",
        "launch": plan.to_json(false),
    }))
}

#[allow(clippy::too_many_arguments)]
fn cmd_session_create(
    root: Option<&str>,
    namespace: &str,
    runtime: Option<&str>,
    cwd: &str,
    model: Option<&str>,
    prompt: Option<&str>,
    prompt_file: Option<&str>,
    dry_run: bool,
    mcp_servers: Option<&str>,
    mcp_servers_file: Option<&str>,
    actor: &str,
    auto_approve: bool,
    backend: Option<&str>,
) -> Result<Value, ControlError> {
    let resolved_backend = validate_backend(backend)?;
    let resolved_actor = validate_key(actor, "--actor")?;
    let resolved_cwd = validate_cwd(cwd)?;
    guard_create_directory(&resolved_cwd)?;
    let servers = resolve_mcp_servers(mcp_servers, mcp_servers_file)?;
    let resolved_prompt = if prompt.is_some() || prompt_file.is_some() {
        Some(read_prompt(prompt, prompt_file)?)
    } else {
        None
    };

    if dry_run {
        if resolved_backend.as_deref() == Some("acp") {
            let rt = runtime.ok_or_else(|| {
                ControlError::usage("--backend acp requires an explicit --runtime.")
            })?;
            let argv = seshctl_core::acp_command_for_runtime(rt)?;
            seshctl_core::validate_acp_mcp_support(rt, &servers)?;
            return Ok(json!({
                "dry_run": true,
                "status": "planned",
                "backend": "acp",
                "session": {"id": null, "runtime": rt, "cwd": resolved_cwd, "model": model, "backend": "acp"},
                "launch": {"argv": argv, "cwd": resolved_cwd},
                "target": {"runtime": rt, "cwd": resolved_cwd},
                "next_commands": [],
            }));
        }
        if let Some(rt) = runtime {
            let plan = build_create_plan(
                rt,
                Some(&resolved_cwd),
                &CreatePlanOptions {
                    model,
                    auto_approve,
                    mcp_servers: &servers,
                    ..Default::default()
                },
            )?;
            let mut data = json!({
                "dry_run": true,
                "status": "planned",
                "session": {"id": null, "runtime": rt, "cwd": resolved_cwd, "model": model},
                "launch": plan.to_json(false),
                "target": {"runtime": rt, "cwd": resolved_cwd},
                "next_commands": [],
            });
            if let Some(ref p) = resolved_prompt {
                if let Some(obj) = data.as_object_mut() {
                    obj.insert("prompt_chars".into(), json!(p.chars().count()));
                }
            }
            return Ok(data);
        }
        let reg = default_registry();
        let candidates: Vec<Value> = reg
            .profiles()
            .iter()
            .map(|p| json!({"runtime": p.id, "available": is_available(p)}))
            .collect();
        return Ok(json!({
            "dry_run": true,
            "status": "planned",
            "session": {"id": null, "runtime": null, "cwd": resolved_cwd, "model": model},
            "candidates": candidates,
            "policy": {
                "attempts_per_runtime": DEFAULT_ATTEMPTS_PER_RUNTIME,
                "backoff_base": DEFAULT_BACKOFF_BASE,
                "backoff_cap": DEFAULT_BACKOFF_CAP,
                "confirm_window": DEFAULT_CONFIRM_WINDOW,
            },
            "prompt_chars": resolved_prompt.as_ref().map(|p| p.chars().count()),
            "next_commands": [],
            "note": "Omitting --runtime takes the best-effort path: candidates in registry order, per-runtime backoff retries, fallback on failure.",
        }));
    }

    let ctrl = build_controller_with_policy(root, namespace, auto_approve, resolved_backend);
    if let Some(rt) = runtime {
        let handle = ctrl.create(rt, &resolved_cwd, model, &servers, &resolved_actor)?;
        let mut data = json!({
            "dry_run": false,
            "status": "created",
            "session": handle,
            "next_commands": [
                format!("{PACKAGE_NAME} session list"),
                format!("{PACKAGE_NAME} run submit --session-id {} --prompt <brief>", handle.id),
            ],
        });
        if let Some(ref p) = resolved_prompt {
            let req_id = Uuid::new_v4().simple().to_string();
            let blocks = vec![json!({"type": "text", "text": p})];
            let run_id = ctrl.start_turn(&handle.id, &blocks, &req_id, "queue", &resolved_actor)?;
            if let Some(obj) = data.as_object_mut() {
                obj.insert(
                    "run".into(),
                    json!({"run_id": run_id, "request_id": req_id, "state": "accepted"}),
                );
                obj.insert(
                    "note".into(),
                    Value::String(
                        "state=accepted means the first turn was durably queued, not finished; observe it with run wait.".into(),
                    ),
                );
            }
        }
        return Ok(data);
    }

    let result = create_session_best_effort(
        &ctrl,
        &resolved_cwd,
        &BestEffortOptions {
            prompt: resolved_prompt.as_deref(),
            model,
            mcp_servers: &servers,
            actor: &resolved_actor,
            ..Default::default()
        },
    )?;
    let mut obj = result.to_json().as_object().cloned().unwrap_or_default();
    obj.insert("dry_run".into(), json!(false));
    obj.insert("status".into(), Value::String("created".into()));
    Ok(Value::Object(obj))
}

#[allow(clippy::too_many_arguments)]
fn cmd_session_resume(
    root: Option<&str>,
    namespace: &str,
    session_id: &str,
    cwd: Option<&str>,
    dry_run: bool,
    mcp_servers: Option<&str>,
    mcp_servers_file: Option<&str>,
    actor: &str,
    auto_approve: bool,
    backend: Option<&str>,
    runtime: Option<&str>,
) -> Result<Value, ControlError> {
    let resolved_backend = validate_backend(backend)?;
    let resolved_actor = validate_key(actor, "--actor")?;
    let sid = validate_key(session_id, "--session-id")?;
    let servers = resolve_mcp_servers(mcp_servers, mcp_servers_file)?;
    if dry_run {
        return Ok(json!({
            "dry_run": true,
            "status": "planned",
            "session": {"id": sid, "cwd": cwd, "backend": resolved_backend},
            "next_commands": [],
        }));
    }
    let ctrl =
        build_controller_with_policy(root, namespace, auto_approve, resolved_backend.clone());
    let handle = match ctrl.resume(&sid, cwd, &servers, &resolved_actor) {
        Ok(h) => h,
        Err(err)
            if err.code == "not_found"
                && resolved_backend.as_deref() == Some("acp")
                && runtime.is_some() =>
        {
            let rt = runtime.unwrap();
            let raw_cwd = cwd.ok_or_else(|| {
                ControlError::usage(
                    "Importing an existing native session via --backend acp requires --cwd.",
                )
            })?;
            let resolved_cwd = validate_cwd(raw_cwd)?;
            ctrl.import_acp_session(rt, &sid, &resolved_cwd, &servers, &resolved_actor)?
        }
        Err(err) => return Err(err),
    };
    Ok(json!({
        "dry_run": false,
        "status": "resumed",
        "session": handle,
        "next_commands": [
            format!("{PACKAGE_NAME} run submit --session-id {} --prompt <brief>", handle.id),
        ],
    }))
}

fn cmd_session_close(
    root: Option<&str>,
    namespace: &str,
    session_id: &str,
    actor: &str,
) -> Result<Value, ControlError> {
    let resolved_actor = validate_key(actor, "--actor")?;
    let sid = validate_key(session_id, "--session-id")?;
    let ctrl = build_controller(root, namespace);
    ctrl.close_session(&sid, &resolved_actor)?;
    Ok(json!({"status": "closed", "session_id": sid}))
}

fn cmd_session_list(
    root: Option<&str>,
    namespace: &str,
    cwd: Option<&str>,
    cursor: Option<&str>,
) -> Result<Value, ControlError> {
    let ctrl = build_controller(root, namespace);
    let page = ctrl.list_sessions(cwd, cursor)?;
    let sessions = page
        .get("sessions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let returned = sessions.len();
    let mut out = json!({
        "sessions": sessions,
        "returned": returned,
        "next_cursor": page.get("next_cursor").cloned().unwrap_or(Value::Null),
    });
    if returned == 0 && ctrl.storage_paths().inspect().legacy_runs_only {
        if let Some(obj) = out.as_object_mut() {
            obj.insert(
                "note".into(),
                Value::String(
                    "No sessions.sqlite3 found in this control root, though runs.sqlite3 exists; use 'seshctl run list' to inspect stored runs.".into(),
                ),
            );
        }
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn cmd_run_submit(
    root: Option<&str>,
    namespace: &str,
    session_id: &str,
    prompt: Option<&str>,
    prompt_file: Option<&str>,
    request_id: Option<&str>,
    on_busy: &str,
    dry_run: bool,
    actor: &str,
    auto_approve: bool,
) -> Result<Value, ControlError> {
    let resolved_actor = validate_key(actor, "--actor")?;
    let sid = validate_key(session_id, "--session-id")?;
    let text = read_prompt(prompt, prompt_file)?;
    let req_id = match request_id {
        Some(r) => validate_key(r, "--request-id")?,
        None => Uuid::new_v4().simple().to_string(),
    };
    if !matches!(on_busy, "queue" | "steer" | "reject") {
        return Err(ControlError::usage("Unknown --on-busy mode."));
    }
    let blocks = vec![json!({"type": "text", "text": text})];
    if dry_run {
        return Ok(json!({
            "dry_run": true,
            "status": "planned",
            "run": {
                "run_id": null,
                "session_id": sid,
                "request_id": req_id,
                "on_busy": on_busy,
                "blocks": blocks,
                "prompt_chars": text.chars().count(),
            },
            "next_commands": [],
        }));
    }
    let ctrl = build_controller_with_policy(root, namespace, auto_approve, None);
    let run_id = ctrl.start_turn(&sid, &blocks, &req_id, on_busy, &resolved_actor)?;
    Ok(json!({
        "dry_run": false,
        "status": "submitted",
        "run": {
            "run_id": run_id,
            "session_id": sid,
            "request_id": req_id,
            "on_busy": on_busy,
        },
        "next_commands": [
            format!("{PACKAGE_NAME} run wait --run-id {run_id} --timeout 120"),
        ],
    }))
}

fn cmd_run_wait(
    root: Option<&str>,
    namespace: &str,
    run_id: &str,
    timeout: f64,
) -> Result<Value, ControlError> {
    let rid = validate_key(run_id, "--run-id")?;
    let clamped = timeout.clamp(0.0, WAIT_MAX_TIMEOUT);
    let ctrl = build_controller(root, namespace);
    let result = ctrl.wait(&rid, Some(clamped))?;
    Ok(json!({
        "run": result,
        "note": "state=completed means the turn ended; review the work before treating the task as done.",
    }))
}

#[allow(clippy::too_many_arguments)]
fn cmd_run_events(
    root: Option<&str>,
    namespace: &str,
    run_id: &str,
    after: i64,
    limit: usize,
    follow: bool,
    timeout: f64,
    unbounded: bool,
) -> Result<Option<Value>, ControlError> {
    let rid = validate_key(run_id, "--run-id")?;
    let after = after.max(0);
    let limit = limit.clamp(1, 500);
    let ctrl = build_controller(root, namespace);
    if !follow {
        let page = ctrl.events(&rid, after, limit)?;
        return Ok(Some(json!({
            "run_id": rid,
            "events": page.get("events").cloned().unwrap_or_else(|| json!([])),
            "next_cursor": page.get("next_cursor").cloned().unwrap_or_else(|| json!(after)),
            "has_more": page.get("has_more").cloned().unwrap_or(json!(false)),
        })));
    }

    let deadline = if unbounded && timeout <= 0.0 {
        None
    } else {
        Some(Instant::now() + Duration::from_secs_f64(timeout.max(0.0)))
    };
    let budget = if unbounded { usize::MAX } else { limit.max(1) };

    let emit_line = |val: Value| {
        if let Ok(line) = serde_json::to_string(&val) {
            let _ = writeln!(io::stdout(), "{line}");
        }
    };

    emit_line(json!({"type": "start", "run_id": rid}));
    let mut cursor = after;
    let mut count = 0usize;
    let reason = loop {
        match ctrl.events(&rid, cursor, 50) {
            Ok(page) => {
                if let Some(arr) = page.get("events").and_then(Value::as_array) {
                    for ev in arr {
                        let mut rec = ev.as_object().cloned().unwrap_or_default();
                        rec.insert("type".into(), Value::String("record".into()));
                        rec.insert("run_id".into(), Value::String(rid.clone()));
                        if let Some(seq) = ev.get("seq").and_then(Value::as_i64) {
                            cursor = seq;
                        }
                        emit_line(Value::Object(rec));
                        count += 1;
                        if count >= budget {
                            break;
                        }
                    }
                }
            }
            Err(err) => {
                emit_line(
                    json!({"type": "end", "run_id": rid, "reason": "error", "error": err.to_payload()}),
                );
                return Err(err);
            }
        }
        if count >= budget {
            break "budget_exhausted";
        }
        if let Ok(store) = ctrl.run_store() {
            if let Ok(rec) = store.get(&rid, false) {
                if is_settled(rec.get("execution").and_then(Value::as_str)) {
                    break "settled";
                }
            }
        }
        if let Some(dl) = deadline {
            if Instant::now() >= dl {
                break "timeout";
            }
        }
        thread::sleep(Duration::from_millis(100));
    };

    emit_line(json!({
        "type": "end",
        "run_id": rid,
        "reason": reason,
        "note": "A timeout/budget end never cancels the run; read events again to continue.",
    }));
    Ok(None)
}

fn cmd_run_interrupt(
    root: Option<&str>,
    namespace: &str,
    run_id: &str,
    actor: &str,
) -> Result<Value, ControlError> {
    let resolved_actor = validate_key(actor, "--actor")?;
    let rid = validate_key(run_id, "--run-id")?;
    let ctrl = build_controller(root, namespace);
    ctrl.interrupt(&rid, &resolved_actor)?;
    Ok(json!({
        "status": "interrupt_requested",
        "run_id": rid,
        "note": "Interruption is confirmed by run wait/events settling to interrupted.",
        "next_commands": [
            format!("{PACKAGE_NAME} run wait --run-id {rid} --timeout 60"),
        ],
    }))
}

#[allow(clippy::too_many_arguments)]
fn cmd_run_list(
    root: Option<&str>,
    namespace: &str,
    session_id: Option<&str>,
    execution: Option<&str>,
    include_settled: bool,
    limit: usize,
    cursor: Option<&str>,
) -> Result<Value, ControlError> {
    if let Some(exec) = execution {
        if !matches!(
            exec,
            "queued" | "running" | "completed" | "failed" | "interrupted" | "unknown"
        ) {
            return Err(ControlError::usage(format!(
                "Unknown --execution value: {exec}."
            )));
        }
    }
    let limit = limit.clamp(1, 500);
    let offset = match cursor {
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| ControlError::usage(format!("Invalid --cursor value: {raw:?}.")))?,
        None => 0,
    };
    let ctrl = build_controller(root, namespace);
    let store = ctrl.run_store()?;
    let include_settled = include_settled || execution.is_some();
    let (runs, total) = store.list_runs(include_settled, session_id, execution, limit, offset)?;
    let returned = runs.len();
    let next_cursor = if offset + returned < total {
        Some((offset + returned).to_string())
    } else {
        None
    };
    Ok(json!({
        "runs": runs,
        "returned": returned,
        "total": total,
        "include_settled": include_settled,
        "next_cursor": next_cursor,
    }))
}

fn cmd_run_status(
    root: Option<&str>,
    namespace: &str,
    run_id: &str,
) -> Result<Value, ControlError> {
    let rid = validate_key(run_id, "--run-id")?;
    let ctrl = build_controller(root, namespace);
    let store = ctrl.run_store()?;
    let record = store.get(&rid, false)?;
    let settled = is_settled(record.get("execution").and_then(Value::as_str));
    Ok(json!({
        "run_id": rid,
        "settled": settled,
        "run": record,
    }))
}

fn cmd_run_result(
    root: Option<&str>,
    namespace: &str,
    run_id: &str,
) -> Result<Value, ControlError> {
    let rid = validate_key(run_id, "--run-id")?;
    let ctrl = build_controller(root, namespace);
    let store = ctrl.run_store()?;
    let record = store.get(&rid, false)?;
    let settled = is_settled(record.get("execution").and_then(Value::as_str));
    let result = LocalController::record_to_result(&rid, &record);
    Ok(json!({
        "run_id": rid,
        "settled": settled,
        "result": result,
    }))
}

fn is_acp_invocation(args: &[String]) -> bool {
    args.get(1).is_some_and(|arg| arg == "acp")
}

fn run() -> i32 {
    let raw_args: Vec<String> = env::args().collect();
    let cli = match Cli::try_parse_from(&raw_args) {
        Ok(cli) => cli,
        Err(err) => {
            if matches!(
                err.kind(),
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
            ) {
                let _ = err.print();
                return 0;
            }
            let _ = write!(io::stderr(), "{err}");
            if !is_acp_invocation(&raw_args) {
                let control_err = ControlError::usage(err.to_string().trim().to_string())
                    .with_hint(
                        "Run the describe command from next_commands for the exact flags and examples.",
                    )
                    .with_next_commands(vec![format!("{PACKAGE_NAME} describe --json")]);
                return emit_error(&control_err);
            }
            return EXIT_USAGE;
        }
    };

    match cli.command {
        Commands::Version { json } => emit_ok(cmd_version(), json),
        Commands::Describe { json, command } => match describe_commands(command.as_deref()) {
            Ok(data) => emit_ok(data, json),
            Err(err) => emit_error(&err),
        },
        Commands::Doctor {
            json,
            root,
            namespace,
        } => emit_ok(cmd_doctor(root.as_deref(), &namespace), json),
        Commands::Plan { command } => match command {
            PlanCommands::Create {
                json,
                runtime,
                cwd,
                model,
            } => match cmd_plan_create(&runtime, &cwd, model.as_deref()) {
                Ok(data) => emit_ok(data, json),
                Err(err) => emit_error(&err),
            },
            PlanCommands::Resume {
                json,
                runtime,
                session_id,
                path,
                cwd,
            } => match cmd_plan_resume(&runtime, &session_id, &path, &cwd) {
                Ok(data) => emit_ok(data, json),
                Err(err) => emit_error(&err),
            },
        },
        Commands::Session { command } => match command {
            SessionCommands::Create {
                json,
                root,
                namespace,
                runtime,
                cwd,
                model,
                prompt,
                prompt_file,
                dry_run,
                mcp_servers,
                mcp_servers_file,
                actor,
                auto_approve,
                backend,
            } => match cmd_session_create(
                root.as_deref(),
                &namespace,
                runtime.as_deref(),
                &cwd,
                model.as_deref(),
                prompt.as_deref(),
                prompt_file.as_deref(),
                dry_run,
                mcp_servers.as_deref(),
                mcp_servers_file.as_deref(),
                &actor,
                auto_approve,
                backend.as_deref(),
            ) {
                Ok(data) => emit_ok(data, json),
                Err(err) => emit_error(&err),
            },
            SessionCommands::Resume {
                json,
                root,
                namespace,
                session_id,
                cwd,
                dry_run,
                mcp_servers,
                mcp_servers_file,
                actor,
                auto_approve,
                backend,
                runtime,
            } => match cmd_session_resume(
                root.as_deref(),
                &namespace,
                &session_id,
                cwd.as_deref(),
                dry_run,
                mcp_servers.as_deref(),
                mcp_servers_file.as_deref(),
                &actor,
                auto_approve,
                backend.as_deref(),
                runtime.as_deref(),
            ) {
                Ok(data) => emit_ok(data, json),
                Err(err) => emit_error(&err),
            },
            SessionCommands::Close {
                json,
                root,
                namespace,
                session_id,
                actor,
            } => match cmd_session_close(root.as_deref(), &namespace, &session_id, &actor) {
                Ok(data) => emit_ok(data, json),
                Err(err) => emit_error(&err),
            },
            SessionCommands::List {
                json,
                root,
                namespace,
                cwd,
                cursor,
            } => match cmd_session_list(
                root.as_deref(),
                &namespace,
                cwd.as_deref(),
                cursor.as_deref(),
            ) {
                Ok(data) => emit_ok(data, json),
                Err(err) => emit_error(&err),
            },
        },
        Commands::Run { command } => match command {
            RunCommands::Submit {
                json,
                root,
                namespace,
                session_id,
                prompt,
                prompt_file,
                request_id,
                on_busy,
                dry_run,
                actor,
                auto_approve,
            } => match cmd_run_submit(
                root.as_deref(),
                &namespace,
                &session_id,
                prompt.as_deref(),
                prompt_file.as_deref(),
                request_id.as_deref(),
                &on_busy,
                dry_run,
                &actor,
                auto_approve,
            ) {
                Ok(data) => emit_ok(data, json),
                Err(err) => emit_error(&err),
            },
            RunCommands::Wait {
                json,
                root,
                namespace,
                run_id,
                timeout,
            } => match cmd_run_wait(root.as_deref(), &namespace, &run_id, timeout) {
                Ok(data) => emit_ok(data, json),
                Err(err) => emit_error(&err),
            },
            RunCommands::Events {
                json,
                root,
                namespace,
                run_id,
                after,
                limit,
                follow,
                timeout,
                unbounded,
            } => match cmd_run_events(
                root.as_deref(),
                &namespace,
                &run_id,
                after,
                limit,
                follow,
                timeout,
                unbounded,
            ) {
                Ok(Some(data)) => emit_ok(data, json),
                Ok(None) => 0,
                Err(err) => emit_error(&err),
            },
            RunCommands::Interrupt {
                json,
                root,
                namespace,
                run_id,
                actor,
            } => match cmd_run_interrupt(root.as_deref(), &namespace, &run_id, &actor) {
                Ok(data) => emit_ok(data, json),
                Err(err) => emit_error(&err),
            },
            RunCommands::List {
                json,
                root,
                namespace,
                session_id,
                execution,
                all,
                limit,
                cursor,
            } => match cmd_run_list(
                root.as_deref(),
                &namespace,
                session_id.as_deref(),
                execution.as_deref(),
                all,
                limit,
                cursor.as_deref(),
            ) {
                Ok(data) => emit_ok(data, json),
                Err(err) => emit_error(&err),
            },
            RunCommands::Status {
                json,
                root,
                namespace,
                run_id,
            } => match cmd_run_status(root.as_deref(), &namespace, &run_id) {
                Ok(data) => emit_ok(data, json),
                Err(err) => emit_error(&err),
            },
            RunCommands::Result {
                json,
                root,
                namespace,
                run_id,
            } => match cmd_run_result(root.as_deref(), &namespace, &run_id) {
                Ok(data) => emit_ok(data, json),
                Err(err) => emit_error(&err),
            },
        },
        Commands::Acp {
            runtime,
            root,
            namespace,
            actor,
        } => {
            let ctrl = build_controller(root.as_deref(), &namespace);
            if let Err(err) = seshctl_acp::require_stdio_mcp_baseline(&ctrl, &runtime) {
                let _ = writeln!(io::stderr(), "acp: {}", err.message);
                if let Some(ref hint) = err.hint {
                    let _ = writeln!(io::stderr(), "acp: hint: {hint}");
                }
                return err.cli_exit_code();
            }
            if let Err(err) = seshctl_acp::serve_stdio(&ctrl, &runtime, &actor) {
                let _ = writeln!(io::stderr(), "acp: {}", err.message);
                if let Some(ref hint) = err.hint {
                    let _ = writeln!(io::stderr(), "acp: hint: {hint}");
                }
                return err.cli_exit_code();
            }
            0
        }
        Commands::AcpWorker {
            root,
            namespace,
            run_id,
            actor,
        } => {
            let ctrl = build_controller(root.as_deref(), &namespace);
            match ctrl.execute_acp_run(&run_id, &actor) {
                Ok(()) => 0,
                Err(err) => {
                    let _ = writeln!(io::stderr(), "acp-worker: {}", err.message);
                    err.cli_exit_code()
                }
            }
        }
    }
}

fn main() -> ExitCode {
    ExitCode::from(run().clamp(0, 255) as u8)
}
