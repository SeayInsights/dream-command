# 0017 — The session supervisor's message contract and its event log

Status: proposed (2026-11-20).

## Context
ADR 0005 makes the supervisor one module reached only through serializable messages. ADR 0006 rebuilds every session by replaying an append-only log. ADR 0009 puts the backends behind one interface. ADR 0012 left open which database holds the log; on 2026-11-17 the owner decided it is Dream Command's own, because conversations are its product. ADR 0016 measured the backends. This record fixes the contract, the log and the supervisor's rules. It was written before any backend, Tauri command or interface used them.

Where: `src-tauri/src/supervisor/` (`protocol.rs`, `engine.rs`, `backend.rs`); tests `src-tauri/tests/supervisor_protocol.rs`, `supervisor_event_log.rs`, `supervisor_core.rs`.

## Decision
1. **A versioned JSON contract.** Requests are `{"v":1,"id":N,"command":{...}}`, responses `{"v":1,"id":N,"outcome":{...}}`. Another version, or a field the contract does not name, is refused, not ignored.
   - Commands: `start_session`, `send_message`, `interrupt`, `answer_approval`, `allow_always` (ADR 0019), `suspend`, `resume`, `end`, `replay`, `list_sessions`.
   - Events, which are the log: `session_started`, `message_sent`, `agent_text`, `turn_ended`, `check_ran`, `approval_requested`, `approval_answered`, `approval_decided` (ADR 0019), `approval_withdrawn`, `interrupted`, `suspended`, `resumed`, `backend_failed`, `session_ended`.
   - `check_ran` is the project's own check after a turn that may edit files (exit code, timed out or not); the owner cannot send it.
   - A successful reply carries the events it appended, and subscribers get the same events, told apart by `(session_id, seq)`. If a message was recorded but the backend could not take it, the reply is a refusal with no events; both facts are in the stream and the log.
   - A start may name an `agent_id` and a `model` (ADR 0021). Both are checked before anything is logged, and a resume uses them again.
2. **A session's state is a fold of its events, by one rule.** `protocol::next_state` gives `idle`, `running`, `waiting_approval`, `suspended` or `ended`, both before an append and on replay, so memory and log cannot disagree. A log with a gap, mixed sessions, a first event that is not a start, or an impossible event is refused by number. Amended 2026-11-23 after the first real backend (ADR 0018):
   - Only an idle session takes a message; otherwise it is `wrong_state`. The CLI runs a message sent mid-turn as a later turn of its own, whose text would arrive after the session went idle. The owner interrupts first, or the conversation layer holds the message.
   - `turn_ended` is accepted in `waiting_approval`, because a real interrupt there produces it.
   - Agent text after an approval request, or `approval_withdrawn`, means the request no longer waits and the session is running. A later answer is `wrong_state`; withdrawing a request nothing waits for is dropped.
