# 0019 — The approval gate, version 1: profiles and rules in Dream Command's own file, a decision for every request, and an audit log the owner can repair

Status: proposed (2026-12-04).

## Context
ADR 0007 layers the gate, ADR 0011 names the profiles, ADR 0015 built the audit log, and ADR 0017 and 0018 built the supervisor and the Claude backend. This record adds what decides requests and writes the log.

Where: `src-tauri/src/gate/`, `src-tauri/src/supervisor/`, `src-tauri/src/app_supervisor.rs`, `src-tauri/src/commands/audit_log.rs`.

## Decision
1. **Rules and profiles are Dream Command's own file, `gate/rules.json`, in the app's data directory.** This changes ADR 0012's third decision for version 1, so the gate works without Dream Studio. It is read at every decision. No other Dream Studio surface can read it, and the interface must not show it as Dream Studio's.
2. **The profile matches the tool's exact name only** (`gate/policy.rs`). Any other name is unknown; so, on purpose, are `ExitPlanMode` (the owner's approval of a plan), `AskUserQuestion`, `Monitor` (it runs a command), `ScheduleWakeup`, `Cron*`, `EnterWorktree`, `ExitWorktree`, `SendMessage`, `Workflow` and `mcp__claude_ai_*`. `gate::inspect` then reads the arguments and can deny or ask, but cannot turn a deny into an allow. It denies a force push, a push to main or master, a git remote change, a pipe into a shell, a startup task and credential files; no allow opens these. It asks once per session for a path outside the folder, and for each host that is not a package registry or the git host.
3. **The order is fixed, and the code that decides is pure.**
   - (a) A deny rule that applies, by tool name or capability, beats everything.
   - (b) Otherwise the profile's answer for the capability, or for an unknown tool, is the envelope. No rule opens a profile's deny.
   - (c) An ask rule turns an allow into an ask. An allow rule turns an ask into an allow and nothing else. A rule that asks about one connection by name is asked on every call and no allow loosens it; a deny still beats it.
   - An unknown decision word is a deny. So is a capability the profile does not list, except as in decision 5.
