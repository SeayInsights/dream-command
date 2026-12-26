//! The Google Antigravity backend (ADR 0009, ADR 0028): a long-lived `agy acp --process-per-session` process speaking
//! Agent Client Protocol (JSON-RPC 2.0) over stdio, behind the supervisor's `SessionBackend`.
//!
//! `protocol` sorts what the server prints, builds what this host writes, translates `ToolAccess` into ACP `mcpServers`,
//! and maps Antigravity tool names into the approval gate's vocabulary; `launch` is what a start is made of (the program,
//! the arguments, the environment allow-list, the session record); and `backend` joins them to `acp_backend`.

pub mod backend;
pub mod launch;
pub mod protocol;

pub use backend::{AntigravityBackend, AntigravityFactory, BACKEND_NAME};
pub use launch::{AntigravityOptions, Approvals, Sandbox};
