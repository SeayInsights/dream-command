//! The session supervisor (ADR 0005): the one module that owns agent sessions, with a message boundary the UI talks through.
//!
//! `protocol` is the boundary (commands in, events out, as versioned JSON), `event_log` is the append-only record
//! every session is rebuilt from (ADR 0006), `backend` is what a Claude, Codex, or Grok backend implements (ADR 0009),
//! `engine` is the supervisor, and `loopback` is the transport that reaches it with nothing but JSON text.

pub mod acp;
pub mod acp_backend;
pub mod antigravity;
pub mod approval;
pub mod backend;
pub mod claude;
pub mod codex;
pub mod grok;
pub mod engine;
pub mod event_log;
pub mod loopback;
pub mod gate_report;
pub mod protocol;
pub mod router;
pub mod usage;

pub use engine::{system_clock, Clock, Supervisor};
pub use loopback::Loopback;
