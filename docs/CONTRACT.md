# Shared implementation contract

Status: implementation boundary for 0.1.5 (host-supplied terminal server binding on top of the 0.1.4 superseded-turn settlement, atomic queued cancellation, message withdrawal and target-wait message handling), 2026-12-02; verified by the
release gate (see README). Later changes keep this contract backward
compatible or bump the version.

## Package and dependencies

Distribution/CLI: `seshctl`; import: `seshctl`; initial version 0.1.0. Python >=3.10,<3.15 initially, matching the published optional ACP SDK. Core is standard-library only; optional `history` uses SeshKit >=0.3.2, optional `acp` uses official `agent-client-protocol>=0.12.1,<0.13`. Dev dependencies include pytest, pytest-asyncio, Ruff, Pyrefly, build and schema validation as needed.

Top-level imports must not load ACP, SeshKit, a UI framework, native histories, storage or terminals. Public API lives in explicit modules; lazy top-level conveniences are allowed. Library metadata cannot contain local checkout paths. uv may pin SeshKit to its existing immutable published wheel; final host integration uses a versioned library artifact, not an editable/path dependency.

## Foundation modules

### errors

`ControlError(code, message, exit_code=1, *, hint=None, next_commands=None, details=None)` retains the extraction source's observable fields. Stable codes distinguish usage, not-found, conflict, unavailable/unsupported, timeout, uncertain delivery, lost ownership, upstream execution failure and best-effort exhaustion (`create_exhausted`). The CLI maps errors to `{ok,data,error,meta}` — argparse usage errors included, except the ACP entry whose stdout stays protocol-clean; ACP uses protocol errors, not the CLI envelope on the wire. Preserve the native error/evidence without exposing credentials.

### runtime

- `LaunchPlan`: immutable `argv: tuple[str,...]`, `cwd: str | None`, `env: Mapping[str,str]` with an empty default; never a shell command.
- `build_create_plan(runtime, cwd, *, model=None, native_id=None, auto_approve=False, mcp_servers=()) -> LaunchPlan`.
- `build_resume_plan(runtime, session, *, auto_approve=False, mcp_servers=()) -> LaunchPlan`, where session is a normalized mapping with exact `id`/`path`/`cwd` fields. Do not rescan to guess the session. Preserve native resume identity and fail rather than create a blank replacement.
- `runtime_profile(runtime)` provides executable aliases, availability, interrupt keys, composer/readiness helpers and explicit capability limitations. Backend-specific behavior does not leak into host callers.
- A host may supply a runtime profile/registry, so support is not hard-coded to one downstream allowlist. Built-in profiles adapt `claude`, `codex`, `opencode`, `cursor`, `pi`, `antigravity`. No dormant runtime maintenance is authorized.
- Preserve caller defaults. Source-host approval behavior is supplied explicitly with `auto_approve=True`; the generic library does not globally relax approvals. Model override is per launch and observed model stays separate.
- MCP configuration must be per-session/process and private; never persist credentials in plans returned for display, logs, snapshots, model context or global config. This includes every intermediate launcher: moving a secret from `LaunchPlan.env` into tmux `-e NAME=value` argv is prohibited. CLI users need an explicit non-argv input channel for secret-bearing MCP configuration. Existing inline syntax remains available for non-secret input. Environment transport is not hostile-user isolation. Unsupported configuration fails before launching.

### store and correlation

Extract the existing `RunStore`, stable state constants, `digest`, `run_version` and error/exit semantics with configurable root and supervisor/host identity. Default root is `XDG_CONFIG_HOME/seshctl/control`; source-host wrappers inject their historical root and names. The existing host store remains exactly `<host root>/runs.sqlite3`; use the store's default-file selection explicitly rather than silently migrating to a namespace-suffixed new database. Marker, actor and supervisor identifiers are independent of the filename. Read-only access never creates storage. Existing same-transaction audit and immutable idempotency semantics are preserved.

Extract `marker`, `wire_prompt`, `own_message`, `has_marker`, `compact_event`, `correlate` and `build_result` into `correlation`, allowing an explicit marker namespace. This module is the sole implementation; `history` may wrap it for `ActivityObservation` types but must not duplicate correlation, marker matching or usage/result aggregation. The neutral default must not mention a downstream product. Compatibility hosts may select their legacy marker namespace. `marker(run_id, message_id, namespace)` emits a compact correlation tag `[<ns_tag>:<short_run>]` for `"initial"` messages (or `[<ns_tag>:<short_run>.<message_id>]` for follow-ups), where `<ns_tag>` is derived deterministically from `namespace` (multi-segment hyphen/underscore/space names use lowercase initials such as `"session-control"` → `"sc"`, single-word names lowercase verbatim such as `"demo"` → `"demo"`) and `<short_run>` is the first 8 hex characters after `run_` (or the full hex suffix when shorter). `own_message` and `has_marker` accept both the compact format and the legacy `[<namespace> run=<run_id> message=<message_id>]` format for backward compatibility with existing histories. Only native user-message evidence can establish input recording; quoted markers in assistant/tool output cannot. SeshKit events/turns are accepted through their public attributes, not reparsed from raw native files. Usage observations are not blindly additive when repeated native evidence represents the same usage.

