# 0015 — The audit log is Dream Command's own, hash-chained, and read by an Audit page

Status: proposed (2026-11-19).

## Context
ADR 0007 sends every approval decision to a hash-chained audit log, and the workspace spec (FR-009, SC-003) requires that deleting a middle record makes the chain check fail. ADR 0012 item 4 left open where the chain is stored. On 2026-11-17 the owner decided that it is Dream Command's own, so that it works with Dream Studio absent; Dream Studio may add detail by reference. This record settles item 4 that way and fixes the format. The approval gate (ADR 0019) is the writer.

Where: `src-tauri/src/commands/audit_log.rs`, `src/components/AuditLogPanel/`.

## Decision
1. **A file in the app's own data directory,** `audit/audit.jsonl`: one JSON object per line, UTF-8, each line ending with `\n`. The webview does not choose the path; the read command takes only a search text.
2. **The record** has `seq` (from 0, no gap), `at` (RFC 3339 UTC, as the writer gives it), `who`, `what`, `scope`, `decision` (allow, ask, deny or null), `detail` (or null), `prev` (the previous hash; zeros for the first) and `hash`. A field over 16,384 characters is refused, not cut. A line with any other field is not a record.
3. **The hash** is SHA-256 over the tag `dream-command-audit-v1` and a line ending, then `seq` as decimal text and the other fields in the order above up to `prev`. Each is preceded by its length in bytes (eight bytes, big-endian), so no field can run into the next. An absent decision or detail is eight 0xFF bytes, so absent differs from empty. The tests' expected values come from an independent script (`known_answer.py`).
4. **The check** reads the whole file and finds the first break: a line that is not a record, a last line with no line ending, a `seq` that is not the next number, a `prev` that is not the hash before it, or a hash that does not match the record. Only records before the first break are vouched for. Later ones are shown as not verified, because hiding them would hide what was done.
5. **Writing** goes through `append_many`, which no command calls. It checks the log first and refuses to add to one that does not verify, because a record chained onto a broken chain would look like part of it. It refuses a required field that is empty, a field that is too long, and a write that would pass the size limit. It writes whole lines at once and syncs the file.
6. **Reading** is the command `audit_log_read(query)`: matching records, newest first, at most 500, with the totals and the check of the whole log whatever matched. The search text is literal, ignores case and is at most 200 characters. A log over 64 MiB is an error, never a verified beginning of one.
7. **The Audit page** shows the chain check first, in words and never in colour alone, then the records as text. A broken chain says where and why. An empty log, a log with no readable record and an unreadable log are told apart. A failed refresh keeps the last list and says it is out of date.

## Alternatives rejected
- **Records in Dream Studio's database (ADR 0012):** the log would depend on Dream Studio being installed and on every write being confirmed. It stays possible as an anchor (below).
- **A SQLite database of Dream Command's own:** a second database to open, migrate and corrupt, for a log that is only appended to and read whole. A plain file is easier to trust and hand over.
- **Signing each record:** the same user can use the app's key to rewrite the log, so it adds a key to protect and no protection.

## Known limits
- **The chain does not show that the newest records were removed.** It shows removal from the middle, changes and reordering, up to the first break. The page says so whenever the check passes (`newestRecordsChecked` is false).
- **It is not a signature.** Someone who can write the file can rewrite the whole log with a chain that verifies. It is evidence against accident and careless edits.
- **A script in the webview can rewrite it,** through the file commands or the terminal (ADR 0013 and 0014), and the page would say the chain is verified. The webview boundary promises only that the page's read command writes nothing and no command appends. The page says it cannot show whether the whole log was rewritten.
- A copy of the newest hash kept where the webview cannot write, for example in Dream Studio, would close these gaps. It is not built.
- **The chain vouches for the values, not the bytes:** spacing inside a line can change without a break.
- **Nothing here redacts.** Keeping secrets out is the writer's job (ADR 0007), and the page shows every field.
- **An unfinished record stops all writing** until the owner repairs the log. ADR 0019 defines the repair, which keeps what it sets aside and records itself in the chain.
- The folder is not synced, so the first record can be lost to a power cut.
- Two programs writing at once are not handled. A read during a write can show an unfinished last record that the next read does not.
- File permissions are the operating system's: the log is as private as the user's application data directory.

## Consequences
- Every write reads and checks the whole log, so its cost grows with the log, up to 64 MiB.
- A view of 500 records with every field at its limit is tens of megabytes, so writers keep fields short. `append_split` writes a longer detail as numbered records (ADR 0019).
