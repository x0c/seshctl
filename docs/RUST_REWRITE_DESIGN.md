# Rust rewrite design

Status: initiated, 2026-12-04. Implementation and parity acceptance are tracked
below; an unchecked milestone is not a delivered capability.

## Decision and boundaries

Rewrite `SeshCtl` from Python into a pure-Rust workspace
(`seshctl-core`, `seshctl-cli`, `seshctl-acp`), following the full-rewrite and
Python-retirement methodology established in `SeshKit` (`v0.3.20`,
`a7a2faf80a8fdf2ed39f09ea83e1493fad925f77`). During transition, the existing
Python package (`src/seshctl/`, `pyproject.toml`, `tests/`)
remains intact as the black-box differential oracle and is retired only after
all milestones pass parity and downstream consumer cutover gates.

### Non-negotiable invariants

1. **Zero downstream-host coupling.** No downstream product names, host-specific
   paths, env-var prefixes, UI, titles, notifications, or relay semantics enter
   crates, docs, or schemas.
2. **Direct `seshkit-core` crate integration.** Native history discovery,
   parsing, `seshkit.activity/v1` projections, turn derivation, and outcome
   evidence remain owned by `SeshKit`. `seshctl-core` pins `seshkit-core` directly
   as a Cargo git dependency (rev `a7a2faf80a8fdf2ed39f09ea83e1493fad925f77` at
   kickoff) instead of duplicating any runtime parser or shelling out to a
   `seshkit` subprocess.
3. **Side-effect-free pure operations.** Constructing launch/resume plans,
   querying capabilities, `version`, `describe`, `doctor`, and read-only store
   inspection never spawn processes, create storage, mutate global runtime
   config, or send model requests.
4. **Secret-safe MCP delivery.** Server `env` secrets never travel in any
   process `argv` (including CLI invocations and intermediate tmux launchers),
   nor in redacted display plans, diagnostics, or persisted SQLite state.
5. **Exact identity, locking, and durability semantics.** Preserve separation
   between native conversation ID, local control session ID, delegated run ID,
   and immutable request idempotency key. Same-transaction audit + durable
   intent precede side effects; unknown delivery is never retry permission;
   `close_session` never deletes native histories.
6. **Exact wire & CLI parity.** Every migrated CLI command must pass black-box
   JSON envelope (`{ok, data, error, meta}`), exit code (`0`–`6`), and error
   code parity against the Python CLI before being marked complete. ACP v1
   (`schema-v1.27.0`) stdout stays strictly protocol-only.
7. **Build & release discipline (imported from SeshKit).** Pin toolchain via
   `rust-toolchain.toml` (`stable`, `minimal`, `rustfmt`, `clippy`); keep
   `strip = false` in `[profile.release]` (avoiding Mach-O string-pool
   misalignment on macOS); enforce `cargo fmt --all --check`,
   `cargo clippy --workspace --all-targets -- -D warnings`, and
   `cargo test --workspace` on every milestone.

## Python baseline inventory (commit `4be8040`)

Baseline commit `4be8040` (`feat(history): migrate observation to standalone
native seshkit CLI`, 2026-12-04) freezes the Python reference implementation:

| Area | Python modules | Lines | Target Rust crate / module |
|---|---|---:|---|
| Foundation | `__init__.py`, `errors.py`, `models.py` | 530 | `crates/seshctl-core/src/{lib,errors,models}.rs` |
| Runtime plans | `runtime.py` | 877 | `crates/seshctl-core/src/runtime.rs` |
| Correlation | `correlation.py` | 320 | `crates/seshctl-core/src/correlation.rs` |
| Durable store | `store.py` | 643 | `crates/seshctl-core/src/store.rs` |
| Best-effort start | `besteffort.py` | 325 | `crates/seshctl-core/src/besteffort.rs` |
| History adapter | `history.py` | 1,065 | `crates/seshctl-core/src/history.rs` (over `seshkit-core`) |
| Terminal control | `terminal.py` | 1,346 | `crates/seshctl-core/src/terminal.rs` |
| Supervisor | `supervisor.py` | 1,153 | `crates/seshctl-core/src/supervisor.rs` |
| Local controller | `controller.py` | 1,923 | `crates/seshctl-core/src/controller.rs` |
| JSON CLI | `cli.py`, `__main__.py` | 1,223 | `crates/seshctl-cli/src/` |
| ACP v1 adapter | `acp.py` | 1,419 | `crates/seshctl-acp/src/` |
| **Total** | **14 modules (26 pytest files)** | **10,824** | **3 workspace crates** |

