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
use crate::runtime::composer_region;

pub const DEFAULT_CALL_TIMEOUT_SECS: f64 = 10.0;
const INTERRUPT_PRESS_GAP_MS: u64 = 120;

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

/// Detect blocking interactive trust/permission prompts on a pane screen.
pub fn blocked_input_cause(raw: Option<&str>) -> Option<&'static str> {
    let text = raw?;
    let lower = text.to_lowercase();
    if lower.contains("do you trust the files in this folder")
        || lower.contains("trust this folder")
        || lower.contains("trust project folder?") && lower.contains("trust (this session only)")
        || lower.contains("yes, proceed") && lower.contains("no, exit")
    {
        return Some("workspace_trust_dialog");
    }
    None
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

    fn wait_for_owned_pi_composer(&self, pane: &str) -> Result<(), ControlError> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(screen) = self.capture(pane) {
                if let Some(cause) = blocked_input_cause(Some(&screen)) {
                    return Err(ControlError::conflict(format!(
                        "Pi input is blocked by {cause}."
                    )));
                }
                if let Some(draft) = composer_region("pi", &screen)? {
                    if draft.trim().is_empty() {
                        return Ok(());
                    }
                    return Err(ControlError::conflict(
                        "Pi's input contains a draft; refusing to overwrite it.",
                    ));
                }
            }
            if Instant::now() >= deadline {
                return Err(ControlError::conflict(
                    "Pi's input did not become ready; no prompt was sent.",
                ));
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Submit text with runtime-specific composer-region verification.
    ///
    /// Holds the per-pane input lock across the entire paste + Enter + verify
    /// sequence so concurrent callers cannot interleave prompts. Never blindly
    /// re-pastes after uncertain delivery; retries `Enter` at most once when
    /// the composer box still visibly holds the pasted snippet, and surfaces
    /// `uncertain_delivery` if the snippet remains stuck after the retry.
    pub fn submit_text_verified(
        &self,
        pane: &str,
        text: &str,
        runtime_id: &str,
        submit: bool,
    ) -> Result<(), ControlError> {
        let _guard = self.acquire_pane_lock(pane)?;
        if runtime_id == "pi" && self.binding.is_none() {
            self.wait_for_owned_pi_composer(pane)?;
        }
        self.paste_text_unlocked(pane, text)?;
        if !submit {
            return Ok(());
        }
        let needle: String = text
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or(text)
            .trim()
            .chars()
            .take(24)
            .collect();
        thread::sleep(Duration::from_millis(80));
        self.send_keys_unlocked(pane, &["Enter"])?;
        if needle.is_empty() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(120));
        if let Some(screen) = self.capture(pane) {
            if let Ok(Some(box_text)) = composer_region(runtime_id, &screen) {
                if box_text.contains(&needle) {
                    self.send_keys_unlocked(pane, &["Enter"])?;
                    thread::sleep(Duration::from_millis(120));
                    if let Some(after_retry) = self.capture(pane) {
                        if let Ok(Some(box_after)) = composer_region(runtime_id, &after_retry) {
                            if box_after.contains(&needle) {
                                return Err(ControlError::uncertain_delivery(
                                    "Submitted text remained in the runtime composer after Enter retry.",
                                ));
                            }
                        }
                    }
                }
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
}