`project_event(event, *, text_limit=None)` is the shared full-fidelity projection for native content delivery, retaining available message/call identity, roles, result/error records and provenance without parsing raw history. `compact_event` keeps the historical bounded query shape. `build_result(observation, *, text_limit=20000)` retains that host-compatibility default; selecting `text_limit=None` supplies the complete final response for neutral protocol delivery. Engine live/load/result paths must explicitly choose full fidelity; bounded summaries and synthetic omission suffixes cannot be presented as full native responses. The underlying interpretation remains SeshKit-owned. Live publication records successful durable append before marking an observation published; projection/storage errors cannot silently discard native content. Identical repeated observations deduplicate, while an expanded cumulative observation at the same native sequence must preserve its new content under the same native identity. Storage pagination cursors remain distinct from native sequence/generation.

## Shared models (models.py)

### best-effort start (`seshctl.besteffort`)

`create_session_best_effort(controller, cwd, *, prompt, model, mcp_servers, runtimes, attempts_per_runtime, backoff_base, backoff_cap, confirm_window, request_id, actor)` is the engine behind the `session create` auto mode (`--runtime` omitted). It consumes only the `SessionController` port plus the runtime availability probe (executable presence, never login/quota; a controller-declared `capabilities["available"]` wins when present). Policy, observable in the returned/raised attempt log: caller-level errors abort; `unavailable`/`unsupported` skip a candidate without retry; other create/submit failures retry the same runtime with capped exponential backoff, then fall back; a first turn that reaches terminal `failed` inside the confirm window is closed and never retried on the same runtime; `completed`/`interrupted`/`unknown` and a still-running turn (window timeout) are reported as started — unknown outcome is never retry permission. Total failure raises `create_exhausted` with the full attempt log in `details`. An explicit `--runtime` on `session create` bypasses this module entirely and keeps the single-attempt contract.

Use typed dataclasses/Protocols; JSON serialization is explicit. Fields below are the public contract; implementations may add optional fields without requiring callers to supply them.

- `SessionHandle`: `id: str` (opaque local control ID), `runtime: str`, `cwd: str`, `native_id: str | None`, `instance_id: str | None`. Native IDs are exact and never replaced by a shortened local control ID.
- `ControlEvent`: `seq: int`, `kind: str`, `session_id: str`, optional `run_id: str | None`, `data: dict`, `evidence: str` (default `unknown`), `generation: str` (opaque). Event sequence is meaningful only within its generation; replay/reset is explicit.
- `RunResult`: `run_id: str`, `state: str` (`completed`, `failed`, `interrupted`, `unknown`), optional `final_response`, `stop_reason`, `error` (structured dict), and `evidence` (default `unknown`). Stop reasons reflect actual evidence; unknown cannot masquerade as `end_turn` or `cancelled`.

## Controller port (models.SessionController)

The ACP adapter accepts any object satisfying this async port; production CLI uses `controller.LocalController`. Methods exchange the models above. A backend used only in tests cannot become the undocumented production implementation.

```python
# Interface declaration in prose; not executable implementation.
def capabilities(self, runtime: str) -> dict: ...
async def create(
    self, runtime: str, cwd: str, *, model: str | None = None, mcp_servers=(), actor: str = "local-user"
) -> SessionHandle: ...
async def resume(
    self, session_id: str, *, cwd: str | None = None, mcp_servers=(), actor: str = "local-user"
) -> SessionHandle: ...
async def start_turn(
    self, session_id: str, prompt: list[dict], *, request_id: str, on_busy: str = "queue", actor: str = "local-user"
) -> str: ...  # durable run ID
# watch is an async iterator; calling it does not itself require await.
def watch(self, run_id: str, *, after: int = 0): ...  # AsyncIterator[ControlEvent]
async def wait(self, run_id: str, *, timeout: float | None = None) -> RunResult: ...
async def interrupt(self, run_id: str, *, actor: str = "local-user") -> None: ...
async def close_session(self, session_id: str, *, actor: str = "local-user") -> None: ...
async def list_sessions(self, *, cwd: str | None = None, cursor: str | None = None) -> dict: ...
async def load_history(self, session_id: str) -> list[ControlEvent]: ...
```

`LocalController` accepts explicit `root: Path | None`, `namespace: str`, runtime/terminal/observer hooks and approval policy. Constructor is side-effect free. Injectable host hooks are documented in [BACKENDS](BACKENDS.md) and must not reverse-import a host. Persisted SDK/CLI operations on the same root/namespace share process-owned target/input locks and one authoritative operation store. Different namespaces are not tenant security isolation.