## Target workspace layout

Repository root `Cargo.toml` is a virtual Cargo workspace coexisting cleanly
with `pyproject.toml` during M1–M4:

- `crates/seshctl-core`: pure-Rust library crate owning `ControlError`, public
  models (`SessionHandle`, `ControlEvent`, `RunResult`, `ContentBlock`),
  runtime registry & pure launch/resume plans (`claude`, `codex`, `opencode`,
  `cursor`, `pi`, `antigravity`), correlation, SQLite `RunStore` (`rusqlite`
  bundled), `seshkit-core` history observation, tmux terminal backend with
  `ServerBinding`, supervisor runner, `LocalController`, and best-effort
  session creation.
- `crates/seshctl-cli`: standalone `seshctl` native binary (`clap`)
  implementing all 14 CLI commands (`version`, `describe`, `doctor`,
  `plan create`, `plan resume`, `session create/resume/close/list`,
  `run submit/wait/events/interrupt`, `acp`) with exact JSON envelopes,
  streaming JSONL for `run events --follow`, and stable exit codes `0`–`6`.
- `crates/seshctl-acp`: ACP v1 (`schema-v1.27.0`) stdio protocol server over the
  `SessionController` trait from `seshctl-core`. Keeps stdout strictly
  protocol-clean and validates stdio MCP baseline before serving.

## Milestones and parity gates

### M1 — Workspace, foundation contract, CLI skeleton & black-box parity harness

- Establish root Cargo workspace (`seshctl-core`, `seshctl-cli`, `seshctl-acp`),
  `rust-toolchain.toml`, and `.gitignore` (`/target`).
- Pin `seshkit-core` in `seshctl-core` (`https://github.com/x0c/seshkit`, rev
  `a7a2faf80a8fdf2ed39f09ea83e1493fad925f77`).
- Implement `errors` (`ControlError`, `EXIT_*`, `CODE_*`, `ok_envelope`),
  `models` (`SessionHandle`, `ControlEvent`, `RunResult`, `normalize_prompt`,
  `prompt_text`), runtime capability descriptors (`describe_runtimes`), and
  single-source `describe` command catalog in `seshctl-core`.
- Ship standalone `seshctl` Rust binary in `seshctl-cli` supporting
  `version`, `describe`, `doctor`, and machine-JSON usage error envelopes.
- Add automated black-box parity test suite `tests/test_rust_cli_parity.py`
  comparing Rust binary vs Python CLI on `version`, `describe`, `doctor`, and
  invalid-usage envelopes/exit codes.
