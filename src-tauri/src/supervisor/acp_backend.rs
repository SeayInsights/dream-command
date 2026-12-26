//! The backend for a CLI that speaks ACP JSON-RPC 2.0 over stdio (ADR 0009): one long-lived process per session.
//! Antigravity (ADR 0028) and Grok (ADR 0027) are both this, each with its own `Provider` and `ProviderOptions`.
//!
//! Built on the same thread model as the Claude and Codex backends:
//! - one thread owns stdin (`<process>-stdin`), one reads stdout (`<process>-stdout`), one keeps the masked tail of stderr
//!   (`<process>-stderr`), and one (`<process>-events`) translates incoming messages into `BackendEvent`s.
//! - the process is adopted into a `ProcessTree` (Windows job object / Unix process group), so `stop`, drop, and app death
//!   end it and its worker processes.
//! - the process receives the allow-listed environment its provider's launch gives, never the app's own.
//! - handshake runs `initialize`, then `session/load` (discarding replayed `session/update` notifications) or `session/new`,
//!   and the provider's model call when a model was named.
//! - the supervisor's log holds one approval request at a time; additional concurrent requests queue here until the
//!   announced one is answered or the turn ends.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::acp::{self, classify, id_key, Message, PermissionInfo};
use super::backend::{BackendEvent, BackendFactory, BackendSink, GateLimit, SessionBackend, StartSpec, ToolAccess, ToolAccessProvider};
use super::claude::batch::TextBatcher;
use super::claude::stream::{clip, clip_end, drop_partial_start, plain, Frame, LineFramer, MAX_LINE_BYTES};
use super::claude::InstructionsOf;
use crate::process_tree::ProcessTree;

const CONTROL_WAIT: Duration = Duration::from_secs(5);
const EXIT_GRACE: Duration = Duration::from_secs(5);
const STDERR_TAIL: usize = 3500;
const STDERR_HELD: usize = STDERR_TAIL + 512;

/// What is fixed for one provider: its names and its own forms of the ACP messages.
pub struct Provider {
    /// The name a session or agent gives to ask for this backend.
    pub backend_name: &'static str,
    /// The name the owner reads in messages.
    pub title: &'static str,
    /// The short name of the process: the prefix of its thread names and of its approval request ids.
    pub process: &'static str,
    /// What to do when the program was not found.
    pub install: &'static str,
    pub mcp_servers: fn(&ToolAccess) -> Result<Vec<Value>, String>,
    /// `(rpc id, cwd, MCP servers, instructions)`.
    pub session_new: fn(u64, &str, &[Value], Option<&str>) -> String,
    /// `(rpc id, ACP session id, cwd, MCP servers, instructions)`.
    pub session_load: fn(u64, &str, &str, &[Value], Option<&str>) -> String,
    /// The method `set_model` calls, for the message when it is refused.
    pub set_model_method: &'static str,
    /// `(rpc id, ACP session id, model)`.
    pub set_model: fn(u64, &str, &str) -> String,
    pub parse_permission: fn(&Value) -> PermissionInfo,
}

/// The process a start runs.
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<String>,
    /// The whole environment of the process.
    pub env: Vec<(OsString, OsString)>,
}

/// The options of one provider, and the parts of a start that depend on them.
pub trait ProviderOptions: Send + Sync {
    const PROVIDER: &'static Provider;

    fn gate_limits(&self) -> Vec<GateLimit>;
    /// Why these options cannot start a session, if they cannot.
    fn refused(&self) -> Option<String> {
        None
    }
    /// True when every permission request is answered with its reject option and nothing is put to the owner.
    fn refuses_approvals(&self) -> bool;
    fn default_model(&self) -> Option<&str>;
    fn handshake_timeout(&self) -> Duration;
    /// The ACP session id recorded for a session. `None` when there is none, or when no record is kept.
    fn recorded_session(&self, session_id: &str) -> Result<Option<String>, String>;
    /// Does nothing when no record is kept.
    fn record_session(&self, session_id: &str, acp_session_id: &str) -> Result<(), String>;
    /// Runs just before the process is spawned. An error stops the start.
    fn launch(&self, spec: &StartSpec) -> Result<Launch, String>;
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct AcpFactory<O> {
    options: O,
    instructions: Option<InstructionsOf>,
    tools: Option<Arc<dyn ToolAccessProvider>>,
}

impl<O: ProviderOptions> AcpFactory<O> {
    pub fn new(options: O) -> Self {
        AcpFactory { options, instructions: None, tools: None }
    }

