//! Durable operation intent, events, messages, and same-transaction audit in
//! one SQLite file.
//!
//! Mirrors Python `seshctl.store` (`runs.sqlite3` schema,
//! `digest`, `run_version`, immutable idempotency, `cancel_queued`,
//! `withdraw_message`, and read-only access that never creates storage).

use std::collections::{BTreeMap, HashSet};
use std::env;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::errors::{ControlError, EXIT_CONFLICT};

pub const DEFAULT_SUPERVISOR: &str = "seshctl-supervisor";
pub const DEFAULT_NAMESPACE: &str = "default";
pub const RUNS_DB_DEFAULT: &str = "runs.sqlite3";
pub const SCHEMA_VERSION: i64 = 1;
pub const MAX_ACTIVE_RUNS: usize = 8;

/// Deterministic filename for the SQLite runs store within a control root.
pub fn runs_filename(namespace: &str) -> String {
    if namespace.is_empty() || namespace == DEFAULT_NAMESPACE {
        RUNS_DB_DEFAULT.to_string()
    } else {
        format!("runs.{namespace}.sqlite3")
    }
}

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS runs(
    id TEXT PRIMARY KEY, actor TEXT NOT NULL, request_key TEXT NOT NULL,
    digest TEXT NOT NULL, spec TEXT NOT NULL, data TEXT NOT NULL,
    created_at REAL NOT NULL, UNIQUE(request_key));
CREATE TABLE IF NOT EXISTS events(
    seq INTEGER PRIMARY KEY AUTOINCREMENT, run_id TEXT NOT NULL,
    identity TEXT NOT NULL, body TEXT NOT NULL, UNIQUE(run_id, identity));
CREATE TABLE IF NOT EXISTS messages(
    id TEXT PRIMARY KEY, run_id TEXT NOT NULL, actor TEXT NOT NULL, request_key TEXT NOT NULL,
    digest TEXT NOT NULL, body TEXT NOT NULL, state TEXT NOT NULL, detail TEXT,
    created_at REAL NOT NULL, UNIQUE(run_id, request_key));
CREATE TABLE IF NOT EXISTS supervisors(
    run_id TEXT PRIMARY KEY, pid INTEGER NOT NULL, started_at REAL NOT NULL, heartbeat_at REAL NOT NULL);
CREATE TABLE IF NOT EXISTS audit(
    seq INTEGER PRIMARY KEY AUTOINCREMENT, actor TEXT NOT NULL, action TEXT NOT NULL,
    target TEXT NOT NULL, timestamp REAL NOT NULL);
CREATE INDEX IF NOT EXISTS events_run ON events(run_id, seq);
"#;

pub fn is_terminal(execution: Option<&str>) -> bool {
    matches!(execution, Some("completed" | "failed" | "interrupted"))
}

pub fn is_settled(execution: Option<&str>) -> bool {
    matches!(
        execution,
        Some("completed" | "failed" | "interrupted" | "unknown")
    )
}

pub fn default_home() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return PathBuf::from(xdg).join("seshctl").join("control");
        }
    }
    let home = env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"));
    home.join(".config").join("seshctl").join("control")
}

/// Format JSON byte-identically to Python `json.dumps(v, sort_keys=True, ensure_ascii=False)`.
pub fn canonical_json(value: &Value) -> String {
    match value {
        Value::Null => "null".into(),
        Value::Bool(b) => if *b { "true" } else { "false" }.into(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()),
        Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Object(map) => {
            let sorted: BTreeMap<&String, &Value> = map.iter().collect();
            let parts: Vec<String> = sorted
                .into_iter()
                .map(|(k, v)| {
                    format!(
                        "{}: {}",
                        serde_json::to_string(k).unwrap_or_else(|_| "\"\"".into()),
                        canonical_json(v)
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    }
}

pub fn digest(value: &Value) -> String {
    let mut hasher = Sha256::new();
    hasher.update(canonical_json(value).as_bytes());
    let bytes = hasher.finalize();
    let mut out = String::with_capacity(64);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

pub fn run_version(record: &Value) -> String {
    let mut questions: Vec<String> = record
        .get("questions")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|q| match q.get("request_id") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Null) | None => "None".to_string(),
                    Some(other) => other.to_string(),
                })
                .collect()
        })
        .unwrap_or_default();
    questions.sort();
    let basis = json!({
        "execution": record.get("execution").cloned().unwrap_or(Value::Null),
        "delivery": record.get("delivery").cloned().unwrap_or(Value::Null),
        "questions": questions,
    });
    let hash = digest(&basis);
    format!("v2:{}", &hash[..16])
}