- Gate: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`, and `pytest tests/test_rust_cli_parity.py`.

### M2 — Pure runtime plans, correlation & SQLite durable `RunStore`

- Port full `runtime.rs` (`build_create_plan`, `build_resume_plan`,
  `validate_mcp_servers`, secret-redacted `display_argv`, `composer_region`
  for all 6 built-in profiles).
- Port `correlation.rs` (`marker`, `wire_prompt`, `own_message`,
  `project_event`, `compact_event`, `correlate`, `build_result`).
- Port `store.rs` (`RunStore` over bundled SQLite, WAL mode, schema version
  compatibility with existing `<root>/runs.sqlite3`, same-transaction audit,
  immutable idempotency, `cancel_queued`, `withdraw_message`).
- Wire `plan create` and `plan resume` in `seshctl-cli`.
- Gate: differential tests against Python `test_core_*.py` + SQLite
  cross-read/write compatibility between Python and Rust `RunStore` on the
  same database file + black-box CLI parity for `plan create` / `plan resume`.

### M3 — Terminal control, `seshkit-core` history, supervisor, `LocalController` & best-effort

- Port `terminal.rs` (`TmuxBackend`, `ServerBinding`, pane ownership proofs,
  multiline/Unicode paste & submit verification, target/input file locks).
- Port `history.rs` directly on top of `seshkit-core` (eliminating subprocess
  JSON parsing overhead while preserving full-fidelity projections, turn
  derivation, and error/abnormal evidence).
- Port `supervisor.rs` (including superseded-turn settlement, pre-dispatch
  cancellation drain, and `on_busy` queue/steer/reject semantics),
  `controller.rs` (`LocalController` implementing async `SessionController`),
  and `besteffort.rs`.
- Wire `session create/resume/close/list` and `run submit/wait/events/interrupt`
  (including `--follow` JSONL) in `seshctl-cli`.
- Gate: isolated-socket real tmux tests, concurrency & recovery regressions,
  and full CLI black-box parity across all 13 non-ACP commands.

### M4 — ACP v1 stdio adapter (`crates/seshctl-acp`)

- Implement ACP v1 JSON-RPC stdio framing and `ControlAgent` in `seshctl-acp`
  pinned to `tests/fixtures/acp/schema-v1.27.0.json`.
- Enforce stdio MCP baseline refusal for unsupported profiles (`cursor`, `pi`,
  `antigravity`), truthful capability negotiation, `session/prompt` streaming,
  and confirmed cancellation cleanup.
- Wire `seshctl acp --runtime <id>` in `seshctl-cli` with
  stderr-only usage errors and protocol-clean stdout.
- Gate: real stdio client test suite against `schema-v1.27.0.json` and parity
  with Python `test_acp_*.py`.

### M5 — Python retirement, multi-platform release & consumer cutover

- Add split CI (`.github/workflows/ci.yml`) and 4-platform standalone release
  workflow (`.github/workflows/rust-release.yml`: macOS ARM64/x86_64, Linux
  ARM64/x86_64) + `.githooks/pre-push`.
- Verify downstream consumers (`Corral` and external CLI/ACP callers) against
  the standalone native binary / Rust crates without Python installed.
- Archive the final Python baseline tag, then retire `src/seshctl/`,
  `pyproject.toml`, `uv.lock`, and legacy Python-only scripts/tests after
  porting integration tests into `crates/seshctl-cli/tests/`.

## Progress record

- [x] **Baseline (`4be8040`)**: Committed pre-existing `history.py` migration
  to native `seshkit` CLI as clean Python reference baseline (`ruff` clean,
  `pyrefly` 0 diagnostics).
- [x] **M1**: Workspace scaffold (`Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`,
  `crates/seshctl-{core,cli,acp}`), `seshkit-core` direct crate link (`a7a2faf`),
  `seshctl-core` foundation (`errors`, `models`, `runtime`, `describe`), `seshctl-cli`
  (`version`/`describe`/`doctor` + usage-error envelopes + protocol-clean `acp`
  stderr), and `tests/test_rust_cli_parity.py` (7 Rust unit tests + 12/12
  black-box CLI parity tests, `cargo fmt` & strict `clippy` clean).
- [x] **M2**: Ported full `runtime.rs` (pure launch/resume plans, secret-safe
  MCP encoding, `display_argv` redaction, 6-runtime `composer_region`),
  `correlation.rs` (`marker`, `wire_prompt`, `own_message`, `project_event`,
  `compact_event`, `correlate`, `build_result`), and SQLite `store.rs`
  (`RunStore` with Python-compatible `canonical_json` / `digest` / `run_version`,
  same-transaction audit, `cancel_queued`, `withdraw_message`), plus `plan
  create`/`plan resume` in `seshctl-cli`. Verified 17 Rust tests, 25/25 black-box
  CLI parity tests across all 6 runtimes, `cargo fmt` & strict `clippy` clean.
- [x] **M3**: Ported `terminal.rs` (`TmuxBackend`, `ServerBinding`, `PaneRegistry`,
  stdlib advisory `PaneInputLockGuard`, isolated-socket real-tmux test),
  `history.rs` (direct in-process `seshkit-core` `read_activity` / `run_list`),
  `supervisor.rs` (lossless terminal & superseded-turn settlement),
  `controller.rs` (`SessionRegistry` + `LocalController`), `besteffort.rs`, and
  all `session`/`run` CLI commands (including `--follow` JSONL). Verified 24
  Rust tests, 31/31 black-box CLI parity & Python↔Rust SQLite interop tests,
  `cargo fmt` & strict `clippy` clean.
- [x] **M4**: Implemented dual-stack `crates/seshctl-acp` stdio server supporting
  both **ACP v1 (Latest stable, `schema-v1.27.0`)** and **ACP v2 (Preview,
  Nov 2026 spec)** side-by-side behind `SessionController`: per-connection
  `initialize` version negotiation (`-32022` on mismatch), v2 role-agnostic
  `info`/`capabilities` with object markers `{}` and explicit
  `session.mcp.stdio`, immediate v2 `session/prompt` insertion ack
  (`{messageId}` + `idempotencyKey` + `user_message`/`state_update`), v2
  `session/resume` `replayFrom` + `replay_complete`, strict
  `-32600`/`-32601`/`-32602`/`-32002` errors, and v1 `require_stdio_mcp_baseline`
  refusal for `cursor`/`pi`/`antigravity`. Verified 27 Rust tests + 35/35
  black-box CLI/stdio parity tests, `cargo fmt` & strict `clippy` clean.
- [x] **M5-a (Rust release readiness & local install)**: Added standalone Rust
  integration suite (`crates/seshctl-cli/tests/cli_integration.rs`), split Rust CI
  (`.github/workflows/rust-ci.yml`) and 4-platform release workflow
  (`.github/workflows/rust-release.yml`), `.githooks/pre-push` (`core.hooksPath`),
  and installed the `--release` native binary to `~/.local/bin/seshctl`.
  Verified 31 Rust tests + 35/35 black-box parity tests, `cargo fmt` & strict
  `clippy --locked` clean.
- [ ] **M5-b (Python retirement — Path B adopted 2026-12-05)**: No PyO3 bridge
  will be added between Python `Corral` and `seshctl-core` (keeps modules decoupled
  and avoids transitional glue). Legacy Python `Corral` remains pinned to the
  frozen `v0.1.5` Python archive wheel while Rust `Corral` (`corral-rs` +
  `corral-tui-rs`) consumes `seshctl-core` / `seshctl-acp` (and `seshkit-core`) directly
  as pure-Rust crates pinned to remote commits. Once Rust `Corral` replaces
  the Python host completely, remove `src/seshctl/`,
  `pyproject.toml`, and `uv.lock`.
- [x] **Post-v0.2.0 hardening (`cf5b63d`, 2026-12-05)**:
  - `seshctl-core/src/controller.rs`: `poll_and_settle()` automatically calls
    `bind_native_session()` when `native_id`/`history_path` are unset;
    `start_turn()` serializes admission via `session_admission_lock`, assigns
    default `queue_timeout_at`, surfaces non-`uncertain_delivery` submit errors
    (marking runs `rejected`/`failed` instead of swallowing), and
    `dispatch_next_queued_run()` dispatches queued runs upon settlement.
  - `seshctl-core/src/terminal.rs`: `run_tmux()` enforces
    `ServerBinding.call_timeout_secs` via pipe-reader threads + `try_wait`
    deadline + kill/reap; `submit_text()` and `submit_text_verified()` hold a
    single `PaneInputLockGuard` across `paste + Enter + verify` and re-check
    composer clearance after the single `Enter` retry; `PaneRegistry::record()`
    uses `pid + uuid` atomic `0o600` temp files.
  - `seshctl-acp/src/lib.rs`: `serve_stdio()` uses `std::thread::scope` + dedicated
    stdout writer thread so ACP v1 stays responsive to `session/cancel` during
    active turns and ACP v2 emits `agent_message` + `state_update: idle` when
    turns settle.
  - Pinned `seshkit-core` to `97a4bd7`; verified 33 Rust tests + strict clippy
    clean, pushed `cf5b63d` to `origin/main`, and installed `--release` binary
    to `~/.local/bin/seshctl`. Cross-project invariants are
    promoted to `~/.config/agentsync/docs/AGENT_SESSION_INTEGRATION_GUIDE.md`.