    pub fn with_instructions(mut self, of: InstructionsOf) -> Self {
        self.instructions = Some(of);
        self
    }

    pub fn with_tool_access(mut self, provider: Arc<dyn ToolAccessProvider>) -> Self {
        self.tools = Some(provider);
        self
    }

    fn handshake(&self, hello: &mut Handshake, spec: &StartSpec, known_session: Option<String>, mcp_servers: &[Value], instructions: Option<&str>) -> Result<String, String> {
        let provider = O::PROVIDER;
        hello.call("initialize", false, acp::initialize)?;
        let acp_session_id = match known_session {
            // Discard replayed `session/update` notifications emitted by `session/load` so history is not re-logged.
            Some(existing) => match hello.call("session/load", true, |id| (provider.session_load)(id, &existing, &spec.cwd, mcp_servers, instructions)) {
                Ok(_) => existing,
                Err(e) if spec.had_messages => {
                    return Err(format!("the {} server could not continue the conversation of session {:?}: {e}", provider.title, spec.session_id));
                }
                // Nothing was said yet in this session; create a fresh ACP session instead.
                Err(_) => self.new_session(hello, spec, mcp_servers, instructions)?,
            },
            None => self.new_session(hello, spec, mcp_servers, instructions)?,
        };
        if let Some(model) = spec.model.as_deref().or(self.options.default_model()) {
            hello.call(provider.set_model_method, false, |id| (provider.set_model)(id, &acp_session_id, model))?;
        }
        Ok(acp_session_id)
    }

    fn new_session(&self, hello: &mut Handshake, spec: &StartSpec, mcp_servers: &[Value], instructions: Option<&str>) -> Result<String, String> {
        let started = hello.call("session/new", false, |id| (O::PROVIDER.session_new)(id, &spec.cwd, mcp_servers, instructions))?;
        let id = started.get("sessionId").and_then(Value::as_str).ok_or("`session/new` answered without a sessionId")?.to_string();
        self.options.record_session(&spec.session_id, &id)?;
        Ok(id)
    }
}

impl<O: ProviderOptions> BackendFactory for AcpFactory<O> {
    fn gate_limits(&self) -> Vec<GateLimit> {
        self.options.gate_limits()
    }

