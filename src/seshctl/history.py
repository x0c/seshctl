"""SeshKit observation for controlled runs via the standalone native CLI.

SeshKit (``seshkit >= 0.3.20`` on ``PATH`` or ``SESHKIT_BIN``) owns native
history discovery, parsing, ``seshkit.activity/v1`` projections, turn
derivation and outcome evidence. This module invokes that standalone CLI
using the Python standard library only (zero Python ``seshkit`` package
dependency) and wraps the sole shared correlation implementation
(``seshctl.correlation``) with ``ActivityObservation``. No raw
native history format is parsed here and no correlation, marker-matching or
usage/result aggregation algorithm is duplicated here.

The wire namespace defaults to the foundation neutral namespace. A
compatibility host injects its legacy namespace explicitly (observer
``namespaces``); generic code never hardcodes a downstream product name.
"""

from __future__ import annotations

import hashlib
import inspect
import json
import os
import shutil
import stat
import subprocess
import time
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from seshctl import correlation as _correlation
from seshctl.correlation import (
    build_result as _build_result,
)
from seshctl.correlation import (
    compact_event as _compact_event,
)
from seshctl.correlation import (
    correlate as _correlate,
)
from seshctl.correlation import (
    marker as _marker,
)
from seshctl.correlation import (
    own_message as _own_message,
)
from seshctl.correlation import (
    wire_prompt as _wire_prompt,
)

DEFAULT_NAMESPACE = _correlation.DEFAULT_NAMESPACE
ACTIVITY_SCHEMA = "seshkit.activity/v1"
_CLI_TIMEOUT_SECONDS = 30.0
_SQLITE_SUFFIXES = frozenset({".db", ".sqlite", ".sqlite3", ".vscdb"})


@dataclass(frozen=True)
class Evidence:
    """Provenance record for a native or inferred observation field."""

    origin: str = "unknown"
    record: str | None = None
    field: str | None = None


@dataclass(frozen=True)
class ToolResultOutcome:
    """Normalized tool-result status carrying native provenance."""

    status: str = "ok"
    evidence: Evidence = field(default_factory=Evidence)


@dataclass(frozen=True)
class AgentError:
    """Structured error attached to an activity event or turn outcome."""

    kind: str = "runtime_error"
    message: str | None = None
    code: str | None = None
    evidence: Evidence = field(default_factory=Evidence)


@dataclass(frozen=True)
class Interaction:
    """Structured user-question interaction state on a tool call."""

    purpose: str = "question"
    resolution: str = "pending"
    request_id: str | None = None
    evidence: Evidence = field(default_factory=Evidence)


@dataclass(frozen=True)
class Usage:
    """Per-event token usage observation."""

    model: str | None = None
    input_tokens: int | None = None
    output_tokens: int | None = None
    cache_read_tokens: int | None = None
    cache_write_tokens: int | None = None
    evidence: Evidence = field(default_factory=Evidence)


@dataclass(frozen=True)
class Compaction:
    """Context compaction marker when exposed by a runtime."""

    summary: str | None = None
    evidence: Evidence = field(default_factory=Evidence)


@dataclass(frozen=True)
class TurnOutcome:
    """Outcome of a single native or inferred turn."""

    status: str = "in_progress"
    evidence: Evidence = field(default_factory=Evidence)
    stop_reason: str | None = None
    error: AgentError | None = None


@dataclass(frozen=True)
class NativeTurn:
    """Contiguous event range `[start_seq, end_seq]` belonging to one turn."""

    turn_id: str | None = None
    start_seq: int = 1
    end_seq: int = 1
    outcome: TurnOutcome = field(default_factory=TurnOutcome)


@dataclass(frozen=True)
class ActivityEvent:
    """One normalized activity event from `seshkit.activity/v1`."""

    seq: int
    type: str
    evidence: Evidence = field(default_factory=Evidence)
    ts: float | None = None
    text: str | None = None
    message_id: str | None = None
    turn_id: str | None = None
    name: str | None = None
    call_id: str | None = None
    origin: str | None = None
    stop_reason: str | None = None
    raw_input: Any = None
    raw_output: Any = None
    result: ToolResultOutcome | None = None
    error: AgentError | None = None
    interaction: Interaction | None = None
    usage: Usage | None = None
    compaction: Compaction | None = None


@dataclass(frozen=True)
class ActivitySnapshot:
    """Point-in-time `seshkit.activity/v1` snapshot."""

    state: str
    events: tuple[ActivityEvent, ...] = ()
    outcome: TurnOutcome | None = None
    cursor: str = ""
    generation: str = ""
    turns: tuple[NativeTurn, ...] | None = None


