//! Standalone pure-Rust end-to-end CLI and ACP v1/v2 stdio integration tests.
//!
//! Runs independently of Python so the Rust binary remains fully verified
//! both during transition and after Python retirement.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use serde_json::{json, Value};
use uuid::Uuid;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_seshctl"))
}

fn run_cli(args: &[&str]) -> (i32, String, String) {
    let out = Command::new(bin())
        .args(args)
        .output()
        .expect("spawn seshctl");
    (
        out.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("seshctl_cli_int_{tag}_{}", Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn version_describe_and_doctor_work_readonly() {
    let (code, stdout, _) = run_cli(&["version", "--json"]);
    assert_eq!(code, 0);
    let env: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["package"], "seshctl");

    let (code, stdout, _) = run_cli(&["describe", "--json"]);
    assert_eq!(code, 0);
    let env: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(env["data"]["commands"].as_array().map(Vec::len), Some(17));

    let root = temp_dir("doctor").join("never-created");
    let (code, stdout, _) = run_cli(&["doctor", "--root", root.to_str().unwrap(), "--json"]);
    assert_eq!(code, 0);
    let env: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(env["data"]["extras"]["history"], "installed");
    assert_eq!(env["data"]["extras"]["acp"], "installed");
    assert_eq!(env["data"]["runtimes"].as_array().map(Vec::len), Some(6));
    assert!(!root.exists());
}

#[test]
fn plan_create_and_resume_cover_all_six_runtimes() {
    let proj = temp_dir("plan");
    let proj_str = proj.to_str().unwrap();
    let hist = proj.join("hist.jsonl");
    let hist_str = hist.to_str().unwrap();

    for rt in ["claude", "codex", "opencode", "cursor", "pi", "antigravity"] {
        let (code, stdout, _) = run_cli(&[
            "plan",
            "create",
            "--runtime",
            rt,
            "--cwd",
            proj_str,
            "--model",
            "m1",
            "--json",
        ]);
        assert_eq!(code, 0, "plan create failed for {rt}: {stdout}");
        let env: Value = serde_json::from_str(&stdout).expect("json");
        assert_eq!(env["data"]["status"], "planned");
        assert!(env["data"]["launch"]["argv"]
            .as_array()
            .unwrap()
            .contains(&json!("--model")));

        let (code, stdout, _) = run_cli(&[
            "plan",
            "resume",
            "--runtime",
            rt,
            "--session-id",
            "sid-1",
            "--path",
            hist_str,
            "--cwd",
            proj_str,
            "--json",
        ]);
        assert_eq!(code, 0, "plan resume failed for {rt}: {stdout}");
        let env: Value = serde_json::from_str(&stdout).expect("json");
        assert_eq!(env["data"]["status"], "planned");
    }
    let _ = std::fs::remove_dir_all(proj);
}

#[test]
fn session_and_run_dry_run_and_error_envelopes() {
    let proj = temp_dir("dryrun");
    let proj_str = proj.to_str().unwrap();

    let (code, stdout, _) = run_cli(&[
        "session",
        "create",
        "--cwd",
        proj_str,
        "--prompt",
        "hello",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(code, 0);
    let env: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(env["data"]["candidates"].as_array().map(Vec::len), Some(6));
    assert_eq!(env["data"]["prompt_chars"], 5);

    // Protected directory guard
    let (code, stdout, _) = run_cli(&[
        "session",
        "create",
        "--runtime",
        "codex",
        "--cwd",
        "/",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(code, 2);
    let env: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(env["error"]["code"], "usage_error");

    // Empty read-only session list & not-found errors
    let state_root = proj.join("state");
    let state_str = state_root.to_str().unwrap();
    let (code, stdout, _) = run_cli(&["session", "list", "--root", state_str, "--json"]);
    assert_eq!(code, 0);
    let env: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(env["data"]["returned"], 0);
    assert!(!state_root.exists());

    let (code, stdout, _) = run_cli(&[
        "run",
        "wait",
        "--root",
        state_str,
        "--run-id",
        "run_none",
        "--timeout",
        "1",
        "--json",
    ]);
    assert_eq!(code, 3);
    let env: Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(env["error"]["code"], "not_found");

    let _ = std::fs::remove_dir_all(proj);
}

#[test]
fn acp_stdio_refuses_non_mcp_and_serves_v1_and_v2() {
    let root = temp_dir("acp");
    let root_str = root.to_str().unwrap();

    // Non-MCP runtime refused with zero stdout bytes
    let (code, stdout, stderr) = run_cli(&["acp", "--runtime", "pi", "--root", root_str]);
    assert_eq!(code, 2);
    assert!(stdout.is_empty());
    assert!(stderr.contains("stdio MCP"));

    // Real stdio v2 negotiation
    let mut child = Command::new(bin())
        .args(["acp", "--runtime", "codex", "--root", root_str])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn acp");
    {
        let stdin = child.stdin.as_mut().expect("stdin");
        writeln!(
            stdin,
            "{}",
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"protocolVersion": 2, "info": {"name": "int-test", "version": "1"}, "capabilities": {}}
            })
        )
        .unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc": "2.0", "id": 2, "method": "session/list", "params": {}})
        )
        .unwrap();
    }
    let out = child.wait_with_output().expect("wait acp");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).expect("json line"))
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["result"]["protocolVersion"], 2);
    assert_eq!(
        lines[0]["result"]["capabilities"]["session"]["mcp"]["stdio"],
        json!({})
    );
    assert_eq!(lines[1]["result"]["sessions"], json!([]));

    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn run_list_status_result_and_legacy_root_readonly_compatibility() {
    let root = temp_dir("run-query");
    let root_str = root.to_str().unwrap();

    // 1. Empty root: run list succeeds read-only and never creates runs.sqlite3.
    let (code, stdout, _) = run_cli(&["run", "list", "--root", root_str, "--json"]);
    assert_eq!(code, 0);
    let env: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(env["ok"], true);
    assert_eq!(env["data"]["returned"], 0);
    assert_eq!(env["data"]["total"], 0);
    assert!(!root.join("runs.sqlite3").exists());

    // 2. Unknown run status/result returns exit 3 (not_found) without creating storage.
    let (code, stdout, _) = run_cli(&[
        "run",
        "status",
        "--root",
        root_str,
        "--run-id",
        "run_missing",
        "--json",
    ]);
    assert_eq!(code, 3);
    let env: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(env["ok"], false);
    assert_eq!(env["error"]["code"], "not_found");

    // 3. Seed a legacy Corral-style runs.sqlite3 (without sessions.sqlite3).
    let store =
        seshctl_core::store::RunStore::new(Some(root.clone()), Some("default"), None).unwrap();
    let mut running_initial = serde_json::Map::new();
    running_initial.insert("runtime".into(), json!("pi"));
    running_initial.insert("session_ref".into(), json!("pi:abc12345"));
    running_initial.insert("delivery".into(), json!("input_submitted"));
    running_initial.insert("execution".into(), json!("running"));
    let running_id = store
        .create(
            "pi:caller",
            "req-running-1",
            &json!({"prompt": "hi"}),
            &running_initial,
        )
        .unwrap()
        .0["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let mut done_initial = serde_json::Map::new();
    done_initial.insert("runtime".into(), json!("codex"));
    done_initial.insert("session_ref".into(), json!("codex:done9999"));
    done_initial.insert("delivery".into(), json!("native_recorded"));
    done_initial.insert("execution".into(), json!("completed"));
    done_initial.insert(
        "result".into(),
        json!({"final_response": "all good", "outcome_evidence": "history"}),
    );
    let done_id = store
        .create(
            "pi:caller",
            "req-done-1",
            &json!({"prompt": "bye"}),
            &done_initial,
        )
        .unwrap()
        .0["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    assert!(root.join("runs.sqlite3").exists());
    assert!(!root.join("sessions.sqlite3").exists());

    // 4. Default run list returns unsettled runs only (running_id).
    let (code, stdout, _) = run_cli(&["run", "list", "--root", root_str, "--json"]);
    assert_eq!(code, 0);
    let env: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(env["data"]["returned"], 1);
    assert_eq!(env["data"]["total"], 1);
    assert_eq!(env["data"]["runs"][0]["run_id"], running_id);

    // 5. run list --all returns both runs; --session-id filters by session_ref.
    let (code, stdout, _) = run_cli(&["run", "list", "--root", root_str, "--all", "--json"]);
    assert_eq!(code, 0);
    let env: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(env["data"]["total"], 2);

    let (code, stdout, _) = run_cli(&[
        "run",
        "list",
        "--root",
        root_str,
        "--all",
        "--session-id",
        "codex:done9999",
        "--json",
    ]);
    assert_eq!(code, 0);
    let env: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(env["data"]["returned"], 1);
    assert_eq!(env["data"]["runs"][0]["run_id"], done_id);

    // 6. run status & run result return structured envelopes.
    let (code, stdout, _) = run_cli(&[
        "run",
        "status",
        "--root",
        root_str,
        "--run-id",
        &running_id,
        "--json",
    ]);
    assert_eq!(code, 0);
    let env: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(env["data"]["run_id"], running_id);
    assert_eq!(env["data"]["settled"], false);
    assert_eq!(env["data"]["run"]["execution"], "running");

    let (code, stdout, _) = run_cli(&[
        "run", "result", "--root", root_str, "--run-id", &done_id, "--json",
    ]);
    assert_eq!(code, 0);
    let env: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(env["data"]["run_id"], done_id);
    assert_eq!(env["data"]["settled"], true);
    assert_eq!(env["data"]["result"]["state"], "completed");
    assert_eq!(env["data"]["result"]["final_response"], "all good");

    // 7. session list on runs-only root stays read-only and emits a clear note.
    let (code, stdout, _) = run_cli(&["session", "list", "--root", root_str, "--json"]);
    assert_eq!(code, 0);
    let env: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(env["data"]["returned"], 0);
    assert!(env["data"]["note"]
        .as_str()
        .unwrap_or("")
        .contains("runs.sqlite3"));
    assert!(!root.join("sessions.sqlite3").exists());

    // 8. describe exposes run list, run status, run result.
    for cmd in ["run list", "run status", "run result"] {
        let (code, stdout, _) = run_cli(&["describe", "--command", cmd, "--json"]);
        assert_eq!(code, 0, "describe failed for {cmd}");
        let env: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(env["ok"], true);
    }

    let _ = std::fs::remove_dir_all(root);
}