    fn start(&self, spec: &StartSpec, sink: BackendSink) -> Result<Arc<dyn SessionBackend>, String> {
        let provider = O::PROVIDER;
        if spec.backend != provider.backend_name {
            return Err(format!("this factory starts the {:?} backend, not {:?}", provider.backend_name, spec.backend));
        }
        if let Some(why) = self.options.refused() {
            return Err(why);
        }
        if !Path::new(&spec.cwd).is_dir() {
            return Err(format!("the folder {:?} does not exist", spec.cwd));
        }

        // An agent that cannot be told what its owner wrote is not started without those instructions.
        let instructions = match (spec.agent_id.as_deref(), self.instructions.as_ref()) {
            (Some(id), Some(of)) => of(id).map_err(|why| format!("the instructions of this agent could not be read ({why}), so it was not started without them"))?,
            (Some(_), None) => return Err("this factory has no way to read the instructions of an agent, so the agent was not started without them".to_string()),
            (None, _) => None,
        };

        // Read the session record before spawning so an unreadable record stops resume immediately.
        let known_session = if spec.resume { self.options.recorded_session(&spec.session_id)? } else { None };
        if spec.resume && known_session.is_none() && spec.had_messages {
            return Err(format!(
                "this host has no record of the {} session of {:?}, so its conversation cannot be continued: end this session and start another",
                provider.title, spec.session_id
            ));
        }

        let access = if spec.agent_id.is_some() { self.tools.as_ref().and_then(|p| p.access_for(spec)) } else { None };
        // Fail closed when strict MCP mode is enabled: neither CLI has a per-session way to leave out a user's own MCP servers.
        if let Some(a) = access.as_ref().filter(|a| a.strict_mcp) {
            (a.release)();
            return Err(format!("strict MCP mode is not yet supported for {} sessions: turn strict mode off for this agent or use the Claude backend", provider.title));
        }
        let mcp_servers = match access.as_ref().map(provider.mcp_servers).transpose() {
            Ok(list) => list.unwrap_or_default(),
            Err(e) => {
                if let Some(a) = &access {
                    (a.release)();
                }
                return Err(e);
            }
        };
        let release = access.map(|a| a.release);

        let (proc, stdin, stdout, stderr) = match self.options.launch(spec).and_then(|launch| spawn(provider, &launch, &spec.cwd)) {
            Ok(spawned) => spawned,
            Err(e) => {
                if let Some(release) = &release {
                    release();
                }
                return Err(e);
            }
        };

        let (writes, jobs) = mpsc::channel::<WriteJob>();
        let (to_pump, from_reader) = mpsc::channel::<Msg>();
        let shared = Arc::new(Shared {
            provider,
            stopping: AtomicBool::new(false),
            proc: Mutex::new(Some(proc)),
            writer: Mutex::new(Some(writes)),
            state: Mutex::new(State::default()),
            next_id: AtomicU64::new(1),
            to_pump: Mutex::new(to_pump.clone()),
            release: Mutex::new(release),
            refuses_approvals: self.options.refuses_approvals(),
        });
        let tail = Arc::new(Mutex::new(Vec::<u8>::new()));
        let tail_done = Arc::new(AtomicBool::new(false));
        let threads = (|| {
            spawn_thread(provider, "stdin", move || write_loop(stdin, jobs))?;
            spawn_thread(provider, "stdout", move || read_loop(stdout, to_pump))?;
            let (stderr_tail, stderr_done) = (tail.clone(), tail_done.clone());
            spawn_thread(provider, "stderr", move || keep_tail(stderr, stderr_tail, stderr_done))
        })();
        let backend = AcpBackend { shared: shared.clone() };
        if let Err(e) = threads {
            backend.stop();
            reap(&shared);
            return Err(e);
        }

        let mut hello = Handshake {
            shared: shared.clone(),
            from_reader,
            framer: LineFramer::new(),
            held: Vec::new(),
            limit: self.options.handshake_timeout(),
            tail: tail.clone(),
        };
        let acp_session_id = match self.handshake(&mut hello, spec, known_session, &mcp_servers, instructions.as_deref()) {
            Ok(id) => id,
            Err(e) => {
                backend.stop();
                reap(&shared);
                return Err(e);
            }
        };
        lock(&shared.state).session_id = Some(acp_session_id);
        let Handshake { from_reader, framer, held, .. } = hello;
        let for_reap = shared.clone();
        let started = spawn_thread(provider, "events", move || pump(from_reader, framer, held, shared, sink, tail, tail_done));
        if let Err(e) = started {
            backend.stop();
            reap(&for_reap);
            return Err(e);
        }
        Ok(Arc::new(backend))
    }
}

/// Logs the names, never the values, of the variables a launch did not pass on.
pub fn log_left_out(provider: &Provider, removed: &[String]) {
    if !removed.is_empty() {
        log::debug!("the {} backend leaves out {} variables of the app's environment: {}", provider.title, removed.len(), removed.join(", "));
    }
}

fn spawn(provider: &Provider, launch: &Launch, cwd: &str) -> Result<(Proc, ChildStdin, ChildStdout, ChildStderr), String> {
    let mut command = Command::new(&launch.program);
    command.args(&launch.args).current_dir(cwd).env_clear();
    command.envs(launch.env.iter().map(|(k, v)| (k, v)));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW
        command.creation_flags(0x0800_0000);
    }
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    ProcessTree::prepare(&mut command);

    let mut child = command.spawn().map_err(|e| {
        let program = launch.program.display().to_string();
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("could not start {program:?}: it was not found. {}", provider.install)
        } else {
            format!("could not start {program:?}: {e}")
        }
    })?;
    let tree = ProcessTree::adopt(&child);
    let missing = match (child.stdin.take(), child.stdout.take(), child.stderr.take()) {
        (Some(stdin), Some(stdout), Some(stderr)) => return Ok((Proc { tree, child }, stdin, stdout, stderr)),
        (None, _, _) => "the process has no input",
        (_, None, _) => "the process has no output",
        (_, _, None) => "the process has no error output",
    };
    tree.kill();
    Err(missing.to_string())
}

