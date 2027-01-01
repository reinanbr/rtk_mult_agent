# Conversations with multiple agents

Run `rma chat --agents claude,codex` after signing in to the two CLIs.
Check the displayed providers before typing. A prompt can charge both accounts.
The executable must come from this checkout while developing:

```sh
cargo build -p rtk-mult-agent --bin rma
target/debug/rma chat --title "Cache design"
```

Try these one line at a time:

```text
/debate Should we share cache entries across worktrees?
/round
/codex Which of Claude's objections has the strongest evidence?
/summary
/history
/checkpoint design
```

Start another chat for an unrelated or confidential topic. A directed message
selects who answers. Treat the conversation as shared with its participants.

In a terminal you can type a correction during a response. It is stored
for the next turn. A new `/ask`, `/reply`, `/debate` or `/AGENT` interrupts
current work and redirects the conversation. Already completed messages stay
in history. Use `/stop` to cancel without sending another prompt.

## Scripts

```sh
rma chat send --agents claude,codex --json /debate "How should we test this?"
rma chat send --session ID /round
rma chat show -s ID from=codex round=2
rma chat import web answer.txt -s ID --reply-to m0001 --origin "ChatGPT Web"
```

Use `--auto --rounds 3` on a new chat or on `send` to authorize automatic
rounds. Each agent invocation may cost tokens. `--anonymize` persists for
that conversation, including prompts exported after a restart. For sensitive
text prefer interactive input, since script arguments can appear in shell
history and process listings. Use `--agents` to select an explicit group.
Omitting it selects enabled agents whose executables are installed, plus
enabled manual participants. Resuming keeps the original participants.

## Local history

```sh
rma chat list
rma chat --resume                 # most recently updated
rma chat --resume ID
rma chat export ID --json --output review.json
rma chat export ID --output review.md
rma chat restore ID design      # prints the new ID
rma chat delete ID --yes        # includes local checkpoints
```

Choose a private output directory outside version control. Export files are
created exclusively. The default data location is
`~/.local/share/rtk_mult_agent/chats/ID` on Linux, subject to the existing
`RMA_HOME` and XDG overrides. Local history and exports are plaintext. Avoid
placing the data directory inside a repository. Deletion leaves independent
exports, restored copies and the CLIs' own records alone.

## Architecture

The CLI owns the terminal. The collaboration library routes messages, projects
context for each recipient and invokes adapters. The existing peers mailbox
addresses live Claude processes and expires messages. Hook checkpoints still
restore Claude transcripts with `rma sessions` and `rma restore`. Conversation
checkpoints live alongside the chat and include every participant.

- `session.json` tracks the active run. The engine holds an OS lock while
  coordinating agents. A separate lock protects short writes by other processes.
- `messages.jsonl` keeps original contributions with local IDs, reply links,
  recipients and round. `context.jsonl` records incremental changes. Incomplete
  trailing lines are ignored after interruption and removed on the next append.
- `context.md` and category files are derived views. Only the user can establish
  facts and decisions. Agent notes remain attributed claims.
- Each agent has its own delivery cursor, token counters and native session.
  A checkpoint restore creates a new conversation and clears native session
  references to prevent later messages leaking into the restored branch.