@dataclass(frozen=True)
class ActivityPoll:
    """Single incremental poll result from a stateful activity reader."""

    reset: bool
    events: tuple[ActivityEvent, ...]
    turns: tuple[NativeTurn, ...]
    state: str
    outcome: TurnOutcome | None
    cursor: str
    generation: str


def make_marker(run_id: str, message_id: str, *, namespace: str = DEFAULT_NAMESPACE) -> str:
    """Visible correlation marker appended to (or following) the brief."""
    return _marker(run_id, message_id, namespace=namespace)


def wire_prompt(run_id: str, message_id: str, prompt: str, *, namespace: str = DEFAULT_NAMESPACE) -> str:
    """Envelope the brief so SeshKit evidence can prove which run it belongs to.

    The brief stays first and verbatim: some runtimes classify a leading
    bracketed marker as a local-only note and the first turn would lose its
    binding. Matching accepts either position (see ``own_message``).
    """
    return _wire_prompt(run_id, message_id, prompt, namespace=namespace)


def own_message(
    text: str | None,
    run_id: str,
    *,
    namespaces: tuple[str, ...] | None = None,
) -> str | None:
    """Return this run's message id when ``text`` carries its marker, else None.

    ``namespaces`` lists the accepted wire namespaces in priority order; the
    default is the neutral namespace only. A compatibility host passes its
    legacy namespace explicitly.
    """
    for namespace in namespaces or (DEFAULT_NAMESPACE,):
        found = _own_message(text, run_id, namespace=namespace)
        if found is not None:
            return found
    return None


def _with_seq(event: Any) -> Any:
    """Normalize dict-shaped events to the shared ``seq`` field convention."""
    if isinstance(event, dict) and "seq" not in event and isinstance(event.get("native_seq"), int):
        return {**event, "seq": event["native_seq"]}
    return event


def compact_event(event: Any) -> dict:
    """Small JSON-safe summary of one normalized activity event."""
    return _compact_event(_with_seq(event))


_text_limit_support: dict[str, bool] = {}


def _takes_text_limit(func_name: str) -> bool:
    """Whether the shared implementation already supports ``text_limit``."""
    if func_name not in _text_limit_support:
        fn = getattr(_correlation, func_name, None)
        try:
            _text_limit_support[func_name] = fn is not None and "text_limit" in inspect.signature(fn).parameters
        except (TypeError, ValueError):
            _text_limit_support[func_name] = False
    return _text_limit_support[func_name]


def project_event(event: Any, text_limit: int | None = None) -> dict:
    """Lossless neutral projection over the shared implementation.

    Delegates to ``correlation.project_event``; ``text_limit=None`` (default)
    keeps complete text, message/call identity, roles, tool result/error/
    interaction/evidence records and full Unicode. Bounded callers pass an
    explicit limit. No second projection algorithm lives here.
    """
    project = getattr(_correlation, "project_event", None)
    if project is None or not _takes_text_limit("project_event"):
        if project is not None:
            try:
                return project(_with_seq(event))
            except TypeError:
                pass
        return _compact_event(_with_seq(event))
    return project(_with_seq(event), text_limit=text_limit)


@dataclass
class ActivityObservation:
    """One correlation of this run's inputs to native turns."""

    recorded: bool = False
    message_ids: list[str] = field(default_factory=list)
    first_seq: int = -1
    end_seq: int = -1
    turn_id: str | None = None
    outcome: str = "in_progress"
    outcome_evidence: str = "unknown"  # native | inferred | unknown
    outcome_error: str | None = None
    stop_reason: str | None = None
    attribution: str = "correlated"  # correlated | mixed
    current_turn: bool = True
    pending_interaction: bool = False
    events: list[Any] = field(default_factory=list)
    generation: str = ""

    def as_dict(self) -> dict:
        return {
            "recorded": self.recorded,
            "messages": list(self.message_ids),
            "first_seq": self.first_seq,
            "end_seq": self.end_seq,
            "turn_id": self.turn_id,
            "outcome": self.outcome,
            "outcome_evidence": self.outcome_evidence,
            "outcome_error": self.outcome_error,
            "stop_reason": self.stop_reason,
            "attribution": self.attribution,
            "current_turn": self.current_turn,
            "pending_interaction": self.pending_interaction,
            "events": list(self.events),
            "generation": self.generation,
        }

    @classmethod
    def from_dict(cls, data: dict, *, stop_reason: str | None = None) -> ActivityObservation:
        resolved_stop = data.get("stop_reason")
        if resolved_stop is None:
            resolved_stop = stop_reason
        return cls(
            recorded=bool(data.get("recorded", False)),
            message_ids=list(data.get("messages", [])),
            first_seq=int(data.get("first_seq", -1)),
            end_seq=int(data.get("end_seq", -1)),
            turn_id=data.get("turn_id"),
            outcome=str(data.get("outcome", "in_progress")),
            outcome_evidence=str(data.get("outcome_evidence", "unknown")),
            outcome_error=data.get("outcome_error"),
            stop_reason=resolved_stop,
            attribution=str(data.get("attribution", "correlated")),
            current_turn=bool(data.get("current_turn", True)),
            pending_interaction=bool(data.get("pending_interaction", False)),
            events=list(data.get("events", [])),
            generation=str(data.get("generation", "") or ""),
        )


