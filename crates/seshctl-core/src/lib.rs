//! Pure-Rust foundation and session-control engine for `seshctl`.
//!
//! Core APIs are lightweight and side-effect free: inspecting capabilities,
//! describing CLI commands, or building launch plans never spawns processes,
//! creates storage, or mutates global runtime configuration.

pub mod acp_client;
pub mod besteffort;
pub mod controller;
pub mod correlation;
pub mod describe;
pub mod errors;
pub mod history;
pub mod models;
pub mod runtime;
pub mod storage;
pub mod store;
pub mod supervisor;
pub mod terminal;

pub use acp_client::{
    acp_command_for_runtime, acp_command_for_runtime_with_options, acp_runtime_available,
    acp_runtime_spec, acp_runtime_specs, available_inbound_acp_runtimes,
    describe_inbound_acp_specs, is_acp_pane, is_adapter_diagnostic_chunk, supports_inbound_acp,
    validate_acp_mcp_support, AcpClientProcess, AcpLiveStreamEmitter, AcpPromptOutcome,
    AcpRuntimeSpec, ACP_PANE_PREFIX, LIVE_STREAM_SOCKET_ENV,
};
pub use besteffort::{
    create_session_best_effort, BestEffortAttempt, BestEffortOptions, BestEffortResult,
    DEFAULT_ATTEMPTS_PER_RUNTIME, DEFAULT_BACKOFF_BASE, DEFAULT_BACKOFF_CAP,
    DEFAULT_CONFIRM_WINDOW,
};
pub use controller::{
    sessions_filename, LocalController, SessionController, SessionRegistry, SessionRow,
};
pub use correlation::{
    build_result, compact_event, compact_namespace, correlate, has_marker, marker, own_message,
    project_event, validate_prompt, wire_prompt,
    DEFAULT_NAMESPACE as CORRELATION_DEFAULT_NAMESPACE,
};
pub use errors::{
    ok_envelope, ControlError, Envelope, ErrorPayload, CODE_CONFLICT, CODE_CREATE_EXHAUSTED,
    CODE_IDEMPOTENCY_CONFLICT, CODE_LOST_OWNERSHIP, CODE_MODEL_UNSUPPORTED, CODE_NOT_AUTHORIZED,
    CODE_NOT_FOUND, CODE_STORE_TOO_NEW, CODE_TERMINAL_RUN, CODE_TIMEOUT, CODE_UNAVAILABLE,
    CODE_UNCERTAIN_DELIVERY, CODE_UNSUPPORTED, CODE_UPSTREAM_FAILURE, CODE_USAGE, EXIT_AUTH,
    EXIT_CONFLICT, EXIT_ERROR, EXIT_NOT_FOUND, EXIT_TIMEOUT, EXIT_USAGE,
};
pub use history::{ActivityObservation, HistoryObserver};
pub use models::{
    normalize_prompt, prompt_text, resource_link, text_block, ContentBlock, ControlEvent,
    RunResult, RunState, SessionHandle, LEGACY_RESOURCE_BLOCK, RESOURCE_LINK_BLOCK, TEXT_BLOCK,
};
pub use runtime::{
    build_create_plan, build_resume_plan, builtin_profiles, check_executable, composer_region,
    default_registry, describe_runtimes, display_argv, is_available, validate_mcp_servers,
    CreatePlanOptions, LaunchPlan, McpChannel, McpDescriptor, McpServer, ResumePlanOptions,
    ResumeSessionMapping, RuntimeDescriptor, RuntimeProfile, RuntimeRegistry, BUILTIN_RUNTIME_IDS,
};
pub use storage::{ReadOnlyControlStore, StoragePaths, StorageStatus};
pub use store::{
    canonical_json, default_home, digest, run_version, runs_filename, RunStore,
    DEFAULT_NAMESPACE as STORE_DEFAULT_NAMESPACE, DEFAULT_SUPERVISOR, MAX_ACTIVE_RUNS,
    RUNS_DB_DEFAULT, SCHEMA_VERSION,
};
pub use supervisor::observation_changes;
pub use terminal::{
    blocked_input_cause, pane_name_for, socket_name_for, PaneInputLockGuard, PaneRecord,
    PaneRegistry, ServerBinding, TmuxBackend, DEFAULT_CALL_TIMEOUT_SECS,
};

pub const PACKAGE_NAME: &str = "seshctl";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Linked `seshkit-core` library version (`Cargo.toml` git pin).
pub fn seshkit_core_version() -> &'static str {
    seshkit_core::TOOL_VERSION
}

/// Compile-time link check confirming `seshkit-core` is wired directly into `seshctl-core`.
pub fn seshkit_core_linked() -> bool {
    !seshkit_core_version().is_empty()
}
