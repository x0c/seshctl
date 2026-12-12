//! Pure native launch/resume plans, MCP encoding, capability profiles, and
//! composer-region screen parsers for the six built-in runtimes.
//!
//! Mirrors Python `seshctl.runtime`: pure data only — building a
//! plan never launches a process, mutates storage or global config, or sends a
//! model request.

use std::collections::{BTreeMap, HashSet};
use std::env;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::errors::{ControlError, CODE_MODEL_UNSUPPORTED, EXIT_USAGE};
use crate::models::{RESOURCE_LINK_BLOCK, TEXT_BLOCK};

pub const BUILTIN_RUNTIME_IDS: &[&str] =
    &["claude", "codex", "opencode", "cursor", "pi", "antigravity"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpChannel {
    Unsupported,
    Env,
    Flag,
    Override,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpDescriptor {
    pub channel: McpChannel,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServer {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
}

impl LaunchPlan {
    /// JSON projection matching Python `LaunchPlan.to_dict(include_env=...)`.
    pub fn to_json(&self, include_env: bool) -> Value {
        let mut obj = Map::new();
        obj.insert("argv".into(), json!(display_argv(&self.argv)));
        obj.insert(
            "cwd".into(),
            self.cwd
                .as_ref()
                .map(|c| Value::String(c.clone()))
                .unwrap_or(Value::Null),
        );
        if include_env {
            obj.insert("env".into(), json!(self.env));
        } else {
            let keys: Vec<&String> = self.env.keys().collect();
            obj.insert("env_keys".into(), json!(keys));
        }
        Value::Object(obj)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeProfile {
    pub id: String,
    pub display_name: String,
    pub executable: String,
    pub executable_aliases: Vec<String>,
    pub interrupt_keys: Vec<String>,
    pub model_flag: Option<String>,
    pub session_id_flag: Option<String>,
    pub supports_mcp: bool,
    pub mcp_channel: McpChannel,
    pub mcp_target: String,
    pub auto_approve_args: Vec<String>,
    pub composer_parser: String,
    pub limitations: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeDescriptor {
    pub id: String,
    pub display_name: String,
    pub executable: String,
    pub executable_aliases: Vec<String>,
    pub available: bool,
    pub interrupt_keys: Vec<String>,
    pub model_selection: bool,
    pub model_flag: Option<String>,
    pub session_id_assignment: bool,
    pub mcp_configuration: bool,
    pub mcp: Option<McpDescriptor>,
    pub prompt_blocks: Vec<String>,
    pub auto_approve_args: Vec<String>,
    pub composer_parser: String,
    pub limitations: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct CreatePlanOptions<'a> {
    pub model: Option<&'a str>,
    pub native_id: Option<&'a str>,
    pub auto_approve: bool,
    pub mcp_servers: &'a [Value],
    pub extra_args: &'a [String],
}

#[derive(Debug, Clone, Default)]
pub struct ResumeSessionMapping<'a> {
    pub id: Option<&'a str>,
    pub path: Option<&'a str>,
    pub cwd: Option<&'a str>,
}

#[derive(Debug, Clone, Default)]
pub struct ResumePlanOptions<'a> {
    pub auto_approve: bool,
    pub mcp_servers: &'a [Value],
    pub extra_args: &'a [String],
}

/// Extra flags for a terminal owned by the automation controller, not user-facing launch plans.
pub fn owned_terminal_args(runtime: &str) -> Vec<String> {
    // Pi 1.5.2 and 1.9.1 both support regular mode. The Radius startup overlay
    // is fullscreen-only and can consume the first automated submit.
    if runtime == "pi" {
        vec!["--tui-mode".into(), "regular".into()]
    } else {
        Vec::new()
    }
}

pub fn builtin_profiles() -> Vec<RuntimeProfile> {
    vec![
        RuntimeProfile {
            id: "claude".into(),
            display_name: "Claude".into(),
            executable: "claude".into(),
            executable_aliases: vec![],
            interrupt_keys: vec!["Escape".into()],
            model_flag: Some("--model".into()),
            session_id_flag: Some("--session-id".into()),
            supports_mcp: true,
            mcp_channel: McpChannel::Flag,
            mcp_target: "--mcp-config".into(),
            auto_approve_args: vec!["--dangerously-skip-permissions".into()],
            composer_parser: "between_rules".into(),
            limitations: vec![
                "First launch in an untrusted directory shows Claude's workspace-trust dialog (default 'No, exit'); the library refuses to inject through it, so a fresh directory needs a one-time trust confirmation (host hook or human) before the first submission. Claude itself remembers the choice; the headless -p mode skips the dialog.".into(),
                "Auto-approval is omitted when running as uid 0 outside a sandbox; the runtime itself rejects the flag there.".into(),
                "MCP travels on argv as a --mcp-config document plus --strict-mcp-config; server env values travel only as ${NAME} references resolved from the private process env, never as inline secrets. Flags are process-level (shared with hosted argv); live delivery proven headless via -p, interactive TUI delivery pending host run.".into(),
            ],
        },
        RuntimeProfile {
            id: "codex".into(),
            display_name: "Codex".into(),
            executable: "codex".into(),
            executable_aliases: vec![],
            interrupt_keys: vec!["Escape".into()],
            model_flag: Some("--model".into()),
            session_id_flag: None,
            supports_mcp: true,
            mcp_channel: McpChannel::Override,
            mcp_target: "mcp_servers".into(),
            auto_approve_args: vec!["--dangerously-bypass-approvals-and-sandbox".into()],
            composer_parser: "codex_chevron".into(),
            limitations: vec![
                "MCP travels on argv (-c mcp_servers.<name>.* overrides); server env values travel only in the private process env and are forwarded by name via env_vars, never as inline secrets. Overrides are per-invocation (shared with hosted argv); live delivery proven headless via exec, interactive TUI delivery pending host run.".into(),
            ],
        },
        RuntimeProfile {
            id: "opencode".into(),
            display_name: "OpenCode".into(),
            executable: "opencode".into(),
            executable_aliases: vec![],
            interrupt_keys: vec!["Escape".into(), "Escape".into()],
            model_flag: Some("--model".into()),
            session_id_flag: None,
            supports_mcp: true,
            mcp_channel: McpChannel::Env,
            mcp_target: "OPENCODE_CONFIG_CONTENT".into(),
            auto_approve_args: vec!["--auto".into()],
            composer_parser: "opencode_bars".into(),
            limitations: vec![
                "Per-launch model selection passes the opencode 1.19.5 root-command -m/--model (provider/model format). The hosted root command accepts the flag and the selected model shows in the TUI model selector; an actual model turn (which spends quota) was not run, so turn-level effect stays unverified. Model requests are never silently remapped to another model.".into(),
                "MCP travels in the private process env (OPENCODE_CONFIG_CONTENT). Offline on opencode 1.19.5: debug config resolves the document and mcp list attempts its servers with no extra flag; the pre-1.19 --standalone private-server flag no longer exists and is never passed. Live model-backed delivery has not been re-verified on 1.19.5, and no persistent config is ever written.".into(),
            ],
        },
        RuntimeProfile {
            id: "cursor".into(),
            display_name: "Cursor".into(),
            executable: "agent".into(),
            executable_aliases: vec!["cursor-agent".into()],
            interrupt_keys: vec!["C-c".into()],
            model_flag: Some("--model".into()),
            session_id_flag: None,
            supports_mcp: false,
            mcp_channel: McpChannel::Unsupported,
            mcp_target: String::new(),
            auto_approve_args: vec!["--force".into(), "--trust".into()],
            composer_parser: "cursor_arrow".into(),
            limitations: vec![
                "MCP servers come only from persistent .cursor/mcp.json files; per-launch MCP configuration is unsupported and refused.".into(),
            ],
        },
        RuntimeProfile {
            id: "pi".into(),
            display_name: "Pi".into(),
            executable: "pi".into(),
            executable_aliases: vec![],
            interrupt_keys: vec!["Escape".into()],
            model_flag: Some("--model".into()),
            session_id_flag: None,
            supports_mcp: false,
            mcp_channel: McpChannel::Unsupported,
            mcp_target: String::new(),
            auto_approve_args: vec!["--approve".into()],
            composer_parser: "between_rules".into(),
            limitations: vec![
                "Resume addresses the native history path, not the short session id.".into(),
                "MCP servers come only from persistent mcp.json files; per-launch MCP configuration is unsupported and refused.".into(),
            ],
        },
        RuntimeProfile {
            id: "antigravity".into(),
            display_name: "Antigravity".into(),
            executable: "agy".into(),
            executable_aliases: vec![],
            interrupt_keys: vec!["Escape".into()],
            model_flag: Some("--model".into()),
            session_id_flag: None,
            supports_mcp: false,
            mcp_channel: McpChannel::Unsupported,
            mcp_target: String::new(),
            auto_approve_args: vec!["--dangerously-skip-permissions".into()],
            composer_parser: "antigravity".into(),
            limitations: vec![
                "MCP servers come only from persistent mcp_config.json files; --settings rejects mcpServers, so per-launch MCP configuration is unsupported and refused.".into(),
                "Untrusted workspaces show a confirmation prompt on first launch; trust the workspace before automated pane input.".into(),
            ],
        },
    ]
}

#[derive(Debug, Clone)]
pub struct RuntimeRegistry {
    profiles: Vec<RuntimeProfile>,
}

impl RuntimeRegistry {
    pub fn new(profiles: Vec<RuntimeProfile>) -> Self {
        Self { profiles }
    }

    pub fn get(&self, runtime_id: &str) -> Result<&RuntimeProfile, ControlError> {
        self.profiles
            .iter()
            .find(|p| p.id == runtime_id)
            .ok_or_else(|| {
                let mut supported: Vec<&str> =
                    self.profiles.iter().map(|p| p.id.as_str()).collect();
                supported.sort_unstable();
                ControlError::unsupported(format!("Unsupported runtime: {runtime_id}"))
                    .with_hint(format!("Supported runtimes: {}", supported.join(", ")))
            })
    }

    pub fn resolve(&self, token: &str) -> Option<&str> {
        if let Some(p) = self.profiles.iter().find(|p| p.id == token) {
            return Some(p.id.as_str());
        }
        self.profiles
            .iter()
            .find(|p| p.executable == token || p.executable_aliases.iter().any(|a| a == token))
            .map(|p| p.id.as_str())
    }

    pub fn ids(&self) -> Vec<&str> {
        self.profiles.iter().map(|p| p.id.as_str()).collect()
    }

    pub fn profiles(&self) -> &[RuntimeProfile] {
        &self.profiles
    }
}

pub fn default_registry() -> RuntimeRegistry {
    RuntimeRegistry::new(builtin_profiles())
}

fn toml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        let code = ch as u32;
        if ch == '"' {
            out.push_str("\\\"");
        } else if ch == '\\' {
            out.push_str("\\\\");
        } else if code < 0x20 || code == 0x7F {
            out.push_str(&format!("\\u{code:04X}"));
        } else {
            out.push(ch);
        }
    }
    out.push('"');
    out
}

fn claude_env_lookup(server_name: &str, key: &str) -> String {
    format!(
        "SESHCTL_MCP_{}_{}",
        server_name.to_uppercase().replace('-', "_"),
        key
    )
}

fn claude_mcp_parts(servers: &[McpServer]) -> (Vec<String>, BTreeMap<String, String>) {
    let mut mcp_servers = Map::new();
    let mut private_env = BTreeMap::new();
    for server in servers {
        let mut entry = Map::new();
        entry.insert("command".into(), Value::String(server.command.clone()));
        entry.insert("args".into(), json!(server.args));
        if !server.env.is_empty() {
            let mut env_refs = Map::new();
            for (k, v) in &server.env {
                let lookup = claude_env_lookup(&server.name, k);
                env_refs.insert(k.clone(), Value::String(format!("${{{lookup}}}")));
                private_env.insert(lookup, v.clone());
            }
            entry.insert("env".into(), Value::Object(env_refs));
        }
        mcp_servers.insert(server.name.clone(), Value::Object(entry));
    }
    let doc = json!({ "mcpServers": mcp_servers });
    (vec!["--mcp-config".into(), doc.to_string()], private_env)
}

fn codex_mcp_parts(
    servers: &[McpServer],
) -> Result<(Vec<String>, BTreeMap<String, String>), ControlError> {
    let mut argv = Vec::new();
    let mut private_env = BTreeMap::new();
    let mut forwarded: BTreeMap<String, String> = BTreeMap::new();
    for server in servers {
        let base = format!("mcp_servers.{}", server.name);
        argv.push("-c".into());
        argv.push(format!("{base}.command={}", toml_string(&server.command)));
        let args_toml: Vec<String> = server.args.iter().map(|a| toml_string(a)).collect();
        argv.push("-c".into());
        argv.push(format!("{base}.args=[{}]", args_toml.join(", ")));
        if !server.env.is_empty() {
            let names: Vec<String> = server.env.keys().map(|n| toml_string(n)).collect();
            argv.push("-c".into());
            argv.push(format!("{base}.env_vars=[{}]", names.join(", ")));
            for (key, value) in &server.env {
                if let Some(prev) = forwarded.get(key) {
                    if prev != value {
                        return Err(ControlError::usage(format!(
                            "MCP env key {key:?} carries different values in two servers; process-env forwarding cannot deliver both under one name."
                        )));
                    }
                }
                forwarded.insert(key.clone(), value.clone());
                private_env.insert(key.clone(), value.clone());
            }
        }
    }
    Ok((argv, private_env))
}

fn opencode_mcp_document(servers: &[McpServer]) -> String {
    let mut map = Map::new();
    for server in servers {
        let mut command = vec![server.command.clone()];
        command.extend(server.args.iter().cloned());
        let mut entry = Map::new();
        entry.insert("type".into(), Value::String("local".into()));
        entry.insert("command".into(), json!(command));
        entry.insert("enabled".into(), Value::Bool(true));
        if !server.env.is_empty() {
            entry.insert("environment".into(), json!(server.env));
        }
        map.insert(server.name.clone(), Value::Object(entry));
    }
    json!({ "mcp": { "servers": map } }).to_string()
}

fn is_valid_mcp_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn is_valid_mcp_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub fn validate_mcp_servers(servers: &[Value]) -> Result<Vec<McpServer>, ControlError> {
    let mut normalized = Vec::with_capacity(servers.len());
    let mut seen = HashSet::new();

    for entry in servers {
        let obj = entry.as_object().ok_or_else(|| {
            ControlError::usage("Each MCP server must be a mapping with name/command fields.")
        })?;
        let mut unknown: Vec<&str> = obj
            .keys()
            .map(String::as_str)
            .filter(|k| !matches!(*k, "name" | "command" | "args" | "env" | "type"))
            .collect();
        if !unknown.is_empty() {
            unknown.sort_unstable();
            return Err(ControlError::usage(format!(
                "Unsupported MCP server fields: {:?}. Only name/command/args/env plus type 'stdio' are accepted; ACP mcpServers entries are a different schema and are not auto-converted.",
                unknown
            )));
        }
        if let Some(kind) = obj.get("type") {
            if kind.as_str() != Some("stdio") {
                return Err(ControlError::unsupported(format!(
                    "Only stdio MCP servers are supported per-session; server {:?} needs a remote transport.",
                    obj.get("name")
                ))
                .with_hint(
                    "Omit remote servers or serve them through a local stdio bridge.",
                ));
            }
        }
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .filter(|n| is_valid_mcp_name(n))
            .ok_or_else(|| {
                ControlError::usage("Each MCP server needs a name of [A-Za-z0-9_-] characters.")
            })?;
        if !seen.insert(name.to_string()) {
            return Err(ControlError::usage(format!(
                "Duplicate MCP server name: {name:?}."
            )));
        }
        let command = obj
            .get("command")
            .and_then(Value::as_str)
            .filter(|c| !c.is_empty() && !c.contains('\0'))
            .ok_or_else(|| {
                ControlError::usage(format!(
                    "MCP server {name:?} needs a nonempty command string."
                ))
            })?;
        if command.chars().any(|c| (c as u32) < 32) {
            return Err(ControlError::usage(format!(
                "MCP server {name:?} command contains control characters."
            )));
        }
        if !Path::new(command).is_absolute() {
            return Err(ControlError::usage(format!(
                "MCP server {name:?} command must be an absolute path: {command:?}."
            ))
            .with_hint(
                "Resolve the executable before submitting; PATH lookup is not per-session.",
            ));
        }
        let mut args = Vec::new();
        if let Some(raw_args) = obj.get("args") {
            let arr = raw_args.as_array().ok_or_else(|| {
                ControlError::usage(format!(
                    "MCP server {name:?} args must be a list of strings."
                ))
            })?;
            for item in arr {
                let s = item.as_str().filter(|s| !s.contains('\0')).ok_or_else(|| {
                    ControlError::usage(format!(
                        "MCP server {name:?} args must be a list of strings."
                    ))
                })?;
                args.push(s.to_string());
            }
        }
        let mut env_map = BTreeMap::new();
        if let Some(raw_env) = obj.get("env") {
            let map = raw_env.as_object().ok_or_else(|| {
                ControlError::usage(format!(
                    "MCP server {name:?} env must be a string-to-string mapping."
                ))
            })?;
            for (k, v) in map {
                let val = v.as_str().ok_or_else(|| {
                    ControlError::usage(format!(
                        "MCP server {name:?} env must be a string-to-string mapping."
                    ))
                })?;
                if k.contains('\0') || val.contains('\0') {
                    return Err(ControlError::usage(format!(
                        "MCP server {name:?} env must be a string-to-string mapping."
                    )));
                }
                if !is_valid_mcp_env_key(k) {
                    return Err(ControlError::usage(format!(
                        "MCP server {name:?} env key {k:?} is not a plain process-env identifier [A-Za-z_][A-Za-z0-9_]*; launch-only forwarding cannot represent it."
                    )));
                }
                env_map.insert(k.clone(), val.to_string());
            }
        }
        normalized.push(McpServer {
            name: name.to_string(),
            command: command.to_string(),
            args,
            env: env_map,
        });
    }
    Ok(normalized)
}

pub fn display_argv(argv: &[String]) -> Vec<String> {
    let mut shown = Vec::with_capacity(argv.len());
    let mut i = 0;
    while i < argv.len() {
        let token = &argv[i];
        shown.push(token.clone());
        if token == "--mcp-config" && i + 1 < argv.len() {
            match serde_json::from_str::<Value>(&argv[i + 1]) {
                Ok(mut doc) => {
                    if let Some(servers) = doc.get_mut("mcpServers").and_then(Value::as_object_mut)
                    {
                        for entry in servers.values_mut() {
                            if let Some(env_obj) =
                                entry.get_mut("env").and_then(Value::as_object_mut)
                            {
                                for v in env_obj.values_mut() {
                                    *v = Value::String("***".into());
                                }
                            }
                        }
                    }
                    shown.push(doc.to_string());
                }
                Err(_) => shown.push("<unparseable-mcp-document>".into()),
            }
            i += 2;
            continue;
        }
        if token == "-c" && i + 1 < argv.len() && argv[i + 1].contains(".env=") {
            shown.push("<redacted-mcp-env>".into());
            i += 2;
            continue;
        }
        i += 1;
    }
    shown
}

fn mcp_parts(
    profile: &RuntimeProfile,
    mcp_servers: &[Value],
) -> Result<(Vec<String>, BTreeMap<String, String>), ControlError> {
    let servers = validate_mcp_servers(mcp_servers)?;
    if servers.is_empty() {
        return Ok((Vec::new(), BTreeMap::new()));
    }
    if !profile.supports_mcp || profile.mcp_channel == McpChannel::Unsupported {
        return Err(ControlError::unsupported(format!(
            "Runtime {:?} has no verified per-session MCP configuration path; refusing to launch rather than dropping the servers silently.",
            profile.id
        ))
        .with_hint(
            "Omit mcp_servers to inherit the runtime's own configuration. Cursor, Pi, and Antigravity only read persistent config files, which this library never writes.",
        ));
    }
    match profile.mcp_channel {
        McpChannel::Env => {
            if profile.mcp_target.is_empty() {
                return Err(ControlError::usage(format!(
                    "Runtime profile {:?} declares env-channel MCP support without mcp_target; there is no private channel for the configuration.",
                    profile.id
                )));
            }
            let mut env = BTreeMap::new();
            env.insert(profile.mcp_target.clone(), opencode_mcp_document(&servers));
            Ok((Vec::new(), env))
        }
        McpChannel::Flag => {
            if profile.mcp_target == "--mcp-config" {
                Ok(claude_mcp_parts(&servers))
            } else {
                Err(ControlError::usage(format!(
                    "Runtime profile {:?} declares flag-channel MCP support without a verified encoder.",
                    profile.id
                )))
            }
        }
        McpChannel::Override => {
            if profile.mcp_target == "mcp_servers" {
                codex_mcp_parts(&servers)
            } else {
                Err(ControlError::usage(format!(
                    "Runtime profile {:?} uses an unverified config-override prefix {:?}; only the verified 'mcp_servers' shape is supported.",
                    profile.id, profile.mcp_target
                )))
            }
        }
        McpChannel::Unsupported => unreachable!(),
    }
}

fn validate_model<'a>(
    profile: &RuntimeProfile,
    model: Option<&'a str>,
) -> Result<Option<&'a str>, ControlError> {
    let Some(m) = model else {
        return Ok(None);
    };
    if m.is_empty() || m.starts_with('-') || m.chars().any(|c| (c as u32) < 32) {
        return Err(ControlError::usage(
            "Model must be a nonempty identifier without control characters or a leading dash.",
        ));
    }
    if profile.model_flag.is_none() {
        return Err(ControlError::new(
            CODE_MODEL_UNSUPPORTED,
            format!("{} does not support an explicit launch model", profile.id),
            EXIT_USAGE,
        )
        .with_hint("Omit model to inherit the runtime's own default, or pick another runtime."));
    }
    Ok(Some(m))
}

