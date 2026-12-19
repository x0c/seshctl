//! Headless tmux hosting, ownership proofs, advisory pane locks, and verified
//! text submission for controlled coding-agent sessions.
//!
//! Mirrors Python `seshctl.terminal`:
//! - One isolated tmux server socket per `(root, namespace)` via SHA-256 hash.
//! - Host-supplied existing servers attach via `ServerBinding` without adopting
//!   or killing unowned panes.
//! - Pane ownership is proven by `PaneRegistry` files under `state_dir/panes/`.
//! - Private MCP/runtime env values never travel in tmux `-e NAME=VALUE` argv;
//!   they are passed through the child process environment or a 0600 launcher.

use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::errors::ControlError;
use crate::runtime::{composer_region, steering_submit_key, SUBMIT_KEY_ENTER};

pub const DEFAULT_CALL_TIMEOUT_SECS: f64 = 10.0;
const INTERRUPT_PRESS_GAP_MS: u64 = 120;
const READY_POLL_MS: u64 = 75;
const READY_TIMEOUT_SECS: u64 = 15;
const READY_COLD_QUIET_MS: u64 = 400;
const READY_WARM_QUIET_MS: u64 = 200;
const READY_COMPOSER_SETTLE_CAP_MS: u64 = 1500;
const SURVEY_DISMISS_MAX_ATTEMPTS: u8 = 2;
const SURVEY_DISMISS_COOLDOWN_MS: u64 = 600;
const COMPOSER_POLL_MS: u64 = 120;
const PASTE_VISIBLE_POLLS: usize = 12;
const SUBMIT_CONFIRM_POLLS: usize = 4;
const SUBMIT_RETRIES: usize = 3;
const COMPOSER_MARKER_CHARS: usize = 24;

/// Compute the deterministic isolated tmux socket name for `(root, namespace)`.
///
/// Byte-identical to Python `terminal.socket_name_for(root, namespace)`.
pub fn socket_name_for(root: Option<&Path>, namespace: &str) -> String {
    let ns = if namespace.is_empty() {
        "default"
    } else {
        namespace
    };
    let fingerprint = match root {
        None => format!("ephemeral-{}", Uuid::new_v4().simple()),
        Some(path) => {
            let abs = if path.is_absolute() {
                path.to_path_buf()
            } else {
                env::current_dir()
                    .map(|cwd| cwd.join(path))
                    .unwrap_or_else(|_| path.to_path_buf())
            };
            format!("{}\0{}", abs.to_string_lossy(), ns)
        }
    };
    let mut hasher = Sha256::new();
    hasher.update(fingerprint.as_bytes());
    let digest_hex: String = hasher
        .finalize()
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect();

    let lowered = ns.to_lowercase();
    let replaced: String = lowered
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = replaced.trim_matches('-');
    let short: String = trimmed.chars().take(12).collect();
    let short = if short.is_empty() { "default" } else { &short };
    format!("seshctl-{short}-{digest_hex}")
}

/// Compute the owned pane handle name for `(namespace, runtime, ident)`.
///
/// Byte-identical to Python `terminal.pane_name_for(namespace, runtime, ident)`.
pub fn pane_name_for(namespace: &str, runtime: &str, ident: &str) -> String {
    let clean = |raw: &str, fallback: &str| -> String {
        let s: String = raw
            .to_lowercase()
            .chars()
            .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            .take(12)
            .collect();
        if s.is_empty() {
            fallback.to_string()
        } else {
            s
        }
    };
    let ns = clean(
        if namespace.is_empty() {
            "default"
        } else {
            namespace
        },
        "default",
    );
    let rt = clean(if runtime.is_empty() { "agent" } else { runtime }, "agent");
    let id8: String = ident.chars().take(8).collect();
    format!("seshctl-{ns}-{rt}-{id8}")
}

fn safe_pane_filename(pane: &str) -> String {
    let cleaned: String = pane
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(128)
        .collect();
    if cleaned.is_empty() {
        "pane".to_string()
    } else {
        cleaned
    }
}

/// Detect blocking interactive trust/permission/login/modal prompts on a pane screen.
pub fn blocked_input_cause(raw: Option<&str>) -> Option<&'static str> {
    let text = raw?;
    let lower = text.to_lowercase();
    if lower.contains("do you trust the files in this folder")
        || lower.contains("do you trust the contents of this")
        || lower.contains("trust this folder")
        || (lower.contains("trust project folder?") && lower.contains("trust (this session only)"))
        || (lower.contains("yes, proceed") && lower.contains("no, exit"))
    {
        return Some("workspace_trust_dialog");
    }
    if lower.contains("hooks need review")
        && (lower.contains("review hooks") || lower.contains("trust all and continue"))
    {
        return Some("hooks_review_dialog");
    }
    if lower.contains("press any key to log in") {
        return Some("login_required");
    }
    if lower.contains("what's new in ") && (lower.contains("ok enter") || lower.contains("esc")) {
        return Some("startup_modal");
    }
    // Check bottom footer lines for generic confirmation prompts ("enter to confirm" / "enter confirm").
    let footer: Vec<&str> = lower
        .lines()
        .rev()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(8)
        .collect();
    if footer.iter().any(|line| {
        line.contains("enter to confirm")
            || line.contains("enter confirm")
            || line.contains("↵ confirm")
    }) {
        return Some("confirmation_dialog");
    }
    None
}

/// Detect an optional, non-destructive CLI feedback survey overlay that temporarily
/// replaces a runtime's composer box at the bottom of the screen, and return the
/// documented dismiss/skip key for that overlay.
///
/// Only inspects the bottom footer lines and is called only after
/// [`blocked_input_cause`] has passed and [`composer_region`] returned `Ok(None)`,
/// so quoted survey text in scrollback or security/confirmation dialogs can never
/// trigger dismissal.
pub fn dismissible_survey_key(runtime_id: &str, screen: &str) -> Option<&'static str> {
    let footer: Vec<String> = screen
        .lines()
        .rev()
        .map(|l| l.trim().to_lowercase())
        .filter(|l| !l.is_empty())
        .take(10)
        .collect();
    if footer.is_empty() {
        return None;
    }
    let joined = footer.join("\n");
    match runtime_id.trim().to_lowercase().as_str() {
        "antigravity"
            if (joined.contains("how's the cli experience so far")
                || joined.contains("help us improve:"))
                && joined.contains("[0] skip") =>
        {
            Some("0")
        }
        "claude"
            if joined.contains("how is claude doing this session")
                && (joined.contains("0: dismiss")
                    || joined.contains("[0] dismiss")
                    || joined.contains("0 dismiss")) =>
        {
            Some("0")
        }
        _ => None,
    }
}

fn alnum_only(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).collect()
}

fn has_paste_placeholder(region: &str) -> bool {
    let lower = region.to_lowercase();
    lower.contains("[pasted") || lower.contains("[paste ") || lower.contains("lines pasted]")
}

#[derive(Debug, Clone)]
struct ComposerHoldProbe {
    head: Option<String>,
    tail: Option<String>,
    watch_placeholder: bool,
}

