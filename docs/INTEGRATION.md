# Integration

Status: 0.1.5. This guide covers what consumers can adopt today and the
exact tested limits.

## Fixed-version installation

Requires Python `>=3.10,<3.15` (3.12 recommended). The default tmux
backend runs on macOS and Linux; Windows/WSL are not supported (see
platform limits below). Core needs only the standard library.

```sh
VERSION=0.1.5
BASE=https://github.com/x0c/seshctl/releases/download/v${VERSION}
WHEEL="seshctl @ ${BASE}/seshctl-${VERSION}-py3-none-any.whl"

# Core only (launch plans, store, correlation, JSON CLI): no extras.
pip install "${WHEEL}"

# Observing controller (`history` is kept as a zero-dependency compatibility
# extra; install the standalone native `seshkit >= 0.3.20` binary on PATH).
pip install "${WHEEL}[history]"

# ACP adapter over the observing controller (default full setup):
pip install "${WHEEL}[history,acp]"
```

Releases from 0.1.3 on are published on GitHub Releases; PyPI only carries
the historical 0.1.1/0.1.2 uploads, so install the fixed wheel above rather
than a bare name version.

Native-history observation shells out to the standalone Rust `seshkit` CLI
(`>=0.3.20` on `PATH` or `SESHKIT_BIN`); no Python `seshkit` package or
`[tool.uv.sources]` entry is needed.

The final dependency handoff is these versioned artifacts, never an
editable/path dependency into this checkout.

Homebrew Python note: a Homebrew `python3` may be 3.15, which the
optional `agent-client-protocol` SDK excludes (`<3.15`). Use a 3.10–3.14
interpreter (3.12 recommended) when installing the `acp` extra.

## 0.1.1 verification