fn claude_auto_approve_args() -> Vec<String> {
    #[cfg(unix)]
    {
        // Claude refuses --dangerously-skip-permissions as uid 0 outside a sandbox.
        // We check EUID via std::fs::metadata("/proc/self") or env without unsafe libc.
        if env::var("USER").as_deref() == Ok("root")
            && env::var("IS_SANDBOX").is_err()
            && env::var("CLAUDE_CODE_BUBBLEWRAP").is_err()
        {
            return Vec::new();
        }
    }
    vec!["--dangerously-skip-permissions".into()]
}

fn approve_args(profile: &RuntimeProfile, auto_approve: bool) -> Vec<String> {
    if !auto_approve {
        return Vec::new();
    }
    if profile.id == "claude" {
        return claude_auto_approve_args();
    }
    profile.auto_approve_args.clone()
}

fn require_absolute_cwd(cwd: Option<&str>) -> Result<Option<String>, ControlError> {
    let Some(raw) = cwd else {
        return Ok(None);
    };
    if !Path::new(raw).is_absolute() {
        return Err(ControlError::usage(
            "--cwd must be an absolute project path.",
        ));
    }
    Ok(Some(raw.to_string()))
}

pub fn build_create_plan(
    runtime_id: &str,
    cwd: Option<&str>,
    options: &CreatePlanOptions<'_>,
) -> Result<LaunchPlan, ControlError> {
    let registry = default_registry();
    let profile = registry.get(runtime_id)?;
    let (mcp_argv, mcp_env) = mcp_parts(profile, options.mcp_servers)?;
    let wanted_model = validate_model(profile, options.model)?;

    if let Some(native_id) = options.native_id {
        if profile.session_id_flag.is_none() {
            return Err(ControlError::unsupported(format!(
                "Runtime {:?} has no verified flag to preassign a native session id.",
                profile.id
            ))
            .with_hint("Omit native_id, or pass host identity preparation through extra_args."));
        }
        if native_id.is_empty() {
            return Err(ControlError::usage("native_id must be a nonempty string."));
        }
    }

    let mut argv = vec![profile.executable.clone()];
    argv.extend(approve_args(profile, options.auto_approve));
    argv.extend(options.extra_args.iter().cloned());

    if let (Some(native_id), Some(flag)) = (options.native_id, profile.session_id_flag.as_deref()) {
        argv.push(flag.into());
        argv.push(native_id.into());
    }
    if let (Some(model), Some(flag)) = (wanted_model, profile.model_flag.as_deref()) {
        argv.push(flag.into());
        argv.push(model.into());
    }
    if profile.id == "claude" && !mcp_argv.is_empty() {
        argv.extend(mcp_argv);
        argv.push("--strict-mcp-config".into());
    } else {
        argv.extend(mcp_argv);
    }

    Ok(LaunchPlan {
        argv,
        cwd: require_absolute_cwd(cwd)?,
        env: mcp_env,
    })
}

