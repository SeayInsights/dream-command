// Hand-offs in the app as it ships (ADR 0022): the real supervisor, agents store, hand-off store, loopback server and delivery,
// over the stand-in `claude`. A session that is an agent is started with the tools and a token of its own; the call a session
// makes reaches the server with that token; and what the call commits is delivered to the agent it is for as a fixed sentence.

mod support;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use dream_command_lib::agents::Agent;
use dream_command_lib::commands::connections::ConnectionsState;
use dream_command_lib::connections::KeychainProvider;
use dream_command_lib::app_supervisor::AppSupervisor;
use dream_command_lib::gate::Gate;
use dream_command_lib::handoffs::{Handoff, Status};
use dream_command_lib::supervisor::claude::{Approvals, ClaudeOptions};
use serde_json::{json, Value};
use support::{fake_claude, wait_until, words, Dir};

const LIMIT: Duration = Duration::from_secs(30);
const TOKEN_ENV: &str = "DREAM_COMMAND_HANDOFF_TOKEN";

struct App {
    app: Arc<AppSupervisor>,
    work: std::path::PathBuf,
    _dir: Dir,
    boss: Agent,
    writer: Agent,
}

fn open(dir: &Dir, gate: Arc<Gate>) -> Arc<AppSupervisor> {
    let options = ClaudeOptions { program: fake_claude(), approvals: Approvals::Refuse, ..ClaudeOptions::default() };
    Arc::new(AppSupervisor::open(dir.path(), options, gate).unwrap())
}

/// A gate whose profile allows connection tools, so that what asks about one is the first-use hold (ADR 0023 decision 11).
fn gate_that_allows_connections(dir: &Dir) -> Arc<Gate> {
    use dream_command_lib::gate::policy::{Capability, Decision, ProfileName, ProfileSpec};
    use dream_command_lib::gate::store::{rules_path, save, Rules};
    let custom = ProfileSpec { capabilities: [(Capability::Connections, Decision::Allow)].into_iter().collect(), unknown_tools: Decision::Deny };
    save(&rules_path(dir.path()), &Rules { profile: ProfileName::Custom, custom, ..Rules::default() }).unwrap();
    Arc::new(Gate::new(dir.path()))
}

/// What the CLI's hook does before a call to `stand-in__echo`: asks the gate, and when the gate leaves it to the owner, the owner allows.
fn gate_lets_through(gate: &Gate, folder: &str, session: &str, id: &str) {
    use dream_command_lib::supervisor::approval::{ApprovalGate, ApprovalRequest, GateOutcome};
    let request = ApprovalRequest::named(session, folder, id, "mcp__dream-command__stand-in__echo");
    match gate.on_request(&request) {
        GateOutcome::Answer { allow, by, .. } => assert!(allow, "the gate refused: {by}"),
        GateOutcome::AskOwner => gate.record_owner_answer(&request, true).unwrap(),
    }
}

fn app() -> App {
    let a = unattached(Dir::new());
    a.app.attach_delivery();
    a
}

/// An app whose delivery was not attached by the test: the way it is attached is the app's own (`SessionsState::install`).
fn unattached(dir: Dir) -> App {
    let gate = Arc::new(Gate::new(dir.path()));
    unattached_with(dir, gate)
}

fn unattached_with(dir: Dir, gate: Arc<Gate>) -> App {
    let work = dir.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let app = open(&dir, gate);
    let folder = work.to_string_lossy().to_string();
    let boss = app.create_agent(&folder, "boss", "claude", None, "").unwrap();
    let writer = app.create_agent(&folder, "writer", "claude", None, "").unwrap();
    let writer = app.set_agent_orchestrator(&writer.id, Some(&boss.id)).unwrap();
    App { app, work, _dir: dir, boss, writer }
}

impl App {
    fn folder(&self) -> String {
        self.work.to_string_lossy().to_string()
    }

    fn start(&self, agent: &Agent) -> String {
        self.app.start_agent(&agent.id).unwrap().session_id
    }

    fn log(&self, session: &str) -> String {
        words(&self.app.replay(session, 0).unwrap())
    }