impl ComposerHoldProbe {
    fn new(text: &str, before_paste_region: Option<&str>) -> Self {
        let before_alnum = before_paste_region.map(alnum_only).unwrap_or_default();
        let before_placeholder = before_paste_region.is_some_and(has_paste_placeholder);

        let full = alnum_only(text);
        let head_raw: String = full.chars().take(COMPOSER_MARKER_CHARS).collect();
        let total_chars = full.chars().count();
        let tail_raw: String = if total_chars > COMPOSER_MARKER_CHARS {
            full.chars()
                .skip(total_chars - COMPOSER_MARKER_CHARS)
                .collect()
        } else {
            head_raw.clone()
        };

        let head = (!head_raw.is_empty() && !before_alnum.contains(&head_raw)).then_some(head_raw);
        let tail = (!tail_raw.is_empty() && !before_alnum.contains(&tail_raw)).then_some(tail_raw);

        Self {
            head,
            tail,
            watch_placeholder: !before_placeholder,
        }
    }

    fn is_verifiable(&self) -> bool {
        self.head.is_some() || self.tail.is_some() || self.watch_placeholder
    }

    fn matches(&self, region: &str) -> bool {
        if self.watch_placeholder && has_paste_placeholder(region) {
            return true;
        }
        let region_alnum = alnum_only(region);
        if let Some(ref tail) = self.tail {
            if region_alnum.contains(tail) {
                return true;
            }
        }
        if let Some(ref head) = self.head {
            if region_alnum.contains(head) {
                return true;
            }
        }
        false
    }
}

/// Persisted ownership proofs under `state_dir/panes/<slug>-<pane>.json`.
#[derive(Debug, Clone)]
pub struct PaneRegistry {
    pub state_dir: PathBuf,
    pub socket: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaneRecord {
    pub pane: String,
    pub socket: String,
    pub runtime: String,
    pub ident: String,
    pub recorded_at: f64,
    #[serde(default)]
    pub pane_id: Option<String>,
    #[serde(default)]
    pub pane_pid: Option<String>,
}

impl PaneRegistry {
    pub fn new(state_dir: PathBuf, socket: impl Into<String>) -> Self {
        Self {
            state_dir,
            socket: socket.into(),
        }
    }

    pub fn path_for(&self, pane: &str) -> PathBuf {
        let slug: String = self
            .socket
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .take(48)
            .collect();
        let name = if slug.is_empty() {
            format!("{}.json", safe_pane_filename(pane))
        } else {
            format!("{slug}-{}.json", safe_pane_filename(pane))
        };
        self.state_dir.join("panes").join(name)
    }

    pub fn record(&self, record: &PaneRecord) -> Result<(), ControlError> {
        let path = self.path_for(&record.pane);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| ControlError::unavailable(format!("Cannot create panes dir: {e}")))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }
        let tmp = path.with_extension(format!(
            "json.tmp-{}-{}",
            std::process::id(),
            Uuid::new_v4().simple()
        ));
        let bytes = serde_json::to_vec(record)
            .map_err(|e| ControlError::unavailable(format!("Cannot encode pane record: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&tmp)
                .map_err(|e| {
                    ControlError::unavailable(format!("Cannot create pane record temp file: {e}"))
                })?;
            file.write_all(&bytes).map_err(|e| {
                let _ = fs::remove_file(&tmp);
                ControlError::unavailable(format!("Cannot write pane record: {e}"))
            })?;
        }
        #[cfg(not(unix))]
        {
            fs::write(&tmp, bytes)
                .map_err(|e| ControlError::unavailable(format!("Cannot write pane record: {e}")))?;
        }
        fs::rename(&tmp, &path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            ControlError::unavailable(format!("Cannot commit pane record: {e}"))
        })?;
        Ok(())
    }

    pub fn lookup(&self, pane: &str) -> Option<PaneRecord> {
        let raw = fs::read_to_string(self.path_for(pane)).ok()?;
        serde_json::from_str(&raw).ok()
    }

    pub fn forget(&self, pane: &str) {
        let _ = fs::remove_file(self.path_for(pane));
    }

    pub fn owned_on_socket(&self, socket: &str, panes: &[String]) -> Vec<String> {
        panes
            .iter()
            .filter(|p| self.lookup(p).is_some_and(|rec| rec.socket == socket))
            .cloned()
            .collect()
    }
}

/// Advisory per-pane file lock using Rust's standard `File::lock`.
pub struct PaneInputLockGuard {
    _file: File,
}

