"""Black-box CLI parity harness comparing the Rust binary against Python CLI.

Exercises M1 (`version`, `describe`, `doctor`) and M2 (`plan create`,
`plan resume`) commands plus machine-JSON usage-error envelopes/exit codes so
the Rust rewrite stays locked to the Python contract at every milestone.
"""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
RUST_BIN = REPO_ROOT / "target" / "debug" / "seshctl"
ALL_RUNTIMES = ("claude", "codex", "opencode", "cursor", "pi", "antigravity")


def _run_py(*args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [sys.executable, "-m", "seshctl", *args],
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        check=False,
    )


def _run_rs(*args: str) -> subprocess.CompletedProcess[str]:
    if not RUST_BIN.exists():
        pytest.skip(f"Rust binary not built at {RUST_BIN}; run `cargo build --bin seshctl`.")
    return subprocess.run(
        [str(RUST_BIN), *args],
        cwd=REPO_ROOT,
        capture_output=True,
        text=True,
        check=False,
    )


def _norm_env(env: dict) -> dict:
    """Normalize version metadata where frozen legacy Python (0.1.5) differs from Rust (0.2.0+)."""
    out = json.loads(json.dumps(env))
    if isinstance(out.get("meta"), dict) and "version" in out["meta"]:
        out["meta"]["version"] = "<version>"
    return out


def test_version_parity() -> None:
    py = _run_py("version", "--json")
    rs = _run_rs("version", "--json")
    assert py.returncode == 0
    assert rs.returncode == 0

    py_env = json.loads(py.stdout)
    rs_env = json.loads(rs.stdout)

    assert py_env["ok"] is True and rs_env["ok"] is True
    assert py_env["error"] is None and rs_env["error"] is None
    assert _norm_env(py_env)["meta"] == _norm_env(rs_env)["meta"]
    assert py_env["data"]["package"] == rs_env["data"]["package"]
    assert rs_env["data"]["version"] == "0.2.1"


RUST_ONLY_COMMANDS = {"run list", "run status", "run result"}


def test_describe_full_catalog_parity() -> None:
    py = _run_py("describe", "--json")
    rs = _run_rs("describe", "--json")
    assert py.returncode == 0
    assert rs.returncode == 0

    py_env = json.loads(py.stdout)
    rs_env = json.loads(rs.stdout)
    rs_norm = _norm_env(rs_env)
    rs_cmds = {c["command"] for c in rs_norm["data"]["commands"]}
    assert RUST_ONLY_COMMANDS.issubset(rs_cmds)
    rs_norm["data"]["commands"] = [c for c in rs_norm["data"]["commands"] if c["command"] not in RUST_ONLY_COMMANDS]
    assert _norm_env(py_env) == rs_norm


@pytest.mark.parametrize("command", ["version", "describe", "doctor", "plan create", "run submit", "acp"])
def test_describe_single_command_parity(command: str) -> None:
    py = _run_py("describe", "--command", command, "--json")
    rs = _run_rs("describe", "--command", command, "--json")
    assert py.returncode == 0
    assert rs.returncode == 0
    assert _norm_env(json.loads(py.stdout)) == _norm_env(json.loads(rs.stdout))


def test_describe_unknown_command_error_parity() -> None:
    py = _run_py("describe", "--command", "nonexistent", "--json")
    rs = _run_rs("describe", "--command", "nonexistent", "--json")
    assert py.returncode == 2
    assert rs.returncode == 2
    rs_norm = _norm_env(json.loads(rs.stdout))
    rs_norm["error"]["hint"] = rs_norm["error"]["hint"].replace(", run list, run status, run result, acp.", ", acp.")
    assert _norm_env(json.loads(py.stdout)) == rs_norm


def test_doctor_runtimes_and_root_parity(tmp_path: Path) -> None:
    isolated_root = tmp_path / "state"
    py = _run_py("doctor", "--root", str(isolated_root), "--json")
    rs = _run_rs("doctor", "--root", str(isolated_root), "--json")
    assert py.returncode == 0
    assert rs.returncode == 0

    py_env = json.loads(py.stdout)
    rs_env = json.loads(rs.stdout)

    assert py_env["ok"] is True and rs_env["ok"] is True
    assert _norm_env(py_env)["meta"] == _norm_env(rs_env)["meta"]
    assert py_env["data"]["package"]["name"] == rs_env["data"]["package"]["name"]
    assert rs_env["data"]["package"]["version"] == "0.2.1"
    assert py_env["data"]["runtimes"] == rs_env["data"]["runtimes"]
    assert py_env["data"]["root"] == rs_env["data"]["root"]
    assert rs_env["data"]["extras"]["history"] == "installed"
    assert not isolated_root.exists(), "doctor must stay strictly read-only"


