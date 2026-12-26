//! The session supervisor as the shipped app holds it (work order 2e5a9944; ADR 0005, 0017, 0018 and 0019).
//!
//! `AppSupervisor` builds the supervisor from the app's data directory (its event log, the Claude backend asking the host
//! for approvals, and the approval gate) and offers what the webview may do as plain functions: list, start, dispatch, send, interrupt,
//! answer, end, resume and replay. The Tauri commands (`commands::sessions`) call these one for one, so every one is tested
//! without a window.
//!
//! **What the webview cannot do, on purpose.** There is no function here that takes a supervisor request as text, and none that
//! grants an "allow always". ADR 0019: a command that wrapped the supervisor's text entry point would let a script in the
//! webview send an "allow always" with the scope of the user. The owner's one answer for one approval is here (`answer`); a rule
//! that outlives it is the agent panel's work, with its own screen.
//!
//! **Folders.** A session starts in a folder that exists, in the form the file system gives it (its real case, no `.` or `..`,
//! no `\\?\` prefix), so that one folder is one string: a project rule matches the string a session was started with (ADR 0019).
//! No folder is trusted, so a session reads none of its folder's own settings (the owner's decision of 2026-11-24).

use std::path::{Path, PathBuf};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::Serialize;

use crate::agents::{Agent, AgentChanges, AgentError, AgentStore, NewAgent, SkillDraft, SkillLibrary, SkillLink};
use crate::command_routing::{decide_route, RouteContext, RouteError, RouteSelection};
use crate::cli_signin::{claude_status, codex_status, CliStatus};
use crate::gate::policy::Decision;
use crate::gate::Gate;
use crate::handoffs::access::{AgentConnectionUse, HandoffAccess};
use crate::handoffs::delivery::{Delivery, DeliveryHost, FROM};
use crate::handoffs::roster::AgentRoster;
use crate::handoffs::server::{HandoffServer, Tokens};
use crate::handoffs::tools::{ConnectionTools, HandoffTools, Notifier, Roster};
use crate::handoffs::{Handoff, HandoffStore};
use crate::supervisor::antigravity::{self, AntigravityFactory, AntigravityOptions, Approvals as AntigravityApprovals};
use crate::supervisor::approval::{ApprovalGate, ApprovalRequest, Preview};
use crate::supervisor::backend::StartSpec;
use crate::supervisor::claude::{Approvals, ClaudeFactory, ClaudeOptions, InstructionsOf, BACKEND_NAME};
use crate::supervisor::codex::{CodexFactory, CodexOptions};
use crate::supervisor::codex::BACKEND_NAME as CODEX_BACKEND_NAME;
use crate::supervisor::grok::{self, Approvals as GrokApprovals, GrokFactory, GrokOptions};
use crate::supervisor::event_log::{EventLog, LogError, LogLock, Thread, ThreadEvent, ThreadMember};
use crate::supervisor::protocol::{Command, Event, EventKind, Outcome, RejectCode, Request, SessionState, SessionSummary, PROTOCOL_VERSION};
use crate::supervisor::router::RouterFactory;
use crate::commands::db::open_db;
use crate::commands::ds_write::{row_exists, write_confirmed, DreamStudio, Limits};
use crate::project_match::project_id_for_folder;
use crate::session_room::{self, review_diff, review_packet, reviewer_backend};
use crate::supervisor::gate_report::{record_arguments as gate_arguments, GateReport, GateReporter};
use crate::supervisor::usage::{record_arguments, UsageReport, UsageReporter};
use crate::supervisor::{system_clock, Supervisor};

/// Who an owner's message says it is from. The supervisor keeps it in the log.
const OWNER: &str = "owner";

/// Writes one turn through the installed `ds`. A missing install, a refused write, or a row that cannot be read back is logged.
/// The turn in the session log still stands.
struct StudioUsage(DreamStudio);

impl UsageReporter for StudioUsage {
    fn report(&self, report: &UsageReport) {
        let mut report = report.clone();
        if report.project_id.is_none() {
            if let Ok(db) = open_db() {
                report.project_id = project_id_for_folder(&db, &report.cwd);
            }
        }
        let database = self.0.home().join("state").join("studio.db");
        let result = write_confirmed(
            &self.0,
            &Limits::default(),
            |token| record_arguments(&report, token.as_str()),
            |token| {
                let id = token.as_str();
                row_exists(
                    &database,
                    "SELECT 1 FROM ai_canonical_events WHERE event_type = 'token.consumed' AND json_extract(payload, '$.report_token') = ?1",
                    &[&id],
                )
            },
        );
        if let Err(why) = result {
            log::warn!("usage was not recorded: {why}");
        }
    }
}

/// Copies one turn's gate decisions through `ds`. A missing install or a refused write is logged. The audit log is separate.
struct StudioGate(DreamStudio);

impl GateReporter for StudioGate {
    fn report(&self, report: &GateReport) {
        let mut report = report.clone();
        if report.project_id.is_none() {
            if let Ok(db) = open_db() {
                report.project_id = project_id_for_folder(&db, &report.cwd);
            }
        }
        let database = self.0.home().join("state").join("studio.db");
        let result = write_confirmed(
            &self.0,
            &Limits::default(),
            |token| gate_arguments(&report, token.as_str()),
            |token| {
                let id = token.as_str();
                row_exists(
                    &database,
                    "SELECT 1 FROM ai_canonical_events WHERE event_type = 'session.gate.summary' AND json_extract(payload, '$.report_token') = ?1",
                    &[&id],
                )
            },
        );
        if let Err(why) = result {
            log::warn!("the gate summary was not recorded: {why}");
        }
    }
}

/// What a session needs after its turn: where it ran, and the check frozen at the start.
#[derive(Clone)]
struct SessionPlan {
    cwd: String,
    backend: String,
    agent_id: Option<String>,
    edits: bool,
    check: Option<String>,
}

/// How many sessions may be live (not ended) at once. Each one is a process of the agent's CLI, started by the window's
/// command, so the window is held to what the terminal is held to (`pty::session::MAX_SESSIONS`).
pub const MAX_LIVE_SESSIONS: usize = 16;

/// Why a call did not do what was asked, as the webview reads it: a `code` to act on and `message` to show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionError {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

impl SessionError {
    pub fn new(code: &str, message: impl Into<String>) -> SessionError {
        SessionError { code: code.to_string(), message: message.into(), session_id: None }
    }
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

/// A session that was just started: its name, the folder as it is kept, and the events the start appended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StartedSession {
    pub session_id: String,
    pub cwd: String,
    pub events: Vec<Event>,
}