Prompt content uses ACP-shaped content blocks for an interchange structure, without importing the ACP SDK into core. Canonical block types are `text` and `resource_link`; `resource_link` has `uri` plus optional `name`/`title`/`mimeType` metadata. A legacy neutral `resource` alias, if retained, means only a URI link and must not be confused with ACP embedded `resource` content. Normalize at the foundation boundary and use the canonical form between components. Plain text and resource links are baseline for ACP; rich content is explicitly supported or rejected. Resource data is not silently flattened in ways that lose meaning. `on_busy` distinguishes queue, steer and reject; unsupported true steering must not become a queued follow-up disguised as successful steering. Admission evaluates bounded `queue_timeout` expiration first before busy/waiting/idle dispatch so an expired run never dispatches late when a session turns idle, and `on_busy="reject"` fails fast with `delivery="rejected"` / `error.code="target_busy"` when contending behind an earlier run owning the target lock.

`start_turn` returns after durable acceptance; `watch` and `wait` prove later states. Its idempotency identity covers immutable caller intent, not a native history path learned asynchronously after acceptance. An identical request must converge before or after exact native binding, including a reopened controller and existing stored requests; caller payload changes still conflict, and binding updates never authorize replay. A wait timeout never cancels work. Reusing an immutable request ID returns the existing operation; a changed payload conflicts. `interrupt` requests cancellation of that exact run, never an unrelated current turn: `RunStore.cancel_queued(run_id, actor, key, expected)` atomically cancels `delivery="accepted"` and `execution="queued"` runs locally (`delivery="rejected"`, `execution="interrupted"`, `error.code="cancelled"`), and falls back to enqueuing a control `interrupt` once dispatch/execution has started (while `_wait_for_target()` also drains queued messages so pre-dispatch cancellations settle while blocked on a target lock). Queued follow-up/control messages (`state="queued"`) may be withdrawn via `RunStore.withdraw_message(run_id, message_id, actor, expected)` (`state="withdrawn"`), which does not block settlement. In `SupervisorRunner.observation_changes()`, when native history shows a later user turn has already superseded the correlated turn (`current_turn=False`) and no own follow-up message remains unrecorded, the superseded turn settles without waiting on the later turn's live phase, screen quietness, or trailing reply shape (`mixed` attribution settles as `unknown`/`mixed_attribution`, and an unresolved outcome settles as `unknown`/`turn_superseded`). `wait`/terminal evidence establishes actual stop. `close_session` cancels and releases owned resources but never deletes history. An explicit detach/shutdown extension may stop observing without cancelling accepted work; that is not close.

## ACP adapter and CLI

The protocol adapter is `acp.ControlAgent`, constructed with `controller: SessionController` and an explicitly selected runtime. Prefer one runtime per ACP invocation so initialize capability claims are truthful for every session on that connection; do not combine the strongest capabilities from different runtimes.

`python -m seshctl acp --runtime <id>` serves ACP stdio. SDK `run_agent` owns framing and lifecycle where applicable. `python -m seshctl describe|version|doctor|plan|session|run ...` provides a separate agent-friendly JSON CLI sharing the same controller. `--root` and `--namespace` make isolated use/test setup explicit. ACP stdout is protocol messages only; ordinary CLI JSON envelopes are never inserted into it.

ACP v1 `session/prompt` stays pending until its corresponding run settles while updates stream. Preserve latest-schema capability negotiation, load versus resume semantics, actual cancellation confirmation, stdio MCP baseline and per-session configuration. Stdio MCP is required baseline, not an optional capability: the production serving entry rejects selected profiles that cannot honor it before opening an ACP connection. SDK/CLI control remains available for those runtimes. All live/load/final native content paths must explicitly select the shared lossless projection; a helper-level test does not prove the production chain. Unsupported optional features are not advertised. Client filesystem/terminal delegation and approval bridging are not fabricated from post-execution history. Protocol errors and diagnostic metadata report unavailable/unknown outcomes without inventing standard stop reasons.

Locking, exact-instance/binding, recovery and reader-lifetime rules: one lock
owner per session; resume/close/detach share the lifecycle lock; live panes
that are not verifiably owned are never adopted or killed; readers have one
owner with explicit teardown; accepted work is reconciled, never replayed
when uncertain. See [BACKENDS](BACKENDS.md). ACP baseline/optional behavior
and SDK differences are recorded in [ACP](ACP.md). This port is a selected
implementation contract, not evidence that every backend/profile has passed
those requirements.

## Source-host integration

Replace generic mechanisms with imports/delegation to the independent package. Keep legacy names/exports as thin compatibility facades where existing callers/tests depend on them. The host injects its state root, actor/marker namespace, auto-approval policy and managed identity preparation; the library never infers these from host-prefixed environment variables. Preserve existing query/plan read-only contracts, tmux/socket ownership, working/waiting protection and live input behavior. A host that already owns a long-lived tmux server consumes `terminal.TmuxBackend` with a `ServerBinding` (existing socket name, its own interactive call budget, and its existing per-pane lock file path) instead of keeping a second input/liveness implementation; the binding is a client attachment, never ownership of the host's panes. Do not implement a new runtime parser or route ordinary host control through an ACP subprocess.
