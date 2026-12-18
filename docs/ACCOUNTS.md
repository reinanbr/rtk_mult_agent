# Several Claude accounts, one machine, sessions that talk

`rma account` runs each terminal under its own Claude account (personal, work, a client's
org…). `rma mcp --peers` lets those sessions message each other, whatever account each
one is signed in to.

```bash
rma account add work          # once: create the account
rma account run work          # terminal 1: Claude Code as "work"; type /login the first time
rma account run default       # terminal 2: Claude Code as your usual ~/.claude account
```

In either session the agent now has `rma_peers`, `rma_send` and `rma_inbox`. From any
shell, `rma peers` lists the sessions and `rma send work "rebase done, pull main"` writes
to one.

## What an account is

An account is a Claude Code config dir (`CLAUDE_CONFIG_DIR`) at
`<data dir>/accounts/<name>` (`~/.local/share/rtk_mult_agent/accounts/<name>`, mode 0700).
`default` means Claude Code's own `~/.claude`.

| Own to each account | Shared with `~/.claude` (symlinks) |
|---|---|
| sign-in (`.credentials.json`, `oauthAccount` in `.claude.json`) | `settings.json` (hooks, permissions, so rma runs in every account) |
| `.claude.json` (seeded with your user MCP servers) | `CLAUDE.md` and every top-level `*.md` |
| history, sessions, caches, telemetry | `agents`, `commands`, `skills`, `output-styles`, `plugins`, `hooks` |
| | `projects` (transcripts and auto memory) and `plans` |

If Claude Code ever rewrites a shared file in place of the link, `rma account list` says
so and `rma account add <name>` restores the link (the account's copy is kept as
`<file>.diverged-<time>`). rma's own settings writes follow the link.

| Command | Does |
|---|---|
| `rma account add NAME` | create, or repair the links |
| `rma account list` | accounts, the signed-in email, the one this terminal uses (✓) |
| `rma account run NAME [--channel] [-- claude args]` | start Claude Code as NAME with the peers server, through the rma proxy if `rma setup` configured it |
| `eval "$(rma account env NAME)"` | switch this shell (then plain `claude`); `--fish` for fish |
| `rma account path NAME` | the config dir |
| `rma account remove NAME --yes` | delete the account dir (sign-in included; shared files stay) |

## How sessions talk

The daemon is per OS user, not per Claude account, so every session reaches it. A peer is
one Claude Code process, named `<account>:<pid>`. The pid stays the same across `/clear`,
which the session id doesn't.

- `rma mcp --peers` beats every 2 s. `rma account add` registers it as a user MCP server
  of the account (with `claude mcp add`). `rma account run default` passes it through
  `--mcp-config` instead, because rma doesn't edit your own `~/.claude.json`. With
  `--channel`, Claude Code then warns "no MCP server configured with that name", but
  messages still arrive. `claude mcp add --scope user rma-peers -- rma mcp --peers` stops
  the warning.
- A peer that misses beats for 30 s is gone. A pid that comes back after that counts as a
  new process and gets none of the old one's mail.
- `rma_send` / `rma send` address a peer id, a pid, an account name (all its sessions),
  a session id prefix, or `*`. Never the sender itself. Secret-like values are redacted.
  Undelivered messages are dropped after a day.
- Delivery, each message once:
  - **channel** (`rma account run --channel`, or `[peers] channel = true`): the server
    declares `claude/channel` and sends `notifications/claude/channel`. The message reaches
    the agent at once, even in an idle session. Claude Code loads it as a development
    channel and asks you to confirm. Team/Enterprise orgs must allow channels
    (`channelsEnabled`). Claude Code does not offer channels on third-party providers.
  - **hooks** (default): on the session's next prompt or tool call, rma's
    `UserPromptSubmit` / `PostToolUse` hook adds the messages as context. A session that
    sits idle sees them when you next type in it.
  - `rma_inbox` reads them on demand.
- The receiving agent is told that messages come from another agent, not from the user.

Plain `claude` (without `rma account run`) joins too after
`claude mcp add rma-peers -- rma mcp --peers` (hook delivery).

## Not included, on purpose

Accounts switch only when you choose to. rma never rotates accounts on its own when one
hits a usage limit: rotating accounts to get around usage limits can break Anthropic's
terms.