impl PaneInputLockGuard {
    pub fn acquire(path: &Path) -> Result<Self, ControlError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| ControlError::unavailable(format!("Cannot create lock dir: {e}")))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(path)
            .map_err(|e| ControlError::unavailable(format!("Cannot open pane lock: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
        file.lock()
            .map_err(|e| ControlError::unavailable(format!("Cannot acquire pane lock: {e}")))?;
        Ok(Self { _file: file })
    }
}

pub type LockPathFn = Arc<dyn Fn(&str) -> PathBuf + Send + Sync>;

/// Host-supplied client binding to an already existing tmux server.
#[derive(Clone)]
pub struct ServerBinding {
    pub socket: String,
    pub call_timeout_secs: f64,
    pub lock_path: Option<LockPathFn>,
}

impl ServerBinding {
    pub fn new(socket: impl Into<String>) -> Self {
        Self {
            socket: socket.into(),
            call_timeout_secs: DEFAULT_CALL_TIMEOUT_SECS,
            lock_path: None,
        }
    }
}

#[derive(Clone)]
pub struct TmuxBackend {
    pub root: PathBuf,
    pub namespace: String,
    pub socket: String,
    pub registry: PaneRegistry,
    pub binding: Option<ServerBinding>,
}

fn now_unix_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

impl TmuxBackend {
    pub fn new(
        root: PathBuf,
        namespace: impl Into<String>,
        binding: Option<ServerBinding>,
    ) -> Self {
        let namespace = namespace.into();
        let socket = binding
            .as_ref()
            .map(|b| b.socket.clone())
            .unwrap_or_else(|| socket_name_for(Some(&root), &namespace));
        let registry = PaneRegistry::new(root.clone(), socket.clone());
        Self {
            root,
            namespace,
            socket,
            registry,
            binding,
        }
    }

    pub fn new_ident(&self) -> String {
        Uuid::new_v4().simple().to_string()[..12].to_string()
    }

    pub fn lock_path(&self, pane: &str) -> PathBuf {
        if let Some(ref binding) = self.binding {
            if let Some(ref f) = binding.lock_path {
                return f(pane);
            }
        }
        self.root.join("locks").join(format!(
            "{}-{}.lock",
            safe_pane_filename(&self.socket),
            safe_pane_filename(pane)
        ))
    }

    pub fn acquire_pane_lock(&self, pane: &str) -> Result<PaneInputLockGuard, ControlError> {
        PaneInputLockGuard::acquire(&self.lock_path(pane))
    }

    pub fn available(&self) -> bool {
        Command::new("tmux")
            .arg("-V")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    pub fn require_available(&self) -> Result<(), ControlError> {
        if !self.available() {
            return Err(ControlError::unavailable(
                "tmux is not installed or not executable on PATH.",
            )
            .with_hint("Install tmux (e.g. `brew install tmux`) before hosting sessions."));
        }
        Ok(())
    }

    fn call_timeout(&self) -> Duration {
        let secs = self
            .binding
            .as_ref()
            .map(|b| b.call_timeout_secs)
            .filter(|t| t.is_finite() && *t > 0.0)
            .unwrap_or(DEFAULT_CALL_TIMEOUT_SECS);
        Duration::from_secs_f64(secs)
    }

    fn run_tmux(
        &self,
        args: &[&str],
        stdin_bytes: Option<&[u8]>,
    ) -> Result<(bool, String, String), ControlError> {
        use std::io::Read;

        let mut cmd = Command::new("tmux");
        cmd.arg("-L").arg(&self.socket).args(args);
        if stdin_bytes.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| ControlError::unavailable(format!("Failed to spawn tmux: {e}")))?;
        if let Some(input) = stdin_bytes {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(input);
            }
        }
        let stdout_handle = child.stdout.take().map(|mut pipe| {
            thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                buf
            })
        });
        let stderr_handle = child.stderr.take().map(|mut pipe| {
            thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                buf
            })
        });

        let timeout = self.call_timeout();
        let deadline = Instant::now() + timeout;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(ControlError::unavailable(format!(
                            "tmux command timed out after {:.2}s",
                            timeout.as_secs_f64()
                        )));
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(ControlError::unavailable(format!(
                        "Failed waiting on tmux: {e}"
                    )));
                }
            }
        };
        let stdout_bytes = stdout_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        let stderr_bytes = stderr_handle
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        Ok((
            status.success(),
            String::from_utf8_lossy(&stdout_bytes).to_string(),
            String::from_utf8_lossy(&stderr_bytes).to_string(),
        ))
    }

    pub fn is_owned(&self, pane: &str) -> bool {
        self.registry
            .lookup(pane)
            .is_some_and(|rec| rec.socket == self.socket)
    }

    /// Return `(pane_id, pane_pid)` for a live tmux session, or `None` if absent.
    pub fn current_instance(&self, pane: &str) -> Option<(String, String)> {
        let (ok, stdout, _) = self
            .run_tmux(
                &[
                    "list-panes",
                    "-t",
                    pane,
                    "-F",
                    "#{pane_id}\t#{pane_pid}\t#{pane_dead}",
                ],
                None,
            )
            .ok()?;
        if !ok {
            return None;
        }
        let first = stdout.lines().next()?;
        let parts: Vec<&str> = first.split('\t').collect();
        if parts.len() >= 3 && parts[2] == "0" {
            Some((parts[0].to_string(), parts[1].to_string()))
        } else {
            None
        }
    }

    pub fn liveness(&self, pane: &str) -> &'static str {
        let Ok((ok, stdout, _)) =
            self.run_tmux(&["list-panes", "-t", pane, "-F", "#{pane_dead}"], None)
        else {
            return "missing";
        };
        if !ok {
            return "missing";
        }
        match stdout.lines().next() {
            Some("0") => "alive",
            Some(_) => "dead",
            None => "missing",
        }
    }

    pub fn live_owned(&self, pane: &str) -> bool {
        self.is_owned(pane) && self.liveness(pane) == "alive"
    }

    fn shell_single_quote(raw: &str) -> String {
        format!("'{}'", raw.replace('\'', "'\"'\"'"))
    }

    /// Write a `0o700` self-unlinking POSIX shell launcher carrying private env
    /// exports so secrets never appear in tmux `-e` argv AND still reach panes
    /// started on an already-running tmux server.
    fn write_private_env_launcher(
        &self,
        private_env: &BTreeMap<String, String>,
    ) -> Result<PathBuf, ControlError> {
        let dir = self.root.join("launchers");
        fs::create_dir_all(&dir)
            .map_err(|e| ControlError::unavailable(format!("Cannot create launchers dir: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).map_err(|e| {
                ControlError::unavailable(format!("Cannot chmod launchers dir: {e}"))
            })?;
        }
        let path = dir.join(format!("seshctl-env-{}.sh", Uuid::new_v4().simple()));
        let mut script = String::from("#!/bin/sh\nrm -f -- \"$0\"\n");
        for (k, v) in private_env {
            let valid_key = k
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if !valid_key {
                return Err(ControlError::usage(format!(
                    "Unsafe private env key: {k:?}"
                )));
            }
            script.push_str(&format!("export {k}={}\n", Self::shell_single_quote(v)));
        }
        script.push_str("exec \"$@\"\n");
        #[cfg(unix)]
        {
            use std::io::Write;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o700)
                .open(&path)
                .map_err(|e| {
                    ControlError::unavailable(format!("Cannot create env launcher: {e}"))
                })?;
            file.write_all(script.as_bytes()).map_err(|e| {
                let _ = fs::remove_file(&path);
                ControlError::unavailable(format!("Cannot write env launcher: {e}"))
            })?;
            file.sync_all().map_err(|e| {
                let _ = fs::remove_file(&path);
                ControlError::unavailable(format!("Cannot flush env launcher: {e}"))
            })?;
        }
        #[cfg(not(unix))]
        {
            fs::write(&path, script.as_bytes()).map_err(|e| {
                ControlError::unavailable(format!("Cannot write env launcher: {e}"))
            })?;
        }
        Ok(path)
    }

    /// Host a new command in an isolated tmux session and persist ownership.
    ///
    /// When `private_env` is non-empty, a `0o700` self-unlinking wrapper exports
    /// secrets into the pane process before `exec`ing `argv` — guaranteeing
    /// secrets never appear on tmux argv and always reach panes launched on an
    /// already-running tmux server.
    pub fn host(
        &self,
        runtime: &str,
        argv: &[String],
        cwd: Option<&str>,
        private_env: &BTreeMap<String, String>,
        ident: Option<&str>,
    ) -> Result<(String, Option<String>), ControlError> {
        self.require_available()?;
        if argv.is_empty() {
            return Err(ControlError::usage("Cannot host an empty argv."));
        }
        let ident_str = ident
            .map(str::to_string)
            .unwrap_or_else(|| self.new_ident());
        let pane = pane_name_for(&self.namespace, runtime, &ident_str);

        let launcher_path = if private_env.is_empty() {
            None
        } else {
            Some(self.write_private_env_launcher(private_env)?)
        };

        let mut cmd = Command::new("tmux");
        cmd.arg("-L")
            .arg(&self.socket)
            .arg("new-session")
            .arg("-d")
            .arg("-s")
            .arg(&pane)
            .arg("-P")
            .arg("-F")
            .arg("#{pane_id}\t#{pane_pid}");
        if let Some(dir) = cwd {
            cmd.arg("-c").arg(dir);
        }
        cmd.arg("--");
        if let Some(ref launcher) = launcher_path {
            cmd.arg(launcher);
        }
        cmd.args(argv);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let out = cmd.output().map_err(|e| {
            if let Some(ref launcher) = launcher_path {
                let _ = fs::remove_file(launcher);
            }
            ControlError::unavailable(format!("Failed to launch tmux session: {e}"))
        })?;
        if !out.status.success() {
            if let Some(ref launcher) = launcher_path {
                let _ = fs::remove_file(launcher);
            }
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(ControlError::upstream_failure(format!(
                "tmux new-session failed for {pane}: {stderr}"
            )));
        }

        let witness = String::from_utf8_lossy(&out.stdout);
        let (pane_id, pane_pid) = witness
            .lines()
            .next()
            .and_then(|line| {
                let mut parts = line.split('\t');
                Some((parts.next()?.to_string(), parts.next()?.to_string()))
            })
            .unzip();

        let record = PaneRecord {
            pane: pane.clone(),
            socket: self.socket.clone(),
            runtime: runtime.to_string(),
            ident: ident_str,
            recorded_at: now_unix_f64(),
            pane_id: pane_id.clone(),
            pane_pid,
        };
        self.registry.record(&record)?;
        Ok((pane, pane_id))
    }

    pub fn capture(&self, pane: &str) -> Option<String> {
        let (ok, stdout, _) = self
            .run_tmux(&["capture-pane", "-p", "-t", pane], None)
            .ok()?;
        ok.then_some(stdout)
    }

    pub fn close(&self, pane: &str) -> Result<bool, ControlError> {
        if !self.is_owned(pane) {
            return Err(ControlError::lost_ownership(format!(
                "Refusing to close unowned pane: {pane}"
            )));
        }
        let (ok, _, _) = self.run_tmux(&["kill-session", "-t", pane], None)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if self.liveness(pane) == "missing" {
                self.registry.forget(pane);
                return Ok(true);
            }
            thread::sleep(Duration::from_millis(50));
        }
        if self.liveness(pane) == "missing" {
            self.registry.forget(pane);
            return Ok(true);
        }
        Ok(ok)
    }

    fn paste_text_unlocked(&self, pane: &str, text: &str) -> Result<(), ControlError> {
        if let Some(cause) = blocked_input_cause(self.capture(pane).as_deref()) {
            return Err(ControlError::conflict(format!(
                "Refusing to inject text while pane shows {cause}."
            )));
        }
        let buf_name = format!("seshctl-{}", &Uuid::new_v4().simple().to_string()[..12]);
        let (ok, _, err) = self.run_tmux(
            &["load-buffer", "-b", &buf_name, "-"],
            Some(text.as_bytes()),
        )?;
        if !ok {
            return Err(ControlError::uncertain_delivery(format!(
                "tmux load-buffer failed: {}",
                err.trim()
            )));
        }
        let (pasted, _, paste_err) = self.run_tmux(
            &["paste-buffer", "-p", "-d", "-b", &buf_name, "-t", pane],
            None,
        )?;
        if !pasted {
            let _ = self.run_tmux(&["delete-buffer", "-b", &buf_name], None);
            return Err(ControlError::uncertain_delivery(format!(
                "tmux paste-buffer failed: {}",
                paste_err.trim()
            )));
        }
        Ok(())
    }

    fn send_keys_unlocked(&self, pane: &str, keys: &[&str]) -> Result<(), ControlError> {
        let mut args = vec!["send-keys", "-t", pane];
        args.extend_from_slice(keys);
        let (ok, _, err) = self.run_tmux(&args, None)?;
        if !ok {
            return Err(ControlError::uncertain_delivery(format!(
                "tmux send-keys failed: {}",
                err.trim()
            )));
        }
        Ok(())
    }

    pub fn paste_text(&self, pane: &str, text: &str) -> Result<(), ControlError> {
        let _guard = self.acquire_pane_lock(pane)?;
        self.paste_text_unlocked(pane, text)
    }

    pub fn send_keys(&self, pane: &str, keys: &[&str]) -> Result<(), ControlError> {
        let _guard = self.acquire_pane_lock(pane)?;
        self.send_keys_unlocked(pane, keys)
    }

    pub fn submit_text(&self, pane: &str, text: &str, submit: bool) -> Result<(), ControlError> {
        let _guard = self.acquire_pane_lock(pane)?;
        self.paste_text_unlocked(pane, text)?;
        if submit {
            thread::sleep(Duration::from_millis(60));
            self.send_keys_unlocked(pane, &["Enter"])?;
        }
        Ok(())
    }

    /// Wait until the runtime's composer region is rendered and stable before
    /// pasting input. Works for all built-in runtimes regardless of whether the
    /// backend is standalone or bound to an existing tmux server.
    ///
    /// Returns the captured composer region immediately before paste so callers
    /// can distinguish newly pasted text from static placeholder text.
    fn wait_for_ready_composer(
        &self,
        pane: &str,
        runtime_id: &str,
        timeout: Duration,
    ) -> Result<Option<String>, ControlError> {
        let deadline = Instant::now() + timeout;
        let mut first_poll = true;
        let mut saw_cold_start = false;
        let mut last_screen: Option<String> = None;
        let mut stable_since = Instant::now();
        let mut composer_seen_at: Option<Instant> = None;
        let mut survey_dismiss_attempts: u8 = 0;
        let mut last_survey_dismiss: Option<Instant> = None;
        let known_runtime = composer_region(runtime_id, "").is_ok();

        loop {
            if self.liveness(pane) != "alive" {
                return Err(ControlError::unavailable(format!(
                    "Hosted {runtime_id} pane exited before becoming ready."
                )));
            }
            if let Some(screen) = self.capture(pane) {
                if let Some(cause) = blocked_input_cause(Some(&screen)) {
                    return Err(ControlError::conflict(format!(
                        "{runtime_id} input is blocked by {cause}."
                    )));
                }
                let now = Instant::now();
                if last_screen.as_deref() != Some(screen.as_str()) {
                    last_screen = Some(screen.clone());
                    stable_since = now;
                }

                if known_runtime {
                    if let Ok(Some(region)) = composer_region(runtime_id, &screen) {
                        let seen_at = *composer_seen_at.get_or_insert(now);
                        let quiet_needed = if saw_cold_start {
                            Duration::from_millis(READY_COLD_QUIET_MS)
                        } else {
                            Duration::from_millis(READY_WARM_QUIET_MS)
                        };
                        let settled = now.duration_since(stable_since) >= quiet_needed
                            || now.duration_since(seen_at)
                                >= Duration::from_millis(READY_COMPOSER_SETTLE_CAP_MS);
                        if settled {
                            return Ok(Some(region));
                        }
                    } else {
                        composer_seen_at = None;
                        if first_poll {
                            saw_cold_start = true;
                        }
                        if let Some(dismiss_key) = dismissible_survey_key(runtime_id, &screen) {
                            let cooldown_elapsed = last_survey_dismiss.is_none_or(|ts| {
                                now.duration_since(ts)
                                    >= Duration::from_millis(SURVEY_DISMISS_COOLDOWN_MS)
                            });
                            if survey_dismiss_attempts < SURVEY_DISMISS_MAX_ATTEMPTS
                                && cooldown_elapsed
                            {
                                self.send_keys_unlocked(pane, &[dismiss_key])?;
                                survey_dismiss_attempts += 1;
                                last_survey_dismiss = Some(now);
                                last_screen = None;
                                saw_cold_start = true;
                            }
                        }
                    }
                } else if !screen.trim().is_empty()
                    && now.duration_since(stable_since)
                        >= Duration::from_millis(READY_COLD_QUIET_MS)
                {
                    return Ok(None);
                }
            }
            first_poll = false;
            if Instant::now() >= deadline {
                return Err(ControlError::conflict(format!(
                    "{runtime_id} input did not become ready within {}s; no prompt was sent.",
                    timeout.as_secs()
                )));
            }
            thread::sleep(Duration::from_millis(READY_POLL_MS));
        }
    }

    fn composer_holds_probe(
        &self,
        pane: &str,
        runtime_id: &str,
        probe: &ComposerHoldProbe,
    ) -> Option<bool> {
        let screen = self.capture(pane)?;
        let region = composer_region(runtime_id, &screen).ok()??;
        Some(probe.matches(&region))
    }

    fn await_composer_holds(
        &self,
        pane: &str,
        runtime_id: &str,
        probe: &ComposerHoldProbe,
    ) -> bool {
        if !probe.is_verifiable() {
            thread::sleep(Duration::from_millis(80));
            return false;
        }
        for _ in 0..PASTE_VISIBLE_POLLS {
            match self.composer_holds_probe(pane, runtime_id, probe) {
                Some(true) => return true,
                Some(false) | None => thread::sleep(Duration::from_millis(COMPOSER_POLL_MS)),
            }
        }
        matches!(
            self.composer_holds_probe(pane, runtime_id, probe),
            Some(true)
        )
    }

    fn composer_keeps(
        &self,
        pane: &str,
        runtime_id: &str,
        probe: &ComposerHoldProbe,
    ) -> Result<bool, ControlError> {
        for _ in 0..SUBMIT_CONFIRM_POLLS {
            thread::sleep(Duration::from_millis(COMPOSER_POLL_MS));
            if self.liveness(pane) != "alive" {
                return Err(ControlError::uncertain_delivery(
                    "Pane exited immediately after text submission.",
                ));
            }
            if !matches!(
                self.composer_holds_probe(pane, runtime_id, probe),
                Some(true)
            ) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Submit text with runtime-specific readiness wait and composer-region verification.
    ///
    /// Holds the per-pane input lock across readiness wait + paste + Enter + verify
    /// so concurrent callers cannot interleave prompts. Never blindly re-pastes after
    /// uncertain delivery; waits for the pasted text to land in the composer before
    /// pressing `Enter`, retries `Enter` up to `SUBMIT_RETRIES` times if the snippet
    /// stays in the composer, and surfaces `uncertain_delivery` if it remains stuck.
    pub fn submit_text_verified(
        &self,
        pane: &str,
        text: &str,
        runtime_id: &str,
        submit: bool,
    ) -> Result<(), ControlError> {
        self.submit_text_verified_with_key(pane, text, runtime_id, submit, SUBMIT_KEY_ENTER)
    }

    /// [`Self::submit_text_verified`] that steers into a running turn: submits
    /// (and retries) with [`steering_submit_key`] for `runtime_id`, so a
    /// mid-turn message joins the current turn instead of a follow-up queue.
    /// Safe when the runtime is idle.
    pub fn steer_text_verified(
        &self,
        pane: &str,
        text: &str,
        runtime_id: &str,
    ) -> Result<(), ControlError> {
        self.submit_text_verified_with_key(
            pane,
            text,
            runtime_id,
            true,
            steering_submit_key(runtime_id),
        )
    }

    /// [`Self::submit_text_verified`] with an explicit tmux submit key, used for
    /// the initial press and every retry.
    pub fn submit_text_verified_with_key(
        &self,
        pane: &str,
        text: &str,
        runtime_id: &str,
        submit: bool,
        submit_key: &str,
    ) -> Result<(), ControlError> {
        let _guard = self.acquire_pane_lock(pane)?;
        let before_region = self.wait_for_ready_composer(
            pane,
            runtime_id,
            Duration::from_secs(READY_TIMEOUT_SECS),
        )?;
        let probe = ComposerHoldProbe::new(text, before_region.as_deref());
        self.paste_text_unlocked(pane, text)?;
        if !submit {
            return Ok(());
        }
        if let Some(cause) = blocked_input_cause(self.capture(pane).as_deref()) {
            return Err(ControlError::conflict(format!(
                "Refusing to press Enter while pane shows {cause}."
            )));
        }
        let verifiable = self.await_composer_holds(pane, runtime_id, &probe);
        thread::sleep(Duration::from_millis(60));
        self.send_keys_unlocked(pane, &[submit_key])?;
        if verifiable {
            for attempt in 0..=SUBMIT_RETRIES {
                if !self.composer_keeps(pane, runtime_id, &probe)? {
                    break;
                }
                if attempt == SUBMIT_RETRIES {
                    return Err(ControlError::uncertain_delivery(format!(
                        "Submitted text remained in the runtime composer after {submit_key} retries."
                    )));
                }
                self.send_keys_unlocked(pane, &[submit_key])?;
            }
        }
        if self.liveness(pane) != "alive" {
            return Err(ControlError::uncertain_delivery(
                "Pane exited immediately after text submission.",
            ));
        }
        Ok(())
    }

    pub fn interrupt(&self, pane: &str, keys: &[String]) -> Result<(), ControlError> {
        let effective: Vec<&str> = if keys.is_empty() {
            vec!["Escape"]
        } else {
            keys.iter().map(String::as_str).collect()
        };
        for (idx, key) in effective.iter().enumerate() {
            if idx > 0 {
                thread::sleep(Duration::from_millis(INTERRUPT_PRESS_GAP_MS));
            }
            self.send_keys(pane, &[key])?;
        }
        Ok(())
    }

    pub fn owned_panes(&self) -> Vec<String> {
        let Ok((ok, stdout, _)) = self.run_tmux(&["list-sessions", "-F", "#{session_name}"], None)
        else {
            return Vec::new();
        };
        if !ok {
            return Vec::new();
        }
        let live: Vec<String> = stdout.lines().map(str::to_string).collect();
        self.registry.owned_on_socket(&self.socket, &live)
    }

    /// Kill the isolated tmux server (only for test cleanup when owned).
    pub fn kill_server(&self) {
        let _ = self.run_tmux(&["kill-server"], None);
    }

    pub fn describe(&self) -> Value {
        json!({
            "socket": self.socket,
            "available": self.available(),
            "bound": self.binding.is_some(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_and_pane_names_are_deterministic() {
        let p = PathBuf::from("/tmp/seshctl-test-root");
        let s1 = socket_name_for(Some(&p), "default");
        let s2 = socket_name_for(Some(&p), "default");
        let s3 = socket_name_for(Some(&p), "other");
        assert_eq!(s1, s2);
        assert_ne!(s1, s3);
        assert!(s1.starts_with("seshctl-default-"));
        assert_eq!(
            pane_name_for("default", "codex", "abcdef123456"),
            "seshctl-default-codex-abcdef12"
        );
    }

    #[test]
    fn isolated_tmux_lifecycle_host_capture_paste_and_close() {
        let root = env::temp_dir().join(format!("seshctl_tmux_test_{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&root).expect("temp dir");
        let backend = TmuxBackend::new(root.clone(), "testns", None);
        if !backend.available() {
            let _ = fs::remove_dir_all(root);
            return;
        }
        let argv = vec!["/bin/sh".into(), "-c".into(), "cat".into()];
        let (pane, _pane_id) = backend
            .host(
                "codex",
                &argv,
                Some("/tmp"),
                &BTreeMap::new(),
                Some("11223344"),
            )
            .expect("host pane");
        assert!(backend.live_owned(&pane));
        assert!(backend.owned_panes().contains(&pane));

        backend
            .submit_text(&pane, "hello-rust-tmux", true)
            .expect("submit text");
        thread::sleep(Duration::from_millis(150));
        let screen = backend.capture(&pane).unwrap_or_default();
        assert!(
            screen.contains("hello-rust-tmux"),
            "expected pasted text on screen, got: {screen:?}"
        );

        assert!(backend.close(&pane).expect("close pane"));
        assert!(!backend.live_owned(&pane));
        backend.kill_server();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn private_env_reaches_second_session_on_existing_server_without_argv_leak() {
        let root = env::temp_dir().join(format!("seshctl_tmux_env_{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&root).expect("temp dir");
        let backend = TmuxBackend::new(root.clone(), "envns", None);
        if !backend.available() {
            let _ = fs::remove_dir_all(root);
            return;
        }
        let (pane1, _) = backend
            .host(
                "codex",
                &["/bin/sh".into(), "-c".into(), "sleep 30".into()],
                Some("/tmp"),
                &BTreeMap::new(),
                Some("aaaa1111"),
            )
            .expect("host pane1");

        let mut secret_env = BTreeMap::new();
        secret_env.insert("SESHCTL_TEST_SECRET".into(), "s3cr3t-value-99".into());
        let (pane2, _) = backend
            .host(
                "codex",
                &[
                    "/bin/sh".into(),
                    "-c".into(),
                    "printf 'GOT=%s\n' \"$SESHCTL_TEST_SECRET\"; sleep 30".into(),
                ],
                Some("/tmp"),
                &secret_env,
                Some("bbbb2222"),
            )
            .expect("host pane2");

        thread::sleep(Duration::from_millis(250));
        let screen = backend.capture(&pane2).unwrap_or_default();
        assert!(
            screen.contains("GOT=s3cr3t-value-99"),
            "expected private env in pane2, got: {screen:?}"
        );
        let remaining: Vec<_> = fs::read_dir(root.join("launchers"))
            .map(|rd| rd.filter_map(Result::ok).collect())
            .unwrap_or_default();
        assert!(remaining.is_empty(), "launcher script must self-unlink");

        let _ = backend.close(&pane2);
        let _ = backend.close(&pane1);
        backend.kill_server();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn blocked_input_cause_covers_all_runtime_dialogs_without_false_positives() {
        assert_eq!(
            blocked_input_cause(Some(
                "Quick safety check\n❯ No, exit\n  Yes, I trust this folder\nenter to confirm · esc to cancel"
            )),
            Some("workspace_trust_dialog")
        );
        assert_eq!(
            blocked_input_cause(Some(
                "Do you trust the contents of this project?\n> Yes, I trust this folder\n  No, exit\n  ↑/↓ Navigate · enter Confirm"
            )),
            Some("workspace_trust_dialog")
        );
        assert_eq!(
            blocked_input_cause(Some(
                "Hooks need review\n1 hook is new or changed.\n› 1. Review hooks\n  2. Trust all and continue\nenter confirm · esc skip"
            )),
            Some("hooks_review_dialog")
        );
        assert_eq!(
            blocked_input_cause(Some(
                "Cursor Agent\nv2026.12.10\nPress any key to log in..."
            )),
            Some("login_required")
        );
        assert_eq!(
            blocked_input_cause(Some(
                "What's new in 2.5.1\nFaster desktop tab strip\nok enter"
            )),
            Some("startup_modal")
        );

        // Normal ready screens across all 6 runtimes must NOT trigger blocked_input_cause.
        let rule = "─".repeat(60);
        for ready in [
            format!("{rule}\n\n{rule}\nCorral │ gpt-6.2-sol · xhigh │ 0 turns"),
            format!("{rule}\n❯ \n{rule}\n  deepseek-flash[1m] max\n  bypass permissions on"),
            "› Explain this codebase\n  gpt-5 · 100% left · ~/Codes/Corral".to_string(),
            "┃\n┃ Ask anything… \"Fix broken tests\"\n┃ Build auto · OpenCode Go\n⊙ 2 MCP /mcps".to_string(),
            "→ Plan, search, build anything".to_string(),
            format!("{rule}\n> Accept-edits mode: file edits auto-approved\n{rule}\nCorral │ Gemini 4 Neon │ Medium │ -"),
        ] {
            assert_eq!(
                blocked_input_cause(Some(&ready)),
                None,
                "false positive on ready screen: {ready:?}"
            );
        }
    }

    #[test]
    fn composer_hold_probe_handles_tail_wrap_placeholder_cjk_and_collision() {
        let wired =
            "生成本周周报，汇总各个仓库的进展。\n\n[Corral run=run_abcdef123456 message=initial]";
        let probe = ComposerHoldProbe::new(wired, Some(""));
        assert!(probe.is_verifiable());
        // Scrolled composer showing only wrapped tail marker:
        assert!(probe.matches("... [Corral run=run_abc\ndef123456 message=initial]"));
        // Collapsed paste placeholder:
        assert!(probe.matches("[Pasted text #1 +42 lines]"));
        // Cleared composer:
        assert!(!probe.matches(""));

        // Short prompt colliding with OpenCode placeholder text is filtered out.
        let opencode_before = "┃ Ask anything… \"Fix broken tests\"\n┃ Build auto";
        let short_probe = ComposerHoldProbe::new("hi", Some(opencode_before));
        assert!(short_probe.head.is_none());
        assert!(short_probe.tail.is_none());
        assert!(!short_probe.matches(opencode_before));
        assert!(short_probe.matches("┃ [Pasted text #1]"));
    }

    /// Fake busy Antigravity TUI mirroring agy 1.5.30 in default `queue` mode:
    /// `Enter` parks the composer text as a follow-up above the composer;
    /// `Alt+M` (ESC m) sends it into the running turn. Writes the outcome to
    /// `out_path` as `QUEUED:<text>` or `STEERED:<text>`.
    fn host_fake_busy_antigravity(backend: &TmuxBackend, out_path: &Path, ident: &str) -> String {
        let script = r#"
import sys, tty, termios, os
out = sys.argv[1]
rule = "─" * 60
queued = []
def render(buf):
    sys.stdout.write("\x1b[2J\x1b[H")
    sys.stdout.write("Fake Antigravity\r\n⣾  Running command... 3s\r\n")
    for q in queued:
        sys.stdout.write(f"▸ {q} (alt+m to send immediately)\r\n")
    sys.stdout.write(f"{rule}\r\n> {buf}\r\n{rule}\r\nfake │ Gemini 4 Neon │ Medium │ 1k/1.0M\r\n")
    sys.stdout.flush()
def record(kind, text):
    with open(out, "a") as fh:
        fh.write(f"{kind}:{text}\n")
fd = sys.stdin.fileno()
old = termios.tcgetattr(fd)
tty.setraw(fd)
buf = ""
pending = ""
render(buf)
try:
    while True:
        data = os.read(fd, 4096).decode("utf-8", "ignore")
        if not data:
            break
        data = (pending + data).replace("\x1b[200~", "").replace("\x1b[201~", "")
        pending = ""
        i = 0
        while i < len(data):
            c = data[i]
            if c == "\x1b":
                if i + 1 >= len(data):
                    pending = c
                    break
                if data[i + 1] == "m":
                    if buf:
                        record("STEERED", buf)
                        buf = ""
                    i += 2
                    continue
                i += 1
                continue
            if c in ("\r", "\n"):
                if buf:
                    queued.append(buf)
                    record("QUEUED", buf)
                    buf = ""
            else:
                buf += c
            i += 1
        render(buf)
finally:
    termios.tcsetattr(fd, termios.TCSADRAIN, old)
"#;
        let (pane, _) = backend
            .host(
                "antigravity",
                &[
                    "python3".into(),
                    "-u".into(),
                    "-c".into(),
                    script.into(),
                    out_path.to_string_lossy().into_owned(),
                ],
                Some("/tmp"),
                &BTreeMap::new(),
                Some(ident),
            )
            .expect("host fake busy antigravity");
        pane
    }

    fn wait_for_file_line(path: &Path) -> String {
        for _ in 0..40 {
            if let Ok(s) = fs::read_to_string(path) {
                if !s.trim().is_empty() {
                    return s;
                }
            }
            thread::sleep(Duration::from_millis(50));
        }
        fs::read_to_string(path).unwrap_or_default()
    }

    #[test]
    fn busy_antigravity_steers_with_alt_m_instead_of_queueing_follow_up() {
        let root = env::temp_dir().join(format!("seshctl_agy_steer_{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&root).expect("temp dir");
        let backend = TmuxBackend::new(root.clone(), "agysteer", None);
        if !backend.available() {
            let _ = fs::remove_dir_all(root);
            return;
        }
        // Default agy settings (no `queuedMessages`) => steering key is M-m.
        let settings = root.join("agy-settings.json");
        fs::write(&settings, r#"{"model":"Gemini 4 Neon (Medium)"}"#).expect("settings");
        let key = crate::runtime::antigravity_steering_key(Some(&settings));
        assert_eq!(key, "M-m");

        let steer_out = root.join("steer.txt");
        let pane = host_fake_busy_antigravity(&backend, &steer_out, "aaaa5555");
        backend
            .submit_text_verified_with_key(&pane, "steer-probe-7781", "antigravity", true, key)
            .expect("steering submit");
        assert_eq!(
            wait_for_file_line(&steer_out).trim(),
            "STEERED:steer-probe-7781",
            "mid-turn message must reach the running turn, not the follow-up queue"
        );
        let _ = backend.close(&pane);

        // Guard the regression itself: a plain Enter submit is a queued follow-up.
        let enter_out = root.join("enter.txt");
        let pane = host_fake_busy_antigravity(&backend, &enter_out, "bbbb6666");
        backend
            .submit_text_verified(&pane, "enter-probe-7782", "antigravity", true)
            .expect("enter submit");
        assert_eq!(
            wait_for_file_line(&enter_out).trim(),
            "QUEUED:enter-probe-7782"
        );
        let _ = backend.close(&pane);

        backend.kill_server();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn submit_text_verified_waits_for_delayed_composer_and_retries_enter_even_when_bound() {
        let root = env::temp_dir().join(format!(
            "seshctl_verified_submit_{}",
            Uuid::new_v4().simple()
        ));
        fs::create_dir_all(&root).expect("temp dir");
        let socket = format!(
            "seshctl-test-verify-{}",
            &Uuid::new_v4().simple().to_string()[..8]
        );
        let backend = TmuxBackend::new(root.clone(), "verifyns", Some(ServerBinding::new(socket)));
        if !backend.available() {
            let _ = fs::remove_dir_all(root);
            return;
        }
        // Fake Pi-like TUI: starts blank for 500ms, draws composer rules, reads pasted line,
        // absorbs the FIRST Enter (leaving text in composer), and clears on the SECOND Enter.
        let script = r#"
import sys, time, tty, termios, os
rule = "─" * 60
time.sleep(0.5)
def render(buf):
    sys.stdout.write("\x1b[2J\x1b[H")
    sys.stdout.write(f"Fake Pi ready\r\n{rule}\r\n{buf}\r\n{rule}\r\nstatus │ 0 turns\r\n")
    sys.stdout.flush()
fd = sys.stdin.fileno()
old = termios.tcgetattr(fd)
tty.setraw(fd)
sys.stdout.write("\x1b[?2004h")
sys.stdout.flush()
buf = ""
enters = 0
render(buf)
try:
    while True:
        ch = os.read(fd, 4096).decode("utf-8", "ignore")
        if not ch:
            break
        # Treat text inside bracketed paste as literal input, not Enter keypresses
        if "\x1b[200~" in ch or "\x1b[201~" in ch:
            pasted = ch.replace("\x1b[200~", "").replace("\x1b[201~", "")
            buf += pasted.replace("\r", " ").replace("\n", " ")
        else:
            for c in ch:
                if c in ("\r", "\n"):
                    enters += 1
                    if enters >= 2:
                        buf = ""
                        render(buf)
                        time.sleep(2)
                        raise SystemExit(0)
                else:
                    buf += c
        render(buf)
finally:
    termios.tcsetattr(fd, termios.TCSADRAIN, old)
"#;
        let (pane, _) = backend
            .host(
                "pi",
                &["python3".into(), "-u".into(), "-c".into(), script.into()],
                Some("/tmp"),
                &BTreeMap::new(),
                Some("cccc3333"),
            )
            .expect("host delayed fake pi");

        // Immediately submit (0ms after host) — must wait for composer, paste, retry Enter, and succeed!
        backend
            .submit_text_verified(
                &pane,
                "weekly report task\n\n[Corral run=run_1234567890ab message=initial]",
                "pi",
                true,
            )
            .expect("submit_text_verified must wait for cold composer and retry Enter");

        let _ = backend.close(&pane);
        backend.kill_server();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn submit_text_verified_reports_uncertain_delivery_when_prompt_stays_stuck() {
        let root =
            env::temp_dir().join(format!("seshctl_stuck_submit_{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&root).expect("temp dir");
        let backend = TmuxBackend::new(root.clone(), "stuckns", None);
        if !backend.available() {
            let _ = fs::remove_dir_all(root);
            return;
        }
        // Fake TUI that renders pasted text inside composer rules and NEVER clears on Enter.
        let script = r#"
import sys, time, tty, termios, os
rule = "─" * 60
def render(buf):
    sys.stdout.write("\x1b[2J\x1b[H")
    sys.stdout.write(f"Fake stuck Pi\r\n{rule}\r\n{buf}\r\n{rule}\r\nstatus │ 0 turns\r\n")
    sys.stdout.flush()
fd = sys.stdin.fileno()
old = termios.tcgetattr(fd)
tty.setraw(fd)
buf = ""
render(buf)
try:
    while True:
        ch = os.read(fd, 4096).decode("utf-8", "ignore")
        if not ch:
            break
        ch = ch.replace("\x1b[200~", "").replace("\x1b[201~", "")
        for c in ch:
            if c not in ("\r", "\n"):
                buf += c
        render(buf)
finally:
    termios.tcsetattr(fd, termios.TCSADRAIN, old)
"#;
        let (pane, _) = backend
            .host(
                "pi",
                &["python3".into(), "-u".into(), "-c".into(), script.into()],
                Some("/tmp"),
                &BTreeMap::new(),
                Some("dddd4444"),
            )
            .expect("host stuck fake pi");

        let err = backend
            .submit_text_verified(&pane, "stuck-prompt-test-9999", "pi", true)
            .expect_err("stuck composer must fail with uncertain_delivery");
        assert_eq!(err.code, crate::errors::CODE_UNCERTAIN_DELIVERY);

        let _ = backend.close(&pane);
        backend.kill_server();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn submit_text_verified_allows_pi_nonempty_composer_region() {
        let root = env::temp_dir().join(format!("seshctl_pi_nonempty_{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&root).expect("temp dir");
        let backend = TmuxBackend::new(root.clone(), "pinonempty", None);
        if !backend.available() {
            let _ = fs::remove_dir_all(root);
            return;
        }
        // Fake Pi TUI whose composer region already has non-empty text (e.g. a
        // status/hint/placeholder line between horizontal rules) before submit.
        let script = r#"
import sys, time, tty, termios, os
rule = "─" * 60
def render(buf):
    sys.stdout.write("\x1b[2J\x1b[H")
    body = buf if buf else "Steering hint"
    sys.stdout.write(f"Fake Pi\r\n{rule}\r\n{body}\r\n{rule}\r\nstatus │ 1 turn\r\n")
    sys.stdout.flush()
fd = sys.stdin.fileno()
old = termios.tcgetattr(fd)
tty.setraw(fd)
buf = ""
render(buf)
try:
    while True:
        ch = os.read(fd, 4096).decode("utf-8", "ignore")
        if not ch:
            break
        ch = ch.replace("\x1b[200~", "").replace("\x1b[201~", "")
        for c in ch:
            if c in ("\r", "\n"):
                buf = ""
                render(buf)
                time.sleep(2)
                raise SystemExit(0)
            else:
                buf += c
        render(buf)
finally:
    termios.tcsetattr(fd, termios.TCSADRAIN, old)
"#;
        let (pane, _) = backend
            .host(
                "pi",
                &["python3".into(), "-u".into(), "-c".into(), script.into()],
                Some("/tmp"),
                &BTreeMap::new(),
                Some("eeee5555"),
            )
            .expect("host fake pi with nonempty composer");

        backend
            .submit_text_verified(&pane, "测试", "pi", true)
            .expect("Pi must not refuse delivery when composer region is non-empty");

        let _ = backend.close(&pane);
        backend.kill_server();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn dismissible_survey_key_matches_footer_overlays_only() {
        let agy_survey = "\
• Plug in and verify device status.\n\
\n\
How's the CLI experience so far? Help us improve:\n\
[1] Good  [2] Fine  [3] Bad  [0] Skip\n\
\n\
Codes │ Gemini 4 Neon │ High │ 831k/1.0M\n";
        assert_eq!(blocked_input_cause(Some(agy_survey)), None);
        assert_eq!(dismissible_survey_key("antigravity", agy_survey), Some("0"));
        assert_eq!(dismissible_survey_key("pi", agy_survey), None);

        // Quoted survey text buried above the bottom footer must never trigger.
        let mut quoted = String::from(
            "User quoted:\nHow's the CLI experience so far? Help us improve:\n[1] Good  [2] Fine  [3] Bad  [0] Skip\n",
        );
        for i in 0..12 {
            quoted.push_str(&format!("line {i} of later output\n"));
        }
        assert_eq!(dismissible_survey_key("antigravity", &quoted), None);

        // Security/trust/confirmation prompts must stay blocked and never auto-dismiss.
        let trust_prompt = "Do you trust the files in this folder?\nYes, proceed / No, exit\n";
        assert_eq!(
            blocked_input_cause(Some(trust_prompt)),
            Some("workspace_trust_dialog")
        );
        assert_eq!(dismissible_survey_key("antigravity", trust_prompt), None);

        // Claude Code optional session feedback survey in footer.
        let claude_survey =
            "How is Claude doing this session? (optional)\n1: Bad  2: Fine  3: Good  0: Dismiss\n";
        assert_eq!(blocked_input_cause(Some(claude_survey)), None);
        assert_eq!(dismissible_survey_key("claude", claude_survey), Some("0"));
    }

    #[test]
    fn antigravity_feedback_survey_auto_dismissed_before_submit() {
        let root = env::temp_dir().join(format!("seshctl_agy_survey_{}", Uuid::new_v4().simple()));
        fs::create_dir_all(&root).expect("temp dir");
        let backend = TmuxBackend::new(root.clone(), "agysurvey", None);
        if !backend.available() {
            let _ = fs::remove_dir_all(root);
            return;
        }
        let out_file = root.join("submitted.txt");
        let script = r#"
import sys, time, tty, termios, os

out_path = sys.argv[1]
rule = "─" * 60

def render_survey():
    sys.stdout.write("\x1b[2J\x1b[H")
    sys.stdout.write(
        "Previous assistant response.\r\n\r\n"
        "How's the CLI experience so far? Help us improve:\r\n"
        "[1] Good  [2] Fine  [3] Bad  [0] Skip\r\n\r\n"
        "Codes │ Gemini 4 Neon │ High │ 831k/1.0M\r\n"
    )
    sys.stdout.flush()

def render_composer(buf):
    sys.stdout.write("\x1b[2J\x1b[H")
    sys.stdout.write(
        "Previous assistant response.\r\n"
        f"{rule}\r\n> {buf}\r\n{rule}\r\n"
        "Codes │ Gemini 4 Neon │ High │ 831k/1.0M\r\n"
    )
    sys.stdout.flush()

fd = sys.stdin.fileno()
old = termios.tcgetattr(fd)
tty.setraw(fd)
in_survey = True
buf = ""
render_survey()
try:
    while True:
        ch = os.read(fd, 4096).decode("utf-8", "ignore")
        if not ch:
            break
        if in_survey:
            if "0" in ch:
                in_survey = False
                render_composer(buf)
            continue
        ch = ch.replace("\x1b[200~", "").replace("\x1b[201~", "")
        for c in ch:
            if c in ("\r", "\n"):
                if buf:
                    with open(out_path, "w", encoding="utf-8") as fh:
                        fh.write(buf)
                    buf = ""
                    render_composer(buf)
                    time.sleep(2)
                    raise SystemExit(0)
            else:
                buf += c
        render_composer(buf)
finally:
    termios.tcsetattr(fd, termios.TCSADRAIN, old)
"#;
        let (pane, _) = backend
            .host(
                "antigravity",
                &[
                    "python3".into(),
                    "-u".into(),
                    "-c".into(),
                    script.into(),
                    out_file.to_string_lossy().into_owned(),
                ],
                Some("/tmp"),
                &BTreeMap::new(),
                Some("eeee7777"),
            )
            .expect("host fake survey antigravity");

        backend
            .submit_text_verified(
                &pane,
                "re-fetch devices and test again",
                "antigravity",
                true,
            )
            .expect("must auto-dismiss optional survey and submit cleanly");
        assert_eq!(
            wait_for_file_line(&out_file).trim(),
            "re-fetch devices and test again",
            "dismiss key '0' must not leak into the restored composer"
        );

        let _ = backend.close(&pane);
        backend.kill_server();
        let _ = fs::remove_dir_all(root);
    }
}
