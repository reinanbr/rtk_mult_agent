# rtk_mult_agent

For running **many AI coding agents at once**. `rma` does two things:

- **Saves tokens** in Claude Code when an orchestrator runs parallel subagents, or several
  sessions share a repo. It sits in front of [RTK](https://github.com/rtk-ai/rtk) ("Rust
  Token Killer").
- **Puts agents to work together**: you, Claude Code and Codex in
  [one conversation](#-several-agents-in-one-conversation), as a team on a project, or as
  one agent (`rma one`).

> **Independent project.** rtk_mult_agent is not affiliated with, endorsed by, or
> maintained by rtk-ai. It uses RTK only by running the `rtk` (or `rtk-oss`) binary as a
> subprocess. It contains no RTK code.

> ### 🏆 Did rma beat RTK?
> **Yes, in multi-agent runs with a larger orchestrator: 68–72% cheaper than RTK and
> first on every metric**, in two independent 8-round benchmarks (Sonnet main agent,
> Welch t between −27 and −41). The rma proxy sends subagents to Haiku, optionally at low
> effort; RTK can't, because it doesn't know which agent made a request. With the same
> model for every agent it is a statistical tie (rma ranks first on mean rank, cost
> within ±5%). Details: [the configurations that beat RTK](#-the-configurations-that-beat-rtk).
>
> We also contributed back to RTK: [rtk-ai/rtk#5498](https://github.com/rtk-ai/rtk/pull/5498)
> adds `rtk read --range A,B` and rewrites `sed -n 'A,Bp' file` to it (issue #4111). It is
> open and in review.

> **Status: v0.2.25 (milestones M0–M9).** Shared command cache (including test runners
> and linters), per-agent and global budgets, handoff compression, repo map, MCP server,
> multi-session and cross-repo caching, an optional API proxy with real per-agent usage,
> conversations between Claude Code and Codex with team and fusion modes, and Linux, macOS and Windows builds. Against RTK: with a Sonnet orchestrator and the
> proxy sending subagents to Haiku, **68–72% cheaper and first on every metric**; on
> same-model Haiku runs, a statistical tie on cost. See
> [the configurations that beat RTK](#-the-configurations-that-beat-rtk) and the
> limitations below.

[Install or update](#install) · [Codex hook](#codex-hook) · [Live chat](#live-chat) ·
[Resume a conversation](#resume-a-conversation) · [Troubleshooting](#troubleshooting) ·
[Development](#development) · [Release notes](CHANGELOG.md)

## 🚀 Get started in 3 commands

You need Rust (`cargo`) and Claude Code. Install RTK and rma:

```bash
curl -fsSL https://raw.githubusercontent.com/rtk-ai/rtk/develop/install.sh | sh
cargo install --locked --git https://github.com/reinanbr/rtk_mult_agent --tag v0.2.25 rtk-mult-agent
```

Then, once per machine:

```bash
rma setup
```

That's all. Open a new terminal and run `claude` in any project as usual; `rma gain`
shows what you saved. `rma setup` does three things, all global, nothing per repo:

1. **Hook**: puts rma in `~/.claude/settings.json` as the single Bash hook (it calls RTK
   itself), with a backup. Same as `rma init --global`.
2. **Cheaper subagents**: adds `[proxy] subagent_model = "claude-haiku-5-5"` and
   `subagent_effort = "low"` to the rma config. This is the setup that beat RTK by 68–72%
   with a Sonnet main agent. Keys you already set are left alone.
3. **`claude` goes through the proxy**: adds a small `claude` function to `~/.bashrc`,
   `~/.zshrc` or fish's `conf.d`. It starts the proxy when needed and runs Claude Code
   through it.

Optional, with `--allow-reads`: allow rules for read-only commands (`git status`, `git
log`, `git diff`, `git show`, `git ls-files`, `git blame`, `ls`, `tree`, `cat`, `head`,
`wc`, `rg`, `grep`, `tail`, `cut`, `tr`, `echo`, `which`, `du`, plus `cd` and `jq`, which
agents chain with them) in `~/.claude/settings.json`. No rule can allow `sed -n 'N,Mp'`
reads without also allowing `sed -n -i`, so rma allows a read-only line itself when each
part is covered by your rules or is exactly that `sed` form, with every path inside the
project and nothing that expands (`$VAR`, `$(…)`). Turn that off with
`[cache] allow_sed_print = false`. rma only caches calls you allowed (see
Limitations), so without allow rules, for example in auto mode, the cache stays idle and
`rma gain` says so. Trade-off: Claude Code then runs these commands without asking, also
on files outside the project. `find`, `git branch`, `sort` and `sed` are left out because
they have writing forms.

```bash
rma setup --allow-reads # also allow read-only commands, so the cache can serve them
rma setup --dry-run     # show every change, write nothing
rma setup --no-proxy    # only the hook (e.g. if your main agent already runs on Haiku)
rma setup --undo        # remove exactly what setup added (hook and rules restored byte for byte)
rma doctor              # every line should be a green ✓
```

The `claude` function covers Claude Code started from a terminal. The VS Code extension
or the desktop app don't read your shell's startup file; for those, set
`ANTHROPIC_BASE_URL=http://127.0.0.1:8788` and keep the proxy running (`rma proxy start`).

Colors follow the terminal: they turn off in pipes and files, with `NO_COLOR=1`, and turn
on anywhere with `CLICOLOR_FORCE=1`.

## 💬 Several agents in one conversation

Sign in to Claude Code and Codex CLI, go to your project and pick how you want them:

| Run | You get |
|---|---|
| `rma one` | **One agent made of both.** You talk to a single voice; behind it they think, share the work and check each other |
| `rma chat` | **A meeting room.** The same work as `rma one`, but you hear each agent in its own voice, all at once |

### Use it on a project

```bash
cd my-app
git status              # start from a clean tree, so you can see what they change
rma one
```

1. **Say the result you want and how to know it is done.** Not "improve the app", but:

   ```text
   Add CSV export to the reports screen, with tests. The existing tests must still pass. Don't change the database.
   ```
2. **Both think about it at once**, without seeing each other. The best of the two becomes a
   short list of tasks, shared between them.
3. **They work at the same time** on tasks that touch different files, and each reviews what
   the other did. The rest is done one after the other.
4. **Keep writing.** The box at the bottom is always there: "use semicolons, not commas" reaches
   them at their next turn. Ctrl+C stops them, `/resume` goes on.
5. **Answer when Claude Code needs permission** for a command, with the arrows and Enter
   or a letter: `y` once, `a` always in
   this conversation (`git status`, not all of `git`), `all` for everything until you leave, `n` no.
6. **Read the report**, then `/diff` (or `/diff FILE`). They are told not to commit or publish unless you ask.

`/` lists the commands, `@` completes file names, Up brings back what you wrote, and Ctrl+O shows
every step they take.

Next day, `rma one --resume` goes on where you left off. A question works too, and changes no
files: `rma one "why is the login slow?"`.

### A meeting room: `rma chat`

`rma chat` does what `rma one` does, in the open. Everyone answers you at the same time, each in its
own voice. For work, each one proposes, then answers the others' proposals; one of them says the
plan, the tasks are shared out, done at the same time where they touch different files, and
reviewed by another agent. You see every message. Call one by name ("codex, look at the colors")
and only that one answers, at once even while the others work.

`/team GOAL` plans with a review of the plan first, for larger work you want to steer.

The header and every message say which model spoke and at what effort ("claude-opus-5-6 · high
effort"). `/model` lists them; `/model claude sonnet` and `/effort codex high` change one for the
conversation, `rma chat --model codex=gpt-6.2-sol --effort claude=max` from the start, and
`model` / `effort` under `[collaboration.agents.NAME]` in the config for good.

```text
/team Migrate the settings page to the new design system, one component per task
```

| In `rma chat` you type | What happens |
|---|---|
| any text | All answer at once; work is talked over, planned, shared out, done and reviewed |
| `codex, TEXT`, `@claude TEXT` | Only that agent answers, as in its own chat, even while the others work |
| `/team GOAL`, `/tasks` | They plan, work and review; the board |
| `/think QUESTION` | One answer made of what all of them think. Read-only |
| `/debate QUESTION` | Independent answers, then criticism of each other's |
| `/codex TEXT`, `/claude TEXT` | Only that agent answers |
| `/allow Bash(go *)` | Claude Code runs it without asking, in this conversation |
| `/allow network` | Codex's commands may use the network and local ports (its sandbox blocks both) |
| `/model`, `/model codex NAME`, `/effort claude high` | Which model each one runs and how hard it thinks; change it for this conversation |

To spare yourself the same `/allow` every day, put it in `~/.config/rtk_mult_agent/config.toml`:

```toml
[collaboration.agents.claude]
allow = ["Bash(go *)", "Bash(flutter *)", "Bash(adb *)"]
[collaboration.agents.codex]
allow = ["network"]
```

### Live chat

For a first review, sign in to both CLIs and start in the project directory.
Each agent uses its own account and can consume quota. The hooks are optional for chat.

```bash
rma chat --agents claude,codex --access read --title "Review the parser"
```

Try `/debate Which parser edge cases lack tests?` and then `/history last=5`.
Use `--access none` for discussion without project tools. With the default
`full` access both agents can edit the same working tree under their CLI permissions.

The panel shows running commands, elapsed time, completed steps and failures.
Codex reports exit codes directly. For Claude Code, rma recognizes a leading
`Exit code N` on failed Bash calls. A missing code leaves the outcome details
incomplete. After 20 seconds without events the panel shows the time since the
last one. Text previews stay local until the agent sends its complete answer.

| Key | Action |
|---|---|
| `?` in an empty box | Show shortcuts |
| Alt+Enter or Ctrl+J | Insert a line break |
| Tab | Complete a slash command or an @file |
| Ctrl+O / Ctrl+T | Toggle step details / task board |
| Ctrl+R / Ctrl+G | Search past prompts / open the editor |
| Ctrl+L | Redraw the panel |
| Up | Change a message still waiting to be read, or recall an earlier one |

`/status` sums up agents, models, access and tokens. `/focus` shows only your request and the
answer, `/transcript` opens everything in your pager, `/copy [id]` copies an answer, and
`/statusline` chooses what the line under the box says. `/help` lists the rest.

To reduce motion, edit the existing section in [config.toml.example](config.toml.example)
when copying it to your config, or add this section to your own file.
`RMA_CONFIG` selects a different file.

```toml
[collaboration.screen]
reduced_motion = true
notify = "off"
```

### Resume a conversation

Use `/pause` to finish current work before pausing, `/stop` to cancel it, and
`/resume` to continue. Save a branch point with `/checkpoint design`.
After closing the terminal, replace `ID` below with the conversation ID.

```bash
rma chat list
rma chat show --session ID last=5
rma chat --resume ID           # omit ID for the latest conversation
rma chat restore ID design     # creates a separate conversation and prints its ID
```

Check `/history` and `/tasks` before retrying interrupted work. A checkpoint
saves conversation state. Files on disk keep their current contents.
History and exports are plaintext. See [local history](docs/COLLABORATION.md#local-history)
for storage, export and deletion.

### From inside Claude Code or Codex

Register the MCP server once and open a new
session:

```bash
claude mcp add --scope user rma-team -- rma mcp --team
codex mcp add rma-team -- rma mcp --team
```

Then ask in your own words: "ask Codex what it thinks of this", "think together about
this", "do this with the team".

Before you start:

- **It costs more, not less.** Every turn is a full agent run on your own accounts: a question
  takes three, or six when they disagree, and work several times what one agent would.
- **Agents can edit files and run commands** in the project, under each CLI's own permission
  rules. `--access read` or `none` limits them.
- **Fusion isn't proven better.** In a small blind test (14 questions, small models) it was
  about as good as the better of the two agents. Use it where a miss is costly.
- Messages go to the providers of the agents you choose. The history stays on this machine.

All commands, storage and privacy: [docs/COLLABORATION.md](docs/COLLABORATION.md).

## ⭐ The configurations that beat RTK

**With a larger orchestrator, rma wins on every metric.** Multi-agent run with the
main agent on Sonnet, 8 interleaved rounds:

| | RTK (all Sonnet) | rma defaults | **rma + proxy, subagents on Haiku** |
|---|---|---|---|
| cost per run (real, per serving model) | $0.260 | $0.233 (−10.6%, t −1.27) | **$0.084 (−67.8%, t −25.8)** |
| tokens, all agents | — | −3.9% | **−12.6%** |
| tool output in context | — | −7.2% | **−25.1%** |
| peak / mean context | — | +1.6% / −0.6% | **−7.3% / −4.0%** |
| output tokens | — | +5.4% | **−2.2%** |
| answer keywords | 100% | 100% | **100%** |
| rank over 8 metrics | 3rd (2.38) | 2nd (2.25) | **1st in all 8 (1.00)** |

A second, independent run (8 more interleaved rounds,
`bench/results/2026-12-14-sonnet-route-effort`) reproduced it and added effort:

| | RTK | rma, subagents on Haiku | **rma, subagents on Haiku at effort `low`** |
|---|---|---|---|
| cost per run (real) | $0.277 | $0.084 (−69.5%, t −27.4) | **$0.078 (−71.8%, t −41.4)** |
| tokens, all agents | — | −11.0% | **−14.2%** |
| output tokens | — | 0.0% | **−7.3%** |
| peak / mean context | — | −8.6% / −4.3% | **−9.5% / −4.4%** |
| tool output in context | — | **−23.6%** | −19.9% |
| answer keywords | 100% | 100% | 100% |
| rank over 8 metrics | 3rd (2.75) | 2nd (1.75) | **1st (1.12)** |

Lowering subagent effort saves another 7.4% over routing alone (t −1.19: a consistent
direction, not yet a significant difference).

**The best measured configuration** is RTK's output filtering, rma's shared cache and
subagent note, and the rma proxy sending every subagent request to Haiku at low effort.
The main agent stays on Sonnet at its own effort:

```toml
[proxy]
subagent_model = "claude-haiku-5-5"   # every subagent request, from its first one
subagent_effort = "low"               # optional: another −7% (not yet significant)
```

```bash
rma proxy start && export ANTHROPIC_BASE_URL=http://127.0.0.1:8788
```

Caveats:
- **Quality:** the answer check is a keyword match (all configurations scored 100%),
  not a quality score. Haiku subagents are fine for exploration and reading; check
  your own tasks before routing work that needs the larger model.
- **Measuring cost:** Claude Code prices a routed request at the model it asked
  for, so its `total_cost_usd` overstates routed runs ($0.31 reported vs $0.12 real
  in one run). The report reprices every request by the model that served it; that
  price matches Claude Code's own figure exactly on unrouted runs.
- **Prompt cache:** routed subagents can't reuse the main agent's prompt cache
  (caches are per model), and the saving already includes that cost.

### Same-model runs: rma defaults vs RTK

In the final interleaved benchmark (8 rounds × 3 workloads, Haiku), **rma with its
default configuration ranked 1st** on mean rank over 8 metrics (1.46 vs RTK's 1.50), with
fewer tokens over all agents in multi (−3.8%), lower mean context in sessions (−2.8%), less
tool output in context, and more complete answers (+4.3% keywords in single and sessions).
The cost difference is within noise (|t| < 0.3), so read it as "at least as cheap as RTK,
with the multi-agent extras". Details: [Benchmark (v0.2.0)](#benchmark-v020-rma-vs-rtk).

That configuration is what `rma init` installs; nothing to set. Spelled out:

```toml
# ~/.config/rtk_mult_agent/config.toml (or $RMA_CONFIG): the winning defaults
[cache]
enabled = true          # shared read-only command cache across agents and sessions
repeat = "pointer"      # same agent, unchanged output: one short line instead of a repeat

[guidance]
enabled = true          # note for SUBAGENTS: report only what the caller needs, batch commands
main = false            # no note for the main agent (it hurt independent sessions in the A/B)
orientation = true      # one line: branch, working-tree state, top-level layout

[map]
inject = "off"          # the full map in every agent cost more than it saved
```

Plus, always on: RTK's rewrites, `git ls-files` grouped by directory when it goes to the
agent, short cache-hit headers, own allow-rule check for read-only commands RTK leaves
alone.

What the A/B showed matters most: **the subagent note**. Without it, multi cost **7.3%
more than RTK** (t +2.11, the one significant result). Opt-in extras, measured as neutral
on Haiku (they target larger orchestrator models): `[proxy] subagent_effort = "low"`
(multi: +4.0% → +2.2% vs RTK) and `[proxy] subagent_model`.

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

### 1. Prerequisite: RTK

rma runs RTK for output filtering. Install either edition and check it is on `PATH`:

```bash
curl -fsSL https://raw.githubusercontent.com/rtk-ai/rtk/develop/install.sh | sh   # rtk
# or, Apache-2.0 only:
curl -fsSL https://raw.githubusercontent.com/rtk-ai/rtk/develop/install.sh | RTK_EDITION=oss sh
rtk --version
```

Without RTK the hook still works, but commands run unfiltered.

### 2. rma

From source:

```bash
cargo install --locked --git https://github.com/reinanbr/rtk_mult_agent --tag v0.2.25 rtk-mult-agent
```

or download a prebuilt archive for Linux (x86_64, aarch64), macOS (arm64, x86_64) or
Windows (x86_64) from the [releases page](https://github.com/reinanbr/rtk_mult_agent/releases),
check it against `SHA256SUMS` and put the binaries (`rma`, `rmad`, `rma-proxy`,
`rtk_mult_agent`) on `PATH`.

To update a Cargo install, repeat the tagged command above with `--force`.
From a checkout of the release tag, use the following instead.

```bash
cargo install --locked --path crates/rma-cli --force
rma --version  # rtk_mult_agent 0.2.25
rma doctor
```

Keep your config and hooks. Running chats keep their original binary until
you exit and reopen them with `rma chat --resume`. The crates.io package
may lag behind GitHub releases.

#### Codex hook

For Codex CLI 0.180+, preview the user-wide change before installing.
The installer updates `~/.codex/hooks.json` and requests hook trust through
the Codex app-server. This is separate from the team MCP server.

```bash
rma init --codex --dry-run --show
rma init --codex
rma doctor
```

Open a fresh Codex session. To remove the integration, run `rma uninstall --codex`.

### 3. Hook it into Claude Code (per project)

```bash
cd your-project
rma init --dry-run     # shows the change to .claude/settings.local.json
rma init               # installs the hook (rma becomes the single Bash hook and calls RTK)
rma doctor             # checks rtk, the daemon and every settings file
```

The daemon (`rmad`) starts on demand. That's the default configuration: shared cache,
subagent note, orientation line, `git ls-files` compaction. On same-model runs it costs
about the same as RTK alone.

### 4. Optional: the proxy (the setup that beat RTK)

With a larger main model (Sonnet, Opus), route subagents to Haiku through the proxy.
Add to `~/.config/rtk_mult_agent/config.toml` (or `$RMA_CONFIG`):

```toml
[proxy]
subagent_model = "claude-haiku-5-5"   # every subagent request, from its first one
subagent_effort = "low"               # optional
```

Then:

```bash
rma proxy start
export ANTHROPIC_BASE_URL=http://127.0.0.1:8788   # same terminal as `claude`
claude                                           # use Claude Code as usual
rma gain --usage                                 # real API tokens per session and agent
rma proxy stop
```

The main agent keeps its model and effort. The proxy only rewrites subagent requests,
and only those two fields. Undo with `rma uninstall` and by unsetting `ANTHROPIC_BASE_URL`.

## How rma saves, compared with RTK

RTK shrinks what **one** command prints. rma runs RTK unchanged and works on what RTK
can't see: several agents and sessions at once, and the API requests themselves.

| what costs tokens | RTK | rma (on top of RTK) | measured effect |
|---|---|---|---|
| verbose command output | filters per command | the same (rma calls RTK) | equal |
| `git ls-files`, `sed -n` reads RTK leaves alone | passes through | `git ls-files` grouped by directory (lossless); read-only commands your allow rules cover are cached too | tool output in context −2% to −25% |
| several agents running the same commands | each runs them again | one shared cache across agents and sessions (segment by segment in chains) | time saved; same tokens for the reader |
| turns: each one re-sends the whole context | — | subagent note: batch commands, keep reports short; one-line repo orientation | without it, multi cost +7.3% vs RTK (t +2.1) |
| subagent tokens priced at the main model | — | proxy `subagent_model`: subagents on Haiku | **−68% to −70% cost** |
| hidden reasoning (most output tokens) | — | proxy `subagent_effort`: subagents at low effort | another −7% (not yet significant) |
| knowing who spent what | per command | per agent and repo (`rma gain --by-agent`), real API usage (`rma gain --usage`), budgets | — |

Why the proxy matters: in a multi-agent run about 85% of the tokens are the context that
every request re-sends, and most requests come from subagents. Output filtering can't
change the price of those tokens; choosing the model and the effort per agent can.

## Claude Code auto mode (rtk-ai/rtk#4627)

In auto mode, Claude Code's server reviews each Bash call for free as part of the model's
response. When a PreToolUse hook rewrites the call, that verdict no longer applies, and a
call that nobody allowed goes to a local classifier: one extra Sonnet request per call
(1.5–2 s, ~141k characters of context, billed on API accounts, absent from
`total_cost_usd`). `scripts/probe-4627.sh` reproduces it (Claude Code 2.1.350):

| hook answer | classifier requests |
|---|---|
| no rewrite | 0 |
| rewrite, no `permissionDecision` (RTK when no rule covers the call) | 1 per call |
| rewrite + `allow` (rma, when it or RTK allows) | 0 |
| rewrite, an allow rule covers the rewritten command | 0 |
| a call left alone, in the same response as a rewritten one, that needed review | 1 |

With `[rtk] auto_mode_rewrites = "allowed-only"` (default), rma keeps an RTK rewrite in
auto mode only when it is allowed (by RTK, by rma's own check, which then says `allow`, or
by a rule on the rewritten command); the rest run as Claude sent them. `"all"` keeps every
rewrite.

**Measured.** Undecided rewrites were 91% of RTK's rewrites in a real ledger before
`rma setup --allow-reads`, 11% after it: the allow rules did most of the work. An A/B in
auto mode (`bench/results/2026-12-17-haiku-auto-4627`, 8 rounds, haiku) found no
measurable difference: the setting removed the undecided-rewrite requests (0 vs 0.125 per
session), but the requests left came from the last row of the table (1.5 per session in
both arms), which any rewrite, allowed or not, can cause when the model runs Bash calls
in parallel. Parallel Bash calls were rare in the real ledger (6 such calls in 1500).

## Command reference

```bash
rma setup                   # everything, once per machine (hook, Haiku subagents, claude function)
rma init --dry-run          # show what would change in .claude/settings.local.json
rma init                    # install for this project
rma doctor                  # check rtk, the daemon and the hook setup
# ... run Claude Code with subagents ...
rma gain --by-agent         # per-agent savings: RTK and rma kept separate (or --format json)
rma gain --by-repo          # per repository (with --by-agent: repo, session, agent)
rma map --deps              # local repos this one depends on; --api NAME for their public API
rma budget                  # tool-output spend per agent vs [budgets]
rma map                     # shared repo map
rma sessions                # session checkpoints, if [checkpoint] is enabled
rma restore                 # restore the latest Claude Code checkpoint
rma uninstall               # restore the settings file
rma one                     # Claude Code and Codex as one agent (rma one "question" answers and exits)
rma chat --agents claude,codex   # you and several agents in one conversation (--mode team|fusion|debate|…)
rma chat --resume           # go on with the latest one
claude mcp add --scope user rma-team -- rma mcp --team   # the same from inside Claude Code
claude mcp add rma -- rma mcp   # optional MCP tools: map, dependency API maps, findings board, handoff, recall, cached bulk-read
rma account add work        # several Claude accounts, one per terminal (docs/ACCOUNTS.md)
rma account run work        # Claude Code as "work", able to message the other sessions
rma peers                   # sessions on this machine (any account)
rma send ID "Review ready"  # message a peer
rma proxy start             # optional API proxy (see [proxy] in config.toml.example), then:
export ANTHROPIC_BASE_URL=$(rma proxy env | cut -d= -f2)
rma gain --usage            # real API usage per session and agent, from the proxy
```

`rma init --global` installs in `~/.claude/settings.json` instead. If RTK's own hook is
there, rma takes Bash out of RTK's matcher (for example `Bash|Read` becomes `Read`) and keeps
a backup. `rma uninstall --global` restores the file byte for byte, or, if you edited it
since, removes only rma's entries. A project install leaves a global RTK hook alone:
`init` and `doctor` warn that the two hooks race. The output stays correct either way.

The daemon starts on demand and exits after 30 idle minutes. See
[config.toml.example](config.toml.example) for every setting.

## Honest limitations

- **With one model for every agent, savings against RTK are within noise.** rma runs RTK
  and adds caching and context hygiene on top; on the benchmark's short Haiku tasks the
  cost difference is ±2–5% and never significant. RTK itself is also a statistical tie
  with no tool at all on these tasks. The large saving (−67.8%) needs a larger
  orchestrator and the proxy's `subagent_model`.
- **A shared cache saves time across agents, not tokens.** When agent B gets agent A's
  cached output, B still reads it. Token savings come from same-agent repeats, compacted
  listings, the orientation line, the subagent note, handoffs and the findings board.
- **Hook numbers are estimates.** The ledger counts tool output as bytes / 4 (RTK's
  heuristic). Exact per-agent API usage needs the optional proxy (`rma gain --usage`).
- **Caching needs permission to run the command.** rma wraps calls RTK allowed, or
  read-only commands your own allow rules already cover (managed, user, project and
  local settings; deny/ask win; paths outside the project never). Everything else runs
  uncached; `rma gain` shows why (`no-rewrite`, `not-allowed`, …).
  `rma setup --allow-reads` adds allow rules for common read-only commands.
- **Several terminals share one daemon**, but each needs the hook: install per project, or
  `rma init --global` (opt-in, see Install).
- **Handoff compression does not apply to independent sessions**: they don't report to a
  parent. Hook integration supports Claude Code, and Codex CLI 0.180+ with `rma init --codex`. The chat command also supports Codex CLI.
- **Different repos share little.** Command results are keyed by repo state; across repos
  only dependency-store reads, `--version`/`--help` and opt-in external queries are shared.
- **The proxy transforms change behaviour.** `subagent_model` and `subagent_effort` trade
  quality for cost and are off by default; measure them on your own tasks.
- **API maps and public symbols are line-based**, not parsed.
- Hooks don't see `@file` mentions or commands injected by skills.
- A project-level install next to a global RTK hook races. Use `--global` for
  deterministic behaviour.
- **Windows:** the daemon uses loopback TCP with a per-start token; content-keyed sharing
  between worktrees and dependency stores is Unix-only.

## Benchmark (v0.2.0): rma vs RTK

Setup: `scripts/bench.sh`, Claude Code 2.1.346, model Haiku, `claude -p` on a fixed
commit of this repo. Each configuration runs the same prompts in a fresh clone; all
configurations are interleaved within each round (8 rounds) so they share the environment.
Workloads: **single** (one agent), **multi** (an orchestrator and three parallel
subagents), **sessions** (three independent sessions on the same repo). Token figures
come from the session transcripts of every agent (main and subagents); cost from
Claude Code's `total_cost_usd`. Significance: Welch's t on cost per run (|t| ≥ 2 means a
real difference at roughly 95%). Raw runs are not committed (they hold local paths); the
summaries are in `bench/results/2026-12-14-*`.

### Final ranking (shipped defaults, `bench/results/2026-12-14-haiku-final`)

Mean rank over cost, tokens of all agents, input tokens, output tokens, peak context,
mean context, tool output in context and answer keywords (1 = best):

| rank | config | score |
|---|---|---|
| 1 | **rma** | 1.46 |
| 2 | RTK | 1.50 |

rma relative to RTK (negative = rma spends less):

| metric | single | multi | sessions |
|---|---|---|---|
| cost | +1.4% (t +0.10) | −0.4% (t −0.12) | −2.3% (t −0.24) |
| tokens, all agents | +4.6% | **−3.8%** | −0.6% |
| output tokens | +0.7% | **−3.0%** | +3.0% |
| peak context | +0.6% | +1.9% | **−3.0%** |
| mean context | +0.9% | +0.2% | **−2.8%** |
| tool output in context | **−1.4%** | +0.6% | **−4.8%** |
| answer keywords | **+4.3%** | equal | **+4.3%** |
| requests per run | 3 vs 3 | 12 vs 13 | 11 vs 11 |

**Reading:** rma ranks first on mean rank, but **no cost difference is significant**: on
these short tasks rma and RTK are a statistical tie. In 83 paired rounds across all
clean benchmarks, rma beat RTK on cost in about half. The deciding factor was the model,
not rma's mechanics: when rma won, the agents made 1–3 fewer tool calls and wrote
150–1,160 fewer output tokens; when it lost, the opposite. Tool output in context was
lower with rma in both cases.

### What each change did (A/B, 8 rounds each, cost vs RTK)

| experiment | single | multi | sessions | kept? |
|---|---|---|---|---|
| start-of-agent note for every agent | −5.0% (t −0.84) | −0.3% (t −0.08) | +3.3% (t +1.13) | subagents only |
| no note at all | −2.1% | **+7.3% (t +2.11)** | −1.7% | no |
| subagent note + "search with `rg -C 6`" | | **+7.6% (t +4.05)**: tool output +25% | | reverted |
| proxy, subagent effort `low` (P6) | | +2.2% (t +0.69), was +4.0% without | | opt-in |
| full repo map injected into every agent | | +8–12% mean context | | off by default |

The only significant results were negative: **without the subagent note, multi cost 7.3%
more than RTK**, and the `rg -C` advice made subagents read far more. Both shaped the
defaults: the note goes to subagents only, without search advice.

### Where the tokens go

Per multi run (~250K tokens over all agents): ~85% is the system prompt, tool definitions
and history re-sent on every request (subagents: ~11 of 13 requests). Tool output is ~6K
tokens. About 65% of output tokens are hidden reasoning (`thinking: adaptive`,
`effort: medium` in every request). So the levers are the number of requests, what stays
in context, and generated tokens, not output filtering alone. The proxy's per-subagent
model (P5b) targets the price of those tokens: with a Sonnet orchestrator and Haiku
subagents it cut cost by 67.8% (see the top of this README,
`bench/results/2026-12-14-sonnet-route`).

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

## Benchmark (M7): sessions on different repos

`WORKLOADS=repos scripts/bench.sh` (haiku, 3 runs per config, $0.13 in total): three
sessions started together, each in its own small Rust repo (different code, all using the
`anyhow` crate from the local Cargo registry), one rma daemon. Each session explains its
own `main.rs` and how anyhow's `Context` and `Error::chain` work. Full table:
[bench/results/2026-12-11-haiku-m7/summary.md](bench/results/2026-12-11-haiku-m7/summary.md).
This is a separate scenario; its numbers are never pooled with the same-repo ones.

| config | cost USD (3 sessions) | input tokens | turns | answer keywords |
|---|---|---|---|---|
| none | 0.0135 (0.0123–0.0144) | 274,776 | 15.7 | 100% |
| rtk | 0.0144 (0.0132–0.0151) | 323,497 | 17.0 | 100% |
| rma | 0.0138 (0.0127–0.0153) | 307,288 | 17.3 | 100% |

- **Hit rate: 3% of cache lookups overall (0.3 served of 9 per run); 1 hit in 9 runs'
  worth of dependency reads.** Cost differences are within noise. No saving is shown.
- Why so low, from the ledger (30 Bash calls on the anyhow sources across the 3 rma runs):
  - 18 were **not wrapped** (`not-allowed`). The sessions `cd` into the registry, and
    Claude Code's shell keeps that cwd. RTK 1.3.0 reads the allow rules from its
    process's cwd, where there is no project settings file, so it returns no decision.
    rma only wraps what RTK allows, and won't run RTK from the project dir to get an
    `allow`: that would skip Claude Code's prompt for reads outside the project.
  - 3 were plain `sed -n` (RTK doesn't rewrite it: `no-rewrite`).
  - 9 were wrapped: 8 misses, 1 hit. Each session phrases its own `rg` patterns and
    `sed` ranges, so identical commands across sessions are rare, even on the same files.
- What works, by test rather than by this benchmark: identical dependency reads from
  different repos share one entry (integration test
  `dependency_reads_are_shared_between_sessions_in_different_repos`, and a dry run through
  the real hook). The cross-repo API map wasn't exercised: these repos depend on a
  registry crate, not on another local repo.

## Speed against RTK (v0.2.25)

Median time in ms on Linux (Intel i5-12450H, RTK 1.3.0, 2027-01-01), measured on the build
that became v0.2.25. Large repository: 20,000 files, 60 interleaved runs; hook: 100.

| Operation | RTK | rma |
|---|---|---|
| Hook, command left alone | 6.7 | 8.9 |
| Hook, `git status` | 14.0 | 16.5 |
| Repeated `git status`, large repository | 27.9 | 12.4 |
| Repeated `grep`, large repository | 55.1 | 26.9 |

A repeated command is served sooner from the cache, but the hook adds about 2 ms to each call.
The first run of a command in a large repository looked about twice as slow as RTK, from a
single sample. These are times, not token savings.

## Lessons learned while benchmarking (December 2026)

The v0.2.0 comparison against RTK and other token-saving tools went wrong several times
before it produced numbers worth publishing. What happened, and what we changed, so
others can avoid the same mistakes.

### 1. The benchmark found a bug that hid every cross-agent cache hit

In the first comparison runs, rma served **0 of 31** cache lookups between subagents.
Subagents run read-only commands as chains (`git status && git ls-files | head -100 &&
rg …`). The hook wraps each segment as `rma exec … -- <cmd>`, but the PostToolUse handler
only recognised a *single* `rma exec`. It took every wrapped chain for a write and bumped
the repo's cache epoch when the call finished, which threw away everything stored so far.
The fix judges each segment by the command inside `rma exec … --`. A regression test now
replays the sequence the benchmark hit: agent A's chain, A's PostToolUse, then agent B
expecting a hit. After the fix, live runs show hits between subagents and between
independent sessions.

**Lesson:** unit tests passed because each one checked a single step. The bug only showed
up end to end (Pre → run → Post → another agent). Test whole hook sequences, not single
events.

### 2. Other tools' installers wrote outside the sandbox we gave them

To compare fairly, each tool's installer ran with `HOME`, `XDG_*` and the working directory
pointing at a throwaway directory. Its hooks were then copied into the benchmark clone's
project settings only. That was not enough. These versions wrote into the **real** home
directory or into the current directory anyway:

| Tool (version) | What it wrote outside the sandbox |
|---|---|
| tokenade-cli 2.0.17 (git `93acbd34`) | appended ~4 KB of instructions to `~/.claude/CLAUDE.md` and `~/.copilot/copilot-instructions.md` (keeping `*.tokenade-original` backups); created `~/.cursor/rules/tokenade.mdc`, `~/.cline/rules/tokenade.md`, `~/.tokenade/` |
| squeez 1.50.0 | `~/.claude/squeez/` (session data, written by its hooks at run time) |
| lean-ctx 3.12.19 | when run from the project directory: `.claude/settings.local.json` (its hooks, live in the developer's own session at once), `AGENTS.md`, `LEAN-CTX.md`; at run time `~/.local/share/lean-ctx`, `~/.local/state/lean-ctx` |

Everything was restored from the tools' own backups or moved aside. We are not saying this
was intended: these tools are meant to be installed globally, and they probably find the
home directory without reading `$HOME`. It still means that **installing a tool
"temporarily" for a comparison can change every later Claude Code session on the
machine**.

**Lesson:** run third-party agent tooling only in a container or VM, and diff the real
`~/.claude`, `~/.copilot`, `~/.cursor`, `~/.cline` and `~/.local` before and after. We no
longer run these three tools on a developer machine. Their published numbers are listed
in [docs/STRATEGY.md](docs/STRATEGY.md) as *their claims*, not our measurements.

### 3. A changed environment can masquerade as a result

The tokenade edit to `~/.claude/CLAUDE.md` added ~1.7K tokens to the system context of
**every** later `claude -p` run, whatever the configuration. rma's cells were re-run after
a fix, so all of them ran in the heavier environment, while most of RTK's ran before the
edit. The report showed rma paying a constant +1.2K tokens per request. That looked like
rma overhead, but it was not. The clue was the size of the *first* request of each run:
18.3K tokens in early rounds and 20.0K in later ones, **for every configuration**.

**Lessons:**
- Interleave configurations within each round, never re-run one configuration alone later.
- Record and compare the first-request context size per run: it must not drift.
- When the baseline moves, look at instruction files (`CLAUDE.md`, rules) first.

The polluted results were discarded. The published comparison was re-run from scratch,
interleaved, in the restored environment.

### 4. Where the tokens actually go

Transcripts of the runs (main agent and subagents) show that **tool output is only a few
percent of the tokens**: about 6K tokens per run, against 250K–600K tokens of context
re-read over all requests. The system prompt and history are re-sent on every turn, so
the number of requests dominates, followed by what stays in the context (subagent reports,
injected maps). Two consequences for rma:

- The full repo map (~1.6K tokens) injected into every agent cost more than it saved: it
  rides along in every request. It is now off by default. Instead, rma injects a one-line
  orientation (branch, working-tree state, top-level layout) that saves the first
  `git status`/`ls` call.
- rma injects a short note into subagents: keep the report to what the caller needs and
  batch independent read-only commands (`[guidance]`, on by default; the main agent's
  note is off by default, `[guidance] main`).

### 5. Small prompt changes can backfire, and only an A/B shows it

Advice that sounds efficient ("search with context, `rg -n -C 6`, so a match needs no
separate read") made subagents pull 25% more tool output and cost 7.6% more (t +4.05).
Removing the subagent note altogether cost 7.3% more (t +2.11). Every behavioural change
now goes through an interleaved A/B before it becomes a default, and a change that
doesn't clear noise doesn't ship as "a win".

### 6. A leftover process silently invalidated a variant

A benchmark interrupted mid-run left an `rma-proxy` (older binary, another data dir)
listening on the bench port. `rma proxy start` saw a healthy proxy and reused it, so a
later variant ran through the old proxy and recorded its usage elsewhere: no error, just
wrong data. The proxy's health endpoint now reports an instance id (config + data dir);
`start` reuses only its own and otherwise fails, and the bench aborts if the proxy
doesn't start.

### 7. Usage limits produce plausible-looking failures

When the account hit its usage limit, `claude -p` still exited 0 and wrote a result
("You've hit your … limit") with `is_error: true` and tiny costs. 50 of 72 runs of one
benchmark were such results. The report and the watcher now flag them; they are removed
before any summary.

## Troubleshooting

- **Old version after updating.** Check `type -a rma` in Bash or `Get-Command rma -All`
  in PowerShell. Put the updated directory first on PATH and reopen the terminal.
- **No savings.** Run `rma doctor`, `rma daemon status` and `rma gain`. Check the
  hook location, trust and command eligibility before changing allow rules.
- **An agent answered and then exited with an error.** v0.2.25 warns once on
  resumption and continues after confirmed exit. If exit is uncertain, check
  the previous CLI process before retrying. A lost native session can restart
  from a conversation snapshot.
- **The panel misses a resize.** Ctrl+L redraws it. If both resize checks report
  zero bytes in a sandbox, retry in a terminal that allows local socket traffic.
- **Hook tests report `daemon did not start`.** On Unix, a long temporary path
  can exceed the socket address limit. Set `TMPDIR` to a short writable directory.

## Development

From the workspace root, with Rust, rustfmt, Clippy and Python 3 installed,
run the workspace checks and the Linux terminal tests. The latter use a
pseudo-terminal and fake agents, so they need no provider credentials.

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo build --locked -p rtk-mult-agent --bin rma
python3 scripts/test-tui-bench.py
python3 scripts/tui-bench.py target/debug/rma --check
```

One local pre-release run drew 54 frames for 200 steps and four frames
during four seconds of agent silence. The idle chat wrote zero bytes and
there were no full clears outside resizing. These measurements describe
terminal output, independent of the API cost benchmarks above. The check
also verifies typing (at most 200 bytes per key) and draft preservation
across 110 → 80 → 110 columns. See [next steps](docs/NEXT_STEPS.md).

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
| M7 | Sessions on different repos: dependency-store content cache, cross-repo map, repo-independent allowlisted cache, `gain --by-repo`, N-repo benchmark | done |
| M8 | v0.2.0: test-runner/linter cache, own permission check, richer map + orientation line, subagent note, `git ls-files` compaction, API proxy (usage, dedup, routing, per-subagent model and effort), Windows, CI on Linux/macOS/Windows, releases, benchmark vs RTK | done |
| M9 | `rma chat`: conversations between Claude Code, Codex and others, team and fusion modes, MCP tools (`rma mcp --team`) | done |
| next | crates.io publish of the current version; routed effort (`subagent_effort` + `subagent_model`) A/B; RTK upstream PR [rtk-ai/rtk#5498](https://github.com/rtk-ai/rtk/pull/5498) (`rtk read --range`, issue #4111) in review. Prompt and state: [docs/NEXT_STEPS.md](docs/NEXT_STEPS.md) | planned |

## Licence

Apache-2.0, see [LICENSE](LICENSE). rtk_mult_agent does not include, link or depend on
RTK's BUSL-1.1 components (`rtk-engine`, `rtk-proxy`, plugin). Note that RTK's default
`rtk` binary does contain BUSL-1.1 code. Use `rtk-oss` if you need an Apache-2.0-only stack.