- The [Claude Code CLI](https://code.claude.com/docs/en/headless) returns JSON
  with a session ID. [Codex exec](https://developers.openai.com/codex/noninteractive/)
  returns JSON Lines with a thread ID. Resume uses that specific ID. Both run
  as separate processes. No ChatGPT Web login or cookie is used.

## Data and permissions

By default (`access = "full"`) Claude Code and Codex do in the project what they
do on their own: read, edit and run commands, with your settings, instructions,
hooks and MCP servers.

- Claude Code accepts edits inside the project. Anything else needs one of your
  allow rules. Codex runs in its `workspace-write` sandbox.
- Nobody can answer a permission prompt during a turn, so such calls are refused.
  The chat lists what Claude Code was refused, so you can add a rule.
- Agents that can edit take turns, also in debates, so they don't overwrite each
  other. In that case the second one can see the first one's file changes, even in
  independent mode. The chat lists the files each one changed.
- They are told to change things only when you ask, not when another agent does.
  This is an instruction, not a barrier. Commit before you ask for large edits.

`rma chat --access read` allows only reading files, `--access none` only talking
(for that run, also with `--resume`; `access` in an agent's section makes it
permanent). Use `none` for sensitive discussions. `/attach FILE` sends one file.
Codex can read files outside the project with `read` or `full`, beyond this
repository. A custom command is a trusted program running under your OS account.
Only configure binaries you trust. The broker never interprets an agent reply
as shell input. Treat suggestions, links and exported Markdown as untrusted.

Secret detection is best effort. Optional pseudonyms replace common identifiers
and configured words in prompts. The local lookup table and history still
contain personal data. Use anonymization from the start of a new conversation.
Changing the setting cannot retract earlier data. Provider retention, login,
billing and model limits are controlled by each provider.

## Commands

### Team mode

`/team GOAL` lets the agents work until the goal is reached, on any kind of project:

```text
/team Write a CLI that summarises vendas.csv, with tests and a README
```

1. The lead (`moderator`, else the first agent) looks at the project and records tasks.
   Another agent examines the plan.
2. Each task is done by its owner, then reviewed by another agent, which approves it or
   sends it back. After three returns it changes hands.
3. When no task is open, two agents check the whole goal. What is missing becomes a new
   task; the goal is reached when both say so, and the last one writes the report.

Tasks the plan marks `[parallel]` (different files, no need of each other's result) are done at
the same time, one per agent, reviews included; the others one after the other, because the
agents share the same files. `parallel = false` turns this off. Write at any time: the next turn
sees it, and the final check covers it. `/tasks` shows the board, `/pause`, `/stop` and
`/resume` work as usual, also after a crash. The team stops and asks when every agent is
blocked on a task, after three turns without progress, or after `team_max_turns` (60;
`--turns N`). If an agent fails (a usage limit, a timeout), the others take over its work;
with one agent left, that agent also reviews its own work. Team mode needs
`access = "full"`. The agents are told never to commit, push, publish, deploy, send
messages or spend money unless you ask. That is an instruction, not a lock: the limits are
each CLI's own permission rules and sandbox.

Claude Code refuses commands your own rules don't allow, because nobody can answer its
question in a chat; the chat names them. `/allow Bash(python3 *)` (or `--allow`, or `allow`
in its config section) lets it use them, for that conversation only; your deny rules still
win. A program such as `python3` or `npm` can do anything your account can, so allow only
what you would approve by hand. Codex runs commands in its own sandbox, which writes only
inside the project.

Every turn is a full agent run, so a goal costs several times what one agent alone would.

### One agent made of all: `rma one`

`rma one` (the same as `rma chat --mode fusion`) shows a single voice. A question is answered as
with `/think` below. If the message asks for work, the agent that would write the answer
writes the tasks instead, from what all of them proposed; then the team does them as above,
without the separate plan and plan review, with one final check whose report is the answer.
A greeting or thanks takes one round. `/history` shows everything behind it, `/tasks` the board.

### The screen

The box at the bottom takes Alt+Enter for a new line, pastes of several lines, Up and Down for
earlier messages, Tab for commands (`/`) and project files (`@`). `?` in an empty box lists the
keys. Above it is what each agent does now:

```text
 ⠹ claude  Running · 1m12s · 4 reads, 2 edits +24 −9 · context 38%
   ├ ✓ Read src/chat.rs, src/ui.rs
   ├ ✓ Edited src/chat.rs  +24 −9
   └ ▸ Running cargo test  18s
 ⠹ codex   Writing · 41s
   └ ▸ The problem is in hide(), which erases before…
 ◦ tasks 2/5 · doing t3 render.rs · ctrl+t
```

- A step is going on (`▸`), done (`✓`) or failed (`✗`, with the last error line when available).
  Codex commands show the supplied exit code. For failed Claude Code Bash calls, rma reads
  a leading `Exit code N` line. A subagent's work is one line under the call that started it.
- The answer is shown as it is written, at most three rows, and goes to the conversation whole
  when it is complete. It is for your eyes only: other agents get the message, never the preview.
  In `rma one` only what you would be shown anyway is previewed.
- What a CLI doesn't tell is not shown. Claude Code tells the size of its context window with its
  first answer, so the share appears from the second turn. Codex sends no text as it writes, no
  lines added or removed and no context size.
- After 20 s without an event the panel says for how long. A wait for a limit counts down.
- What you write while they work waits over the box until an agent is about to read it: Up takes
  it back. What nobody read starts the next turn; after a stop it returns to the box. It survives
  a closed terminal.

| Key | |
|---|---|
| Ctrl+O | every step as it ends; in `rma one` also what the agents write to each other |
| Ctrl+T | all tasks and plans, or one line |
| Ctrl+R | search what you sent: again for older, Enter takes it into the box |
| Ctrl+G | write in `$VISUAL` or `$EDITOR` |
| Ctrl+L | draw the panel again |
| Esc, Ctrl+C | clear the text (Ctrl+C), then stop the agents, then leave |

`/status` sums up agents, models, access, context and tokens. `/focus` leaves only your request,
a line of what was done and the answer. `/transcript` opens everything in `$PAGER`. `/copy [id]`
copies an answer with the system's tool (`wl-copy`, `xclip`, `xsel`, `pbcopy`, `clip`) or, over
ssh or without one, by asking the terminal (OSC 52; not every terminal accepts it).
`/diff` lists what is not committed in the project, whoever changed it; `/diff FILE` shows it.

A run ends with its time, the files changed and the tokens used. Settings, in
`[collaboration.screen]`: `notify` (`off`, `bell`, `desktop`) for permission questions and work of
more than half a minute, `reduced_motion`, and `status_line` (here only: `/statusline`).
Pipes and `TERM=dumb` get plain lines instead.

The panel is drawn in place in the normal screen, so scrolling, searching and copying are the
terminal's own. Only rows that changed are written, in one write, never erased first; while agents
work, once a second, the rows with a clock.

### Permission questions

In a terminal, a call Claude Code may not make by your rules is put to you in the chat, with
the whole command. Choose with the arrows and Enter, or type: `y` once, `a` always for the programs shown (it adds `/allow` rules to this
conversation), `all` everything until you leave the chat, `n` no. Your deny rules win and are not
asked about. For
`git`, `adb`, `npm` and the like only the command shown is allowed: `git status`, not `git push`.
Shells, `sudo`, `rm`, `xargs` and commands with `$(…)` can't be allowed for good.
Without an answer for ten minutes the agent goes on without the call. Outside a terminal
(`rma chat send`, MCP) nobody can be asked and such calls are refused.

Codex never asks: its sandbox decides. It writes only in the project and has no network or local
ports. `/allow network` lifts the second limit for the conversation; its commands can then also
send data out.

### Fusion: `/think`

`/think QUESTION` gives one answer made of what all agents think:

1. The agents answer at the same time, without seeing each other's answer.
2. One of them, in a new CLI session and without being told who wrote what, writes the
   single answer. A different agent does it for each question.
3. If it finds a conflict that matters, the agents criticise each other's answers first.
   The chat then says `diverged on: …`. A dispute that stays open is named in the answer.

That is three agent runs, or six after a conflict. Nobody edits files. `/history type=draft`
shows what lies behind an answer. If only one agent could answer, the chat says so. What
is combined are the answers and their reasons: the models' internal reasoning is not
available. Use `/team` to act on the result.

Does it answer better? Measured once, small, 2026-12-29 (`scripts/fusion-blind.py`: Claude
Haiku and Codex at low effort, two graders without names, 0 to 10):

| | Claude alone | Codex alone | Fusion |
|---|---|---|---|
| 6 code reviews with planted defects | 7.9 | 9.0 | 9.3 |
| 8 questions about this repository | 9.2 | 9.6 | 9.6 |

So it was about as good as the better agent, without knowing beforehand which one that is.
The lead over the better one is within the noise (4 better, 2 worse, 8 equal). The judge's
rules were corrected on an earlier run of the same questions, and larger models may differ.
Use it where a miss is costly, not for everyday questions.

### From inside Claude Code or Codex (MCP)

```bash
claude mcp add --scope user rma-team -- rma mcp --team
codex mcp add rma-team -- rma mcp --team
```

Then ask in your own words: "ask Codex what it thinks of this", "do this with the team".
The tools are `ask_agent`, `think_together` (fusion mode), `team_start`, `team_status`, `team_say` and `team_stop`.

- `ask_agent` and `think_together` never edit: the agents get `access = "read"`, or less if you configured less.
- `team_start` runs the team in the background with the rules above. Each one is an
  ordinary conversation: `rma chat show --session ID`, or `rma chat --resume ID` once it has
  stopped.
- The agents stop when the session that started them ends. The next session on the project
  can go on with `team_say`.
- The assistant that calls the tools can't widen permissions: `/allow` and other commands
  stay yours (`allow` in the config applies). It reaches only conversations started this way
  on the same project, and what it writes for you is marked as such to the other agents.
- One team works on a project at a time, and an agent of a team can't start another.

### Modes

Use `/mode NAME` to change how plain text is routed. The name is one of
`room` (the default), `independent`, `collaborative`, `debate`, `directed`, `moderator`, `team`
or `fusion`. Room is a meeting: everyone answers at once in its own voice, and a request for
work is talked over, planned, shared out, done in parallel and reviewed, like `rma one` but in
every voice. Independent gives each agent a separate turn. Collaborative is a conversation:
all answer at once, then each takes up what the others said, round after round. Debate freezes the input for each round.
Directed requires a named recipient. Moderator adds a moderator turn each
round. Choose a participating moderator in [config.toml.example](../config.toml.example).

- `/all TEXT` requests one independent round. `/debate TEXT` starts a debate.
  A discussion goes on by itself until every agent says it has nothing to add,
  at the latest after `max_rounds` (8). What you type meanwhile reaches the agents
  on their next turn. With `--step` (or `require_user_approval = true`) each round
  waits for `/round`. After the end, `/round`
  extends it by one, up to 20. A moderator can speak at
  the end of the debate. `/summary` also invokes an agent.
- `/claude TEXT`, `/codex TEXT`, `/ask codex m0002 TEXT` and `/reply m0002 TEXT`
  select a speaker or reference a message. Use `/show m0002` to inspect one.
- `/pause` waits for current work, `/stop` cancels it, `/resume` continues
  or retries missing replies, and `/quit` leaves the chat. After a crash,
  run `rma chat --resume ID` and check `/history` before retrying. The CLI
  processes piped commands sequentially. Use a terminal for live interruption.
- `/agents` shows providers and reported usage. `/history from=codex to=claude
  round=2 type=critique` combines filters. Omit any filter or use `last=5`.
- `/context`, `/pending`, `/consensus` and `/disagreements` show structured notes.
  Agreements are attributed statements, not a vote. `/fact TEXT`,
  `/hypothesis TEXT`, `/decide TEXT`, `/accept c1` and `/close c1 TEXT`
  update the context. `/attach PATH` shares a single text file up to 256 KiB.
- `/export review.json` or `/export review.md` writes a new file.
  `/checkpoint NAME` snapshots the conversation. `/help` prints the guide.

The broker sends unseen records when resuming. Lost or oversized native
sessions restart from a snapshot. The snapshot uses a summary when available
and lists older contributions by ID. The session token budget checks reported
usage before each turn. Concurrent requests can exceed that threshold. Agents
without usage reports, including manual imports, cannot supply an exact cost.

## Manual and HTTP bridges

For a one-off guest, use `rma chat prompt web -s ID -o question.md`. Inspect the
file before sharing it. Save the external reply as UTF-8 and enter
`/import web answer.txt` in the chat. Use `/round` to incorporate the reply.
For recurring exchanges enable the manual agent in the example configuration,
start with `--agents claude,codex,web` and paste each indicated outbox file into
the same external conversation. `/prompt web` prints a self-contained snapshot.

For an authorized local integration, run
`rma chat serve -s ID --token-file /private/new-file`. The server binds to
127.0.0.1 and prints the chosen port. Keep this process in a separate terminal.
The new file contains a bearer token granting access to the entire history,
including original personal data. Keep it outside the project. Use the
`Authorization: Bearer TOKEN` header for every request.

- `GET /v1/messages?after=m0003` returns newer records.
- `GET /v1/prompt?agent=web` returns Markdown.
- `POST /v1/messages` accepts JSON such as
  `{"sender":"web","content":"A second hypothesis","reply_to":"m0001"}`.
  Importing a reply does not start a paid turn.

Stop the server with Ctrl+C to invalidate its token. Delete the token file
afterwards. Stop the server before deleting its conversation.
