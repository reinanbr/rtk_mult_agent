# Changelog

All notable changes to this project are documented here. Format: [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Versions follow [SemVer](https://semver.org/).

## [Unreleased]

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