def _stop_reason_for(turns: list[Any], turn_id: str | None) -> str | None:
    """Native stop reason for one turn, without inventing any."""
    if turn_id is None:
        return None
    for turn in turns:
        if getattr(turn, "turn_id", None) != turn_id:
            continue
        reason = getattr(getattr(turn, "outcome", None), "stop_reason", None)
        return reason if isinstance(reason, str) and reason.strip() else None
    return None


def correlate(
    events: list[Any],
    turns: list[Any],
    run_id: str,
    baseline_seq: int,
    *,
    namespaces: tuple[str, ...] | None = None,
) -> ActivityObservation:
    """Bind this run's own inputs (marker after the baseline) to native turns."""
    for namespace in namespaces or (DEFAULT_NAMESPACE,):
        result = _correlate(events, turns, run_id, baseline_seq, namespace=namespace)
        if result.get("recorded"):
            return ActivityObservation.from_dict(result, stop_reason=_stop_reason_for(turns, result.get("turn_id")))
    return ActivityObservation(recorded=False)


def build_result(observation: ActivityObservation | dict, *, text_limit: int | None = None) -> dict:
    """Summarize the correlated range. Completion means the turn ended."""
    if isinstance(observation, ActivityObservation):
        observation = observation.as_dict()
    else:
        observation = dict(observation)
        events = observation.get("events") or []
        observation["events"] = [_with_seq(e) for e in events]
    if _takes_text_limit("build_result"):
        return _correlation.build_result(observation, text_limit=text_limit)
    return _build_result(observation)


class HistoryError(RuntimeError):
    """Native history is missing or unreadable; outcome stays unknown."""

    def __init__(self, code: str, message: str, *, cli_code: str | None = None):
        super().__init__(message)
        self.code = code
        self.message = message
        self.cli_code = cli_code or code


def _resolve_seshkit_bin() -> str | None:
    """Locate the standalone `seshkit` executable without spawning a process."""
    if "SESHKIT_BIN" in os.environ:
        configured = os.environ["SESHKIT_BIN"].strip()
        if not configured:
            return None
        candidate = shutil.which(configured) if os.sep not in configured else configured
        if candidate and os.path.isfile(candidate) and os.access(candidate, os.X_OK):
            return candidate
        return None
    found = shutil.which("seshkit")
    if found and os.path.isfile(found) and os.access(found, os.X_OK):
        return found
    local_bin = Path.home() / ".local" / "bin" / "seshkit"
    if local_bin.is_file() and os.access(local_bin, os.X_OK):
        return str(local_bin)
    return None


def seshkit_available() -> bool:
    """Return True when the standalone native `seshkit` CLI executable is available."""
    return _resolve_seshkit_bin() is not None


native_seshkit_available = seshkit_available


def _require_seshkit_bin() -> str:
    exe = _resolve_seshkit_bin()
    if exe is None:
        raise HistoryError(
            "history_unavailable",
            "standalone seshkit CLI (>=0.3.20) is not installed on PATH or SESHKIT_BIN.",
        )
    return exe


def _run_seshkit_json(argv: list[str], *, timeout: float = _CLI_TIMEOUT_SECONDS) -> dict[str, Any]:
    exe = _require_seshkit_bin()
    try:
        proc = subprocess.run(
            [exe, *argv],
            capture_output=True,
            text=True,
            timeout=timeout,
            check=False,
        )
    except (OSError, subprocess.SubprocessError) as exc:
        raise HistoryError("history_unavailable", f"failed to execute seshkit CLI: {exc}") from exc
    raw = (proc.stdout or "").strip()
    if not raw:
        detail = (proc.stderr or "").strip() or f"exit {proc.returncode}"
        raise HistoryError("history_unavailable", f"seshkit CLI produced no JSON envelope ({detail})")
    try:
        envelope = json.loads(raw)
    except json.JSONDecodeError as exc:
        raise HistoryError("history_unavailable", f"seshkit CLI emitted invalid JSON: {exc}") from exc
    if not isinstance(envelope, dict):
        raise HistoryError("history_unavailable", "seshkit CLI envelope must be an object")
    if not envelope.get("ok"):
        err = envelope.get("error") if isinstance(envelope.get("error"), dict) else {}
        cli_code = str(err.get("code") or "cli_error")
        msg = str(err.get("message") or f"seshkit CLI failed with {cli_code}")
        raise HistoryError("history_unavailable", msg, cli_code=cli_code)
    data = envelope.get("data")
    if not isinstance(data, dict):
        raise HistoryError("history_unavailable", "seshkit CLI data payload must be an object")
    return data


