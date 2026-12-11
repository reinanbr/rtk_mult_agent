# Changelog

All notable changes to this project are documented here. Format: [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
Versions follow [SemVer](https://semver.org/).

## [Unreleased]

### Added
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
- CI: fmt, clippy `-D warnings`, tests on Linux and macOS (integration tests use `rtk-oss`
  when available).
