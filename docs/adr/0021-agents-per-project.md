# 0021 — Agents of a project: stored in a file of their own, started as a session on their backend and model

Status: proposed (2026-12-15).

## Context
The owner wants their own agents per project, each with a chosen provider and model, and to say which agent orchestrates which. Before this, a session was only a backend and a folder. ADR 0010 covers conversations with agents, ADR 0011 the panel's place in the layout, and ADR 0026 what has moved since.

Where: `src-tauri/src/agents/`, `supervisor/router.rs`, `app_supervisor.rs`, `commands/agents.rs`, `src/components/AgentsPanel/`.

## Decisions
1. **An agent is a record of a project**: an id the store makes, the project, a name unique in the project, a backend (`claude`, `codex`), an optional model (none means the backend's default), a role (free text, at most 8000 bytes) and at most one agent it answers to. The project is the canonical folder (as in ADR 0019), not mapped to a Dream Studio project.
2. **Agents are kept in `agents.db`, a SQLite file of Dream Command's own, apart from the session log.** The log is append-only (ADR 0017) and agents are edited and removed. It uses WAL, `synchronous = FULL`, and foreign keys switched on for each connection.
3. **The two files are told apart by a mark, not by the layout number.** Both are layout 1 as of this record, and without a mark each store accepted the other's file. `agents.db` carries `application_id` 0x44434147, read with the layout number before anything is written: an unmarked file that has a layout number or tables, or a newer layout, is refused and left byte for byte. The session log refuses a file with the mark; an older log without one still reads.
4. **Who answers to whom is held in one write transaction**, so two writers cannot close a ring together. An agent answers only to one of the same project, never itself and never through a chain back to itself. An agent that others answer to cannot be removed; the refusal names them.
5. **The contract gained two optional fields and stays version 1.** `start_session`, `session_started` and the session summary carry `agent_id` and `model`, left out when there is none, so older logs still read and nothing released breaks. A malformed model name or agent id is refused before logging. Both are logged, so a resume uses what the session started with. The model is checked again when read from a log, so a changed log cannot hand a backend an option.
6. **A router starts each session on the factory its backend names**. An unregistered backend is refused with the names of those that are. The session's model comes before the factory's, and the factory's before the account's default.
7. **The app registers Claude always, and Codex when its CLI reports signed in at startup.** A signed-out, missing or unresponsive Codex is left out, with no fallback to Claude, until the owner signs in and restarts. The checks keep no CLI output or credential. Codex runs in its default read-only sandbox. `start_agent` refuses, with the reason, an unregistered backend, an unknown agent, a missing folder, or a start over the live-session limit. If `agents.db` cannot be used, the app and sessions without an agent still run, and agent calls say why.
8. **The role is the agent's instructions, and it takes effect.** It is read from the agents file at each start and resume, so an edit applies to the next one. It is passed exactly as written: to Claude as one `--append-system-prompt=<text>` argument, to Codex as `developerInstructions`. If the file cannot be read, the start or resume is refused, so an agent never runs silently without its instructions. A resume of a Claude agent's session passes `--system-prompt-snapshot off`, because the CLI otherwise reuses the prompt it first recorded and ignores an edit. The form offers the provider's model aliases, which do not go stale, or a typed name.

### How the parts are used
- **An orchestrator hands work only by its `send_task` tool (ADR 0022).** The owner's own message to an orchestrator goes to that session and to no other; Dream Command does not copy it to the agents that answer to it. Delivery of a `send_task` starts the target agent.
- **A different provider reviews an edit.** When the agent's profile allows file edits, its session runs in a git worktree and Dream Command runs `DREAM_COMMAND_CHECK` if the project has one; the exit code is the command's. A reviewer session then starts on a different registered provider, under the Reviewer profile, with the assignment, the diff and that exit code, and not the builder's transcript.
- **Each agent may name a gate profile and per-tool `allow`/`ask`/`deny` overrides** (ADR 0026), bound to the session's gate at start and resume.
- **The window reaches agents through seven commands:** `agent_list`, `agent_backends`, `agent_create`, `agent_update`, `agent_set_orchestrator`, `agent_remove` and `agent_start`. An agent on an unavailable provider can be edited but not started, and the panel says why. Removing an agent asks first.

## Not checked, and known limits
- No real Codex run has been made with a model named by an agent. Real Claude ran on an agent's model (`haiku`) once, in the built app, before the resume fixes of decision 8. The real-CLI test of edits and resumes uses the factory's model.
- What a resume does with edited instructions after the CLI compacts the conversation was not tried.
- A model is checked for form only. One the CLI or the account refuses ends the turn with the CLI's own words (ADR 0018, ADR 0020).
- A backend is checked for form only when an agent is stored; one that cannot start is refused at start.
- The session log does not refuse a foreign, unmarked SQLite file numbered layout 1.

## Alternatives rejected
- A table in the session log: the log is append-only.
- Dream Studio's database: the owner chose a file of Dream Command's own.

## Consequences
- Removing an agent leaves its `agent_id` in the append-only log, naming an agent no store holds.
- Renaming a project folder leaves its agents under the old name.