def _parse_evidence(raw: Any) -> Evidence:
    if not isinstance(raw, dict):
        return Evidence()
    origin = str(raw.get("origin") or "unknown")
    record = raw.get("record")
    field_name = raw.get("field")
    return Evidence(
        origin=origin,
        record=str(record) if isinstance(record, str) else None,
        field=str(field_name) if isinstance(field_name, str) else None,
    )


def _parse_event_error(raw: Any, fallback_evidence: Evidence) -> AgentError | None:
    if not isinstance(raw, dict):
        return None
    kind = str(raw.get("kind") or "runtime_error")
    msg = raw.get("message")
    code = raw.get("code")
    ev = _parse_evidence(raw.get("evidence")) if isinstance(raw.get("evidence"), dict) else fallback_evidence
    return AgentError(
        kind=kind,
        message=str(msg) if isinstance(msg, str) else None,
        code=str(code) if isinstance(code, str) else None,
        evidence=ev,
    )


def _parse_turn_outcome(raw: Any) -> TurnOutcome:
    if not isinstance(raw, dict):
        return TurnOutcome()
    ev = _parse_evidence(raw.get("evidence"))
    stop = raw.get("stop_reason")
    err_raw = raw.get("error")
    err = _parse_event_error(err_raw, ev) if isinstance(err_raw, dict) else None
    return TurnOutcome(
        status=str(raw.get("status") or "in_progress"),
        evidence=ev,
        stop_reason=str(stop) if isinstance(stop, str) and stop.strip() else None,
        error=err,
    )


def _opt_int(value: Any) -> int | None:
    if isinstance(value, bool):
        return None
    if isinstance(value, int):
        return value
    if isinstance(value, float) and value.is_integer():
        return int(value)
    return None


def _parse_event(raw: dict[str, Any]) -> ActivityEvent:
    ev = _parse_evidence(raw.get("evidence"))
    res_raw = raw.get("result")
    result = (
        ToolResultOutcome(
            status=str(res_raw.get("status") or "ok"),
            evidence=_parse_evidence(res_raw.get("evidence")),
        )
        if isinstance(res_raw, dict)
        else None
    )
    error = _parse_event_error(raw.get("error"), ev)
    inter_raw = raw.get("interaction")
    interaction = (
        Interaction(
            purpose=str(inter_raw.get("purpose") or "question"),
            resolution=str(inter_raw.get("resolution") or "pending"),
            request_id=str(inter_raw["request_id"]) if isinstance(inter_raw.get("request_id"), str) else None,
            evidence=_parse_evidence(inter_raw.get("evidence")),
        )
        if isinstance(inter_raw, dict)
        else None
    )
    usage_raw = raw.get("usage")
    usage = (
        Usage(
            model=str(usage_raw["model"]) if isinstance(usage_raw.get("model"), str) else None,
            input_tokens=_opt_int(usage_raw.get("input_tokens")),
            output_tokens=_opt_int(usage_raw.get("output_tokens")),
            cache_read_tokens=_opt_int(usage_raw.get("cache_read_tokens")),
            cache_write_tokens=_opt_int(usage_raw.get("cache_write_tokens")),
            evidence=_parse_evidence(usage_raw.get("evidence")),
        )
        if isinstance(usage_raw, dict)
        else None
    )
    comp_raw = raw.get("compaction")
    compaction = (
        Compaction(
            summary=str(comp_raw["summary"]) if isinstance(comp_raw.get("summary"), str) else None,
            evidence=_parse_evidence(comp_raw.get("evidence")),
        )
        if isinstance(comp_raw, dict)
        else None
    )
    ts_val = raw.get("ts")
    ts = float(ts_val) if isinstance(ts_val, (int, float)) and not isinstance(ts_val, bool) else None
    return ActivityEvent(
        seq=int(raw["seq"]),
        type=str(raw["type"]),
        evidence=ev,
        ts=ts,
        text=raw["text"] if isinstance(raw.get("text"), str) else None,
        message_id=raw["message_id"] if isinstance(raw.get("message_id"), str) else None,
        turn_id=raw["turn_id"] if isinstance(raw.get("turn_id"), str) else None,
        name=raw["name"] if isinstance(raw.get("name"), str) else None,
        call_id=raw["call_id"] if isinstance(raw.get("call_id"), str) else None,
        origin=raw["origin"] if isinstance(raw.get("origin"), str) else None,
        stop_reason=raw["stop_reason"] if isinstance(raw.get("stop_reason"), str) else None,
        raw_input=raw.get("raw_input") if "raw_input" in raw else None,
        raw_output=raw.get("raw_output") if "raw_output" in raw else None,
        result=result,
        error=error,
        interaction=interaction,
        usage=usage,
        compaction=compaction,
    )


