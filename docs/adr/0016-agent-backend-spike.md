# 0016 — Agent backend spike: what Claude's stream-json mode and Codex's app server measured

Status: proposed (2026-11-19).

## Context
ADR 0009 chose long-lived stdio backends (Claude over `stream-json`, Codex over `app-server`) and asked for a spike first: latency, memory, whether hooks run in stream-json mode (a third-party guide said not), and whether the Codex server stays stable. The plan allowed a week; **this is a bounded measurement, not the week**.

Where: `scripts/measure-agent-backends.mjs`, `src/tools/agentSpike.ts`, raw runs in `docs/measurements/2026-11-19-agent-backends.json`. `src/tools/agentBackends.test.ts` holds this record's figures and wording to those runs.

## Method
Claude 2.1.322 (Claude Code) and codex-cli 0.154.0, Node v26.7.0, on the owner's Windows 11 machine and accounts.
- **Each turn is one word** on the cheapest setting (Claude `haiku`, Codex effort `low`), so the figures are for the start and round trip, not for work. The first turn of a Claude session cost between 0.2 and 0.4 cents.
- **Throwaway sessions**, each in a new empty folder. Left behind: rows in Codex's own log database (the review of this record counted 207), and an empty folder per run that Claude makes for its working directory under `~/.claude/projects`, which the script now removes.
- **Codex is started as the native `codex.exe`**, not the npm shim, which adds a process; starting it through the shim was not measured here.
- **The child's environment** is the parent's without the 16 variables that begin with `CLAUDE`, which would make it behave as a child of the parent's session.
- **Times** include the network. **Memory** is the private working set of the whole process tree, idle. For Claude the "2 processes" are `claude.exe` and the `conhost.exe` Windows gives it.
- Cells are lowest / middle / highest (for the warm cells, of the six warm turns of the three runs): a spread, not a distribution. The machine's other load was not recorded. **The record keeps the runs that completed**: the first three Codex runs (the owner's configured model was refused and each waited out its timeout because the script did not yet notice a failed turn), the Codex runs made with `mcp_servers={}` (which did not disable the servers), the first batch of Claude runs (replaced by the batch here, made with the final script), and the probe runs made while the script was written.

## Results

### Claude over stream-json
Times in ms. "Cold" is from process start; "warm" is the second and third turns, from sending.

| settings | runs | start to init | cold first token | warm first token | warm end of turn | memory (MiB) | processes |
|---|---|---|---|---|---|---|---|
| isolated (no user settings, hooks or MCP servers) | 3 | 346 / 363 / 366 | 1072 / 1173 / 1179 | 630 / 684 / 713 | 643 / 693 / 724 | 160.4 / 161.7 / 162.0 | 2 |
| the owner's own settings, every hook switched off | 3 | 483 / 510 / 521 | 1118 / 1120 / 1280 | 568 / 636 / 823 | 575 / 650 / 835 | 180.7 / 181.6 / 182.8 | 2 |
| the owner's own settings, hooks as they are | 3 | 1270 / 1321 / 1514 | 2042 / 2072 / 2271 | 1292 / 1416 / 1870 | 3178 / 3362 / 4652 | 180.0 / 181.0 / 181.4 | 2 |

- **The owner's hooks:** against the same settings with every hook switched off they add about 952 ms to the cold first token, about 780 ms to a warm first token, and about 2713 ms to the end of a warm turn. Some hook runs after the reply, perhaps the Stop hooks: which one was not separated out. The slowest cold turn with the owner's hooks took 31209 ms to end, and the record keeps it. The record has no hook events for the runs with the owner's hooks; the timing shows they ran.
- **The owner's other settings** added no measurable time to the first text: -52 ms cold and -48 ms warm against isolated, inside the spread between runs, and about 20 MiB of memory. Claude's start to init is about 148 ms later than isolated, and the ranges do not overlap, but that time is not added to the first text.
- Differences of a fraction of a second between batches measured at different times are not distinguishable from noise.
- Every process ended by itself within a second of its input closing.

### Hooks in stream-json mode
Each turn asked for one `Bash` command, and in both scenarios the model did attempt the tool. In "deny", the `PreToolUse` hook denied it. One run of each scenario.

| scenario | hooks that ran | the tool ran | the tool result was an error |
|---|---|---|---|
| allow | PostToolUse, PreToolUse, SessionStart, Stop, UserPromptSubmit | yes | no |
| deny | PreToolUse, SessionStart, Stop, UserPromptSubmit | no | yes |

### Codex over `codex app-server`
Times in ms; model `gpt-6-astra`, effort `low`.

