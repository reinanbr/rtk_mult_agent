# rtk_mult_agent

A token-saving layer for running **many AI coding agents at once**: an orchestrator plus
parallel subagents, or several sessions on the same repo. It sits in front of
[RTK](https://github.com/rtk-ai/rtk) ("Rust Token Killer").

> **Independent project.** rtk_mult_agent is not affiliated with, endorsed by, or
> maintained by rtk-ai. It uses RTK only by running the `rtk` (or `rtk-oss`) binary as a
> subprocess. It contains no RTK code.

> **Status: early development (milestone M1).** Today it records a per-agent ledger and
> passes every call through to RTK unchanged. The shared cache, budgets, handoff
> compression and repo map are planned (see [Roadmap](#roadmap)). Linux and macOS only.

## Why multi-agent runs waste tokens

RTK shrinks the shell output that **one** agent reads. When **many** agents run together,
other costs appear that nothing addresses:

- several agents run the same read-only commands and re-read the same files;
- every subagent spends its first turns rediscovering the repo layout;
- long subagent reports bloat the orchestrator's context for the rest of the session;
- every subagent pays the fixed per-agent overhead again (rules files, tool definitions), and subagents don't share the parent's prompt cache;
- nobody can see which agent burns tokens, and there are no per-agent limits.

[docs/STRATEGY.md](docs/STRATEGY.md) maps each of these to a fix, for both **single-channel**
(one agent) and **multi-channel** (many agents or sessions) use.

## How it works

```
Claude Code hook (PreToolUse Bash) → rma hook claude → rtk hook claude → command runs
                                          │
                                          └→ rmad (local daemon, SQLite): ledger, later cache/budgets
```

Claude Code runs matching hooks **in parallel**, and when two hooks rewrite the same
command, whichever finishes last wins. So rma doesn't sit *next to* RTK's hook. It becomes
the single Bash hook and calls RTK itself. The details, with evidence, are in
[docs/VERIFIED_ASSUMPTIONS.md](docs/VERIFIED_ASSUMPTIONS.md).

## Install

Requirements: Rust (stable), and [RTK](https://github.com/rtk-ai/rtk) on `PATH`, either
edition: `rtk` (Apache-2.0 + BUSL-1.1) or `rtk-oss` (Apache-2.0 only). Without RTK the hook
still works, but commands run unfiltered.

```bash
cargo install --path crates/rma-cli      # installs `rtk_mult_agent` and `rma`
cargo install --path crates/rma-daemon   # installs `rmad`
```

## Quick start

```bash
rma init --dry-run          # show what would change in .claude/settings.local.json
rma init                    # install for this project
rma doctor                  # check rtk, the daemon and the hook setup
# ... run Claude Code with subagents ...
rma gain --by-agent         # per-agent savings: RTK and rma kept separate (or --format json)
rma budget                  # tool-output spend per agent vs [budgets]
rma map                     # shared repo map
rma sessions / rma restore  # session checkpoints, if [checkpoint] is enabled
rma uninstall               # restore the settings file
claude mcp add rma -- rma mcp   # optional MCP tools: map, findings board, handoff, recall, cached bulk-read
```

`rma init --global` installs in `~/.claude/settings.json` instead. If RTK's own hook is
there, rma takes Bash out of RTK's matcher (for example `Bash|Read` becomes `Read`) and keeps
a backup. `rma uninstall --global` restores the file byte for byte, or, if you edited it
since, removes only rma's entries. A project install leaves a global RTK hook alone:
`init` and `doctor` warn that the two hooks race. The output stays correct either way.

The daemon starts on demand and exits after 30 idle minutes. See
[config.toml.example](config.toml.example) for every setting.

## Honest limitations

- **Numbers are estimates.** Token counts are bytes / 4, the same heuristic RTK uses, with no
  tokenizer. Real `usage` figures need the planned API proxy (phase 2).
- **The cache only wraps calls RTK allowed** (your allow rules cover them) or sessions that
  bypass permissions: Claude Code checks permissions against the rewritten command, and rma
  never grants `allow` itself.
- **We only see tool output.** The ledger counts what Bash and Read calls return to each agent, not
  the model's own input and output tokens.
- **A shared cache saves time across agents, not tokens.** When agent B gets agent A's
  cached output, B still reads it. Token savings come from same-agent repeats, the shared
  map, handoffs and the findings board ([STRATEGY.md §2](docs/STRATEGY.md)).
- **Only calls RTK allows can be cached.** Chains are cached segment by segment when the
  whole line is read-only (M6), but RTK emits no decision for commands it doesn't rewrite
  (plain `sed`), nor `allow` for a chain with any command outside your allow rules; those
  calls run uncached (the ledger says why: `no-rewrite`, `not-allowed`).
- **Several terminals share one daemon**, but each needs the hook: install per project, or
  `rma init --global` (opt-in, see Install).
- **Handoff compression does not apply to independent sessions**: they don't report to a
  parent. Only Claude Code is supported; Codex and Cursor are not.
- **Gaps against the original brief:** the repo map lists files per directory and key
  files, without sizes or exported symbols (symbols come with the M7 API map); test
  runners, linters and `tsc --noEmit` are never cached (they write build artifacts).
- Hooks don't see `@file` mentions or commands injected by skills.
- A project-level install next to a global RTK hook races (see above). Use `--global` for
  deterministic behaviour.
- Windows is out of scope for now: the daemon uses Unix sockets.

## Benchmark (M5): no measurable savings yet

Haiku, 3 runs per cell, total cost US$0.16 ([bench/](bench/README.md)). Mean (min–max):

| workload | config | cost USD | input tokens | wall s |
|---|---|---|---|---|
| single | none | 0.0039 (0.0038–0.0040) | 63,430 (62,839–63,967) | 7 |
| single | rtk | 0.0041 (0.0038–0.0043) | 72,337 (61,937–88,597) | 8 |
| single | rma | 0.0034 (0.0032–0.0038) | 63,639 (62,283–64,594) | 7 |
| multi (3 subagents) | none | 0.0143 (0.0130–0.0162) | 35,764 (26,011–40,707) | 15 |
| multi (3 subagents) | rtk | 0.0135 (0.0134–0.0136) | 40,752 (40,673–40,812) | 22 |
| multi (3 subagents) | rma | 0.0140 (0.0127–0.0148) | 40,899 (40,598–41,205) | 22 |

All 18 answers passed the keyword check. Read it plainly:

- **The differences are noise.** The ranges overlap, and these tasks are too small (1–11 shell
  calls) for tool output to dominate the bill: most input is the system prompt, which is
  served from the prompt cache.
- **rma's cache served nothing.** Every one of the 31 Bash calls in the rma runs was a
  chained command (`rtk git status && git ls-files | head -100 && rtk rg …`). rma caches
  single simple commands only, so none was eligible. The subagents did repeat
  `git status` and `git ls-files`, but inside different chains.
- **RTK attribution was mostly ambiguous** for the same reason: one chained call produces
  several RTK history rows (1 matched, 20 ambiguous, 1 unmatched out of 22 rewritten multi-agent calls).
- Hooks add no visible latency in the single workload; the multi `none` runs were faster
  partly because the model sometimes answered without delegating (1 turn).

Next steps follow from this: caching read-only segments of chained commands and the
multi-session scenario, done in M6 (below).

## Benchmark (M6): chains cached, independent sessions

Same setup, after M6 (chain caching), plus a `sessions` workload: three independent
`claude -p` sessions started together on the same repo, with the same three questions the
`multi` subagents get. 45 runs (single: 9 per config, others: 3), total US$0.37
([summary](bench/results/2026-12-11-haiku-m6/summary.md)). Mean (min–max):

| workload | none | rtk | rma |
|---|---|---|---|
| single (9 runs), cost USD | 0.0040 (0.0033–0.0048) | 0.0043 (0.0039–0.0057) | 0.0045 (0.0040–0.0059) |
| multi (3 subagents), cost USD | 0.0144 (0.0139–0.0149) | 0.0139 (0.0138–0.0141) | 0.0150 (0.0140–0.0166) |
| sessions (3 independent), cost USD | 0.0145 (0.0134–0.0164) | 0.0141 (0.0137–0.0146) | 0.0140 (0.0129–0.0147) |

Cache hit rate (segments served / segments looked up), reported per scenario:

| scenario | lookups per run | served | hit rate |
|---|---|---|---|
| subagents of one session (`multi`) | 21.0 | 0.3 | 2% (0–6%) |
| independent sessions, same repo (`sessions`) | 13.3 | 2.0 | 15% (0–29%) |
| single agent | 1.0 | 0 | 0% |

- Chains are now looked up (M5: 0 lookups). Of 62 rma Bash calls, 17 could not be wrapped
  because RTK emits no decision for commands it doesn't rewrite (`no-rewrite`), 1 was
  `not-allowed`.
- Hits so far go to *other* agents or sessions, which saves command time, not tokens
  (they still read the output). No same-agent pointer fired, so **no token saving is
  measurable** on these tasks; cost differences are within run-to-run noise.
- `single/rma` took more turns on average. With 3 runs it looked large (4.7 vs 3.0), so
  we ran 9: turns per run were rma `4 7 3 3 4 3 4 4 5`, rtk `3 4 4 3 5 3 3 4 3`, none
  `3 3 3 4 3 3 3 3 3`. The layer rma adds on top of RTK (rma vs rtk: +0.5 turns, t≈1) is
  not significant; most of the gap to `none` already appears with RTK alone, and the
  7-turn run was a `$(...)` command denied by `dontAsk`. We checked that rma adds no text to
  the model's context and that wrapped commands print the same bytes as plain `rtk`
  (apart from ripgrep's own non-deterministic file order). Still: no saving is shown here.
- Parallel subagents start the same commands at the same moment: those become in-flight
  waits (2) rather than hits.

## Roadmap

| Milestone | Content | State |
|---|---|---|
| M0 | Verification of hooks and RTK, architecture | done |
| M1 | Workspace, daemon + SQLite ledger, passthrough hook, `init`/`uninstall`/`doctor` | done |
| M2 | Shared command cache, in-flight dedup, invalidation, same-agent repeat pointers; session checkpoints | done |
| M3 | `gain --by-agent` (RTK vs rma savings), per-agent budgets | done |
| M4 | Subagent handoff, shared repo map, MCP server (map, board, handoff, recall, cached bulk-read), secret handling | done |
| M5 | Reproducible benchmark (no tools / RTK / RTK + rma), docs, proxy design | done |
| M6 | Independent sessions on the same repo: global/daily budgets, cross-session invalidation test, shared map cache, opt-in content-keyed worktree cache, chained-command caching, N-session benchmark | done |
| M7 | Sessions on different repos: dependency-store content cache, cross-repo map, repo-independent allowlisted cache, `gain --by-repo`, N-repo benchmark | next |

## Licence

Apache-2.0, see [LICENSE](LICENSE). rtk_mult_agent does not include, link or depend on
RTK's BUSL-1.1 components (`rtk-engine`, `rtk-proxy`, plugin). Note that RTK's default
`rtk` binary does contain BUSL-1.1 code. Use `rtk-oss` if you need an Apache-2.0-only stack.