/// A reviewed instruction sent to a new session through the ordinary supervisor message path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DispatchedCommand {
    pub session_id: String,
    pub cwd: String,
    pub backend: String,
    pub agent_id: Option<String>,
    pub events: Vec<Event>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThreadDispatch {
    pub session_id: String,
    pub created_session: bool,
}

pub struct AppSupervisor {
    supervisor: Supervisor,
    _log_lock: LogLock,
    session_log_path: PathBuf,
    /// The agents of the projects (ADR 0021), or why there are none: the app still starts, and sessions without an agent still run.
    agents: Result<Arc<Mutex<AgentStore>>, SessionError>,
    /// What an agent hands another and the tools it does it with (ADR 0022), or why there are none: sessions then run without the tools.
    handoffs: Result<Handoffs, SessionError>,
    /// The approval gate, which is told which agent the owner has let use which connection once the connections are open.
    gate: Arc<dyn ApprovalGate>,
    /// The backends the supervisor can start, by name. An agent whose backend is not here is refused, with the reason.
    backends: Vec<String>,
    next: AtomicU64,
    max_live: usize,
    /// Held from the count of live sessions to the start of the new one, so that two starts at once cannot both pass the limit.
    starting: Mutex<()>,
    thread_sending: Mutex<()>,
    /// Per session: the folder it may write, and the check command frozen before the agent could edit it.
    plans: Arc<Mutex<HashMap<String, SessionPlan>>>,
    turn_watch: AtomicBool,
}

/// The hand-off store, the loopback server that carries the tools, and the delivery of what they commit (ADR 0022).
struct Handoffs {
    store: Arc<Mutex<HandoffStore>>,
    delivery: Arc<Delivery>,
    server: Mutex<HandoffServer>,
    access: Arc<HandoffAccess>,
    tokens: Arc<Tokens>,
}

/// The hand-offs are kept in `app_data_dir/handoffs/handoffs.db`, and the tools are served on the loopback address. Neither is
/// needed for the app to run: a session starts without the tools when either cannot be made, and the reason is in the log.
fn open_handoffs(app_data_dir: &Path, agents: &Arc<Mutex<AgentStore>>) -> Result<Handoffs, SessionError> {
    let unavailable = |what: &str, why: String| SessionError::new("handoffs_unavailable", format!("{what}: {why}"));
    let folder = app_data_dir.join("handoffs");
    std::fs::create_dir_all(&folder).map_err(|e| unavailable("the hand-offs folder could not be made", e.to_string()))?;
    let store = Arc::new(Mutex::new(HandoffStore::open(&folder.join("handoffs.db")).map_err(|e| unavailable("the hand-off store could not be opened", e.to_string()))?));
    let roster: Arc<dyn Roster> = Arc::new(AgentRoster(agents.clone()));
    let delivery = Delivery::new(store.clone(), roster.clone());
    let log_path = app_data_dir.join("sessions").join("sessions.db");
    let thread_lookup = Arc::new(move |session: &str| {
        EventLog::open(&log_path).and_then(|log| log.thread_of_session(session)).map_err(|error| error.to_string())
    });
    let tools = Arc::new(HandoffTools::new(store.clone(), roster, delivery.clone()).with_thread_lookup(thread_lookup));
    let tokens = Arc::new(Tokens::new());
    let server = HandoffServer::start(tools, tokens.clone()).map_err(|e| unavailable("the hand-off server could not be started", e.to_string()))?;
    let access = Arc::new(HandoffAccess::new(server.url(), tokens.clone()).with_connections(server.connections()));
    Ok(Handoffs { store, delivery, server: Mutex::new(server), access, tokens })
}

/// What the shipped app starts its sessions with: the program given, asking the host for the approvals the CLI would otherwise
/// put to a person. The owner's own settings still apply (`Settings::Owner`), and no folder is trusted (`trusted_folders` is empty).
pub fn app_options(program: PathBuf) -> ClaudeOptions {
    ClaudeOptions { program, approvals: Approvals::AskHost, ..ClaudeOptions::default() }
}

impl AppSupervisor {
    /// The supervisor of the shipped app: its log under `app_data_dir/sessions`, registered provider backends asking the host for each
    /// approval the CLI would put to a person, and the approval gate (its rules file and audit log under the same directory)
    /// deciding them. The CLI is given a hook of the host's own that says ask for every tool, so a tool the settings allow reaches the gate too (ADR 0019, work order e65420ef; the owner's own settings file was not run with it).
    pub fn open_in_app(app_data_dir: &Path) -> Result<AppSupervisor, SessionError> {
        let claude = ClaudeOptions::default();
        let mut codex = CodexOptions::default();
        codex.state_dir = Some(app_data_dir.join("codex-threads"));
        let (claude_sign_in, codex_sign_in) = std::thread::scope(|scope| {
            let claude_probe = scope.spawn(|| claude_status(&claude.program));
            let codex_probe = scope.spawn(|| codex_status(&codex.program));
            (claude_probe.join().unwrap_or(CliStatus::Unavailable), codex_probe.join().unwrap_or(CliStatus::Unavailable))
        });
        log::info!("CLI sign-in: claude={claude_sign_in:?}, codex={codex_sign_in:?}");
        let codex = (codex_sign_in == CliStatus::SignedIn).then_some(codex);
        let app = AppSupervisor::open_with_codex(app_data_dir, app_options(claude.program), codex, Arc::new(Gate::new(app_data_dir)))?;
        match DreamStudio::locate() {
            Ok(studio) => {
                app.supervisor.set_usage_reporter(Arc::new(StudioUsage(studio.clone())));
                app.supervisor.set_gate_reporter(Arc::new(StudioGate(studio)));
            }
            Err(why) => log::warn!("usage was not recorded: {why}"),
        }
        Ok(app)
    }

    /// `open_in_app`, with the program that stands for `claude` given (a test gives the stand-in).
    pub fn open_in_app_with(app_data_dir: &Path, program: PathBuf) -> Result<AppSupervisor, SessionError> {
        AppSupervisor::open(app_data_dir, app_options(program), Arc::new(Gate::new(app_data_dir)))
    }

    /// The same supervisor, held to `max` live sessions instead of `MAX_LIVE_SESSIONS`.
    pub fn limited_to(mut self, max: usize) -> AppSupervisor {
        self.max_live = max;
        self
    }

    /// As `open_in_app`, with the options and the gate given (a test gives the stand-in `claude`).
    pub fn open(app_data_dir: &Path, options: ClaudeOptions, gate: Arc<dyn ApprovalGate>) -> Result<AppSupervisor, SessionError> {
        AppSupervisor::open_with_codex(app_data_dir, options, None, gate)
    }