| MCP servers | runs | initialize | thread/start | cold first token | warm first token | memory (MiB) | processes | servers started |
|---|---|---|---|---|---|---|---|---|
| no MCP servers | 3 | 64 / 66 / 75 | 168 / 183 / 186 | 3104 / 3703 / 4634 | 1647 / 2410 / 3490 | 71.3 / 71.5 / 77.7 | 2 | 1 ready, 0 failed |
| the owner's 12 MCP servers | 3 | 68 / 69 / 71 | 182 / 187 / 188 | 4983 / 5617 / 6491 | 1720 / 2010 / 4185 | 437.1 / 439.3 / 448.5 | 10 | 9 ready, 4 failed |

The last column includes Codex's own `codex_apps`. The ones that failed to start: cloudflare-mcp, dream-studio, github, magic.

### Codex over half an hour
One session, no MCP servers.

| | |
|---|---|
| minutes the session ran | 30 |
| turns sent (one every 120 seconds) | 15 |
| turns that failed | 0 |
| server still running at the end | yes |
| first token per turn, ms (lowest / middle / highest) | 1528 / 2563 / 6592 |
| memory samples taken | 73 |
| memory after the first two minutes, MiB (lowest / middle / highest) | 48.9 / 56.7 / 58.8 |
| memory at the last sample, MiB | 49.8 |
| highest memory at any sample, MiB (all in the first two minutes) | 126.6 |

Idle memory **rose**: from 48.9 MiB just after the first two minutes to 58.8 MiB at minute 29.6, about 0.19 MiB a minute by a straight-line fit. The last sample, taken at 30.1 minutes, was 49.8 MiB, 9.0 MiB lower than the one before it, for a reason that was not investigated.

## What it shows
1. **Both backends work as ADR 0009 assumed.** Claude answers a second turn in well under a second and stays at about 161.7 MiB idle (isolated). Codex's protocol was checked against the installed CLI's own generated schema.
2. **Hooks do run in Claude's stream-json mode.** All five fired, and a `PreToolUse` hook that denies stops the tool from running. That is a working way to enforce a Deny on Claude (ADR 0007), shown once, and it contradicts the third-party guide for this version in this mode.
3. **The owner's own hooks are a real part of latency**, most of all at the end of a turn. A supervisor that waits for "turn finished" waits for them.
4. **Codex's memory is its MCP servers.** Without them a session is about 71.5 MiB in 2 processes; with the owner's it is about 439.3 MiB in 10 processes, 368 MiB more and about 1914 ms slower to the first token. `mcp_servers={}` does not remove configured servers (seen in a run the record does not keep); each is disabled with `-c mcp_servers.<name>.enabled=false`.
5. **The owner's configured Codex default model is refused for the account.** Every turn on `gpt-6-sol` ended as `turn/completed` with status `failed`, a reason (`model_not_found`) and no text, so a backend that waits only for text hangs. `model/list` gives what the account can use: gpt-6-astra, gpt-5.6-sol, gpt-5.6-terra, gpt-5.6-luna (default `gpt-6-astra`).
6. **Codex stayed up for 30 minutes** and answered all 15 turns, but its idle memory did not hold still: it rose about 10 MiB over the half hour. That is thirty minutes of one idle-ish session: whether the rise continues is not known, and it is not stability over days.
7. **A child CLI must not inherit the parent's `CLAUDE*` variables.** The supervisor builds the environment it gives a backend.

## What it did not measure
- **Work.** A session that has read files and run tools holds more memory and takes longer. ADR 0009's figure of about 2.2 GB for four warm Claude processes is not reproduced or refuted here; four isolated idle sessions would be about four times the Claude figure above, and that is arithmetic, not a measurement.
- **Several sessions at once**, and what a cap on warm sessions should be.
- **Permission prompts answered by the host**, for either CLI; the approval gate (ADR 0007) must be built and tested against them.
- **How a hook fails.** Whether a slow, crashed or unreachable hook lets the tool run was not tested; a gate that fails open would not be a gate.
- **Claude's MCP servers:** none of the owner's 11 configured servers started, and why none started here (a lazy connection, or a setting that was not read) was not investigated.
- **Codex's own hooks**, the effect of failed MCP servers on its start-up, and its npm shim.
- **Claude over a long session**, Codex over days, Codex with an `approvalPolicy` other than `never`, and ACP (ADR 0009's third backend).

## Alternatives
Nothing here argues for a different protocol; ADR 0009's decision stands.

## Consequences
- **Supervisor and approval gate:** build the backend's environment explicitly. Enforce Claude's Deny with a `PreToolUse` hook and test that it fails closed; enforce Codex's with its approval requests. Choose each session's MCP servers on purpose, not by inheriting the owner's. Do not count a Claude turn as finished before its later hooks have, or decide on purpose not to wait.
- **Codex backend:** name a model from `model/list`, and show the owner a failed `turn/completed` as an error, in its own words.
- Sizing a warm-session cap waits for a measurement under work.
