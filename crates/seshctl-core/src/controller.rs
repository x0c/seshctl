//! Durable session registry and `LocalController` engine.
//!
//! Mirrors Python `seshctl.controller`:
//! - `_SessionRegistry` schema (`sessions.sqlite3`, `PRAGMA user_version = 1`,
//!   same-transaction audit, read-only queries never create storage).
//! - Side-effect-free `LocalController::new(root, namespace)`.
//! - Composes `RunStore`, `TmuxBackend`, `HistoryObserver`, and `supervisor`.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use uuid::Uuid;

use crate::acp_client::{
    acp_command_for_runtime, acp_command_for_runtime_with_options, is_acp_pane,
    validate_acp_mcp_support, AcpClientProcess, AcpLiveStreamEmitter, ACP_PANE_PREFIX,
};
use crate::correlation::{own_message, project_event, wire_prompt, DEFAULT_NAMESPACE as CORR_NS};
use crate::errors::ControlError;
use crate::history::{same_native_path, verify_resume_source, HistoryObserver};
use crate::models::{
    normalize_prompt, prompt_text, ControlEvent, RunResult, RunState, SessionHandle,
};
use crate::runtime::{
    build_create_plan, build_resume_plan, check_executable, default_registry, describe_runtime,
    owned_terminal_args, CreatePlanOptions, ResumePlanOptions, ResumeSessionMapping,
};
use crate::store::{default_home, is_settled, RunStore, DEFAULT_NAMESPACE};
use crate::supervisor::observation_changes;
use crate::terminal::{PaneInputLockGuard, ServerBinding, TmuxBackend};

const SESSIONS_DB_DEFAULT: &str = "sessions.sqlite3";
const LIST_PAGE_SIZE: usize = 50;
const DEFAULT_QUEUE_TIMEOUT_SECS: f64 = 300.0;
const ACP_CONTROL_TIMEOUT_SECS: u64 = 30;
const ACP_PROMPT_TIMEOUT_SECS: u64 = 3600;

fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        Command::new("/bin/kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

const SESSIONS_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS sessions(
    id TEXT PRIMARY KEY, runtime TEXT NOT NULL, cwd TEXT NOT NULL,
    native_id TEXT, instance_id TEXT, pane TEXT, title TEXT, history_path TEXT,
    identity_evidence TEXT, status TEXT NOT NULL, actor TEXT NOT NULL,
    created_at REAL NOT NULL, updated_at REAL NOT NULL);
CREATE TABLE IF NOT EXISTS audit(
    seq INTEGER PRIMARY KEY AUTOINCREMENT, actor TEXT NOT NULL, action TEXT NOT NULL,
    target TEXT NOT NULL, timestamp REAL NOT NULL);
"#;

pub fn sessions_filename(namespace: &str) -> String {
    if namespace == DEFAULT_NAMESPACE || namespace.is_empty() {
        return SESSIONS_DB_DEFAULT.to_string();
    }
    let safe: String = namespace
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe = if safe.is_empty() { "default" } else { &safe };
    format!("sessions.{safe}.sqlite3")
}

fn now_unix_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn map_sqlite_err(err: rusqlite::Error) -> ControlError {
    ControlError::unavailable(format!("Session registry SQLite error: {err}"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRow {
    pub id: String,
    pub runtime: String,
    pub cwd: String,
    pub native_id: Option<String>,
    pub instance_id: Option<String>,
    pub pane: Option<String>,
    pub title: Option<String>,
    pub history_path: Option<String>,
    pub identity_evidence: Option<String>,
    pub status: String,
    pub actor: String,
    pub created_at: f64,
    pub updated_at: f64,
}

impl SessionRow {
    pub fn to_handle(&self) -> SessionHandle {
        SessionHandle {
            id: self.id.clone(),
            runtime: self.runtime.clone(),
            cwd: self.cwd.clone(),
            native_id: self.native_id.clone(),
            instance_id: self.instance_id.clone(),
            backend: if is_acp_pane(self.pane.as_deref()) {
                "acp".to_string()
            } else {
                "tmux".to_string()
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct SessionRegistry {
    pub root: PathBuf,
    pub path: PathBuf,
}

impl SessionRegistry {
    pub fn new(root: PathBuf, namespace: &str) -> Self {
        let path = root.join(sessions_filename(namespace));
        Self { root, path }
    }

    pub fn exists(&self) -> bool {
        self.path.is_file()
    }

    fn open_read(&self) -> Result<Connection, ControlError> {
        if !self.path.is_file() {
            return Err(
                ControlError::not_found("no controlled sessions exist yet").with_hint(
                    "Create one first: session create --runtime <runtime> --cwd <project-dir>.",
                ),
            );
        }
        let conn = Connection::open_with_flags(
            &self.path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(map_sqlite_err)?;
        conn.busy_timeout(Duration::from_secs(15))
            .map_err(map_sqlite_err)?;
        Ok(conn)
    }

    fn open_write(&self) -> Result<Connection, ControlError> {
        std::fs::create_dir_all(&self.root)
            .map_err(|e| ControlError::unavailable(format!("Cannot create session root: {e}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.root, std::fs::Permissions::from_mode(0o700));
        }
        if self
            .path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err(ControlError::conflict(
                "the session registry must not be a symlink",
            ));
        }
        let conn = Connection::open(&self.path).map_err(map_sqlite_err)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600));
        }
        conn.busy_timeout(Duration::from_secs(15))
            .map_err(map_sqlite_err)?;
        conn.execute_batch(SESSIONS_SCHEMA)
            .map_err(map_sqlite_err)?;
        let current: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(map_sqlite_err)?;
        if current > 1 {
            return Err(ControlError::new(
                "store_too_new",
                "session registry was written by a newer version",
                crate::errors::EXIT_CONFLICT,
            ));
        }
        if current < 1 {
            conn.execute_batch("PRAGMA user_version=1;")
                .map_err(map_sqlite_err)?;
        }
        conn.execute_batch("BEGIN IMMEDIATE;")
            .map_err(map_sqlite_err)?;
        Ok(conn)
    }

    fn row_from_sql(r: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRow> {
        Ok(SessionRow {
            id: r.get(0)?,
            runtime: r.get(1)?,
            cwd: r.get(2)?,
            native_id: r.get(3)?,
            instance_id: r.get(4)?,
            pane: r.get(5)?,
            title: r.get(6)?,
            history_path: r.get(7)?,
            identity_evidence: r.get(8)?,
            status: r.get(9)?,
            actor: r.get(10)?,
            created_at: r.get(11)?,
            updated_at: r.get(12)?,
        })
    }

    pub fn put(
        &self,
        mut row: SessionRow,
        actor: &str,
        action: &str,
    ) -> Result<SessionRow, ControlError> {
        let now = now_unix_f64();
        row.updated_at = now;
        let conn = self.open_write()?;
        conn.execute(
            "INSERT OR REPLACE INTO sessions(id,runtime,cwd,native_id,instance_id,pane,title,\
             history_path,identity_evidence,status,actor,created_at,updated_at)\
             VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                row.id,
                row.runtime,
                row.cwd,
                row.native_id,
                row.instance_id,
                row.pane,
                row.title,
                row.history_path,
                row.identity_evidence,
                row.status,
                actor,
                row.created_at,
                row.updated_at,
            ],
        )
        .map_err(map_sqlite_err)?;
        conn.execute(
            "INSERT INTO audit(actor,action,target,timestamp) VALUES(?,?,?,?)",
            params![actor, action, row.id, now],
        )
        .map_err(map_sqlite_err)?;
        conn.execute_batch("COMMIT;").map_err(map_sqlite_err)?;
        Ok(row)
    }

    pub fn get(&self, session_id: &str) -> Result<SessionRow, ControlError> {
        let conn = self.open_read()?;
        conn.query_row(
            "SELECT id,runtime,cwd,native_id,instance_id,pane,title,history_path,\
             identity_evidence,status,actor,created_at,updated_at FROM sessions WHERE id=?",
            params![session_id],
            Self::row_from_sql,
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => ControlError::not_found(format!(
                "unknown controlled session: {session_id}"
            ))
            .with_hint(
                "session list with the same --root/--namespace shows every session that exists.",
            ),
            other => map_sqlite_err(other),
        })
    }

    /// Resolve a session by exact `id`, exact `instance_id`, or exact
    /// `<runtime>:<native_id>` without guessing or recency fallback.
    pub fn resolve_exact(&self, target: &str) -> Result<SessionRow, ControlError> {
        let conn = self.open_read()?;
        let query_exact_id = conn.query_row(
            "SELECT id,runtime,cwd,native_id,instance_id,pane,title,history_path,\
             identity_evidence,status,actor,created_at,updated_at FROM sessions WHERE id=?",
            params![target],
            Self::row_from_sql,
        );
        match query_exact_id {
            Ok(row) => return Ok(row),
            Err(rusqlite::Error::QueryReturnedNoRows) => {}
            Err(other) => return Err(map_sqlite_err(other)),
        }

        let mut by_instance = Vec::new();
        {
            let mut stmt = conn
                .prepare(
                    "SELECT id,runtime,cwd,native_id,instance_id,pane,title,history_path,\
                     identity_evidence,status,actor,created_at,updated_at FROM sessions WHERE instance_id=?",
                )
                .map_err(map_sqlite_err)?;
            let rows = stmt
                .query_map(params![target], Self::row_from_sql)
                .map_err(map_sqlite_err)?;
            for row in rows {
                by_instance.push(row.map_err(map_sqlite_err)?);
            }
        }
        if by_instance.len() == 1 {
            return Ok(by_instance.remove(0));
        }
        if by_instance.len() > 1 {
            return Err(ControlError::conflict(format!(
                "ambiguous session instance_id: {target}"
            )));
        }

        if let Some((rt, nid)) = target.split_once(':') {
            if !rt.is_empty() && !nid.is_empty() {
                let mut by_native = Vec::new();
                {
                    let mut stmt = conn
                        .prepare(
                            "SELECT id,runtime,cwd,native_id,instance_id,pane,title,history_path,\
                             identity_evidence,status,actor,created_at,updated_at FROM sessions WHERE runtime=? AND native_id=?",
                        )
                        .map_err(map_sqlite_err)?;
                    let rows = stmt
                        .query_map(params![rt, nid], Self::row_from_sql)
                        .map_err(map_sqlite_err)?;
                    for row in rows {
                        by_native.push(row.map_err(map_sqlite_err)?);
                    }
                }
                if by_native.len() == 1 {
                    return Ok(by_native.remove(0));
                }
                if by_native.len() > 1 {
                    return Err(ControlError::conflict(format!(
                        "ambiguous native session reference: {target}"
                    )));
                }
            }
        }

        Err(
            ControlError::not_found(format!("unknown controlled session: {target}")).with_hint(
                "session list with the same --root/--namespace shows every session that exists.",
            ),
        )
    }

    pub fn list(&self, cwd: Option<&str>) -> Result<Vec<SessionRow>, ControlError> {
        if !self.exists() {
            return Ok(Vec::new());
        }
        let conn = self.open_read()?;
        let mut out = Vec::new();
        if let Some(dir) = cwd {
            let mut stmt = conn
                .prepare(
                    "SELECT id,runtime,cwd,native_id,instance_id,pane,title,history_path,\
                     identity_evidence,status,actor,created_at,updated_at FROM sessions WHERE cwd=? ORDER BY created_at",
                )
                .map_err(map_sqlite_err)?;
            let rows = stmt
                .query_map(params![dir], Self::row_from_sql)
                .map_err(map_sqlite_err)?;
            for row in rows {
                out.push(row.map_err(map_sqlite_err)?);
            }
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT id,runtime,cwd,native_id,instance_id,pane,title,history_path,\
                     identity_evidence,status,actor,created_at,updated_at FROM sessions ORDER BY created_at",
                )
                .map_err(map_sqlite_err)?;
            let rows = stmt
                .query_map([], Self::row_from_sql)
                .map_err(map_sqlite_err)?;
            for row in rows {
                out.push(row.map_err(map_sqlite_err)?);
            }
        }
        Ok(out)
    }
}

/// Core controller port shared by the CLI, best-effort engine, and ACP adapter.
pub trait SessionController: Send + Sync {
    fn capabilities(&self, runtime: &str) -> Result<Value, ControlError>;
    fn create(
        &self,
        runtime: &str,
        cwd: &str,
        model: Option<&str>,
        mcp_servers: &[Value],
        actor: &str,
    ) -> Result<SessionHandle, ControlError>;
    fn resume(
        &self,
        session_id: &str,
        cwd: Option<&str>,
        mcp_servers: &[Value],
        actor: &str,
    ) -> Result<SessionHandle, ControlError>;
    fn start_turn(
        &self,
        session_id: &str,
        prompt: &[Value],
        request_id: &str,
        on_busy: &str,
        actor: &str,
    ) -> Result<String, ControlError>;
    fn events(&self, run_id: &str, after: i64, limit: usize) -> Result<Value, ControlError>;
    fn wait(&self, run_id: &str, timeout_secs: Option<f64>) -> Result<RunResult, ControlError>;
    fn interrupt(&self, run_id: &str, actor: &str) -> Result<(), ControlError>;
    fn close_session(&self, session_id: &str, actor: &str) -> Result<(), ControlError>;
    fn list_sessions(&self, cwd: Option<&str>, cursor: Option<&str>)
        -> Result<Value, ControlError>;
    fn load_history(&self, session_id: &str) -> Result<Vec<ControlEvent>, ControlError>;
}

/// Production local controller backed by `SessionRegistry`, `RunStore`,
/// `TmuxBackend`, and in-process `HistoryObserver` (`seshkit-core`).
#[derive(Clone)]
pub struct LocalController {
    pub root: PathBuf,
    pub namespace: String,
    pub marker_namespace: String,
    pub auto_approve: bool,
    pub binding: Option<ServerBinding>,
    /// Optional explicit backend override (`"tmux"` or `"acp"`).
    /// `None` defaults to `"tmux"` on create and inherits the stored backend on resume.
    pub backend_override: Option<String>,
    /// When true, ACP turns run on an in-process background thread instead of spawning
    /// a detached `seshctl _acp-worker` subprocess (useful for unit tests).
    pub acp_in_process: bool,
}

impl LocalController {
    /// Side-effect-free constructor: performs no I/O, starts no processes,
    /// and creates no storage.
    pub fn new(root: Option<PathBuf>, namespace: Option<&str>) -> Self {
        let ns = namespace.unwrap_or(DEFAULT_NAMESPACE).to_string();
        let resolved_root = root.unwrap_or_else(|| default_home().join(&ns));
        Self {
            root: resolved_root,
            namespace: ns,
            marker_namespace: CORR_NS.to_string(),
            auto_approve: false,
            binding: None,
            backend_override: None,
            acp_in_process: false,
        }
    }

    pub fn storage_paths(&self) -> crate::storage::StoragePaths {
        crate::storage::StoragePaths::resolve(Some(self.root.clone()), Some(&self.namespace))
    }

    pub fn read_only_store(&self) -> crate::storage::ReadOnlyControlStore {
        crate::storage::ReadOnlyControlStore::from_paths(self.storage_paths())
    }

    pub fn sessions(&self) -> SessionRegistry {
        SessionRegistry::new(self.root.clone(), &self.namespace)
    }

    pub fn run_store(&self) -> Result<RunStore, ControlError> {
        RunStore::new(Some(self.root.clone()), Some(&self.namespace), None)
    }

    pub fn backend(&self) -> TmuxBackend {
        TmuxBackend::new(self.root.clone(), &self.namespace, self.binding.clone())
    }

    pub fn history(&self) -> HistoryObserver {
        HistoryObserver::new(&self.marker_namespace)
    }

    pub fn record_to_result(run_id: &str, record: &Value) -> RunResult {
        let state = match record.get("execution").and_then(Value::as_str) {
            Some("completed") => RunState::Completed,
            Some("failed") => RunState::Failed,
            Some("interrupted") => RunState::Interrupted,
            _ => RunState::Unknown,
        };
        let final_response = record
            .get("result")
            .and_then(|r| r.get("final_response"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let stop_reason = record
            .get("stop_reason")
            .and_then(Value::as_str)
            .map(str::to_string);
        let error = record.get("error").and_then(Value::as_object).cloned();
        let evidence = record
            .get("result")
            .and_then(|r| r.get("outcome_evidence"))
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_string();
        RunResult {
            run_id: run_id.to_string(),
            state,
            final_response,
            stop_reason,
            error,
            evidence,
        }
    }

    /// Evaluate `queue_timeout_at` on undispatched queued runs before admission
    /// or dispatch so an expired run never dispatches late.
    pub fn expire_queued_runs(&self, now_unix: f64) -> Result<Vec<String>, ControlError> {
        let store = self.run_store()?;
        let mut expired = Vec::new();
        for run in store.unsettled()? {
            let is_queued = run.get("delivery").and_then(Value::as_str) == Some("accepted")
                && run.get("execution").and_then(Value::as_str) == Some("queued");
            let deadline = run.get("queue_timeout_at").and_then(Value::as_f64);
            if is_queued && deadline.is_some_and(|dl| now_unix >= dl) {
                if let Some(run_id) = run.get("run_id").and_then(Value::as_str) {
                    let mut changes = Map::new();
                    changes.insert("delivery".into(), Value::String("rejected".into()));
                    changes.insert("execution".into(), Value::String("failed".into()));
                    changes.insert(
                        "error".into(),
                        json!({"code": "queue_timeout", "message": "queued run expired before dispatch"}),
                    );
                    let expected = run.get("version").and_then(Value::as_str);
                    if store
                        .update(run_id, &changes, None, expected, false, None)
                        .is_ok()
                    {
                        expired.push(run_id.to_string());
                    }
                }
            }
        }
        Ok(expired)
    }

    /// Bind a hosted session to its exact native history by proving our run
    /// marker inside `user_message` events (never guessing from cwd or mtime).
    pub fn bind_native_session(
        &self,
        session_id: &str,
        actor: &str,
    ) -> Result<Option<SessionRow>, ControlError> {
        let mut row = self.sessions().get(session_id)?;
        if row.native_id.is_some() && row.history_path.is_some() {
            return Ok(Some(row));
        }
        let store = self.run_store()?;
        let session_runs: Vec<String> = store
            .unsettled()?
            .into_iter()
            .filter(|r| r.get("session_ref").and_then(Value::as_str) == Some(session_id))
            .filter_map(|r| r.get("run_id").and_then(Value::as_str).map(str::to_string))
            .collect();
        if session_runs.is_empty() {
            return Ok(None);
        }
        // The list projection's cwd filter is textual; an alias (e.g. /tmp on macOS)
        // can differ from the canonical workspace returned by the control CLI.
        let candidates = self
            .history()
            .list_native_sessions(Some(&row.runtime), None, 30)?;
        for cand in candidates {
            let (Some(nid), Some(path_str), Some(cwd)) = (
                cand.get("id").and_then(Value::as_str),
                cand.get("history_path").and_then(Value::as_str),
                cand.get("cwd").and_then(Value::as_str),
            ) else {
                continue;
            };
            if !same_native_path(Path::new(&row.cwd), Path::new(cwd)) {
                continue;
            }
            let Ok(obs) = self
                .history()
                .read_activity(&row.runtime, nid, Path::new(path_str))
            else {
                continue;
            };
            let matched = obs.events.iter().any(|ev| {
                ev.get("type").and_then(Value::as_str) == Some("user_message")
                    && session_runs.iter().any(|rid| {
                        own_message(
                            ev.get("text").and_then(Value::as_str),
                            rid,
                            &self.marker_namespace,
                        )
                        .is_some()
                    })
            });
            if matched {
                row.native_id = Some(nid.to_string());
                row.history_path = Some(path_str.to_string());
                row.identity_evidence = Some("marker_verified".into());
                let saved = self.sessions().put(row, actor, "session.bind")?;
                return Ok(Some(saved));
            }
        }
        Ok(None)
    }

    fn session_admission_lock(&self, session_id: &str) -> Result<PaneInputLockGuard, ControlError> {
        let safe: String = session_id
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
        let path = self.root.join("locks").join(format!("session-{safe}.lock"));
        PaneInputLockGuard::acquire(&path)
    }

    fn dispatch_run_record(
        &self,
        store: &RunStore,
        row: &SessionRow,
        run_id: &str,
        text: &str,
        actor: &str,
    ) -> Result<(), ControlError> {
        if is_acp_pane(row.pane.as_deref()) {
            if self.acp_in_process {
                let ctrl = self.clone();
                let rid = run_id.to_string();
                let act = actor.to_string();
                thread::spawn(move || {
                    let _ = ctrl.execute_acp_run(&rid, &act);
                });
                return Ok(());
            }
            let exe = std::env::current_exe().map_err(|e| {
                ControlError::unavailable(format!(
                    "Cannot locate seshctl binary for ACP worker: {e}"
                ))
            })?;
            let child = Command::new(exe)
                .args([
                    "_acp-worker",
                    "--root",
                    &self.root.to_string_lossy(),
                    "--namespace",
                    &self.namespace,
                    "--run-id",
                    run_id,
                    "--actor",
                    actor,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| {
                    ControlError::unavailable(format!("Cannot spawn ACP run worker: {e}"))
                })?;
            let mut changes = Map::new();
            changes.insert("worker_pid".into(), json!(child.id()));
            let _ = store.update(run_id, &changes, Some(actor), None, false, None);
            return Ok(());
        }
        let Some(ref pane) = row.pane else {
            return Ok(());
        };
        let backend = self.backend();
        if !backend.live_owned(pane) {
            return Ok(());
        }
        let wired = wire_prompt(run_id, "initial", text, &self.marker_namespace);
        match backend.submit_text_verified(pane, &wired, &row.runtime, true) {
            Ok(()) => {
                let mut changes = Map::new();
                changes.insert("delivery".into(), Value::String("submitted".into()));
                changes.insert("execution".into(), Value::String("running".into()));
                let _ = store.update(run_id, &changes, Some(actor), None, false, None);
                Ok(())
            }
            Err(err) if err.code == crate::errors::CODE_UNCERTAIN_DELIVERY => {
                let mut changes = Map::new();
                changes.insert("delivery".into(), Value::String("uncertain".into()));
                changes.insert("execution".into(), Value::String("unknown".into()));
                changes.insert(
                    "error".into(),
                    json!({"code": err.code, "message": err.message}),
                );
                let _ = store.update(run_id, &changes, Some(actor), None, false, None);
                Err(err)
            }
            Err(err) => {
                let mut changes = Map::new();
                changes.insert("delivery".into(), Value::String("rejected".into()));
                changes.insert("execution".into(), Value::String("failed".into()));
                changes.insert(
                    "error".into(),
                    json!({"code": err.code, "message": err.message}),
                );
                let _ = store.update(run_id, &changes, Some(actor), None, false, None);
                Err(err)
            }
        }
    }

    /// Dispatch the oldest non-expired queued run for `session_id` if no active
    /// running turn currently holds the session.
    pub fn dispatch_next_queued_run(
        &self,
        session_id: &str,
        actor: &str,
    ) -> Result<Option<String>, ControlError> {
        let _lock = self.session_admission_lock(session_id)?;
        let _ = self.expire_queued_runs(now_unix_f64());
        let store = self.run_store()?;
        let unsettled: Vec<Value> = store
            .unsettled()?
            .into_iter()
            .filter(|r| r.get("session_ref").and_then(Value::as_str) == Some(session_id))
            .collect();
        let has_active = unsettled
            .iter()
            .any(|r| !matches!(r.get("execution").and_then(Value::as_str), Some("queued")));
        if has_active {
            return Ok(None);
        }
        let Some(next_queued) = unsettled.into_iter().find(|r| {
            r.get("delivery").and_then(Value::as_str) == Some("accepted")
                && r.get("execution").and_then(Value::as_str) == Some("queued")
        }) else {
            return Ok(None);
        };
        let Some(run_id) = next_queued.get("run_id").and_then(Value::as_str) else {
            return Ok(None);
        };
        let row = self.sessions().get(session_id)?;
        let raw_blocks = next_queued
            .get("spec")
            .and_then(|s| s.get("blocks"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let blocks = normalize_prompt(&raw_blocks)?;
        let text = prompt_text(&blocks);
        let _ = self.dispatch_run_record(&store, &row, run_id, &text, actor);
        Ok(Some(run_id.to_string()))
    }

    fn poll_and_settle(&self, run_id: &str) -> Result<Value, ControlError> {
        let _ = self.expire_queued_runs(now_unix_f64());
        let store = self.run_store()?;
        let record = store.get(run_id, false)?;
        if is_settled(record.get("execution").and_then(Value::as_str)) {
            return Ok(record);
        }
        if is_acp_pane(record.get("host").and_then(Value::as_str)) {
            if record.get("execution").and_then(Value::as_str) == Some("running") {
                if let Some(pid) = record.get("worker_pid").and_then(Value::as_u64) {
                    if !pid_alive(pid as u32) {
                        let latest = store.get(run_id, false)?;
                        if !is_settled(latest.get("execution").and_then(Value::as_str)) {
                            let mut changes = Map::new();
                            changes.insert("execution".into(), Value::String("unknown".into()));
                            changes.insert(
                                "error".into(),
                                json!({
                                    "code": "acp_worker_exited",
                                    "message": "ACP worker process exited before settling the run."
                                }),
                            );
                            let _ = store.update(run_id, &changes, None, None, false, None);
                        }
                        return store.get(run_id, false);
                    }
                }
            }
            return Ok(record);
        }
        if let Some(session_id) = record.get("session_ref").and_then(Value::as_str) {
            if record.get("execution").and_then(Value::as_str) == Some("queued") {
                let actor = record
                    .get("actor")
                    .and_then(Value::as_str)
                    .unwrap_or("local-user");
                let _ = self.dispatch_next_queued_run(session_id, actor);
                return store.get(run_id, false);
            }
            if let Ok(mut row) = self.sessions().get(session_id) {
                if row.native_id.is_none() || row.history_path.is_none() {
                    if let Ok(Some(bound)) = self.bind_native_session(session_id, &row.actor) {
                        row = bound;
                    }
                }
                if let (Some(native_id), Some(hist_path)) =
                    (row.native_id.as_deref(), row.history_path.as_deref())
                {
                    if let Ok(obs) =
                        self.history()
                            .read_activity(&row.runtime, native_id, Path::new(hist_path))
                    {
                        let baseline = record
                            .get("baseline_seq")
                            .and_then(Value::as_i64)
                            .unwrap_or(0);
                        let correlated =
                            self.history().correlate_observation(&obs, run_id, baseline);
                        let changes = observation_changes(&correlated, false);
                        if !changes.is_empty() {
                            let updated =
                                store.update(run_id, &changes, None, None, false, None)?;
                            if is_settled(updated.get("execution").and_then(Value::as_str)) {
                                let _ = self.dispatch_next_queued_run(session_id, &row.actor);
                            }
                            return Ok(updated);
                        }
                    }
                }
            }
        }
        Ok(record)
    }
    /// Verify an existing native runtime session via inbound ACP and register it
    /// in the local control store without creating a replacement session.
    pub fn import_acp_session(
        &self,
        runtime: &str,
        native_id: &str,
        cwd: &str,
        mcp_servers: &[Value],
        actor: &str,
    ) -> Result<SessionHandle, ControlError> {
        let argv = acp_command_for_runtime(runtime)?;
        validate_acp_mcp_support(runtime, mcp_servers)?;
        let mut proc = AcpClientProcess::spawn(runtime, &argv, cwd)?;
        let init_res = proc.initialize(Duration::from_secs(ACP_CONTROL_TIMEOUT_SECS))?;
        proc.session_resume_exact(
            native_id,
            cwd,
            mcp_servers,
            &init_res,
            Duration::from_secs(ACP_CONTROL_TIMEOUT_SECS),
        )?;
        let now = now_unix_f64();
        let session_id = format!("ses_{}", &Uuid::new_v4().simple().to_string()[..12]);
        let row = SessionRow {
            id: session_id.clone(),
            runtime: runtime.to_string(),
            cwd: cwd.to_string(),
            native_id: Some(native_id.to_string()),
            instance_id: Some(session_id),
            pane: Some(format!("{ACP_PANE_PREFIX}{runtime}")),
            title: None,
            history_path: None,
            identity_evidence: Some("acp_exact".into()),
            status: "hosted".into(),
            actor: actor.to_string(),
            created_at: now,
            updated_at: now,
        };
        let saved = self.sessions().put(row, actor, "session.resume")?;
        Ok(saved.to_handle())
    }

    /// Execute one queued/dispatched ACP run to settlement (invoked by the
    /// detached `_acp-worker` subprocess or in-process test thread).
    pub fn execute_acp_run(&self, run_id: &str, actor: &str) -> Result<(), ControlError> {
        let store = self.run_store()?;
        let record = store.get(run_id, true)?;
        if is_settled(record.get("execution").and_then(Value::as_str)) {
            return Ok(());
        }
        let session_id = record
            .get("session_ref")
            .and_then(Value::as_str)
            .ok_or_else(|| ControlError::not_found("ACP run record is missing session_ref."))?
            .to_string();
        let row = self.sessions().get(&session_id)?;
        let native_id = row.native_id.clone().ok_or_else(|| {
            ControlError::conflict("ACP session record is missing its verified native_id.")
        })?;
        let auto_approve = record
            .get("spec")
            .and_then(|s| s.get("auto_approve"))
            .and_then(Value::as_bool)
            .unwrap_or(self.auto_approve);
        let raw_blocks = record
            .get("spec")
            .and_then(|s| s.get("blocks"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        let mut running_changes = Map::new();
        running_changes.insert("delivery".into(), Value::String("submitted".into()));
        running_changes.insert("execution".into(), Value::String("running".into()));
        running_changes.insert("worker_pid".into(), json!(std::process::id()));
        let _ = store.update(run_id, &running_changes, Some(actor), None, false, None);

        let mut live_emitter = AcpLiveStreamEmitter::from_env(&row.runtime, &native_id);
        let outcome: Result<crate::acp_client::AcpPromptOutcome, ControlError> = (|| {
            let argv = acp_command_for_runtime_with_options(&row.runtime, auto_approve)?;
            let mut proc = AcpClientProcess::spawn(&row.runtime, &argv, &row.cwd)?;
            let init_res = proc.initialize(Duration::from_secs(ACP_CONTROL_TIMEOUT_SECS))?;
            proc.session_resume_exact(
                &native_id,
                &row.cwd,
                &[],
                &init_res,
                Duration::from_secs(ACP_CONTROL_TIMEOUT_SECS),
            )?;
            let mut chunk_seq: u64 = 0;
            proc.session_prompt(
                &native_id,
                &raw_blocks,
                auto_approve,
                |chunk| {
                    chunk_seq += 1;
                    live_emitter.emit_chunk(run_id, chunk);
                    let mut body = Map::new();
                    body.insert("text".into(), Value::String(chunk.to_string()));
                    body.insert("evidence".into(), Value::String("acp_stream".into()));
                    let _ = store.record_event(
                        run_id,
                        "assistant_delta",
                        &format!("acp-chunk-{chunk_seq}"),
                        body,
                    );
                },
                || {
                    store
                        .get(run_id, false)
                        .ok()
                        .and_then(|r| r.get("cancel_requested").and_then(Value::as_bool))
                        .unwrap_or(false)
                },
                Duration::from_secs(ACP_PROMPT_TIMEOUT_SECS),
            )
        })();

        let mut final_changes = Map::new();
        match outcome {
            Ok(done) => {
                live_emitter.emit_turn_completed(run_id, &done.stop_reason);
                let exec_state = if done.cancelled {
                    "interrupted"
                } else {
                    "completed"
                };
                final_changes.insert("execution".into(), Value::String(exec_state.into()));
                final_changes.insert("stop_reason".into(), Value::String(done.stop_reason));
                final_changes.insert(
                    "result".into(),
                    json!({
                        "final_response": done.final_response,
                        "outcome_evidence": "acp_prompt_response",
                    }),
                );
            }
            Err(err) => {
                live_emitter.emit_error(run_id, &err.message);
                final_changes.insert("execution".into(), Value::String("failed".into()));
                final_changes.insert(
                    "error".into(),
                    json!({"code": err.code, "message": err.message}),
                );
            }
        }
        let _ = store.update(run_id, &final_changes, Some(actor), None, false, None);
        let _ = self.dispatch_next_queued_run(&session_id, actor);
        Ok(())
    }

    fn create_acp_session(
        &self,
        runtime: &str,
        cwd: &str,
        mcp_servers: &[Value],
        actor: &str,
    ) -> Result<SessionHandle, ControlError> {
        let argv = acp_command_for_runtime(runtime)?;
        validate_acp_mcp_support(runtime, mcp_servers)?;
        let mut proc = AcpClientProcess::spawn(runtime, &argv, cwd)?;
        let _init = proc.initialize(Duration::from_secs(ACP_CONTROL_TIMEOUT_SECS))?;
        let native_id = proc.session_new(
            cwd,
            mcp_servers,
            Duration::from_secs(ACP_CONTROL_TIMEOUT_SECS),
        )?;
        let now = now_unix_f64();
        let session_id = format!("ses_{}", &Uuid::new_v4().simple().to_string()[..12]);
        let row = SessionRow {
            id: session_id.clone(),
            runtime: runtime.to_string(),
            cwd: cwd.to_string(),
            native_id: Some(native_id),
            instance_id: Some(session_id),
            pane: Some(format!("{ACP_PANE_PREFIX}{runtime}")),
            title: None,
            history_path: None,
            identity_evidence: Some("acp_exact".into()),
            status: "hosted".into(),
            actor: actor.to_string(),
            created_at: now,
            updated_at: now,
        };
        let saved = self.sessions().put(row, actor, "session.create")?;
        Ok(saved.to_handle())
    }
}

impl SessionController for LocalController {
    fn capabilities(&self, runtime: &str) -> Result<Value, ControlError> {
        let reg = default_registry();
        let profile = reg.get(runtime)?;
        serde_json::to_value(describe_runtime(profile))
            .map_err(|e| ControlError::unavailable(format!("Cannot encode capabilities: {e}")))
    }

    fn create(
        &self,
        runtime: &str,
        cwd: &str,
        model: Option<&str>,
        mcp_servers: &[Value],
        actor: &str,
    ) -> Result<SessionHandle, ControlError> {
        if self.backend_override.as_deref() == Some("acp") {
            return self.create_acp_session(runtime, cwd, mcp_servers, actor);
        }
        let plan = build_create_plan(
            runtime,
            Some(cwd),
            &CreatePlanOptions {
                model,
                auto_approve: self.auto_approve,
                mcp_servers,
                extra_args: &owned_terminal_args(runtime),
                ..Default::default()
            },
        )?;
        check_executable(&plan)?;
        let backend = self.backend();
        let ident = backend.new_ident();
        let (pane, instance_id) = backend.host(
            runtime,
            &plan.argv,
            plan.cwd.as_deref(),
            &plan.env,
            Some(&ident),
        )?;
        let now = now_unix_f64();
        let session_id = format!("ses_{}", &Uuid::new_v4().simple().to_string()[..12]);
        let row = SessionRow {
            id: session_id,
            runtime: runtime.to_string(),
            cwd: cwd.to_string(),
            native_id: None,
            instance_id,
            pane: Some(pane),
            title: None,
            history_path: None,
            identity_evidence: None,
            status: "hosted".into(),
            actor: actor.to_string(),
            created_at: now,
            updated_at: now,
        };
        let saved = self.sessions().put(row, actor, "session.create")?;
        Ok(saved.to_handle())
    }

    fn resume(
        &self,
        session_id: &str,
        cwd: Option<&str>,
        mcp_servers: &[Value],
        actor: &str,
    ) -> Result<SessionHandle, ControlError> {
        let mut row = self.sessions().resolve_exact(session_id)?;
        if let Some(requested_cwd) = cwd {
            if requested_cwd != row.cwd {
                return Err(ControlError::conflict(format!(
                    "Requested cwd {requested_cwd:?} does not match stored session cwd {:?}.",
                    row.cwd
                )));
            }
        }
        let stored_acp = is_acp_pane(row.pane.as_deref());
        if let Some(ref requested_backend) = self.backend_override {
            let wants_acp = requested_backend == "acp";
            if wants_acp != stored_acp {
                return Err(ControlError::conflict(format!(
                    "Session {} belongs to the '{}' backend and cannot be switched to '{}'.",
                    row.id,
                    if stored_acp { "acp" } else { "tmux" },
                    requested_backend
                )));
            }
        }
        if stored_acp {
            let native_id = row.native_id.as_deref().ok_or_else(|| {
                ControlError::not_found(format!(
                    "ACP session {} has no recorded native_id.",
                    row.id
                ))
            })?;
            let argv = acp_command_for_runtime(&row.runtime)?;
            let mut proc = AcpClientProcess::spawn(&row.runtime, &argv, &row.cwd)?;
            let init_res = proc.initialize(Duration::from_secs(ACP_CONTROL_TIMEOUT_SECS))?;
            proc.session_resume_exact(
                native_id,
                &row.cwd,
                mcp_servers,
                &init_res,
                Duration::from_secs(ACP_CONTROL_TIMEOUT_SECS),
            )?;
            row.status = "hosted".into();
            let saved = self.sessions().put(row, actor, "session.resume")?;
            return Ok(saved.to_handle());
        }
        let backend = self.backend();
        if let Some(ref pane) = row.pane {
            if backend.live_owned(pane) {
                return Ok(row.to_handle());
            }
        }
        verify_resume_source(
            &row.runtime,
            row.native_id.as_deref(),
            row.history_path.as_deref(),
            &row.cwd,
        )?;
        let plan = build_resume_plan(
            &row.runtime,
            &ResumeSessionMapping {
                id: row.native_id.as_deref(),
                path: row.history_path.as_deref(),
                cwd: Some(&row.cwd),
            },
            &ResumePlanOptions {
                auto_approve: self.auto_approve,
                mcp_servers,
                extra_args: &owned_terminal_args(&row.runtime),
            },
        )?;
        check_executable(&plan)?;
        let ident = backend.new_ident();
        let (pane, instance_id) = backend.host(
            &row.runtime,
            &plan.argv,
            plan.cwd.as_deref(),
            &plan.env,
            Some(&ident),
        )?;
        row.pane = Some(pane);
        row.instance_id = instance_id;
        row.status = "hosted".into();
        let saved = self.sessions().put(row, actor, "session.resume")?;
        Ok(saved.to_handle())
    }

    fn start_turn(
        &self,
        session_id: &str,
        prompt: &[Value],
        request_id: &str,
        on_busy: &str,
        actor: &str,
    ) -> Result<String, ControlError> {
        if !matches!(on_busy, "queue" | "steer" | "reject") {
            return Err(ControlError::usage(format!(
                "Unknown on_busy mode: {on_busy:?}"
            )));
        }
        let blocks = normalize_prompt(prompt)?;
        let text = prompt_text(&blocks);
        let row = self.sessions().get(session_id)?;
        let _admission_lock = self.session_admission_lock(session_id)?;
        let now = now_unix_f64();
        let _ = self.expire_queued_runs(now);
        let store = self.run_store()?;

        let active_for_target: Vec<Value> = store
            .unsettled()?
            .into_iter()
            .filter(|r| r.get("session_ref").and_then(Value::as_str) == Some(session_id))
            .collect();
        if on_busy == "reject" && !active_for_target.is_empty() {
            return Err(ControlError::conflict(format!(
                "Session {session_id} is busy with an active run (on_busy=reject)."
            )));
        }
        if on_busy == "steer" && !active_for_target.is_empty() {
            return Err(ControlError::unsupported(
                "True steering into an active turn is not supported on this backend; refusing to queue silently.",
            ));
        }

        let spec = json!({
            "session_id": session_id,
            "runtime": row.runtime,
            "blocks": blocks,
            "on_busy": on_busy,
            "backend": if is_acp_pane(row.pane.as_deref()) { "acp" } else { "tmux" },
            "auto_approve": self.auto_approve,
        });
        let mut initial = Map::new();
        initial.insert("session_ref".into(), Value::String(session_id.to_string()));
        initial.insert("runtime".into(), Value::String(row.runtime.clone()));
        initial.insert("delivery".into(), Value::String("accepted".into()));
        initial.insert("execution".into(), Value::String("queued".into()));
        if !active_for_target.is_empty() {
            initial.insert(
                "queue_timeout_at".into(),
                json!(now + DEFAULT_QUEUE_TIMEOUT_SECS),
            );
        }
        if let Some(ref pane) = row.pane {
            initial.insert("host".into(), Value::String(pane.clone()));
        }

        let (record, created) = store.create(actor, request_id, &spec, &initial)?;
        let run_id = record
            .get("run_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        if created && active_for_target.is_empty() {
            self.dispatch_run_record(&store, &row, &run_id, &text, actor)?;
        }
        Ok(run_id)
    }

    fn events(&self, run_id: &str, after: i64, limit: usize) -> Result<Value, ControlError> {
        self.run_store()?.events(run_id, after, limit)
    }

    fn wait(&self, run_id: &str, timeout_secs: Option<f64>) -> Result<RunResult, ControlError> {
        let timeout = timeout_secs.unwrap_or(300.0).max(0.0);
        let deadline = Instant::now() + Duration::from_secs_f64(timeout);
        loop {
            let record = self.poll_and_settle(run_id)?;
            if is_settled(record.get("execution").and_then(Value::as_str)) {
                return Ok(Self::record_to_result(run_id, &record));
            }
            if Instant::now() >= deadline {
                return Err(ControlError::wait_timeout(format!(
                    "Run {run_id} did not settle within {timeout}s; the work was not cancelled."
                )));
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn interrupt(&self, run_id: &str, actor: &str) -> Result<(), ControlError> {
        let store = self.run_store()?;
        let record = store.get(run_id, false)?;
        let expected = record
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let key = format!("interrupt-{}", Uuid::new_v4().simple());
        let (_msg, updated, _is_new) = store.cancel_queued(run_id, actor, &key, &expected)?;
        if is_settled(updated.get("execution").and_then(Value::as_str)) {
            return Ok(());
        }
        if is_acp_pane(record.get("host").and_then(Value::as_str)) {
            let mut changes = Map::new();
            changes.insert("cancel_requested".into(), Value::Bool(true));
            let _ = store.update(run_id, &changes, Some(actor), None, false, None);
            return Ok(());
        }
        if let Some(session_id) = record.get("session_ref").and_then(Value::as_str) {
            if let Ok(row) = self.sessions().get(session_id) {
                if let Some(ref pane) = row.pane {
                    let backend = self.backend();
                    if backend.live_owned(pane) {
                        let keys = default_registry()
                            .get(&row.runtime)
                            .map(|p| p.interrupt_keys.clone())
                            .unwrap_or_else(|_| vec!["Escape".into()]);
                        let _ = backend.interrupt(pane, &keys);
                    }
                }
            }
        }
        Ok(())
    }

    fn close_session(&self, session_id: &str, actor: &str) -> Result<(), ControlError> {
        let mut row = self.sessions().resolve_exact(session_id)?;
        let resolved_id = row.id.clone();
        if let Ok(store) = self.run_store() {
            if let Ok(unsettled) = store.unsettled() {
                for run in unsettled {
                    if run.get("session_ref").and_then(Value::as_str) == Some(resolved_id.as_str())
                    {
                        if let Some(rid) = run.get("run_id").and_then(Value::as_str) {
                            let _ = self.interrupt(rid, actor);
                        }
                    }
                }
            }
        }
        if let Some(ref pane) = row.pane {
            if !is_acp_pane(Some(pane)) {
                let backend = self.backend();
                if backend.live_owned(pane) {
                    let _ = backend.close(pane);
                }
            }
        }
        row.status = "closed".into();
        let _ = self.sessions().put(row, actor, "session.close")?;
        Ok(())
    }

    fn list_sessions(
        &self,
        cwd: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<Value, ControlError> {
        let rows = self.sessions().list(cwd)?;
        let offset: usize = cursor.and_then(|c| c.parse().ok()).unwrap_or(0);
        let slice = if offset < rows.len() {
            &rows[offset..(offset + LIST_PAGE_SIZE).min(rows.len())]
        } else {
            &[]
        };
        let next_cursor = if offset + slice.len() < rows.len() {
            Some((offset + slice.len()).to_string())
        } else {
            None
        };
        let sessions: Vec<Value> = slice
            .iter()
            .map(|r| {
                json!({
                    "id": r.id,
                    "runtime": r.runtime,
                    "cwd": r.cwd,
                    "native_id": r.native_id,
                    "instance_id": r.instance_id,
                    "status": r.status,
                })
            })
            .collect();
        Ok(json!({
            "sessions": sessions,
            "next_cursor": next_cursor,
        }))
    }

    fn load_history(&self, session_id: &str) -> Result<Vec<ControlEvent>, ControlError> {
        let row = self.sessions().get(session_id)?;
        let (Some(native_id), Some(hist_path)) =
            (row.native_id.as_deref(), row.history_path.as_deref())
        else {
            return Ok(Vec::new());
        };
        let obs = self
            .history()
            .read_activity(&row.runtime, native_id, Path::new(hist_path))?;
        let mut out = Vec::with_capacity(obs.events.len());
        for (idx, ev) in obs.events.iter().enumerate() {
            let projected = project_event(ev, None);
            let data = projected.as_object().cloned().unwrap_or_default();
            let seq = ev
                .get("seq")
                .and_then(Value::as_i64)
                .unwrap_or((idx + 1) as i64);
            let kind = ev
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("native_event")
                .to_string();
            let evidence = ev
                .get("evidence")
                .and_then(|e| e.get("origin"))
                .and_then(Value::as_str)
                .unwrap_or("native")
                .to_string();
            out.push(ControlEvent {
                seq,
                kind,
                session_id: session_id.to_string(),
                run_id: None,
                data,
                evidence,
                generation: obs.revision.clone(),
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_registry_read_only_never_creates_db() {
        let root =
            std::env::temp_dir().join(format!("seshctl_ctrl_test_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).expect("temp dir");
        let ctrl = LocalController::new(Some(root.clone()), Some("default"));
        let page = ctrl.list_sessions(None, None).expect("empty list");
        assert_eq!(page["sessions"], json!([]));
        assert!(!ctrl.sessions().exists());
        let err = ctrl.sessions().get("ses_missing").expect_err("not found");
        assert_eq!(err.code, "not_found");
        assert!(!ctrl.sessions().exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn opencode_rejects_missing_native_session_before_launch() {
        let root = std::env::temp_dir().join(format!(
            "seshctl_missing_resume_{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&root).expect("temp dir");
        let controller = LocalController::new(Some(root.clone()), Some("resume-test"));
        let row = SessionRow {
            id: "ses_local".into(),
            runtime: "opencode".into(),
            cwd: root.to_string_lossy().into_owned(),
            native_id: Some(format!("ses_{}", Uuid::new_v4().simple())),
            instance_id: None,
            pane: None,
            title: None,
            history_path: Some(root.join("missing.db").to_string_lossy().into_owned()),
            identity_evidence: Some("marker_verified".into()),
            status: "closed".into(),
            actor: "test".into(),
            created_at: 0.0,
            updated_at: 0.0,
        };
        controller
            .sessions()
            .put(row, "test", "fixture.setup")
            .expect("fixture session");
        let err = controller
            .resume("ses_local", None, &[], "test")
            .expect_err("missing source must fail before launch");
        let current = controller
            .sessions()
            .get("ses_local")
            .expect("unchanged record");
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(err.code, "not_found");
        assert!(err
            .message
            .contains("recorded native history file is missing"));
        assert!(current.pane.is_none());
        assert_eq!(current.status, "closed");
    }

    #[test]
    fn expire_queued_runs_settles_expired_before_dispatch() {
        let root =
            std::env::temp_dir().join(format!("seshctl_expire_test_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).expect("temp dir");
        let ctrl = LocalController::new(Some(root.clone()), Some("default"));
        let store = ctrl.run_store().expect("store");
        let mut initial = Map::new();
        initial.insert("session_ref".into(), Value::String("ses_1".into()));
        initial.insert("delivery".into(), Value::String("accepted".into()));
        initial.insert("execution".into(), Value::String("queued".into()));
        initial.insert("queue_timeout_at".into(), json!(1000.0));
        let (rec, _) = store
            .create("alice", "req-exp-1", &json!({"p": 1}), &initial)
            .expect("create");
        let run_id = rec["run_id"].as_str().unwrap().to_string();

        let expired = ctrl.expire_queued_runs(1001.0).expect("expire");
        assert_eq!(expired, vec![run_id.clone()]);
        let settled = store.get(&run_id, false).expect("get");
        assert_eq!(settled["delivery"], "rejected");
        assert_eq!(settled["execution"], "failed");
        assert_eq!(settled["error"]["code"], "queue_timeout");

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn resolve_exact_matches_id_instance_and_native_ref_without_guessing() {
        let root =
            std::env::temp_dir().join(format!("seshctl_resolve_test_{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&root).expect("temp dir");
        let reg = SessionRegistry::new(root.clone(), "workflow");
        let row = SessionRow {
            id: "ses_local_1".into(),
            runtime: "codex".into(),
            cwd: "/tmp/proj".into(),
            native_id: Some("native-abc".into()),
            instance_id: Some("inst_keepalive_1".into()),
            pane: None,
            title: None,
            history_path: None,
            identity_evidence: None,
            status: "closed".into(),
            actor: "wf:1:n1".into(),
            created_at: 1.0,
            updated_at: 1.0,
        };
        reg.put(row, "wf:1:n1", "fixture.setup").expect("put");

        assert_eq!(reg.resolve_exact("ses_local_1").unwrap().id, "ses_local_1");
        assert_eq!(
            reg.resolve_exact("inst_keepalive_1").unwrap().id,
            "ses_local_1"
        );
        assert_eq!(
            reg.resolve_exact("codex:native-abc").unwrap().id,
            "ses_local_1"
        );
        assert_eq!(
            reg.resolve_exact("claude:native-abc").unwrap_err().code,
            "not_found"
        );
        assert_eq!(reg.resolve_exact("missing").unwrap_err().code, "not_found");

        let _ = std::fs::remove_dir_all(root);
    }
}