def _parse_turn(raw: dict[str, Any]) -> NativeTurn:
    tid = raw.get("turn_id")
    return NativeTurn(
        turn_id=str(tid) if isinstance(tid, str) and tid.strip() else None,
        start_seq=int(raw.get("start_seq", 1)),
        end_seq=int(raw.get("end_seq", 1)),
        outcome=_parse_turn_outcome(raw.get("outcome")),
    )


def _resolve_session_target(session: dict[str, Any], fallback_runtime: str = "") -> tuple[str, str, str]:
    runtime = str(session.get("runtime") or session.get("source") or fallback_runtime or "").strip()
    path = str(session.get("history_path") or session.get("path") or "").strip()
    if not runtime or not path:
        raise HistoryError("history_unavailable", f"native history requires both runtime and path: {session!r}")
    sid = str(session.get("id") or session.get("native_id") or "").strip()
    if not sid:
        if runtime == "opencode":
            raise HistoryError("history_unavailable", "opencode native history requires an explicit session id")
        sid = Path(path).stem or Path(path).name or "local"
    return runtime, sid, path


def _load_native_activity(runtime: str, session_id: str, path: str) -> ActivitySnapshot:
    if not os.path.exists(path):
        raise HistoryError("history_unavailable", f"the session's native history does not exist: {path}")
    last_exc: HistoryError | None = None
    for attempt in range(3):
        try:
            data = _run_seshkit_json(
                [
                    "read-history",
                    "--runtime",
                    runtime,
                    "--id",
                    session_id,
                    "--path",
                    path,
                    "--view",
                    "activity",
                    "--compact",
                ]
            )
            break
        except HistoryError as exc:
            last_exc = exc
            if exc.cli_code == "history_changed" and attempt < 2:
                time.sleep(0.025)
                continue
            raise HistoryError(
                "history_unavailable",
                f"the session's native history is unreadable: {exc.message}",
                cli_code=exc.cli_code,
            ) from exc
    else:  # pragma: no cover - loop always breaks or raises
        assert last_exc is not None
        raise last_exc

    if data.get("schema") != ACTIVITY_SCHEMA:
        raise HistoryError("history_unavailable", f"unexpected activity schema: {data.get('schema')!r}")
    state = str(data.get("state") or "unavailable")
    revision = str(data.get("revision") or "")
    raw_events = data.get("events")
    raw_turns = data.get("turns")
    if not isinstance(raw_events, list) or not isinstance(raw_turns, list):
        raise HistoryError("history_unavailable", "malformed activity events/turns payload")
    events = tuple(_parse_event(item) for item in raw_events if isinstance(item, dict))
    turns = tuple(_parse_turn(item) for item in raw_turns if isinstance(item, dict))
    outcome = turns[-1].outcome if turns else None
    return ActivitySnapshot(
        state=state,
        events=events,
        outcome=outcome,
        cursor=revision,
        generation=revision,
        turns=turns,
    )