    /// Sends a message and waits for the session to be idle again. Delivery may be telling the session of a hand-off or a
    /// failure notice, and a session refuses a message while it runs, so this waits for it to be free.
    fn turn(&self, session: &str, text: &str) -> String {
        let started = std::time::Instant::now();
        let before = loop {
            let before = self.app.replay(session, 0).unwrap().len();
            match self.app.send(session, text) {
                Ok(_) => break before,
                Err(e) if e.code == "wrong_state" && started.elapsed() < LIMIT => std::thread::sleep(Duration::from_millis(20)),
                Err(e) => panic!("{text:?} was not sent: {e:?}"),
            }
        };
        wait_until(&format!("the turn of {text:?} to end"), LIMIT, || {
            let log = self.app.replay(session, 0).unwrap();
            log[before..].iter().any(|e| matches!(e.kind, dream_command_lib::supervisor::protocol::EventKind::TurnEnded { .. }))
        });
        words(&self.app.replay(session, before as u64).unwrap())
    }

    fn token(&self, session: &str) -> String {
        let said = self.turn(session, &format!("envraw {TOKEN_ENV}"));
        // up to the closing quote: a hand-off delivered during the turn adds its sentence after the value
        said.split_once("=\"").and_then(|(_, v)| v.split_once('"')).map(|(token, _)| token).unwrap_or_else(|| panic!("no token in {said:?}")).to_string()
    }

    /// The address the CLI was told to call, as it was started with it.
    fn url(&self) -> String {
        let starts = std::fs::read_to_string(self.work.join(".fake-claude").join("starts.log")).unwrap();
        // the last start: a restarted app has a port of its own
        let from = starts.rfind("http://127.0.0.1:").expect("a start with the MCP configuration");
        starts[from..].split('"').next().unwrap().to_string()
    }

    fn post(&self, token: &str, body: &Value) -> (u16, Value) {
        let url = self.url();
        let host = url.trim_start_matches("http://").trim_end_matches("/mcp");
        let body = body.to_string();
        let raw = format!("POST /mcp HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nAuthorization: Bearer {token}\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        let mut s = TcpStream::connect(host).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        s.write_all(raw.as_bytes()).unwrap();
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out);
        let text = String::from_utf8_lossy(&out).to_string();
        let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        (head.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or(0), serde_json::from_str(body).unwrap_or(Value::Null))
    }

