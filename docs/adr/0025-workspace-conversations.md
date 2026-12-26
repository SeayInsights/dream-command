# 0025 — Workspace conversations across agent sessions

Status: proposed (2026-12-22). Supersedes ADR 0010's orchestrator-centered thread model. The store and interface work orders must test the decisions before this becomes accepted.

## Context

The owner wants to open a conversation for a workspace and talk to any of its agents inside it. The Sessions screen instead starts or selects one provider-backed session at a time. Supervisor events live in `sessions.db` (ADR 0017), the agent roster in `agents.db` (ADR 0021), and hand-offs in `handoffs.db` (ADR 0022).

Dream Command must run without Dream Studio. When Dream Studio is available, its project, milestone, work-order and task records remain its authority: a conversation can refer to them but must not copy them.

Where: `src-tauri/src/supervisor/event_log.rs`, `src-tauri/src/app_supervisor.rs`, `ConversationsPanel`.

## Decision

1. **A workspace conversation is a thread, not a provider session.** A thread has an app-owned id, title, creation time, and one canonical workspace folder; a folder may have several threads. Its participants are zero or more supervisor sessions, each still running its own agent on its own provider and model.
2. **Message bodies stay in the supervisor event log.** `sessions.db` gains thread metadata and a membership table linking one session to one thread, with the global event id after which its events appear. Thread reads join memberships to events, order by `events.id`, and page after that id. That order is safe across sessions because event and membership writes take SQLite's single writer lock before allocating or reading an id and hold it until commit. `(session_id, seq)` remains the identity within a session.
3. **Attach safely.** A new session may join a thread before its first owner message. An existing session joins only by explicit owner action, only when its canonical folder matches, and only from that point forward; its earlier transcript stays in the legacy session view. A session belongs to at most one thread. Attachment is one immediate transaction, and a failure leaves the session and its log intact. Layout migration is also one transaction that keeps all old events; an unknown newer layout is refused before any write.
4. **Address each owner message explicitly.** The owner picks one registered agent per message; there is no implicit broadcast. The app uses or starts that agent's session and records the message through the supervisor before saying it was sent. Replies appear in the thread, attributed to their agent. A busy or approval-waiting session cannot silently take another turn: the UI says why sending must wait or offers the explicit interrupt. Draft text stays until the send is confirmed.
5. **Show related work without inventing causality.** Hand-offs stay in their own store. A thread shows a hand-off as its own only when an explicit thread reference was recorded with it; other project traffic is labelled unlinked. Dream Studio work orders and tasks are optional read-only links by canonical id. A similar folder or agent name is not proof of a link.
6. **Preserve the existing session path.** Old sessions are not auto-imported, and the per-session view stays available while the thread view is introduced. A thread stays bound to its original folder; changing the selected project changes the active folder only after that folder opens. Every thread command rechecks that the supplied folder exists and resolves to the thread's folder, and sending also checks the agent's project, because an earlier valid selection is not permanent authorization.

## Limits

- The folder check in decision 6 is a scope check, not a permission grant: the webview can name a folder, and the app has no per-folder trust grant to recheck. The Claude launch passes no trusted folders for folder-owned settings.
- The webview cannot assign a session to another folder by naming an id; the backend validates canonical paths and session identity.
- Thread pages are bounded (initially at most 200 events) and the UI renders a bounded window. After reconnecting, live updates catch up by global event id.
- A hand-off from an authenticated agent session records that session's thread; a standalone session records none, and hand-offs from before the `handoffs.db` migration stay unlinked.
- The target session of a hand-off is not attached to the sender's thread, because it may already belong to another one.
- Threads, membership and the shared screen are built. A real multi-provider conversation in the built desktop app is unverified.

## Alternatives rejected

- **Use the per-agent session as the conversation.** It has one backend and one agent identity, so changing agents would misattribute messages or create a separate chat.
- **Copy every message into a thread-message table.** Two authorities for the same text would need reconciling after a partial write.
- **Put conversation authority in Dream Studio.** Native sessions must work without it, and ADR 0017 assigns their log to Dream Command.
- **Infer membership from folder and timestamp.** Several threads can share a folder, and a session may contain earlier unrelated work.

## Consequences

- One conversation can span agents, providers and models without a second copy of any message.
- An attached session's earlier messages must be read in the legacy session view.
