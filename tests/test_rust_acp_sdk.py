"""Real-stdio ACP v1 acceptance tests against the native Rust `seshctl acp` binary.

Exercises the official Python `agent-client-protocol` SDK (`spawn_agent_process`)
over a real stdio child process AND validates wire payloads against the vendored
released schema (`tests/fixtures/acp/schema-v1.27.0.json`).
"""

from __future__ import annotations

import asyncio
import json
import subprocess
from pathlib import Path
from typing import Any

import jsonschema
import pytest
from acp import PROTOCOL_VERSION, RequestError, spawn_agent_process

REPO_ROOT = Path(__file__).resolve().parents[1]
RUST_BIN = REPO_ROOT / "target" / "debug" / "seshctl"
SCHEMA_PATH = REPO_ROOT / "tests" / "fixtures" / "acp" / "schema-v1.27.0.json"


def _load_schema() -> dict[str, Any]:
    return json.loads(SCHEMA_PATH.read_text(encoding="utf-8"))


class _RecordingClient:
    def __init__(self) -> None:
        self.updates: list[tuple[str, Any]] = []

    def on_connect(self, conn: Any) -> None:
        self.conn = conn

    async def session_update(self, session_id: str, update: Any) -> None:
        self.updates.append((session_id, update))


def test_rust_acp_official_sdk_stdio_lifecycle_and_errors(tmp_path: Path) -> None:
    if not RUST_BIN.exists():
        pytest.skip("Rust binary not built; run `cargo build -p seshctl-cli` first")

    root = tmp_path / "acp-root"
    client = _RecordingClient()

    async def _run() -> None:
        async with spawn_agent_process(
            client,
            str(RUST_BIN),
            "acp",
            "--runtime",
            "opencode",
            "--root",
            str(root),
            "--namespace",
            "sdk-e2e",
            use_unstable_protocol=True,
        ) as (conn, _proc):
            init = await conn.initialize(PROTOCOL_VERSION)
            assert init.protocol_version == 1
            assert init.agent_capabilities is not None
            assert init.agent_capabilities.load_session is True
            assert init.agent_capabilities.prompt_capabilities is not None
            assert init.agent_capabilities.prompt_capabilities.image is False
            assert init.agent_capabilities.mcp_capabilities is not None
            assert init.agent_capabilities.mcp_capabilities.http is False
            assert init.agent_capabilities.mcp_capabilities.sse is False

            # Read-only session/list succeeds without creating storage
            page = await conn.list_sessions()
            assert page.sessions == []
            assert not root.exists(), "list_sessions must remain side-effect free"

            # Unattached session/prompt must fail with -32002 (no auto-resume)
            with pytest.raises(RequestError) as exc_info:
                await conn.prompt(
                    prompt=[{"type": "text", "text": "hello"}],
                    session_id="ses_missing_1234",
                )
            assert exc_info.value.code == -32002

            # Idempotent close on unknown session succeeds cleanly
            await conn.close_session("ses_missing_1234")

    asyncio.run(_run())


def test_rust_acp_wire_payloads_conform_to_released_schema_v1_27_0(tmp_path: Path) -> None:
    if not RUST_BIN.exists():
        pytest.skip("Rust binary not built; run `cargo build -p seshctl-cli` first")

    schema = _load_schema()
    validator = jsonschema.Draft202012Validator(schema)

    root = tmp_path / "schema-root"
    requests = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1}},
        {"jsonrpc": "2.0", "id": 2, "method": "session/list", "params": {}},
        {
            "jsonrpc": "2.0",
            "id": 3,
            "method": "session/new",
            "params": {"cwd": "/tmp", "mcpServers": [], "additionalDirectories": ["/var"]},
        },
        {
            "jsonrpc": "2.0",
            "id": 4,
            "method": "session/close",
            "params": {"sessionId": "ses_nonexistent"},
        },
        {
            "jsonrpc": "2.0",
            "id": 5,
            "method": "session/prompt",
            "params": {"sessionId": "ses_nonexistent", "prompt": [{"type": "text", "text": "hi"}]},
        },
        {"jsonrpc": "2.0", "id": 6, "method": "session/fork", "params": {}},
    ]
    wire_in = "\n".join(json.dumps(r) for r in requests) + "\n"
    proc = subprocess.run(
        [str(RUST_BIN), "acp", "--runtime", "codex", "--root", str(root)],
        input=wire_in,
        capture_output=True,
        text=True,
        check=False,
    )
    assert proc.returncode == 0, proc.stderr
    lines = [json.loads(line) for line in proc.stdout.strip().splitlines()]
    assert len(lines) == len(requests)

    for idx, msg in enumerate(lines, start=1):
        errors = list(validator.iter_errors(msg))
        assert not errors, f"Response #{idx} failed schema-v1.27.0: {errors[0].message}\n{msg}"

    assert lines[0]["result"]["protocolVersion"] == 1
    assert lines[1]["result"]["sessions"] == []
    assert lines[2]["error"]["code"] == -32602
    assert "result" in lines[3]
    assert lines[4]["error"]["code"] == -32002
    assert lines[5]["error"]["code"] == -32601