fn require_nonempty<'a>(
    value: Option<&'a str>,
    what: &str,
    hint: Option<&str>,
) -> Result<&'a str, ControlError> {
    match value {
        Some(v) if !v.is_empty() => Ok(v),
        _ => {
            let mut err = ControlError::usage(what);
            if let Some(h) = hint {
                err = err.with_hint(h);
            }
            Err(err)
        }
    }
}

pub fn build_resume_plan(
    runtime_id: &str,
    session: &ResumeSessionMapping<'_>,
    options: &ResumePlanOptions<'_>,
) -> Result<LaunchPlan, ControlError> {
    let registry = default_registry();
    let profile = registry.get(runtime_id)?;
    let (mcp_argv, mcp_env) = mcp_parts(profile, options.mcp_servers)?;

    let approve = approve_args(profile, options.auto_approve);
    let mut argv = vec![profile.executable.clone()];
    match profile.id.as_str() {
        "claude" => {
            let native_id = require_nonempty(
                session.id,
                "Resume needs the exact native session id; refusing to start a blank replacement.",
                Some("Copy the full id from search or show output; prefixes are not accepted."),
            )?;
            argv.extend(approve);
            argv.extend(options.extra_args.iter().cloned());
            argv.push("--resume".into());
            argv.push(native_id.into());
        }
        "codex" => {
            let native_id = require_nonempty(
                session.id,
                "Resume needs the exact native session id; refusing to start a blank replacement.",
                None,
            )?;
            argv.push("resume".into());
            argv.extend(approve);
            argv.extend(options.extra_args.iter().cloned());
            argv.push(native_id.into());
        }
        "opencode" => {
            let native_id = require_nonempty(
                session.id,
                "Resume needs the exact native session id; refusing to start a blank replacement.",
                None,
            )?;
            argv.extend(approve);
            argv.extend(options.extra_args.iter().cloned());
            argv.push("-s".into());
            argv.push(native_id.into());
        }
        "cursor" => {
            let native_id = require_nonempty(
                session.id,
                "Resume needs the exact native session id; refusing to start a blank replacement.",
                None,
            )?;
            argv.extend(approve);
            argv.extend(options.extra_args.iter().cloned());
            argv.push("--resume".into());
            argv.push(native_id.into());
        }
        "pi" => {
            let path = require_nonempty(
                session.path,
                "Resume needs the exact native history path for pi; refusing to start a blank replacement.",
                Some("Copy the full path from search or show output."),
            )?;
            argv.extend(approve);
            argv.extend(options.extra_args.iter().cloned());
            argv.push("--session".into());
            argv.push(path.into());
        }
        "antigravity" => {
            let native_id = require_nonempty(
                session.id,
                "Resume needs the exact native conversation id for antigravity; refusing to start a blank replacement.",
                None,
            )?;
            argv.extend(approve);
            argv.extend(options.extra_args.iter().cloned());
            argv.push("--conversation".into());
            argv.push(native_id.into());
        }
        _ => {
            let native_id = require_nonempty(
                session.id,
                "Resume needs the exact native session id; refusing to start a blank replacement.",
                None,
            )?;
            argv.extend(approve);
            argv.extend(options.extra_args.iter().cloned());
            argv.push("--resume".into());
            argv.push(native_id.into());
        }
    }

    if profile.id == "claude" && !mcp_argv.is_empty() {
        argv.extend(mcp_argv);
        argv.push("--strict-mcp-config".into());
    } else {
        argv.extend(mcp_argv);
    }

    Ok(LaunchPlan {
        argv,
        cwd: require_absolute_cwd(session.cwd)?,
        env: mcp_env,
    })
}

