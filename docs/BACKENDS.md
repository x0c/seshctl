# Control backends

Status: engine implementation revised per Pi reliability review (R3–R8) and
acceptance-2 corrections, 2026-10-30. This records the extracted
runtime/terminal mechanisms, host injection hooks, SeshKit observation,
process/input ownership, persistent supervision, cancellation evidence and
tested per-runtime limits. No runtime or platform coverage is claimed beyond
the evidence in the last section. Tests never attach to, stop or mutate
existing user sessions. Native history interpretation remains owned by
SeshKit.

## Table of Contents

<!-- toc:begin -->
- [Supported CLI versions](#supported-cli-versions)
- [Modules](#modules)
- [Extracted mechanics and source attribution](#extracted-mechanics-and-source-attribution)
- [Runtime profiles (from foundation `runtime.py`, verified 2026-10-30)](#runtime-profiles-from-foundation-runtimepy-verified-2026-10-30)
- [Planned inbound ACP client backend (2026-12-11, not yet implemented)](#planned-inbound-acp-client-backend-2026-12-11-not-yet-implemented)
- [Host-supplied server binding (`terminal.ServerBinding`)](#host-supplied-server-binding-terminalserverbinding)
- [Host injection hooks](#host-injection-hooks)
- [SeshKit observation](#seshkit-observation)
- [Ownership, durability and cancellation](#ownership-durability-and-cancellation)
- [Tested limits (evidence, not coverage claims)](#tested-limits-evidence-not-coverage-claims)
  - [Local launch and input re-verification (0.1.1, 2026-11-13)](#local-launch-and-input-re-verification-011-2026-11-13)
<!-- toc:end -->

## Supported CLI versions

Compatibility tracks the latest released CLI; generated plans do not branch by
version. The 2026-11-13 baseline covered Claude Code 2.1.303, Codex CLI
0.137.0, OpenCode 1.19.5, Cursor Agent 2026.09.23-86fc751, and Pi 1.5.2.
The 2026-12-11 synthetic replay passed with OpenCode 2.5.1's default resume argv
using a dedicated fixture service port, and also passed with `--standalone`.
With Codex 0.172.0 bundled by `codex-acp` 2.13.0, `--no-daemon` let the
fixture resume after the macOS sandbox blocked the daemon's setuid `ps`.
These isolated diagnostics do not change generated launch plans.

## Modules

| Module | Owns |
|---|---|
| `terminal.py` | Owned tmux hosting on root+namespace sockets, launch-instance identity, private per-session env rendezvous (never `-e` argv), verified paste/submit, readiness, runtime interrupt sequences, pane liveness, input locks. Stdlib only. |
| `history.py` | Thin typed wrappers over the sole shared correlation implementation plus stdlib CLI adaptation over the standalone `seshkit` binary (`read-history --view activity`, `list`, `read-history`). Zero Python `seshkit` package dependency, no raw native parser, no duplicated correlation algorithm. |
| `supervisor.py` | Generic per-run supervision (admit, deliver once, observe, settle) over injected `SupervisorHooks`; run/target file locks; crash recovery without replay; detached entry. Usable by `LocalController` and by the existing host. |
| `controller.py` | Production `LocalController` implementing the `SessionController` port; durable session registry; exact native binding; plan/host/submit/wait/interrupt/close/detach; shared hook builder used in-process and detached. |

## Extracted mechanics and source attribution

Adapted from Corral (MIT, corral contributors); product coupling (layout,
titles, attention boards, transport, notifications) was deliberately left
behind:

- `terminal.py`: `embed.py` (`host_session` detached launch, `capture`,
  per-call paste buffers, send-result classification, `pane_liveness`
  three-state probe) and `keepalive.py` (dedicated server socket, clean
  child env, same-name pane reuse). The control-channel fast path, theme/OSC
  handling, viewer registries and navigation state were not carried over.
- `supervisor.py`: `control_worker.py` `Supervisor` (admission with
  queue/steer/reject, dispatch-once with certain-rejected vs
  uncertain-unknown, SeshKit correlation loop, native-settles-at-once vs
  inferred-settles-after-quiet, mixed-attribution honesty, crash recovery
  that never retypes) and `control_store.py`/`control.py` (run/target locks,
  idempotency, audit).
- `history.py`: thin wrappers over foundation `correlation` (sole
  implementation of marker/wire/own/compact/correlate/result); stdlib
  subprocess invocation of the standalone native `seshkit` CLI on `PATH`.
- `controller.py`: `remote/sessions.py` (readiness gates, verified submit,
  post-inject liveness, interrupt sequences, resume/host flows,
  composer/draft guards) reduced to hook calls; composer-navigation restore,
  managed identity prep and native-claim preparation stay host-injected.

Two verified environment differences from the source host: this machine's
tmux 3.8 does **not** read stdin on `set-buffer -b name` (`"no data
specified"`, exit 1), so pastes go through `load-buffer -b name -`, which
does; and a missing server reports `error connecting to ...`, which counts
as authoritative target loss (dead), same as `can't find session`.

## Runtime profiles (from foundation `runtime.py`, verified 2026-10-30)

The engine consumes profiles; it does not define runtimes. No native
identity is reserved or fabricated at create time for any runtime: binding
is earned afterwards through exact evidence (see below).

| Runtime | Interrupt keys | Composer rule | Model flag | Resume plan | Binding path |
|---|---|---|---|---|---|
| claude | Escape | between_rules | `--model` | `--resume <exact-id>` | exact-id scan, marker evidence, or host claim |
| codex | Escape | codex_chevron | `--model` | `resume <exact-id>` | marker evidence or host claim (no preassign flag) |
| opencode | Escape, Escape | opencode_bars | `--model` | `-s <exact-id>` | marker evidence or host claim |
| cursor | C-c | cursor_arrow | `--model` | `--resume <exact-id>` | marker evidence or host claim |
| pi | Escape | between_rules | `--model` | `--session <exact-path>` | path-addressed claim or marker evidence |
| antigravity | Escape | antigravity (`between_rules` layout) | `--model` | `--conversation <exact-id>` | marker evidence or host claim |

`capabilities()` reports these honestly per profile: `steer` is false for
every built-in (no true steering in the generic backend), `interrupt`
reflects the key table, `model_selection` reflects the flag table, MCP is
`unsupported` unless a profile declares `supports_mcp`, `resume` states its
exact-locator requirement, `load_history` requires a bound native history.
Availability means executable presence only, never login or quota. The
opencode `-m/--model` (provider/model format) is accepted by the 1.19.5
hosted root command and the selected model shows in the TUI model
selector; an actual model turn was not run, so turn-level effect stays
unverified (a real turn spends quota).

Startup trust dialogs: Claude Code 2.1.303 and Codex CLI 0.137.0 both show a
first-launch workspace/directory trust dialog in an unconfirmed directory
(Claude's default is "No, exit"; Codex's is "Yes, continue"). No launch flag
skips Claude's dialog interactively (only non-interactive `-p` does), and
Codex has no trust flag either. The library never answers a trust dialog on
the user's behalf: a fresh directory needs a one-time confirmation (host
hook or human) before the first submission, after which each runtime itself
remembers the choice.

Antigravity (`agy`) empirical limits (`1.5.8` probed in a disposable workspace):
`--settings` accepts `settings.json` keys only and rejects `mcpServers`
(`Error: --settings: unknown setting "mcpServers"`, exit 1); MCP servers come
only from persistent `mcp_config.json` files (`~/.gemini/config/mcp_config.json`,
`.agents/mcp_config.json`), so `antigravity` declares `MCP_CHANNEL_UNSUPPORTED`.
First launch in an untrusted workspace presents a keyboard-owning prompt whose
footer reads `↑/↓ Navigate · enter Confirm`, caught by `blocked_input_cause`.
`agy acp` exists natively on the `agy` CLI, whereas `seshctl acp`
requires per-session stdio MCP injection and refuses `antigravity` before
serving.

For an existing OpenCode session, verify the exact old session before using a
create-capable command. OpenCode 2.5.1 `run --session <id>` created a session
under a well-formed absent ID and returned success in a disposable workspace.
Neither the exit status nor the matching ID establishes old context. See
[OpenCode CLI commands](https://opencode.ai/docs/cli/commands).

Pi 1.9.1 with installed Rust SeshCtl 0.2.1 (2026-12-11; isolated home, tmux
3.8, loopback inference) exposed two separate regression cases. On first run,
the Radius intro owned input even with the normal footer visible; Enter opened
the auth selector although SeshCtl recorded `submitted`. Direct tmux input also
reproduced it. With only `radiusIntroShown=true` changed in the fixture, the
same request key returned the same run ID and the local model received exactly
one prompt. The reply and correlation marker were present in native history,
but `run wait --timeout 10` timed out and the session record still had
`native_id: null`. First-run readiness and native binding need separate checks.
The fixture toggle is not a recommendation to change user settings.

Baseline acceptance for the Rust controller: its automation-owned Pi terminal
uses the runtime's regular mode at launch, which avoids the fullscreen intro
without changing any settings. It waits for the empty composer before typing;
trust dialogs, drafts and timed-out startup fail before sending input. Pure
native plans for external hosts preserve runtime defaults. Exact binding
consumes SeshKit's `history_path` locator and requires the correlated native
user record in the same workspace, including equivalent filesystem aliases. Before a new
OpenCode process resumes a stored session, the controller must verify the
exact ID and locator through SeshKit; a missing or changed source fails before
launch. Pure plan commands remain side-effect-free. The Rust API centralizes
native fork and external headless continuation argv; hosts still pick the
source and decide when a native fork is available.

## Planned inbound ACP client backend (2026-12-11, not yet implemented)

SeshCtl's existing `seshctl acp` command is an **outward** ACP server. To reduce
per-runtime headless maintenance without replacing the default hosted-terminal
backend, inbound ACP client support is planned in stages:

1. **Baseline fixes first (completed 2026-12-11):** Resolved the two Pi 1.9.1
   hosted-terminal regressions above (first-run intro input capture and
   `native_id: null` wait timeout), guarded OpenCode native resume
   (`opencode run --session <id>`) so missing IDs fail closed instead of
   silently creating a new session, and exposed explicit `--actor`,
   `--auto-approve`, and exact `id`/`instance_id`/`runtime:native_id` handle
   resolution in the Rust CLI for downstream consumers such as workflow engines.
2. **Pilot (OpenCode, completed 2026-12-11):** Added `seshctl_core::acp_client`
   as an opt-in `--backend acp` client speaking ACP v1 JSON-RPC over stdio to
   native `opencode acp` (zero Node/`acpx` runtime dependency). Run locks,
   idempotency, audit logging, permission policy (`allow_once` with
   `--auto-approve`, `reject_once` by default), live `assistant_delta` event
   streaming and `session/cancel` interruption remain in SeshCtl. Missing IDs
   fail closed (`not_found`), switching an existing session between `acp` and
   `tmux` is refused (`conflict`), non-JSON stdout noise is ignored, and
   completion evidence is strictly `acp_prompt_response`. Verified against both
   a deterministic fake ACP server and real OpenCode 2.5.1 with loopback
   inference (native seed → exact import → cross-process old-context recall →
   missing-ID fail-closed → cancel).
3. **Expansion (Wave 2a + Antigravity completed 2026-12-11; Cursor gated):**
   - *Enabled (5 of 6 active runtimes):* `seshctl_core::acp_client` exposes an
     explicit per-runtime `AcpRuntimeSpec` table (reported by
     `seshctl doctor --json` under `inbound_acp`) enabling `--backend acp` for
     **OpenCode** (`opencode acp`), **Codex** (`codex-acp`, filtering adapter
     model-metadata warning chunks), **Claude Code** (`claude-agent-acp`),
     **Pi** (`pi-acp`, `session/load`-only with `supports_silent_resume: false`,
     `supports_stdio_mcp: false`, and startup version banner filtering), and
     **Antigravity** (`agy acp`, verified cross-process exact resume and recall
     on 1.5.29, `supports_stdio_mcp: false`). Each supports an explicit
     `SESHCTL_ACP_CMD_<RUNTIME>` override.
   - *Remaining gate (Cursor):* **Cursor** (`agent acp` 2026.12.10-bbb5732)
     requires interactive `agent login` plus ACP `authenticate(cursor_login)`
     (timed out in non-interactive probe); it stays honestly marked
     `enabled: false` (`unsupported`) until authenticated cross-process
     verification passes. The hosted terminal backend remains its active path.

## Host-supplied server binding (`terminal.ServerBinding`)

A host that already owns a long-lived tmux server (its own socket name, its
own panes and viewers) reuses this module's verified input and liveness
instead of keeping a second implementation, without this library taking
ownership of that server:

- `socket` addresses the host's existing server rather than the derived
  `seshctl-*` one, and is the stable identity hashed into pane lock files, so
  every host process passes the same name;
- `call_timeout` lets an interactive host keep its own latency budget (a
  keystroke path cannot wait the 10 s supervised-run default);
- `lock_path(pane)` supplies the host's existing per-pane lock file, so an
  in-place upgrade keeps exactly one cross-process lock namespace while an
  older build is still running. Without it, locks move to a derived file and
  two builds running at once would no longer exclude each other.
- Optional non-destructive CLI satisfaction surveys that temporarily replace
  the composer box at the bottom of the screen (such as Antigravity's
  `How's the CLI experience so far? … [0] Skip` or Claude Code's
  `How is Claude doing this session? … 0: Dismiss`) are detected only in the
  bottom footer after `blocked_input_cause` passes and `composer_region` is
  absent, auto-dismissed with bounded retries and a cooldown, and followed by
  a cold-start settle wait before pasting so the dismiss key never leaks into
  the restored prompt. Security, workspace-trust, hooks-review, login, and
  confirmation dialogs always remain fail-closed.

A bound backend fabricates no ownership record: `owned_panes()` stays empty,
`host()` still refuses to adopt live panes, and `close()` refuses without a
record. The binding is a client attachment for verified input, liveness and
submission; pane lifecycle remains with the host. Pane locks are cached
weakly so a long-lived host does not accumulate one descriptor per pane it
has ever typed into; exclusion is the advisory file, not the object.

## Host injection hooks

`SupervisorHooks` (`supervisor.py`) is the full interface. Every side
effect is a named callable; missing callables raise `TargetError` with a
stable code instead of guessing:

- `resolve_target(session_ref) -> dict`: exact session mapping with
  `id/source/runtime/cwd/path/pane/live` plus `native_id/title/
  identity_evidence`. No newest-file/cwd/PID guessing.
- `target_busy(session) -> bool`, `target_waiting(session) -> bool`:
  admission gates for queue/steer/reject.
- `host_fresh(spec, ident) -> {session_ref, pane, native_id?}`: launch and
  host a create run. Repeated idents must reuse the pane, never launch twice.
- `prepare(session_ref, deadline) -> baseline`: readiness gate (startup
  markers, blocked-dialog refusal, composer checks live here).
- `submit(session_ref, wire_text)`: verified paste plus submit. Raises
  `CertainFailure` (nothing injected, retryable) or `UncertainDelivery`
  (unknown, never replayed).
- `verify(session_ref, baseline)`: post-inject liveness gate; only a
  proven-dead pane becomes uncertain.
- `interrupt(session_ref)`: the runtime's own key sequence, separate writes
  with a gap. Never resumes or recovers.
- `answer(session_ref, request_id, answers) -> {status, detail}`:
  structured question path; only `delivered` counts as submitted.
- `steer(session_ref, wire_text)`: true mid-turn steering. Backends without
  it raise `CertainFailure("steer_unsupported", ...)`; the controller rejects
  `on_busy="steer"` up front for the same profiles.
- `open_observation(binding) -> handle` / `poll_observation(handle, run_id,
  baseline_seq) -> (observation, reset, state)` /
  `close_observation(handle)`: SeshKit reader lifecycle. Exactly one reader
  and cursor live per handle; polls are incremental, teardown closes it.
  `reset=True` with established attribution means the native history was
  replaced and the run becomes unknown. Hosts own this lifecycle, so
  continuation-following (e.g. superseded histories) belongs inside the
  host's `poll_observation`, not in a second engine executor.
- `baseline_of(binding) -> int`: last native seq before dispatch (-1 unknown).
- `bind_native(binding) -> binding|None`: resolve the exact native session
  (exact id, marker evidence, or host claim). Corral's `_bind_native`
  adapts here 1:1 (its True/False/"locked" maps to binding/None/retry);
  mid-observation continuation stays inside the host's poll implementation.
- `is_alive(session_ref) -> alive|dead|unknown`: only authoritative
  target loss is `dead`. Timeouts and spawn failures stay `unknown` and
  never trigger cleanup or a competing resume.
- `screen_hash(session_ref) -> str|None`, `phase(session_ref)`:
  `working|waiting|idle|unknown` for the inferred-settlement quiet window.
- `list_questions(session_ref) -> [...]`: pending interaction records.
- `close_owned(session_ref)`: release the owned pane/process for `close`.

`HostHooks` (`controller.py`) covers host-owned preparation:
`prepare_launch(plan, runtime, ident) -> (plan, env)` for managed identity,
`restore_composer(pane, runtime)` for composer-navigation restore,
`session_title(spec)`, and `claim_native(session_ref, runtime, pane,
native_hint) -> {native_id, history_path, evidence}` for proven managed
process/history claims on runtimes without preassignable ids.
`controller.build_hooks(...)` is the single shared builder used both
in-process and by the detached supervisor factory; there is no second
executor. Custom in-process ports with the default detached factory are
rejected before acceptance unless a serializable factory is supplied.

To delegate the existing host executor instead of keeping a second one:
implement `SupervisorHooks` with the host's terminal/observer and call
`run_supervisor(store, run_id, hooks)`. The runner never takes the run lock
itself (sole ownership stays at the entry); host entry points must not
re-enter it either.

## SeshKit observation

Uses only the standalone native `seshkit` CLI executable (`>=0.3.20` on `PATH`
or `SESHKIT_BIN`; zero Python `seshkit` wheel dependency): `seshkit read-history
--view activity` (`seshkit.activity/v1`) for ordered typed events, turn ranges,
native-versus-inferred outcomes, structured errors, tool results, usage, and
question interactions across all six controlled runtimes (`claude`, `codex`,
`opencode`, `cursor`, `pi`, `antigravity`); `seshkit list --runtime <id>
--include-missing-cwd --fields ...` for exact-id and cwd-bounded candidate
discovery; and `seshkit read-history` for marker-evidence user prompts.
Load states `available`/`empty` are usable; missing/unreadable/unsupported
histories raise `HistoryError` and the run stays unknown. The stateful native
reader checks file/WAL/companion metadata first so unchanged polls spawn zero
subprocesses, emits generation `"1"` (`reset=True`) on cold materialization,
and bumps generation with `reset=True` whenever primary file identity or the
prior event prefix changes (`history_reset`), never silently rebinding. Turn `status`
values settle `completed`/`failed`/`interrupted` (`rejected` maps to
`failed`); `awaiting_input`, pending interactions and a `waiting` phase mean
`waiting_input`, never terminal. Native evidence settles immediately;
inferred evidence settles only after history and screen quiet plus no
`working`/`waiting` phase (default 8 s, configurable). `mixed` attribution
with a terminal outcome settles `unknown` (`mixed_attribution`), never an
exclusive result. Wire markers default to the foundation correlation
namespace `session-control`; compatibility hosts inject their legacy
namespace explicitly (generic code hardcodes none). Prompt blocks are
canonical `text`/`resource_link` (`resource` is the legacy URI-only alias);
the wire rendering keeps each link's metadata on an explicit line.

Losslessness note: `history.project_event` / `build_result(..., text_limit)`
delegate to `correlation.project_event` / extended `build_result`, which the
foundation has landed — replay and final responses are complete by default
(`text_limit=None`) and capped only on explicit request. The delegation was
verified live (5000-char event round-trips uncapped; capped projection
applies the bound). No second projection algorithm lives in the engine.

## Ownership, durability and cancellation

- One tmux server socket per control root and exact namespace
  (`seshctl-<short>-<hash12>` over root + case-sensitive namespace); pane names
  are handles only. Pane records (`panes/<socket>-<pane>.json`) persist the
  socket, namespace, root, runtime, ident and the live `(pane_id, pane_pid)`
  instance. Reuse and close verify the current instance against the record:
  a replacement process under a reused name is never adopted or killed, and
  an unreadable instance is never proof. Records are removed only after
  proven death.
- Run locks (`run:<id>`) and target locks (`target:<session>`) are
  cross-process `fcntl` locks under `<root>/locks`, shared by every process
  on the same root. Runs on one session dispatch while an older unsettled
  run holds the target lock, bounded by the spec's queue timeout. A separate
  `lifecycle:<session>` lock serializes resume/close/detach binding changes
  (short operations only; supervisors never hold it, so close works during
  active runs).
- Pane input locks are reentrant thread locks with one advisory file lock at
  the outer edge (`terminal.PaneInputLock`); `submit_text` holds the pane
  lock across paste-to-Enter so concurrent writers cannot concatenate lines.
  Paste buffers are unique per call.
- Per-session environment travels through a single-use private Unix-socket
  rendezvous, never through tmux `-e`/`set-environment` argv, server-global
  state or secret files. The payload is serialized and size-checked before any
  tmux call or pane exists, so an oversized/unencodable env never creates
  (then kills) a pane and never leaves a rendezvous directory. The pane
  starts a stdlib launcher whose argv carries only the socket path plus the
  target argv (multi-arg shell-command runs directly without a shell,
  preserving quoting/Unicode/newlines); the launcher fetches the JSON env
  over the socket and execs the target with `os.execvpe`. The 0700 rendezvous
  directory is unlinked on every path. The authoritative creation witness is
  the atomic `new-session -P -F "#{pane_id}:#{pane_pid}"` stdout parsed from
  that same server call (never a by-name post-launch query, which is only a
  later observation compared against the witness); unreadable/forged output
  aborts with no register, no secret handoff and no kill. The live identity
  is compared against the witness BEFORE the rendezvous accept and AGAIN
  after accept immediately before sending, so a replacement before accept or
  between accept and send receives zero secret bytes (connection closed
  unsent). Delivery
  failures clean up only that exact witnessed instance by signalling the
  pinned witnessed pid (SIGTERM, then SIGKILL; never a reusable session name
  or pane id, both of which can be reused after a server restart). A
  replacement/foreign process, an unreadable instance, or a missing witness
  is left alone, and finish verifies the witness before recording (never a
  blind `kill-session -t <name>`). Errors never format values into messages,
  and `TimeoutExpired` objects never hold secrets because secrets are never
  passed to `subprocess.run`. Same-user namespaces prevent mistakes, not
  hostile-tenant isolation; caller-supplied secret args in `argv` itself
  remain visible by design. CLI `--mcp-servers-file` reads are bounded to
  limit+1 chars; missing/unreadable/invalid-UTF-8 inputs fail as
  `usage_error` without echo or traceback, and inline-vs-file conflict is by
  flag presence, not truthiness.
- Durable intent (spec + audit) precedes side effects. `start_turn` returns
  after acceptance; an identical retry (or explicit `recover_run`) reconciles
  run-lock ownership and relaunches orphaned supervision without replaying
  uncertain writes. `accepted` runs that never dispatched resume safely;
  `dispatching` (or any message stuck in `dispatching`) becomes `unknown` on
  recovery and is never retyped.
- `interrupt(run_id)` enqueues a cancellation for that exact run: before
  dispatch it cancels locally (rejected/interrupted, nothing sent); after
  dispatch it requires positively correlated current-turn evidence, else the
  message is rejected. A delivered interrupt plus quiet evidence confirms
  `interrupted` even when the runtime records no native end.
- `resume` reuses a proven-live owned pane without forking, refuses unknown
  liveness, refuses live-but-unowned panes as lost ownership (never starts a
  competing process on the same history), recovers only provably dead panes
  through the exact native plan, preserves id/path/cwd/title, validates cwd
  overrides, serializes per target, and never resumes a closed session.
- `close_session` holds lifecycle ownership, re-reads the session, releases
  the pane only when actually gone (uncertain kills keep the binding and
  raise), cancels pre-dispatch runs, interrupts active ones, preserves
  natural completions racing the cancel, and marks closed without deleting
  history. `detach_session` only marks the session detached while accepted
  work continues.
- Crash settlement: failure before input is `rejected`/`failed`; anything
  later is `unknown` with the original error preserved.

## Tested limits (evidence, not coverage claims)

- Real owned-terminal path: disposable echo agent on unique sockets —
  host/capture/liveness/close, multiline/Unicode paste/submit round-trip,
  private env delivery with hostile characters and per-session scope (no `-e`
  argv, no server-global leak, preflight oversize/unencodable refusal without
  orphan, replacement-during-handshake left alive, exact-instance cleanup),
  `C-c` interrupt killing the pane process, two concurrent writers landing
  intact, socket isolation incl. case-distinct namespaces, same-ident reuse,
  foreign-pane close refusal, replacement-process refusal with the replacement
  left alive, dead-pane record cleanup (`tests/test_engine_terminal.py`, 16
  tests; `tests/ test_security_transport.py` for secret transport, MCP file
  channel and opencode MCP argv).
- MCP launch channels: Claude `--mcp-config` with `${NAME}` references,
  Codex `-c mcp_servers.*` with `env_vars` forwarding, OpenCode
  `OPENCODE_CONFIG_CONTENT` (offline on 1.19.5: `debug config` resolves the
  document and `mcp list` attempts its servers with no extra flag; the
  pre-1.19 `--standalone` private-server flag no longer exists and is never
  passed; live model-backed delivery not re-verified on 1.19.5). CLI accepts `--mcp-servers-file PATH` (`-` for
  piped stdin) mutually exclusive with inline `--mcp-servers` by presence;
  file/stdin reads are bounded, oversized/invalid-UTF-8/missing inputs refuse
  as `usage_error` without echo or traceback; dry-run emits only redacted
  projections and creates no state.
  `terminal.ServerBinding` re-verification (2026-12-02): a tmux server
  created outside the library on a host-chosen socket is driven through the
  bound backend — `liveness` alive, readiness marker, paste plus Enter
  echoing the exact line, `owned_panes()` empty (no adoption), and
  authoritative `dead` after the server is killed; the binding also carries
  the host socket name, its 1.5 s call budget and its lock path
  (`tests/test_engine_terminal.py`, 31 tests).
- Supervisor semantics over fake observer/backend: native settle, certain
  vs uncertain dispatch, no-replay recovery, binding retries and bounded
  give-up, missing-history bound, generation reset, mixed attribution,
  queued vs active cancellation, cross-process file locks, target-lock
  serialization, queue-expiry as failed work (`tests/
  test_engine_supervisor.py`, 19 tests).
- History: marker positions incl. long briefs, baseline exclusion,
  quoted-marker exclusion, mixed detection, result counts, native
  stop-reason carriage without invention, projection-delegation shims, plus
  a real `derive_turns` correlation on synthetic SeshKit models (`tests/
  test_engine_history.py`, 13 tests).
- Controller port: frozen-handle persistence, verbatim caller paths,
  unknown/blank resume refusal, live reuse without forking, dead-pane
  recovery preserving identity, unknown-liveness and live-unowned refusals,
  concurrent-resume single launch, path-addressed resume argv, idempotent
  request keys with conflict, shared-store convergence, steer rejection,
  resource-link preservation incl. legacy alias, rich-block rejection,
  MCP-to-plan-env with storage-secret scan, wait-timeout-never-cancels,
  honest close (failure/race paths), detach, cursor paging, detachability
  gate, claim/scan native binding, `SessionController` shape, real
  foundation `RunStore` end-to-end with audit, real-tmux round trip, and
  detached-supervisor survival with child reaping (`tests/
  test_engine_controller.py`, 36 tests).
- Real native proof (`tests/test_engine_native.py`): production-default
  detached codex turn from a separate exiting caller — submitted, bound by
  marker evidence to the exact native thread, observed through SeshKit, and
  settled `completed` with native finality and the returned `PONG`.
- Gates on engine files: `ruff check`, `ruff format --check` and `pyrefly
  check` are clean; owned pytest files pass warning-clean (`-W error`).
- Explicitly **not** established here: Claude turns (account weekly quota
  exhausted until Nov 1 — verified on-pane; no inference possible),
  OpenCode/Cursor/Pi/Antigravity live turns (not probed with models;
  executables present, logins unverified; Antigravity composer/trust/CLI
  flags probed in a disposable workspace without model calls), Windows or
  non-tmux platforms,
  hostile-tenant isolation, billing/cost semantics, and first-launch
  trust-dialog confirmation flows (recorded above as a one-time
  host/human step; the library never answers them). Replay and final
  responses are lossless by default through foundation `project_event` /
  `build_result(..., text_limit=None)` (verified live). Unsupported paths
  fail with explicit codes instead of passing silently.

### Local launch and input re-verification (0.1.1, 2026-11-13)

- **Claude Code 2.1.303: passed.** A fresh session in an isolated empty
  directory launched through the JSON CLI; the pane first showed Claude's
  workspace-trust dialog (default "No, exit"), which needed a one-time
  confirmation in the test terminal before injection. `run submit` then
  delivered a fixed-reply prompt and `run wait` returned the exact reply.
  Native screen and history both confirmed the input and the reply;
  delivery was `native_recorded`, attribution `correlated`, zero tool
  calls. The completion evidence was `inferred`, not a native termination
  signal, so this proves the create-and-inject chain, not unattended
  startup or business-task acceptance.
- **Codex CLI 0.137.0: launch fixed this round.** The plan's fixed
  `--no-daemon` was rejected by the installed binary (`unexpected
  argument`; `session create` had returned `created` while the pane went
  `dead`, so a creation receipt is not launch liveness). The flag was
  removed from fresh and resume plans; a bounded re-host in a disposable
  workspace then launched the TUI, which stayed alive at Codex's own
  first-launch directory-trust dialog ("Do you trust the contents of this
  directory?", default "Yes, continue") with no model call, and closed
  cleanly through the public close path with no leftover pane records.
  Two follow-ups remain: the hosted-TUI readiness marker `"OpenAI Codex"`
  (used by `tests/test_engine_native.py`, an engine-owner file) no longer
  matches 0.137.0's welcome text ("Welcome to Codex, OpenAI's command-line
  coding agent"), and the first-run trust dialog still needs a one-time
  confirmation (the library refuses to answer trust dialogs).
- **OpenCode 1.19.5, Cursor agent 2026.09.23, Pi 1.5.2: offline flag
  re-verification plus one bounded opencode model-flag re-host.**
  `--help` on each installed CLI confirms every flag the profiles use:
  opencode `-s <exact-id>`, `--auto`, and `-m/--model` (plus the
  `OPENCODE_CONFIG_CONTENT` env channel — the pre-1.19 `--standalone` flag
  is gone and was removed from plans; `debug config` resolves the env
  document and `mcp list` attempts its servers on 1.19.5), cursor
  `--model`, `--resume`, `--force`, `--trust`, and pi `--model`,
  `--session <path>`, `--approve`. The model flag additionally got a
  bounded hosted check: a fresh `build_create_plan(..., model=...)` under
  a disposable root launched the TUI with the selected model showing in
  its model selector, stayed alive with no rejection text, and closed
  through the public close path with no leftover pane; a default plan
  without a model launched unchanged. No model calls were made; the
  model's actual effect on a turn and live MCP delivery on 1.19.5 are
  not re-verified here.
- Both verification sessions were released through the public close entry
  and the owned-terminal list verified empty; native history was not
  deleted and no existing user session was touched. These are
  machine-version-scoped results: they do not replace the historical
  release acceptance above or extend to other runtimes.
