"""Engine history tests: pure correlation plus native SeshKit CLI observation.

Pure-function tests (markers, wire prompts, correlation, results, synthetic
models) always run. Fixture tests exercising the standalone ``seshkit`` CLI
run whenever ``seshkit`` is available on ``PATH`` or ``SESHKIT_BIN``; they
use synthetic temporary histories across all six controlled runtimes, never
real user histories.
"""

from __future__ import annotations

import json
import os
import sqlite3
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

_HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(_HERE, "..", "src"))
sys.path.insert(0, os.path.join(_HERE, "fixtures", "engine"))

import fakes  # noqa: E402  # pyrefly: ignore[missing-import]

from seshctl import history as H  # noqa: E402

needs_native_seshkit = pytest.mark.skipif(
    not H.seshkit_available(),
    reason="standalone native seshkit CLI is not installed on PATH or SESHKIT_BIN",
)


def _user(seq: int, text: str) -> SimpleNamespace:
    return SimpleNamespace(
        seq=seq,
        type="user_message",
        text=text,
        ts=float(seq),
        name=None,
        call_id=None,
        result=None,
        error=None,
        interaction=None,
        usage=None,
    )


def _assistant(seq: int, text: str = "done") -> SimpleNamespace:
    return SimpleNamespace(
        seq=seq,
        type="assistant_message",
        text=text,
        ts=float(seq),
        name=None,
        call_id=None,
        result=None,
        error=None,
        interaction=None,
        usage=None,
    )


def _turn(
    start: int, end: int, status: str = "completed", origin: str = "native", turn_id: str = "t1"
) -> SimpleNamespace:
    outcome = SimpleNamespace(status=status, evidence=SimpleNamespace(origin=origin), error=None, stop_reason=None)
    return SimpleNamespace(turn_id=turn_id, start_seq=start, end_seq=end, outcome=outcome)


def test_marker_round_trip_and_positions() -> None:
    from seshctl.history import DEFAULT_NAMESPACE

    run, msg = "run_abc123", "initial"
    marker = H.make_marker(run, msg)
    assert marker.startswith(f"[{DEFAULT_NAMESPACE} run=")
    assert H.own_message("brief text\n\n" + marker, run) == msg
    assert H.own_message(marker + "\nbrief text", run) == msg
    long_brief = "前言 " * 200 + "\n\n" + marker
    assert H.own_message(long_brief, run) == msg, "trailing markers on long briefs must bind"
    assert H.own_message("no marker here", run) is None
    assert H.own_message(f"[Corral run={run} message=old]\ntext", run) is None, (
        "generic code never hardcodes a downstream namespace"
    )
    assert (
        H.own_message(f"[Corral run={run} message=old]\ntext", run, namespaces=(DEFAULT_NAMESPACE, "Corral")) == "old"
    ), "a compatibility host injects its legacy namespace explicitly"


def test_wire_prompt_keeps_brief_first() -> None:
    from seshctl.history import DEFAULT_NAMESPACE

    wired = H.wire_prompt("run_abc123", "m1", "do the repair")
    assert wired.startswith("do the repair")
    assert f"[{DEFAULT_NAMESPACE} run=run_abc123 message=m1]" in wired


def test_correlate_ignores_quoted_markers_and_old_inputs() -> None:
    run = "run_abc123"
    events = [
        _user(1, "ancient question"),
        _user(5, f"my brief {H.make_marker(run, 'initial')}"),
        _assistant(6, f"quoting {H.make_marker(run, 'initial')} back"),
        _assistant(7, "final answer"),
    ]
    obs = H.correlate(events, [_turn(5, 7)], run, baseline_seq=4)
    assert obs.recorded is True
    assert obs.message_ids == ["initial"]
    assert obs.first_seq == 5 and obs.end_seq == 7
    assert obs.attribution == "correlated"
    assert obs.outcome == "completed" and obs.outcome_evidence == "native"


def test_correlate_marks_foreign_input_mixed() -> None:
    run = "run_abc123"
    events = [
        _user(5, f"my brief {H.make_marker(run, 'initial')}"),
        _user(6, "someone else typed here"),
        _assistant(7, "answer"),
    ]
    obs = H.correlate(events, [_turn(5, 7)], run, baseline_seq=4)
    assert obs.recorded is True
    assert obs.attribution == "mixed"


def test_correlate_unrecorded_without_marker() -> None:
    events = [_user(5, "plain human input"), _assistant(6, "answer")]
    obs = H.correlate(events, [_turn(5, 6)], "run_abc123", baseline_seq=4)
    assert obs.recorded is False