/// Pure interactive launch with an initial prompt and optional readable directory.
pub fn build_initial_prompt_plan(
    runtime: &str,
    cwd: Option<&str>,
    prompt: &str,
    additional_dir: Option<&str>,
    auto_approve: bool,
) -> Result<LaunchPlan, ControlError> {
    let mut plan = build_create_plan(
        runtime,
        cwd,
        &CreatePlanOptions {
            auto_approve,
            ..Default::default()
        },
    )?;
    if let Some(dir) = additional_dir.filter(|dir| !dir.is_empty()) {
        if runtime == "claude" {
            plan.argv.splice(1..1, ["--add-dir".into(), dir.into()]);
        } else if matches!(runtime, "codex" | "cursor") {
            plan.argv.extend(["--add-dir".into(), dir.into()]);
        }
    }
    match runtime {
        "opencode" => plan.argv.push("--prompt".into()),
        "antigravity" => plan.argv.push("-i".into()),
        _ => {}
    }
    plan.argv.push(prompt.into());
    Ok(plan)
}

/// Plan a native fork. The host owns source selection, feature probing, and any disk-copy fallback.
pub fn build_fork_plan(
    runtime: &str,
    source: &ResumeSessionMapping<'_>,
    auto_approve: bool,
) -> Result<LaunchPlan, ControlError> {
    if !matches!(runtime, "claude" | "codex" | "opencode" | "pi") {
        return Err(ControlError::unsupported(format!(
            "Native session fork is not supported for {runtime}."
        )));
    }
    let mut plan = build_resume_plan(
        runtime,
        source,
        &ResumePlanOptions {
            auto_approve,
            ..Default::default()
        },
    )?;
    match runtime {
        "claude" => plan.argv.push("--fork-session".into()),
        "codex" => plan.argv[1] = "fork".into(),
        "opencode" => plan.argv.push("--fork".into()),
        "pi" => {
            let index = plan.argv.len() - 2;
            plan.argv[index] = "--fork".into();
        }
        _ => unreachable!(),
    }
    Ok(plan)
}

