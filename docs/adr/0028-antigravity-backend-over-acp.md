# 0028 — The Antigravity backend: one long-lived `agy acp` process per session, over ACP JSON-RPC on stdio

Status: proposed (2026-12-22).

## Context
ADR 0009 chose backends behind one `SessionBackend` interface, with an ACP (Agent Client Protocol) backend to follow Claude and Codex. Google Antigravity's CLI (`agy`) ships a native ACP stdio server, `agy acp`. The facts below were measured on 2026-12-22 with `agy` 1.6.2 on Windows 11, signed in as Gemini Teams Standard.

Where: `src-tauri/src/supervisor/antigravity/` (`backend.rs`, `launch.rs`, `protocol.rs`).

## Findings from real runs
- `agy acp` signed in from its own stored login with no `ANTIGRAVITY_*`, `CLAUDE*`, or `GEMINI_*` variables set.
- `session/cancel` during a waiting approval ended the turn as `cancelled`, and the same process took another prompt.
- `session/load` in a new process kept the conversation and applied the new instructions. An unknown id returned an error.
- An agent called Dream Command's own `HandoffServer` over HTTP MCP, through the approval gate.
- `--sandbox` worked: an allowed `echo` ran and exited 0.
- A warm session used about 196 MiB private working set, under ADR 0002's 600 MB budget.

## Decisions
1. **One `agy acp --process-per-session` process per session** (`BACKEND_NAME = "antigravity"`), adopted into `ProcessTree` (Windows Job Object or Unix process group).
2. **Sandbox on by default:** passes `--sandbox` and never `--dangerously-skip-permissions`. `Sandbox::Disabled` is refused before spawn when paired with `Approvals::Refuse`.
3. **Allow-listed environment,** so parent `ANTIGRAVITY_*`, `CLAUDE*`, and `GEMINI_*` variables never leak into a session. When account profiles are installed, the child also gets that profile's `--gemini-dir` and `--app-data-dir` (including for "This computer") and `AGY_CLI_FORCE_FILE_TOKEN_STORAGE=1`. The login is then a file in the profile's folder, not this computer's Gemini login or the shared keyring entry.
4. **Program discovery:** `PATH`, then `%LOCALAPPDATA%\agy\bin\agy.exe` (Windows) or `$HOME/.local/bin/agy` (Unix), looked up again at each start when the default name is configured. A not-found error says how to install and sign in.
5. **Session persistence (`acp-sessions.json`),** written atomically, maps a Dream Command session id to `agy`'s `sessionId`. A resume with history refuses when no record exists or `session/load` fails; it never silently starts an empty session. Updates replayed during `session/load` are discarded so history is not logged twice.
6. **Agent instructions** go in `_meta.antigravity.systemPrompt.append` on `session/new` and `session/load`. An agent session does not start when its instructions are missing or cannot be read.
7. **HTTP MCP servers** are passed in ACP's `mcpServers` array over stdio, never on argv. `${VAR}` is expanded only from `access.env`, and the token is revoked on failure and on stop. **Strict MCP mode (ADR 0023) fails closed:** the start is refused and the minted token revoked, because `agy acp` has no per-session flag that disables user-configured MCP servers.
8. **Tools are mapped to the gate's canonical names** (`protocol::normalize_tool`), so existing capabilities and rules apply.
   - `call_mcp_tool` with a server and a tool name becomes `mcp__<ServerName>__<ToolName>`, which keeps the hand-off and connection capabilities.
   - Built-in tools map to `Read`, `Write`, `Edit`, `Bash`, and `WebFetch` (which covers `search_web`).
   - Non-empty unknown names are kept as they are, so the unknown-tool policy applies.
   - `Approvals::AskHost` announces concurrent requests one at a time with a sanitized preview, and answers only `allow_once` or `reject_once`, never `allow_always`. `Approvals::Refuse` answers `reject_once` immediately.
9. **Registered in `AppSupervisor`** alongside Claude (and Codex when signed in) and offered in the Agents panel.

## What the gate can and cannot enforce
- **Can:** writes, edits, reads outside the workspace, shell commands, and MCP tool calls, when `agy acp` sends `session/request_permission`. Each was seen to ask. Denied tools are answered `reject_once` and recorded in the audit log.
- **Cannot** (reported by `gate_limits()`):
  - Reads inside the workspace run without asking, so a rule or profile denying `Read` does not stop them.
  - Web search (`search_web`) runs without asking, so a rule or profile denying `Network` does not stop it.
  - With `Sandbox::Disabled`, allowed commands run outside `--sandbox`.

## Not yet checked
- The Agents panel in a live `npm run tauri:dev` window.
- Non-Windows hosts and `agy` versions other than 1.6.2.

## Alternatives rejected
- **A Python SDK sidecar:** it works against ADR 0002's memory budget.
- **The desktop app's local `ConversationService` HTTP API:** it runs only while the app is open and bypasses Dream Command's approval gate, process tree, and hand-off MCP server.

## Consequences
- A profile that denies `Read` or `Network` is not fully enforced on this backend.
- Agents that need strict MCP cannot use Antigravity.