struct Handshake {
    shared: Arc<Shared>,
    from_reader: mpsc::Receiver<Msg>,
    framer: LineFramer,
    held: Vec<Message>,
    limit: Duration,
    tail: Arc<Mutex<Vec<u8>>>,
}

impl Handshake {
    fn said(&self) -> String {
        let said = String::from_utf8_lossy(&lock(&self.tail)).to_string();
        clip_end(&plain(said.trim()), 500)
    }

    fn explain(&self, why: String) -> String {
        let deadline = Instant::now() + Duration::from_millis(500);
        while lock(&self.tail).is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        std::thread::sleep(Duration::from_millis(50));
        let said = self.said();
        if said.is_empty() {
            why
        } else {
            format!("{why}; the process said: {said}")
        }
    }

    fn call(&mut self, method: &str, drop_session_updates: bool, make: impl FnOnce(u64) -> String) -> Result<Value, String> {
        let title = self.shared.provider.title;
        let id = self.shared.next_id.fetch_add(1, Ordering::SeqCst);
        self.shared.write(make(id), Some(CONTROL_WAIT)).map_err(|e| self.explain(e))?;
        let deadline = Instant::now() + self.limit;
        loop {
            let msg = match self.from_reader.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(msg) => msg,
                Err(RecvTimeoutError::Timeout) => return Err(format!("the {title} server did not answer `{method}` within {} seconds", self.limit.as_secs_f64())),
                Err(RecvTimeoutError::Disconnected) => Msg::Closed,
            };
            match msg {
                Msg::Out(bytes) => {
                    for frame in self.framer.push(&bytes) {
                        match frame {
                            Frame::TooLong { bytes } => return Err(format!("the {title} server printed a line of {bytes} bytes, over the {MAX_LINE_BYTES} a session accepts")),
                            Frame::Line(line) => match classify(&line) {
                                Message::Response { id: got, result } if got == Value::from(id) => return Ok(result),
                                Message::Error { id: got, message, .. } if got == Value::from(id) => {
                                    return Err(format!("the {title} server refused `{method}`: {}", clip(&plain(&message), 500)));
                                }
                                Message::Notification { method: ref m, .. } if drop_session_updates && m == "session/update" => {}
                                other => self.held.push(other),
                            },
                        }
                    }
                }
                Msg::Closed => {
                    std::thread::sleep(Duration::from_millis(100));
                    let said = self.said();
                    return Err(if said.is_empty() {
                        format!("the {title} process ended before it answered `{method}`")
                    } else {
                        format!("the {title} process ended before it answered `{method}`: {said}")
                    });
                }
                Msg::Promote => {}
            }
        }
    }
}

fn spawn_thread(provider: &Provider, role: &str, body: impl FnOnce() + Send + 'static) -> Result<(), String> {
    std::thread::Builder::new().name(format!("{}-{role}", provider.process)).spawn(body).map(|_| ()).map_err(|e| format!("could not start a thread for the backend: {e}"))
}

fn describe_exit(status: &ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit code {code}"),
        None => "ended by a signal".to_string(),
    }
}

// ---- the running backend ------------------------------------------------------------------------------------------

struct WriteJob {
    line: String,
    done: Option<Sender<Result<(), String>>>,
}

struct Proc {
    tree: ProcessTree,
    child: Child,
}

struct Pending {
    rpc_id: Value,
    info: PermissionInfo,
}

#[derive(Default)]
struct State {
    session_id: Option<String>,
    active_prompt: Option<u64>,
    pending: HashMap<String, Pending>,
    announced: Option<String>,
    queued: VecDeque<(String, String, Option<String>)>,
}

impl State {
    fn clear_turn(&mut self) {
        self.active_prompt = None;
        self.pending.clear();
        self.announced = None;
        self.queued.clear();
    }
}

struct Shared {
    provider: &'static Provider,
    stopping: AtomicBool,
    proc: Mutex<Option<Proc>>,
    writer: Mutex<Option<Sender<WriteJob>>>,
    state: Mutex<State>,
    next_id: AtomicU64,
    to_pump: Mutex<Sender<Msg>>,
    release: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    refuses_approvals: bool,
}

impl Shared {
    fn no_session_id(&self) -> String {
        format!("the session has no {} session id", self.provider.title)
    }