/// Pure external continuation command. It does not validate or open the source.
pub fn build_headless_continuation_plan(
    runtime: &str,
    source: &ResumeSessionMapping<'_>,
    prompt: &str,
    auto_approve: bool,
) -> Result<LaunchPlan, ControlError> {
    let mut plan = build_resume_plan(
        runtime,
        source,
        &ResumePlanOptions {
            auto_approve,
            ..Default::default()
        },
    )?;
    match runtime {
        "claude" => plan.argv.extend(["--print".into(), prompt.into()]),
        "cursor" => {
            // Headless printing inherits the workspace trust policy. Only the
            // automation approval setting belongs on this route.
            if plan.argv.get(2).is_some_and(|arg| arg == "--trust") {
                plan.argv.remove(2);
            }
            plan.argv.extend(["--print".into(), prompt.into()]);
        }
        "codex" => {
            plan.argv.insert(1, "exec".into());
            plan.argv.push(prompt.into());
        }
        "opencode" => {
            plan.argv.insert(1, "run".into());
            plan.argv.push(prompt.into());
        }
        "pi" => plan.argv.extend(["-p".into(), prompt.into()]),
        "antigravity" => {
            let n = plan.argv.len();
            plan.argv.splice(n - 2..n - 2, ["-p".into(), prompt.into()]);
            plan.argv.extend(["--output-format".into(), "json".into()]);
        }
        _ => {
            return Err(ControlError::unsupported(format!(
                "Headless continuation is not supported for {runtime}."
            )))
        }
    }
    Ok(plan)
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn which_on_path(binary: &str) -> bool {
    let path_var = match env::var_os("PATH") {
        Some(v) => v,
        None => return false,
    };
    env::split_paths(&path_var).any(|dir| is_executable_file(&dir.join(binary)))
}

/// Whether the runtime executable (or one of its aliases) resolves on `PATH`.
pub fn is_available(profile: &RuntimeProfile) -> bool {
    std::iter::once(profile.executable.as_str())
        .chain(profile.executable_aliases.iter().map(String::as_str))
        .any(which_on_path)
}

pub fn check_executable(plan: &LaunchPlan) -> Result<String, ControlError> {
    let Some(executable) = plan.argv.first() else {
        return Err(ControlError::usage("A launch plan needs a nonempty argv."));
    };
    if !which_on_path(executable) {
        return Err(ControlError::unavailable(format!(
            "Runtime executable is not installed: {executable}"
        )));
    }
    Ok(executable.clone())
}

pub fn describe_runtime(profile: &RuntimeProfile) -> RuntimeDescriptor {
    let mcp = if profile.supports_mcp && profile.mcp_channel != McpChannel::Unsupported {
        Some(McpDescriptor {
            channel: profile.mcp_channel,
            target: profile.mcp_target.clone(),
        })
    } else {
        None
    };
    RuntimeDescriptor {
        id: profile.id.clone(),
        display_name: profile.display_name.clone(),
        executable: profile.executable.clone(),
        executable_aliases: profile.executable_aliases.clone(),
        available: is_available(profile),
        interrupt_keys: profile.interrupt_keys.clone(),
        model_selection: profile.model_flag.is_some(),
        model_flag: profile.model_flag.clone(),
        session_id_assignment: profile.session_id_flag.is_some(),
        mcp_configuration: profile.supports_mcp,
        mcp,
        prompt_blocks: vec![TEXT_BLOCK.to_string(), RESOURCE_LINK_BLOCK.to_string()],
        auto_approve_args: profile.auto_approve_args.clone(),
        composer_parser: profile.composer_parser.clone(),
        limitations: profile.limitations.clone(),
    }
}

pub fn describe_runtimes() -> Vec<RuntimeDescriptor> {
    builtin_profiles().iter().map(describe_runtime).collect()
}

// -- composer / readiness screen rules ----------------------------------------

fn is_full_width_rule(line: &str) -> bool {
    let stripped = line.trim();
    let char_count = stripped.chars().count();
    let rule_count = stripped.chars().filter(|&c| c == '─').count();
    char_count >= 20 && (rule_count as f64) >= 0.9 * (char_count as f64)
}

fn composer_between_rules(screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen.lines().collect();
    let rules: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| is_full_width_rule(line).then_some(i))
        .collect();
    if rules.len() < 2 {
        return None;
    }
    let start = rules[rules.len() - 2] + 1;
    let end = rules[rules.len() - 1];
    Some(lines[start..end].join("\n"))
}