The coordinator's final macOS/Python 3.12.12 gate passed 372 tests and 30
subtests with warnings treated as errors, including all four live-marked tests.
Ruff, format checking, Pyrefly, wheel/sdist checks, clean core/history/ACP/
combined installs, plain-pip installation and a repository-external audited
consumer also passed. The native Codex turn and headless Claude/Codex/OpenCode
MCP fixtures used native approval defaults; these are not hosted-TUI MCP proofs.
The [six-job macOS/Linux CI matrix](https://github.com/x0c/seshctl/actions/runs/41302540526)
passed on Python 3.10, 3.12 and 3.14: each job ran 368 tests and 30 subtests,
explicitly excluding the four login/quota-gated live tests.

The binding/idempotency regression is deterministic: the same immutable request
converges after native-history discovery, on reopening and under concurrent
admission, while changed prompt or busy policy still conflicts. Existing stored
request digests are preserved; no native input is replayed to repair a retry.

Fresh OpenCode sessions on Muse Spark 1.3 Contributor independently exercised
the installed companion Skill. Explicit loading, selected-venv bootstrap, safe
provided-file MCP previews, unsupported-runtime refusal and the offline-history
component boundary passed. The revised implicit-selection case completed through
CLI help without loading the Skill, so reliable implicit selection or an improved
trigger rate is not claimed. A fresh session against the final installed package
returned the exact native Codex answer, received a `wait_timeout` envelope before
completion, converged on the same run for an identical retry after native binding,
and confirmed close. The short-wait shell pipeline masked its numeric exit code;
only the timeout envelope and subsequent same-run completion are native evidence.
Deterministic CLI/controller tests separately cover numeric timeout exit and
wait-timeout honesty.
Assessment prompts/expected answers remain test fixtures, not installed Skill
references. The catalog, model and case limits preclude an all-runtime guarantee.

[GitHub Release 0.1.1](https://github.com/x0c/seshctl/releases/tag/v0.1.1)
and [PyPI 0.1.1](https://pypi.org/project/seshctl/0.1.1/)
are published. Their wheel and sdist SHA256 hashes match byte-for-byte. Both
anonymous GitHub downloads and uncached, repository-external PyPI installations
passed; the PyPI installation report resolved the package from
`files.pythonhosted.org`, not a local wheel. Core-only and history/ACP installs
passed separately, with the latter still explicitly supplying SeshKit's fixed
GitHub wheel. Both public installations passed all five runtimes' owned
launch/liveness/list/close checks and the official-SDK ACP stdio handshake on
macOS/Python 3.12.12. These smoke checks do not submit model turns or establish
hosted-TUI MCP delivery.

The [successful publisher run, attempt 2](https://github.com/x0c/seshctl/actions/runs/41326644997)
used the registered `x0c/seshctl` / `publish.yml` / `pypi` Trusted
Publisher. It resolved tag `v0.1.1` to commit
`85721198e34e934703e4226e4e122b521548fe98`, checked transferred artifacts and
published without rebuilding in the privileged job. Post-publication README,
security-policy and receipt updates do not replace that immutable release tag.
The [post-publication documentation matrix](https://github.com/x0c/seshctl/actions/runs/41328116573)
also passed all six macOS/Linux jobs. The source Skill still bootstraps from the
verified GitHub wheel; its availability wording can be newer than the Skill bytes
inside the immutable 0.1.1 archives. This wording refresh changes neither its
workflow nor its description and adds no new native-selection evidence.

The private local receipt and complete publication/CI/install diagnostics are
retained under `~/.config/seshctl/acceptance/0.1.1-LqOoy6/`, including
`publication-receipt.json`. Temporary work directories are not the durable
evidence source; the public run and download links above remain portable.

### Retained upstream action diagnostics

The publisher's complete diagnostics retain these upstream Node 24 warnings;
none is suppressed or originates in installed Python code. The release uses
verified, pinned action versions rather than changing major action contracts
after the artifact gate. Each follow-up is isolated workflow maintenance, not
a reason to replace the published 0.1.1 artifacts:

- `actions/setup-python` v6.0.0: `DEP0040` (`punycode`) during setup/post.
  Origin: its upstream JavaScript bundle. Python selection is the fixed `3.12`
  input; residual risk is upstream dependency maintenance. Follow-up: review
  the newer official setup-python major's runner/input contract and rerun the
  matrix before changing its SHA pin.
- `astral-sh/setup-uv` v7.0.0: `DEP0040` and `DEP0169` (`url.parse`).
  Origin: upstream setup/cache JavaScript, not application URL handling.
  This run's tool download and exact-tag artifact validation passed; legacy
  parser behavior remains a CI dependency risk. Follow-up: verify the current
  setup-uv major's manifest/cache behavior and checksum checks before upgrading.
- `actions/download-artifact` v7.0.0: `DEP0005` (`Buffer()`).
  Origin: upstream artifact-download JavaScript. The transferred wheel/sdist
  passed digest, version, tag and commit checks; deprecated buffer construction
  remains an upstream maintenance risk. Follow-up: verify artifact layout and
  publisher permissions with the newer artifact action before changing its pin.

## Capability matrix

Plan generation, hosting, native turns, hosted MCP delivery, and
protocol evidence are separate claims. One passing does not imply the
others.

| Capability | claude | codex | opencode | cursor | pi | antigravity |
|---|---|---|---|---|---|---|
| Pure launch/resume plans | yes | yes | yes | yes | yes | yes |
| Owned tmux hosting + liveness + close (no prompt) | yes | yes | yes | yes | yes | yes |
| Native turn settlement (login/quota-gated, spends quota) | gated | gated | gated | gated | gated | gated |
| Per-session MCP launch channel | headless-verified | headless-verified | config-verified (1.19.5); live re-verification pending | refused (`unsupported`) | refused (`unsupported`) | refused (`unsupported`) |
| Hosted TUI MCP delivery | pending host run | pending host run | pending host run | refused (`unsupported`) | refused (`unsupported`) | refused (`unsupported`) |
| Native history observation (needs `history` extra) | via SeshKit | via SeshKit | via SeshKit | via SeshKit | via SeshKit | via SeshKit |
| ACP serving over this runtime | yes | yes | yes | SDK/CLI only | SDK/CLI only | SDK/CLI only (`agy acp` native) |

Native turns always need the runtime executable plus login/quota and
spend model quota. Final capability truth for the ACP adapter and the
terminal backend lives with their owners (see `docs/ACP.md` and
`docs/BACKENDS.md`); this guide does not re-adjudicate it.

## Lightweight launch-plan use (no backend required)

```python
from seshctl import build_create_plan, build_resume_plan, runtime_profile

# Approval is never relaxed by default: auto_approve=False. Pass
# auto_approve=True only when the host's explicit policy allows it.
plan = build_create_plan("claude", "/path/to/project")
# plan.argv is an immutable tuple; execute it with your own supervision, e.g.
# subprocess.Popen(plan.argv, cwd=plan.cwd, env={**os.environ, **plan.env}).

resume = build_resume_plan("codex", {"id": "<exact-native-id>", "cwd": "/path/to/project"})
print(runtime_profile("cursor"))  # executable, aliases, interrupt keys, limitations
```

Rules consumers must keep:

- Plans are pure data. Building one launches nothing and mutates nothing.
- An omitted `model` inherits the runtime's own configuration; a supplied
  model applies to that launch only and is never written to global defaults.
- `auto_approve=False` (the default) adds no approval relaxation. Pass
  `auto_approve=True` only when the host's explicit policy allows it.
- Resume needs the exact native identity (`id` for claude/codex/opencode/
  cursor/antigravity, `path` for pi). Missing identity raises instead of
  starting a blank replacement conversation.
- Unsupported options raise `ControlError` before launch: unknown runtimes,
  preassigned native ids where no flag exists, and
  `mcp_servers` on cursor/pi/antigravity (per-launch MCP is refused as
  `unsupported` there; claude/codex/opencode use the verified launch-only
  channels below). MCP configuration is per-session/process and private:
  `LaunchPlan.env` values are redacted from `repr` and excluded from the
  default JSON projection.
- Third-party runtimes register an explicit `RuntimeProfile`; behavior is
  never guessed from the built-ins. Dormant runtimes (e.g. Kimi) are not
  registered and must not become visible product entries.
- `plan.cwd` must be absolute when set; executors verify existence and ownership.

## Per-session MCP servers

```python
# Pass auto_approve=True only when the host's explicit policy allows it
# (default False adds no approval relaxation).
plan = build_create_plan(
    "codex",
    "/path/to/project",
    mcp_servers=[
        {"name": "docs", "command": "/usr/local/bin/docs-mcp", "args": ["--root", "/docs"], "env": {"API_KEY": "..."}}
    ],
)
# Redacted projection carries no secret values and secret-free argv:
print(plan.to_dict())
# Live values travel only in plan.env for the child; argv carries ${NAME}
# references (claude) or env_vars forwarding names (codex). Caller-supplied
# secret args (e.g. `--header "Authorization: Bearer ..."`) are the caller's
# own argv and are never redacted: keep live secrets in mcp_servers env.
```

Each entry is validated (`name` in `[A-Za-z0-9_-]`, absolute `command`,
string `args`/`env`, optional `type: "stdio"`; anything else fails loudly)
and rendered through the runtime's verified launch-only channel — never
written to global or project config:

| Runtime | Channel | Plan form | Execution proof | Hosted interactive |
|---|---|---|---|---|
| claude | `--mcp-config '<.mcp.json>'` + `--strict-mcp-config` on argv | interactive `build_create_plan` argv | headless `claude -p` called the fixture | flags shared with hosted argv; TUI delivery pending host run |
| codex | `-c mcp_servers.<name>.command/args/env_vars` on argv, secrets in process env | interactive `build_create_plan` argv | headless `codex exec` received the secret via forwarding | overrides shared with hosted argv; TUI delivery pending host run |
| opencode | `OPENCODE_CONFIG_CONTENT` in private process env | `plan.env` | headless `run` called the fixture (pre-1.19 CLI); 1.19.5: `debug config`/`mcp list` resolve the document | live delivery pending re-verification on 1.19.5 |
| cursor, pi | none (persistent files only) | — | — | refused as `unsupported` |

Reference behavior established 2026-10-30 (installed CLIs plus binary
evidence; no invented flags): Claude's `--mcp-config` takes files or JSON
strings but is variadic (`<configs...>`), so plans keep it last — it would
otherwise swallow following positionals, and `mcp list` ignores session
flags entirely. Codex `-c` values are TOML-parsed dotted overrides
(`codex mcp get <name> -c ...` shows the merge; global `config.toml`
carries no fixture). OpenCode consumes `OPENCODE_CONFIG_CONTENT` as a
virtual config document with servers under `mcp.servers.<name>`; on
opencode 1.19.5 `debug config` resolves the document and `mcp list`
attempts its servers with no extra flag, while the pre-1.19
`--standalone` private-server flag no longer exists and is never passed
(live model-backed delivery has not been re-verified on 1.19.5).

Secrets: server `env` values never travel on argv. Claude argv carries
`${NAME}` references expanded from the child process environment (official
Claude Code behavior; unset names warn and stay unexpanded); Codex argv
carries `env_vars` forwarding names; OpenCode carries the whole document
in private process env. Live values travel only in `plan.env`, redacted
from `repr` and every `to_dict()` projection — including the CLI dry-run
path, which must use the redacted projection and never `list(plan.argv)` /
`dict(plan.env)`. Secret-bearing configs on channels without a verified
private route are refused before launching; basic env-less stdio MCP stays
usable everywhere it is verified. Test fixtures obey the same rule: an MCP
test fixture must never dump the ambient environment — forwarding proof
returns only an explicitly allowlisted synthetic value. Runtimes needing an
ephemeral *file* channel (none of the three verified ones do) cannot be
expressed with the current `LaunchPlan` (argv/cwd/env only, and a pure
plan never creates files) — that needs a plan extension, not a silent
side channel.

## Durable runs (foundation store)

```python
from seshctl import RunStore

store = RunStore()  # ~/.config/seshctl/control/runs.sqlite3
record, created = store.create(
    "local-user",  # actor
    "request-key-1",  # immutable idempotency key
    {"target": "claude:<id>", "text": "..."},  # immutable spec
    {"execution": "queued", "delivery": "accepted"},
)
```

- Repeating the identical `(key, spec)` returns the original run
  (`created=False`); the same key with a changed payload raises
  `idempotency_conflict`. Cross-process races converge through `UNIQUE`
  constraints; the loser re-reads the winner, never a second run.
- Every write commits its actor/action/target/timestamp audit row in the
  same transaction (`store.audit_trail()` inspects it). Reads
  (`get`/`recent`/`find`/`unsettled`/`events`/`audit_trail`) never create
  storage.
- Terminal runs (`completed`/`failed`/`interrupted`) are immutable;
  follow-ups start new runs. `store.update(...,
  expected=record["version"])` enforces read-before-write with `conflict`
  on stale versions.
- Isolated use passes an explicit root and namespace:
  `RunStore(root=Path(...), namespace="team-x", supervisor="host-name")`.
  Namespaces map to separate database files in one root (`runs.sqlite3`
  for the default namespace and `runs.<namespace>.sqlite3` otherwise);
  they prevent same-user mistakes, not hostile-tenant access. File
  permissions are `0600`/`0700`; a symlinked database file is refused.

## Direct controller use (SDK lifecycle)

The controller port is `seshctl.models.SessionController`
(`create`, `resume`, `start_turn`, `watch`, `wait`, `interrupt`,
`close_session`, `list_sessions`, `load_history`). The production
`LocalController` accepts an explicit `root`, `namespace`,
runtime/terminal/ observer hooks and approval policy, is side-effect free
to construct, and shares process-owned target/input locks with one
authoritative operation store per root/namespace.

```python
import asyncio
import tempfile
from pathlib import Path
from seshctl.controller import LocalController


async def main() -> None:
    # Selected temp project + isolated control root: never a fixed /tmp path.
    with tempfile.TemporaryDirectory(prefix="seshctl-sdk-") as scratch:
        project = str(Path(scratch, "project"))
        Path(project).mkdir(parents=True, exist_ok=True)
        controller = LocalController(root=str(Path(scratch, "control")), namespace="demo")
        handle = None
        try:
            handle = await controller.create("claude", project)
            run_id = await controller.start_turn(
                handle.id, [{"type": "text", "text": "Reply with ACK."}], request_id="demo-1"
            )
            assert run_id.startswith("run_"), run_id  # exact run identity
            result = await controller.wait(run_id, timeout=120.0)
            print(result.state, result.evidence, bool(result.final_response))
            assert result.run_id == run_id
            if result.final_response:
                print(result.final_response[:200])  # returned final text
        finally:
            # Public-API cleanup only: releases the pane; keeps history.
            if handle is not None:
                await controller.close_session(handle.id)


asyncio.run(main())
```

Live use spends model quota and needs the runtime executable plus login.
`wait` never cancels work (a timeout raises `wait_timeout` while the run
continues); `close_session` cancels owned work and releases resources but
never deletes history. `examples/basic_control.py --live` runs this shape
end to end.

## JSON CLI

The entry `seshctl = seshctl.cli:main` serves
`python -m seshctl
describe|version|doctor|plan|session|run ...` with `{ok, data, error,
meta}` envelopes and `--root`/`--namespace` for isolated use. ACP stdout
stays protocol messages only; CLI envelopes never enter it.

```sh
python -m seshctl version --json
# {"ok": true, "data": {"package": "seshctl", "version": "0.1.5", ...}, "error": null, "meta": {...}}

python -m seshctl plan create --runtime codex --cwd /tmp/demo-proj --json
# {"ok": true, "data": {"dry_run": true, "status": "planned",
#   "launch": {"argv": ["codex"], "cwd": "/tmp/demo-proj", "env_keys": []}}, ...}

python -m seshctl session create --runtime codex --cwd /tmp/demo-proj \
  --dry-run --json --root /tmp/demo-control   # planned only; creates no state
# {"ok": true, "data": {"dry_run": true, "status": "planned", "session": {...}}, ...}
```

Read-only commands (`version`, `describe`, `doctor`, `plan`) work offline.
`session`/`run` commands share the engine controller; `--dry-run`
performs no side effect. Plan/dry-run output uses the redacted
`LaunchPlan.to_dict()` projection (no environment values, secret-free
argv).

## ACP adapter

`acp.ControlAgent` wraps any `SessionController` with one explicitly
selected runtime per invocation so capability claims stay truthful.
Protocol baseline: schema-v1.27.0, Python SDK 0.12.1, wire major v1. See
[ACP](ACP.md). Cursor and pi have no per-session MCP support: SDK/CLI
control remains available, but serving a production ACP connection for
those runtimes is refused before anything launches.

```sh
python -m seshctl acp --runtime codex \
  --root /tmp/demo-control --namespace demo   # stdio: protocol messages only
```

Drive it with the official client (`acp.spawn_agent_process`), run
`initialize`, then `session/new` with stdio MCP entries only. A complete
bounded handshake ships in `examples/native_smoke.py`.

## Evidence correlation

```python
from seshctl.correlation import build_result, correlate, wire_prompt

wired = wire_prompt(run_id, "msg-1", brief)  # visible envelope; original brief verbatim inside
observation = correlate(events, turns, run_id, baseline_seq)  # SeshKit objects via public attributes
result = build_result(observation)  # acceptance stays "unverified"; usage None when absent
```

Only native user-message evidence after the baseline establishes input
recording; quoted markers in assistant/tool output never count. Foreign
input inside the bound range yields `mixed` attribution. The shared record
carries `stop_reason` (native only, `None` otherwise), `current_turn`,
`pending_interaction`, outcome evidence and error. Usage is keyed by
native event identity plus usage evidence origin — never by token values
— so two distinct events with equal counts both count, while one
observation repeated by overlapping evidence ranges counts once
(`usage_duplicates_skipped`). `total_tokens`/`cost` are never aggregated
(they would double-count or invent billing).

## Supported platforms and limits

- macOS and Linux on Python 3.10–3.14 (3.12 recommended); default tmux
  backend. Windows/WSL are not supported by the terminal backend.
- Availability probes (`is_available`, `runtime_profile()["available"]`)
  reflect executable presence only — never login, quota, or model
  entitlement. Missing login/quota must surface as explicit limits from
  the backend, not as passes.
- Live control spends model quota; native turns, model selection, real
  cancellation and hosted MCP delivery are login/quota-gated and reported
  per runtime, never counted as passes when unavailable.
- Same-user namespaces are not security isolation. The library never
  infers host identity from host-prefixed environment variables; hosts
  pass actor/namespace explicitly.

## Clean external consumer (acceptance shape)

```sh
VERSION=0.1.5
BASE=https://github.com/x0c/seshctl/releases/download/v${VERSION}
CASE="$(mktemp -d "${TMPDIR:-/tmp}/seshctl-consumer-XXXXXX")"
python -m venv "${CASE}/consumer-venv" && "${CASE}/consumer-venv/bin/pip" install \
  "seshctl[history,acp] @ ${BASE}/seshctl-${VERSION}-py3-none-any.whl"
"${CASE}/consumer-venv/bin/python" - <<'EOF'
import tempfile
from pathlib import Path
from seshctl import RunStore, build_create_plan
with tempfile.TemporaryDirectory(prefix="seshctl-consumer-doc-") as tmp:
    print(build_create_plan("cursor", tmp).argv)
    print(RunStore(root=str(Path(tmp) / "control")).create("op", "k", {"t": 1}, {"execution": "queued"})[1])
EOF
rm -rf "${CASE}"
```

No checkout on `sys.path`, no extras installed beyond the pinned
command, no network beyond the pinned install. The repository's
`scripts/check.py` automates this shape against the built wheel.