4. **A command is held, because its name does not say whether it is git.** A command the profile allows becomes an ask unless git commit and git push are both allowed. The owner's "allow always" for `Bash` does open the ask.
5. **Built-in profiles** (the author's proposal). With no file the Reviewer applies and there are no rules. One profile applies to every session in version 1 (ADR 0026 later added a profile per agent).
   - Reviewer: read files, agent tools, hand-offs allow; commands, Dream Studio ask; edits, network, git commit, git push, unknown tools deny.
   - Builder: read files, edits, agent tools, hand-offs allow; commands, network, git commit, Dream Studio, unknown tools ask; git push deny.
   - Custom: what the file says; a fresh one asks everything. A missing `agent_tools` or `handoffs` (ADR 0022) entry reads as an ask; an entry the owner wrote is never replaced.
6. **"Allow always" is the owner's and has a scope:** this session (memory only), this session's folder, or every session. The rule is recorded before it is kept, and not kept if it cannot be recorded.
7. **The file fails closed.** A missing file is not a fault. One that is unreadable, over 1 MiB, invalid, or holds an unknown field, capability or version or a rule that cannot be kept makes the gate deny every request and record why.
8. **Nothing is allowed that cannot be recorded, and a deny never fails open.** The record is written first. An allow or ask that cannot be recorded is refused; a deny refuses either way. `audit_unavailable` is reported apart from the reason. An owner's allow that cannot be recorded is refused and the approval keeps waiting; an owner's deny is always delivered.
9. **The supervisor does what the gate says, and a gate that fails approves nothing.** A gate that panics leaves the request waiting. An answer for a replaced or ended backend is not delivered. A supervisor with no gate behaves as before.
10. **Long details are split, and the owner can repair the log.** `append_split` writes numbered records in one write and refuses more than 64 parts whole. The log never exceeds 64 MiB, so it can always be read. `repair` takes no path or time from the webview, saves what it keeps before replacing the log in one step, and records itself in the chain.
    - An unfinished last line is set aside in a file, and the verified records stay. If the repair record would not fit, the whole log is kept and a new one started.
    - Any other break, or a verified log with under 1 MiB of room, keeps the whole log in a file and starts a new one that names it by hash.
11. **An owner's allow is checked against the rules as they are when it arrives,** "allow always" included, by the same `verdict` as the request. If the gate now denies, the allow is refused and recorded, no rule is kept, and the approval waits for the owner's deny. A refusal that cannot be recorded still refuses. A deny is not checked.
12. **One request gets one recorded answer.** The first answer claims the request; a second meanwhile is refused and not recorded. A refused or failed answer gives the claim back.
13. **The window reaches the supervisor only through typed commands.** None takes a supervisor request as text or grants an "allow always". Events go down a channel the window opens, because it has no permission to listen. A session starts in an existing folder in canonical form; no folder is trusted, so its own settings are not read. At most 16 sessions may be live. Closing the window ends their processes and keeps the log.

## Alternatives rejected
- **Rules in Dream Studio tables now:** the gate would wait for a Dream Studio change.
- **Failing open when a record cannot be written:** an agent could act unrecorded.
- **Holding back a deny that cannot be recorded:** a refusal must always refuse.
- **A repair that deletes the broken part:** it looks like removing the newest records.
- **Cutting a long detail:** ADR 0015 refuses to cut.
- **Delivering an allow the rules now deny:** the deny rule is the owner's later, standing word.
- **Denying for the owner when their allow is refused:** the request would end without the owner's word.

## What the gate cannot see
- **Settings and hooks (Claude).** The CLI applies the owner's settings, and any hook that says allow, before it asks the host. The host therefore adds a hook that says `ask` for every tool (`HOST_ASK_SETTINGS`, with `Approvals::AskHost`). **If a hook fails, the CLI decides by the settings alone,** and a tool that runs that way is not recorded.
- Seen on the real CLI (2.1.331): with that hook, a trusted folder's allow hook, an allow rule (by hand, in `--settings`) and `Read` all reached the host; a hook's deny stopped the tool without asking the host. The CLI ignored a folder's `permissions.allow` until it trusted the folder itself.
- Not run: the owner's own settings and hooks (`Settings::Owner`), and a failure of the host's hook. The hook's cost per tool call was not measured.
- **Subagents and skills.** `agent_tools` assumes that what they do reaches the gate as calls of its own. On the real CLI a command reached the host after `Agent`, but whether it was the subagent's is not shown. No skill was run. Which of these tools the CLI offers an app session is not known.
- **Other backends** state what the gate cannot hold in `gate_limits`; one that has not said is not taken to hold everything.

## Known limits
- A rule that changes between decision 11's check and the delivery is missed.
- "Allow always" applies to the tool pending under the request id on arrival, not the one shown; a repeated id is not refused.
- Project rules match the folder string exactly, case included.
- The rules file is not signed or chained; anything that can write the data directory, a webview script included (ADR 0013, 0014), can change it unlogged.
- Simultaneous "allow always" writes can lose one. Two programs writing the audit log are not handled.
- If keeping a recorded rule fails and recording that fails too, the log shows a rule not in force.
- After a broken-chain repair the new chain does not vouch for the old file's contents.
- The repair's temporary files follow a planted symbolic link.
- `handle_json` does not check its caller, so no command may wrap it.
- `Gate::status` reports the last write, so it stays "unavailable" after a repair until the next.
- Every request rereads the whole log, so a long log slows each one.
- The log stores the SHA-256 of a tool's argument, not the argument.

## Not built or not checked
- No screen edits the rules, chooses a profile, or shows the gate's state or `gate_limits`.
- The Sessions panel was tested over stand-in commands, not seen in the running app.
- `src-tauri/tests/enforcement_proof.rs` proves denial and logging over stand-ins of the Claude and Codex CLIs.

## Consequences
- If the audit log is unusable, every request is refused until the owner repairs it.
- The Reviewer denies tools it does not know, connector tools included.
