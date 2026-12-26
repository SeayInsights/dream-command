# 0014 — File access for the tree and the editor: the webview reads and writes files in a folder it names

Status: proposed (2026-10-29)

## Context
The file tree and the editor need to list a folder, read a text file and save it: `fs_list`, `fs_read` and `fs_write`. Like the terminal's commands (ADR 0013) they are the app's own, so no capability file governs them; Tauri's default for non-local origins and the content-security policy keep a foreign origin out.

Through them a script in the webview can read and overwrite any text file the user can. The terminal already allows that and more, so they add no reach. They add a second route to the same files, and a place where a careless editor could damage one by accident.

Where: `src-tauri/src/commands/fs.rs`; `src/config.test.ts` holds the boundary to the source.

## Decision
- **Accept it, under ADR 0013's boundary: the webview's own content.** The webview supplies the folder, so it contains mistakes and is not a sandbox, and we do not present it as one. Nothing remote and no untrusted HTML may be rendered; file contents are shown as text, and any later preview must be sanitized first.
- **A path stays inside the folder, checked twice.** The text is checked first: no NUL, absolute path, drive letter or `..`, and on Windows no `:` or reserved device name. The path is then resolved on disk, links and junctions included, and refused if it ends up outside. Anything that is not a regular file or directory is refused before it is opened, because opening a pipe could hold a worker thread for good. A file that is a link cannot be saved over.
- **Only text is read, exactly.** A file that is not valid UTF-8 or has a NUL byte is refused, because saving would write changed bytes back. A byte order mark and CRLF line endings are kept; mixed line endings open read-only. Files over 10 MiB are refused.
- **A save cannot overwrite what it has not seen.** A save names the version it read (size, modified time and hash) and gets a `conflict` if the file on disk differs; the hash catches a rewrite that keeps the size and time. The editor then offers to reload or overwrite, and never overwrites unasked. A save writes a new file beside the old one and renames it over, so a failure leaves the old file whole. It refuses a read-only or missing file and does not create files.
- **A listing is bounded and says what it left out.** One directory per call; `.git`, `node_modules` and `target` are left out unless asked for; at most 5,000 entries are returned, with the total. A directory of more than 100,000 entries is cut and says so, and names that are not text are counted.
- **Only the tab in front has a live editor.** Other tabs keep their text and cursor. This is the memory rule behind ADR 0003 and costs the undo history of a tab switched away from.
- **Failures arrive as `{kind, message}`,** so the webview matches on the kind and not the text.
- **Keep `permissions: []`, add no plugin, and start no program.** The file commands reach no database either.

## Alternatives rejected
- **A dialog plugin to choose a folder:** it adds a plugin and its permissions; a typed path is enough for now.
- **A root held in Rust:** the webview would ask to open it, so it would protect nothing from a script there.
- **Streaming large files:** the editor holds the text in memory; large files are a later decision.
- **Saving in place:** a failure part-way would leave a damaged file. Rename-over costs the old file's hard links, alternate streams, owner and access list; its permissions are kept.

## Known limits
- The inside-the-folder check is made at one moment; a link swapped in after it is not caught.
- A save checks the version again just before the rename, which narrows but does not close the gap in which another program's write can be lost.
- Nothing watches the files: another program's change is found only when a save is refused.
- On Windows a trailing dot or space, or another case, names the same file, so it can be open in two tabs; the second save is a conflict, not a lost write.
- A crash during a save can leave a `.dcmd-*.tmp` file.
- A hard link inside the folder to a file outside it can be read; a save replaces the link and leaves the outside file alone.
- A tab stays marked unsaved after an undo back to the saved text.
- A webview reload loses unsaved edits without a warning.
- There is no way to create, rename or delete a file, or to choose a folder with a window.
- A very large directory is read whole before it is cut, so it costs time and memory in proportion.

Not exercised: macOS, a link swapped in during a call, a crash in the middle of a save, and any attack with injected script. The commands were run in the real Tauri window on Windows, and the Rust tests on Windows and Linux.

## Consequences
The security of the file commands is the security of the webview, as for the terminal. Every feature that renders file content must be reviewed against ADR 0013 and this one.