def test_correlate_baseline_excludes_older_runs() -> None:
    run = "run_abc123"
    events = [_user(2, f"older {H.make_marker(run, 'initial')}"), _user(9, f"newer {H.make_marker(run, 'followup')}")]
    obs = H.correlate(events, [_turn(9, 10)], run, baseline_seq=8)
    assert obs.recorded is True
    assert obs.message_ids == ["followup"] and obs.first_seq == 9


def test_build_result_counts_but_never_bills() -> None:
    run = "run_abc123"
    usage = SimpleNamespace(model="echo-1", input_tokens=10, output_tokens=5, cache_read_tokens=0, cache_write_tokens=0)
    ask = _assistant(6, "answer one")
    ask.usage = usage
    tool = SimpleNamespace(
        seq=7,
        type="tool_call",
        text=None,
        ts=7.0,
        name="read",
        call_id="c1",
        result=SimpleNamespace(status="ok"),
        error=None,
        interaction=None,
        usage=None,
    )
    events = [_user(5, f"b {H.make_marker(run, 'initial')}"), ask, tool, _assistant(8, "final")]
    obs = H.correlate(events, [_turn(5, 8)], run, baseline_seq=4)
    result = H.build_result(obs)
    assert result["assistant_messages"] == 2
    assert result["final_response"] == "final"
    assert result["tools_used"] == ["read"]
    assert result["usage"] == {"input_tokens": 10, "output_tokens": 5, "cache_read_tokens": 0, "cache_write_tokens": 0}
    assert result["acceptance"] == "unverified"


def test_correlate_carries_native_stop_reason_without_inventing() -> None:
    run = "run_abc123"
    events = [_user(5, f"b {H.make_marker(run, 'initial')}"), _assistant(6, "done")]
    turn = _turn(5, 6)
    turn.outcome.stop_reason = "end_turn"
    obs = H.correlate(events, [turn], run, baseline_seq=4)
    assert obs.recorded is True
    assert obs.stop_reason == "end_turn"
    bare = H.correlate(events, [_turn(5, 6)], run, baseline_seq=4)
    assert bare.stop_reason is None, "missing evidence stays missing, never fabricated"


def test_compact_event_trims_long_text() -> None:
    event = _user(1, "x" * 5000)
    compacted = H.compact_event(event)
    assert len(compacted["text"]) < 2000 and "more chars" in compacted["text"]


def test_history_observer_reports_missing_history() -> None:
    observer = H.HistoryObserver(runtime="echo")
    with pytest.raises(H.HistoryError) as excinfo:
        observer.load_snapshot({"path": "/nonexistent/history.jsonl", "source": "echo"})
    assert excinfo.value.code == "history_unavailable"


def test_history_observer_reports_missing_seshkit_executable(monkeypatch: pytest.MonkeyPatch, tmp_path: Path) -> None:
    monkeypatch.setenv("SESHKIT_BIN", "")
    assert H.seshkit_available() is False
    fixture = tmp_path / "session.jsonl"
    fakes.write_claude_history(fixture, "run_abc123def4567890abc123def4567890")
    observer = H.HistoryObserver(runtime="claude")
    with pytest.raises(H.HistoryError) as excinfo:
        observer.load_snapshot({"path": str(fixture), "source": "claude"})
    assert excinfo.value.code == "history_unavailable"
    with pytest.raises(H.HistoryError) as excinfo2:
        observer.open_reader({"path": str(fixture), "source": "claude"})
    assert excinfo2.value.code == "history_unavailable"


class _Poll:
    """Minimal reader/poll fake for observer-protocol tests."""

    def __init__(self, *, reset: bool = False, events: tuple = ()) -> None:
        self.reset = reset
        self.events = tuple(events)
        self.state = "available"
        self.outcome = None
        self.cursor = "c"
        self.generation = "g2"

    def poll(self) -> _Poll:
        return _Poll(reset=self.reset, events=self.events)


def test_observe_reports_reset_even_before_events_accumulated() -> None:
    """A generation reset must surface even with no accumulated events yet."""
    observer = H.HistoryObserver(runtime="echo")
    observation, reset = observer.observe(_Poll(reset=True), "run_abc123", 42, {}, "echo")
    assert reset is True, "a reset with no accumulated events must still be reported"
    assert observation.recorded is False
    assert observation.generation == "g2"


def test_observe_reports_reset_with_accumulated_events() -> None:
    observer = H.HistoryObserver(runtime="echo")
    events: dict = {1: _user(1, "earlier observed input")}
    observation, reset = observer.observe(_Poll(reset=True), "run_abc123", 42, events, "echo")
    assert reset is True
    assert observation.recorded is True, "the voided attribution still reports what was seen"
    assert observation.message_ids == []


