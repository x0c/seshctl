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

#[cfg(unix)]
#[test]
fn pi_cold_owned_pane_delivers_once_and_binds_native_history() {
    use std::os::unix::fs::PermissionsExt;

    if !Command::new("tmux")
        .arg("-V")
        .output()
        .is_ok_and(|out| out.status.success())
    {
        eprintln!("tmux unavailable; skipping hosted Pi fixture");
        return;
    }
    // AF_UNIX socket names must be short even under macOS's long TMPDIR.
    let root = PathBuf::from("/tmp").join(format!("sctl-{}", Uuid::new_v4().simple()));
    std::fs::create_dir(&root).unwrap();
    let home = root.join("home");
    let workspace = root.join("workspace");
    let shims = root.join("bin");
    let state = root.join("state");
    let session_dir = home.join(".pi/agent/sessions/cold-test");
    let socket = seshctl_core::terminal::socket_name_for(Some(&state), "cold");
    struct Cleanup {
        root: PathBuf,
        socket: String,
    }
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = Command::new("tmux")
                .env("TMUX_TMPDIR", &self.root)
                .args(["-L", &self.socket, "kill-server"])
                .output();
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }
    let _cleanup = Cleanup {
        root: root.clone(),
        socket: socket.clone(),
    };
    for dir in [&home, &workspace, &shims, &session_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let history = session_dir.join("synthetic.jsonl");
    let pi = shims.join("pi");
    std::fs::write(&pi, r#"#!/bin/sh
set -eu
[ "$#" -eq 2 ] && [ "$1" = --tui-mode ] && [ "$2" = regular ] || exit 27
stty -echo
sleep 0.3
rule='────────────────────────────────────────'
printf '%s\n\n%s\n' "$rule" "$rule"
IFS= read -r prompt
IFS= read -r blank
IFS= read -r marker
[ "$prompt" = 'isolated Pi fixture' ] && [ -z "$blank" ] || exit 28
case "$marker" in '[session-control run='*' message=initial]') ;; *) exit 29 ;; esac
printf '%s\n' "$TEST_PI_HEADER" > "$TEST_PI_HISTORY"
printf '{"type":"message","id":"u1","parentId":null,"timestamp":"2026-12-11T02:00:01Z","message":{"role":"user","content":"%s\\n\\n%s"}}\n' "$prompt" "$marker" >> "$TEST_PI_HISTORY"
printf '%s\n' '{"type":"message","id":"a1","parentId":"u1","timestamp":"2026-12-11T02:00:02Z","message":{"role":"assistant","content":[{"type":"text","text":"fixture response"}],"stopReason":"stop"}}' >> "$TEST_PI_HISTORY"
while IFS= read -r _; do :; done
"#).unwrap();
    std::fs::set_permissions(&pi, std::fs::Permissions::from_mode(0o700)).unwrap();
    let search_path = std::env::join_paths(
        std::iter::once(shims).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let header = json!({"type":"session","version":3,"id":"fixture-pi", "cwd":workspace, "timestamp":"2026-12-11T02:00:00Z"});
    let call = |args: &[&str]| {
        let out = Command::new(bin())
            .args(args)
            .args([
                "--root",
                state.to_str().unwrap(),
                "--namespace",
                "cold",
                "--json",
            ])
            .env("HOME", &home)
            .env("PATH", &search_path)
            .env("TMUX_TMPDIR", &root)
            .env("PI_CODING_AGENT_DIR", home.join(".pi/agent"))
            .env_remove("PI_CODING_AGENT_SESSION_DIR")
            .env("XDG_CACHE_HOME", home.join("cache"))
            .env("TEST_PI_HEADER", header.to_string())
            .env("TEST_PI_HISTORY", &history)
            .output()
            .unwrap();
        let value: Value = serde_json::from_slice(&out.stdout).expect("JSON envelope");
        if !out.status.success() {
            let pane = Command::new("tmux")
                .env("TMUX_TMPDIR", &root)
                .args(["-L", &socket, "capture-pane", "-p", "-S", "-100"])
                .output()
                .unwrap();
            panic!(
                "CLI failed: {value}; screen={:?}; history={:?}",
                String::from_utf8_lossy(&pane.stdout),
                std::fs::read_to_string(&history)
            );
        }
        value["data"].clone()
    };
    let created = call(&[
        "session",
        "create",
        "--runtime",
        "pi",
        "--cwd",
        workspace.to_str().unwrap(),
    ]);
    let sid = created["session"]["id"].as_str().unwrap();
    let submit = [
        "run",
        "submit",
        "--session-id",
        sid,
        "--prompt",
        "isolated Pi fixture",
        "--request-id",
        "only-once",
    ];
    let receipt = call(&submit);
    let run_id = receipt["run"]["run_id"].as_str().unwrap();
    assert_eq!(call(&submit)["run"]["run_id"], run_id);
    let settled = call(&["run", "wait", "--run-id", run_id, "--timeout", "5"]);
    assert_eq!(settled["run"]["state"], "completed");
    assert_eq!(settled["run"]["final_response"], "fixture response");
    let listed = call(&["session", "list"]);
    assert_eq!(listed["sessions"][0]["native_id"], "fixture-pi");
    call(&["session", "close", "--session-id", sid]);
    assert!(history.is_file());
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

#[test]
fn session_create_dry_run_respects_auto_approve_and_actor_flag() {
    let proj = temp_dir("auto_approve");
    let proj_str = proj.to_str().unwrap();

    let (code, stdout, _) = run_cli(&[
        "session",
        "create",
        "--runtime",
        "codex",
        "--cwd",
        proj_str,
        "--actor",
        "workflow:wf_1:node_1",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(code, 0, "default dry-run failed: {stdout}");
    let env: Value = serde_json::from_str(&stdout).unwrap();
    let argv_default = env["data"]["launch"]["argv"].as_array().unwrap();
    assert!(!argv_default.contains(&json!("--dangerously-bypass-approvals-and-sandbox")));

    let (code, stdout, _) = run_cli(&[
        "session",
        "create",
        "--runtime",
        "codex",
        "--cwd",
        proj_str,
        "--actor",
        "workflow:wf_1:node_1",
        "--auto-approve",
        "--dry-run",
        "--json",
    ]);
    assert_eq!(code, 0, "auto-approve dry-run failed: {stdout}");
    let env: Value = serde_json::from_str(&stdout).unwrap();
    let argv_auto = env["data"]["launch"]["argv"].as_array().unwrap();
    assert!(argv_auto.contains(&json!("--dangerously-bypass-approvals-and-sandbox")));

    // Invalid actor (whitespace) must be rejected with usage_error.
    let (code, stdout, _) = run_cli(&[
        "session",
        "create",
        "--runtime",
        "codex",
        "--cwd",
        proj_str,
        "--actor",
        "bad actor",
        "--dry-run",
        "--json",
    ]);
    assert_ne!(code, 0);
    let env: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(env["error"]["code"], "usage_error");

    let _ = std::fs::remove_dir_all(proj);
}

#[cfg(unix)]
#[test]
fn inbound_acp_opencode_lifecycle_resume_cancel_permissions_and_fail_closed() {
    use std::os::unix::fs::PermissionsExt;

    let root = temp_dir("acp_inbound");
    let proj = root.join("proj");
    std::fs::create_dir_all(&proj).expect("proj dir");
    let state_file = root.join("fake_acp_state.json");
    let script = root.join("fake_acp_server.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, os, sys, time
from pathlib import Path

state_path = Path(os.environ["FAKE_ACP_STATE"])
def load_state():
    if state_path.exists():
        return json.loads(state_path.read_text())
    return {"sessions": {}, "permissions": []}

def save_state(st):
    state_path.write_text(json.dumps(st))

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": 1,
            "agentCapabilities": {"sessionCapabilities": {"resume": {}}},
        }})
    elif method == "session/new":
        st = load_state()
        sid = "ses_acp_fake_1"
        st["sessions"][sid] = {"cwd": params.get("cwd"), "history": []}
        save_state(st)
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": sid}})
    elif method in ("session/resume", "session/load"):
        st = load_state()
        sid = params.get("sessionId")
        if sid not in st["sessions"]:
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32002, "message": f"Session not found: {sid}"}})
        else:
            send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": sid}})
    elif method == "session/prompt":
        st = load_state()
        sid = params.get("sessionId")
        prompt_text = " ".join(b.get("text", "") for b in params.get("prompt", []) if isinstance(b, dict))
        # Emit non-JSON stdout noise to verify SeshCtl ignores it.
        sys.stdout.write("WARN: diagnostic noise not JSON\n")
        sys.stdout.flush()
        if "ASK_PERM" in prompt_text:
            send({"jsonrpc": "2.0", "id": 9001, "method": "session/request_permission", "params": {
                "options": [
                    {"optionId": "opt_allow", "kind": "allow_once"},
                    {"optionId": "opt_reject", "kind": "reject_once"},
                ]
            }})
            reply = json.loads(sys.stdin.readline())
            choice = reply.get("result", {}).get("outcome", {}).get("optionId", "none")
            st["permissions"].append(choice)
            save_state(st)
            send({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"PERM={choice}"}},
            }})
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
        elif "SLOW_CANCEL" in prompt_text:
            cancelled = False
            start = time.monotonic()
            import select
            while time.monotonic() - start < 4.0:
                rlist, _, _ = select.select([sys.stdin], [], [], 0.05)
                if rlist:
                    nxt = sys.stdin.readline().strip()
                    if nxt and json.loads(nxt).get("method") == "session/cancel":
                        cancelled = True
                        break
            if cancelled:
                send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "cancelled"}})
            else:
                send({"jsonrpc": "2.0", "method": "session/update", "params": {
                    "sessionId": sid,
                    "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "LATE_AFTER_CANCEL"}},
                }})
                send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
        else:
            prev = st["sessions"][sid]["history"]
            has_old = any("TOKEN_ALPHA" in h for h in prev)
            prev.append(prompt_text)
            save_state(st)
            reply_text = "RECALL_OK" if ("RECALL" in prompt_text and has_old) else f"ECHO:{prompt_text}"
            send({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": reply_text}},
            }})
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#,
    )
    .expect("write fake acp script");
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let run_acp = |args: &[&str]| -> (i32, String, String) {
        let out = Command::new(bin())
            .args(args)
            .env("SESHCTL_ACP_CMD_OPENCODE", script.to_str().unwrap())
            .env("FAKE_ACP_STATE", state_file.to_str().unwrap())
            .output()
            .expect("spawn seshctl");
        (
            out.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    };

    let root_str = root.to_str().unwrap();
    let proj_str = proj.to_str().unwrap();

    // 1. Login-gated runtime (cursor) remains honestly unsupported until authenticated verification passes.
    let (code, stdout, _) = run_acp(&[
        "session",
        "create",
        "--root",
        root_str,
        "--backend",
        "acp",
        "--runtime",
        "cursor",
        "--cwd",
        proj_str,
        "--json",
    ]);
    assert_ne!(code, 0, "cursor should remain gated");
    let env: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(env["error"]["code"], "unsupported");

    // 2. Create OpenCode ACP session.
    let (code, stdout, stderr) = run_acp(&[
        "session",
        "create",
        "--root",
        root_str,
        "--backend",
        "acp",
        "--runtime",
        "opencode",
        "--cwd",
        proj_str,
        "--actor",
        "wf:acp:1",
        "--json",
    ]);
    assert_eq!(code, 0, "create failed: {stdout} {stderr}");
    let env: Value = serde_json::from_str(&stdout).unwrap();
    let sid = env["data"]["session"]["id"].as_str().unwrap().to_string();
    assert_eq!(env["data"]["session"]["backend"], "acp");
    assert_eq!(env["data"]["session"]["native_id"], "ses_acp_fake_1");

    // 3. Cannot switch ACP session to tmux backend.
    let (code, stdout, _) = run_acp(&[
        "session",
        "resume",
        "--root",
        root_str,
        "--backend",
        "tmux",
        "--session-id",
        &sid,
        "--json",
    ]);
    assert_ne!(code, 0);
    let env: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(env["error"]["code"], "conflict");

    // 4. Missing native ID fails closed without creating a session.
    let (code, stdout, _) = run_acp(&[
        "session",
        "resume",
        "--root",
        root_str,
        "--backend",
        "acp",
        "--runtime",
        "opencode",
        "--session-id",
        "ses_does_not_exist",
        "--cwd",
        proj_str,
        "--json",
    ]);
    assert_ne!(code, 0);
    let env: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(env["error"]["code"], "not_found");

    // 5. Turn 1 + idempotency + Turn 2 cross-process context recall.
    let (code, stdout, _) = run_acp(&[
        "run",
        "submit",
        "--root",
        root_str,
        "--session-id",
        &sid,
        "--prompt",
        "TOKEN_ALPHA",
        "--request-id",
        "req-acp-1",
        "--actor",
        "wf:acp:1",
        "--json",
    ]);
    assert_eq!(code, 0, "submit1 failed: {stdout}");
    let run1 = serde_json::from_str::<Value>(&stdout).unwrap()["data"]["run"]["run_id"]
        .as_str()
        .unwrap()
        .to_string();

    let (code, stdout, _) = run_acp(&[
        "run",
        "wait",
        "--root",
        root_str,
        "--run-id",
        &run1,
        "--timeout",
        "10",
        "--json",
    ]);
    assert_eq!(code, 0, "wait1 failed: {stdout}");
    let wait1: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(wait1["data"]["run"]["state"], "completed");
    assert_eq!(wait1["data"]["run"]["final_response"], "ECHO:TOKEN_ALPHA");
    assert_eq!(wait1["data"]["run"]["evidence"], "acp_prompt_response");

    // Duplicate request_id returns identical run_id.
    let (code, stdout, _) = run_acp(&[
        "run",
        "submit",
        "--root",
        root_str,
        "--session-id",
        &sid,
        "--prompt",
        "TOKEN_ALPHA",
        "--request-id",
        "req-acp-1",
        "--actor",
        "wf:acp:1",
        "--json",
    ]);
    assert_eq!(code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&stdout).unwrap()["data"]["run"]["run_id"],
        run1
    );

    // Turn 2 recalls TOKEN_ALPHA across a fresh ACP child process.
    let (code, stdout, _) = run_acp(&[
        "run",
        "submit",
        "--root",
        root_str,
        "--session-id",
        &sid,
        "--prompt",
        "RECALL",
        "--request-id",
        "req-acp-2",
        "--actor",
        "wf:acp:1",
        "--json",
    ]);
    assert_eq!(code, 0);
    let run2 = serde_json::from_str::<Value>(&stdout).unwrap()["data"]["run"]["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    let (code, stdout, _) = run_acp(&[
        "run",
        "wait",
        "--root",
        root_str,
        "--run-id",
        &run2,
        "--timeout",
        "10",
        "--json",
    ]);
    assert_eq!(code, 0);
    let wait2: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(wait2["data"]["run"]["state"], "completed");
    assert_eq!(wait2["data"]["run"]["final_response"], "RECALL_OK");

    // 6. Permission policy: default rejects, --auto-approve allows.
    for (req_id, auto_approve, expected_choice) in [
        ("req-perm-deny", false, "PERM=opt_reject"),
        ("req-perm-allow", true, "PERM=opt_allow"),
    ] {
        let mut submit_args = vec![
            "run",
            "submit",
            "--root",
            root_str,
            "--session-id",
            &sid,
            "--prompt",
            "ASK_PERM",
            "--request-id",
            req_id,
            "--json",
        ];
        if auto_approve {
            submit_args.push("--auto-approve");
        }
        let (code, stdout, _) = run_acp(&submit_args);
        assert_eq!(code, 0);
        let rid = serde_json::from_str::<Value>(&stdout).unwrap()["data"]["run"]["run_id"]
            .as_str()
            .unwrap()
            .to_string();
        let (code, stdout, _) = run_acp(&[
            "run",
            "wait",
            "--root",
            root_str,
            "--run-id",
            &rid,
            "--timeout",
            "10",
            "--json",
        ]);
        assert_eq!(code, 0);
        let w: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(w["data"]["run"]["final_response"], expected_choice);
    }

    // 7. Interrupt sends session/cancel and suppresses late output.
    let (code, stdout, _) = run_acp(&[
        "run",
        "submit",
        "--root",
        root_str,
        "--session-id",
        &sid,
        "--prompt",
        "SLOW_CANCEL",
        "--request-id",
        "req-acp-cancel",
        "--json",
    ]);
    assert_eq!(code, 0);
    let run_cancel = serde_json::from_str::<Value>(&stdout).unwrap()["data"]["run"]["run_id"]
        .as_str()
        .unwrap()
        .to_string();
    std::thread::sleep(std::time::Duration::from_millis(250));
    let (code, _, _) = run_acp(&[
        "run",
        "interrupt",
        "--root",
        root_str,
        "--run-id",
        &run_cancel,
        "--actor",
        "wf:acp:1",
        "--json",
    ]);
    assert_eq!(code, 0);
    let (code, stdout, _) = run_acp(&[
        "run",
        "wait",
        "--root",
        root_str,
        "--run-id",
        &run_cancel,
        "--timeout",
        "10",
        "--json",
    ]);
    assert_eq!(code, 0);
    let wc: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(wc["data"]["run"]["state"], "interrupted");
    assert_ne!(
        wc["data"]["run"]["final_response"].as_str().unwrap_or(""),
        "LATE_AFTER_CANCEL"
    );

    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn inbound_acp_wave2a_codex_claude_pi_capabilities_and_banner_filtering() {
    use std::os::unix::fs::PermissionsExt;

    let root = temp_dir("acp_wave2a");
    let proj = root.join("proj");
    std::fs::create_dir_all(&proj).expect("proj dir");
    let script = root.join("fake_wave2a_acp.py");
    std::fs::write(
        &script,
        r#"#!/usr/bin/env python3
import json, os, sys

rt = os.environ.get("FAKE_RT", "codex")
def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    line = raw.strip()
    if not line:
        continue
    msg = json.loads(line)
    method = msg.get("method")
    mid = msg.get("id")
    params = msg.get("params") or {}
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": mid, "result": {
            "protocolVersion": 1,
            "agentCapabilities": {"sessionCapabilities": {"resume": {}}},
        }})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": f"ses_{rt}_1"}})
    elif method == "session/resume":
        if rt == "pi":
            send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "pi must use session/load, not session/resume"}})
        else:
            send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": params.get("sessionId")}})
    elif method == "session/load":
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": params.get("sessionId")}})
    elif method == "session/prompt":
        sid = params.get("sessionId")
        if rt == "codex":
            send({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Model metadata for lab-model not found; using fallback defaults."}},
            }})
        elif rt == "pi":
            send({"jsonrpc": "2.0", "method": "session/update", "params": {
                "sessionId": sid,
                "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "pi v1.9.1"}},
            }})
        send({"jsonrpc": "2.0", "method": "session/update", "params": {
            "sessionId": sid,
            "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"CLEAN_{rt.upper()}"}},
        }})
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
"#,
    )
    .expect("write wave2a script");
    let mut perms = std::fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&script, perms).unwrap();

    let root_str = root.to_str().unwrap();
    let proj_str = proj.to_str().unwrap();

    // 1. doctor reports all 6 runtimes in inbound_acp with honest capability flags.
    let (code, stdout, _) = run_cli(&["doctor", "--root", root_str, "--json"]);
    assert_eq!(code, 0);
    let doc_env: Value = serde_json::from_str(&stdout).unwrap();
    let acp_list = doc_env["data"]["inbound_acp"].as_array().unwrap();
    assert_eq!(acp_list.len(), 6);
    let pi_spec = acp_list.iter().find(|x| x["runtime"] == "pi").unwrap();
    assert_eq!(pi_spec["enabled"], true);
    assert_eq!(pi_spec["supports_silent_resume"], false);
    assert_eq!(pi_spec["supports_load"], true);
    assert_eq!(pi_spec["supports_stdio_mcp"], false);
    let agy_spec = acp_list
        .iter()
        .find(|x| x["runtime"] == "antigravity")
        .unwrap();
    assert_eq!(agy_spec["enabled"], true);
    assert_eq!(agy_spec["supports_silent_resume"], true);
    assert_eq!(agy_spec["supports_stdio_mcp"], false);

    // 2. Pi and Antigravity refuse per-session stdio MCP on --backend acp.
    for no_mcp_rt in ["pi", "antigravity"] {
        let (code, stdout, _) = run_cli(&[
            "session",
            "create",
            "--root",
            root_str,
            "--backend",
            "acp",
            "--runtime",
            no_mcp_rt,
            "--cwd",
            proj_str,
            "--mcp-servers",
            r#"[{"name":"m1","command":"/bin/echo"}]"#,
            "--dry-run",
            "--json",
        ]);
        assert_ne!(code, 0, "{no_mcp_rt} must refuse stdio MCP");
        let env: Value = serde_json::from_str(&stdout).unwrap();
        assert_eq!(env["error"]["code"], "unsupported");
    }

    // 3. Codex, Claude, Pi, and Antigravity each complete cleanly with diagnostic/banner chunks filtered.
    for (rt, env_key) in [
        ("codex", "SESHCTL_ACP_CMD_CODEX"),
        ("claude", "SESHCTL_ACP_CMD_CLAUDE"),
        ("pi", "SESHCTL_ACP_CMD_PI"),
        ("antigravity", "SESHCTL_ACP_CMD_ANTIGRAVITY"),
    ] {
        let run_rt = |args: &[&str]| -> Value {
            let out = Command::new(bin())
                .args(args)
                .env(env_key, script.to_str().unwrap())
                .env("FAKE_RT", rt)
                .output()
                .expect("spawn seshctl");
            let stdout = String::from_utf8_lossy(&out.stdout).to_string();
            assert_eq!(
                out.status.code(),
                Some(0),
                "{rt} failed for {:?}: {stdout}",
                args
            );
            serde_json::from_str(&stdout).unwrap()
        };

        let created = run_rt(&[
            "session",
            "create",
            "--root",
            root_str,
            "--backend",
            "acp",
            "--runtime",
            rt,
            "--cwd",
            proj_str,
            "--json",
        ]);
        let sid = created["data"]["session"]["id"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(created["data"]["session"]["backend"], "acp");

        let submitted = run_rt(&[
            "run",
            "submit",
            "--root",
            root_str,
            "--session-id",
            &sid,
            "--prompt",
            "hello",
            "--request-id",
            &format!("req-w2a-{rt}"),
            "--json",
        ]);
        let rid = submitted["data"]["run"]["run_id"]
            .as_str()
            .unwrap()
            .to_string();

        let waited = run_rt(&[
            "run",
            "wait",
            "--root",
            root_str,
            "--run-id",
            &rid,
            "--timeout",
            "10",
            "--json",
        ]);
        assert_eq!(waited["data"]["run"]["state"], "completed");
        assert_eq!(
            waited["data"]["run"]["final_response"],
            format!("CLEAN_{}", rt.to_ascii_uppercase())
        );
    }

    let _ = std::fs::remove_dir_all(root);
}