    fn kill(&self) {
        if let Some(p) = lock(&self.proc).as_mut() {
            p.tree.kill();
            let _ = p.child.kill();
        }
    }

    fn write(&self, line: String, wait: Option<Duration>) -> Result<(), String> {
        let ended = || "the session's process has ended".to_string();
        let writer = lock(&self.writer).clone().ok_or_else(ended)?;
        let (done, written) = mpsc::channel();
        writer.send(WriteJob { line, done: Some(done) }).map_err(|_| ended())?;
        match wait {
            None => written.recv().map_err(|_| ended())?,
            Some(limit) => match written.recv_timeout(limit) {
                Ok(result) => result,
                Err(RecvTimeoutError::Timeout) => Err("the process is not taking its input: end the session".to_string()),
                Err(RecvTimeoutError::Disconnected) => Err(ended()),
            },
        }
    }

    fn write_later(&self, line: String) {
        if let Some(writer) = lock(&self.writer).as_ref() {
            let _ = writer.send(WriteJob { line, done: None });
        }
    }
}

pub struct AcpBackend {
    shared: Arc<Shared>,
}

impl SessionBackend for AcpBackend {
    fn send(&self, text: &str) -> Result<(), String> {
        let (id, session_id) = {
            let mut state = lock(&self.shared.state);
            let session_id = state.session_id.clone().ok_or_else(|| self.shared.no_session_id())?;
            if state.active_prompt.is_some() {
                return Err("a turn is already running".to_string());
            }
            let id = self.shared.next_id.fetch_add(1, Ordering::SeqCst);
            state.active_prompt = Some(id);
            (id, session_id)
        };
        let written = self.shared.write(acp::session_prompt(id, &session_id, text), None);
        if written.is_err() {
            let mut state = lock(&self.shared.state);
            if state.active_prompt == Some(id) {
                state.active_prompt = None;
            }
        }
        written
    }

    fn answer_approval(&self, request_id: &str, allow: bool) -> Result<(), String> {
        let pending = {
            let mut state = lock(&self.shared.state);
            if state.announced.as_deref() != Some(request_id) {
                return Err(if state.pending.contains_key(request_id) {
                    format!("request {request_id:?} has not been put to the owner yet")
                } else {
                    format!("no request {request_id:?} is waiting: it was answered already, withdrawn, or the turn ended")
                });
            }
            state.announced = None;
            state.pending.remove(request_id).ok_or_else(|| format!("no request {request_id:?} is waiting"))?
        };
        let option = if allow { &pending.info.allow_option } else { &pending.info.deny_option };
        self.shared.write(acp::permission_answer(&pending.rpc_id, option), Some(CONTROL_WAIT))?;
        let _ = lock(&self.shared.to_pump).send(Msg::Promote);
        Ok(())
    }

    fn interrupt(&self) -> Result<(), String> {
        if self.shared.stopping.load(Ordering::SeqCst) {
            return Err("the session's process has ended".to_string());
        }
        let session_id = lock(&self.shared.state).session_id.clone().ok_or_else(|| self.shared.no_session_id())?;
        self.shared.write(acp::session_cancel(&session_id), Some(CONTROL_WAIT))
    }

    fn stop(&self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        self.shared.kill();
        lock(&self.shared.writer).take();
        if let Some(release) = lock(&self.shared.release).take() {
            release();
        }
    }
}

impl Drop for AcpBackend {
    fn drop(&mut self) {
        self.stop();
    }
}

// ---- background threads -------------------------------------------------------------------------------------------

fn write_loop(mut stdin: ChildStdin, jobs: mpsc::Receiver<WriteJob>) {
    let mut broken: Option<String> = None;
    while let Ok(job) = jobs.recv() {
        let result = match &broken {
            Some(why) => Err(why.clone()),
            None => {
                let mut bytes = job.line.into_bytes();
                bytes.push(b'\n');
                match stdin.write_all(&bytes).and_then(|_| stdin.flush()) {
                    Ok(()) => Ok(()),
                    Err(e) => {
                        let why = format!("the process did not take its input: {e}");
                        broken = Some(why.clone());
                        Err(why)
                    }
                }
            }
        };
        if let Some(done) = job.done {
            let _ = done.send(result);
        }
    }
}