    /// Starts the same app supervisor with Codex registered when its own CLI is signed in.
    /// Tests supply a stand-in Codex program here; the shipped app probes before calling it.
    pub fn open_with_codex(app_data_dir: &Path, options: ClaudeOptions, codex: Option<CodexOptions>, gate: Arc<dyn ApprovalGate>) -> Result<AppSupervisor, SessionError> {
        let antigravity = AntigravityOptions {
            approvals: AntigravityApprovals::AskHost,
            state_dir: Some(app_data_dir.join("sessions").join("antigravity")),
            ..AntigravityOptions::default()
        };
        AppSupervisor::open_with_backends(app_data_dir, options, codex, Some(antigravity), gate)
    }

    /// Starts the app supervisor with optional Codex and Antigravity backend options (tests supply stand-in binaries).
    pub fn open_with_backends(
        app_data_dir: &Path,
        options: ClaudeOptions,
        codex: Option<CodexOptions>,
        antigravity: Option<AntigravityOptions>,
        gate: Arc<dyn ApprovalGate>,
    ) -> Result<AppSupervisor, SessionError> {
        let folder = app_data_dir.join("sessions");
        std::fs::create_dir_all(&folder).map_err(|e| SessionError::new("log_unavailable", format!("the sessions folder {} could not be made: {e}", folder.display())))?;
        let agents = AgentStore::open(&app_data_dir.join("agents").join("agents.db"))
            .map(|store| Arc::new(Mutex::new(store)))
            .map_err(|e| SessionError::new("agents_unavailable", e.to_string()));
        if let Err(why) = &agents {
            log::error!("agents are unavailable: {why}");
        }
        let handoffs = match &agents {
            Ok(agents) => open_handoffs(app_data_dir, agents),
            Err(why) => Err(why.clone()),
        };
        if let Err(why) = &handoffs {
            log::error!("the hand-off tools are unavailable: {why}");
        }
        let instructions = match &agents {
            Ok(store) => {
                let store = store.clone();
                Arc::new(move |id: &str| {
                    let store = store.lock().unwrap_or_else(|e| e.into_inner());
                    let agent = store.get(id).map_err(|e| e.to_string())?;
                    Ok(agent.map(|agent| agent.role).filter(|text| !text.trim().is_empty()))
                }) as InstructionsOf
            }
            Err(why) => {
                let why = why.to_string();
                Arc::new(move |_: &str| Err(why.clone())) as InstructionsOf
            }
        };
        let gate_for_holds = gate.clone();
        let grok_options = GrokOptions::with_defaults(|grok| {
            grok.approvals = GrokApprovals::AskHost;
            grok.state_dir = Some(app_data_dir.join("sessions").join("grok"));
            grok.check_sign_in = true;
            grok.holds = Some(Arc::new(move |spec: &StartSpec| {
                grok::launch::hold_arguments(|tool| match gate_for_holds.preview(&ApprovalRequest::named(spec.session_id.clone(), spec.cwd.clone(), "preview", tool)) {
                    Preview::Allow => Decision::Allow,
                    Preview::Ask => Decision::Ask,
                    Preview::Deny => Decision::Deny,
                })
            }));
        });
        let mut claude = ClaudeFactory::new(options).with_instructions(instructions.clone());
        let mut grok = GrokFactory::new(grok_options).with_instructions(instructions.clone());
        if let Ok(h) = &handoffs {
            claude = claude.with_tool_access(h.access.clone());
            grok = grok.with_tool_access(h.access.clone());
        }
        let mut router = RouterFactory::new().with(BACKEND_NAME, Arc::new(claude));
        router = router.with(grok::BACKEND_NAME, Arc::new(grok));
        if let Some(codex) = codex {
            let mut factory = CodexFactory::new(codex).with_instructions(instructions.clone());
            if let Ok(h) = &handoffs {
                factory = factory.with_tool_access(h.access.clone());
            }
            router = router.with(CODEX_BACKEND_NAME, Arc::new(factory));
        }
        if let Some(antigravity_options) = antigravity {
            let mut factory = AntigravityFactory::new(antigravity_options).with_instructions(instructions.clone());
            if let Ok(h) = &handoffs {
                factory = factory.with_tool_access(h.access.clone());
            }
            router = router.with(antigravity::BACKEND_NAME, Arc::new(factory));
        }
        let backends = router.backends();
        let session_log_path = folder.join("sessions.db");
        let _log_lock = EventLog::lock_exclusive(&session_log_path).map_err(|e| SessionError::new("log_unavailable", e.to_string()))?;
        let supervisor = Supervisor::open_with_gate(&session_log_path, Arc::new(router), system_clock(), gate.clone()).map_err(|e| SessionError::new("log_unavailable", e.to_string()))?;
        Ok(AppSupervisor { supervisor, _log_lock, session_log_path, agents, handoffs, gate, backends, next: AtomicU64::new(1), max_live: MAX_LIVE_SESSIONS, starting: Mutex::new(()), thread_sending: Mutex::new(()), plans: Arc::new(Mutex::new(HashMap::new())), turn_watch: AtomicBool::new(false) })
    }

    /// Serves the owner's connections' tools to the agents' sessions from now on (ADR 0023 decision 6): the server is started before
    /// the connections are open, so they are attached here once they are. Without the hand-off tools there is nowhere to attach them.
    pub fn attach_connections(&self, connections: Arc<dyn ConnectionTools>) {
        if let Ok(h) = &self.handoffs {
            let (slot, grants) = {
                let server = h.server.lock().unwrap_or_else(|e| e.into_inner());
                (server.connections(), server.grants())
            };
            // a connection's tool runs for a call this gate let through, once (ADR 0023 decision 11): a gate that issues no grants runs none
            *grants.write().unwrap_or_else(|e| e.into_inner()) = self.gate.call_grants();
            *slot.write().unwrap_or_else(|e| e.into_inner()) = Some(connections);
            // the gate asks the first call of an agent to a connection, and needs to know which agent a session runs and what the owner allowed
            self.gate.attach_connection_use(Arc::new(AgentConnectionUse::new(h.tokens.clone(), slot)));
        }
    }

    /// Starts delivering the hand-offs the tools commit: the nudges, and the failing of what an agent never answers. Once, after the
    /// supervisor is held in an `Arc`; the delivery holds it weakly, so it ends with the supervisor.
    pub fn attach_delivery(self: &Arc<Self>) {
        if let Ok(h) = &self.handoffs {
            let host: Arc<dyn DeliveryHost> = self.clone();
            h.delivery.attach(Arc::downgrade(&host), self.supervisor.subscribe());
        }
    }

