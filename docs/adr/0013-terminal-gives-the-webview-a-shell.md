# 0013 — The terminal gives the webview a shell; the webview's own content is the boundary

Status: proposed (2026-10-28)

## Context
The terminal (ADR 0006) is a set of Tauri commands the webview calls. A shell is code execution as the user, so any script running in the webview can do anything the user can on this machine.

From the Tauri 2.12.4 source: the app declares no app manifest, so the capability file (`permissions: []`) limits nothing for the app's own pages. A request from a remote origin is rejected for the app's own commands. In development, any page on the dev server's URL counts as local. Tauri's channel-fetch command is exempt from the check, but cannot start or write to a shell. The content-security policy also blocks foreign frames.

Where: `src-tauri/src/pty/`, `src-tauri/src/commands/git.rs`, `git_watch.rs` and `git/review.rs`; checks in `src/config.test.ts`.

## Decisions
1. **Accept that the terminal is a shell.** The webview chooses only a directory and a size, and sends input. The app chooses the shell, and takes no program, arguments or environment from the webview. What is typed is not restricted, because that would be a fake boundary.
2. **The boundary is the webview's own content.** Nothing remote and no untrusted HTML may be rendered, and agent or tool output is shown as text unless it is sanitized first. A cross-site-scripting hole is a remote-code-execution hole. The production policy keeps `script-src 'self'`; the development policy is looser.
3. **A terminal belongs to the page that opened it.** A reload ends that webview's terminals, because nothing could reach them again. Closing a window ends every terminal, which is right for one window only. Sessions are capped at 16.
4. **The git commands read any repository the webview names, and start only git.** They can reveal changed file names and contents, which a shell already can, so the same boundary covers them. Their care is to stop a repository's own configuration from running a program:
   - Hooks, the file-system monitor, external diff and text conversion are off. A submodule is shown only as commits, because a diff inside it would use its own configuration.
   - Paths are literal, come after `--`, and must be relative and inside the repository. An ignored file is refused. Output size and time are limited.
   - Git cannot use the network (`GIT_ALLOW_PROTOCOL=none`), because a partial clone could otherwise start the repository's `core.sshCommand`.
   - The repository's filters are not run by default. A file governed by one (git-lfs, for example) can then be listed as modified, and a notice says so. The owner can trust filters per repository, after a warning that git will run its programs. That choice is keyed by path, so a repository cloned again there keeps it. A compromised webview can set it, but can already start a shell.
   - A watcher belongs to the webview that started it, ends with its page or window, and at most four run at once.
   - The diff review commands compare two commits, so no filter runs. A base must be exactly a local or remote-tracking branch, and a diff is refused if the head has moved since the list was made.
5. **Keep `permissions: []`, add no shell or process plugin, and keep the commands narrow.** `src/config.test.ts` checks this from the source: a tripwire, not a proof.

## Known limits
- `GIT_DIR` and `GIT_WORK_TREE` in the app's own environment are not cleared; the webview cannot set them.
- An untracked file is checked and then read in two steps, so one changed in between can be read.
- A limit that ends git ends what git started too, with gaps: a program that leaves its group on Unix, a descendant started before the job is assigned on Windows, and a job Windows refuses.
- A repository path containing a newline cannot start a watcher (it fails closed).
- Only `pty_spawn` and `git_watch` record an owner. The other terminal commands and `git_unwatch` do not check who owns an id, which is enough for one window and not for several.
- A spawn in flight during a reload can create a session after the page's sessions were ended; it lives until the next reload or window close.

## Not checked
- The remote-origin rule was read from Tauri's source, not exercised. No test uses a foreign origin, a second webview, a hostile page or injected script.
- No test or manual run has closed a window. Ending terminals on reload was seen in the real window.
- A hung git was only stood in for by a sleeping command, a missing git was not exercised, and git older than 2.31 was only simulated.
- The cost of the filter and submodule scans on a very large repository was not measured.

## Alternatives rejected
- **An allowlist of programs or commands:** it blocks real use and gives a false sense of safety.
- **The Tauri shell plugin with a scope:** the same fake boundary, with more surface.
- **Confirming each spawn in the webview:** a compromised script controls the page that would draw the confirmation.
- **No terminal:** the owner wants one, and agent sessions need the PTY (ADR 0005, 0006).

## Consequences
- The security of the terminal is the security of the webview. Every feature that renders content (markdown, diffs, agent messages, file previews) must be reviewed against this ADR.
- A shell can run `ds` and write Dream Studio's database, so the read-only bridge (ADR 0012) and the approval gate (ADR 0007) do not limit a script in the webview. Approving what an agent runs in a terminal is ADR 0007's job.
- Possible later hardening: an app manifest with explicit permissions scoped to the main window, and owner checks on every terminal and watcher command.