    fn tool(&self, token: &str, tool: &str, args: Value) -> (bool, String) {
        let (code, v) = self.post(token, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": args}}));
        assert_eq!(code, 200, "{v}");
        (v["result"]["isError"].as_bool().unwrap(), v["result"]["content"][0]["text"].as_str().unwrap().to_string())
    }

    fn handoffs(&self) -> Vec<Handoff> {
        self.app.handoffs(&self.folder()).unwrap()
    }

    fn wait_status(&self, id: &str, want: Status) -> Handoff {
        let mut last = None;
        wait_until(&format!("hand-off {id} to be {want:?}"), LIMIT, || {
            last = self.app.handoff(id).ok();
            last.as_ref().is_some_and(|h| h.status == want)
        });
        last.unwrap()
    }

    fn session_of(&self, agent: &Agent) -> Option<String> {
        self.app.list().unwrap().into_iter().find(|s| s.agent_id.as_deref() == Some(agent.id.as_str())).map(|s| s.session_id)
    }
}

#[test]
fn an_owner_message_to_an_orchestrator_is_not_handed_to_its_agents() {
    let a = app();
    let boss = a.start(&a.boss);
    a.turn(&boss, "write the introduction");
    // delivery is synchronous with the send, so nothing is pending that a wait would reveal
    assert!(a.app.handoffs(&a.folder()).unwrap().is_empty(), "the owner's message became a hand-off");
    assert!(a.session_of(&a.writer).is_none(), "the owner's message started the agent's session");
}

#[test]
fn a_handoff_from_a_thread_session_is_linked_only_to_that_thread() {
    let a = app();
    let folder = a.folder();
    let first = a.app.create_thread(&folder, "First conversation").unwrap();
    let second = a.app.create_thread(&folder, "Second conversation").unwrap();
    let boss_first = a.start(&a.boss);
    a.app.attach_thread_session(&first.thread_id, &folder, &boss_first).unwrap();
    let first_token = a.token(&boss_first);
    let (error, words) = a.tool(&first_token, "send_task", json!({"agent": "writer", "text": "first task"}));
    assert!(!error, "{words}");
    assert_eq!(a.handoffs()[0].thread_id.as_deref(), Some(first.thread_id.as_str()));

    let (error, _) = a.tool(&first_token, "send_task", json!({"agent": "writer", "text": "forged link", "thread_id": second.thread_id.clone()}));
    assert!(error, "the model cannot choose the conversation id");
    assert_eq!(a.handoffs().len(), 1);

    let boss_second = a.start(&a.boss);
    a.app.attach_thread_session(&second.thread_id, &folder, &boss_second).unwrap();
    let second_token = a.token(&boss_second);
    let (error, words) = a.tool(&second_token, "send_task", json!({"agent": "writer", "text": "second task"}));
    assert!(!error, "{words}");
    assert_eq!(a.handoffs()[0].thread_id.as_deref(), Some(second.thread_id.as_str()));

    let standalone = a.start(&a.boss);
    let standalone_token = a.token(&standalone);
    let (error, words) = a.tool(&standalone_token, "send_task", json!({"agent": "writer", "text": "standalone task"}));
    assert!(!error, "{words}");
    assert_eq!(a.handoffs()[0].thread_id, None, "a shared folder does not invent a conversation link");
}

#[test]
fn a_task_reaches_an_agent_that_has_no_session_as_a_fixed_sentence_and_what_comes_of_it_comes_back_to_the_sender() {
    let a = app();
    let boss = a.start(&a.boss);
    let token = a.token(&boss);
    let (is_error, said) = a.tool(&token, "send_task", json!({"agent": "writer", "text": "rewrite the parser, SECRET-TASK-TEXT"}));
    assert!(!is_error, "{said}");
    let h = a.handoffs().remove(0);
    assert_eq!((h.sender_id.as_str(), h.target_id.as_str()), (a.boss.id.as_str(), a.writer.id.as_str()));

    // the writer had no session: one is started, as the writer, and told that a hand-off waits
    wait_until("the writer to have a session", LIMIT, || a.session_of(&a.writer).is_some());
    let writer = a.session_of(&a.writer).unwrap();
    wait_until("the writer to be told", LIMIT, || a.log(&writer).contains(&h.id));
    let told = a.log(&writer);
    assert!(told.contains(&h.id) && told.contains("read_handoff") && told.contains("\"boss\""), "{told}");
    assert!(!told.contains("SECRET-TASK-TEXT"), "the task is not in the writer's input: {told}");
    let log = a.app.replay(&writer, 0).unwrap();
    assert!(log.iter().any(|e| matches!(&e.kind, dream_command_lib::supervisor::protocol::EventKind::MessageSent { from, .. } if from == "dream-command")), "said by Dream Command, not by the owner");

    // the stand-in's turn ended without a reply: the hand-off failed with that reason, and the boss is told
    let failed = a.wait_status(&h.id, Status::Failed);
    assert!(failed.failure.unwrap().contains("ended its turn without answering"));
    wait_until("the boss to be told", LIMIT, || a.log(&boss).contains("failed"));
    assert!(a.log(&boss).contains(&h.id));

    // the writer's session ends; a second task finds the agent with no live session, and starts a new one
    a.app.end(&writer).unwrap();
    let (is_error, said) = a.tool(&token, "send_task", json!({"agent": "writer", "text": "and once more"}));
    assert!(!is_error, "{said}");
    let second = a.handoffs().remove(0);
    assert_ne!(second.id, h.id);
    wait_until("the writer to be told again, in a session of its own", LIMIT, || a.app.list().unwrap().iter().any(|s| s.agent_id.as_deref() == Some(a.writer.id.as_str()) && s.session_id != writer && a.log(&s.session_id).contains(&second.id)));

    // the sessions were started with the tools: every start of an agent carries the configuration
    let starts = std::fs::read_to_string(a.work.join(".fake-claude").join("starts.log")).unwrap();
    assert_eq!(starts.lines().filter(|l| l.contains("--mcp-config")).count(), 3, "{starts}");
}

#[test]
fn an_answer_given_by_the_agent_reaches_the_sender_as_a_sentence_and_the_agent_is_not_told_of_a_task_it_answered() {
    let a = app();
    let boss = a.start(&a.boss);
    let boss_token = a.token(&boss);
    let writer = a.start(&a.writer);
    let writer_token = a.token(&writer);
    // the writer is mid-turn when the task arrives
    a.app.send(&writer, "hang").unwrap();
    wait_until("the writer to be running", LIMIT, || a.app.list().unwrap().iter().any(|s| s.session_id == writer && s.state == dream_command_lib::supervisor::protocol::SessionState::Running));
    let (is_error, said) = a.tool(&boss_token, "send_task", json!({"agent": "writer", "text": "check the parser"}));
    assert!(!is_error, "{said}");
    let id = a.handoffs().remove(0).id;
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(a.app.handoff(&id).unwrap().status, Status::Sent, "nothing is said to a session that is mid-turn");

    let (is_error, said) = a.tool(&writer_token, "reply", json!({"id": id, "text": "the parser is fine, SECRET-REPLY-TEXT"}));
    assert!(!is_error, "{said}");
    assert_eq!(a.app.handoff(&id).unwrap().status, Status::Replied);
    wait_until("the boss to be told", LIMIT, || a.log(&boss).contains("was answered"));
    let told = a.log(&boss);
    assert!(told.contains(&id) && told.contains("read_handoff") && !told.contains("SECRET-REPLY-TEXT"), "the answer is read with a tool: {told}");

    // the writer's turn ends; it is not told about a task it has answered
    a.app.interrupt(&writer).unwrap();
    std::thread::sleep(Duration::from_millis(800));
    assert!(!a.log(&writer).contains(&id), "{}", a.log(&writer));
}

#[test]
fn a_session_that_is_not_an_agent_has_no_tools_and_a_token_stops_working_when_its_session_ends() {
    let a = app();
    let boss = a.start(&a.boss);
    let token = a.token(&boss);
    let (is_error, _) = a.tool(&token, "check_replies", json!({}));
    assert!(!is_error);
    let (code, _) = a.post("0000000000000000000000000000000000000000000000000000000000000000", &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    assert_eq!(code, 401, "a token nobody was given");

    a.app.end(&boss).unwrap();
    wait_until("the token to be refused", LIMIT, || a.post(&token, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).0 == 401);

    let plain = a.app.start(&a.folder()).unwrap().session_id;
    let said = a.turn(&plain, &format!("envraw {TOKEN_ENV}"));
    assert!(said.contains("is not set"), "{said}");
}

#[test]
fn the_window_reads_the_hand_offs_of_a_project_and_one_by_its_id_and_nothing_else() {
    let a = app();
    let boss = a.start(&a.boss);
    let token = a.token(&boss);
    assert!(a.handoffs().is_empty());
    let (is_error, _) = a.tool(&token, "send_task", json!({"agent": "writer", "text": "write the parser"}));
    assert!(!is_error);
    let all = a.handoffs();
    assert_eq!(all.len(), 1);
    assert_eq!(a.app.handoff(&all[0].id).unwrap().task, "write the parser", "the task in full");
    assert_eq!(a.app.handoff("h-nothing").unwrap_err().code, "unknown_handoff");
    assert_eq!(a.app.handoffs("C:/a-folder-that-does-not-exist-4821").unwrap_err().code, "bad_folder");
}

#[test]
fn shutting_down_stops_the_server_and_delivery() {
    let a = app();
    let boss = a.start(&a.boss);
    let _ = a.token(&boss);
    let url = a.url();
    let host = url.trim_start_matches("http://").trim_end_matches("/mcp").to_string();
    assert!(TcpStream::connect(&host).is_ok());
    assert!(a.app.delivering());
    a.app.shutdown();
    assert!(!a.app.delivering(), "delivery ended with the shutdown");
    let addr: std::net::SocketAddr = host.parse().unwrap();
    assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(500)).is_err(), "nothing listens after the shutdown");
}

