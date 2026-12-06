//! Unified storage path discovery and read-only query facade for control roots.
//!
//! Eliminates direct filename concatenation (e.g. `root.join("runs.sqlite3")` or
//! `root.join("sessions.sqlite3")`) in downstream consumers and guarantees zero
//! side effects on read-only queries (never creates directories or SQLite files).

use std::path::PathBuf;

use serde::Serialize;
use serde_json::Value;

use crate::controller::{sessions_filename, LocalController, SessionRegistry, SessionRow};
use crate::errors::ControlError;
use crate::models::RunResult;
use crate::store::{default_home, runs_filename, RunStore, DEFAULT_NAMESPACE};

/// Resolved SQLite storage paths for a `(control_root, namespace)` pair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StoragePaths {
    pub root: PathBuf,
    pub namespace: String,
    pub sessions_db: PathBuf,
    pub runs_db: PathBuf,
}

/// Read-only presence snapshot of the SQLite databases inside a control root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StorageStatus {
    pub root: PathBuf,
    pub namespace: String,
    pub sessions_db_exists: bool,
    pub runs_db_exists: bool,
    /// True when only `runs.sqlite3` exists without `sessions.sqlite3`
    /// (e.g. legacy run-only control roots).
    pub legacy_runs_only: bool,
}

impl StoragePaths {
    /// Resolve canonical paths for `sessions` and `runs` SQLite stores without
    /// touching the filesystem.
    pub fn resolve(root: Option<PathBuf>, namespace: Option<&str>) -> Self {
        let root = root.unwrap_or_else(default_home);
        let ns = namespace
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_NAMESPACE)
            .to_string();
        let sessions_db = root.join(sessions_filename(&ns));
        let runs_db = root.join(runs_filename(&ns));
        Self {
            root,
            namespace: ns,
            sessions_db,
            runs_db,
        }
    }

    /// Inspect whether the underlying SQLite files currently exist on disk.
    pub fn inspect(&self) -> StorageStatus {
        let sessions_db_exists = self.sessions_db.is_file();
        let runs_db_exists = self.runs_db.is_file();
        StorageStatus {
            root: self.root.clone(),
            namespace: self.namespace.clone(),
            sessions_db_exists,
            runs_db_exists,
            legacy_runs_only: !sessions_db_exists && runs_db_exists,
        }
    }
}

/// Explicit read-only query facade spanning both `sessions` and `runs` stores.
///
/// Safe for downstream hosts and CLIs to use directly: opening or querying
/// never spawns processes, creates directories, or initializes SQLite files.
#[derive(Debug, Clone)]
pub struct ReadOnlyControlStore {
    paths: StoragePaths,
}

impl ReadOnlyControlStore {
    pub fn open(root: Option<PathBuf>, namespace: Option<&str>) -> Self {
        Self {
            paths: StoragePaths::resolve(root, namespace),
        }
    }

    pub fn from_paths(paths: StoragePaths) -> Self {
        Self { paths }
    }

    pub fn paths(&self) -> &StoragePaths {
        &self.paths
    }

    pub fn status(&self) -> StorageStatus {
        self.paths.inspect()
    }

    fn sessions_registry(&self) -> SessionRegistry {
        SessionRegistry::new(self.paths.root.clone(), &self.paths.namespace)
    }

    fn run_store(&self) -> Result<RunStore, ControlError> {
        RunStore::new(
            Some(self.paths.root.clone()),
            Some(&self.paths.namespace),
            None,
        )
    }

    /// List managed sessions, optionally filtered by working directory.
    /// Returns an empty list if `sessions.sqlite3` does not exist.
    pub fn list_sessions(&self, cwd: Option<&str>) -> Result<Vec<SessionRow>, ControlError> {
        self.sessions_registry().list(cwd)
    }

    /// Fetch a single managed session by ID.
    pub fn get_session(&self, session_id: &str) -> Result<SessionRow, ControlError> {
        self.sessions_registry().get(session_id)
    }

    /// List runs from the run store without creating the database.
    /// Returns `(runs, total_matching_count)`.
    pub fn list_runs(
        &self,
        include_settled: bool,
        session_id: Option<&str>,
        execution: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<Value>, usize), ControlError> {
        self.run_store()?
            .list_runs(include_settled, session_id, execution, limit, offset)
    }