    /// After each turn, runs a frozen check and, for a worker, starts a reviewer on another provider. Once.
    pub fn watch_turns(self: &Arc<Self>) {
        if self.turn_watch.swap(true, Ordering::SeqCst) {
            return;
        }
        let weak = Arc::downgrade(self);
        let events = self.supervisor.subscribe();
        let _ = std::thread::Builder::new().name("turn-follow".into()).spawn(move || {
            while let Ok(event) = events.recv() {
                if !matches!(event.kind, EventKind::TurnEnded { .. }) {
                    continue;
                }
                let Some(app) = weak.upgrade() else { return };
                if let Err(why) = app.after_turn(&event.session_id) {
                    log::warn!("the turn was not followed: {why}");
                }
            }
        });
    }

    /// Whether hand-offs are being delivered: the thread that does it is running. False when there are no hand-offs, before `attach_delivery` and after `shutdown`.
    pub fn delivering(&self) -> bool {
        self.handoffs.as_ref().is_ok_and(|h| h.delivery.running())
    }

    /// The hand-offs of the project in `project`, newest first: what the window shows. Read only; the window cannot send, answer or fail one.
    pub fn handoffs(&self, project: &str) -> Result<Vec<Handoff>, SessionError> {
        let project = canonical_folder(project)?;
        self.with_handoffs(|store| store.list(&project))
    }

    /// One hand-off, as stored, task and reply in full. Reading it as the window does not mark it seen by its sender.
    pub fn handoff(&self, id: &str) -> Result<Handoff, SessionError> {
        self.with_handoffs(|store| store.get(id))?.ok_or_else(|| SessionError::new("unknown_handoff", format!("there is no hand-off {id:?}")))
    }

    fn with_handoffs<T>(&self, work: impl FnOnce(&HandoffStore) -> Result<T, crate::handoffs::HandoffError>) -> Result<T, SessionError> {
        let h = self.handoffs.as_ref().map_err(|why| why.clone())?;
        let store = h.store.lock().unwrap_or_else(|e| e.into_inner());
        work(&store).map_err(|e| SessionError::new("handoffs_unavailable", e.to_string()))
    }

    fn call(&self, command: Command) -> Outcome {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        self.supervisor.handle(Request { v: PROTOCOL_VERSION, id, command }).outcome
    }

    fn events(&self, command: Command) -> Result<Vec<Event>, SessionError> {
        match self.call(command) {
            Outcome::Ok { events } => Ok(events),
            Outcome::Rejected { code, message } => Err(refused(code, message)),
            Outcome::Sessions { .. } => Err(SessionError::new("unexpected", "the supervisor answered with a list where events were asked for")),
        }
    }

    pub fn list(&self) -> Result<Vec<SessionSummary>, SessionError> {
        match self.call(Command::ListSessions {}) {
            Outcome::Sessions { sessions } => Ok(sessions),
            Outcome::Rejected { code, message } => Err(refused(code, message)),
            Outcome::Ok { .. } => Err(SessionError::new("unexpected", "the supervisor answered with events where a list was asked for")),
        }
    }

    /// Starts a Claude session in `cwd`, under a name made here. Refused when `max_live` sessions are already open: every session not ended counts, a suspended one too.
    pub fn start(&self, cwd: &str) -> Result<StartedSession, SessionError> {
        self.start_selected(cwd, None)
    }

    /// Starts `backend` when the owner picked one this app has registered. `None` keeps the original Claude start.
    pub fn start_selected(&self, cwd: &str, backend: Option<&str>) -> Result<StartedSession, SessionError> {
        match backend.map(str::trim).filter(|name| !name.is_empty()) {
            None => self.start_on(cwd, BACKEND_NAME, None, None, None),
            Some(name) => {
                if !self.backends.iter().any(|item| item == name) {
                    let can = self.backends.join(", ");
                    return Err(SessionError::new(
                        "provider_unavailable",
                        format!("{name:?} is not a provider this app can start (it can start: {can})"),
                    ));
                }
                self.start_on(cwd, name, None, None, None)
            }
        }
    }

    /// Starts a session as the stored agent `agent_id`: in the agent's project folder, on its backend and its model, with its id
    /// in the log. Refused, with the reason, when there is no such agent, when its backend is one this app cannot start (Codex, until
    /// it can say whether it is signed in), when its folder is gone, or when `max_live` sessions are open.
    pub fn start_agent(&self, agent_id: &str) -> Result<StartedSession, SessionError> {
        let agent = self.with_agents(|store| store.get(agent_id))?.ok_or_else(|| SessionError::new("unknown_agent", format!("there is no agent {agent_id:?}")))?;
        if !self.backends.contains(&agent.backend) {
            let can = self.backends.join(", ");
            return Err(SessionError::new(
                "provider_unavailable",
                format!("agent {:?} runs on {:?}, which this app cannot start yet (it can start: {can}); change the agent's provider or wait for that one", agent.name, agent.backend),
            ));
        }
        let started = self.start_on(&agent.project, &agent.backend, Some(agent.id.clone()), agent.model.clone(), agent.profile.clone())?;
        if !agent.tool_rules.is_empty() {
            self.gate.bind_session_tool_rules(&started.session_id, &agent.tool_rules);
        }
        Ok(started)
    }

    /// Starts the selected registered backend, then sends the owner's reviewed text through the
    /// same message path as Sessions. A send failure names the session that was already started.
    pub fn dispatch_command(&self, cwd: &str, text: &str, backend: Option<&str>, agent_id: Option<&str>) -> Result<DispatchedCommand, SessionError> {
        let project = canonical_folder(cwd)?;
        let agents = if agent_id.is_some() { self.with_agents(|store| store.list(&project))? } else { Vec::new() };
        let route = decide_route(text, RouteSelection { backend, agent_id }, &RouteContext { project: &project, backends: &self.backends, agents: &agents })
            .map_err(route_refused)?;
        let chosen = route.agent_id.as_deref().and_then(|id| agents.iter().find(|agent| agent.id == id));
        let model = chosen.and_then(|agent| agent.model.clone());
        let profile = chosen.and_then(|agent| agent.profile.clone());
        let started = self.start_on(&route.project, &route.backend, route.agent_id.clone(), model, profile)?;
        let sent = self.send(&started.session_id, &route.prompt);
        finish_dispatch(started, route.backend, route.agent_id, sent)
    }