@pytest.mark.parametrize("runtime", ALL_RUNTIMES)
def test_plan_create_parity_all_runtimes(tmp_path: Path, runtime: str) -> None:
    proj = tmp_path / "proj"
    proj.mkdir()
    py = _run_py("plan", "create", "--runtime", runtime, "--cwd", str(proj), "--model", "demo-model", "--json")
    rs = _run_rs("plan", "create", "--runtime", runtime, "--cwd", str(proj), "--model", "demo-model", "--json")
    assert py.returncode == 0
    assert rs.returncode == 0
    assert _norm_env(json.loads(py.stdout)) == _norm_env(json.loads(rs.stdout))


def test_plan_create_error_parity(tmp_path: Path) -> None:
    missing = tmp_path / "does-not-exist"
    for argv in [
        ("plan", "create", "--runtime", "unknown-rt", "--cwd", str(tmp_path), "--json"),
        ("plan", "create", "--runtime", "codex", "--cwd", "relative/path", "--json"),
        ("plan", "create", "--runtime", "codex", "--cwd", str(missing), "--json"),
    ]:
        py = _run_py(*argv)
        rs = _run_rs(*argv)
        assert py.returncode == rs.returncode
        py_env = json.loads(py.stdout)
        rs_env = json.loads(rs.stdout)
        assert py_env["ok"] is False and rs_env["ok"] is False
        assert py_env["error"]["code"] == rs_env["error"]["code"]
        assert _norm_env(py_env)["meta"] == _norm_env(rs_env)["meta"]


@pytest.mark.parametrize("runtime", ALL_RUNTIMES)
def test_plan_resume_parity_all_runtimes(tmp_path: Path, runtime: str) -> None:
    proj = tmp_path / "proj"
    proj.mkdir()
    hist = tmp_path / "history.jsonl"
    args = (
        "plan",
        "resume",
        "--runtime",
        runtime,
        "--session-id",
        "sess_12345",
        "--path",
        str(hist),
        "--cwd",
        str(proj),
        "--json",
    )
    py = _run_py(*args)
    rs = _run_rs(*args)
    assert py.returncode == 0
    assert rs.returncode == 0
    assert _norm_env(json.loads(py.stdout)) == _norm_env(json.loads(rs.stdout))


def test_usage_error_envelope_parity() -> None:
    py = _run_py("unknown-subcommand")
    rs = _run_rs("unknown-subcommand")
    assert py.returncode == 2
    assert rs.returncode == 2

    py_env = json.loads(py.stdout)
    rs_env = json.loads(rs.stdout)
    assert py_env["ok"] is False and rs_env["ok"] is False
    assert py_env["data"] is None and rs_env["data"] is None
    assert py_env["error"]["code"] == "usage_error"
    assert rs_env["error"]["code"] == "usage_error"
    assert _norm_env(py_env)["meta"] == _norm_env(rs_env)["meta"]
    assert rs_env["error"]["hint"]
    assert rs_env["error"]["next_commands"]


def test_acp_usage_error_keeps_stdout_clean() -> None:
    py = _run_py("acp")
    rs = _run_rs("acp")
    assert py.returncode == 2
    assert rs.returncode == 2
    assert py.stdout == ""
    assert rs.stdout == ""