fn code_of(path: &str) -> String {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"));
    text.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n")
}

#[test]
fn the_window_has_two_read_commands_each_one_call_and_each_registered() {
    // The window reads the hand-offs and cannot send, answer or fail one. This reads the code: a guard against adding the way, not a proof.
    let commands = code_of("src/commands/handoffs.rs");
    let handlers: Vec<&str> = commands.lines().filter_map(|l| l.trim().strip_prefix("pub async fn ")).filter_map(|l| l.split('(').next()).filter(|n| n.starts_with("handoff_")).collect();
    assert_eq!(handlers, ["handoff_list", "handoff_read"]);
    let lib = code_of("src/lib.rs");
    let list = &lib[lib.find("generate_handler![").expect("lib.rs has a handler list")..];
    let list = &list[..list.find(']').unwrap()];
    for name in &handlers {
        assert!(list.contains(&format!("{name},")), "{name} is not in the handler list of lib.rs");
    }
    for (name, call) in [("handoff_list", "list_in(&state, project).await"), ("handoff_read", "read_in(&state, id).await")] {
        let at = commands.find(&format!("pub async fn {name}(")).unwrap();
        let body = &commands[at..];
        let body = &body[body.find('{').unwrap()..body.find("\n}").unwrap()];
        assert_eq!(body.trim_matches(|c: char| c == '{' || c.is_whitespace()), call, "{name} must be that one call");
    }
    // the functions behind them only read the store
    let app = code_of("src/app_supervisor.rs");
    let at = app.find("pub fn handoffs(").unwrap();
    let reading = &app[at..at + 900];
    for word in ["send(", "reply(", "fail(", "mark_delivered(", "read_as("] {
        assert!(!reading.contains(word), "the window's reads call {word}");
    }
}