    fn start_on(&self, cwd: &str, backend: &str, agent_id: Option<String>, model: Option<String>, profile: Option<String>) -> Result<StartedSession, SessionError> {
        let cwd = canonical_folder(cwd)?;
        let _one_at_a_time = self.starting.lock().unwrap_or_else(|e| e.into_inner());
        let live = self.list()?.iter().filter(|s| s.state != SessionState::Ended).count();
        if live >= self.max_live {
            return Err(SessionError::new("too_many_sessions", format!("{live} sessions are open (not ended) and at most {} may be; end one first", self.max_live)));
        }
        let session_id = self.new_session_id();
        // Bound before the process starts, so a backend that reads the profile at launch sees this agent's profile.
        self.gate.bind_session_profile(&session_id, profile.as_deref());
        let edits = self.gate.allows_file_edits(&session_id);
        let check = if edits { session_room::freeze_check(Path::new(&cwd)) } else { None };
        let folder = if edits {
            match session_room::prepare_edit_folder(Path::new(&cwd), &session_id) {
                Ok(path) => path.to_string_lossy().into_owned(),
                Err(why) => {
                    log::warn!("session {session_id} stays in the project folder: {why}");
                    cwd.clone()
                }
            }
        } else {
            cwd.clone()
        };
        self.plans.lock().unwrap_or_else(|e| e.into_inner()).insert(
            session_id.clone(),
            SessionPlan { cwd: folder.clone(), backend: backend.to_string(), agent_id: agent_id.clone(), edits, check },
        );
        let events = self.events(Command::StartSession { session_id: session_id.clone(), backend: backend.to_string(), cwd: folder.clone(), agent_id, model })?;
        Ok(StartedSession { session_id, cwd: folder, events })
    }

    /// Makes an agent of the project in `project` (a folder that exists, as `start` takes it). It answers to nobody until told.
    pub fn create_agent(&self, project: &str, name: &str, backend: &str, model: Option<&str>, role: &str) -> Result<Agent, SessionError> {
        self.create_agent_with_profile(project, name, backend, model, role, None)
    }

    /// As `create_agent`, with the gate profile for this agent's sessions. None uses the profile in the rules file.
    pub fn create_agent_with_profile(&self, project: &str, name: &str, backend: &str, model: Option<&str>, role: &str, profile: Option<&str>) -> Result<Agent, SessionError> {
        let project = canonical_folder(project)?;
        let new = NewAgent { project, name: name.to_string(), backend: backend.to_string(), model: model.map(str::to_string), role: role.to_string(), profile: profile.map(str::to_string) };
        self.with_agents(|store| store.create(&new))
    }

    pub fn set_agent_tool_rules(&self, id: &str, rules: std::collections::BTreeMap<String, String>) -> Result<Agent, SessionError> {
        self.with_agents(|store| store.set_tool_rules(id, rules))
    }

    /// The agents of the project in `project`, in the order they were made.
    pub fn list_agents(&self, project: &str) -> Result<Vec<Agent>, SessionError> {
        let project = canonical_folder(project)?;
        self.with_agents(|store| store.list(&project))
    }

    /// The id of every agent of every project.
    pub fn agent_ids(&self) -> Result<Vec<String>, SessionError> {
        self.with_agents(|store| store.ids())
    }

    /// Changes an agent's name, backend, model and role. What it answers to is changed by `set_agent_orchestrator`.
    pub fn update_agent(&self, id: &str, name: &str, backend: &str, model: Option<&str>, role: &str) -> Result<Agent, SessionError> {
        self.update_agent_with_profile(id, name, backend, model, role, None)
    }

    /// As `update_agent`, with the gate profile for this agent's sessions.
    pub fn update_agent_with_profile(&self, id: &str, name: &str, backend: &str, model: Option<&str>, role: &str, profile: Option<&str>) -> Result<Agent, SessionError> {
        let changes = AgentChanges { name: name.to_string(), backend: backend.to_string(), model: model.map(str::to_string), role: role.to_string(), profile: profile.map(str::to_string) };
        self.with_agents(|store| store.update(id, &changes))
    }

    /// Makes `orchestrator` the one agent `id` answers to, or none. The store refuses a cycle, an agent that answers to itself and an agent of another project.
    pub fn set_agent_orchestrator(&self, id: &str, orchestrator: Option<&str>) -> Result<Agent, SessionError> {
        self.with_agents(|store| store.set_orchestrator(id, orchestrator))
    }

    /// Removes an agent. Refused while other agents answer to it. Its sessions stay in the log with its id.
    /// Equipment of a skill on this agent goes with it. The skill stays in the project.
    pub fn remove_agent(&self, id: &str) -> Result<(), SessionError> {
        self.with_agents(|store| store.remove(id))
    }

    /// The skills imported for the project in `project`, and which agent each is equipped on.
    pub fn list_skills(&self, project: &str) -> Result<SkillLibrary, SessionError> {
        let project = canonical_folder(project)?;
        self.with_agents(|store| store.list_skills(&project))
    }

    /// Replaces the skills of the project in `project`, and which agent each is equipped on.
    pub fn save_skills(&self, project: &str, skills: Vec<SkillDraft>, equipped: Vec<SkillLink>) -> Result<SkillLibrary, SessionError> {
        let project = canonical_folder(project)?;
        self.with_agents(move |store| store.save_skills(&project, &skills, &equipped))
    }

    /// The backends this app can start an agent on, by name: what the panel offers as a provider.
    pub fn agent_backends(&self) -> Vec<String> {
        self.backends.clone()
    }

    /// Whether that backend's CLI is signed in. `None` except for Grok, which is asked with `grok models`.
    /// A missing program or a failed probe is `Some(false)`. No token is read or stored.
    pub fn agent_signed_in(&self, backend: &str) -> Option<bool> {
        if backend != grok::BACKEND_NAME {
            return None;
        }
        let program = grok::launch::default_program();
        if !program.is_file() {
            return Some(false);
        }
        let mut environment = grok::launch::environment(std::env::vars_os());
        crate::profiles::overlay_backend("grok", &mut environment.kept);
        Some(match grok::launch::capture(&program, &["models"], &environment.kept, Duration::from_secs(20)) {
            Ok((code, text)) => grok::launch::signed_in_text(&text, code),
            Err(_) => false,
        })
    }

    /// Model ids the named backend offers. Grok asks `grok models` and falls back to the known list.
    /// Any other backend returns nothing, and the panel uses its own list.
    pub fn agent_models(&self, backend: &str) -> Vec<String> {
        if backend != grok::BACKEND_NAME {
            return Vec::new();
        }
        let program = grok::launch::default_program();
        if !program.is_file() {
            return grok::launch::fallback_models();
        }
        let mut environment = grok::launch::environment(std::env::vars_os());
        crate::profiles::overlay_backend("grok", &mut environment.kept);
        match grok::launch::capture(&program, &["models"], &environment.kept, Duration::from_secs(20)) {
            Ok((code, text)) if code == 0 => {
                let parsed = grok::launch::parse_models(&text);
                if parsed.is_empty() { grok::launch::fallback_models() } else { parsed }
            }
            _ => grok::launch::fallback_models(),
        }
    }

