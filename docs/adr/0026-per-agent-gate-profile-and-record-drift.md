# 0026 — An optional gate profile on each agent, and what ADR 0021 described of the code then

Status: proposed (2026-12-22).

## Context

ADR 0021 is still proposed. Its sentences stay as they were written. They described the code of that record, including these:

- **The app registers Claude only.**
- **The orchestrator does nothing yet.** That sentence described the code then. ADR 0021 now says the orchestrator hands work to the agents that answer to it.
- **One gate profile still applies to every session**
- The window reaches agents through seven commands.
- **Both are layout 1.** That sentence is about `agents.db` and the session log as they were then.

The code has moved since that record. This record says what moved, and records the one new decision: an agent may name the gate profile its own sessions use.

## What changed after ADR 0021, without editing that record

- The router registers Claude. Codex (ADR 0020) is registered when that CLI is signed in. An agent whose backend is not registered is still refused with the backends that can be started.
- `agents.db` is layout 3. A file at layout 1 with this application's id (`0x44434147`) gains a `profile` column and keeps its rows. Layout 3 adds `skills` and `skill_equipment` for skills imported into a project and which agent each is equipped on. A file at layout 1 or 2 gains those tables and keeps its rows. A layout newer than 3 is still refused and left byte for byte. The session log stays layout 1. The seven commands named in ADR 0021 still exist. Skill commands are `skill_list` and `skill_save`, not an eighth agent command. Tool allow-lists stay in `connections.db`.
- A different provider reviews an edit. (An owner's message to an orchestrator is not handed to its agents; the orchestrator delegates only with `send_task`, ADR 0021 and 0022.) Storing who an agent answers to is unchanged.

## Decision

1. **An agent may store one gate profile:** `reviewer`, `builder`, `research`, `custom`, or none. None means the profile in the rules file. `custom` means that file's custom spec. `research` is a fixed spec: read files, network, agent tools, and hand-offs allow; Dream Studio ask; edit files, run commands, git commit, git push, and connections deny; a tool it does not know deny. There is no per-agent custom table. Any other word is refused when the agent is stored, and the row is left as it was. Space around a stored word is not kept.
2. **The profile is bound on the gate before the process starts,** including when a session is resumed. The stored word is read from the agent. If that lookup fails, the session uses the file's profile. A word that is not one of those four clears the binding rather than being stored as another profile.
3. **It is not a field of the session protocol and not a field of `StartSpec`.** A log written before this change still reads. The live gate answers a tool that asks, and that answer uses the bound profile when there is one.
4. **The Agents panel can set it.** An empty choice is the app's profile. The row shows the word when one is stored. A new Grok agent starts on Builder in the form. The store does not rewrite a missing profile. Changing the choice does not change a session that is already running: Grok's flags stay as they were when that process started.

## What this does not change

- ADR 0021's text, except the orchestrator sentence. That sentence now says the orchestrator hands work to the agents that answer to it. The other sentences quoted above stay as they were written, including "The app registers Claude only.", "One gate profile still applies to every session", the seven commands, and "Both are layout 1".
- One rules file, one audit log, and the decision order in ADR 0019: a deny rule still beats the profile.
- Which backends are registered. This record does not add a backend.
