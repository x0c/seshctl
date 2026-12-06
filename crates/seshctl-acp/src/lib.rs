//! Dual-stack ACP stdio protocol adapter supporting:
//! - **ACP v1 (Latest stable)** (`protocolVersion: 1`, `schema-v1.27.0` baseline)
//! - **ACP v2 (Preview)** (`protocolVersion: 2`, aligned with Nov 2026 v2 spec:
//!   role-agnostic `info`/`capabilities`, object support markers `{}`, explicit
//!   `session.mcp.stdio`, immediate `session/prompt` insertion ack `{messageId}`
//!   + `state_update` foreground lifecycle, `session/resume` with `replayFrom`
//!   + `replay_complete`, strict `-32002`/`-32022`/`-32600`/`-32601`/`-32602` errors).
//!
//! Stdout is strictly protocol-owned JSON-RPC 2.0 lines; diagnostics go to stderr.

pub mod agent;
pub mod protocol;
pub mod stdio;
pub mod v1;
pub mod v2;

#[cfg(test)]
mod tests;

pub use agent::ControlAgent;
pub use protocol::{
    require_stdio_mcp_baseline, RpcError, ACP_PREVIEW_MAJOR, ACP_SCHEMA_BASELINE, ACP_WIRE_MAJOR,
    ERR_INTERNAL, ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND,
    ERR_SESSION_NOT_FOUND, ERR_UNSUPPORTED_VERSION, MCP_BASELINE_URL, SUPPORTED_PROTOCOL_VERSIONS,
};
pub use stdio::serve_stdio;
