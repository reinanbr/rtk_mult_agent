# Savings strategy: from one agent to many

How RTK saves tokens, what comparable tools do, where multi-agent runs waste tokens that
none of them touch, and how `rtk_mult_agent` (rma) and an MCP server address that.
Facts about Claude Code and RTK are in [VERIFIED_ASSUMPTIONS.md](VERIFIED_ASSUMPTIONS.md).
Research date: 2026-12-11. **We take ideas, not code.** Nothing below is copied from any
project. Where a project has non-permissive parts, that is noted.

## 1. Where tokens go when many agents run

| # | Waste | Paid by | Covered by RTK? |
|---|---|---|---|
| W1 | Verbose tool output (logs, diffs, test runs) | every call | **yes**, per call (filters) |
| W2 | The **same** output delivered again to the **same** agent (re-runs `git status`, re-reads a file) | that agent, every repeat | no |
| W3 | The same command **executed** by several agents | wall-clock, CPU, rate limits | no |
| W4 | Every subagent **re-discovers** the repo (tree, entry points, conventions) | each subagent, first turns | no |
| W5 | Long subagent **reports** pasted into the orchestrator's context | orchestrator, for the rest of the session | no |
| W6 | Fixed **per-agent overhead**: system prompt, CLAUDE.md, rules files, tool/MCP definitions | every subagent spawn | no (RTK's own awareness text adds to it) |
| W7 | **Prompt-cache misses**: subagents don't read the parent's cache; 5-min TTL by default | each subagent request | no |
| W8 | Nobody knows **which agent** burns tokens; no limits | — | `rtk gain` is per command, not per agent |

## 2. Two modes: single-channel and multi-channel

The same binary serves both. What changes is **who shares state**, set by `cache.scope`:

| Mode | `scope` | Who shares | Savings available |
|---|---|---|---|
| **Single-channel** (one agent) | `agent` | nobody | W1 via RTK; W2 (repeat pointers, read dedup); recall store; budgets |
| **Multi-channel, one session** (orchestrator + subagents) | `session` | all agents of a session | + W3 in-flight dedup and cross-agent cache, W4 shared map, W5 handoff, W8 per-agent ledger |
| **Multi-channel, many sessions** (several terminals or worktrees on one repo) | `repo` | every session on the same repo + HEAD + dirty state | + reuse across sessions (a second terminal gets the map and cache warm) |

The daemon is per user and keyed by repo, so `repo` scope needs nothing extra. The cache key
always contains the repo state (§4.1 of ARCHITECTURE.md), which makes cross-session sharing safe.

**An honest constraint:** a pointer such as "unchanged since your last run" is only valid for
the **same** agent, because only that agent has the earlier output in its context. A
cross-agent hit must deliver the content. The saving there is execution time (W3), not
tokens. Cross-agent **token** savings come from things that replace content with a smaller
artifact *built once*: the map (W4), shared delegated summaries (§3, R5), the findings
board (§5), and handoffs (W5).

## 3. RTK's techniques and their multi-agent analogue

| RTK technique (licence side) | What it does | State | rma analogue |
|---|---|---|---|
| R1 Per-command filters + TOML filters (Apache, `src/`) | stats extraction, grouping, failure-only, tree compaction; claims 60–99% per command | per call | **Reuse as is**, by calling `rtk hook claude`. Never reimplement |
| R2 Never-worse guard (Apache) | filtered output is never larger than raw | per call | Same rule for everything rma emits: a header or pointer must be smaller than what it replaces, otherwise send the content |
| R3 Recall store / tee (Apache) | full output kept in `recall.db` (sha256(cmd∖0content)), hint `[full output: rtk recall <hash>]` | machine-global by accident, no agent column, eviction is global | **Shared recall index**: rma records `(agent, recall hash, cmd, repo)` so `rma recall` can say who produced an output and when. Per-scope quotas so one agent can't evict another's entries |
| R4 PostToolUse posthook (Apache adapter → BUSL engine) | rewrites output after the tool ran; also Read format conversion | per call, stateless | rma emits **nothing** on PostToolUse in M1–M2 so it never races RTK's posthook. Read dedup (§6, F1b) uses PreToolUse instead |
| R5 Delegation `bulk-read`/`code-write`/digest (engine, BUSL) | a cheaper model reads/writes; the agent sees only the answer | **no cache**: 10 agents asking about the same file pay 10 worker calls | **Single-flight + shared result cache** around `rtk bulk-read`: key = (task, question, file content hashes). Concurrent identical requests wait for one run. We call the `rtk` binary; no engine code |
| R6 Engine methods dedup/cap/progress/toon (BUSL) | within one output block only; cross-distance dedup rejected on purpose | per block | Not reimplemented (BUSL). Cross-**call** dedup is ours (W2) |
| R7 Awareness directives (Apache text) | ~8 lines in CLAUDE.md, present every turn | per agent, every turn | Per-role injection at `SubagentStart` (only what that role needs) instead of a global file every subagent pays for (W6) |
| R8 `rtk gain`, `discover` (Apache) | per-command savings, missed rewrites | per user | `gain --by-agent`, with RTK savings and rma savings kept separate (no double counting) |
| R9 Proxy normalize / CCR (BUSL, not used) | cache-stable compression of API traffic | per daemon | Phase 2 own proxy (PROXY_DESIGN.md). The "cache-stable transforms only" rule is a principle we keep |

## 4. Ideas from comparable tools

Sources: tokenade (github.com/pi-infected/tokenade), squeez (claudioemmanuel/squeez),
lean-ctx (yvgude/lean-ctx), caveman (JuliusBrussee/caveman), claude-token-efficient
(drona23/claude-token-efficient), edgee (edgee-ai/edgee). None of them has a shared
**multi-agent** cache or per-agent budgets. They are single-agent, multi-tool.

**Adopt (as ideas, ranked):**
1. **Retrievable folds** (tokenade `expand-ref`): anything rma shortens carries an id to get the full content back. We already have this through RTK's recall. rma's pointers name the id too.
2. **Read cache with "unchanged" replies**, keyed by content hash and not by agent alone (squeez, lean-ctx, tokenade). We add the safety they don't document: same agent only, and reset on compaction.
3. **Per-agent and per-spawn accounting from measurements** (squeez SubagentStop, edgee stats). Avoid squeez's fixed ~200K tokens per spawn estimate.
4. **Adaptive intensity near a budget** (squeez): past the soft limit, switch the agent to tighter modes (pointer-only repeats, smaller map) before the hard stop.
5. **Honest benchmarks** (caveman: N tasks, a confidence interval, cost from real usage; squeez: publishes 0%-gain scenarios). Our bench/ follows this.
6. **Secret redaction before anything enters the shared store** (tokenade, lean-ctx). Shared caches widen who sees an output, so this matters more for us.
7. **Structured handoff bus** (lean-ctx `ctx_handoff`, experimental there). Ours goes through MCP plus enforcement (§5).

**Their published claims (not our measurements):** squeez reports 91.2% from a chars/4
replay; caveman 42.9% through its proxy; tokenade "39% cheaper"; claude-token-efficient
measured itself at about 4% for haiku. Three of these tools wrote outside the sandbox we
gave them when we tried to benchmark them (README, "Lessons learned while benchmarking"),
so we don't run them on a developer machine any more.

**Avoid:**
- Lossy rewriting of `Read` results without proving `Edit` still works. RTK itself adds a "re-read before Edit" note when it converts a Read.
- Folding old tool output mid-conversation (caveman trim-2): it changes the prefix and kills the prompt cache.
- A rules-heavy CLAUDE.md as the main lever (claude-token-efficient: 4–12% measured, N=5). Every subagent pays for it (W6).
- An API proxy as the default (needs an API key, and OAuth Pro/Max doesn't work with a custom base URL per lean-ctx). It stays an opt-in phase 2.
- Marketing numbers (−90%, "up to 50%") based on chars/4 replays. We only report measured numbers.
- Licence: lean-ctx's `ee/` and `sdk/` dirs are **not** Apache-2.0, and edgee's gateway isn't in its repo. We take nothing from either beyond public ideas.

## 5. How MCP helps (and where it doesn't)

Verified facts (Claude Code docs, 2026-12-11):
- An MCP server referenced by name in a subagent **shares the parent session's connection**. Inline servers in agent frontmatter are connected per subagent.
- **Tool search is on by default**: at session start only tool **names** and server **instructions** load, and definitions load on demand. Instructions and upfront descriptions are cut at 4,096 chars.
- Results over `MAX_MCP_OUTPUT_TOKENS` (25,000) are saved to a file. Text over 50,000 chars is always saved to a file.
- Hooks can call MCP tools directly (`type: "mcp_tool"`). There is a `mcp__server__tool` matcher on Pre/PostToolUse.
- With tool search, adding or removing tools mid-session **doesn't break the prompt cache**. With tools loaded upfront, it does.
- Channels (server push) need `--channels` and aren't documented for subagents. **We don't depend on them.**

**Design: `rma-mcp`, a thin stdio server that is a client of `rmad`.** All state lives in the
daemon, so the server is stateless and every session and subagent sees the same data
(multi-channel for free). Tools, kept few with keyword-rich names, short results and an
instructions string under 300 chars:

| Tool | What it returns | Waste addressed |
|---|---|---|
| `rma_map(path?, depth?)` | compact repo map for HEAD + dirty state (built once, shared) | W4 |
| `rma_board_post(topic, fact, files[])` / `rma_board_query(topic? \| files?)` | short facts other agents learned ("auth lives in src/auth/, tokens in session.rs:40"), invalidated when the cited files change | W4, W2 across agents |
| `rma_handoff(summary, files_touched[], decisions[], open_issues[], next_steps[])` | validates the schema and size cap, stores the report, returns an id; the subagent's final message can be just "handoff <id>: one-line summary" | W5 |
| `rma_recall(id, lines?, grep?)` | a slice of a stored output or handoff | W2, W5 (fetch only the needed part) |
| `rma_budget()` | this agent's spend and remaining budget | W8 |

Why not route commands through MCP (an `rma_run` tool)? The output would still land in the
context. Agents default to Bash. Bash is already intercepted by hooks, and MCP results don't
pass through RTK's Bash filters. **MCP is for things Bash can't give: shared state.** Hooks
stay the enforcement layer:
- `SubagentStart` injects ≤ 9,000 chars (map summary plus the agent's role notes).
- `SubagentStop` blocks once if no valid handoff was posted.
- In auto mode, `PreToolUse` on `SubagentHandback` denies an over-cap report.

**Faster delivery as well as fewer tokens:** in-flight dedup means parallel agents don't wait
on duplicate test or lint runs. The shared map and board cut each subagent's exploration
turns. Fewer turns save both time and tokens. Each claim is measured in bench/ before it goes
in the README.

**Cost of the MCP server itself:** with tool search, each agent pays only for 5 tool names
plus the instructions string, about 100 tokens (to be measured). Definitions load only when
an agent searches for them. Subagents that never need the server can drop it with
`disallowedTools: mcp__rma__*`.

**Licence:** a Rust MCP SDK must be MIT or Apache-2.0 (check at M4). Otherwise we write the
small JSON-RPC stdio loop ourselves.

## 6. Feature list after this research

Changes against the brief are marked **new**. Each needs your OK at its milestone.

- **M2, F1 cache:** as in ARCHITECTURE.md §4, plus `scope = agent|session|repo`, same-agent repeat pointers, never-worse rule.
- **M2, F1b read dedup (new):** a same-agent re-read of an unchanged file (path + size + mtime + content hash, same offset/limit, no compaction since) gets a short "unchanged since your read at T" instead of the content. Default off until bench shows `Edit` keeps working.
- **M3, F2/F3:** `gain --by-agent` (RTK savings vs rma savings kept separate, raw bytes from RTK's history.db), budgets with adaptive intensity (**new**, idea 4).
- **M4, F4/F5 + MCP (new):** `rma-mcp` crate with map/board/handoff/recall/budget. SubagentStop enforcement. Secret redaction for shared entries (**new**, idea 6).
- **M4+, R5 shared delegation (new):** single-flight + cache around `rtk bulk-read`, only when the user's RTK has a delegation upstream configured.
- **M5:** bench (no tools / RTK / RTK + rma, single- and multi-channel scenarios, real `usage` where available, N > 1 runs), docs, PROXY_DESIGN.md.

## 7. Independent concurrent sessions (addendum, M6–M7)

Several Claude Code terminals open at once share one `rmad` per user (the socket lives in
the per-user runtime dir), so the daemon already sees every session. Each session needs
the hook installed: project install per repo, or `rma init --global` (opt-in; it narrows
RTK's entry, keeps a backup and uninstalls exactly). Only Claude Code is supported;
Codex and Cursor have hook systems but are not verified, so nothing is claimed for them.

What carries over from subagents, and what doesn't:

| Mechanism | Subagents of one session | Independent sessions, same repo | Different repos |
|---|---|---|---|
| Command cache (scope `repo`) | yes | yes, same key = same repo state | ~none: the key includes the repo; dependency-store reads and repo-independent commands are keyed without it (M7) |
| Invalidation | global per repo | global per repo (epochs are not per session) | n/a |
| Same-agent pointer | yes | per agent of each session | per agent |
| Handoff compression (F4) | yes | **does not apply**: independent sessions don't report to a parent | does not apply |
| Repo map (F5) | yes | shared when the repo state is the same (M6) | API map of dependency repos, shared (M7) |
| Ledger / budgets | per agent and session | + global (daily) budget (M6) | + per-repo breakdown (M7) |

**M6, same repo (done; see ARCHITECTURE §4e).** Global daily budget across sessions; a test that a write in one session
invalidates the other sessions' entries; a shared map cache keyed by repo state; an opt-in
`content` key mode so identical git worktrees (same HEAD and the same dirty contents) share
results; a benchmark scenario with N independent sessions, its hit rate reported apart.

Key modes and their risks (as built, `[cache] key_mode`):
- `path` (default): the key includes the absolute cwd and repo root. Two worktrees never
  share. Safe, and loses nothing when paths appear in the output.
- `content` (opt-in): the key uses HEAD plus a hash of the dirty and untracked *contents*
  in place of absolute paths. Risks: outputs that embed absolute paths (errors, `pwd`,
  `rg` with absolute arguments) would show the other worktree's path, so content mode only
  covers programs whose output depends on contents (git, rg, grep, cat, head, tail, wc,
  sed -n, …) with relative arguments; `ls`, `find`, `stat`, `du` (mtimes, sizes, inodes)
  stay path-keyed. Ignored files differ between worktrees and aren't hashed: rg and git
  ignore them, and explicit ignored paths are refused as in path mode. Hashing modified
  files costs time (capped at 64 MiB per key, else no caching).

**M7, different repos (done; see ARCHITECTURE §4f).** The repo-state cache gives about
nothing here, and the docs and benchmark say so. Built:
- Content-addressed cache for reads and greps inside dependency stores (Cargo registry
  sources and git checkouts, Go module cache, pnpm store, configured stores; single files
  under `vendor/`, `node_modules/`, `third_party/`). Two repos reading the same crate
  version share. npm's own cache (`~/.npm/_cacache`) holds tarballs, not sources, so it is
  not a store; packages under each repo's `node_modules` are covered as vendored files.
- Cross-repo API map: when repo B depends on repo A (Cargo path/git deps, go.mod
  `replace`, package.json `file:`/`link:`/`workspace:` when the workspace member lies
  outside B, or `[map] related`), sessions in B get A's API map (public items) through
  MCP `rma_deps_map`, shared by every session.
- Repo-independent cache: `--version`/`--help` on by default; `docker`/`kubectl`/`gh`/
  `npm view` queries opt-in with a 30 s TTL and an age header. RTK does not rewrite
  `--version`, `--help` or `npm view`, so under normal permissions those stay uncached.
- `gain --by-repo`; the global daily budget spans repos.
- Benchmark `repos`: N sessions on N repos, hit rate on its own row and a separate table
  for dependency reads, never pooled with same-repo numbers. Measured (haiku, 3 runs):
  3% hit rate; most dependency reads ran after a `cd` out of the project, where RTK finds
  no allow rules, and the rest were phrased differently by each session.
