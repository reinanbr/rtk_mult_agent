# rtk_mult_agent — architecture

Facts this design relies on are in [VERIFIED_ASSUMPTIONS.md](VERIFIED_ASSUMPTIONS.md); section
references like (§4) point there.

## 1. Data flow

The diagram shows Claude Code. For Bash, `rma hook codex` calls `rtk hook codex`.
[Codex](https://learn.chatgpt.com/docs/hooks) requires an explicit `allow` with
a replacement command. Without one, rma drops the rewrite before recording the
command or considering the cache. A denial stays in effect. An explicit `ask`
blocks the call because Codex cannot prompt from PreToolUse. Claude's allow
rules and auto-mode handling apply only to [Claude Code](https://code.claude.com/docs/en/hooks).

```
                    ┌──────────────── Claude Code (orchestrator + N subagents, one session_id) ────────────────┐
                    │ SessionStart / SubagentStart      PreToolUse            PostToolUse        SubagentStop    │
                    └───────┬──────────────────────────────┬────────────────────────┬─────────────────┬─────────┘
                            ▼                              ▼                        ▼                 ▼
                      rma hook claude  (one short-lived process per event; fail-open; <5 ms budget excluding rtk)
                            │                              │
                            │                 ┌────────────┴─────────────┐
                            │                 │ `rtk hook claude` (subprocess, same stdin) → RTK's rewrite + decision
                            │                 └────────────┬─────────────┘
                            │                              │ cacheable? → command := `rma exec <ctx> -- <rtk command>`
                            ▼                              ▼
                  ┌───────────────── rma daemon (Unix socket, one per user) ─────────────────┐
                  │ ledger · budgets · invalidation epochs · in-flight table · map cache     │
                  │ SQLite (WAL): ~/.local/share/rtk_mult_agent/rma.db                        │
                  └───────────────────────────────────▲──────────────────────────────────────┘
                                                      │
                                     rma exec (runs INSIDE the agent's Bash shell)
                                     computes key from $PWD + git state → hit: print cached output with header
                                                                        → in flight: wait for the other run
                                                                        → miss: run `sh -c <rtk command>`, tee, store
```

Why the cache lives in `rma exec` rather than in the hook: a PreToolUse hook **cannot return a
result without running the tool** (§3). Only the command Claude Code executes can produce the
output, so on a hit the command we substitute prints the cached bytes. This also gives a correct
`cwd` (the shell's real `$PWD`, §7.3) and computes git state at the moment of execution, not at
hook time.

## 2. Components and crates

| Crate | Kind | Role |
|---|---|---|
| `rma-core` | lib | `AgentId`, `CacheKey`, `LedgerEntry`, `Budget`, config (`config.toml`), allowlist matcher, wire protocol types |
| `rma-daemon` | lib + bin `rmad` | tokio Unix-socket server, SQLite store, in-flight dedup, invalidation, TTL sweeper |
| `rma-hook` | lib | hook event handling: parse payload, call `rtk hook claude`, decide wrap/invalidate/ledger, emit JSON |
| `rma-handoff` | lib | report size check, `SubagentStop` / `SubagentHandback` rewrite request, compact report renderer |
| `rma-map` | lib | deterministic repo map from `git ls-files`, detail degraded to fit `max_chars` |
| `rma-cli` | bin `rtk_mult_agent` **and** short alias bin `rma` | `init/uninstall/doctor/status/gain/map/budget`, plus the hot-path subcommands `hook claude` and `exec` |
| `rma-mcp` | lib, served by `rtk_mult_agent mcp` | stdio MCP server written from scratch (JSON-RPC 2.0), a client of `rmad`: map, findings board, handoff, recall, budget, cached `rtk bulk-read` |
| `rma-proxy` | — | phase 2, design only |
| `rma-collab` | lib, used by `rma chat` | conversations between the user and several agents: messages, shared context, adapters, rounds (§4g) |

**Change from the brief:** `rma-hook` becomes a library used by the CLI binary instead of a
separate tiny binary. Reasons: (a) the rewritten command `rma exec … -- rtk git status` is
executed for every cacheable call, so a short binary name matters and one binary avoids
version skew between hook and exec; (b) RTK uses the same single-binary pattern
(`rtk hook claude`). A Rust binary with no tokio on the hot path starts in ~1 ms; the hook
path is sync std + a blocking socket client, only the daemon uses tokio.

## 3. Identity and storage

- `AgentId = (session_id, agent_id | "main")`, `agent_type` stored alongside (§2).
- Repo identity = `git rev-parse --show-toplevel` (+ worktree path). Non-git directories are never cached.
- SQLite tables (sketch): `ledger`, `cache_entries`, `repo_epochs`, `budgets_state`, `agents`, `seen` (agent ↔ cache entry delivered), `maps`.

## 4. F1 cache: what is cached, key, invalidation (as built in M2)

**Where.** The hook can't return a result, so `PreToolUse` replaces RTK's rewritten command
with `<abs path>/rma exec --session S --agent A --tool-use T [--agent-type X] -- <rtk cmd>`
(rest of RTK's JSON, other `tool_input` fields and its `permissionDecision` kept).
Wrapped only if all hold: RTK rewrote it; RTK's decision is `allow` or unset (RTK already
applied the user's deny/ask rules); a single simple command (`cmdline::parse`: no
operators, `$(…)`, backticks, subshells, heredocs, non-trivial redirects); the logical argv
(leading `rtk` stripped) is on the read-only allowlist with per-command flag checks
(`cmdline::cacheable`); `cwd` is inside a git repo; not `run_in_background`.
`rma exec` re-checks the argv **after shell expansion**.

**Key** (`cachekey::compute`, computed in `rma exec` before *and* after the run):
BLAKE3 over argv, canonical cwd, repo root, an env subset (`LANG`, `LC_*`, `NO_COLOR`,
`COLUMNS`, `TERM`, `TZ`, `HOME`, `PATH`, `GIT_*`, `RTK_*`), stat of the executable and of
RTK's config dir, `git status --porcelain=v2 -z --branch --untracked-files=all`, stat of
every dirty path; plus per input class: *GitState* (all refs, git config stats,
`check-ignore` of path args), *Files* (stat of each path arg), *Listing* (stat of each
entry of the listed dirs), *Recursive* (refuses scopes containing ignored entries or
`.git`, then directory mtimes). Any error → bypass (the command runs, nothing stored).

**Daemon state** (`rma-daemon/src/cache.rs`): per repo an epoch and the writers in
flight; in-flight runs keyed by (scope, key) with their waiters; per (session, agent,
entry) what the agent received; per session a compaction generation. Entries live in
SQLite (`cache_entries`), but are wiped at daemon start because epochs are in memory.

**Rules.**
- Writers: a non-read-only Bash command opens a write window at `PreToolUse` and closes
  it at `PostToolUse(Failure)`, bumping the repo epoch at both. `Edit`/`Write`/
  `NotebookEdit` open/close a window without an epoch bump (the content key sees their
  effect). While any window is open: no serving, no storing. Windows expire after
  `writer_timeout_secs` (lost Post event). A background writer makes the repo volatile
  for `background_volatile_secs`.
- Store only if: exit 0 (or 1 for grep/rg = no match), size ≤ `max_output_bytes`, key
  after run == key before, epoch unchanged and no window opened meanwhile.
- Serve only if: same scope, same key, entry epoch == current epoch, age ≤ `ttl_secs`.
- In-flight dedup: a second identical request waits for the leader (same socket
  connection carries begin/end; if the leader disconnects without `CacheEnd`, waiters
  run the command themselves).
- Never silent: every served result starts with `[rma cache hit: …]`.
- Same-agent pointer (`repeat = "pointer"`): if this agent already received this exact
  entry in the current compaction generation, print a one-line notice instead of the
  output — once; the next identical call gets the full output. Outputs ≤ 300 bytes are
  re-sent (a pointer wouldn't be smaller). `PreCompact` and `SessionStart`
  (compact/clear/resume/fork) reset pointers.
- Scopes: `agent` (only same agent), `session`, `repo` (default; cross-session).
- F1b read dedup (`read_dedup`, default off): `PreToolUse Read` of the same path+range
  with an unchanged stat signature, already delivered to this agent in this generation →
  deny with a factual reason, once.

**Savings accounting.** A cross-agent hit saves command time (`saved_ms`), not tokens —
the receiving agent still reads the output. Tokens are saved only by pointers
(`pointer_saved_bytes`). Both are shown by `gain`, labelled as estimates.

## 4b. F7 session checkpoints

Claude Code already writes each transcript live to `~/.claude/projects/…/<session>.jsonl`
and resumes with `claude --continue` / `--resume`. F7 adds a copy that lives with the
project and survives `cleanupPeriodDays` deletion or a lost `~/.claude`: the hook copies
`transcript_path` / `agent_transcript_path` into `<project>/.rma/sessions/` on
`UserPromptSubmit`, `Stop`, `SubagentStop`, `PreCompact` and `SessionEnd` (append-only
tail copy, atomic rename for full copies, manifest with git HEAD). The hook prints nothing
on these events, so no tokens are spent. In particular, `UserPromptSubmit` stdout would
otherwise be injected into the context. A generated "work summary" would cost model
tokens, so it is deliberately not offered. `restore` never overwrites a longer original.

## 4c. F2 per-agent accounting and F3 budgets (M3)

**Ledger.** One row per Bash and Read call: (session, agent, agent_type, cwd, commands,
Pre/Post time, output bytes the agent received, cache status). Read output size is
`tool_response.file.content` length (else the serialized response), an estimate.

**RTK correlation** (`rma-daemon/src/rtk_history.rs`, run by `gain` before reporting):
RTK's `history.db` has no session/agent column, so a row is attributed to a call only if
exactly one call matches: same cwd, RTK timestamp in [Pre − 1 s, Post + 2 s], and the
program+subcommand words of RTK's `original_cmd` appear in the agent's command. Calls
served by the rma cache are excluded (rtk didn't run) and marked `cached`. A row matching
several calls makes them `ambiguous`, and they're excluded from per-agent RTK numbers.
`gain` reports RTK figures (RTK's own chars/4 estimates) and rma figures (pointer bytes
not re-sent, command time saved by hits) in separate columns/JSON objects.

**Budgets** are on tool *output received*, in estimated tokens (we can't see model
input/output tokens from hooks; see C5). Per agent and per session, soft and hard; 0 = off
(default). The main agent is exempt from per-agent limits unless `apply_to_main`.
- Crossing a level: one-time `additionalContext` notice at PostToolUse (~60 tokens).
- Past soft (adaptive intensity): same-agent repeats become pointers even with
  `repeat = "full"`, and Read dedup turns on for that agent.
- Past hard with `hard_action = "deny"`: PreToolUse deny for Bash and Read with a
  "summarize what you found and finish" reason (rtk is not run). `"warn"` only notifies.
- Limits travel with each request (the hook just loaded the config), so changing them
  needs no daemon restart.

**Upgrades.** If a hook finds an older-protocol `rmad` still running, it asks it to shut
down (using that version's `shutdown`) and starts the new one; otherwise every hook would
fail open until the old daemon's idle timeout.

## 4d. F4 handoff, F5 map, MCP, secrets (M4)

- **F4.** `SubagentStop` can't rewrite the report but `decision: block` makes the subagent
  continue, and its next final message becomes the report (M0 probe). If the report is over
  `max_tokens` + `slack_pct`, block **once** with a rewrite request in fixed sections;
  `stop_hook_active` guarantees the second stop passes. `SubagentHandback` (auto mode) gets a
  PreToolUse deny once per agent, remembered by the daemon (`Once`); without the daemon it
  is never denied.
- **F5.** `git ls-files --cached --others --exclude-standard`, grouped by directory, with
  type counts and key files. Detail drops in steps (file lists → per-directory counts →
  shallow counts → line-boundary cut) to fit `max_chars`. Injected at `SubagentStart`
  (and `SessionStart` with `inject = "all"`), off by default because it costs tokens up front.
- **MCP** (`rtk_mult_agent mcp`). Claude Code shares one MCP connection between the main
  agent and subagents, so the server has no caller identity: tools are repo-scoped, and
  `rma_recall` never returns entries flagged as holding secrets. `rma_bulk_read` puts the
  shared cache in front of `rtk bulk-read` (key: question, each file's canonical path and
  stat, the rtk binary's stat; directories are not cached). It lives in MCP, not in the Bash
  hook, because RTK emits no decision for commands that already start with `rtk`, and rma
  never grants `allow` itself. Verified with Claude Code (tool search → `mcp__rma__rma_map`).
- **Secrets.** Cache entries whose output matches a secret pattern are `private`: served
  only to the producing agent, never handed to waiters, never recalled over MCP. Board
  posts are redacted before storage.
- **Wrap policy (fix).** Claude Code checks permission rules against the rewritten
  command, so the hook wraps only when RTK emitted `allow` or the session bypasses
  permissions; otherwise RTK's output is forwarded unchanged (no cache for that call).

## 4e. Independent sessions and chained commands (M6)

- **One daemon, many sessions.** The socket is per user, so every Claude Code session
  with the hook installed (project install per repo, or `init --global`) talks to the
  same `rmad`. Cache scope `repo` (default) shares between sessions; writer windows and
  epochs are per repo, not per session, so a write in any session blocks and then
  invalidates every session's entries (integration test
  `a_write_in_any_session_invalidates_every_session`).
- **Chained commands.** If a whole line is read-only (`cmdline::is_read_only`), each
  segment that is cacheable on its own gets its own `rma exec`, inserted at the segment's
  byte offset (no re-quoting), so `&& || ; |` keep their meaning. Never wrapped: segments
  reading a pipe (`… | head`: output depends on input), env-prefixed segments, and
  `2>&1` on a pipe producer. A pipe producer runs with `--piped`: hit header on stderr,
  never a pointer (the consumer must see the real bytes). Capture streams (tee): if the
  consumer exits early, rma stops reading, the producer gets SIGPIPE as it would have,
  and the partial run is not stored. One call can hold several segments: the ledger keeps
  the best status per call and counts `cache_segments` / `served_segments` (schema v5).
- **Pointer correctness (fix).** An entry re-stored under the same key keeps its row id,
  but its output can differ after a write the key cannot see. The same-agent "unchanged"
  pointer now requires a hash of the output the agent received to match.
- **Global budget.** `global_daily_soft/hard`: estimated tokens of tool output across all
  sessions and repos in the last 24 hours (rolling). Checked after agent and session
  limits; applies to the main agent too.
- **Shared map.** `rma_map::build_shared` keys the map on root, size limit and `git status
  --porcelain=v2 --branch --untracked-files=all` (which fixes the path list and HEAD), in
  `<data>/maps`. Same repo state → same map text for every session.
- **Content-keyed mode (opt-in, `key_mode = "content"`).** For content-only programs
  (git, rg, grep, cat, head, tail, wc, sed -n, …) with relative arguments: key = argv,
  relative cwd, env, tool stats, HEAD and status entries (branch name only for git
  itself), and a BLAKE3 of every modified/untracked file (up to 64 MiB). Identical
  worktrees share. Freshness uses the epoch of the repo that *produced* the entry, so a
  write in worktree A invalidates what A produced for B. Path mode is unchanged.
- **Handoff (F4) does not apply to independent sessions**: they have no parent to
  report to.

## 4f. Sessions on different repos (M7)

The repo-state cache gives about nothing across different repos: its key contains the
repo. M7 adds only what doesn't depend on the repo.

- **Per-repo ledger (schema v6).** Each ledger row stores the canonical root of the call's
  cwd (`repo`); old rows are filled by the migration. A cwd that no longer exists gets no
  repo (walking up could reach an unrelated outer repo). `gain --by-repo` sums per repo;
  with `--by-agent` it breaks down by repo, session and agent. The global daily budget
  (M6) already spans repos.
- **Dependency-store reads (`[deps]`, on by default).** If every path argument of a read
  (`rg grep cat head tail wc sed -n read diff cmp jq nl cut sort uniq`, and `rtk read` /
  `rtk rg`) resolves inside a dependency store, the key is `rma-key-dep-v1`: argv,
  environment, tool stats and the BLAKE3 of what is read. No repo state and no cwd, so
  sessions in different repos share it. Stores: `$CARGO_HOME/registry/src`,
  `$CARGO_HOME/git/checkouts`, `$GOMODCACHE` (or `$GOPATH/pkg/mod`, `~/go/pkg/mod`), the
  pnpm store, plus `[deps] stores`. Directories are walked in full (≤ 20,000 entries,
  64 MiB) and only inside global stores that are not inside a git repo (rg would apply that
  repo's ignore rules); ancestors' `.gitignore`/`.ignore`/`.rgignore` and
  `RIPGREP_CONFIG_PATH` are in the key. Single files under `vendor`, `node_modules`,
  `third_party` inside a repo are content-keyed too; recursive searches there stay
  repo-keyed (the repo's ignores apply). A command mixing store and repo paths, or `ls`
  (metadata), falls back to the repo key. Entries use the pseudo repo `rma:deps`: repo
  writers don't invalidate them; the content check at every lookup and after every run
  does.
- **Repo-independent commands.** `<tool> --version` / `-V` / `--help` (fixed tool list;
  `-h` excluded because `du -h` etc.) are cached under pseudo repo `rma:external` (key
  `rma-key-ext-v1`): argv, binary, environment prefixes that select a toolchain, cluster,
  daemon, account or registry (`KUBE*`, `DOCKER_*`, `GH_*`, `CARGO_*`, `NODE_*`, …; values
  hashed, never stored as text), the tools' config files (`~/.kube/config`, `KUBECONFIG`,
  docker config, gh hosts, `.npmrc`) and toolchain files in the cwd's ancestors
  (`rust-toolchain*`, `.tool-versions`, `.nvmrc`, `.python-version`, `package.json`,
  `go.mod`, …). Opt-in `[cache] external` prefixes allow external queries in their
  read-only forms only (`docker ps/images/inspect`, `kubectl get/describe` without
  `--watch`, `gh pr|issue|run|release|repo list/view` without `--web`, `gh api` without
  `-X/-f/-F/--input`, `npm view`), for `external_ttl_secs` (30 s); `gh` keys include the
  repo's git config (its remotes pick the GitHub repo). Every hit states its age.
  RTK 1.3.0 rewrites `docker`, `kubectl`, `gh` but **not** `--version`, `--help`,
  `go version` or `npm view`: those get no decision from RTK, so the hook cannot wrap them
  unless the session bypasses permissions (`no-rewrite` in the ledger).
- **Cross-repo API map.** `rma_map::related::detect` finds the local repos a repo depends
  on: Cargo `path` deps (every Cargo.toml in the repo, all dependency tables), Cargo `git`
  deps (Cargo.lock `source = "git+…#commit"` → `$CARGO_HOME/git/checkouts/<repo>-*/<7
  chars>/`, then the package's directory), `go.mod` `replace` with a local path,
  package.json `file:`/`link:`, `workspace:` dependencies resolved through the workspace
  globs (pnpm-workspace.yaml `packages`, package.json `workspaces`; plain paths and
  `dir/*` / `dir/**` as one level), and `[map] related`. Directories inside the repo
  (workspace members in it) are not related repos. `rma_map::api` lists public
  items with their first line and `file:line`: Rust `pub` (not `pub(crate)`), exported
  `macro_rules!`, Go capitalized declarations, JS/TS `export`, Python top-level public
  `def`/`class`; test and example files skipped; files over 512 KiB skipped. It is
  line-based, not a parser: multi-line signatures show their first line, `pub` items in
  private modules are listed, macro-generated items are missed. The map is cached in
  `<data>/maps`, keyed by the dependency's git status (scoped to its directory) plus the
  contents of its changed files, or by the contents of all its sources outside git. MCP
  `rma_deps_map` (no name: the list; `name`: one API map), `rma map --deps`,
  `rma map --api NAME|DIR`; the injected session map lists the related repos.
- **Hit headers** say "another session's identical run" when the producer was another
  session (its agent names mean nothing to the reader).

## 4g. Conversations with several agents (`rma chat`)

Usage, storage layout and privacy: [COLLABORATION.md](COLLABORATION.md). Why it is built
this way:

- **Reused:** `rma_core::{config, paths, redact, transport::new_token}`, account dirs
  (`[collaboration.agents.X] account`), the CLI's styling. **Not the daemon:** a
  conversation is a foreground process, the daemon exits when idle, and its peer mailbox
  drops messages after a day. **Not the hook checkpoints:** they copy one Claude session's
  transcript; a conversation has several agents. Both features work as before.
- **Files with a lock, not SQLite.** `messages.jsonl` and `context.jsonl` are append-only
  and readable without rma. Appends hold an OS lock on `lock`; a line cut short by a crash
  has no newline, so readers skip it and the next writer removes it. `engine.lock` lets
  one process run the agents while others import answers.
- **No loop is possible.** Agents speak only inside an operation the user started. A run
  ends when every agent notes `done`, at the latest after `max_rounds` (never over 20),
  and an agent's question to another waits in the shared
  context for the next round.
- **Independence.** Round 1 shows nothing said after the question, also when an agent is
  retried after the others answered. Independent mode withholds other agents' messages and
  context entries without marking them delivered, so a later mode still sends them.
- **Tokens.** Each agent keeps its own CLI session, and gets only undelivered messages and
  context changes. A lost session, or one past `max_agent_tokens`, restarts from a
  snapshot: open context, last summary, recent messages, ids of the older ones, which the
  agent can ask for with a `need` note.
- **Opinions aren't facts.** Agents record notes in a `<notes>` block. `fact` from an agent
  is filed as an interpretation; the store refuses facts and decisions from anyone but the
  user. A moderator's or summary's notes are ignored except questions.
- **Team mode** (`engine/team.rs`): whose turn it is follows from the messages and the
  board (`Topic::Task` entries moved by `Change::Mark`), so nothing is lost in a crash.
  Agents move the board only with notes, and only as their turn allows: `finished` in a
  work turn, `approve`/`rework` in a review turn for the tasks under review, `achieved` in
  a check. A turn without a verdict counts as no progress.
- **Screen** (`rma-cli/src/chat/screen.rs`): raw input with output processing left on, so the
  rest of the chat prints as usual; the panel is erased before and redrawn after each print,
  all from one thread.
- **Permission questions** (`ask.rs`): `claude --permission-prompt-tool` calls `rma mcp --ask DIR`,
  which exchanges files with the chat in the conversation's private directory.
- **Parallel team work** (`engine/team.rs`): one thread per turn; the scheduler alone moves the
  board, and gives a free agent the next piece of the leading `[parallel]` tasks.
- **Fusion mode** (`engine/fusion.rs`): drafts and criticism are `Kind::Draft` messages
  addressed to nobody, and their notes are not filed, so no agent leans on another's draft.
  The judge runs outside its conversation session.
- **Live activity**: `Adapter::run_live` reads the CLIs' event streams
  (`--output-format stream-json`, `codex exec --json`), redacted and cut to one line.
- **Untrusted replies.** Agents' text goes to the others inside tags it can't close, under
  a rule to judge it and not obey it; it is never run as a command, and control characters
  are removed before printing. Imported answers can't be signed as the user or as an agent
  rma runs, nor be a summary (snapshots rely on those).

## 5. Failure model

Fail-open everywhere: daemon down, socket timeout (50 ms), SQLite error, rtk missing →
`rma hook` emits RTK's output unchanged (or nothing), `rma exec` just runs the command.
A cached result is served only when every key component was computed successfully.

## 6. Changes to the brief required by M0 findings

| # | Brief said | What we found | Proposed change |
|---|---|---|---|
| C1 | "Our tool sits in front: agent hook → rma → rtk" chaining with an existing RTK hook | Parallel hooks race; last `updatedInput` wins (§4) | rma becomes the **only** Bash PreToolUse handler and calls `rtk hook claude` as a subprocess; RTK keeps Read/PostToolUse/SessionStart entries. `init` narrows RTK's entry, `uninstall` restores it, `doctor` detects re-added RTK Bash entries |
| C2 | F1: on a hit "return the RTK-filtered output" | Hooks can't return a result (§3) | Hit served by the substituted command `rma exec`; visible as a rewritten command, like RTK's own |
| C3 | F1 is "highest impact" for tokens | A **cross-agent** hit still puts the full output into agent B's context: it saves wall-clock/CPU, **not tokens**. Tokens are saved only when the **same agent** re-runs a command whose output it already has | Two hit kinds: *cross-agent hit* → full output + header (time saved, counted separately in the ledger); *same-agent repeat* → `[rma: unchanged since your run 40s ago (tool_use …); prefix RMA_FRESH=1 to see it again]`. "Seen" state is reset on compaction for that session. Same-agent repeat mode is configurable (`repeat = "pointer" \| "full"`) |
| C4 | F2 "raw bytes, filtered bytes" per call | We only see RTK's **output**. RTK's `history.db` has per-command raw sizes but no session/agent column (§5) | Ledger stores filtered bytes (exact, ours). Raw bytes: best-effort correlation with RTK's `history.db` row (read-only, by timestamp + command + project path), else `NULL`; reported as "RTK savings (estimated, N% of calls matched)". Alternative needs your decision (see M0 report) |
| C5 | F3 budgets "per agent" | We only see tool **output** going in, not model input/output tokens | Budgets are **tool-output budgets** (bytes→est. tokens). Real spend comes with phase 2 or, maybe, subagent transcripts (§7.5). Soft = `additionalContext`; hard = PreToolUse `deny` for non-allowlisted-cheap commands (both documented) |
| C6 | F4 "rewrite the report" at SubagentStop | SubagentStop can't rewrite; it **can block** and make the subagent redo its report (verified). PostToolUse(Agent) rewrite only works for foreground subagents; background is the default here | Enforce via SubagentStop block (once; `stop_hook_active` guard; reason lists the missing sections / size over cap). Ship agent templates that produce the format up front. Optional `SubagentHandback` PreToolUse deny in auto mode |
| C7 | F5 inject map at session/subagent start | `additionalContext` capped at 10,000 chars | Injected form ≤ 9,000 chars (top-level tree, entry points, test dirs, how to get more); full map via `rma map`  **Status:** the map has per-directory file lists, type counts and key files (manifests, READMEs), not file sizes or exported symbols; symbols are planned with the M7 API map. |
| C8 | Allowlist includes "test runners in read mode, linters, tsc --noEmit" | These depend on env, time, network, caches outside the repo, and many write files (coverage, `.tsbuildinfo`, `target/`) | Default allowlist: git read-only subcommands, `ls`, `cat`/`head`/`tail`/`wc`, `grep`/`rg`, `find` (no `-exec`/`-delete`), `tree`. Test runners/linters/`tsc` are **opt-in** per repo with an explicit `inputs` glob list  **Status (M6): not implemented**: the built-in read-only check still refuses test runners, linters and `tsc`, so they always run uncached. |
| C9 | Install hook | Touches `~/.claude/settings.json` | Default `init` writes **project** `.claude/settings.local.json`; `--global` is opt-in; always `--dry-run` first; backup + byte-exact uninstall |
| C10 | (not in brief) | RTK's SessionStart hook starts `rtk-proxy` when `ANTHROPIC_BASE_URL` is loopback | Phase-2 proxy must not use a loopback URL that RTK would mistake for its own; documented in PROXY_DESIGN.md |
| C11 | Windows out of scope | — | Unchanged; documented |

## 7. Out of scope (M0)

Feature code. Crate names on crates.io (to confirm before any publish). The phase-2 proxy.
