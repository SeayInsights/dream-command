# 0022 — Hand-offs between agents: a store of Dream Command's own, reached through tools Dream Command hosts for each session

Status: proposed (2026-12-16).

## Context
ADR 0021 says which agent answers to which. The owner wants to talk to an orchestrator that can send tasks to the agents under it and read their replies, and to open any of those agents' chats. The owner decided that agents pass work through a database Dream Command owns, read with a tool call. A session acts only when given a turn, so Dream Command must also nudge the target.

Where: `src-tauri/src/handoffs/`, `gate/policy.rs`, `commands/handoffs.rs`, `src/components/AgentsPanel/`.

## Decisions
1. **A hand-off is a row in `handoffs.db`, a SQLite file of Dream Command's own**, apart from `agents.db` and the session log, with its own `application_id` mark (as ADR 0021 decision 3) and the same settings. The store does not import `supervisor`, to avoid widening the `agents`/`supervisor` module cycle. A task over 16 KiB or a reply over 64 KiB is refused whole, never cut.
2. **The status moves one way, each step in one write transaction:** `sent` → `delivered` → `replied`, or `failed` from either of the first two. A hand-off is answered once. One still `sent` can be answered, because the target may answer before delivery is written down.
3. **A hand-off goes down the tree and nowhere else.** An agent may send only to an agent that answers to it, in the same project; only the target may reply, and only to the sender. The tree has no ring, so no depth counter is needed. At most 8 hand-offs may be open for one target and 32 in one project, which also stops an agent that loops.
4. **The agent reaches the store through four tools:** `send_task(agent, text)`, `read_handoff(id)`, `reply(id, text)` and `check_replies()`, which lists the sender's hand-offs it has not yet read. A fifth, `register_agent(name, provider, purpose)`, is offered only to an agent that answers to nobody: it creates an agent in the same project that answers to the caller, on the builder gate profile and the provider's own model (claude, antigravity, codex or grok). No tool lists other agents' hand-offs, edits a task or deletes anything.
5. **The caller is the session, not an argument.** One MCP server on `127.0.0.1` (ephemeral port, HTTP) identifies the caller by a random 256-bit token minted for each agent session, kept in memory and never written to the log or a file. The token names the session, and the session's `agent_id` names the sender. A request with an unknown token, a `Host` that is not the loopback address and port, or an unserved method is refused, as are cross-origin preflights, so a web page cannot call it. A session that is not an agent gets no server and no token. The token goes in the CLI's environment, not on its command line; the MCP configuration holds a `${…}` placeholder.
6. **Dream Command delivers; the content stays in the store.** The target is started or resumed if needed and sent a fixed sentence naming the sender and the id; the task text is never put in its input, only in a labelled tool result. Senders are nudged the same way about replies and failures, but no session is started for that; `check_replies` lists them.
   - Nudges wait in memory until the session is idle (ADR 0017), and those for one agent go as one message. A hand-off is `delivered` only once the session takes the message; a refused message is tried up to five times, then the hand-off fails.
   - A target that cannot start, a session that ends or fails, or a turn that ends with no reply makes the hand-off `failed`. The nudge does not carry the reason, which may be the CLI's own text; the sender reads it with `read_handoff`. A reason too long for the store is clipped so the hand-off still closes.
   - At app start, `sent` hand-offs are delivered again and `delivered` ones fail, because their session is gone.
7. **The gate still decides every tool call, and the hand-off tools are a capability of their own.** The gate knows a tool only by name (ADR 0019 decision 2), so `handoffs` covers every `mcp__dream-command__` hand-off tool. Reviewer and Builder allow it, so a hand-off waits for nobody; a fresh Custom profile, or a stored one with no entry, asks. What the target does with a task still goes through its own profile.
8. **What an agent writes is another agent's output, and is treated as data.** The panel shows it as text, never markup, and a model gets it only as a tool result labelled with its author. Nothing in it is a command to Dream Command. Decision 3's limits and the target's own gate hold a task that asks for something it should not.
9. **The window reads hand-offs and never writes one**, through `handoff_list(project)` and `handoff_read(id)`. The Agents panel shows them read-only and polls every five seconds, since there is no event to wait for. Hand-offs are not messages of ADR 0010's conversations.
10. **Both backends are specified; at this decision the app started only Claude** (ADR 0021 decision 7 has the current rule). Claude takes the server with `--mcp-config`, without `--strict-mcp-config`, so the owner's own servers still load. Codex takes `-c mcp_servers.dream-command.…`, added after its launch switches the owner's servers off; its hand-off tools were left until Codex agents could be started.
11. **A hand-off exists only because an agent called `send_task`.** The owner's message to an orchestrator is not turned into one. It briefly was, handed to every agent under the orchestrator, and that was removed because it ran work nobody chose and doubled what the orchestrator decides with `send_task`.

## Not checked, and known limits
- **A real Claude CLI (2.1.331) was run only against a throwaway server:** the placeholder, token, tool name and tool result worked. No real Claude was started by the app with these tools; the app's path was tested against a stand-in. What a model does with `read_handoff` and `reply` has not been seen.
- The CLI's first request in one run carried no token. How it takes the app's 401, or its "method not found" to `server/discover`, was not run.
- Not run: the owner's own settings, servers and hooks loading alongside; the permission request as the app receives it; a call that outlasts a turn; Codex entirely, including whether it accepts an HTTP server with a token from its environment and what tool name its approval request carries. A different result would change decisions 5, 7 and 10.
- The panel's list has since been run in a built app; opening one hand-off there is not recorded as run.
- **Every process the CLI starts may inherit the token.** Anything that reads it can call these tools as that session with no gate decision, which gets round a Custom profile that asks or denies them. Whether the CLI hides it from its children was not run.
- The CLI loads the tools through `ToolSearch` (`agent_tools`), so a profile that does not allow that asks the owner first.
- An owner's or trusted folder's server also named `dream-command` falls in the same capability; an untrusted folder's servers are not read (ADR 0018).
- The size and count limits are chosen, not measured.
- `agents/mod.rs` makes ids with a counter per handle, so two handles opened at the same instant can make the same id; the hand-off store fixed this.
- Not built or decided: cancelling, pruning, hand-offs across projects, replies to others than the sender, automatic retry of a failed hand-off, and showing hand-offs in a thread.

## Alternatives rejected
- **The owner presses Send on each hand-off:** every step waits on a person, and approval already sits where it matters.
- **Parsing hand-off blocks from the orchestrator's text:** a fragile format, and quoted or echoed blocks would be acted on.
- **Files in a shared folder:** nothing wakes the target, and nothing records who sent what and when.
- **Task text in the nudge:** it makes the sender's text the target's own input and leaves no store the owner can read.

## Consequences
- Agent-to-agent work proceeds without the owner approving each hand-off; the target's gate is the control.