    fn with_agents<T>(&self, work: impl FnOnce(&mut AgentStore) -> Result<T, AgentError>) -> Result<T, SessionError> {
        let store = self.agents.as_ref().map_err(|why| why.clone())?;
        let mut store = store.lock().unwrap_or_else(|e| e.into_inner());
        work(&mut store).map_err(agent_refused)
    }

    fn thread_log(&self) -> Result<EventLog, SessionError> {
        EventLog::open(&self.session_log_path).map_err(thread_error)
    }

    pub fn create_thread(&self, cwd: &str, title: &str) -> Result<Thread, SessionError> {
        let cwd = canonical_folder(cwd)?;
        let id = format!("t{}", &self.new_session_id()[1..]);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        self.thread_log()?.create_thread(&id, title, Path::new(&cwd), now).map_err(thread_error)
    }

    pub fn list_threads(&self, cwd: &str) -> Result<Vec<Thread>, SessionError> {
        let cwd = canonical_folder(cwd)?;
        self.thread_log()?.list_threads(Path::new(&cwd), 200).map_err(thread_error)
    }

    pub fn delete_thread(&self, thread_id: &str, cwd: &str) -> Result<(), SessionError> {
        let cwd = canonical_folder(cwd)?;
        self.thread_log()?.delete_thread(thread_id, Path::new(&cwd)).map_err(thread_error)
    }

    pub fn thread_members(&self, thread_id: &str, cwd: &str, after_session_id: Option<&str>) -> Result<Vec<ThreadMember>, SessionError> {
        let cwd = canonical_folder(cwd)?;
        self.thread_log()?.thread_members(thread_id, Path::new(&cwd), after_session_id, 200).map_err(thread_error)
    }

    pub fn thread_events(&self, thread_id: &str, cwd: &str, after_id: u64, before_id: Option<u64>) -> Result<Vec<ThreadEvent>, SessionError> {
        let cwd = canonical_folder(cwd)?;
        let log = self.thread_log()?;
        match before_id {
            Some(id) => log.read_thread_before(thread_id, Path::new(&cwd), Some(id), 200),
            None if after_id == 0 => log.read_thread_before(thread_id, Path::new(&cwd), None, 200),
            None => log.read_thread(thread_id, Path::new(&cwd), after_id, 200),
        }.map_err(thread_error)
    }

    /// A legacy session joins only by an explicit owner action. The store checks its start folder and captures the
    /// event boundary atomically, leaving its earlier transcript in the individual session view.
    pub fn attach_thread_session(&self, thread_id: &str, cwd: &str, session_id: &str) -> Result<u64, SessionError> {
        let cwd = canonical_folder(cwd)?;
        self.thread_log()?.attach_session(thread_id, session_id, Path::new(&cwd)).map_err(thread_error)
    }

    /// Address one registered agent in this workspace. A new session is attached before the owner message is sent;
    /// existing busy sessions are reported as busy instead of silently starting another session for the same agent.
    pub fn send_thread_message(&self, thread_id: &str, cwd: &str, agent_id: &str, text: &str) -> Result<ThreadDispatch, SessionError> {
        if text.trim().is_empty() {
            return Err(SessionError::new("empty_message", "write a message before sending"));
        }
        let cwd = canonical_folder(cwd)?;
        let agent = self.with_agents(|store| store.get(agent_id))?.ok_or_else(|| SessionError::new("unknown_agent", "the selected agent no longer exists"))?;
        if agent.project != cwd {
            return Err(SessionError::new("wrong_workspace", "the selected agent belongs to another workspace"));
        }
        let _one_send = self.thread_sending.lock().unwrap_or_else(|e| e.into_inner());
        let log = self.thread_log()?;
        let mut members = HashSet::new();
        let mut after: Option<String> = None;
        loop {
            let page = log.thread_members(thread_id, Path::new(&cwd), after.as_deref(), 200).map_err(thread_error)?;
            for member in &page { members.insert(member.session_id.clone()); }
            if page.len() < 200 { break; }
            after = page.last().map(|member| member.session_id.clone());
        }
        let sessions = self.list()?;
        let in_workspace = |session_cwd: &str| session_cwd == cwd || session_room::same_project_folder(Path::new(session_cwd), Path::new(&cwd));
        let current = sessions.iter().rev().find(|s| s.agent_id.as_deref() == Some(agent_id) && in_workspace(&s.cwd) && members.contains(&s.session_id) && s.state != SessionState::Ended);
        let (session_id, created_session) = if let Some(session) = current {
            match session.state {
                SessionState::Idle => {},
                SessionState::Suspended => { self.resume(&session.session_id)?; },
                SessionState::Running => return Err(SessionError::new("agent_busy", "the agent is still working; wait for its reply or interrupt it in Individual sessions")),
                SessionState::WaitingApproval => return Err(SessionError::new("approval_waiting", "the agent is waiting for an approval in Individual sessions")),
                SessionState::Ended => unreachable!(),
            }
            (session.session_id.clone(), false)
        } else if let Some(existing) = sessions.iter().rev().find(|s| s.agent_id.as_deref() == Some(agent_id) && in_workspace(&s.cwd) && s.state != SessionState::Ended) {
            // A session started for this conversation and then refused is still this agent's session. Join it instead of starting another.
            self.thread_log()?.attach_session(thread_id, &existing.session_id, Path::new(&cwd)).map_err(|error| SessionError {
                code: "thread_attach_failed".into(), message: format!("session {} could not join the conversation: {error}", existing.session_id), session_id: Some(existing.session_id.clone())
            })?;
            (existing.session_id.clone(), false)
        } else {
            let started = self.start_agent(agent_id)?;
            if let Err(error) = self.thread_log()?.attach_session(thread_id, &started.session_id, Path::new(&cwd)) {
                let session_id = started.session_id.clone();
                let _ = self.end(&session_id);
                return Err(SessionError { code: "thread_attach_failed".into(), message: format!("session {session_id} started but could not join the conversation: {error}"), session_id: Some(session_id) });
            }
            (started.session_id, true)
        };
        self.send(&session_id, text).map_err(|error| SessionError {
            code: "thread_send_failed".into(), message: format!("the message was not confirmed for session {session_id}: {error}"), session_id: Some(session_id.clone())
        })?;
        Ok(ThreadDispatch { session_id, created_session })
    }