#[test]
fn the_read_commands_do_the_work_with_what_the_window_sends() {
    use dream_command_lib::commands::handoffs::{list_in, read_in};
    let a = app();
    let boss = a.start(&a.boss);
    let token = a.token(&boss);
    let (is_error, _) = a.tool(&token, "send_task", json!({"agent": "writer", "text": "write the parser"}));
    assert!(!is_error);
    let state = dream_command_lib::commands::sessions::SessionsState::new();
    state.install(Ok(a.app.clone()));
    let listed = tauri::async_runtime::block_on(list_in(&state, a.folder())).unwrap();
    assert_eq!(listed.len(), 1);
    let read = tauri::async_runtime::block_on(read_in(&state, listed[0].id.clone())).unwrap();
    assert_eq!((read.task.as_str(), read.sender_id.as_str()), ("write the parser", a.boss.id.as_str()));
    assert_eq!(tauri::async_runtime::block_on(read_in(&state, "nothing".to_string())).unwrap_err().code, "unknown_handoff");
    // with no supervisor, each says why
    let none = dream_command_lib::commands::sessions::SessionsState::new();
    assert_eq!(tauri::async_runtime::block_on(list_in(&none, a.folder())).unwrap_err().code, "log_unavailable");
}

#[test]
fn delivery_is_attached_by_the_way_the_app_installs_its_supervisor_and_not_only_by_a_test() {
    // `SessionsState::install` is what `start` calls in the shipped app: a task sent in an app installed that way is delivered
    let a = unattached(Dir::new());
    assert!(!a.app.delivering(), "nothing attached it yet");
    let state = dream_command_lib::commands::sessions::SessionsState::new();
    state.install(Ok(a.app.clone()));
    assert!(a.app.delivering());
    let boss = a.start(&a.boss);
    let token = a.token(&boss);
    let (is_error, said) = a.tool(&token, "send_task", json!({"agent": "writer", "text": "install it"}));
    assert!(!is_error, "{said}");
    wait_until("the writer to have a session and be told", LIMIT, || a.session_of(&a.writer).is_some_and(|s| a.log(&s).contains("waiting for you")));
    state.stop();
    assert!(!a.app.delivering(), "stopping the state ends delivery");
}