fn composer_codex(screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen.lines().collect();
    let start = lines
        .iter()
        .rposition(|line| line.trim_start().starts_with('›'))?;
    let mut body: Vec<&str> = lines[start..].to_vec();
    while body.last().is_some_and(|l| l.trim().is_empty()) {
        body.pop();
    }
    if let Some(last_blank) = body.iter().rposition(|l| l.trim().is_empty()) {
        Some(body[..last_blank].join("\n"))
    } else {
        Some(body.join("\n"))
    }
}

fn composer_opencode(screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen.lines().collect();
    let end = lines
        .iter()
        .rposition(|line| line.trim_start().starts_with('┃'))?;
    let mut start = end;
    while start > 0 && lines[start - 1].trim_start().starts_with('┃') {
        start -= 1;
    }
    Some(lines[start..=end].join("\n"))
}

fn composer_cursor(screen: &str) -> Option<String> {
    let idx = screen.rfind('→').or_else(|| screen.rfind("->"))?;
    let tail = &screen[idx..];
    let window: String = tail.chars().take(1600).collect();
    if window.contains("Add a follow-up") {
        Some(String::new())
    } else {
        Some(window)
    }
}

/// tmux key that submits the composer with ordinary turn semantics.
pub const SUBMIT_KEY_ENTER: &str = "Enter";
/// tmux key for Antigravity's `prompt.submit_alternate` (`Alt+M`).
pub const SUBMIT_KEY_ANTIGRAVITY_ALTERNATE: &str = "M-m";

