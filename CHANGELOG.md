# Changelog

All notable changes to this project are documented here. Format: [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Versions follow [SemVer](https://semver.org/).

## [Unreleased]

## [0.2.25] - 2027-01-01

### Added
- Failed Bash calls of Claude Code show their exit code, read from the `Exit code N` line that
  starts their result.
- `scripts/tui-bench.py --check` fails when the chat flickers, floods the terminal, freezes or
  loses its panel in a resize. CI runs it on Linux; `scripts/test-tui-bench.py` checks the check.

### Fixed
- An agent CLI that fails after it answered no longer makes the next turn fail: the session is
  resumed, with a notice. While the old process may still be running, the session stays blocked.
- Commands of Codex are shown with their own quotes (`echo 'x'` lost the last one), and a `-lc`
  that isn't a shell's (`grep -lc`) is left alone.

### Changed
- The README covers updating, Codex, the chat's keys and commands, speed against RTK,
  troubleshooting and development.

## [0.2.24] - 2027-01-01

### Added
- The chat shows much more of the work, live: whether each step went well (exit code and last line
  of the error if not), lines added and removed, subagents, plans, provider retries with a
  countdown, context size, silence of more than 20 s, and the answer as it is written. Previews
  have secrets and notes removed even when they arrive in pieces, and never reach another agent.
- Messages written while the agents work wait in sight and can be changed (Up) until one is about
  to read them. Unread ones start the next turn; after a stop they return to the box.
- Ctrl+T (all tasks and plans), Ctrl+R (search what you sent), Ctrl+G (your editor), Ctrl+L
  (draw again); `/status`, `/copy [id]`, `/focus`, `/transcript`, `/statusline`.
- `[collaboration.screen]`: `notify` (`off`, `bell`, `desktop`), `reduced_motion`, `status_line`.
- `scripts/tui-bench.py` (what the chat writes to the terminal), `scripts/turn-times.py` (where
  an agent's turn spends its time), `scripts/perf-bench.sh` (cache and hook against RTK).

### Fixed
- The chat no longer flickers. Each key and event erased the panel and drew it again in a second
  write; now only rows that changed are written over, in one write. Per key on average: 967 to 37 bytes,
  200 steps in 2 s: 206 erased screens to none.
- The clock and spinner move while an agent is silent, by writing only those rows.
- Codex no longer shows "PreToolUse hook returned updatedInput without permissionDecision:allow":
  `rma hook codex` now asks RTK's own Codex adapter and keeps only rewrites RTK allowed. A denial
  stands; a question blocks the call, because Codex can't ask at that point.
- Stopped by a signal, rma gives the terminal back in a usable state.

### Changed
- A git status hit at an ordinary Linux checkout root takes two Git processes
  instead of four. Linked worktrees also track the shared and local config.
- An answer is shown when it is complete, not when its CLI has exited: 0.7 s sooner with Claude
  Code 2.1.358 and 0.9 s with codex-cli 0.180.0. The next turn of the same session waits for the
  exit; with work in the background the last answer still counts.
- The team's tasks are one line in the panel; Ctrl+T shows all.
- The shared cache starts fewer git processes for each key, some at the same time: a repeated
  `git status` is now served sooner than RTK runs it again. What makes a key is unchanged, plus
  the configuration of linked worktrees.

## [0.2.23] - 2026-12-31

### Added
- The hook in Codex CLI: `rma init --codex` (and `rma setup`, when Codex is installed) adds rma to
  `~/.codex/hooks.json` for Codex's commands, which then go through RTK's filters and the shared
  cache as Claude Code's do, and asks Codex's app-server to trust it (Codex runs no untrusted
  hook). Codex's calls show as `codex` in `rma gain --by-agent`; `rma doctor` says whether Codex
  runs the hook; `rma uninstall --codex` takes it out. Verified with codex-cli 0.180.0: the
  PreToolUse payload and `updatedInput` answer are Claude Code's.

### Fixed
- An agent that hands another a part (`question @claude: apply the new icon`) gets it done: the
  other takes it up at once, as if the user had called it, instead of the turn ending with the
  user left to pass it on. It is told what the user asked and weighs the part against that;
  three hand-offs at most in a row. Not in debates and teams, where questions are the work.
- A message that gives each agent its part ("codex, the UI; claude, the code") goes to everyone:
  it started with a name, so only that agent answered. A name only mentioned ("compare with
  what claude did") still leaves the message to the one called.
- Codex can build and test: its sandbox may write to the caches of the build tools that exist
  here (Dart/Flutter and its SDK's cache, Gradle, Android, Cargo, Go, npm, `~/.cache`). Flutter's
  tests failed with "Read-only file system".

### Changed
- The chat's panel reads like Codex's and Claude Code's. Each agent at work has a header saying
  what it does (Exploring, Editing, Running, Thinking) with its time and counts, and under it a
  tree of its last steps: what is done in the past tense, reads in a row on one line, what it
  does now with how long it has been at it. The footer has the keys on the left and the state
  on the right; `?` in an empty box lists every key. A turn ends with a rule: "─ claude worked
  for 1m02s · 3 reads · … ─". With Ctrl+O each step is logged as "• Read lib/a.dart".

## [0.2.22] - 2026-12-30

### Added
- A conversation survives its terminal closing. The agents stop with rma instead of working on
  unseen (Linux), each agent's CLI session is kept as soon as it starts, and a turn cut off is
  marked as such. The next `rma chat` or `rma one` in that project offers to go on with it: the run
  resumes, or the agent whose turn was cut off goes on in the same session, where it stopped.
  What was typed in the box and not sent comes back too.

### Fixed
- The terminal closed by itself: the agents' temporary files (builds, APKs, test output) filled
  `/tmp`, which is in memory on many systems, and GNOME Terminal aborts when it cannot write
  there. Each conversation now gives its agents a temporary directory of its own on disk
  (`TMPDIR`, `CLAUDE_CODE_TMPDIR`), emptied when you leave a conversation with nothing half done,
  and after a day for the others. The agents are told to keep their files out of `/tmp`.
- Nothing on the screen could be selected or copied while the agents worked: the panel was
  redrawn four times a second. It is now redrawn only when something happens.

## [0.2.21] - 2026-12-30

### Fixed
- adb, `flutter test` and other commands that need the network or a local port failed in Codex's
  sandbox with nothing said ("could not install *smartsocket* listener: Operation not permitted").
  rma now sees it and asks in the chat whether Codex may use the network and local ports in this
  conversation; yes takes effect from its next turn, no is not asked again. Codex is told that
  such a failure is its sandbox, not the device.
- While Codex ran, the empty `.git` its sandbox leaves in the temporary directory made every path
  under it look like a git repository: the hook wrapped commands there and dependency reads
  were keyed wrongly. A `.git` now counts only as a file or a directory with `HEAD`.

## [0.2.20] - 2026-12-30

### Added
- Chats say which model each agent runs and how hard it thinks: in the header and on every
  message ("claude-opus-5-6 · high effort"), as its CLI reports it where it does. `/model` lists
  them, `/model AGENT NAME` and `/effort AGENT LEVEL` change one in this conversation,
  `--model AGENT=NAME` and `--effort AGENT=LEVEL` from the start (`rma chat`, `rma one`); `model`
  and `effort` in the config stay the lasting choice. Without one, each CLI's own default is shown.

## [0.2.19] - 2026-12-30

### Changed
- Collaborative mode is a chat: all agents answer at once and see each other's replies in the next
  round, instead of one after the other.

### Added
- `rma chat` is a meeting room (`room`, the new default mode): everyone answers at once, in its own
  voice. A request for work goes as in `rma one`: each proposes, they answer each other's
  proposals, one of them says the plan, the tasks are shared out, done in parallel and reviewed,
  all in sight. The other modes stay under `/mode`.
- An agent called by name ("codex, look at this", "@claude …", `/codex …`) answers alone, as in
  its own chat. Called while the others work, it answers at once beside them if it is free; if
  it is in a turn, it reads the message when that turn is over.

### Fixed
- An empty "Tasks 0/0" board appeared above the box outside team work.

## [0.2.18] - 2026-12-30

### Fixed
- `rma mcp` started by hand in a terminal seemed stuck: it waited for JSON-RPC without a word.
  It now says what it is for, how to register it, and exits.

## [0.2.17] - 2026-12-30

### Added
- `rma one`: Claude Code and Codex as one agent. Both think about each message; a question gets
  one answer, work is shared, done, reviewed and reported by one voice.
- A box to write in that stays at the bottom of the terminal while the agents work, with what
  each is doing and for how long. Multi-line paste, history, `/` completion; Ctrl+C stops them.
- `/diff [file]`; Tab completes commands and `@files`; Ctrl+O shows every step; a run ends with
  its time, files changed and tokens.
- Permission questions of Claude Code are put to you in the chat instead of being refused.
- `/allow network`: Codex's commands may use the network and local ports.
- The agents think together before work starts. In `rma one` both look at a request for work at
  the same time and propose what to do, then each answers the other's proposal, and the plan is
  made from that exchange; it is shown as one voice thinking, a few lines from each (`/show <id>`
  for all). In `rma chat` team mode they all propose at the same time and the plan takes the best
  of every proposal.
- The panel shows each agent of the team on its own: its task, its time, its last three steps in
  plain words ("reads lib/a.dart", "runs flutter analyze") and, for one that waits, what it waits
  for. The task being worked on is marked in the list.

### Changed
- A team works in parallel on tasks that touch different files (`parallel = false`: as before).
  A goal of one task takes four turns instead of six.
- Agents asked for work finish and check it instead of starting further improvements, and a
  discussion ends when all that is left waits for the user.
- `--mode fusion` also works on the project. `/think` stays read-only.
- Plans avoid a first task that every other agent has to wait for.

### Fixed
- Text typed while the agents worked was mixed with their output and could be sent half written.
- Long commands in code blocks were broken over lines and could not be copied.
- Replies without text were shown as empty cards; long lists of refused commands are cut.

## [0.2.16] - 2026-12-29

### Added
- `rma chat` team mode: `/team GOAL` (or `--mode team`) for any kind of project. The
  agents plan, examine the plan, share a task board, do the tasks one at a time, review
  each other's work and check the goal, two of them, before it counts as reached. Work can
  be sent back; a blocked task or one whose agent fails goes to another agent; the team
  asks the user when nobody can go on. `/tasks` shows the board. `--turns` and
  `team_max_turns` (60) limit a run; `/resume` continues it.
- Fusion: `/think QUESTION`, `--mode fusion` and the MCP tool `think_together` give one answer
  made of what all agents think. They answer apart, conflicts are argued out first, and a
  dispute that stays open is named. Read-only.
- `rma mcp --team`: ask another agent, or give a goal to the team, from inside Claude Code
  or Codex (`ask_agent`, `team_start`, `team_status`, `team_say`, `team_stop`).
- `/allow RULE`, `--allow` and `allow` in an agent's config: permission rules for Claude Code
  in a chat, where nobody can approve a call.
- The chat shows what each agent is doing while it works: files read, edits, commands.

### Changed
- In a terminal, `rma chat` renders Markdown (headings, lists, tables, code, quotes) and
  marks who speaks by color. Piped output is unchanged.
- An agent's CLI session is renewed by its real size, not by the tokens of all requests
  of a turn, so agents that work on files keep their memory between turns.

### Fixed
- `rma chat` cut an agent's reply where its text mentioned `<notes>`.
- Stopping Codex during a command left empty `.git`, `.agents`, `.codex` and `.aws` folders
  of its sandbox in the project and in `/tmp`; rma now removes them.

## [0.2.15] - 2026-12-29

### Added
- `rma chat`: one conversation between you and several agents (Claude Code, Codex CLI, any
  command, or a chat you paste into by hand). Modes: independent, collaborative, debate,
  directed, moderator. Agents get only what they haven't seen, in their own CLI session.
  Claude Code and Codex work in the project as they do on their own (read, edit, run
  commands, your settings and permission rules), one at a time; `--access read|none`
  reduces that. Files each one changed and calls refused are shown. Agents go on by
  themselves until none has more to add, up to `max_rounds` (8); `--step` waits for
  `/round` instead. History, shared context, checkpoints and export (Markdown,
  JSON) stay on this machine. New crate `rtk-mult-agent-collab`, new `[collaboration]`
  config section. See docs/COLLABORATION.md.

## [0.2.14] - 2026-12-18

### Added
- `rma account`: several Claude accounts on one machine, one per terminal. Each account is
  a `CLAUDE_CONFIG_DIR` with its own sign-in. Settings, instructions, agents, skills,
  plugins and project memory are linked from `~/.claude`. `add`, `list`, `run`, `env`,
  `path`, `remove`. See docs/ACCOUNTS.md.
- Peers: Claude Code sessions message each other, whatever account each uses.
  `rma mcp --peers` (tools `rma_peers`, `rma_send`, `rma_inbox`), `rma peers`,
  `rma send`. Delivery by channel notification (`rma account run --channel`, at once) or
  by hook (next prompt or tool call). New `[peers]` config section.

### Changed
- Daemon protocol v5, database schema v8 (tables `peers`, `messages`). A running older
  daemon is replaced on the next hook, as before.
- Settings writes follow a symlinked `settings.json` instead of replacing the link.

## [0.2.13] - 2026-12-17

### Fixed
- `rma proxy start` (and so the `claude` function from `rma setup`) refused to start after
  an rma update or a config change: the proxy still running from before had another id,
  and was taken for a foreign one ("another rma-proxy … is listening"). When the pid
  `rma proxy start` recorded in this data dir is still an `rma-proxy`, it is now restarted
  with the new binary and config. A proxy from another data dir is still left alone.

## [0.2.12] - 2026-12-17

### Added
- Contract tests against the real RTK (`crates/rma-hook/tests/rtk_contract.rs`,
  `crates/rma-daemon/tests/rtk_history_contract.rs`): the shape of `rtk hook claude`'s
  output, `allow` from user and project rules, chains, ask/deny on the original command,
  bypass mode, no output for commands RTK doesn't rewrite, env prefixes, and the
  history.db columns rma reads. Skipped without `rtk`; `RMA_REQUIRE_RTK=1` makes that a
  failure. A weekly workflow (`rtk-contract.yml`) runs them against RTK's develop branch.

### Fixed
- A deny or ask rule written for RTK's rewritten command (`Bash(rtk git *)`) no longer
  gets lost. RTK checks those rules against the original command only (rtk-ai/rtk#4646);
  rma's wrap, or its `allow` in auto mode, then hid the rewritten form from them. rma now
  leaves such calls alone (`rma gain`: `rule-on-rewrite`).
- `rma init --global` recognises RTK's hook in the forms proposed upstream (rtk-ai/rtk
  #2577, #3483): a quoted path, `rtk.exe` with backslashes, and `"command": "rtk"` with
  `"args": ["hook", "claude"]`. Before, it missed them and both hooks ran on Bash.
  Uninstall restores RTK's hook object as it was (`args`, `timeout`, …).

## [0.2.11] - 2026-12-17

### Added
- Claude Code auto mode (rtk-ai/rtk#4627): `[rtk] auto_mode_rewrites = "allowed-only"`
  (default). A rewrite with no `permissionDecision` loses the server's review and costs a
  local classifier request (1.5–2 s each, billed on API accounts, not in
  `total_cost_usd`). In auto mode rma now allows RTK's rewrite when its own check passes,
  keeps it when an allow rule covers the rewritten command, and otherwise lets the call
  run as Claude sent it. `"all"` keeps every rewrite. `rma gain` reports the skipped ones
  as `auto-unrewritten`.
- `scripts/probe-4627.sh`: reproduces the classifier behaviour per hook answer, including
  a batch effect (a rewrite in a response with parallel calls costs a classifier request
  for an unrewritten sibling that needed review).
- Benchmark: `PERM_MODE=auto` (keeps a debug log per session), `ALLOW` override, the
  `pipes` workload, the `rmaautoall` variant, and `scripts/bench-4627.py` (classifier
  requests, their time and size, their cause, Welch t). A/B (8 rounds, haiku): no
  measurable difference; with the `--allow-reads` rules, undecided rewrites are already
  rare, and the requests left come from the batch effect (README, "Claude Code auto mode").

## [0.2.10] - 2026-12-16

### Changed
- `cache.allow_sed_print` is now on by default: `rg x && sed -n 1,40p f` chains get
  cached without any setting. Set it to `false` to leave them to Claude Code.
- `$(…)` is accepted when its inner line is read-only (`grep x $(git ls-files)`); other
  substitutions stay unsupported.
- `sleep`, `gh run watch` and `curl` without a file-output option count as read-only
  (never cached). Run in the background, they no longer make the repo uncacheable for
  `background_volatile_secs`.

### Fixed
- Windows: two permission tests failed on CI. `/etc/passwd` is not absolute there (no
  drive), so rooted-but-not-absolute paths (`\x`, `C:x`) now count as outside the
  project.
- rma's own permission check accepted `$VAR` and `$(…)` arguments, which can expand to a
  path outside the project. It now leaves any expanding argument to Claude Code.

## [0.2.9] - 2026-12-16

### Added
- `[cache] allow_sed_print` (opt-in, off by default): rma allows a read-only line itself
  when RTK left the decision open and each part is either covered by your allow rules or
  is exactly `sed -n 'N[,M]p' files`, with every path inside the project. No allow rule
  can express that (`Bash(sed -n *)` also matches `sed -n -i …`), and `sed -n` blocked
  125 of the cacheable `not-allowed` chains in a real ledger (`rg x && sed -n 1,40p f`).
- `rma setup --allow-reads` also adds `echo`, `tail`, `cut`, `tr`, `which`, `du`. Run it
  again to get them.

### Fixed
- rma's own permission check refused any argument with a backslash, so every regex
  (`rg "fn \w+\("`) kept a line from being allowed. A backslash is now refused only on
  Windows, where it separates paths. Absolute paths inside the project are accepted.

## [0.2.8] - 2026-12-16

### Changed
- The command parser reads heredocs (`<<EOF`, `<<-EOF`, `<<'EOF'`) and here-strings
  (`<<<word`) instead of giving up on the whole line, and accepts an assignment before
  `&&`/`||`/`|` (`S=/x && rg …`). A heredoc body that would run a command (`$(…)` or a
  backquote, unquoted delimiter) is still refused. A segment fed by a heredoc is never
  cached (its stdin is not in the key), but the rest of the line can be. In a real ledger,
  255 of 348 `unsupported-syntax` calls (`python3 - <<EOF`, `cat > file <<EOF`) are now
  correctly reported as `writes`.
- `rma gain`: `unsupported-syntax` now reads "$( ), subshells or { } groups it can't
  check"; pipes and chains have been supported for a while.

## [0.2.7] - 2026-12-16

### Fixed
- Chains like `cd dir && rg …` or `git diff | jq …` were never cached even after
  `rma setup --allow-reads`: RTK allows a chain only when every part has a rule, and `cd`
  and `jq` had none. `--allow-reads` now adds `Bash(cd *)` and `Bash(jq *)`; run it again
  to get them.
- `rma gain` counted writes (`sed -i … && git commit`, `ssh …`) as `not-allowed` when no
  rule covered them, and so pointed to `--allow-reads`, which can't help them. The hook now
  classifies a call before checking its permission, so they show as `writes`.

## [0.2.6] - 2026-12-16

### Added
- `rma setup --allow-reads` (opt-in): adds allow rules for read-only commands (`git
  status/log/diff/show/ls-files/blame`, `ls`, `tree`, `cat`, `head`, `wc`, `rg`, `grep`) to
  `~/.claude/settings.json`, so RTK returns `allow` and the shared cache can serve them.
  Without allow rules, for example in auto mode, the cache never runs. Rules already present
  are not duplicated; `rma setup --undo` removes only the ones it added (byte-exact restore
  when the file is unchanged). The `rma gain` hint for `not-allowed` now points to it.

### Fixed
- Tests: the real-rtk passthrough test and the `rma-hook` tests read the user's own Claude
  settings, so allow rules on the machine running them made them fail.

## [0.2.5] - 2026-12-16

### Added
- `rma gain`: when the shared cache served nothing, the panel says why. It lists the top
  reasons Bash calls ran uncached (e.g. `not-allowed`: no allow rule covers them) and,
  for `not-allowed`, how to fix it. `--format json` adds `uncached_bash_calls`.

## [0.2.4] - 2026-12-15

### Fixed
- `rma gain`: a Read of an image was counted by the size of its base64 text, so one
  screenshot could show as ~100k tokens. It now counts what the model is billed,
  about width × height / 750 tokens, at most 1600. Rows already in the ledger keep
  the old count.
- `rma gain`: the panel's % and `--by-agent`'s `RTK%` used different bases without saying
  so (7% vs 48% on the same data). The panel now reads "of all tool output", its RTK line
  shows its own % of the raw matched output, and the table footer defines `RTK%`.
- Test `map_tool_and_errors_are_tool_errors` failed, and posted to the real board, on any
  machine running `rmad`; it now checks the no-daemon path only when no daemon answers.

### Added
- `docs/relatory_hisory_version.md`: every bug fixed so far, by version.

## [0.2.3] - 2026-12-15

### Added
- `rma setup`: everything in one command, once per machine. Installs the global hook
  (`init --global`), adds `[proxy] subagent_model = "claude-haiku-5-5"` and
  `subagent_effort = "low"` to the config (keys already set are kept), and adds a
  `claude` shell function (bash, zsh, fish) that starts the proxy and runs Claude Code
  through it. `--dry-run`, `--no-proxy`, `--shell`, and `--undo`, which removes exactly
  the marked lines it added.
- README: "Get started in 3 commands" (install RTK, `cargo install rtk-mult-agent`, `rma setup`).

## [0.2.2] - 2026-12-15

### Added
- Colored terminal output: ✓/✗/! marks in `rma doctor`, colored plan lines in
  `init`/`uninstall`, running/stopped states in `status` and `proxy`, levels in
  `budget`. Colors only on a terminal; off in pipes and files and with `NO_COLOR`,
  forced with `CLICOLOR_FORCE=1`.
- `rma gain` without flags shows a savings panel: tokens saved (RTK filters and the rma
  cache), the share of what the agents would have read, commands and cache hits.
  `--by-agent`, `--by-repo` and `--usage` keep their tables, now with readable numbers
  (`11.9k`, `2.5M`).
- README: "Get started in 5 minutes", four copy-and-paste steps (install, `rma init
  --global`, Haiku subagents through the proxy, `rma gain`). The old "Quick start" is
  now "Command reference".

### Fixed
- Messages named the old `rtk_mult_agent` binary (`doctor`, `sessions`, the race warning
  in `init`); they now say `rma`.

## [0.2.1] - 2026-12-14

### Added
- Benchmark against RTK with a larger orchestrator (Sonnet main agent, multi workload,
  two independent 8-round runs): subagents on Haiku through the proxy
  (`[proxy] subagent_model`) cost 68–70% less than RTK (t −27); with
  `subagent_effort = "low"` as well, 71.8% less (t −41.4). Both ranked first on every
  metric, with the same answer keywords.
- README: headline result, install tutorial (RTK, `cargo install rtk-mult-agent`,
  release binaries, `rma init`, the proxy setup), "How rma saves, compared with RTK".
- CI builds release binaries for Linux, macOS and Windows on every push (artifacts).
- Benchmark: `rmaroutelow` variant; the report prices every request by the model that
  served it (Claude Code prices routed requests at the model it asked for).
- Upstream contribution to RTK: rtk-ai/rtk#5498 (`rtk read --range`, issue #4111),
  open and in review.

### Fixed
- Release workflow: `x86_64-apple-darwin` is built on `macos-latest` (the `macos-13`
  runners are retired and the job never started).

### Published
- 0.2.0 is on crates.io (`rtk-mult-agent` and `rtk-mult-agent-{core,daemon,hook,
  handoff,map,mcp,proxy}`).

## [0.2.0] - 2026-12-14

### Added
- Test runners, linters and type checkers in check-only form are cached (`cargo test`,
  `cargo check`/`clippy`, `go test`/`vet`, `pytest`, `jest`/`vitest`, `eslint`, `ruff check`,
  `mypy`, `tsc --noEmit`, `npm test`, …, also through `npx`/`uv run`/`poetry run`): only
  passing runs are shared; flags that write (`--fix`, `-u`, `--watch`, `-o`, …) are never
  cached. Keys include toolchain binaries, relevant environment and lockfile/venv markers.
- Repo map: total and per-directory sizes, large files, entry points, test locations
  (directories and inline `#[cfg(test)]`), public symbols per file, branch and
  working-tree state; says when the file list is complete.
- `rma-proxy` (phase 2 of docs/PROXY_DESIGN.md): local API proxy for Claude Code
  (`ANTHROPIC_BASE_URL`), streaming pass-through with real `usage` per session, agent and
  repo (`rma gain --usage`); opt-in dedup of identical tool results inside one request;
  opt-in model routing per subagent type. `rma proxy start|stop|status|env`.
- Own permission check: read-only commands RTK doesn't rewrite (`sed -n`, `wc`,
  `npm test`, …) are cached when your Claude Code allow rules already allow them
  (managed, user, project and local settings; deny/ask rules win; paths outside the
  project are never allowed).
- Windows: the daemon listens on loopback TCP with a per-start token; paths use
  `%APPDATA%`/`%LOCALAPPDATA%`. Content-keyed sharing stays Unix-only.
- Packaging: crates.io packages `rtk-mult-agent` (CLI: `rma`, `rmad`, `rma-proxy`,
  `rtk_mult_agent`) and `rtk-mult-agent-{core,daemon,hook,handoff,map,mcp,proxy}`.
- CI on Linux, macOS and Windows; `cargo publish --dry-run`; release workflow with
  binaries for Linux (x86_64, aarch64), macOS (arm64, x86_64) and Windows (x86_64).
- Benchmark: comparison configs for other tools (claude-token-efficient, squeez, lean-ctx,
  tokenade) installed per clone from a throwaway HOME (`scripts/bench-competitors.sh`),
  `rmaproxy` config, all-agent token totals and context sizes from transcripts, rankings.

- `git ls-files` (pathspecs only) printed straight to the agent is grouped by directory:
  lossless, only when shorter, never inside a pipe.
- Start-of-agent note for subagents (`[guidance]`; main agent opt-in with `main = true`)
  and a one-line orientation (branch, working-tree state, top-level layout).
- Proxy P5b `subagent_model` (every subagent request, from the first, by Claude Code's
  `x-claude-code-agent-id` header) and P6 `subagent_effort` (lowers `output_config.effort`
  for subagents only); subagent usage attributed from the header.
- Benchmark: `rma` variants (`rmamap`, `rmafull`, `rmanoguide`, `rmaproxy`, `rmaeffort`,
  `rmaroute`), `scripts/bench-watch.sh`, Welch-t comparisons; results vs RTK in README.
- `docs/NEXT_STEPS.md`: state and a prompt to continue.
- Benchmark: Sonnet orchestrator with subagents on Haiku through the proxy
  (`subagent_model`) cost 67.8% less than RTK (t −25.8, 8 rounds) and ranked first on
  every metric; adding `subagent_effort = "low"`: −71.8%. The report prices each
  request by the model that served it.

### Changed
- Cache-hit header shortened to `[rma cache hit: agent a512a536, 3s ago]`.
- Repo map injection stays off by default (measured: costs more than it saves).

### Fixed
- `rma proxy start` reused any rma-proxy answering on the port, including a stale one
  from another data dir running an older binary; the health endpoint now carries an
  instance id and only our own proxy is reused.
- A finished wrapped command chain (`rma exec … -- a && rma exec … -- b`) was taken for a
  write: its PostToolUse bumped the repo epoch and discarded the cache, so other agents
  never got a hit from chained calls (found by the benchmark: 0 of 31 segments served).
- RTK history correlation compares canonical paths (macOS `/var` → `/private/var`).

### Older (unreleased before 0.2.0)

### Added
- M7: `gain --by-repo` (ledger schema v6 stores the repo of each call).
- M7: reads inside dependency stores (Cargo registry/git checkouts, Go module cache, pnpm
  store, configured; single vendored files) are keyed by the content read, shared across
  repos (`[deps]`).
- M7: repo-independent cache for `--version`/`--help` and opt-in external queries
  (`docker ps`, `kubectl get`, `gh pr list`, `npm view`, …; `[cache] external`, 30 s TTL).
- M7: cross-repo API maps of the local repos a repo depends on (Cargo path/git deps,
  go.mod replace, package.json file:/link:/workspace:, `[map] related`): MCP `rma_deps_map`,
  `rma map --deps` / `--api`; the injected map lists related repos.
- M7: benchmark workload `repos` (N sessions in N different repos sharing a dependency),
  reported separately.
- M6: read-only chained commands are cached segment by segment (`a && b | head`), with
  `--piped` producers (header on stderr, no pointer) and streaming capture that keeps
  SIGPIPE semantics; strict `sed -n '<range>p'` is cacheable.
- M6: global budget across all sessions and repos (`global_daily_soft/hard`, rolling 24 h).
- M6: repo map shared by every session on the same repo state (`<data>/maps`).
- M6: opt-in `key_mode = "content"`: identical git worktrees share cache results.
- M6: benchmark workload with N independent sessions on the same repo; hit rate per
  workload.
- M6: ledger schema v5 (`cache_segments`, `served_segments`); `gain` JSON exposes them.

### Fixed
- M7: a cache hit produced by another session no longer names that session's agent ("the
  main agent's identical run"); it says "another session's identical run".
- M6: the same-agent "unchanged" pointer could be wrong after an entry was re-stored under
  the same key with different output (a write the key can't see); it now compares a hash
  of the output itself.

### Added (M5)
- M5: reproducible benchmark (`scripts/bench.sh`, `bench-lib.sh`, `bench-report.py`):
  no tools / RTK / RTK + rma, single- and multi-agent workloads, N runs, cost caps;
  first results in `bench/` (no measurable savings on small tasks; reasons in README).
- M5: `docs/PROXY_DESIGN.md` (phase-2 API proxy, design only).
- M5: the ledger records why a Bash call was not wrapped (`writes`, `not-allowed`,
  `no-rewrite`, `not-cacheable`, …) in `cache_note`.
- M5: `scripts/probe-m5.sh` (map injection and handoff, verified live).

### Fixed (M5)
- Unix socket paths longer than `sun_path` made `rmad` fail to bind and every hook fail
  open silently; long paths now map to a private short directory. Fatal `rmad` errors are
  logged.

### Added (earlier milestones)
- M0: `docs/VERIFIED_ASSUMPTIONS.md` (Claude Code hook events, payloads and capabilities;
  RTK hook, rewrite, tracking and licensing), with sanitized recorded payloads from
  Claude Code 2.1.345 and `scripts/probe-hooks.sh` to re-verify them.
- M0: `docs/ARCHITECTURE.md`, including the required changes to the original brief.
- `docs/STRATEGY.md`: RTK's techniques and comparable tools mapped to multi-agent waste;
  single-channel vs multi-channel modes; MCP server design.
- M1: Cargo workspace (`rma-core`, `rma-daemon`, `rma-hook`, `rma-cli`; `rma-handoff` and
  `rma-map` placeholders).
- M1: `rmad` daemon (Unix socket, line-delimited JSON protocol v1, SQLite ledger in WAL
  mode, single instance via file lock, idle shutdown, retention pruning).
- M1: `rma hook claude`: pure passthrough to `rtk hook claude` (stdout, stderr and exit
  code forwarded unchanged) plus a per-agent ledger of Bash calls. Fails open.
- M1: `init` / `uninstall` (project `.claude/settings.local.json` by default, `--global`
  opt-in, `--dry-run`, byte-exact restore or surgical removal), `doctor`, `status`,
  `gain` (table / JSON), `daemon start|stop|restart|status`.
- M2: shared cross-agent cache for read-only Bash commands (`rma exec` wrapper inserted by
  the hook after RTK's rewrite): content-based key computed before and after each run,
  repo epochs and write windows (Bash writers, Edit/Write/NotebookEdit), TTL, in-flight
  dedup, `[rma cache hit: …]` header on every served result, same-agent "unchanged"
  pointer (once, reset on compaction), scopes agent/session/repo.
- M2: F1b same-agent Read dedup (`cache.read_dedup`, off by default).
- M2: `gain` shows cache-served calls, pointer-saved bytes and command time saved.
- M2: `init` installs `PreToolUse`/`PostToolUse`/`PostToolUseFailure` for
  `Bash|Edit|Write|NotebookEdit|Read`, plus `PreCompact` and `SessionStart`; upgrades
  M1 entries in place. Daemon protocol and DB schema v2.
- F7: session checkpoints (`[checkpoint] enabled`, off by default): on
  `UserPromptSubmit`/`Stop`/`SubagentStop`/`PreCompact`/`SessionEnd` the hook copies the
  session and subagent transcripts into `<project>/.rma/sessions/` (incremental, atomic,
  `.gitignore` = `*`), printing nothing, so it costs no tokens. `sessions` lists them;
  `restore` puts a lost transcript back for `claude --resume`.
- M3: `gain` (totals) and `gain --by-agent`, table or `--format json`, with RTK savings
  (from RTK's history.db, read-only, attributed only on a unique match) and rma savings
  (pointer bytes, command time) kept separate. Read calls are now in the ledger.
- M3: F3 budgets on tool output per agent and per session (soft notice once, adaptive
  intensity past soft, PreToolUse deny past hard or warn-only), `budget` command.
- M3: hooks replace an older-protocol `rmad` left running after an upgrade. Protocol v3,
  DB schema v3.
- M4: F4 handoff compression (SubagentStop block once, SubagentHandback deny once),
  F5 shared repo map (`map` command, optional injection at SubagentStart/SessionStart),
  `mcp` stdio server (rma_map, rma_board_post/query, rma_handoff, rma_recall, rma_budget,
  rma_bulk_read with a shared cache), secret detection (private cache entries, redacted
  board). DB schema v4.
- Fix: wrap only when RTK allowed the call or permissions are bypassed (permission rules
  are checked against the rewritten command).
- CI: fmt, clippy `-D warnings`, tests on Linux and macOS (integration tests use `rtk-oss`
  when available).