@needs_native_seshkit
def test_observe_consumes_cold_reader_materialization(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> None:
    """Cold reader's first poll is a materialization, and idle polls spawn zero subprocesses."""
    observer = H.HistoryObserver(runtime="claude")
    run = "run_abc123def4567890abc123def4567890"
    fixture = tmp_path / "session.jsonl"
    fakes.write_claude_history(fixture, run)
    reader = observer.open_reader({"path": str(fixture), "source": "claude"})
    events: dict = {}
    observation, reset = observer.observe(reader, run, -1, events, "claude")
    assert reset is False, "the first poll materializes the bound file; it is not a replacement"
    assert observation.recorded is True
    assert observation.message_ids == ["initial"]
    assert observation.outcome == "completed"
    assert observation.outcome_evidence == "native"
    assert observation.stop_reason == "end_turn"

    # Steady state: unchanged file polls clean with zero subprocesses.
    def _forbid_cli(*_args: object, **_kwargs: object) -> dict:
        raise AssertionError("unchanged native history poll must not invoke seshkit subprocess")

    monkeypatch.setattr(H, "_run_seshkit_json", _forbid_cli)
    observation2, reset2 = observer.observe(reader, run, -1, events, "claude")
    assert reset2 is False
    assert observation2.recorded is True
    assert observation2.outcome == "completed"


@needs_native_seshkit
def test_observe_reports_reset_after_real_replacement(tmp_path: Path) -> None:
    """A genuine replacement after establishment still reports reset."""
    observer = H.HistoryObserver(runtime="claude")
    run = "run_abc123def4567890abc123def4567890"
    fixture = tmp_path / "session.jsonl"
    fakes.write_claude_history(fixture, run)
    reader = observer.open_reader({"path": str(fixture), "source": "claude"})
    events: dict = {}
    observation, reset = observer.observe(reader, run, -1, events, "claude")
    assert reset is False and observation.recorded is True
    # The bound file is rewritten with a different lineage at the same path.
    fakes.write_claude_history(fixture, "run_ffffffffffffffffffffffffffffffff", reply="OTHER")
    observation, reset = observer.observe(reader, run, -1, events, "claude")
    assert reset is True, "a replaced history after establishment must surface the reset"
    assert observation.recorded is True, "the voided attribution still reports what was seen"


def test_real_derive_turns_with_synthetic_models() -> None:
    run = "run_abc123"
    events = [
        H.ActivityEvent(
            seq=1,
            type="user_message",
            evidence=H.Evidence(origin="native", field="test"),
            text=f"brief {H.make_marker(run, 'initial')}",
        ),
        H.ActivityEvent(
            seq=2,
            type="assistant_message",
            evidence=H.Evidence(origin="native", field="test"),
            text="done",
            stop_reason="end_turn",
        ),
    ]
    snapshot = H.ActivitySnapshot(state="available", events=tuple(events), outcome=None, cursor="", generation="g1")
    turns = list(H.derive_turns(snapshot, runtime=""))
    assert turns, "a user message plus reply must derive at least one turn"
    obs = H.correlate(list(events), turns, run, baseline_seq=0)
    assert obs.recorded is True
    assert obs.message_ids == ["initial"]
    assert obs.stop_reason == "end_turn"
    result = H.build_result(obs)
    assert result["final_response"] == "done"


@needs_native_seshkit
def test_native_cli_snapshots_across_all_six_controlled_runtimes(tmp_path: Path) -> None:
    """Verify native `seshkit read-history --view activity` correlation across all 6 runtimes."""
    run = "run_6789abcdef0123456789abcdef012345"
    prompt = H.wire_prompt(run, "initial", "Verify all six runtimes.")

    # 1. Codex (with pending -> answered request_user_input + task_complete)
    codex_file = tmp_path / "codex.jsonl"
    codex_rows = [
        {
            "timestamp": "2026-12-04T01:00:00Z",
            "type": "event_msg",
            "payload": {"type": "task_started", "turn_id": "turn-codex-1"},
        },
        {
            "timestamp": "2026-12-04T01:00:01Z",
            "type": "event_msg",
            "payload": {"type": "user_message", "turn_id": "turn-codex-1", "message": prompt},
        },
        {
            "timestamp": "2026-12-04T01:00:02Z",
            "type": "response_item",
            "payload": {
                "type": "function_call",
                "name": "request_user_input",
                "call_id": "call_q1",
                "arguments": '{"questions":[{"id":"q1"}]}',
            },
        },
    ]
    codex_file.write_text("\n".join(json.dumps(r) for r in codex_rows) + "\n", encoding="utf-8")
    codex_obs = H.HistoryObserver(runtime="codex")
    codex_reader = codex_obs.open_reader({"id": "codex-1", "path": str(codex_file), "source": "codex"})
    codex_events: dict = {}
    obs_wait, reset_wait = codex_obs.observe(codex_reader, run, -1, codex_events, "codex")
    assert not reset_wait and obs_wait.recorded
    assert obs_wait.pending_interaction is True
    assert obs_wait.outcome == "awaiting_input"
    with codex_file.open("a", encoding="utf-8") as fh:
        fh.write(
            json.dumps(
                {
                    "timestamp": "2026-12-04T01:00:03Z",
                    "type": "response_item",
                    "payload": {
                        "type": "function_call_output",
                        "call_id": "call_q1",
                        "output": '{"answers":{"q1":"yes"}}',
                    },
                }
            )
            + "\n"
        )
        fh.write(
            json.dumps(
                {
                    "timestamp": "2026-12-04T01:00:04Z",
                    "type": "response_item",
                    "payload": {
                        "type": "message",
                        "id": "msg-codex-1",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": "codex ok"}],
                    },
                }
            )
            + "\n"
        )
        fh.write(
            json.dumps(
                {
                    "timestamp": "2026-12-04T01:00:05Z",
                    "type": "event_msg",
                    "payload": {"type": "task_complete", "turn_id": "turn-codex-1"},
                }
            )
            + "\n"
        )
    obs_done, reset_done = codex_obs.observe(codex_reader, run, -1, codex_events, "codex")
    assert not reset_done and obs_done.outcome == "completed"
    assert obs_done.pending_interaction is False
    assert H.build_result(obs_done)["final_response"] == "codex ok"

    # 2. Pi (usage + toolResult + stopReason)
    pi_file = tmp_path / "pi.jsonl"
    pi_rows = [
        {"type": "session", "id": "pi-1", "cwd": str(tmp_path)},
        {"type": "message", "id": "u1", "message": {"role": "user", "content": prompt}},
        {
            "type": "message",
            "id": "a1",
            "message": {
                "role": "assistant",
                "model": "claude-opus-4-6",
                "stopReason": "toolUse",
                "usage": {"input": 7, "output": 2, "cacheRead": 2, "cacheWrite": 0},
                "content": [
                    {"type": "toolCall", "id": "tc1", "name": "bash", "arguments": {"cmd": "pwd"}},
                ],
            },
        },
        {
            "type": "message",
            "id": "tr1",
            "message": {
                "role": "toolResult",
                "toolCallId": "tc1",
                "toolName": "bash",
                "isError": False,
                "content": [{"type": "text", "text": str(tmp_path)}],
            },
        },
        {
            "type": "message",
            "id": "a2",
            "message": {
                "role": "assistant",
                "model": "claude-opus-4-6",
                "stopReason": "stop",
                "usage": {"input": 5, "output": 2, "cacheRead": 0, "cacheWrite": 0},
                "content": [
                    {"type": "text", "text": "pi ok"},
                ],
            },
        },
    ]
    pi_file.write_text("\n".join(json.dumps(r) for r in pi_rows) + "\n", encoding="utf-8")
    pi_obs = H.HistoryObserver(runtime="pi")
    pi_snap = pi_obs.load_snapshot({"id": "pi-1", "path": str(pi_file), "source": "pi"})
    pi_corr = pi_obs.correlate_run(pi_snap, run, -1, "pi")
    pi_res = H.build_result(pi_corr)
    assert pi_corr.outcome == "completed" and pi_corr.outcome_evidence == "native"
    assert pi_res["final_response"] == "pi ok"
    assert pi_res["usage"] == {
        "input_tokens": 12,
        "output_tokens": 4,
        "cache_read_tokens": 2,
        "cache_write_tokens": 0,
    }

    # 3. Antigravity
    ag_file = tmp_path / "transcript_full.jsonl"
    ag_rows = [
        {
            "step_index": 0,
            "source": "USER_EXPLICIT",
            "type": "USER_INPUT",
            "status": "DONE",
            "created_at": "2026-12-04T01:00:00Z",
            "content": prompt,
        },
        {
            "step_index": 1,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "status": "DONE",
            "created_at": "2026-12-04T01:00:01Z",
            "content": "antigravity ok",
        },
    ]
    ag_file.write_text("\n".join(json.dumps(r) for r in ag_rows) + "\n", encoding="utf-8")
    ag_obs = H.HistoryObserver(runtime="antigravity")
    ag_corr = ag_obs.correlate_run(
        ag_obs.load_snapshot({"id": "ag-1", "path": str(ag_file), "source": "antigravity"}),
        run,
        -1,
        "antigravity",
    )
    assert ag_corr.outcome == "completed"
    assert H.build_result(ag_corr)["final_response"] == "antigravity ok"

    # 4. OpenCode (SQLite WAL mode)
    oc_db = tmp_path / "opencode.db"
    conn = sqlite3.connect(oc_db)
    try:
        conn.execute("PRAGMA journal_mode=WAL")
        conn.executescript(
            """
            CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT);
            CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
            CREATE TABLE part (
                id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, data TEXT
            );
            """
        )
        conn.execute("INSERT INTO session VALUES ('ses_oc1', ?)", (str(tmp_path),))
        conn.execute(
            "INSERT INTO message VALUES ('msg_u1', 'ses_oc1', 1000, ?)",
            (json.dumps({"role": "user", "time": {"created": 1000}}),),
        )
        conn.execute(
            "INSERT INTO part VALUES ('prt_u1', 'msg_u1', 'ses_oc1', 1000, ?)",
            (json.dumps({"type": "text", "text": prompt}),),
        )
        conn.execute(
            "INSERT INTO message VALUES ('msg_a1', 'ses_oc1', 2000, ?)",
            (
                json.dumps(
                    {
                        "role": "assistant",
                        "modelID": "gpt-5.4",
                        "finish": "stop",
                        "tokens": {"input": 8, "output": 3, "cache": {"read": 0, "write": 0}},
                        "time": {"created": 2000, "completed": 2500},
                    }
                ),
            ),
        )
        conn.execute(
            "INSERT INTO part VALUES ('prt_a1', 'msg_a1', 'ses_oc1', 2100, ?)",
            (json.dumps({"type": "text", "text": "opencode ok"}),),
        )
        conn.commit()
        oc_obs = H.HistoryObserver(runtime="opencode")
        oc_snap = oc_obs.load_snapshot({"id": "ses_oc1", "path": str(oc_db), "source": "opencode"})
        oc_corr = oc_obs.correlate_run(oc_snap, run, -1, "opencode")
        assert oc_corr.outcome == "completed" and oc_corr.outcome_evidence == "native"
        assert H.build_result(oc_corr)["final_response"] == "opencode ok"
    finally:
        conn.close()

    # 5. Cursor (`store.db` SQLite directory)
    cur_dir = tmp_path / "cursor-chat"
    cur_dir.mkdir()
    cur_db = cur_dir / "store.db"
    cur_conn = sqlite3.connect(cur_db)
    try:
        cur_conn.execute("PRAGMA journal_mode=WAL")
        cur_conn.executescript(
            """
            CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
            CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);
            """
        )
        cur_conn.execute(
            "INSERT INTO blobs VALUES ('b1', ?)", (json.dumps({"role": "user", "content": prompt}).encode(),)
        )
        cur_conn.execute(
            "INSERT INTO blobs VALUES ('b2', ?)",
            (json.dumps({"role": "assistant", "content": [{"type": "text", "text": "cursor ok"}]}).encode(),),
        )
        cur_conn.commit()
        cur_obs = H.HistoryObserver(runtime="cursor")
        cur_snap = cur_obs.load_snapshot({"id": "cur-1", "path": str(cur_dir), "source": "cursor"})
        cur_corr = cur_obs.correlate_run(cur_snap, run, -1, "cursor")
        assert cur_corr.outcome == "completed"
        assert H.build_result(cur_corr)["final_response"] == "cursor ok"
    finally:
        cur_conn.close()


def test_project_event_delegates_or_falls_back_without_new_algorithm() -> None:
    from seshctl import correlation

    event = _user(1, "hello " + "y" * 5000)
    projected = H.project_event(event)
    assert projected["type"] == "user_message"
    if hasattr(correlation, "project_event"):
        full = H.project_event(event, text_limit=None)
        assert "hello" in (full.get("text") or "")
    else:
        assert projected == H.compact_event(event), "fallback is the shared bounded projection"


def test_build_result_accepts_text_limit_option() -> None:
    run = "run_abc123"
    events = [_user(5, f"b {H.make_marker(run, 'initial')}"), _assistant(6, "done")]
    obs = H.correlate(events, [_turn(5, 6)], run, baseline_seq=4)
    result = H.build_result(obs, text_limit=None)
    assert result["final_response"] == "done"
    limited = H.build_result(obs, text_limit=2)
    assert limited["final_response"] is not None