def test_session_create_dry_run_explicit_and_besteffort_parity(tmp_path: Path) -> None:
    proj = tmp_path / "proj"
    proj.mkdir()

    # Explicit runtime dry-run
    args = ("session", "create", "--runtime", "codex", "--cwd", str(proj), "--prompt", "hello", "--dry-run", "--json")
    py = _run_py(*args)
    rs = _run_rs(*args)
    assert py.returncode == 0 and rs.returncode == 0
    py_env = json.loads(py.stdout)
    rs_env = json.loads(rs.stdout)
    assert py_env["data"]["dry_run"] is True and rs_env["data"]["dry_run"] is True
    assert py_env["data"]["status"] == rs_env["data"]["status"] == "planned"
    assert py_env["data"]["launch"] == rs_env["data"]["launch"]
    assert py_env["data"]["prompt_chars"] == rs_env["data"]["prompt_chars"] == 5

    # Omitted runtime -> best-effort dry-run
    be_args = ("session", "create", "--cwd", str(proj), "--prompt", "fix bug", "--dry-run", "--json")
    py_be = _run_py(*be_args)
    rs_be = _run_rs(*be_args)
    assert py_be.returncode == 0 and rs_be.returncode == 0
    py_be_env = json.loads(py_be.stdout)
    rs_be_env = json.loads(rs_be.stdout)
    assert py_be_env["data"]["candidates"] == rs_be_env["data"]["candidates"]
    assert py_be_env["data"]["policy"] == rs_be_env["data"]["policy"]
    assert py_be_env["data"]["prompt_chars"] == rs_be_env["data"]["prompt_chars"] == 7


def test_session_create_protected_dir_guard_parity() -> None:
    args = ("session", "create", "--runtime", "codex", "--cwd", "/", "--dry-run", "--json")
    py = _run_py(*args)
    rs = _run_rs(*args)
    assert py.returncode == 2 and rs.returncode == 2
    assert json.loads(py.stdout)["error"]["code"] == json.loads(rs.stdout)["error"]["code"] == "usage_error"


def test_session_list_empty_readonly_parity(tmp_path: Path) -> None:
    root = tmp_path / "empty-root"
    args = ("session", "list", "--root", str(root), "--json")
    py = _run_py(*args)
    rs = _run_rs(*args)
    assert py.returncode == 0 and rs.returncode == 0
    assert _norm_env(json.loads(py.stdout)) == _norm_env(json.loads(rs.stdout))
    assert not root.exists(), "session list must never create storage"


def test_session_resume_and_run_submit_dry_run_parity(tmp_path: Path) -> None:
    resume_args = ("session", "resume", "--session-id", "ses_abc123", "--dry-run", "--json")
    py_r = _run_py(*resume_args)
    rs_r = _run_rs(*resume_args)
    assert py_r.returncode == 0 and rs_r.returncode == 0
    assert json.loads(py_r.stdout)["data"]["session"] == json.loads(rs_r.stdout)["data"]["session"]

    submit_args = (
        "run",
        "submit",
        "--session-id",
        "ses_abc123",
        "--prompt",
        "check tests",
        "--request-id",
        "req-fixed-1",
        "--dry-run",
        "--json",
    )
    py_s = _run_py(*submit_args)
    rs_s = _run_rs(*submit_args)
    assert py_s.returncode == 0 and rs_s.returncode == 0
    assert json.loads(py_s.stdout)["data"]["run"] == json.loads(rs_s.stdout)["data"]["run"]


def test_run_and_session_not_found_parity(tmp_path: Path) -> None:
    root = tmp_path / "nf-root"
    for args in [
        ("session", "close", "--root", str(root), "--session-id", "ses_missing", "--json"),
        ("run", "wait", "--root", str(root), "--run-id", "run_missing", "--timeout", "1", "--json"),
        ("run", "events", "--root", str(root), "--run-id", "run_missing", "--json"),
        ("run", "interrupt", "--root", str(root), "--run-id", "run_missing", "--json"),
    ]:
        py = _run_py(*args)
        rs = _run_rs(*args)
        assert py.returncode == 3 and rs.returncode == 3
        assert json.loads(py.stdout)["error"]["code"] == json.loads(rs.stdout)["error"]["code"] == "not_found"
        assert not root.exists()