enum Msg {
    Out(Vec<u8>),
    Closed,
    Promote,
}

fn read_loop(mut stdout: ChildStdout, to_pump: Sender<Msg>) {
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        match stdout.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if to_pump.send(Msg::Out(chunk[..n].to_vec())).is_err() {
                    return;
                }
            }
        }
    }
    let _ = to_pump.send(Msg::Closed);
}

fn keep_tail(mut stderr: ChildStderr, tail: Arc<Mutex<Vec<u8>>>, done: Arc<AtomicBool>) {
    let mut chunk = [0u8; 4096];
    while let Ok(n) = stderr.read(&mut chunk) {
        if n == 0 {
            break;
        }
        let mut tail = lock(&tail);
        tail.extend_from_slice(&chunk[..n]);
        if tail.len() > STDERR_HELD {
            let cut = tail.len() - STDERR_HELD;
            tail.drain(..cut);
        }
    }
    done.store(true, Ordering::SeqCst);
}

struct Pump {
    shared: Arc<Shared>,
    sink: BackendSink,
    batcher: TextBatcher,
    reported: bool,
}

impl Pump {
    fn say(&self, event: BackendEvent) {
        if !self.shared.stopping.load(Ordering::SeqCst) {
            (self.sink)(event);
        }
    }

    fn flush_text(&mut self) {
        if let Some(text) = self.batcher.take(Instant::now()) {
            self.say(BackendEvent::Text(text));
        }
    }

    fn fail(&mut self, reason: String) {
        self.flush_text();
        self.reported = true;
        self.say(BackendEvent::Failed(reason));
        self.shared.stopping.store(true, Ordering::SeqCst);
        self.shared.kill();
    }

    fn frame(&mut self, frame: Frame) {
        match frame {
            Frame::TooLong { bytes } => self.fail(format!("the {} server printed a line of {bytes} bytes, over the {MAX_LINE_BYTES} a session accepts", self.shared.provider.title)),
            Frame::Line(line) => self.message(classify(&line)),
        }
    }

    fn promote(&mut self) {
        let next = {
            let mut state = lock(&self.shared.state);
            if state.announced.is_some() {
                None
            } else {
                state.queued.pop_front().inspect(|(id, _, _)| approvals_mark(&mut state.announced, id))
            }
        };
        if let Some((request_id, tool, detail)) = next {
            self.flush_text();
            self.say(BackendEvent::ApprovalRequested { request_id, tool, detail });
        }
    }

    fn message(&mut self, message: Message) {
        match message {
            Message::Notification { method, params } => self.notification(&method, &params),
            Message::Request { id, method, params } => self.request(id, &method, &params),
            Message::Response { id, result } => self.response(&id, &result),
            Message::Error { id, code, message } => self.error(&id, code, &message),
            Message::Unreadable { why } => log::debug!("the {} backend ignored a line: {why}", self.shared.provider.title),
        }
    }

    fn notification(&mut self, method: &str, params: &Value) {
        if method == "session/update" {
            if let Some(text) = acp::text_of_update(params) {
                if let Some(text) = self.batcher.push(text, Instant::now()) {
                    self.say(BackendEvent::Text(text));
                }
            }
        }
    }

    fn request(&mut self, rpc_id: Value, method: &str, params: &Value) {
        if method != "session/request_permission" {
            self.shared.write_later(acp::error(&rpc_id, acp::METHOD_NOT_FOUND, &format!("this host does not handle {method}")));
            return;
        }
        let info = (self.shared.provider.parse_permission)(params);
        if self.shared.refuses_approvals {
            self.shared.write_later(acp::permission_answer(&rpc_id, &info.deny_option));
            return;
        }
        let key = format!("{}-{}", self.shared.provider.process, id_key(&rpc_id));
        let tool = info.tool.clone();
        let detail = info.detail.clone();
        let announce = {
            let mut state = lock(&self.shared.state);
            state.pending.insert(key.clone(), Pending { rpc_id, info });
            if state.announced.is_none() {
                state.announced = Some(key.clone());
                true
            } else {
                state.queued.push_back((key.clone(), tool.clone(), detail.clone()));
                false
            }
        };
        if announce {
            self.flush_text();
            self.say(BackendEvent::ApprovalRequested { request_id: key, tool, detail });
        }
    }