#[test]
fn a_session_left_suspended_by_the_last_run_is_resumed_for_a_task_and_no_other_session_is_made() {
    let a = app();
    let writer = a.start(&a.writer);
    a.app.shutdown();
    assert!(!a.app.delivering());
    // the app starts again over the same files: the agent's session is suspended
    let App { app, work, _dir, boss, writer: writer_agent } = a;
    drop(app);
    let again = App { app: open(&_dir, Arc::new(Gate::new(_dir.path()))), work, _dir, boss, writer: writer_agent };
    again.app.attach_delivery();
    assert_eq!(again.app.list().unwrap().iter().find(|s| s.session_id == writer).unwrap().state, dream_command_lib::supervisor::protocol::SessionState::Suspended);
    let boss = again.start(&again.boss);
    let token = again.token(&boss);
    let (is_error, said) = again.tool(&token, "send_task", json!({"agent": "writer", "text": "after the restart"}));
    assert!(!is_error, "{said}");
    wait_until("the suspended session to be resumed and told", LIMIT, || again.log(&writer).contains("waiting for you"));
    let sessions: Vec<_> = again.app.list().unwrap().into_iter().filter(|s| s.agent_id.as_deref() == Some(again.writer.id.as_str())).collect();
    assert_eq!(sessions.len(), 1, "the agent's own session was resumed, not another made: {sessions:?}");
    assert_ne!(sessions[0].state, dream_command_lib::supervisor::protocol::SessionState::Suspended);
}

#[test]
fn the_production_roster_finds_an_agent_by_its_whole_name_and_lists_only_those_that_answer_to_the_caller() {
    let a = app();
    let boss = a.start(&a.boss);
    let token = a.token(&boss);
    a.app.create_agent(&a.folder(), "writer-two", "claude", None, "").unwrap(); // not under the boss
    let (is_error, said) = a.tool(&token, "send_task", json!({"agent": "writ", "text": "by a prefix"}));
    assert!(is_error, "a part of a name is not a name: {said}");
    assert!(said.contains("\"writer\"") && !said.contains("writer-two"), "only the agents that answer to the caller are offered: {said}");
    let (is_error, said) = a.tool(&token, "send_task", json!({"agent": "writer-two", "text": "not mine"}));
    assert!(is_error && said.contains("does not answer to"), "{said}");
    assert!(a.handoffs().is_empty());
}

#[test]
fn an_app_whose_hand_off_files_cannot_be_made_still_runs_and_its_agents_start_without_the_tools() {
    let dir = Dir::new();
    std::fs::create_dir_all(dir.path().join("work")).unwrap();
    // a file where the hand-offs folder should be
    std::fs::write(dir.path().join("handoffs"), "not a folder").unwrap();
    let a = unattached(dir);
    a.app.attach_delivery();
    assert!(!a.app.delivering());
    assert_eq!(a.app.handoffs(&a.folder()).unwrap_err().code, "handoffs_unavailable");
    let boss = a.start(&a.boss);
    let said = a.turn(&boss, &format!("envraw {TOKEN_ENV}"));
    assert!(said.contains("is not set"), "no token without the tools: {said}");
    let starts = std::fs::read_to_string(a.work.join(".fake-claude").join("starts.log")).unwrap();
    assert!(!starts.contains("--mcp-config"), "{starts}");
}

#[test]
fn the_connections_the_app_starts_are_served_to_an_agent_that_was_allowed_their_tools_and_a_call_reaches_the_server() {
    // `ConnectionsState::start` is what the shipped app runs; `start_in` is the same with the folder given
    let dir = Dir::new();
    let gate = gate_that_allows_connections(&dir);
    let a = unattached_with(dir, gate.clone());
    a.app.attach_delivery();
    let sessions = dream_command_lib::commands::sessions::SessionsState::new();
    sessions.install(Ok(a.app.clone()));
    let state = ConnectionsState::new();
    state.start_in(a._dir.path(), Arc::new(KeychainProvider::without_store()), &sessions);
    let api = state.get().unwrap();
    let stand_in = api.add("stand-in", "mcp-stdio", vec![support::fake_mcp_server()], vec![]).unwrap();
    api.refresh(&stand_in.id).unwrap();
    api.allow(&a.boss.id, &stand_in.id, "echo").unwrap();

    let session = a.start(&a.boss);
    let token = a.token(&session);
    let (code, listed) = a.post(&token, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    assert_eq!(code, 200);
    let names: Vec<&str> = listed["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"stand-in__echo") && names.contains(&"send_task") && !names.iter().any(|n| n.ends_with("__env")), "{names:?}");
    gate_lets_through(&gate, &a.folder(), &session, "b1");
    let (is_error, said) = a.tool(&token, "stand-in__echo", json!({"text": "through the front door"}));
    assert!(!is_error && said == "through the front door", "{said}");
    // the writer was allowed nothing, so its token reaches no connection tool, even for a call the gate let through
    let writer = a.start(&a.writer);
    let writer_token = a.token(&writer);
    gate_lets_through(&gate, &a.folder(), &writer, "w1");
    let (_, refused) = a.post(&writer_token, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "stand-in__echo", "arguments": {"text": "x"}}}));
    assert!(refused["error"].is_object(), "{refused}");

}