def test_cross_language_sqlite_store_interoperability(tmp_path: Path) -> None:
    """A RunStore created by Python is read identically by the Rust CLI (events/wait/interrupt)."""
    from seshctl.store import RunStore

    root = tmp_path / "interop"
    store = RunStore(root=root, namespace="default")
    rec, created = store.create(
        "alice",
        "req-interop-1",
        {"prompt": "hi", "session_id": "ses_1"},
        {"delivery": "accepted", "execution": "queued", "session_ref": "ses_1"},
    )
    assert created is True
    run_id = rec["run_id"]

    # Rust CLI reads events written by Python RunStore
    rs_ev = _run_rs("run", "events", "--root", str(root), "--run-id", run_id, "--json")
    assert rs_ev.returncode == 0, rs_ev.stdout + rs_ev.stderr
    ev_env = json.loads(rs_ev.stdout)
    assert ev_env["ok"] is True
    assert ev_env["data"]["run_id"] == run_id
    assert len(ev_env["data"]["events"]) == 1

    # Rust CLI atomically cancels the Python-created queued run via cancel_queued
    rs_int = _run_rs("run", "interrupt", "--root", str(root), "--run-id", run_id, "--json")
    assert rs_int.returncode == 0, rs_int.stdout + rs_int.stderr

    # Python RunStore observes the exact Rust-settled state and audit trail
    updated = store.get(run_id)
    assert updated["delivery"] == "rejected"
    assert updated["execution"] == "interrupted"
    assert updated["error"]["code"] == "cancelled"
    assert any(a["action"] == "run.cancel" for a in store.audit_trail(target=run_id))

    # Rust CLI wait immediately returns the settled RunResult
    rs_wait = _run_rs("run", "wait", "--root", str(root), "--run-id", run_id, "--timeout", "1", "--json")
    assert rs_wait.returncode == 0
    wait_env = json.loads(rs_wait.stdout)
    assert wait_env["data"]["run"]["state"] == "interrupted"


@pytest.mark.parametrize("runtime", ["cursor", "pi", "antigravity"])
def test_acp_stdio_refuses_non_mcp_baseline_runtimes(tmp_path: Path, runtime: str) -> None:
    root = tmp_path / "acp-refuse"
    args = ("acp", "--runtime", runtime, "--root", str(root))
    py = _run_py(*args)
    rs = _run_rs(*args)
    assert py.returncode == 2 and rs.returncode == 2
    assert py.stdout == "" and rs.stdout == "", "refused ACP serve must emit zero stdout bytes"
    assert "stdio MCP" in rs.stderr


def test_acp_real_stdio_v1_and_v2_handshake(tmp_path: Path) -> None:
    if not RUST_BIN.exists():
        pytest.skip("Rust binary not built")
    root = tmp_path / "acp-stdio"

    # Real stdio v1 handshake + session/list
    v1_in = (
        json.dumps({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1}})
        + "\n"
        + json.dumps({"jsonrpc": "2.0", "id": 2, "method": "session/list", "params": {}})
        + "\n"
    )
    proc_v1 = subprocess.run(
        [str(RUST_BIN), "acp", "--runtime", "codex", "--root", str(root)],
        input=v1_in,
        capture_output=True,
        text=True,
        check=False,
    )
    assert proc_v1.returncode == 0, proc_v1.stderr
    lines_v1 = [json.loads(line) for line in proc_v1.stdout.strip().splitlines()]
    assert len(lines_v1) == 2
    assert lines_v1[0]["result"]["protocolVersion"] == 1
    assert lines_v1[0]["result"]["agentCapabilities"]["loadSession"] is True
    assert lines_v1[1]["result"]["sessions"] == []

    # Real stdio v2 (Preview) negotiation + session/list + removed session/load -> -32601
    v2_in = (
        json.dumps(
            {
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"protocolVersion": 2, "info": {"name": "test-client", "version": "1.0"}, "capabilities": {}},
            }
        )
        + "\n"
        + json.dumps({"jsonrpc": "2.0", "id": 2, "method": "session/load", "params": {"sessionId": "ses_x"}})
        + "\n"
    )
    proc_v2 = subprocess.run(
        [str(RUST_BIN), "acp", "--runtime", "codex", "--root", str(root)],
        input=v2_in,
        capture_output=True,
        text=True,
        check=False,
    )
    assert proc_v2.returncode == 0, proc_v2.stderr
    lines_v2 = [json.loads(line) for line in proc_v2.stdout.strip().splitlines()]
    assert len(lines_v2) == 2
    assert lines_v2[0]["result"]["protocolVersion"] == 2
    assert lines_v2[0]["result"]["capabilities"]["session"]["mcp"]["stdio"] == {}
    assert lines_v2[1]["error"]["code"] == -32601