    /// Fetch a single run record by `run_id`.
    pub fn get_run(&self, run_id: &str) -> Result<Value, ControlError> {
        self.run_store()?.get(run_id, false)
    }

    /// Find a run by `run_id`, `request_id`, or `session_id` key.
    pub fn find_run(&self, key: &str) -> Result<Option<Value>, ControlError> {
        self.run_store()?.find(key)
    }

    /// Build a normalized `RunResult` view for a stored run.
    pub fn run_result(&self, run_id: &str) -> Result<RunResult, ControlError> {
        let record = self.get_run(run_id)?;
        Ok(LocalController::record_to_result(run_id, &record))
    }

    /// List persisted events for a run after `after` sequence id.
    pub fn run_events(
        &self,
        run_id: &str,
        after: i64,
        limit: usize,
    ) -> Result<Value, ControlError> {
        self.run_store()?.events(run_id, after, limit)
    }

    /// List persisted audit trail rows, optionally filtered by target (e.g. `run_id`).
    pub fn run_audit_trail(
        &self,
        target: Option<&str>,
        limit: usize,
    ) -> Result<Vec<Value>, ControlError> {
        self.run_store()?.audit_trail(target, limit)
    }

    /// Return all unsettled runs currently recorded in the run store.
    pub fn unsettled_runs(&self) -> Result<Vec<Value>, ControlError> {
        self.run_store()?.unsettled()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use uuid::Uuid;

    fn temp_root() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("seshctl-storage-test-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn resolve_and_readonly_queries_never_create_sqlite_files() {
        let root = temp_root();
        let store = ReadOnlyControlStore::open(Some(root.clone()), Some("default"));
        assert_eq!(store.paths().sessions_db, root.join("sessions.sqlite3"));
        assert_eq!(store.paths().runs_db, root.join("runs.sqlite3"));

        let status = store.status();
        assert!(!status.sessions_db_exists);
        assert!(!status.runs_db_exists);
        assert!(!status.legacy_runs_only);

        assert!(store.list_sessions(None).unwrap().is_empty());
        let (runs, total) = store.list_runs(true, None, None, 50, 0).unwrap();
        assert!(runs.is_empty());
        assert_eq!(total, 0);
        assert!(store.unsettled_runs().unwrap().is_empty());
        assert!(store.find_run("missing").unwrap().is_none());

        assert!(!store.paths().sessions_db.exists());
        assert!(!store.paths().runs_db.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn namespaced_paths_and_legacy_runs_only_detection() {
        let root = temp_root();
        let ns_paths = StoragePaths::resolve(Some(root.clone()), Some("work"));
        assert_eq!(ns_paths.sessions_db, root.join("sessions.work.sqlite3"));
        assert_eq!(ns_paths.runs_db, root.join("runs.work.sqlite3"));

        // Seed only runs store (no sessions.sqlite3).
        let rw = RunStore::new(Some(root.clone()), Some("default"), None).unwrap();
        let spec = serde_json::json!({
            "session_id": "sess-1",
            "runtime": "codex",
            "prompt": "hello",
        });
        let mut initial = serde_json::Map::new();
        initial.insert("session_id".into(), serde_json::json!("sess-1"));
        initial.insert("runtime".into(), serde_json::json!("codex"));
        initial.insert("execution".into(), serde_json::json!("queued"));
        let (record, created) = rw.create("tester", "req-1", &spec, &initial).unwrap();
        assert!(created);
        let run_id = record["run_id"].as_str().unwrap().to_string();

        let ro = ReadOnlyControlStore::open(Some(root.clone()), None);
        let status = ro.status();
        assert!(!status.sessions_db_exists);
        assert!(status.runs_db_exists);
        assert!(status.legacy_runs_only);

        let (runs, total) = ro.list_runs(true, None, None, 10, 0).unwrap();
        assert_eq!(total, 1);
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0]["run_id"], run_id);

        let result = ro.run_result(&run_id).unwrap();
        assert_eq!(result.run_id, run_id);
        assert!(!ro.paths().sessions_db.exists());
        let _ = fs::remove_dir_all(&root);
    }
}
