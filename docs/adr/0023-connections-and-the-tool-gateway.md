# 0023 — Connections and the tool gateway: the owner connects MCP servers and APIs, sees their tools, and chooses which tools each agent may use

Status: proposed (2026-12-19). The owner answered the five questions near the end on 2026-12-19 by taking the recommendation on each. Work order 9b95afbf. This record was written before the code; much of it has since been built (`src-tauri/src/connections/`), and what was and was not run is stated in the decisions below.

## Context
An agent should be able to use applications the owner connects, by MCP or direct API. The owner should see each connection's tools and choose which an agent may use. A new protocol should not mean changing Dream Command throughout, and Dream Command should not hold credentials. "Connectors" already names a panel for Dream Studio's adapters, so the new thing is a **connection**.

Where: `src-tauri/src/connections/`, `handoffs/server.rs`, `gate/policy.rs`, `commands/connections.rs`, `src/components/ConnectionsPanel/`.

## Decisions
1. **A connection is a record of the owner's, and the protocol is in one field.** It has an id, a unique name (letters, digits and `-`, because it becomes part of a tool name), a kind (`mcp-stdio`, `mcp-http`; `http-api` later), an address and the places a secret goes. It belongs to the app, not a project; only which agent may use what is specific.
2. **One adapter per kind, with two jobs: list the tools and call one.** No protocol type leaves an adapter, so a new or changed protocol touches only its own. `mcp-stdio` runs the server as a child process; `mcp-http` uses MCP's streamable HTTP; a direct API would turn an OpenAPI description into tools.
3. **A tool is identified by the connection and its name, never by a protocol:** `<connection>__<tool>`, seen by the agent and the gate as `mcp__dream-command__<connection>__<tool>`. These tools get their own gate capability, `connections`, so a profile can treat them as a group: Reviewer denies, Builder and a fresh Custom ask, and a stored profile with no entry answers as for an unknown tool (ADR 0019 decision 5).
4. **What an agent may use is a list of allowed tools.** Each row holds the agent, connection, tool name and a SHA-256 hash of the description and canonical input schema when allowed. Other tools are not listed to the agent, and a call to one is refused in the same words whether or not it exists. A changed tool is **not offered** until the owner allows it again. A new tool is never allowed by default.
5. **The owner sees a connection's tools by asking the connection.** Refresh stores the latest list and marks each tool new, unchanged or changed. A list that fails or takes over 30 seconds shows the reason and leaves the stored list as it was. Descriptions are text a server wrote and are shown as text, never markup.
6. **The gateway is ADR 0022's server with more tools:** same loopback address, same per-session token. The caller is the token's session, never an argument, so an agent cannot ask for another's tools. **Strict mode is a per-agent switch, off by default.** On, the CLI gets `--strict-mcp-config` and the allowed-tools list governs everything the agent reaches through MCP. Off, the owner's own MCP servers also load, outside that list, and the gate decides their calls by name. The panel says which applies.
7. **Dream Command stores a reference to a secret, never the secret.** A connection holds an environment variable or header name and a reference: `keychain:<entry>`, `env:<VARIABLE>` or a manager's form such as `op://vault/item/field`. Anyone who can read `connections.db` can read references, so a reference must not itself be secret.
8. **`SecretProvider` has two operations, `resolve(reference)` and `exists(reference)`,** chosen by the reference's scheme. v1 has `keychain:` (the operating system's store, through the `keyring` crate) and `env:`; secrets managers are later providers. The owner types a secret once; it goes to the store, not to any Dream Command file, and is never shown again, only whether it exists. A failed lookup fails the call with "credential unavailable" and no fallback.
9. **A secret is held only for the call that needs it.** Only the references of the call's own connection are resolved, and no agent argument, tool argument or tool result can name one. The value goes into a spawned server's environment or one request's header, never a command line, the model, a log, the audit log or error text. An adapter result or error containing it is withheld. It is not cached, but a stdio server's environment keeps it while that process runs; the gateway stops a server idle for 10 minutes.
10. **Connections are kept in `connections.db`, a SQLite file of Dream Command's own,** marked as ADR 0021 decision 3 marks `agents.db`. It holds connections, tool lists, allowed-tool rows and strict-mode switches. No foreign key can reach `agents.db`, so a row whose agent is gone is ignored when read and deleted at the next write.
11. **The gate decides every call; an allowed-tool row only decides what is offered.**
    - **First use is held to an ask**, even if the profile allows the capability, as git commands are (ADR 0019 decision 4), so an agent never reaches a service unseen. The owner's allow is kept for that agent and connection, audited, and goes when either is deleted. A record that is unreadable or not attached counts as not allowed. A rule the owner wrote can loosen the ask; no rule opens a profile's deny.
    - **The token is not the decision**, because a process that reads it from the CLI's environment could call the gateway without the gate. A connection tool runs only against a **grant**, which the gate records when it lets that session's call to that tool through. A grant is single-use, lasts a minute and is kept in memory only; with no grant or no attached gate, the call is refused.
12. **Both backends are specified; at this decision the app started only Claude** (ADR 0021 decision 7 has the current rule). How Codex takes an MCP server had not been checked.

## The five questions, as the owner answered them (2026-12-19)
1. **Strict mode:** per agent, off by default. The cost of on is that the owner's own servers and hooks stop loading for that agent.
2. **Front door:** build the other parts first, then add the tools to ADR 0022's server, rather than write a second loopback server.
3. **Stdio servers:** the gateway starts them, so the owner needs only a command and secrets enter an environment in one place. They run with the owner's rights; the command is shown and confirmed on saving.
4. **OAuth:** later. v1 sends a header from a reference, which covers a token or key the owner already has.
5. **Panel name:** "Connections"; "Connectors" stays as it is.

## Not checked, and known limits
- **A process that can read the token can still list the tools and call the hand-off tools**, which need no grant. It can also take a grant in the moment before the CLI's own call to the same tool; the agent's call then fails with the reason.
- Not looked at when this was written: Codex's MCP configuration; the Windows store's entry size limit (a larger token is refused with that reason); how common servers report tool changes; whether the CLI sends the token on every request (ADR 0022 saw a first request without it).
- `rmcp` (the official Rust MCP SDK) and `keyring` were read about, not run; which crates and versions to use was left to the build.
- Not in v1: direct APIs, OAuth sign-in, secrets managers.

## Alternatives rejected
- A second loopback server for connections: ADR 0022's server is used instead.
- Servers started by the owner: the owner would need to know more than a command.

## Consequences
- The approval gate changes only by the `connections` capability, the held first call and its grants.
- Dream Command stores no secret, but the gateway holds one for the length of a call and a stdio server for as long as it runs. That is the cost of calling a service for the owner.