3. **The log is one append-only SQLite file of Dream Command's own.** Triggers refuse updates, deletes and any insert that is not the session's next number, from any connection. A writer can say what it expects to follow (`append_after`) and gets a conflict if another wrote first. WAL with `synchronous = FULL` is chosen so a committed event survives power loss, not only process death. Holes, unreadable rows and events of another protocol version set that session aside, named; the others carry on. A newer layout, or a database with tables and no layout number, is refused and left untouched. The caller says where the file lives (intended: the app's data directory), never the webview.
4. **Log before delivery.** A message, interrupt or approval answer is recorded before the backend is told, and one that cannot be recorded is never delivered. If the backend cannot take a message, `backend_failed` follows it, so neither the words nor the failure is lost.
5. **A restart suspends; it never starts anything.** No process outlives the app, so on open every live session gets `suspended`. `resume` appends `resumed`, then starts a backend told it continues the session. If that fails, the log says why.
6. **A backend is held to the rules, and a stuck one can still be ended.**
   - It is reached only through `SessionBackend` and `BackendFactory`. Its methods may be called while another is still running, and the supervisor calls them holding none of its own locks, because the owner needs `end` and `interrupt` most when a `send` never returns.
   - The end of a turn is the backend's own word (ADR 0016).
   - An event the state cannot take, or oversized text, request id or tool name, is recorded as `backend_failed`; the backend is stopped and the session suspended.
   - Each start has a generation, advanced together with the event that retires or requests a backend. Words and errors from an older generation change nothing, and a backend that finishes starting for a session already suspended or ended is stopped. So a process may be started and stopped at once.
   - Shutting down or dropping the supervisor stops every backend.
7. **A stale picture cannot corrupt the log.** Every append names the event it expects to follow. If another writer got there first, the append is refused and the session is set aside, its backend stopped, until the supervisor is reopened. A second copy of the app therefore cannot make a log that replay refuses, but it is not supported (see limits).
8. **Messages to one session are delivered in logged order**, by a per-session lock that only deliveries take. No other command waits behind a delivery. A message queued behind a stuck one stays queued after `end`, and is refused when the first returns.
9. **The loopback is the only transport.** `Supervisor::handle_json` takes and gives text, and the supervisor's tests go through it, so a Rust-internal type cannot cross unnoticed. Limits on size, names and characters are checked first. Names refuse control characters and invisible or layout-changing marks that mislead a reader of the log, but allow the joiners, direction marks and emoji selectors real names need. The refused marks are a list of ranges, so a character Unicode adds later passes until it is added. Session names ignore case and avoid Windows device names; the case check is within one supervisor, so two copies can still begin `Abc` and `abc`.

## Alternatives rejected
- **The log in Dream Studio's database (ADR 0012):** conversations must work without Dream Studio, and a `ds` write took about half a second against about 1.5 ms here.
- **State kept beside the log:** it can disagree with the log after a bug or restart.
- **Backends writing the log:** order and rules would be each backend's, leaving the approval gate (ADR 0007) nothing to stand on.
- **An asynchronous runtime:** threads and locks are enough for the first version; a transport can add one around it.
- **One lock per session for every command:** `end` waited behind a `send` that never returned.

## Measured
One Windows 11 machine, release build: a committed 200-byte append has a median of about 1.5 ms and does not slow as a session grows; opening and replaying 20,000 events took under 20 ms. The synchronous setting was not compared with a faster one. Raw timings: `docs/measurements/2026-11-20-supervisor-log-cost.json`.

## Consequences and limits
- **A backend must batch streamed text.** Logging every delta at about 1.5 ms each can fall behind its output.
- **The log is not tamper-evident.** Triggers stop mistakes and casual edits; someone with the file can drop them. The hash-chained audit log (ADR 0015) answers to that. A hole made by hand after a handle has appended is found by the next read or open, not by that handle's appends.
- **The contract carries no caller.** `answer_approval` accepts any sender, and any sender chooses the `backend`, `model`, `agent_id`, `cwd` (`..` included) and `from`. Before the webview can reach `handle_json` (ADR 0013), the first transport must add an allow-list of backends, a folder check and the sender's identity, and either keep `answer_approval` off the webview's commands or put the caller in the contract.
- **One supervisor per log file is not enforced.** A second copy suspends the first's sessions and so stops its work, though the log stays whole. A lock is work order 99873f25; which kind is the owner's choice.
- **All sessions share one lock across an append.** If another writer holds the log, every command, reads included, waits up to the 10-second busy timeout.
- **No cap on warm sessions and no idle suspension** (ADR 0009 asks for both). Only the commands exist; ADR 0016 did not measure several sessions at once.
- **Only the loopback exists here.** ADR 0005's risks about an authenticated channel and version skew start with a second transport.
- **A log failure under a running session sets it aside** and stops its backend, rather than carrying on without a record. The log holds what the backend did only up to the failure.
- **Each backend builds its own environment** (ADR 0016); this module passes none.
- **Older logs.** An earlier version of the contract refuses logs holding the newer events and fields; nothing earlier was released. A log from before the 2026-11-23 amendment with a second message during a turn would replay as damaged.
- **Not tested:** a power cut, and the suspend-on-open failing to write.