    /// Clears the turn that request `id` started and withdraws its open permission requests. False when `id` is not the running turn.
    fn close_turn(&mut self, id: &Value) -> bool {
        let is_active = {
            let state = lock(&self.shared.state);
            state.active_prompt.is_some_and(|p| *id == Value::from(p))
        };
        if !is_active {
            return false;
        }
        self.flush_text();
        let pending_to_cancel: Vec<Value> = {
            let mut state = lock(&self.shared.state);
            let pending = state.pending.drain().map(|(_, p)| p.rpc_id).collect();
            state.clear_turn();
            pending
        };
        for rpc_id in pending_to_cancel {
            self.shared.write_later(acp::permission_cancelled(&rpc_id));
        }
        true
    }

    fn response(&mut self, id: &Value, result: &Value) {
        if !self.close_turn(id) {
            return;
        }
        if let Some(usage) = super::usage::usage_of(result) {
            self.say(BackendEvent::UsageReported(usage));
        }
        let (ok, reason) = acp::turn_end(result);
        self.say(BackendEvent::TurnEnded { ok, reason });
    }

    fn error(&mut self, id: &Value, code: i64, message: &str) {
        if !self.close_turn(id) {
            return;
        }
        self.say(BackendEvent::TurnEnded {
            ok: false,
            reason: Some(format!("the {} server failed the turn ({code}): {}", self.shared.provider.title, clip(&plain(message), 500))),
        });
    }
}

fn approvals_mark(slot: &mut Option<String>, id: &str) {
    *slot = Some(id.to_string());
}

fn pump(from_reader: mpsc::Receiver<Msg>, mut framer: LineFramer, held: Vec<Message>, shared: Arc<Shared>, sink: BackendSink, tail: Arc<Mutex<Vec<u8>>>, tail_done: Arc<AtomicBool>) {
    let mut pump = Pump { shared: shared.clone(), sink, batcher: TextBatcher::new(), reported: false };
    for message in held {
        pump.message(message);
    }
    loop {
        let msg = match pump.batcher.deadline() {
            Some(deadline) => match from_reader.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(msg) => msg,
                Err(RecvTimeoutError::Timeout) => {
                    if let Some(text) = pump.batcher.due(Instant::now()) {
                        pump.say(BackendEvent::Text(text));
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => Msg::Closed,
            },
            None => from_reader.recv().unwrap_or(Msg::Closed),
        };
        match msg {
            Msg::Out(bytes) => {
                for frame in framer.push(&bytes) {
                    pump.frame(frame);
                }
            }
            Msg::Promote => pump.promote(),
            Msg::Closed => {
                for frame in framer.finish() {
                    pump.frame(frame);
                }
                pump.flush_text();
                let status = reap(&shared);
                if !pump.reported && !shared.stopping.load(Ordering::SeqCst) {
                    let wait_until = Instant::now() + Duration::from_millis(200);
                    while !tail_done.load(Ordering::SeqCst) && Instant::now() < wait_until {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let raw = lock(&tail).clone();
                    let masked = plain(String::from_utf8_lossy(&raw).trim());
                    let masked = if raw.len() >= STDERR_HELD { drop_partial_start(&masked) } else { masked.as_str() };
                    let said = if masked.len() > STDERR_TAIL { drop_partial_start(&clip_end(masked, STDERR_TAIL)).to_string() } else { masked.to_string() };
                    let how = status.as_ref().map(describe_exit).unwrap_or_else(|| "its end could not be read".to_string());
                    let process = shared.provider.process;
                    let reason = if said.is_empty() {
                        format!("{process} ended without being asked ({how})")
                    } else {
                        format!("{process} ended without being asked ({how}): {said}")
                    };
                    pump.fail(reason);
                }
                return;
            }
        }
    }
}

fn reap(shared: &Shared) -> Option<ExitStatus> {
    let deadline = Instant::now() + EXIT_GRACE;
    loop {
        {
            let mut slot = lock(&shared.proc);
            let p = slot.as_mut()?;
            match p.child.try_wait() {
                Ok(Some(status)) => {
                    slot.take();
                    return Some(status);
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        p.tree.kill();
                        let _ = p.child.kill();
                    }
                }
                Err(_) => {
                    slot.take();
                    return None;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
