//! The Antigravity backend: one long-lived `agy acp --process-per-session` process per session (ADR 0028), run by
//! `acp_backend`. This file is what is Antigravity's own.

use std::path::Path;
use std::time::Duration;

use super::launch::{arguments, default_program, environment, AntigravityOptions, Approvals, Sandbox, SessionRecord};
use super::protocol;
use crate::supervisor::acp_backend::{log_left_out, AcpBackend, AcpFactory, Launch, Provider, ProviderOptions};
use crate::supervisor::backend::{GateLimit, StartSpec};

/// The name a session or agent gives to ask for this backend.
pub const BACKEND_NAME: &str = "antigravity";

pub type AntigravityFactory = AcpFactory<AntigravityOptions>;
pub type AntigravityBackend = AcpBackend;

static PROVIDER: Provider = Provider {
    backend_name: BACKEND_NAME,
    title: "Antigravity",
    process: "agy",
    install: if cfg!(windows) {
        "Install the Antigravity CLI (`irm https://antigravity.google/cli/install.ps1 | iex`), then sign in with `agy acp --login`."
    } else {
        "Install the Antigravity CLI (`curl -fsSL https://antigravity.google/cli/install.sh | bash`), then sign in with `agy acp --login`."
    },
    mcp_servers: protocol::acp_mcp_servers,
    session_new: protocol::session_new,
    session_load: protocol::session_load,
    set_model_method: "session/set_model",
    set_model: protocol::session_set_model,
    parse_permission: protocol::parse_permission,
};

impl ProviderOptions for AntigravityOptions {
    const PROVIDER: &'static Provider = &PROVIDER;

    /// ADR 0028: workspace `read_file` and `search_web` run without sending `session/request_permission` on `agy` 1.6.2.
    fn gate_limits(&self) -> Vec<GateLimit> {
        let mut limits = vec![
            GateLimit {
                what: "reading files inside the workspace (such as read_file)",
                why: "Antigravity ACP runs workspace file reads without sending session/request_permission to this host, so the gate never sees them and a profile or rule that denies Read does not stop them (ADR 0028)",
            },
            GateLimit {
                what: "web search (such as search_web)",
                why: "Antigravity ACP runs search_web without sending session/request_permission to this host, so the gate never sees it and a profile or rule that denies Network does not stop it (ADR 0028)",
            },
        ];
        if self.sandbox == Sandbox::Disabled {
            limits.push(GateLimit {
                what: "what an allowed command does outside a sandbox",
                why: "the session was started without --sandbox, so an allowed command runs with the owner's own rights and only the gate's answer stood in front of it (ADR 0028)",
            });
        }
        limits
    }

    fn refused(&self) -> Option<String> {
        AntigravityOptions::refused(self)
    }

    fn refuses_approvals(&self) -> bool {
        self.approvals == Approvals::Refuse
    }

    fn default_model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    fn handshake_timeout(&self) -> Duration {
        self.handshake_timeout
    }

    fn recorded_session(&self, session_id: &str) -> Result<Option<String>, String> {
        self.state_dir.as_deref().map_or(Ok(None), |dir| SessionRecord::new(dir).get(session_id))
    }

    fn record_session(&self, session_id: &str, acp_session_id: &str) -> Result<(), String> {
        self.state_dir.as_deref().map_or(Ok(()), |dir| SessionRecord::new(dir).put(session_id, acp_session_id))
    }

    fn launch(&self, _spec: &StartSpec) -> Result<Launch, String> {
        let environment = environment(std::env::vars_os());
        log_left_out(&PROVIDER, &environment.removed);
        let mut env = environment.kept;
        let mut args = arguments(self);
        // The profile folder replaces this computer's Gemini login. Tests that do not install profiles leave `agy` on its own files.
        if let Some(login) = crate::profiles::antigravity_login() {
            args.extend(["--gemini-dir".to_string(), login.gemini_dir.display().to_string(), "--app-data-dir".to_string(), login.app_data_dir.display().to_string()]);
            crate::profiles::overlay_backend("antigravity", &mut env);
        }
        // Re-resolve when left at the bare default name so installing `agy` while the app is open works without restart.
        let program = if self.program == Path::new("agy") { default_program() } else { self.program.clone() };
        Ok(Launch { program, args, env })
    }
}
