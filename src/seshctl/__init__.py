"""Reusable coding-agent session control: foundation layer.

Core imports are lightweight and side-effect free: importing this package
never touches ACP, SeshKit, native histories, storage, terminals or the
network. Generating a launch plan, reading capability maps or building an
unopened :class:`RunStore` performs no I/O beyond PATH lookup for
availability probes.
"""

from __future__ import annotations

from seshctl import besteffort, correlation, errors, models, runtime, store
from seshctl.besteffort import (
    BestEffortAttempt,
    BestEffortResult,
    create_session_best_effort,
)
from seshctl.correlation import (
    build_result,
    compact_event,
    compact_namespace,
    correlate,
    has_marker,
    marker,
    own_message,
    project_event,
    validate_prompt,
    wire_prompt,
)
from seshctl.errors import ControlError
from seshctl.models import (
    RESOURCE_LINK_BLOCK,
    ControlEvent,
    RunResult,
    SessionController,
    SessionHandle,
    normalize_prompt,
    prompt_text,
    resource_link,
    text_block,
)
from seshctl.runtime import (
    MCP_CHANNEL_ENV,
    MCP_CHANNEL_FLAG,
    MCP_CHANNEL_OVERRIDE,
    MCP_CHANNEL_UNSUPPORTED,
    LaunchPlan,
    RuntimeProfile,
    RuntimeRegistry,
    build_create_plan,
    build_resume_plan,
    composer_region,
    default_registry,
    describe_runtimes,
    display_argv,
    is_available,
    runtime_profile,
    validate_mcp_servers,
)
from seshctl.store import RunStore, default_home, digest, run_version

__version__ = "0.1.5"

__all__ = [
    "__version__",
    "BestEffortAttempt",
    "BestEffortResult",
    "ControlError",
    "ControlEvent",
    "LaunchPlan",
    "MCP_CHANNEL_ENV",
    "MCP_CHANNEL_FLAG",
    "MCP_CHANNEL_OVERRIDE",
    "MCP_CHANNEL_UNSUPPORTED",
    "RESOURCE_LINK_BLOCK",
    "RunResult",
    "RunStore",
    "RuntimeProfile",
    "RuntimeRegistry",
    "SessionController",
    "SessionHandle",
    "build_create_plan",
    "build_resume_plan",
    "build_result",
    "besteffort",
    "compact_event",
    "compact_namespace",
    "composer_region",
    "correlate",
    "correlation",
    "create_session_best_effort",
    "default_home",
    "default_registry",
    "describe_runtimes",
    "digest",
    "display_argv",
    "errors",
    "has_marker",
    "is_available",
    "marker",
    "models",
    "normalize_prompt",
    "own_message",
    "project_event",
    "prompt_text",
    "resource_link",
    "run_version",
    "runtime",
    "runtime_profile",
    "store",
    "text_block",
    "validate_mcp_servers",
    "validate_prompt",
    "wire_prompt",
]