def derive_turns(snapshot: Any, *, runtime: str = "") -> tuple[NativeTurn, ...]:
    """Return turns for an activity snapshot, falling back to user-delimited derivation for synthetic fixtures."""
    del runtime
    existing = getattr(snapshot, "turns", None)
    if existing is not None:
        return tuple(existing)
    events = list(getattr(snapshot, "events", ()) or ())
    if not events:
        return ()
    slices: list[list[Any]] = []
    current: list[Any] = []
    for event in events:
        if getattr(event, "type", None) == "user_message":
            if current:
                slices.append(current)
            current = [event]
        elif current:
            current.append(event)
    if current:
        slices.append(current)
    derived: list[NativeTurn] = []
    for turn_events in slices:
        start_seq = int(getattr(turn_events[0], "seq", 1))
        end_seq = int(getattr(turn_events[-1], "seq", start_seq))
        turn_id = next(
            (
                str(getattr(e, "turn_id", ""))
                for e in turn_events
                if isinstance(getattr(e, "turn_id", None), str) and getattr(e, "turn_id", "").strip()
            ),
            None,
        )
        pending = any(
            getattr(e, "interaction", None) is not None
            and getattr(getattr(e, "interaction", None), "resolution", None) == "pending"
            for e in turn_events
        )
        err_event = next((e for e in reversed(turn_events) if getattr(e, "error", None) is not None), None)
        replies = [e for e in turn_events if getattr(e, "type", None) == "assistant_message"]
        if pending:
            outcome = TurnOutcome(status="awaiting_input", evidence=Evidence(origin="native"))
        elif err_event is not None:
            err_obj = getattr(err_event, "error", None)
            kind = str(getattr(err_obj, "kind", "") or "")
            status = "interrupted" if kind == "user_interrupt" else "failed"
            origin = str(getattr(getattr(err_obj, "evidence", None), "origin", "") or "native")
            msg = getattr(err_obj, "message", None)
            code = getattr(err_obj, "code", None)
            outcome = TurnOutcome(
                status=status,
                evidence=Evidence(origin=origin),
                error=AgentError(
                    kind=kind or "runtime_error",
                    message=str(msg) if isinstance(msg, str) else None,
                    code=str(code) if isinstance(code, str) else None,
                    evidence=Evidence(origin=origin),
                ),
            )
        elif replies:
            last_reply = replies[-1]
            stop = getattr(last_reply, "stop_reason", None)
            stop_reason = str(stop) if isinstance(stop, str) and stop.strip() else None
            origin = "native" if stop_reason else "inferred"
            outcome = TurnOutcome(status="completed", evidence=Evidence(origin=origin), stop_reason=stop_reason)
        else:
            outcome = TurnOutcome(status="in_progress", evidence=Evidence(origin="inferred"))
        derived.append(NativeTurn(turn_id=turn_id, start_seq=start_seq, end_seq=end_seq, outcome=outcome))
    return tuple(derived)


def _file_signature(candidate: Path) -> tuple[Any, ...] | None:
    try:
        st = candidate.stat()
    except OSError:
        return None
    if stat.S_ISDIR(st.st_mode):
        return (str(candidate), st.st_dev, st.st_ino, st.st_mtime_ns)
    if not stat.S_ISREG(st.st_mode):
        return (str(candidate), st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns)
    digest = b""
    name = candidate.name
    if candidate.suffix not in _SQLITE_SUFFIXES and not name.endswith(("-wal", "-shm")):
        try:
            with candidate.open("rb") as fh:
                head = fh.read(4096)
                tail = b""
                if st.st_size > 4096:
                    fh.seek(max(0, st.st_size - 4096))
                    tail = fh.read(4096)
            hasher = hashlib.blake2s(digest_size=8)
            hasher.update(head)
            hasher.update(tail)
            digest = hasher.digest()
        except OSError:
            return None
    return (str(candidate), st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, digest)


def _primary_identity(path: str) -> tuple[int, int] | None:
    try:
        st = os.stat(path)
    except OSError:
        return None
    return (st.st_dev, st.st_ino)


def _source_stamp(path: str) -> tuple[Any, ...] | None:
    base = Path(path)
    primary = _file_signature(base)
    if primary is None:
        return None
    candidates: list[Path] = [Path(f"{path}-wal")]
    if base.is_dir():
        candidates.extend((base / "store.db", base / "store.db-wal", base / "prompt_history.json"))
    else:
        parent = base.parent
        if base.name in ("store.db", "prompt_history.json"):
            candidates.extend((parent / "store.db", parent / "store.db-wal", parent / "prompt_history.json"))
        companion_pb = parent.parent.parent / "conversations" / f"{parent.name}.pb"
        candidates.append(companion_pb)
    extras = tuple(sig for item in candidates if (sig := _file_signature(item)) is not None)
    return (primary, extras)


def _is_continuation(previous: tuple[ActivityEvent, ...], current: tuple[ActivityEvent, ...]) -> bool:
    if len(current) < len(previous):
        return False
    for old_ev, new_ev in zip(previous, current, strict=False):
        if (
            old_ev.seq != new_ev.seq
            or old_ev.type != new_ev.type
            or old_ev.message_id != new_ev.message_id
            or old_ev.call_id != new_ev.call_id
            or old_ev.name != new_ev.name
        ):
            return False
        if old_ev.type == "user_message":
            if old_ev.text != new_ev.text:
                return False
        elif old_ev.text is not None:
            if new_ev.text is None or not new_ev.text.startswith(old_ev.text):
                return False
    return True


