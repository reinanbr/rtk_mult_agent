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
- CI: fmt, clippy `-D warnings`, tests on Linux and macOS (integration tests use `rtk-oss`
  when available).
