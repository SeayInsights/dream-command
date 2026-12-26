//! The Grok backend: one long-lived `grok agent --no-leader stdio` process per session (ADR 0027), run by
//! `acp_backend`. This file is what is Grok's own.

use std::path::Path;
use std::time::Duration;

use super::launch::{arguments, capture, default_program, environment, signed_in_text, Approvals, GrokOptions, SessionRecord};
use super::protocol;
use crate::supervisor::acp_backend::{log_left_out, AcpBackend, AcpFactory, Launch, Provider, ProviderOptions};
use crate::supervisor::backend::{GateLimit, StartSpec};

/// The name a session or agent gives to ask for this backend.
pub const BACKEND_NAME: &str = "grok";

pub type GrokFactory = AcpFactory<GrokOptions>;
pub type GrokBackend = AcpBackend;

static PROVIDER: Provider = Provider {
    backend_name: BACKEND_NAME,
    title: "Grok",
    process: "grok",
    install: "Install Grok Build, then sign in with `grok login`.",
    mcp_servers: protocol::acp_mcp_servers,
    session_new: protocol::session_new,
    session_load: protocol::session_load,
    set_model_method: "session/set_config_option",
    set_model: protocol::session_set_model,
    parse_permission: protocol::parse_permission,
};

impl ProviderOptions for GrokOptions {
    const PROVIDER: &'static Provider = &PROVIDER;

    /// ADR 0027. A write was seen to ask. The OS sandbox is not enforced by Grok 1.0.116 on Windows.
    fn gate_limits(&self) -> Vec<GateLimit> {
        vec![
            GateLimit {
                what: "an operating-system sandbox around the process",
                why: "Grok 1.0.116 on Windows reports that this build has no sandbox enforcement, so Dream Command does not pass --sandbox and a command the gate allows still runs with the owner's own rights (ADR 0027)",
            },
            GateLimit {
                what: "a shell command when the profile asks",
                why: "Grok 1.0.116 does not ask about a shell command, so an Ask on commands is held closed with --deny Bash(*) and the shell tool names, the same flags as a Deny (ADR 0027)",
            },
        ]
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

    fn launch(&self, spec: &StartSpec) -> Result<Launch, String> {
        let mut environment = environment(std::env::vars_os());
        crate::profiles::overlay_backend("grok", &mut environment.kept);
        log_left_out(&PROVIDER, &environment.removed);

        let program = if self.program == Path::new("grok") { default_program() } else { self.program.clone() };
        if self.check_sign_in && !self.sign_in_cached() {
            let signed_in = capture(&program, &["models"], &environment.kept, Duration::from_secs(20))
                .map(|(code, text)| signed_in_text(&text, code))
                .unwrap_or(false);
            if !signed_in {
                return Err("Grok is not signed in. Sign in with `grok login`, then start the session again.".to_string());
            }
            self.remember_signed_in();
        }
        let holds = self.holds.as_ref().map(|holds| holds(spec)).unwrap_or_default();
        Ok(Launch { program, args: arguments(&holds), env: environment.kept })
    }
}