class _NativeActivityReader:
    """Stateful incremental wrapper around `seshkit read-history --view activity`."""

    def __init__(self, *, runtime: str, session_id: str, path: str):
        self.runtime = runtime
        self.session_id = session_id
        self.path = path
        self.closed = False
        self._generation = 0
        self._primary_id: tuple[int, int] | None = None
        self._stamp: tuple[Any, ...] | None = None
        self._events: tuple[ActivityEvent, ...] = ()
        self._turns: tuple[NativeTurn, ...] = ()
        self._state = "empty"
        self._outcome: TurnOutcome | None = None
        self._revision = ""

    def close(self) -> None:
        self.closed = True

    def poll(self) -> ActivityPoll:
        if self.closed:
            raise HistoryError("history_unavailable", "activity reader is closed")
        stamp = _source_stamp(self.path)
        primary_id = _primary_identity(self.path)
        if stamp is None or primary_id is None:
            if self._generation > 0:
                self._generation += 1
                self._primary_id = None
                self._stamp = None
                self._events = ()
                self._turns = ()
                self._state = "unavailable"
                self._outcome = None
                return ActivityPoll(
                    reset=True,
                    events=(),
                    turns=(),
                    state="unavailable",
                    outcome=None,
                    cursor="",
                    generation=str(self._generation),
                )
            raise HistoryError("history_unavailable", f"the session's native history disappeared: {self.path}")

        if self._generation > 0 and stamp == self._stamp:
            return ActivityPoll(
                reset=False,
                events=(),
                turns=self._turns,
                state=self._state,
                outcome=self._outcome,
                cursor=self._revision,
                generation=str(self._generation),
            )

        snapshot = _load_native_activity(self.runtime, self.session_id, self.path)
        if snapshot.state not in ("available", "empty"):
            raise HistoryError("history_unavailable", f"the session's native history is {snapshot.state}: {self.path}")
        after_stamp = _source_stamp(self.path) or stamp
        after_primary = _primary_identity(self.path) or primary_id
        turns = snapshot.turns or ()

        if self._generation == 0:
            self._generation = 1
            self._primary_id = after_primary
            self._stamp = after_stamp
            self._events = snapshot.events
            self._turns = turns
            self._state = snapshot.state
            self._outcome = snapshot.outcome
            self._revision = snapshot.cursor
            return ActivityPoll(
                reset=True,
                events=snapshot.events,
                turns=turns,
                state=snapshot.state,
                outcome=snapshot.outcome,
                cursor=snapshot.cursor,
                generation="1",
            )

        if after_primary == self._primary_id and _is_continuation(self._events, snapshot.events):
            prior_len = len(self._events)
            updated_prior = [
                new_ev
                for old_ev, new_ev in zip(self._events, snapshot.events[:prior_len], strict=False)
                if new_ev != old_ev
            ]
            delta = tuple([*updated_prior, *snapshot.events[prior_len:]])
            self._stamp = after_stamp
            self._events = snapshot.events
            self._turns = turns
            self._state = snapshot.state
            self._outcome = snapshot.outcome
            self._revision = snapshot.cursor
            return ActivityPoll(
                reset=False,
                events=delta,
                turns=turns,
                state=snapshot.state,
                outcome=snapshot.outcome,
                cursor=snapshot.cursor,
                generation=str(self._generation),
            )

        self._generation += 1
        self._primary_id = after_primary
        self._stamp = after_stamp
        self._events = snapshot.events
        self._turns = turns
        self._state = snapshot.state
        self._outcome = snapshot.outcome
        self._revision = snapshot.cursor
        return ActivityPoll(
            reset=True,
            events=snapshot.events,
            turns=turns,
            state=snapshot.state,
            outcome=snapshot.outcome,
            cursor=snapshot.cursor,
            generation=str(self._generation),
        )


def _normalize_session_row(row: dict[str, Any], fallback_runtime: str = "") -> dict[str, Any] | None:
    sid = row.get("id")
    history_path = row.get("history_path") or row.get("path")
    if not isinstance(sid, str) or not sid or not isinstance(history_path, str) or not history_path:
        return None
    runtime = str(row.get("runtime") or row.get("source") or fallback_runtime or "")
    title = row.get("title") if "title" in row else row.get("native_title")
    return {
        "id": sid,
        "source": runtime,
        "runtime": runtime,
        "cwd": str(row.get("cwd") or ""),
        "mtime": row.get("mtime", 0),
        "title": title,
        "native_title": title,
        "path": history_path,
        "history_path": history_path,
    }