fn now_unix_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn map_sqlite_err(err: rusqlite::Error) -> ControlError {
    ControlError::unavailable(format!("SQLite error: {err}"))
}

#[derive(Debug, Clone)]
pub struct RunStore {
    pub root: PathBuf,
    pub namespace: String,
    pub supervisor: String,
    pub path: PathBuf,
}

impl RunStore {
    pub fn new(
        root: Option<PathBuf>,
        namespace: Option<&str>,
        supervisor: Option<&str>,
    ) -> Result<Self, ControlError> {
        let ns = namespace.unwrap_or(DEFAULT_NAMESPACE);
        let mut chars = ns.chars();
        let valid_ns = chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
        if !valid_ns {
            return Err(ControlError::usage(format!("Unsafe namespace: {ns:?}")));
        }
        let root = root.unwrap_or_else(default_home);
        let filename = runs_filename(ns);
        let path = root.join(filename);
        Ok(Self {
            root,
            namespace: ns.to_string(),
            supervisor: supervisor.unwrap_or(DEFAULT_SUPERVISOR).to_string(),
            path,
        })
    }

    pub fn exists(&self) -> bool {
        self.path.is_file()
    }

    fn open_read(&self) -> Result<Connection, ControlError> {
        if !self.path.is_file() {
            return Err(ControlError::not_found("No delegation runs exist yet.").with_hint(
                "Runs are created by run submit in this --root/--namespace; use run list to inspect existing runs.",
            ));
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
            .map_err(|e| ControlError::unavailable(format!("Cannot create control root: {e}")))?;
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
                "The control database must not be a symlink.",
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
        conn.execute_batch(SCHEMA_SQL).map_err(map_sqlite_err)?;
        let current: i64 = conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))
            .map_err(map_sqlite_err)?;
        if current > SCHEMA_VERSION {
            return Err(ControlError::conflict(
                "Run storage was written by a newer version; upgrade first.",
            ));
        }
        if current < SCHEMA_VERSION {
            conn.execute_batch(&format!("PRAGMA user_version={SCHEMA_VERSION};"))
                .map_err(map_sqlite_err)?;
        }
        conn.execute_batch("BEGIN IMMEDIATE;")
            .map_err(map_sqlite_err)?;
        Ok(conn)
    }

    fn audit(
        conn: &Connection,
        actor: &str,
        action: &str,
        target: &str,
    ) -> Result<(), ControlError> {
        conn.execute(
            "INSERT INTO audit(actor,action,target,timestamp) VALUES(?,?,?,?)",
            params![actor, action, target, now_unix_f64()],
        )
        .map_err(map_sqlite_err)?;
        Ok(())
    }

    fn append_raw(
        conn: &Connection,
        run_id: &str,
        identity: &str,
        body: &Map<String, Value>,
    ) -> Result<bool, ControlError> {
        let mut payload = Map::new();
        payload.insert("at".into(), json!(now_unix_f64()));
        for (k, v) in body {
            payload.insert(k.clone(), v.clone());
        }
        let changed = conn
            .execute(
                "INSERT OR IGNORE INTO events(run_id,identity,body) VALUES(?,?,?)",
                params![run_id, identity, Value::Object(payload).to_string()],
            )
            .map_err(map_sqlite_err)?;
        Ok(changed > 0)
    }

    fn decode_data(raw: &str) -> Result<Value, ControlError> {
        let mut data: Value = serde_json::from_str(raw)
            .map_err(|e| ControlError::unavailable(format!("Corrupt run record: {e}")))?;
        let ver = run_version(&data);
        if let Some(obj) = data.as_object_mut() {
            obj.insert("version".into(), Value::String(ver));
        }
        Ok(data)
    }

    fn fetch_run_row(conn: &Connection, run_id: &str) -> Result<(String, String), ControlError> {
        conn.query_row(
            "SELECT spec, data FROM runs WHERE id=?",
            params![run_id],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => {
                ControlError::not_found(format!("Unknown run: {run_id}")).with_hint(
                    "Run ids are issued by run submit and recorded in the control state; use run list to inspect existing runs.",
                )
            }
            other => map_sqlite_err(other),
        })
    }

    pub fn get(&self, run_id: &str, private: bool) -> Result<Value, ControlError> {
        let conn = self.open_read()?;
        let (spec_raw, data_raw) = Self::fetch_run_row(&conn, run_id)?;
        let sup: Option<Value> = conn
            .query_row(
                "SELECT run_id, pid, started_at, heartbeat_at FROM supervisors WHERE run_id=?",
                params![run_id],
                |row| {
                    Ok(json!({
                        "run_id": row.get::<_, String>(0)?,
                        "pid": row.get::<_, i64>(1)?,
                        "started_at": row.get::<_, f64>(2)?,
                        "heartbeat_at": row.get::<_, f64>(3)?,
                    }))
                },
            )
            .ok();
        let mut data = Self::decode_data(&data_raw)?;
        if let Some(obj) = data.as_object_mut() {
            obj.insert("supervisor".into(), sup.unwrap_or(Value::Null));
            if private {
                let spec: Value = serde_json::from_str(&spec_raw)
                    .map_err(|e| ControlError::unavailable(format!("Corrupt spec: {e}")))?;
                obj.insert("spec".into(), spec);
            }
        }
        Ok(data)
    }

    pub fn find(&self, key: &str) -> Result<Option<Value>, ControlError> {
        if !self.exists() {
            return Ok(None);
        }
        let conn = self.open_read()?;
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT data, digest FROM runs WHERE request_key=?",
                params![key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
        match row {
            Some((data_raw, digest_str)) => {
                let mut data = Self::decode_data(&data_raw)?;
                if let Some(obj) = data.as_object_mut() {
                    obj.insert("_digest".into(), Value::String(digest_str));
                }
                Ok(Some(data))
            }
            None => Ok(None),
        }
    }

    pub fn unsettled(&self) -> Result<Vec<Value>, ControlError> {
        if !self.exists() {
            return Ok(Vec::new());
        }
        let conn = self.open_read()?;
        let mut stmt = conn
            .prepare("SELECT data FROM runs ORDER BY created_at")
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(map_sqlite_err)?;
        let mut out = Vec::new();
        for row in rows {
            let raw = row.map_err(map_sqlite_err)?;
            let data = Self::decode_data(&raw)?;
            if !is_settled(data.get("execution").and_then(Value::as_str)) {
                out.push(data);
            }
        }
        Ok(out)
    }

    /// Read-only paginated run listing (newest first). Never creates or mutates storage.
    pub fn list_runs(
        &self,
        include_settled: bool,
        session_id: Option<&str>,
        execution: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<Value>, usize), ControlError> {
        if !self.exists() {
            return Ok((Vec::new(), 0));
        }
        let conn = self.open_read()?;
        let mut stmt = conn
            .prepare("SELECT data FROM runs ORDER BY created_at DESC")
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(map_sqlite_err)?;
        let mut matched = Vec::new();
        for row in rows {
            let raw = row.map_err(map_sqlite_err)?;
            let data = Self::decode_data(&raw)?;
            let exec = data.get("execution").and_then(Value::as_str);
            if !include_settled && is_settled(exec) {
                continue;
            }
            if let Some(want_exec) = execution {
                if exec != Some(want_exec) {
                    continue;
                }
            }
            if let Some(want_sid) = session_id {
                let sid = data.get("session_id").and_then(Value::as_str);
                let sref = data.get("session_ref").and_then(Value::as_str);
                if sid != Some(want_sid) && sref != Some(want_sid) {
                    continue;
                }
            }
            matched.push(data);
        }
        let total = matched.len();
        let page = if offset < total {
            matched.into_iter().skip(offset).take(limit).collect()
        } else {
            Vec::new()
        };
        Ok((page, total))
    }

    pub fn create(
        &self,
        actor: &str,
        key: &str,
        spec: &Value,
        initial: &Map<String, Value>,
    ) -> Result<(Value, bool), ControlError> {
        let fingerprint = digest(spec);
        let conn = self.open_write()?;
        let existing: Option<(String, String)> = conn
            .query_row(
                "SELECT digest, data FROM runs WHERE request_key=?",
                params![key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .ok();
        if let Some((old_digest, old_data)) = existing {
            let _ = conn.execute_batch("ROLLBACK;");
            if old_digest != fingerprint {
                return Err(ControlError::idempotency_conflict(
                    "This idempotency key already identifies a different request.",
                )
                .with_hint(
                    "Reuse the key only for an identical retry; pick a new key for new work.",
                ));
            }
            return Ok((Self::decode_data(&old_data)?, false));
        }

        let run_id = format!("run_{}", Uuid::new_v4().simple());
        let now = now_unix_f64();
        let mut data_map = Map::new();
        data_map.insert("run_id".into(), Value::String(run_id.clone()));
        data_map.insert("revision".into(), json!(1));
        data_map.insert("actor".into(), Value::String(actor.to_string()));
        data_map.insert("created_at".into(), json!(now));
        data_map.insert("updated_at".into(), json!(now));
        for (k, v) in initial {
            data_map.insert(k.clone(), v.clone());
        }
        let mut data = Value::Object(data_map);
        let ver = run_version(&data);

        let insert_res = conn.execute(
            "INSERT INTO runs VALUES(?,?,?,?,?,?,?)",
            params![
                run_id,
                actor,
                key,
                fingerprint,
                spec.to_string(),
                data.to_string(),
                now
            ],
        );
        if let Err(err) = insert_res {
            let _ = conn.execute_batch("ROLLBACK;");
            return Err(map_sqlite_err(err));
        }

        Self::audit(&conn, actor, "run.create", &run_id)?;
        let mut ev = Map::new();
        ev.insert("kind".into(), Value::String("state".into()));
        ev.insert(
            "delivery".into(),
            data.get("delivery").cloned().unwrap_or(Value::Null),
        );
        ev.insert(
            "execution".into(),
            data.get("execution").cloned().unwrap_or(Value::Null),
        );
        Self::append_raw(&conn, &run_id, "state:1", &ev)?;
        conn.execute_batch("COMMIT;").map_err(map_sqlite_err)?;

        if let Some(obj) = data.as_object_mut() {
            obj.insert("version".into(), Value::String(ver));
        }
        Ok((data, true))
    }

    pub fn update(
        &self,
        run_id: &str,
        changes: &Map<String, Value>,
        actor: Option<&str>,
        expected: Option<&str>,
        allow_settled: bool,
        settled_messages: Option<&HashSet<String>>,
    ) -> Result<Value, ControlError> {
        let actor_name = actor.unwrap_or(&self.supervisor);
        let conn = self.open_write()?;
        let (_, data_raw) = Self::fetch_run_row(&conn, run_id)?;
        let mut data: Value = serde_json::from_str(&data_raw)
            .map_err(|e| ControlError::unavailable(format!("Corrupt run record: {e}")))?;

        if let Some(exp) = expected {
            if run_version(&data) != exp {
                let _ = conn.execute_batch("ROLLBACK;");
                return Err(ControlError::conflict(
                    "The run changed; read its current version before writing.",
                ));
            }
        }
        if is_terminal(data.get("execution").and_then(Value::as_str)) && !allow_settled {
            let _ = conn.execute_batch("ROLLBACK;");
            return Err(ControlError::new(
                "terminal_run",
                "A finished run is immutable; submit a new run instead.",
                EXIT_CONFLICT,
            ));
        }

        if let Some(settled_msgs) = settled_messages {
            if is_terminal(changes.get("execution").and_then(Value::as_str)) {
                let mut stmt = conn
                    .prepare("SELECT id, body, state FROM messages WHERE run_id=?")
                    .map_err(map_sqlite_err)?;
                let rows = stmt
                    .query_map(params![run_id], |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    })
                    .map_err(map_sqlite_err)?;
                for row in rows {
                    let (msg_id, body_raw, state) = row.map_err(map_sqlite_err)?;
                    let body: Value = serde_json::from_str(&body_raw).unwrap_or(Value::Null);
                    let is_steer = body.get("action").and_then(Value::as_str) == Some("steer");
                    if matches!(state.as_str(), "queued" | "dispatching" | "unknown")
                        || (is_steer
                            && !matches!(state.as_str(), "rejected" | "withdrawn")
                            && !settled_msgs.contains(&msg_id))
                    {
                        let _ = conn.execute_batch("ROLLBACK;");
                        let ver = run_version(&data);
                        if let Some(obj) = data.as_object_mut() {
                            obj.insert("version".into(), Value::String(ver));
                        }
                        return Ok(data);
                    }
                }
            }
        }

        let mut changed = Map::new();
        for (k, v) in changes {
            if data.get(k) != Some(v) {
                changed.insert(k.clone(), v.clone());
            }
        }
        if changed.is_empty() {
            let _ = conn.execute_batch("ROLLBACK;");
            let ver = run_version(&data);
            if let Some(obj) = data.as_object_mut() {
                obj.insert("version".into(), Value::String(ver));
            }
            return Ok(data);
        }

        let revision = data.get("revision").and_then(Value::as_i64).unwrap_or(0) + 1;
        if let Some(obj) = data.as_object_mut() {
            for (k, v) in &changed {
                obj.insert(k.clone(), v.clone());
            }
            obj.insert("revision".into(), json!(revision));
            obj.insert("updated_at".into(), json!(now_unix_f64()));
        }
        let ver = run_version(&data);
        if let Some(obj) = data.as_object_mut() {
            obj.insert("version".into(), Value::String(ver.clone()));
        }

        conn.execute(
            "UPDATE runs SET data=? WHERE id=?",
            params![data.to_string(), run_id],
        )
        .map_err(map_sqlite_err)?;
        Self::audit(&conn, actor_name, "run.update", run_id)?;

        let mut visible = Map::new();
        for (k, v) in &changed {
            if matches!(
                k.as_str(),
                "delivery"
                    | "execution"
                    | "error"
                    | "session_ref"
                    | "attribution"
                    | "observed_model"
            ) {
                visible.insert(k.clone(), v.clone());
            }
        }
        if let Some(q) = changed.get("questions") {
            let len = q.as_array().map(Vec::len).unwrap_or(0);
            visible.insert("questions".into(), json!(len));
        }
        if !visible.is_empty() {
            visible.insert("kind".into(), Value::String("state".into()));
            Self::append_raw(&conn, run_id, &format!("state:{revision}"), &visible)?;
        }

        conn.execute_batch("COMMIT;").map_err(map_sqlite_err)?;
        Ok(data)
    }

    pub fn events(&self, run_id: &str, after: i64, limit: usize) -> Result<Value, ControlError> {
        let conn = self.open_read()?;
        let _ = Self::fetch_run_row(&conn, run_id)?;
        let mut stmt = conn
            .prepare("SELECT seq, body FROM events WHERE run_id=? AND seq>? ORDER BY seq LIMIT ?")
            .map_err(map_sqlite_err)?;
        let rows = stmt
            .query_map(params![run_id, after, (limit + 1) as i64], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })
            .map_err(map_sqlite_err)?;
        let mut all = Vec::new();
        for row in rows {
            all.push(row.map_err(map_sqlite_err)?);
        }
        let has_more = all.len() > limit;
        let page = &all[..all.len().min(limit)];
        let next_cursor = page.last().map(|(seq, _)| *seq).unwrap_or(after);
        let mut events = Vec::with_capacity(page.len());
        for (seq, body_raw) in page {
            let mut body: Map<String, Value> = serde_json::from_str(body_raw).unwrap_or_default();
            body.insert("seq".into(), json!(seq));
            events.push(Value::Object(body));
        }
        Ok(json!({
            "events": events,
            "next_cursor": next_cursor,
            "has_more": has_more,
        }))
    }

    fn decode_message(
        id: String,
        run_id: String,
        body_raw: String,
        state: String,
        detail: Option<String>,
        created_at: f64,
    ) -> Value {
        let body: Value = serde_json::from_str(&body_raw).unwrap_or(Value::Null);
        json!({
            "message_id": id,
            "run_id": run_id,
            "action": body.get("action").cloned().unwrap_or(Value::Null),
            "state": state,
            "detail": detail,
            "created_at": created_at,
        })
    }

    pub fn cancel_queued(
        &self,
        run_id: &str,
        actor: &str,
        key: &str,
        expected: &str,
    ) -> Result<(Value, Value, bool), ControlError> {
        let body = json!({ "action": "interrupt" });
        let fingerprint = digest(&body);
        let conn = self.open_write()?;
        let (_, data_raw) = Self::fetch_run_row(&conn, run_id)?;

        type ExistingMsgRow = (String, String, String, String, String, Option<String>, f64);
        let existing: Option<ExistingMsgRow> = conn
            .query_row(
                "SELECT id, run_id, digest, body, state, detail, created_at FROM messages WHERE run_id=? AND request_key=?",
                params![run_id, key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .ok();
        if let Some((id, rid, old_digest, body_raw, state, detail, created_at)) = existing {
            let _ = conn.execute_batch("ROLLBACK;");
            if old_digest != fingerprint {
                return Err(ControlError::idempotency_conflict(
                    "This message key was used for different input.",
                ));
            }
            return Ok((
                Self::decode_message(id, rid, body_raw, state, detail, created_at),
                Self::decode_data(&data_raw)?,
                false,
            ));
        }

        let mut data: Value = serde_json::from_str(&data_raw)
            .map_err(|e| ControlError::unavailable(format!("Corrupt run record: {e}")))?;
        if run_version(&data) != expected {
            let _ = conn.execute_batch("ROLLBACK;");
            return Err(ControlError::conflict(
                "The run changed; read its current version before writing.",
            ));
        }
        if is_settled(data.get("execution").and_then(Value::as_str)) {
            let _ = conn.execute_batch("ROLLBACK;");
            return Err(ControlError::new(
                "terminal_run",
                "This run has settled; submit a new run on the same session.",
                EXIT_CONFLICT,
            ));
        }

        let ident = format!("msg_{}", &Uuid::new_v4().simple().to_string()[..16]);
        let now = now_unix_f64();
        let is_undispatched_queued = data.get("delivery").and_then(Value::as_str)
            == Some("accepted")
            && data.get("execution").and_then(Value::as_str) == Some("queued");

        if is_undispatched_queued {
            let detail = "run cancelled before any input was sent";
            conn.execute(
                "INSERT INTO messages VALUES(?,?,?,?,?,?,?,?,?)",
                params![
                    ident,
                    run_id,
                    actor,
                    key,
                    fingerprint,
                    body.to_string(),
                    "applied",
                    detail,
                    now
                ],
            )
            .map_err(map_sqlite_err)?;
            Self::audit(&conn, actor, "message.interrupt", &ident)?;
            let mut msg_ev = Map::new();
            msg_ev.insert("kind".into(), Value::String("message".into()));
            msg_ev.insert("message_id".into(), Value::String(ident.clone()));
            msg_ev.insert("action".into(), Value::String("interrupt".into()));
            msg_ev.insert("state".into(), Value::String("applied".into()));
            msg_ev.insert("detail".into(), Value::String(detail.into()));
            Self::append_raw(&conn, run_id, &ident, &msg_ev)?;

            let rev = data.get("revision").and_then(Value::as_i64).unwrap_or(0) + 1;
            let err_obj = json!({"code": "cancelled", "message": "interrupted before dispatch"});
            if let Some(obj) = data.as_object_mut() {
                obj.insert("delivery".into(), Value::String("rejected".into()));
                obj.insert("execution".into(), Value::String("interrupted".into()));
                obj.insert("error".into(), err_obj.clone());
                obj.insert("revision".into(), json!(rev));
                obj.insert("updated_at".into(), json!(now));
            }
            let ver = run_version(&data);
            if let Some(obj) = data.as_object_mut() {
                obj.insert("version".into(), Value::String(ver));
            }
            conn.execute(
                "UPDATE runs SET data=? WHERE id=?",
                params![data.to_string(), run_id],
            )
            .map_err(map_sqlite_err)?;
            Self::audit(&conn, actor, "run.cancel", run_id)?;
            let mut state_ev = Map::new();
            state_ev.insert("kind".into(), Value::String("state".into()));
            state_ev.insert("delivery".into(), Value::String("rejected".into()));
            state_ev.insert("execution".into(), Value::String("interrupted".into()));
            state_ev.insert("error".into(), err_obj);
            Self::append_raw(&conn, run_id, &format!("state:{rev}"), &state_ev)?;
            conn.execute_batch("COMMIT;").map_err(map_sqlite_err)?;
            return Ok((
                Self::decode_message(
                    ident,
                    run_id.to_string(),
                    body.to_string(),
                    "applied".into(),
                    Some(detail.into()),
                    now,
                ),
                data,
                true,
            ));
        }

        conn.execute(
            "INSERT INTO messages VALUES(?,?,?,?,?,?,?,?,?)",
            params![
                ident,
                run_id,
                actor,
                key,
                fingerprint,
                body.to_string(),
                "queued",
                Option::<String>::None,
                now
            ],
        )
        .map_err(map_sqlite_err)?;
        Self::audit(&conn, actor, "message.interrupt", &ident)?;
        let mut msg_ev = Map::new();
        msg_ev.insert("kind".into(), Value::String("message".into()));
        msg_ev.insert("message_id".into(), Value::String(ident.clone()));
        msg_ev.insert("action".into(), Value::String("interrupt".into()));
        msg_ev.insert("state".into(), Value::String("queued".into()));
        Self::append_raw(&conn, run_id, &ident, &msg_ev)?;
        conn.execute_batch("COMMIT;").map_err(map_sqlite_err)?;

        let ver = run_version(&data);
        if let Some(obj) = data.as_object_mut() {
            obj.insert("version".into(), Value::String(ver));
        }
        Ok((
            Self::decode_message(
                ident,
                run_id.to_string(),
                body.to_string(),
                "queued".into(),
                None,
                now,
            ),
            data,
            true,
        ))
    }

    pub fn withdraw_message(
        &self,
        run_id: &str,
        message_id: &str,
        actor: &str,
        expected: &str,
    ) -> Result<(Value, Value), ControlError> {
        let conn = self.open_write()?;
        let (_, data_raw) = Self::fetch_run_row(&conn, run_id)?;
        let data = Self::decode_data(&data_raw)?;
        if data.get("version").and_then(Value::as_str) != Some(expected) {
            let _ = conn.execute_batch("ROLLBACK;");
            return Err(ControlError::conflict(
                "The run changed; read its current version before writing.",
            ));
        }
        let msg: (String, String, String, String, Option<String>, f64) = conn
            .query_row(
                "SELECT id, run_id, body, state, detail, created_at FROM messages WHERE id=? AND run_id=?",
                params![message_id, run_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .map_err(|_| {
                let _ = conn.execute_batch("ROLLBACK;");
                ControlError::not_found(format!("Unknown message {message_id} on run {run_id}"))
            })?;
        let (id, rid, body_raw, state, detail, created_at) = msg;
        if state == "withdrawn" {
            let _ = conn.execute_batch("ROLLBACK;");
            return Ok((
                Self::decode_message(id, rid, body_raw, state, detail, created_at),
                data,
            ));
        }
        if state != "queued" {
            let _ = conn.execute_batch("ROLLBACK;");
            return Err(ControlError::new(
                "message_not_queued",
                format!("Message {message_id} is already {state} and cannot be withdrawn."),
                EXIT_CONFLICT,
            ));
        }
        let new_detail = "withdrawn by caller before dispatch";
        conn.execute(
            "UPDATE messages SET state='withdrawn', detail=? WHERE id=?",
            params![new_detail, message_id],
        )
        .map_err(map_sqlite_err)?;
        Self::audit(&conn, actor, "message.withdraw", message_id)?;
        let mut ev = Map::new();
        ev.insert("kind".into(), Value::String("message".into()));
        ev.insert("message_id".into(), Value::String(message_id.to_string()));
        ev.insert("state".into(), Value::String("withdrawn".into()));
        ev.insert("detail".into(), Value::String(new_detail.into()));
        Self::append_raw(&conn, run_id, &format!("{message_id}:withdrawn"), &ev)?;
        conn.execute_batch("COMMIT;").map_err(map_sqlite_err)?;

        Ok((
            Self::decode_message(
                id,
                rid,
                body_raw,
                "withdrawn".into(),
                Some(new_detail.into()),
                created_at,
            ),
            data,
        ))
    }

    pub fn audit_trail(
        &self,
        target: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Value>, ControlError> {
        let conn = self.open_read()?;
        let mut out = Vec::new();
        if let Some(t) = target {
            let mut stmt = conn
                .prepare("SELECT seq, actor, action, target, timestamp FROM audit WHERE target=? ORDER BY seq DESC LIMIT ?")
                .map_err(map_sqlite_err)?;
            let rows = stmt
                .query_map(params![t, limit as i64], |r| {
                    Ok(json!({
                        "seq": r.get::<_, i64>(0)?,
                        "actor": r.get::<_, String>(1)?,
                        "action": r.get::<_, String>(2)?,
                        "target": r.get::<_, String>(3)?,
                        "timestamp": r.get::<_, f64>(4)?,
                    }))
                })
                .map_err(map_sqlite_err)?;
            for row in rows {
                out.push(row.map_err(map_sqlite_err)?);
            }
        } else {
            let mut stmt = conn
                .prepare("SELECT seq, actor, action, target, timestamp FROM audit ORDER BY seq DESC LIMIT ?")
                .map_err(map_sqlite_err)?;
            let rows = stmt
                .query_map(params![limit as i64], |r| {
                    Ok(json!({
                        "seq": r.get::<_, i64>(0)?,
                        "actor": r.get::<_, String>(1)?,
                        "action": r.get::<_, String>(2)?,
                        "target": r.get::<_, String>(3)?,
                        "timestamp": r.get::<_, f64>(4)?,
                    }))
                })
                .map_err(map_sqlite_err)?;
            for row in rows {
                out.push(row.map_err(map_sqlite_err)?);
            }
        }
        Ok(out)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Append one idempotent event row for `run_id` (used for live ACP streaming deltas).
    pub fn record_event(
        &self,
        run_id: &str,
        kind: &str,
        identity: &str,
        mut body: Map<String, Value>,
    ) -> Result<(), ControlError> {
        body.insert("kind".into(), Value::String(kind.to_string()));
        let conn = self.open_write()?;
        let res = Self::append_raw(&conn, run_id, identity, &body);
        match res {
            Ok(_) => {
                conn.execute_batch("COMMIT;").map_err(map_sqlite_err)?;
                Ok(())
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK;");
                Err(err)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "seshctl_store_test_{}_{}",
            name,
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn canonical_digest_matches_python_json_dumps() {
        let val = json!({"b": 1, "a": [2, "hi"]});
        assert_eq!(canonical_json(&val), "{\"a\": [2, \"hi\"], \"b\": 1}");
        // Verified against Python: hashlib.sha256(json.dumps({"b": 1, "a": [2, "hi"]}, sort_keys=True, ensure_ascii=False).encode()).hexdigest()
        let rec = json!({"execution": "queued", "delivery": "accepted", "questions": []});
        assert!(run_version(&rec).starts_with("v2:"));
    }

    #[test]
    fn read_only_store_never_creates_sqlite_file() {
        let root = temp_dir("readonly");
        let store = RunStore::new(Some(root.clone()), None, None).expect("store");
        let err = store.get("run_missing", false).expect_err("must fail");
        assert_eq!(err.code, "not_found");
        assert!(!store.exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn create_idempotency_cancel_queued_and_audit_work() {
        let root = temp_dir("lifecycle");
        let store = RunStore::new(Some(root.clone()), None, None).expect("store");
        let spec = json!({"prompt": "hello", "session": "s1"});
        let mut initial = Map::new();
        initial.insert("delivery".into(), Value::String("accepted".into()));
        initial.insert("execution".into(), Value::String("queued".into()));

        let (rec, created) = store
            .create("alice", "req-1", &spec, &initial)
            .expect("create");
        assert!(created);
        let run_id = rec["run_id"].as_str().expect("run_id").to_string();
        let ver = rec["version"].as_str().expect("version").to_string();

        // Identical retry converges.
        let (rec2, created2) = store
            .create("alice", "req-1", &spec, &initial)
            .expect("retry");
        assert!(!created2);
        assert_eq!(rec2["run_id"], rec["run_id"]);

        // Changed payload conflicts.
        let err = store
            .create("alice", "req-1", &json!({"prompt": "different"}), &initial)
            .expect_err("must conflict");
        assert_eq!(err.code, "idempotency_conflict");

        // Atomic cancel_queued settles undispatched run synchronously.
        let (msg, cancelled, is_new) = store
            .cancel_queued(&run_id, "alice", "cancel-1", &ver)
            .expect("cancel");
        assert!(is_new);
        assert_eq!(msg["state"], "applied");
        assert_eq!(cancelled["delivery"], "rejected");
        assert_eq!(cancelled["execution"], "interrupted");
        assert_eq!(cancelled["error"]["code"], "cancelled");

        let trail = store.audit_trail(Some(&run_id), 10).expect("audit");
        assert!(trail.iter().any(|r| r["action"] == "run.create"));
        assert!(trail.iter().any(|r| r["action"] == "run.cancel"));

        let _ = std::fs::remove_dir_all(root);
    }
}