    pub fn send(&self, session_id: &str, text: &str) -> Result<Vec<Event>, SessionError> {
        self.events(Command::SendMessage { session_id: session_id.to_string(), from: OWNER.to_string(), text: text.to_string() })
    }

    pub fn interrupt(&self, session_id: &str) -> Result<Vec<Event>, SessionError> {
        self.events(Command::Interrupt { session_id: session_id.to_string() })
    }

    /// The owner's answer to the approval a session waits on: this one request, and nothing that outlives it.
    pub fn answer(&self, session_id: &str, request_id: &str, allow: bool) -> Result<Vec<Event>, SessionError> {
        self.events(Command::AnswerApproval { session_id: session_id.to_string(), request_id: request_id.to_string(), allow })
    }

    pub fn end(&self, session_id: &str) -> Result<Vec<Event>, SessionError> {
        self.events(Command::End { session_id: session_id.to_string() })
    }

    pub fn resume(&self, session_id: &str) -> Result<Vec<Event>, SessionError> {
        let summary = self.list()?.into_iter().find(|session| session.session_id == session_id)
            .ok_or_else(|| SessionError::new("unknown_session", format!("there is no session {session_id:?}")))?;
        let (profile, tool_rules) = match summary.agent_id {
            Some(agent_id) => {
                let agent = self.with_agents(|store| store.get(&agent_id))
                    .map_err(|error| SessionError::new(&error.code, format!("instructions of this agent could not be read: {error}")))?;
                match agent {
                    Some(a) => (a.profile, a.tool_rules),
                    None => (None, std::collections::BTreeMap::new()),
                }
            }
            None => (None, std::collections::BTreeMap::new()),
        };
        self.gate.bind_session_profile(session_id, profile.as_deref());
        if !tool_rules.is_empty() {
            self.gate.bind_session_tool_rules(session_id, &tool_rules);
        }
        self.events(Command::Resume { session_id: session_id.to_string() })
    }

    pub fn replay(&self, session_id: &str, after_seq: u64) -> Result<Vec<Event>, SessionError> {
        // the log counts in signed numbers: a number past them is no session's event, and is refused before it reaches the log
        if after_seq > i64::MAX as u64 {
            return Err(SessionError::new("bad_request", format!("{after_seq} is past the last event a session can have")));
        }
        self.events(Command::Replay { session_id: session_id.to_string(), after_seq })
    }

    /// Sessions whose log breaks the rules, with why: they are not listed and take no commands.
    pub fn damaged(&self) -> Vec<(String, String)> {
        self.supervisor.damaged()
    }

