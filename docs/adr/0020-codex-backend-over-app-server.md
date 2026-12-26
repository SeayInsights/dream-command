# 0020 — The Codex backend: one long-lived `codex app-server` process per session, over JSON-RPC on stdio

Status: proposed (2026-12-13).

## Context
ADR 0009 chose Claude and Codex; ADR 0016 measured both; ADR 0017 defines the `SessionBackend` trait; ADR 0018 is the Claude backend and ADR 0019 the approval gate. Codex tests whether the trait is more than a description of Claude: it speaks another protocol, names approvals differently and keeps its own conversations.

Where: `src-tauri/src/supervisor/codex/`; stand-in server `src-tauri/examples/fake_codex.rs` (a test double, not a claim about Codex); real-server tests `src-tauri/tests/codex_real.rs` (ignored, run on the owner's say-so).

## What the server was seen to do
Codex CLI 0.154.0, Windows 11, the owner's sign-in. Message shapes come from the CLI's own generated schema. 6 to 13 were seen in real-server runs on 2026-12-14; their tapes are not in the repository.

1. The handshake is `initialize`, then the notification `initialized`.
2. The server makes the thread id. A thread with no turn could not be found by name; `thread/resume` by id works.
3. `model/list` names what the account may use. The model the owner's configuration names is refused, so leaving the model to the configuration fails every turn here.
4. A turn is `turn/start`, its words `item/agentMessage/delta`, its end `turn/completed` with a status. `turn/interrupt` ends it `interrupted` in the same process.
5. An approval is a server request answered with a `decision`; `serverRequest/resolved` settles it. Other requests each need an answer of their own shape.
6. The same process takes the next turn.
7. A command request does not list `decline` among its decisions, but the server took it: the command was declined and the turn went on.
8. A file-change request names no path; the path and diff are in the earlier `item/started`. A decline wrote nothing. An accept wrote the file even with the read-only sandbox; why was not seen.
9. An accepted command did not run here under the read-only sandbox. Its item never ended, the turn ended `completed`, and only the agent's words reported the failure (a `CryptUnprotectData` error).
10. An interrupt while a request waits ends the turn first and resolves the request after; the next turn works.
11. None of seven simple read commands was judged safe; each was asked about. Whether the PowerShell wrapper is the reason was not tried.
12. The gate holds in front of the real server: a rule denying `Bash` declined a command, the audit log verified, and the command did not run.
13. No Codex sandbox tried ran a shell here; no sandbox did. Through this host only read-only was really tried; the others were tried with `codex exec`. So neither the host nor read-only alone is the cause. The configured `elevated` sandbox failed with the error in 9, `unelevated` with access denied starting the Store's `pwsh.exe`. `workspace-write` under `elevated` was not run. With full access, an accepted command ran through this backend.

8's accept and 11 are only recorded, not asserted, by the real tests, and 9 rests on the tapes, so a changed server would not fail them. The order in 10 is held only by the stand-in's test.

## Decision
1. **One `codex app-server` process per session**, in the session's folder and a Windows job object, so stopping it or the app's death ends it and what it started. Text is batched as in the Claude backend and always delivered before a request or a turn's end.
2. **The start is the handshake**: `initialize`, `initialized`, the model, then `thread/start` or `thread/resume`. A start that cannot finish fails with the server's own words.
3. **The model is always named** (finding 3): the option if given, else `model/list`'s visible default, else its first visible model. An account with none is a failed start.
4. **Session-to-thread ids are kept in `threads.json`**, this host's own file, because a thread cannot be found by name. A session with messages whose thread is missing or cannot be continued is refused, not given an empty thread, which would hide the loss. A session without messages gets a new thread. An unreadable record is an error and is never written over.
5. **`Approvals::AskHost`, the default, is policy `untrusted` with a read-only sandbox**, so every file change and every command Codex does not judge safe reaches the host. They are the gate's `Edit` and `Bash` (ADR 0019), so one set of profiles and rules serves both backends. `Approvals::Refuse` is policy `never` with the same sandbox: nothing is asked, and what needs approval is not done.
6. **The owner's no is `decline`, not `cancel`**, so the model is told and the turn goes on. `acceptForSession` is never sent: "allow always" belongs to the gate.
7. **Requests this backend does not handle are declined in the shape they need, never left waiting**, and the turn's `reason` says so, with `ok` as the server gave it. These are more permissions, questions for the person, MCP input, tool calls and the older approvals. Unknown methods, token refresh and attestation get an error, so no token is ever given.
8. **One approval is put to the owner at a time**, because ADR 0017's log holds one. The next is put forward when the first is answered or withdrawn.
9. **The environment is an allow-list** (`KEPT`), so no key or token of the app or another tool reaches the process (ADR 0009). Codex uses its own login. Names left out are logged at debug level, never values.
10. **The owner's MCP servers are off by default** (`McpServers::None`), each disabled by name from `config.toml`. The start fails, saying why, if that file cannot be read or parsed or names a server that cannot safely be put in an argument, so none is left on silently. No file means no servers. `McpServers::Inherit` leaves them on, by the owner's choice.
11. **An interrupt asked for before the server names the turn is sent once it does.** A turn never written is not remembered, and an interrupt after a stop is refused, so none waits forever.
12. **A process that ends unasked is one `backend_failed`**, with its exit code and the end of its stderr, cut and masked as in ADR 0018. A stop is never a failure.
13. **The program is a path in the options**, so a later launch, such as a container, needs no protocol change.
14. **No sandbox only by the owner's choice, and only with `AskHost`.** `Sandbox::FullAccess` exists because of finding 13; `Sandbox::ReadOnly` is the default. Full access with `Approvals::Refuse` is refused before any process starts, since it would ask nothing and let anything run. With it, allowed commands and those the server judges safe run with the owner's own rights; the gate's answer is the only control, and `gate_limits` says so.
15. **An allowed command or file change that never reports its end makes the turn a failure** (`ok: false`, "may not have run"), because the app otherwise showed a finished reply (finding 9). Declined items, and items the server never announced with `item/started`, are not counted. A missing end for any other reason is reported too.

## What the backend can and cannot make the gate enforce
- **Can:** every file change reaches the gate, and every command Codex does not judge safe. Deny, allow and ask were run through the real supervisor, gate and log against the stand-in.
- **Cannot:** a command Codex judges safe runs without a request, so the gate never sees it and a profile that denies commands does not stop it. No real server was seen to do this (finding 11). The gate cannot stop a session reading. `CodexFactory::gate_limits` tells the interface.
- **Cannot:** grant more permissions (network, a wider folder). They are always declined.
- **Cannot, with full access:** limit what an allowed command does. A rule allowing `Bash` allows whatever the command says, and commands judged safe are unsandboxed too.
- **Not established:** whether an accepted command runs inside or outside the read-only sandbox where Codex's Windows sandbox works.

## Not built, and not checked
- **In the app (2026-12-22):** Codex is registered once its CLI reports signed in, with the read-only sandbox and `AskHost`. An agent's saved role is sent as `developerInstructions` on start and resume, and an unreadable role refuses the start. This was tested against the stand-in; no real Codex turn with those instructions was run.
- **The owner has no setting for full access**; it is only an option of the backend.
- **Not seen on a real server:** another operating system, shell or Codex version, `acceptWithExecpolicyAmendment`, a request for more permissions, or a resumed thread in the real-server test runs.
- **Not tested:** an `item/completed` after `turn/completed`, and the clean-up of an allow whose answer could not be written.
- **Another server version** may add requests or statuses. Unknown requests are refused and unknown statuses are not success; nothing else is promised.
- **The thread record is never pruned.**

## Alternatives rejected
- **Finding a thread by name:** a thread with no turn was not found.
- **An empty thread when the old one is gone:** it hides the loss.
- **Leaving the model to the configuration:** it fails every turn here.

## Consequences
- The same gate profiles and rules govern Claude and Codex sessions.
- On a machine like this one, commands under the default sandbox do not run, and the turn now says so.