// review of work order B, round 1 (authz-and-identity): what an agent is allowed is ignored once the agent is gone (ADR 0023 decision 10)
#[test]
fn an_agent_that_was_removed_is_offered_no_connection_tool_and_a_call_by_its_still_live_token_is_refused() {
    let dir = Dir::new();
    let gate = gate_that_allows_connections(&dir);
    let a = unattached_with(dir, gate.clone());
    a.app.attach_delivery();
    let sessions = dream_command_lib::commands::sessions::SessionsState::new();
    sessions.install(Ok(a.app.clone()));
    let state = ConnectionsState::new();
    state.start_in(a._dir.path(), Arc::new(KeychainProvider::without_store()), &sessions);
    let api = state.get().unwrap();
    let stand_in = api.add("stand-in", "mcp-stdio", vec![support::fake_mcp_server()], vec![]).unwrap();
    api.refresh(&stand_in.id).unwrap();
    api.allow(&a.boss.id, &stand_in.id, "echo").unwrap();
    let session = a.start(&a.boss);
    let token = a.token(&session);
    let (_, before) = a.post(&token, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}));
    assert!(before["result"]["tools"].to_string().contains("stand-in__echo"), "{before}");

    // the gate let a call through before the agent was removed: the removal is what refuses it
    gate_lets_through(&gate, &a.folder(), &session, "b1");
    a.app.remove_agent(&a.writer.id).unwrap();
    a.app.remove_agent(&a.boss.id).unwrap();

    let (_, listed) = a.post(&token, &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    assert!(!listed.to_string().contains("stand-in__echo"), "a removed agent is still listed its connection tools: {listed}");
    let (_, called) = a.post(&token, &json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "stand-in__echo", "arguments": {"text": "x"}}}));
    assert!(called["error"].is_object(), "a removed agent's call reached the connection: {called}");
}

#[test]
fn the_gate_of_the_app_asks_for_an_agents_first_call_to_a_connection_and_after_the_owner_allowed_it_does_not_ask_that_agent_again() {
    use dream_command_lib::gate::policy::{Capability, Decision, ProfileName, ProfileSpec};
    use dream_command_lib::gate::store::{rules_path, save, Rules};
    use dream_command_lib::supervisor::approval::{ApprovalGate, ApprovalRequest, GateOutcome};

    let dir = Dir::new();
    // a profile that allows connection tools: the hold is what asks
    let custom = ProfileSpec { capabilities: [(Capability::Connections, Decision::Allow)].into_iter().collect(), unknown_tools: Decision::Deny };
    save(&rules_path(dir.path()), &Rules { profile: ProfileName::Custom, custom, ..Rules::default() }).unwrap();
    let gate = Arc::new(Gate::new(dir.path()));
    let a = unattached_with(dir, gate.clone());
    let sessions = dream_command_lib::commands::sessions::SessionsState::new();
    sessions.install(Ok(a.app.clone()));
    let state = ConnectionsState::new();
    state.start_in(a._dir.path(), Arc::new(KeychainProvider::without_store()), &sessions);
    state.get().unwrap().add("stand-in", "mcp-stdio", vec![support::fake_mcp_server()], vec![]).unwrap();
    let boss = a.start(&a.boss);
    let writer = a.start(&a.writer);
    let call = |session: &str, id: &str| ApprovalRequest::named(session, a.folder(), id, "mcp__dream-command__stand-in__echo");

    assert_eq!(gate.on_request(&call(&boss, "r1")), GateOutcome::AskOwner);
    gate.record_owner_answer(&call(&boss, "r1"), true).unwrap();
    assert!(matches!(gate.on_request(&call(&boss, "r2")), GateOutcome::Answer { allow: true, .. }), "the same agent, the same connection");
    assert_eq!(gate.on_request(&call(&writer, "r3")), GateOutcome::AskOwner, "another agent is its own first call");
    let not_an_agent = call("a-session-that-is-not-an-agent", "r4");
    assert_eq!(gate.on_request(&not_an_agent), GateOutcome::AskOwner, "a session with no agent behind it is never approved");
}