    /// Hands every event the supervisor appends from now on to `deliver`, in order, from a thread of its own. Dropping the
    /// returned `Forwarder` (or `stop`) ends the thread.
    pub fn forward_events(&self, deliver: impl Fn(Event) + Send + 'static) -> Forwarder {
        let events = self.supervisor.subscribe();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::Builder::new().name("supervisor-events".to_string()).spawn(move || loop {
            match events.recv_timeout(Duration::from_millis(100)) {
                Ok(event) => deliver(event),
                Err(RecvTimeoutError::Timeout) => {
                    if flag.load(Ordering::SeqCst) {
                        return;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return,
            }
        });
        Forwarder { stop, thread: thread.ok() }
    }

    /// Ends every session's process at once. The log keeps the sessions; the next start of the app finds them suspended.
    pub fn shutdown(&self) {
        // delivery first, so that it starts nothing while the sessions are ended; the server last, so that a call a session makes as it ends is answered
        if let Ok(h) = &self.handoffs {
            h.delivery.stop();
        }
        self.supervisor.shutdown();
        if let Ok(h) = &self.handoffs {
            h.server.lock().unwrap_or_else(|e| e.into_inner()).stop();
        }
    }

    /// Runs the check frozen at the start, then starts a reviewer when this session's agent answers to another.
    fn after_turn(&self, session_id: &str) -> Result<(), SessionError> {
        let plan = self.plans.lock().unwrap_or_else(|e| e.into_inner()).get(session_id).cloned();
        let Some(plan) = plan else { return Ok(()) };
        if !plan.edits {
            return Ok(());
        }
        let (check_exit, timed_out) = if let Some(command) = &plan.check {
            let result = session_room::run_check(Path::new(&plan.cwd), command, session_room::CHECK_TIMEOUT);
            if let Err(why) = self.supervisor.note_check(session_id, result.exit_code, result.timed_out) {
                log::warn!("the check result was not recorded: {why}");
            }
            (result.exit_code, result.timed_out)
        } else {
            (None, false)
        };
        self.start_review(&plan, check_exit, timed_out)
    }

    fn start_review(&self, plan: &SessionPlan, check_exit: Option<i32>, timed_out: bool) -> Result<(), SessionError> {
        let Some(agent_id) = &plan.agent_id else { return Ok(()) };
        let Ok(Some(agent)) = self.with_agents(|store| store.get(agent_id)) else { return Ok(()) };
        if agent.orchestrator_id.is_none() {
            return Ok(());
        }
        let Some(backend) = reviewer_backend(&plan.backend, &self.backends) else {
            log::warn!("no other provider is registered, so the edit was not reviewed");
            return Ok(());
        };
        let live = self.list()?.iter().filter(|session| session.state != SessionState::Ended).count();
        if live >= self.max_live {
            log::warn!("the review was not started: {live} sessions are already open");
            return Ok(());
        }
        let task = self.assignment_for(agent_id);
        let diff = review_diff(Path::new(&plan.cwd));
        let prompt = review_packet(task.as_deref(), &diff, check_exit, timed_out);
        let started = self.start_on(&plan.cwd, &backend, None, None, Some("reviewer".to_string()))?;
        self.events(Command::SendMessage { session_id: started.session_id, from: FROM.to_string(), text: prompt })?;
        Ok(())
    }

    fn assignment_for(&self, agent_id: &str) -> Option<String> {
        let handoffs = self.handoffs.as_ref().ok()?;
        let store = handoffs.store.lock().unwrap_or_else(|e| e.into_inner());
        store.open_for(agent_id).ok()?.into_iter().max_by_key(|handoff| handoff.created_ms).map(|handoff| handoff.task)
    }

    /// A name no other session of this app has had: the time of the start in nanoseconds, then a count. Only letters, digits and
    /// `-` (what the supervisor accepts as a name).
    fn new_session_id(&self) -> String {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        format!("s{nanos:x}-{}", self.next.fetch_add(1, Ordering::SeqCst))
    }
}

impl DeliveryHost for AppSupervisor {
    fn session_of(&self, agent: &str) -> Option<(String, SessionState)> {
        let sessions = self.list().ok()?;
        sessions.into_iter().rev().find(|s| s.agent_id.as_deref() == Some(agent) && s.state != SessionState::Ended).map(|s| (s.session_id, s.state))
    }

    fn agent_of(&self, session: &str) -> Option<String> {
        self.list().ok()?.into_iter().find(|s| s.session_id == session).and_then(|s| s.agent_id)
    }

    fn start(&self, agent: &str) -> Result<String, String> {
        self.start_agent(agent).map(|s| s.session_id).map_err(|e| e.to_string())
    }

    fn resume(&self, session: &str) -> Result<(), String> {
        AppSupervisor::resume(self, session).map(|_| ()).map_err(|e| e.to_string())
    }

    fn send(&self, session: &str, text: &str) -> Result<(), String> {
        self.events(Command::SendMessage { session_id: session.to_string(), from: FROM.to_string(), text: text.to_string() }).map(|_| ()).map_err(|e| e.to_string())
    }
}

/// The thread that hands events to the webview. It ends when this is dropped.
pub struct Forwarder {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Forwarder {
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        self.stop();
    }
}

fn finish_dispatch(started: StartedSession, backend: String, agent_id: Option<String>, sent: Result<Vec<Event>, SessionError>) -> Result<DispatchedCommand, SessionError> {
    let sent = sent.map_err(|error| SessionError {
        code: "dispatch_send_failed".to_string(),
        message: format!("session {} started, but the message was refused: {error}. Review this session before trying again", started.session_id),
        session_id: Some(started.session_id.clone()),
    })?;
    let mut events = started.events;
    events.extend(sent);
    Ok(DispatchedCommand { session_id: started.session_id, cwd: started.cwd, backend, agent_id, events })
}

#[cfg(test)]
mod dispatch_failure_tests {
    use super::{finish_dispatch, SessionError, StartedSession};

    #[test]
    fn a_send_failure_after_start_serializes_the_session_id_for_recovery() {
        let started = StartedSession { session_id: "session-1".into(), cwd: "project".into(), events: vec![] };
        let error = finish_dispatch(started, "claude".into(), None, Err(SessionError::new("wrong_state", "send refused"))).unwrap_err();
        assert_eq!(error.code, "dispatch_send_failed");
        assert_eq!(error.session_id.as_deref(), Some("session-1"));
        let json = serde_json::to_value(error).unwrap();
        assert_eq!(json["session_id"], "session-1");
    }
}

fn route_refused(error: RouteError) -> SessionError {
    match error {
        RouteError::EmptyCommand => SessionError::new("empty_command", "write a command before sending"),
        RouteError::NoProject => SessionError::new("bad_folder", "open a project folder before sending"),
        RouteError::NoBackends => SessionError::new("provider_unavailable", "no session backend is registered"),
        RouteError::AmbiguousBackends(available) => SessionError::new("provider_required", format!("choose a provider: {}", available.join(", "))),
        RouteError::BackendUnavailable { requested, available } => SessionError::new("provider_unavailable", format!("{requested:?} is unavailable (available: {})", available.join(", "))),
        RouteError::BackendConflict { selected, agent_backend } => SessionError::new("provider_conflict", format!("selected {selected:?}, but the agent uses {agent_backend:?}")),
        RouteError::AgentUnavailable(id) => SessionError::new("unknown_agent", format!("there is no agent {id:?} in this project")),
    }
}

fn agent_refused(e: AgentError) -> SessionError {
    let code = match &e {
        AgentError::NotFound(_) => "unknown_agent",
        AgentError::NameTaken(_) => "name_taken",
        AgentError::Invalid(_) => "bad_request",
        AgentError::Orchestrator(_) => "orchestrator_refused",
        AgentError::Io(_) | AgentError::Sql(_) | AgentError::UnsupportedLayout { .. } | AgentError::NotAnAgentsFile(_) => "agents_unavailable",
    };
    SessionError::new(code, e.to_string())
}

fn refused(code: RejectCode, message: String) -> SessionError {
    let code = serde_json::to_value(code).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| "rejected".to_string());
    SessionError { code, message, session_id: None }
}

fn thread_error(error: LogError) -> SessionError {
    let code = match &error {
        LogError::ThreadNotFound(_) => "unknown_thread",
        LogError::WorkspaceMismatch => "wrong_workspace",
        LogError::AlreadyAttached(_) => "already_attached",
        LogError::InvalidThread(_) => "bad_thread",
        _ => "thread_unavailable",
    };
    SessionError::new(code, error.to_string())
}

/// The folder as the file system names it: it must exist and be a folder; `.` and `..` are resolved, the case is the real one,
/// and the `\\?\` prefix Windows adds to a resolved path is taken off.
pub fn canonical_folder(folder: &str) -> Result<String, SessionError> {
    if folder.trim().is_empty() {
        return Err(SessionError::new("bad_folder", "a session needs a folder to run in"));
    }
    let resolved = std::fs::canonicalize(folder).map_err(|e| SessionError::new("bad_folder", format!("the folder {folder:?} cannot be used: {e}")))?;
    if !resolved.is_dir() {
        return Err(SessionError::new("bad_folder", format!("{folder:?} is not a folder")));
    }
    let shown = strip_verbatim(&resolved);
    shown.to_str().map(str::to_string).ok_or_else(|| SessionError::new("bad_folder", "the folder's name is not text"))
}

/// `\\?\C:\work` is `C:\work`; `\\?\UNC\host\share` is `\\host\share`. Anything else is left alone.
fn strip_verbatim(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        let drive = rest.as_bytes();
        if drive.len() >= 3 && drive[0].is_ascii_alphabetic() && drive[1] == b':' && drive[2] == b'\\' {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::strip_verbatim;
    use std::path::Path;

    #[test]
    fn the_prefix_windows_adds_to_a_resolved_path_is_taken_off_and_nothing_else_is() {
        assert_eq!(strip_verbatim(Path::new(r"\\?\C:\work\app")), Path::new(r"C:\work\app"));
        assert_eq!(strip_verbatim(Path::new(r"\\?\UNC\host\share\app")), Path::new(r"\\host\share\app"));
        assert_eq!(strip_verbatim(Path::new(r"\\?\Volume{1234}\app")), Path::new(r"\\?\Volume{1234}\app"));
        assert_eq!(strip_verbatim(Path::new("/home/me/app")), Path::new("/home/me/app"));
        assert_eq!(strip_verbatim(Path::new(r"C:\work\app")), Path::new(r"C:\work\app"));
    }
}