/// Key that submits the composer *and* steers into a running turn.
///
/// Antigravity (`agy`) defaults `queuedMessages` to `"queue"`: `Enter` during a
/// running turn parks the text as a follow-up (`▸ … (alt+m to send
/// immediately)`) that is only read after the turn ends, while `Alt+M`
/// (`M-m`) sends it into the current turn (`⎿ Sending to agent...`). With
/// `queuedMessages = "send-immediately"` the two keys swap. When idle both
/// keys submit an ordinary turn (verified against agy 1.5.30), so the
/// steering key is safe whether or not a turn is running.
///
/// Every other built-in runtime steers (or has no queue/steer split) on
/// `Enter`.
pub fn steering_submit_key(runtime_id: &str) -> &'static str {
    match runtime_id {
        "antigravity" => antigravity_steering_key(antigravity_settings_path().as_deref()),
        _ => SUBMIT_KEY_ENTER,
    }
}

/// `$ANTIGRAVITY_APP_DATA_DIR/settings.json`, else
/// `~/.gemini/antigravity-cli/settings.json`.
pub fn antigravity_settings_path() -> Option<PathBuf> {
    if let Some(dir) = env::var_os("ANTIGRAVITY_APP_DATA_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("settings.json"));
    }
    env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".gemini/antigravity-cli/settings.json"))
}

/// Steering key for Antigravity given its `settings.json` path. A missing,
/// unreadable or malformed file means agy's default `queue` mode. This only
/// reads the runtime's own config; it never writes it.
pub fn antigravity_steering_key(settings_path: Option<&Path>) -> &'static str {
    let raw = settings_path.and_then(|p| std::fs::read_to_string(p).ok());
    antigravity_steering_key_from_settings(raw.as_deref())
}

/// Pure form of [`antigravity_steering_key`] over the raw `settings.json` text.
pub fn antigravity_steering_key_from_settings(settings_json: Option<&str>) -> &'static str {
    let send_immediately = settings_json
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|v| {
            v.get("queuedMessages")
                .and_then(Value::as_str)
                .map(|s| s.trim().eq_ignore_ascii_case("send-immediately"))
        })
        .unwrap_or(false);
    if send_immediately {
        SUBMIT_KEY_ENTER
    } else {
        SUBMIT_KEY_ANTIGRAVITY_ALTERNATE
    }
}