def list_native_sessions(runtime_id: str, *, limit: int = 50) -> list[dict[str, Any]]:
    """List recent native sessions for ``runtime_id`` through ``seshkit list``."""
    scan_limit = max(1, int(limit))
    data = _run_seshkit_json(
        [
            "list",
            "--runtime",
            runtime_id,
            "--limit",
            str(scan_limit),
            "--include-missing-cwd",
            "--fields",
            "id,runtime,title,cwd,mtime,history_path",
            "--compact",
        ]
    )
    raw_sessions = data.get("sessions")
    if not isinstance(raw_sessions, list):
        return []
    out: list[dict[str, Any]] = []
    for item in raw_sessions:
        if isinstance(item, dict) and (normalized := _normalize_session_row(item, runtime_id)) is not None:
            out.append(normalized)
    return out


def load_native_conversation(session: dict[str, Any], *, fallback_runtime: str = "") -> list[dict[str, Any]]:
    """Read plain conversation messages for marker-evidence session binding."""
    runtime, sid, path = _resolve_session_target(session, fallback_runtime)
    data = _run_seshkit_json(
        [
            "read-history",
            "--runtime",
            runtime,
            "--id",
            sid,
            "--path",
            path,
            "--compact",
        ]
    )
    messages = data.get("messages")
    if not isinstance(messages, list):
        return []
    return [dict(m) for m in messages if isinstance(m, dict)]


class HistoryObserver:
    """Thin adapter over the standalone native ``seshkit`` CLI."""

    def __init__(self, runtime: str = "", namespaces: tuple[str, ...] | None = None):
        self.runtime = runtime
        self.namespaces = namespaces or (DEFAULT_NAMESPACE,)

    def load_snapshot(self, session: dict) -> ActivitySnapshot:
        runtime, sid, path = _resolve_session_target(dict(session), self.runtime)
        snapshot = _load_native_activity(runtime, sid, path)
        if snapshot.state not in ("available", "empty"):
            raise HistoryError(
                "history_unavailable",
                f"the session's native history is {snapshot.state}: {path}",
            )
        return snapshot

    def baseline_seq(self, session: dict) -> int:
        try:
            snapshot = self.load_snapshot(session)
        except HistoryError:
            return -1
        return max((getattr(e, "seq", -1) for e in snapshot.events), default=-1)

    def open_reader(self, session: dict) -> Any:
        _require_seshkit_bin()
        runtime, sid, path = _resolve_session_target(dict(session), self.runtime)
        if not os.path.exists(path):
            raise HistoryError("history_unavailable", f"the session's native history does not exist: {path}")
        return _NativeActivityReader(runtime=runtime, session_id=sid, path=path)

    def observe(
        self, reader: Any, run_id: str, baseline_seq: int, events: dict[int, Any], runtime: str = ""
    ) -> tuple[ActivityObservation, bool]:
        """Poll once; returns ``(observation, reset)``."""
        poll = reader.poll()
        generation = str(getattr(poll, "generation", "") or "")
        if poll.reset and (events or generation not in ("", "1")):
            return ActivityObservation(recorded=bool(events), generation=generation), True
        for event in poll.events:
            events[event.seq] = event
        ordered = [events[k] for k in sorted(events)]
        poll_turns = getattr(poll, "turns", None)
        if poll_turns is not None:
            turns = list(poll_turns)
        else:
            snapshot = ActivitySnapshot(
                state=str(getattr(poll, "state", "available") or "available"),
                events=tuple(ordered),
                outcome=getattr(poll, "outcome", None),
                cursor=str(getattr(poll, "cursor", "") or ""),
                generation=generation,
            )
            turns = list(derive_turns(snapshot, runtime=runtime or self.runtime))
        observation = correlate(ordered, turns, run_id, baseline_seq, namespaces=self.namespaces)
        observation.generation = generation
        return observation, False

    def correlate_run(
        self, snapshot_or_events: Any, run_id: str, baseline_seq: int, runtime: str = ""
    ) -> ActivityObservation:
        """Correlate a loaded snapshot (or event list) with one run."""
        if isinstance(snapshot_or_events, (list, tuple)):
            events = list(snapshot_or_events)
            generation = ""
            snapshot: Any = ActivitySnapshot(state="available", events=tuple(events))
        else:
            snapshot = snapshot_or_events
            events = list(snapshot.events)
            generation = str(getattr(snapshot, "generation", "") or "")
        turns = list(derive_turns(snapshot, runtime=runtime or self.runtime))
        observation = correlate(events, turns, run_id, baseline_seq, namespaces=self.namespaces)
        if not observation.generation:
            observation.generation = generation
        return observation

    def find_exact(self, runtime_id: str, native_id: str, *, limit: int = 50) -> dict | None:
        """Find one native session by exact id through ``seshkit list``."""
        if not native_id:
            return None
        sessions = list_native_sessions(runtime_id, limit=max(limit, 200))
        for session in sessions:
            if session.get("id") == native_id:
                return session
        return None
