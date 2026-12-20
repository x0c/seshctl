# SeshCtl

**语言：** [English](README.md) | 简体中文

从 Python 启动并跟踪本机 **Claude Code**、**Codex CLI**、**OpenCode**、**Cursor**、**Pi** 与 **Antigravity** 编码助手会话：纯启动计划、带 runtime 兜底的最简会话开启、可审计运行、按会话 stdio MCP 接线，并自带 [agent-client-protocol](https://github.com/agentclientprotocol/agent-client-protocol)（ACP）适配器。

这是 **Python 库 + JSON 命令行 + ACP 适配器**，不是终端界面、不是会话管理器、也不是历史解析器（历史观测委托给 [SeshKit](https://github.com/x0c/seshkit)）。

[![License: MITNC-1.0](https://img.shields.io/badge/License-MITNC--1.0-red.svg)](LICENSE)
[![CI](https://github.com/x0c/seshctl/actions/workflows/ci.yml/badge.svg)](https://github.com/x0c/seshctl/actions/workflows/ci.yml)

状态：0.1.5（见 [docs/INTEGRATION.md](docs/INTEGRATION.md) 与 [docs/CONTRACT.md](docs/CONTRACT.md)）。各运行时限制见下文。

支持的 CLI 版本（2026-11-13 验证）：Claude Code 2.1.303、Codex CLI 0.137.0、
OpenCode 1.19.5、Cursor agent 2026.09.23-86fc751、Pi 1.5.2。仅支持各运行时的
最新发布版 CLI，旧版本不在支持范围——不做版本嗅探，也不留旧版兼容分支。

## 安装

请在项目的虚拟环境中，从 [GitHub 发布页](https://github.com/x0c/seshctl/releases/tag/v0.1.5) 安装固定 wheel；PyPI 仅有历史版本 0.1.1/0.1.2。

需要 **Python 3.10–3.14（推荐 3.12）**。默认 tmux 后端运行于 **macOS 与 Linux**；Windows/WSL 不受支持。Homebrew 的 `python3` 可能是官方 `agent-client-protocol` SDK 不支持的 3.15——安装 `acp` extra 时请使用 3.10–3.14 解释器。

```bash
VERSION=0.1.5
BASE=https://github.com/x0c/seshctl/releases/download/v${VERSION}
WHEEL="seshctl @ ${BASE}/seshctl-${VERSION}-py3-none-any.whl"

# 仅核心：启动计划、存储、证据关联、JSON 命令行（仅标准库）。
python -m pip install "${WHEEL}"

# 可观测控制器（`history` 保留为空依赖兼容 extra；原生历史观测调用 PATH 上的独立 `seshkit >= 0.3.20` CLI）。
python -m pip install "${WHEEL}[history]"

# ACP 适配器（基于可观测控制器，默认完整安装）。
python -m pip install "${WHEEL}[history,acp]"

python -c "import seshctl; print(seshctl.__version__)"
```

尚无虚拟环境时，先运行 `python3 -m venv .venv && . .venv/bin/activate`。

GitHub 也提供相同的 [wheel 与源码归档](https://github.com/x0c/seshctl/releases/tag/v0.1.5)，并附有 SHA256 校验文件。

## 已支持功能（已测试）

- **纯启动计划**（`seshctl.runtime`）：六个内置运行时
  （`claude`、`codex`、`opencode`、`cursor`、`pi`、`antigravity`）的
  `build_create_plan` / `build_resume_plan`，以及第三方 `RuntimeProfile`
  显式注册。计划是不可变的 argv 数组——构造计划不会启动进程、修改存储、
  改全局配置或发起模型请求。调用方默认值会被保留（不传 model 就没有
  `--model`，不传 `auto_approve` 就不放行审批）。不支持的选项在启动前
  直接失败，不会静默降级。
- **最简开启（尽力完成）**（`seshctl.besteffort`）：`session create`
  省略 `--runtime` 时按注册表顺序尝试候选——可用性门控、同一 runtime
  退避重试、跨 runtime 兜底；可选 `--prompt` 走持久化路径提交首轮，并在
  有界确认窗口内观察（登录/配额类快速失败会关闭会话并兜底下一个）。
  每一步都进入输出的 attempt 日志；全部失败报稳定错误 `create_exhausted`。
  不确定的结果只如实上报，不会自动重试。显式传 `--runtime` 保持原有单次语义不变。
- **按会话 stdio MCP**（`mcp_servers=`）：`claude` / `codex` / `opencode`
  的已验证仅启动期通道，每条都用一次性 stdio fixture 对真实已安装 CLI
  做过端到端证明（未改全局配置）。密钥不会进入 argv；真实值只走
  `plan.env`，且不在任何展示投影中出现。`cursor`、`pi` 与
  `antigravity` 只从持久配置文件读 MCP 服务，因此按启动配置会被明确拒绝（`unsupported`）。
- **持久化审计运行**（`seshctl.store`）：`RunStore`，同一事务
  actor 审计、不可变幂等键、跨进程 `UNIQUE` 准入、按命名空间分库、
  可配置 root 与 supervisor 身份。只读访问不会创建存储。
- **证据关联**（`seshctl.correlation`）：`marker` /
  `wire_prompt` / `own_message` / `correlate` / `build_result`。只有原生
  用户消息证据能证明输入已记录。缺失用量保持 `null`；重复的用量观测去重，
  不会加总成虚假账单。`completed` 只表示关联回合结束，不表示任务通过验收。
- **共享模型与端口**（`seshctl.models`）：`SessionHandle` /
  `ControlEvent` / `RunResult`、提示块辅助函数（标准 `text` +
  `resource_link`）与引擎 `LocalController`、JSON CLI、ACP 适配器共用的异步
  `SessionController` 端口。
- **稳定错误**（`seshctl.errors`）：`ControlError`，构造器、
  可观察字段与退出码稳定，另有 `{ok, data, error, meta}` 信封辅助函数。

核心导入仅需标准库。可选 extra：

- `history`：零依赖兼容 extra（原生历史观测直接调用 `PATH` 上的独立 `seshkit >= 0.3.20` CLI 二进制）。
- `acp`：ACP 适配器用官方 `agent-client-protocol >=0.12.1,<0.13`。

## 快速使用

一条命令、不选 runtime——带退避重试与跨 runtime 兜底的最简开启：

```sh
python -m seshctl session create --cwd /path/to/project \
  --prompt "fix the login retry" --json
# data.attempts 记录每个候选的全部步骤；data.run.state 为
# completed | running（仍在工作）| interrupted | unknown（归因不确定）。
```

```python
from seshctl import build_create_plan, build_resume_plan, runtime_profile

# 审批默认永不放行：auto_approve=False。仅当宿主明确策略允许时才传 True。
plan = build_create_plan("codex", "/path/to/project")
print(plan.argv)

resume = build_resume_plan("claude", {"id": "<exact-native-id>", "cwd": "/path/to/project"})
print(resume.argv)

with_mcp = build_create_plan(
    "claude",
    "/path/to/project",
    mcp_servers=[{"name": "docs", "command": "/usr/local/bin/docs-mcp", "env": {"API_KEY": "..."}}],
)
print(with_mcp.to_dict())  # 脱敏投影：无密钥值、无密钥 argv
# 真实值只走 plan.env（子进程用）；argv 只带 ${NAME} 引用（claude）或 env_vars 转发名（codex）。

print(runtime_profile("cursor"))  # 能力、中断键、限制
```

```python
from seshctl import RunStore

store = RunStore()  # ~/.config/seshctl/control/runs.sqlite3
record, created = store.create(
    "local-user",
    "request-key-1",
    {"target": "claude:<id>", "text": "..."},
    {"execution": "queued", "delivery": "accepted"},
)
```

SDK 生命周期（live，会消耗模型配额，需要运行时登录）：

```python
import asyncio
import tempfile
from pathlib import Path
from seshctl.controller import LocalController


async def main() -> None:
    # 选用临时项目 + 隔离控制根：永不使用固定 /tmp 路径。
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
            assert run_id.startswith("run_"), run_id  # 精确 run 身份
            result = await controller.wait(run_id, timeout=120.0)
            print(result.state, result.evidence)
            assert result.run_id == run_id
            if result.final_response:
                print(result.final_response[:200])  # 返回的最终文本
        finally:
            # 仅公开 API 清理：释放 pane；保留历史。
            if handle is not None:
                await controller.close_session(handle.id)


asyncio.run(main())
```

JSON 命令行（stdout 为机器信封；ACP 拥有自己独立的 stdout）：

```sh
python -m seshctl version --json
# {"ok": true, "data": {"package": "seshctl", "version": "0.1.5", ...}, "error": null, "meta": {...}}

python -m seshctl plan create --runtime codex --cwd /tmp/demo-proj --json
# {"ok": true, "data": {"dry_run": true, "status": "planned",
#   "launch": {"argv": ["codex"], "cwd": "/tmp/demo-proj", "env_keys": []}}, ...}

python -m seshctl session create --runtime codex --cwd /tmp/demo-proj \
  --dry-run --json --root /tmp/demo-control
# {"ok": true, "data": {"dry_run": true, "status": "planned", "session": {...}}, ...}
```

ACP 适配器（每次调用指定一个运行时；stdout 只有协议消息）：

```sh
python -m seshctl acp --runtime codex --root /tmp/demo-control --namespace demo
```

接入指南、隔离 root/命名空间与平台说明见
[docs/INTEGRATION.md](docs/INTEGRATION.md)。协议细节见
[docs/ACP.md](docs/ACP.md)，完整契约见
[docs/CONTRACT.md](docs/CONTRACT.md)。
`examples/basic_control.py`（计划 + CLI 信封；`--live` 跑真实回合）与
`examples/native_smoke.py`（有界原生 + stdio 握手）覆盖了上述端到端路径。

## 能力矩阵

| 能力 | claude | codex | opencode | cursor | pi | antigravity |
|---|---|---|---|---|---|---|
| 纯启动计划 | 有 | 有 | 有 | 有 | 有 | 有 |
| 自有托管 + 存活 + 关闭（不发提示） | 有 | 有 | 有 | 有 | 有 | 有 |
| 原生回合（需登录/配额，消耗配额） | 受限 | 受限 | 受限 | 受限 | 受限 | 受限 |
| 按会话 MCP 启动通道 | headless 已验证 | headless 已验证 | 1.19.5 配置级已验证，live 待复验 | 拒绝 | 拒绝 | 拒绝 |
| 托管 TUI MCP 投递 | 待宿主运行 | 待宿主运行 | 待宿主运行 | 拒绝（`unsupported`） | 拒绝（`unsupported`） | 拒绝（`unsupported`） |
| 基于该运行时的 ACP 服务 | 有 | 有 | 有 | 仅 SDK/CLI | 仅 SDK/CLI | 仅 SDK/CLI（`agy acp` 原生提供） |

Headless 证明：对真实已安装 CLI 的一次性 stdio fixture
（`claude -p`、`codex exec`、`opencode run`），未改全局配置。OpenCode 的
环境变量通道在 1.19.5 上另做了离线配置级验证（`debug config`、`mcp list`），
其 live 模型级投递待复验。托管 TUI 投递共享同一 argv/env 通道，但待宿主运行
（最终托管 MCP 结论以适配器/后端负责人文档为准，见 `docs/ACP.md`、
`docs/BACKENDS.md`）。可用性探测只反映可执行文件是否存在，不代表登录、配额或
模型权益。缺失的登录/配额会作为明确限制返回，不算通过。

配套 Skill：使用本库的 agent 应安装
[`seshctl`](https://github.com/x0c/seshctl/blob/v0.1.5/skills/seshctl/SKILL.md)
（[`references/mcp.md`](https://github.com/x0c/seshctl/blob/v0.1.5/skills/seshctl/references/mcp.md)），
随 wheel 发布于 `seshctl/skills/seshctl`：

```sh
npx skills add x0c/seshctl@v0.1.5 --skill seshctl
```

该 Skill 仅说明既有 JSON CLI 生命周期（plan/host/observe/release），不新增生命周期。

## 相关工具

| 工具 | 角色 | 关系 |
|---|---|---|
| [SeshKit](https://github.com/x0c/seshkit) | 原生历史观测（独立 `seshkit >= 0.3.20` CLI） | 通过 `PATH` 调用外部原生二进制；无 Python 包依赖 |
| [agent-client-protocol](https://github.com/agentclientprotocol/agent-client-protocol) | ACP 线协议 + Python SDK（`acp` extra，`>=0.12.1,<0.13`） | 从 PyPI 安装；适配器每次调用服务一个运行时 |
| `tmux` | 默认终端后端（macOS/Linux） | 外部依赖；CI 按 OS 安装 |

## 限制

- Cursor、Pi 与 Antigravity 只从持久配置文件读 MCP 服务，按会话 `mcp_servers=` 会以 `unsupported` 在启动前直接拒绝，不静默丢弃；`agy acp` 由 `agy` CLI 原生提供。
- OpenCode 按会话 MCP 仅当启动方拥有 server 时生效，常驻后台服务会忽略它；通道只走私有进程环境变量，1.19.5 上文档可解析（`debug config`、`mcp list`），无需任何旗标（旧版 `--standalone` 已不存在），但 live 投递尚未在 1.19.5 上复验。
- Claude Code 与 Codex CLI 在陌生目录首次启动会弹工作区/目录信任对话框（Claude 默认高亮「No, exit」）；库检测到对话框会拒绝注入，新目录首轮提交需一次性信任确认（宿主钩子或人工）。确认后各运行时自行记住；Claude 的 headless `-p` 模式跳过该对话框。完全未初始化的 Claude 配置还会先出首启引导页（主题选择、登录方式选择），同样独占键盘；检测到引导页会明确拒绝（运行落 `failed`、错误码 `startup_dialog`，附可操作提示），而不是把提示词打进引导向导。
- `completed` 只表示关联回合结束，不表示任务通过验收；缺失用量保持 `null`。
- 真实控制会消耗模型配额，需要可执行文件与登录。一次性项目/状态目录只隔离控制状态：托管仍可能在运行时标准位置留下原生历史，`close_session` 不会删除原生历史。

## 开发检查

仅贡献者需要，与安装无关：

```sh
uv sync --group dev --all-extras
uv run --python 3.12 --group dev scripts/check.py       # FULL：含 live 标记测试
uv run --python 3.12 --group dev scripts/check.py --ci  # CI：-m "not live"，不耗配额/免登录
```

依次运行 Ruff、Pyrefly、pytest（警告即失败）、wheel/sdist 打包、
元数据检查，以及干净安装（核心、`history`、`acp`、组合；uv 与纯 pip 双路验证
file:// URI）与唯一临时目录的外部消费者验证。默认 CI 永不消耗配额；
`live` 测试仅经手动 canonical-repo 任务运行。

## 许可证

MITNC-1.0，见 [LICENSE](LICENSE)。