pub fn composer_region(runtime_id: &str, screen: &str) -> Result<Option<String>, ControlError> {
    let registry = default_registry();
    let profile = registry.get(runtime_id)?;
    let result = match profile.composer_parser.as_str() {
        "between_rules" | "antigravity" => composer_between_rules(screen),
        "codex_chevron" => composer_codex(screen),
        "opencode_bars" => composer_opencode(screen),
        "cursor_arrow" => composer_cursor(screen),
        _ => None,
    };
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn antigravity_steering_key_follows_queued_messages_setting() {
        // agy default (`queue`): Enter queues a follow-up, Alt+M steers.
        for settings in [
            None,
            Some(""),
            Some("not json"),
            Some("[]"),
            Some("{}"),
            Some(r#"{"queuedMessages": "queue"}"#),
            Some(r#"{"queuedMessages": 42}"#),
        ] {
            assert_eq!(
                antigravity_steering_key_from_settings(settings),
                SUBMIT_KEY_ANTIGRAVITY_ALTERNATE,
                "settings {settings:?} must steer with M-m"
            );
        }
        // `send-immediately`: Enter already steers and Alt+M would queue.
        for settings in [
            r#"{"queuedMessages": "send-immediately"}"#,
            r#"{"queuedMessages": "  Send-Immediately "}"#,
        ] {
            assert_eq!(
                antigravity_steering_key_from_settings(Some(settings)),
                SUBMIT_KEY_ENTER,
                "settings {settings:?} must steer with Enter"
            );
        }
    }

    #[test]
    fn antigravity_steering_key_reads_settings_file() {
        let dir =
            env::temp_dir().join(format!("seshctl_agy_cfg_{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("settings.json");
        assert_eq!(antigravity_steering_key(Some(&path)), "M-m", "missing file");
        assert_eq!(antigravity_steering_key(None), "M-m", "no path");
        std::fs::write(&path, r#"{"queuedMessages":"send-immediately"}"#).expect("write");
        assert_eq!(antigravity_steering_key(Some(&path)), "Enter");
        std::fs::write(&path, r#"{"queuedMessages":"queue","model":"x"}"#).expect("write");
        assert_eq!(antigravity_steering_key(Some(&path)), "M-m");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn steering_submit_key_is_enter_for_runtimes_without_queue_split() {
        for rt in ["claude", "codex", "opencode", "cursor", "pi", "unknown"] {
            assert_eq!(steering_submit_key(rt), SUBMIT_KEY_ENTER, "{rt}");
        }
    }

    #[test]
    fn builtin_runtime_order_matches_contract() {
        let ids: Vec<String> = builtin_profiles().into_iter().map(|p| p.id).collect();
        let expected: Vec<String> = BUILTIN_RUNTIME_IDS.iter().map(|s| (*s).into()).collect();
        assert_eq!(ids, expected);
    }

    #[test]
    fn create_plan_claude_mcp_references_secrets_in_env_not_argv() {
        let servers = vec![json!({
            "name": "my-srv",
            "command": "/usr/local/bin/mcp-srv",
            "args": ["--port", "0"],
            "env": {"API_KEY": "super-secret-value"}
        })];
        let plan = build_create_plan(
            "claude",
            Some("/tmp/proj"),
            &CreatePlanOptions {
                model: Some("claude-sonnet-4"),
                native_id: Some("sess-123"),
                auto_approve: false,
                mcp_servers: &servers,
                extra_args: &[],
            },
        )
        .expect("claude plan");
        assert!(plan.argv.iter().all(|a| !a.contains("super-secret-value")));
        assert_eq!(
            plan.argv.last().map(String::as_str),
            Some("--strict-mcp-config")
        );
        assert_eq!(
            plan.env
                .get("SESHCTL_MCP_MY_SRV_API_KEY")
                .map(String::as_str),
            Some("super-secret-value")
        );
        let shown = display_argv(&plan.argv);
        assert!(shown.iter().any(|s| s.contains("***")));
    }

    #[test]
    fn create_plan_codex_mcp_forwards_env_vars_without_inlining() {
        let servers = vec![json!({
            "name": "srv1",
            "command": "/usr/bin/env",
            "args": ["node"],
            "env": {"TOKEN": "top-secret"}
        })];
        let plan = build_create_plan(
            "codex",
            Some("/tmp/proj"),
            &CreatePlanOptions {
                mcp_servers: &servers,
                ..Default::default()
            },
        )
        .expect("codex plan");
        assert!(plan.argv.iter().all(|a| !a.contains("top-secret")));
        assert!(plan
            .argv
            .iter()
            .any(|a| a == "mcp_servers.srv1.env_vars=[\"TOKEN\"]"));
        assert_eq!(
            plan.env.get("TOKEN").map(String::as_str),
            Some("top-secret")
        );
    }

    #[test]
    fn create_plan_refuses_mcp_for_cursor_pi_antigravity() {
        let servers = vec![json!({"name": "s", "command": "/bin/true"})];
        for rt in ["cursor", "pi", "antigravity"] {
            let err = build_create_plan(
                rt,
                Some("/tmp/proj"),
                &CreatePlanOptions {
                    mcp_servers: &servers,
                    ..Default::default()
                },
            )
            .expect_err("must refuse mcp");
            assert_eq!(err.code, "unsupported");
        }
    }

    #[test]
    fn resume_plan_pi_uses_path_and_codex_uses_subcommand() {
        let pi = build_resume_plan(
            "pi",
            &ResumeSessionMapping {
                id: Some("short"),
                path: Some("/tmp/hist.jsonl"),
                cwd: Some("/tmp/proj"),
            },
            &ResumePlanOptions::default(),
        )
        .expect("pi resume");
        assert_eq!(pi.argv, vec!["pi", "--session", "/tmp/hist.jsonl"]);

        let codex = build_resume_plan(
            "codex",
            &ResumeSessionMapping {
                id: Some("abc-123"),
                path: None,
                cwd: Some("/tmp/proj"),
            },
            &ResumePlanOptions::default(),
        )
        .expect("codex resume");
        assert_eq!(codex.argv, vec!["codex", "resume", "abc-123"]);
    }

    #[test]
    fn native_fork_and_headless_plans_keep_exact_source_and_argument_order() {
        let source = ResumeSessionMapping {
            id: Some("exact-id"),
            path: Some("/tmp/pi.jsonl"),
            cwd: Some("/tmp"),
        };
        for (runtime, expected) in [
            (
                "claude",
                vec!["claude", "--resume", "exact-id", "--fork-session"],
            ),
            ("codex", vec!["codex", "fork", "exact-id"]),
            ("opencode", vec!["opencode", "-s", "exact-id", "--fork"]),
            ("pi", vec!["pi", "--fork", "/tmp/pi.jsonl"]),
        ] {
            assert_eq!(
                build_fork_plan(runtime, &source, false).unwrap().argv,
                expected
            );
        }
        for (runtime, expected) in [
            (
                "claude",
                vec!["claude", "--resume", "exact-id", "--print", "test prompt"],
            ),
            (
                "codex",
                vec!["codex", "exec", "resume", "exact-id", "test prompt"],
            ),
            (
                "opencode",
                vec!["opencode", "run", "-s", "exact-id", "test prompt"],
            ),
            (
                "cursor",
                vec!["agent", "--resume", "exact-id", "--print", "test prompt"],
            ),
            (
                "pi",
                vec!["pi", "--session", "/tmp/pi.jsonl", "-p", "test prompt"],
            ),
            (
                "antigravity",
                vec![
                    "agy",
                    "-p",
                    "test prompt",
                    "--conversation",
                    "exact-id",
                    "--output-format",
                    "json",
                ],
            ),
        ] {
            assert_eq!(
                build_headless_continuation_plan(runtime, &source, "test prompt", false)
                    .unwrap()
                    .argv,
                expected
            );
        }
        assert!(build_fork_plan(
            "pi",
            &ResumeSessionMapping {
                path: None,
                ..source.clone()
            },
            false
        )
        .is_err());
        assert!(build_headless_continuation_plan(
            "opencode",
            &ResumeSessionMapping { id: None, ..source },
            "test",
            false
        )
        .is_err());
        assert_eq!(owned_terminal_args("pi"), ["--tui-mode", "regular"]);
        assert!(owned_terminal_args("opencode").is_empty());
    }

    #[test]
    fn composer_region_parses_between_rules_and_codex() {
        let screen =
            "header\n─────────────────────────\nhello world\n─────────────────────────\nfooter";
        assert_eq!(
            composer_region("claude", screen).expect("claude"),
            Some("hello world".into())
        );
        let codex_screen = "log\n› draft prompt\n\nstatus bar";
        assert_eq!(
            composer_region("codex", codex_screen).expect("codex"),
            Some("› draft prompt".into())
        );
    }
}
