# rtk_mult_agent — architecture (M0 draft)

Facts this design relies on are in [VERIFIED_ASSUMPTIONS.md](VERIFIED_ASSUMPTIONS.md); section
references like (§4) point there.

## 1. Data flow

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
| `rma-handoff` | lib | report schema, size check, `SubagentStop` block reason, agent templates |
| `rma-map` | lib | repo map builder, cached by HEAD + dirty hash, ≤ 9,000-char injected form |
| `rma-cli` | bin `rtk_mult_agent` **and** short alias bin `rma` | `init/uninstall/doctor/status/gain/map/budget`, plus the hot-path subcommands `hook claude` and `exec` |
| `rma-mcp` | bin (M4, planned) | thin stdio MCP server, a client of `rmad`: map, findings board, handoff, recall, budget (see [STRATEGY.md §5](STRATEGY.md)) |
| `rma-proxy` | — | phase 2, design only |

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

## 4. F1 cache key and invalidation (design, refined in M2)

Key = BLAKE3 over:
1. normalized argv of the **final** command (after RTK rewrite) — only single simple commands are cacheable; any `&&`, `|`, `;`, `$(…)`, redirect, env prefix → bypass;
2. canonical `$PWD`;
3. repo toplevel + `git rev-parse HEAD` + current branch/ref;
4. hash of `git status --porcelain=v2 -z --untracked-files=all`;
5. hash of (path, size, mtime_ns, inode, content hash) for every modified/untracked file;
6. for every explicit path argument: (path, size, mtime_ns, inode) — covers **gitignored** files, which (4)/(5) don't see;
7. relevant env (`RMA_KEY_ENV` list, default `LANG`, `LC_ALL`, `NO_COLOR`, `GIT_*`) + rtk version.

Invalidation is layered (any one of these is sufficient; we do all of them):
- **Repo epoch**: every non-cacheable Bash command and every `Edit`/`Write`/`NotebookEdit` bumps the repo's epoch at PreToolUse **and again** at PostToolUse/PostToolUseFailure; the epoch is part of the stored entry, so the write window (Pre→Post) can't serve or store stale results. A run whose epoch changed between start and finish is **not stored**.
- **Content key**: (4)–(6) catch writes we never saw (editor, external process, background jobs).
- **TTL** (default 120 s) as a backstop.
- Commands that recurse into possibly-ignored trees (`grep -r`, `rg`, `find`, `ls -R`, `tree`) are cached only when a `.gitignore`d path can't be inside their scope, or when `rg`/`git grep` are used with ignore rules on; otherwise bypass. (Conservative default, revisit with benchmarks.)
- Background Bash (`run_in_background: true`) that isn't cacheable marks the repo **volatile** until it finishes (or for the session if we can't observe the end, see open item §7.4).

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
| C7 | F5 inject map at session/subagent start | `additionalContext` capped at 10,000 chars | Injected form ≤ 9,000 chars (top-level tree, entry points, test dirs, how to get more); full map via `rma map` |
| C8 | Allowlist includes "test runners in read mode, linters, tsc --noEmit" | These depend on env, time, network, caches outside the repo, and many write files (coverage, `.tsbuildinfo`, `target/`) | Default allowlist: git read-only subcommands, `ls`, `cat`/`head`/`tail`/`wc`, `grep`/`rg`, `find` (no `-exec`/`-delete`), `tree`. Test runners/linters/`tsc` are **opt-in** per repo with an explicit `inputs` glob list |
| C9 | Install hook | Touches `~/.claude/settings.json` | Default `init` writes **project** `.claude/settings.local.json`; `--global` is opt-in; always `--dry-run` first; backup + byte-exact uninstall |
| C10 | (not in brief) | RTK's SessionStart hook starts `rtk-proxy` when `ANTHROPIC_BASE_URL` is loopback | Phase-2 proxy must not use a loopback URL that RTK would mistake for its own; documented in PROXY_DESIGN.md |
| C11 | Windows out of scope | — | Unchanged; documented |

## 7. Out of scope (M0)

Feature code. Crate names on crates.io (to confirm before any publish). The phase-2 proxy.
