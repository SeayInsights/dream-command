# 0018 — The Claude backend: one long-lived `claude -p` process per session, over stream-json

Status: proposed (2026-11-23).

## Context
ADR 0009 chose Claude over `stream-json` as the first backend, ADR 0016 measured it, and ADR 0017 built the supervisor. This first real backend changes ADR 0017's state rules (below).

Where: `src-tauri/src/supervisor/claude/` (`launch.rs`, `stream.rs`, `batch.rs`, `backend.rs`).

## What the real CLI was seen to do
Claude Code 2.1.330 on the owner's Windows 11 machine, each scenario recorded once. The host protocol is not a contract the vendor has published.

- It prints nothing until it has input, so a backend cannot wait for a line to know it is up.
- An interrupt ends the turn with an error `result` and the process takes the next turn. During a permission wait the CLI first withdraws its request.
- With nobody to ask, a tool that needs permission does not run: it fails closed.
- With `--permission-prompt-tool stdio` it asks the host and waits, one tool call at a time.
- `--resume` of an id with no history fails.
- `claude -p` skips the folder trust dialog. With no flag, a folder's hook and `.mcp.json` server both ran; with `--setting-sources user` neither did (2.1.331).

Hooks (2.1.331, `Bash` only, a trusted folder's own `PreToolUse` hook):
- A hook that denies, or exits with 2, stops the tool, and the host is not asked.
- A hook that fails (exit 1, throws, is missing, prints bad JSON, times out) fails open: the CLI goes on to ask the host.
- A hook that says `allow` skips the host's question, so the tool never reaches the approval gate. The host's own `ask` hook addresses this (ADR 0019).
- A folder's own `permissions.allow` was ignored, because the CLI had not trusted the folder. This host never writes that trust.

## Decisions
1. **One process per session**, with `stream-json` in and out. No argument switches a permission check off or stops the CLI keeping the session.
2. **The CLI's session id is derived from the session's name** by a fixed hash, so a restart finds the same conversation with nothing stored. Changing it orphans every existing session.
3. **A resume asks the CLI first**, because one that never had a turn cannot be resumed. A session with no messages starts new under the same id. One that had messages but whose conversation is gone is refused, because an empty replacement would hide the loss. This costs one extra, time-limited CLI start (0.6 to 0.9 s).
4. **By default nothing prompts** (`Approvals::Refuse`); the owner's own settings decide the rest. `Approvals::AskHost` turns each CLI request into `approval_requested`, and `answer_approval` answers it once. Who is asked is the gate's decision (ADR 0019).
   - One request is put to the owner at a time; a second waits.
   - A request the CLI withdraws is logged as `approval_withdrawn`, and later answers are refused. An answer already recorded by then fails the session, so an allow that did nothing is not logged as a success.
   - A request that is not about a tool, or names no tool, is answered with an error, or the CLI would wait for ever. A request with no id fails the session.
5. **The owner's settings are used by default; a folder's own settings are read only if the owner has chosen to trust that folder** (owner's decision, 2026-11-24). Its hooks, allow rules, `apiKeyHelper`, environment and MCP servers would otherwise run with the owner's authority. The trusted list starts empty and `--setting-sources` is always passed, on the resume question too. Trust compares real folders, after links; a folder inside a trusted one, or one that cannot be found, is not trusted.
6. **An interrupt the CLI refuses fails the session**, with the CLI's words, because the log already said `interrupted` while the turn goes on.
7. **The environment is the app's own without the markers a Claude Code host sets** (names and prefixes in `launch.rs`; ADR 0016). Everything else is kept, including `CLAUDE_CONFIG_DIR`, `CLAUDE_CODE_OAUTH_TOKEN` and `ANTHROPIC_*`, because the owner's sign-in and tools need them. Only removed names are logged, never values. A new marker passes until it is listed.
8. **A turn ends at the CLI's `result`**, after the hooks that follow the reply. A failed turn says why.
9. **Streamed text is batched** (50 ms or 16 KiB, first words at once), because each log append has a cost (ADR 0017). Held text always goes out before any other event, so the log stays in order.
10. **One thread owns the process's input and another frames its output**, so a stuck write never blocks `stop`. A message has no time limit; an interrupt or answer not taken in 5 s fails and stops the backend.
11. **An output line over 16 MiB fails the session.**
12. **An unknown kind of line is ignored, not an error**, because the vendor adds kinds without notice. A line that is not JSON is dropped.
13. **The process ends with the app.** On Windows a job object kills the CLI and its children when the app dies. On Unix only `stop` does; the app's death does not.
14. **An unasked exit is one `backend_failed`**, with the exit code and the end of stderr. A stop is never reported as a failure. Text that looks like a secret is masked in reasons written to the log (stderr, a failed resume, a failed turn).
   - Masking is a list of shapes, not a promise. Not masked: credentials in a URL, Basic authorization, JSON web tokens, `sk_live_` keys, private key bodies, a key split by some escape sequences, and names outside the list (`PASS`, `PWD`, `Cookie`, `SIGNINGKEY`).
   - It errs towards masking: harmless values such as token counts can be hidden, and the first word of stderr lost.
   - The agent's own words are not masked: a secret the agent prints is in the log.

## Changes to ADR 0017
- **Only an idle session takes a message.** One sent to a running session is refused as `wrong_state`, because the CLI runs it as a second turn, and the first turn's end would make the session look idle meanwhile.
- **A turn can end while an approval waits.** The session goes idle and the request is moot.
- **Words can follow a request.** The CLI withdrew it: the session runs again and a later answer is refused.

## Not checked, and known limits
- **Unix:** only a review ran the Rust tests on Linux; macOS was never run.
- **npm shim:** only the native `claude.exe` was run. With only `claude.cmd`, it is not found.
- **Late exit notice:** a descendant holding the CLI's output open delays it. The owner's MCP servers were never started.
- **Hooks:** not tried with `Settings::Owner` (the owner's own hooks), another tool, another CLI version, or off Windows. Not shown: that the hook timeout is enforced, or that a folder's allow rule is honoured once the CLI trusts the folder.
- **Trust list:** where it lives and how it is edited is not decided. Nothing tells the owner that a folder's settings were left out.
- **Untrusted folders:** what one still contributes besides settings (`CLAUDE.md`, commands, agents, skills) was not examined, nor were managed and `--settings` settings, which are always read.
- **Trust race:** a path rewritten between the trust check and the start would run as trusted.
- **Signed out:** what the CLI prints then was not recorded.
- **Load:** long sessions, many sessions and memory under work were not measured, so there is no cap on warm sessions (ADR 0016).
- **Large tool results:** whether the CLI can print one over 16 MiB was not looked up.
- **Process races:** stopping a process as it ends by itself was not run. On Unix the resume question signals a process group after its leader was reaped, a small window.
- **Stand-in only:** a refused interrupt, two requests outstanding at once, a withdrawal not followed by the end of the turn, words after a request, a request with no id, and the error reply to an unknown request. The CLI may ignore that reply for some kinds and keep waiting.
- **Undelivered first message:** a resume cannot tell this from a lost conversation, and refuses it.
- **Subagent text:** read as not the session's own; never recorded from the real CLI.

## Alternatives rejected
- An empty conversation in place of a lost one: it hides the loss.
- Removing every `CLAUDE*` variable: it breaks the owner's sign-in and Bash configuration.
- Reading a folder's settings by default: it runs its programs with the owner's authority.

## Consequences
- Codex (ADR 0020) meets the same rules.
- The conversation layer holds a message typed during a turn until `turn_ended`, or offers to interrupt.
- Whatever makes the supervisor reachable must allow-list backends and folders and give `answer_approval` a caller (ADR 0017). The factory only refuses an unknown backend name and a missing folder.
- The owner's settings and hooks slow a one-word turn from about 1 s to 3 to 9 s.
- After a CLI update, run `scripts/record-claude-stream.mjs`, compare with `src-tauri/tests/fixtures/claude/`, and run the ignored tests against the real CLI.