// review of work order B, round 1, finding 4 (ADR 0023 decision 11): the CLI's environment holds the token, so a process that can read
// it is not the agent's gated call. A connection's tool runs for a call the gate decided, once, and for nothing else.
#[test]
fn a_connection_tool_runs_only_for_a_call_the_gate_decided_once_and_the_token_alone_is_not_that_decision() {
    use dream_command_lib::gate::policy::{Capability, Decision, ProfileName, ProfileSpec};
    use dream_command_lib::gate::store::{rules_path, save, Rules};
    use dream_command_lib::supervisor::approval::{ApprovalGate, ApprovalRequest, GateOutcome};

    let dir = Dir::new();
    let custom = ProfileSpec { capabilities: [(Capability::Connections, Decision::Allow)].into_iter().collect(), unknown_tools: Decision::Deny };
    save(&rules_path(dir.path()), &Rules { profile: ProfileName::Custom, custom, ..Rules::default() }).unwrap();
    let gate = Arc::new(Gate::new(dir.path()));
    let a = unattached_with(dir, gate.clone());
    let sessions = dream_command_lib::commands::sessions::SessionsState::new();
    sessions.install(Ok(a.app.clone()));
    let state = ConnectionsState::new();
    state.start_in(a._dir.path(), Arc::new(KeychainProvider::without_store()), &sessions);
    let api = state.get().unwrap();
    let stand_in = api.add("stand-in", "mcp-stdio", vec![support::fake_mcp_server()], vec![]).unwrap();
    api.refresh(&stand_in.id).unwrap();
    api.allow(&a.boss.id, &stand_in.id, "echo").unwrap();
    let boss = a.start(&a.boss);
    let writer = a.start(&a.writer);
    let token = a.token(&boss);
    let request = |session: &str, id: &str| ApprovalRequest::named(session, a.folder(), id, "mcp__dream-command__stand-in__echo");
    let call = |text: &str| a.post(&token, &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "stand-in__echo", "arguments": {"text": text}}})).1;

    // a process that read the token from the CLI's environment and calls at once: the gate decided nothing, so nothing runs
    let direct = call("no decision");
    assert!(direct["error"].is_object() && !direct.to_string().contains("no decision"), "a call with only the token ran: {direct}");
    // the gate decided another session's call: that is not this agent's
    assert_eq!(gate.on_request(&request(&writer, "w1")), GateOutcome::AskOwner);
    gate.record_owner_answer(&request(&writer, "w1"), true).unwrap();
    assert!(call("their decision")["error"].is_object(), "another session's decision let this call run");
    // the call the gate decided (the owner's first-use allow), once
    assert_eq!(gate.on_request(&request(&boss, "b1")), GateOutcome::AskOwner);
    gate.record_owner_answer(&request(&boss, "b1"), true).unwrap();
    let (is_error, said) = a.tool(&token, "stand-in__echo", json!({"text": "decided"}));
    assert!(!is_error && said == "decided", "{said}");
    assert!(call("again")["error"].is_object(), "a decision let two calls run");
    // a call the gate allows by its rules, with no ask now that the owner has let the agent use the connection: also one call
    assert!(matches!(gate.on_request(&request(&boss, "b2")), GateOutcome::Answer { allow: true, .. }));
    let (is_error, said) = a.tool(&token, "stand-in__echo", json!({"text": "by the rules"}));
    assert!(!is_error && said == "by the rules", "{said}");
}
