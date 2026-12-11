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
- Hooks don't see `@file` mentions or commands injected by skills.
- A project-level install next to a global RTK hook races (see above). Use `--global` for
  deterministic behaviour.
- Windows is out of scope for now: the daemon uses Unix sockets.

## Roadmap

| Milestone | Content | State |
|---|---|---|
| M0 | Verification of hooks and RTK, architecture | done |
| M1 | Workspace, daemon + SQLite ledger, passthrough hook, `init`/`uninstall`/`doctor` | done |
| M2 | Shared command cache, in-flight dedup, invalidation, same-agent repeat pointers; session checkpoints | done |
| M3 | `gain --by-agent` (RTK vs rma savings), per-agent budgets | done |
| M4 | Subagent handoff, shared repo map, MCP server (map, board, handoff, recall, cached bulk-read), secret handling | done |
| M5 | Reproducible benchmark (no tools / RTK / RTK + rma), docs, proxy design | next |

## Licence

Apache-2.0, see [LICENSE](LICENSE). rtk_mult_agent does not include, link or depend on
RTK's BUSL-1.1 components (`rtk-engine`, `rtk-proxy`, plugin). Note that RTK's default
`rtk` binary does contain BUSL-1.1 code. Use `rtk-oss` if you need an Apache-2.0-only stack.
