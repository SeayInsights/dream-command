# 0027 — The Grok backend: one long-lived `grok agent stdio` process per session, over ACP JSON-RPC on stdio

Status: proposed (2026-12-22).

## Context
ADR 0009 chose backends behind one `SessionBackend`. Grok Build's CLI speaks ACP on `grok agent stdio`. The facts below were measured on 2026-12-22 with Grok 1.0.116 on Windows 11; see `docs/measurements/2026-12-22-grok-acp-permissions.md` and `docs/measurements/2026-12-22-grok-held-session.md`.

Where: `src-tauri/src/supervisor/grok/` (`backend.rs`, `launch.rs`, `protocol.rs`).

## Decisions
1. **One process per session** (`BACKEND_NAME = "grok"`), killed when the session ends. Arguments: `--permission-mode default`, `--no-subagents`, any hold flags, then `agent --no-leader stdio`. `--no-subagents` stops a child agent inside the CLI from acting on a path this host does not see. Never `--always-approve`, `--yolo`, or `_meta.yoloMode`.
2. **No `--sandbox` flag.** This build warns that it has no sandbox enforcement on Windows, so passing the flag would claim a wall that is not there.
3. **Allow-listed environment.** `GROK_*`, `XAI_*`, `CLAUDE*`, and `GEMINI_*` do not enter the child. The CLI reads its own login under the user profile.
4. **Program discovery:** `PATH`, then `%USERPROFILE%\.grok\bin\grok.exe` (Windows) or `$HOME/.grok/bin/grok` (Unix).
5. **Session persistence (`grok-sessions.json`)** maps a Dream Command session id to Grok's `sessionId`. A resume with history refuses when that record is missing or `session/load` fails. Updates replayed during `session/load` are discarded.
6. **Instructions** go in `_meta.rules` on `session/new` and `session/load`. An agent session does not start when its instructions cannot be read.
7. **Model** is set with `session/set_config_option`, `configId: "model"`. The `agent_models` command, added beside the seven in ADR 0021, asks `grok models`, and the panel offers what it prints. When that probe cannot be run, the panel offers a fixed list. A typed name is still accepted.
8. **Approvals** use only `allow_once` and `reject_once`; `allow_always` is never selected. Concurrent requests are announced one at a time.
9. **Tool names** come from `_meta["x.ai/tool"].name` and map to the gate's names: `write` → `Write`, `read_file` → `Read`, `run_terminal_command` → `Bash`, `search` → `WebSearch`. `search` was the web search that ran; a later file-search tool with that name would be treated as network. An MCP call with a server and a tool becomes `mcp__<server>__<tool>`.
10. **Strict MCP is refused.** `session/new` has an `mcp_merge` phase, so this host cannot yet promise that the servers it passed are the only ones loaded.
11. **Registered** in `AppSupervisor` next to Claude and offered in the Agents panel. Unlike Codex, a missing login does not unregister it.
12. **Sign-in is checked when a session starts.** `grok models`, under the same allow-listed environment, must exit 0 and its stdout must contain `logged in` and not `not logged`. Otherwise the start is refused with a sentence telling the owner to run `grok login`. The probe's stderr is not shown. A success is remembered for that factory; a failure is tried again on the next start.
13. **Hold flags are fixed when the process starts.** A gate preview of `Read`, `WebSearch`, and `Bash`, which does not write the audit log, becomes CLI flags. It uses the profile bound to the session (ADR 0026), or the rules file's profile when the agent names none.
    - A Deny always becomes flags; an Allow adds none.
    - An Ask on a read or a web search becomes flags, because those finish without `session/request_permission`.
    - An Ask on a shell command becomes the same flags as a Deny (`--deny Bash(*)` and the shell tool names), because Grok 1.0.116 does not ask about shell commands and denying only `echo` would leave every other command open.
    - A later rule change does not take a flag back. The live gate still answers a tool that asks.
14. **The Agents panel shows whether Grok is signed in before Start.** `agent_signed_in`, another command beside those in ADR 0021, runs the check in decision 12 and returns `Some(true)`, `Some(false)`, or `None` for any other backend. It stores no token and does not read the CLI's login file.

## What the gate can and cannot enforce
- **Can, live:** a tool use that sends `session/request_permission`. A file write did, and it waited for the answer.
- **Can, by flags chosen before the process starts:** a read, web search, or shell command the profile would deny or ask. In real runs, denied reads and `echo` were refused by the CLI's policy without asking the host, and `--disable-web-search` removed the web search tool.
- **Cannot:** confine the process with an OS sandbox on this Windows build. A command the gate allows runs with the owner's own rights. Killing the process tree at session end is not a sandbox.

## Not yet checked
- A real end-to-end run through the Agents panel.
- Non-Windows hosts and Grok versions other than 1.0.116.
- A shell command other than `echo` under `--deny Bash(*)`.
- Whether `_meta.rules` on `session/load` replaces the rules from `session/new`. In the one run, the loaded session answered with the earlier rules.
- An MCP `tools/call`.

## Alternatives rejected
- **One-shot `grok -p`:** it exits after one prompt, so it cannot take a later turn, an interrupt, or an approval answer.

## Consequences
- An Ask on reads, web search, or shell commands blocks them for the whole session instead of prompting the owner.
- Agents that need strict MCP cannot use Grok.
