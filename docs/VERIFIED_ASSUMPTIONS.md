# Verified assumptions (M0)

Everything `rtk_mult_agent` builds on, with the source of each claim. Re-check this file
whenever Claude Code or RTK changes a major/minor version; `scripts/probe-hooks.sh`
re-runs the empirical part.

## Sources and versions

| Tag | Source |
|---|---|
| **[DOC]** | Claude Code hooks reference, `https://code.claude.com/docs/en/hooks.md`, fetched 2026-12-11 |
| **[PROBE]** | Observed with Claude Code **2.1.345** (`claude -p`, haiku), isolated settings (`--setting-sources project --settings …`), recorded payloads in `tests/fixtures/claude-code-2.1.345/` |
| **[SRC]** | RTK source, `github.com/rtk-ai/rtk` commit `771733e` (2026-12-10). `Cargo.toml` says `0.49.0` but tags are `dev-1.4.0-rc.*`; the version field is stale |
| **[BIN]** | Locally installed `rtk 1.3.0` (full edition) |

Anything not tagged is our inference and is labelled **UNVERIFIED**.

---

## 1. Hook events that matter to us

All exist [DOC]. The ones we use:

| Event | Fires | Can block? | Can rewrite? | Can inject context? | Our use |
|---|---|---|---|---|---|
| `SessionStart` (matchers `startup/resume/clear/compact/fork`) | session start/resume/compaction | no | no | `additionalContext` | F5 map, reset "seen" state on `compact` |
| `SubagentStart` | subagent spawned/resumed | no | no | `additionalContext` (into the subagent) | F5 map, register agent |
| `PreToolUse` | before every tool call | `permissionDecision: deny` / exit 2 | `updatedInput` (replaces **entire** `tool_input`) | `additionalContext` (next to tool result) | F1 wrap, invalidation, F3 hard limit |
| `PostToolUse` | after a tool call succeeds | `decision: block` only *annotates*; tool already ran | `updatedToolOutput` (must match tool's output shape) | `additionalContext` | F2 ledger, invalidation, F3 soft warning |
| `PostToolUseFailure` | after a tool call fails | — | — | `additionalContext` | ledger + invalidation for failed writers |
| `SubagentStop` | subagent finishes | `decision: block` + `reason` → **subagent keeps running** | **no** | `additionalContext` (to the subagent) | F4 enforcement |
| `PreCompact` / `PostCompact` | context compaction | — | — | — | F1 "seen" reset |
| `SessionEnd` | session ends | — | — | — | cleanup |
| `PreSkillShellCommand` | shell cmd injected by a loading skill | block only | **no** (`updatedInput` is treated as deny) | — | not used; those commands bypass us |

Also exist but unused: `Setup`, `UserPromptSubmit`, `UserPromptExpansion`, `PermissionRequest`,
`PermissionDenied`, `PostToolBatch`, `Notification`, `MessageDisplay`, `TaskCreated`,
`TaskCompleted`, `Stop`, `StopFailure`, `Interrupt`, `TeammateIdle`, `InstructionsLoaded`,
`ConfigChange`, `CwdChanged`, `DirectoryAdded`, `FileChanged`, `WorktreeCreate`,
`WorktreeRemove`, `PreModelSwitch`, `PostModelSwitch`, `Elicitation`, `ElicitationResult` [DOC].

Hook handler types: `command`, `http`, `mcp_tool`, `prompt`, `agent` [DOC]. We use `command`
(we control fail-open behaviour; an `http` hook straight to the daemon is a possible later
optimisation).

## 2. Payloads

### Common fields [DOC] [PROBE]

`session_id`, `prompt_id` (absent before first input), `transcript_path`, `cwd`,
`scratchpad_dir`, `permission_mode` (not on every event), `effort.level`, `hook_event_name`.
Observed extra fields not in the docs' common table: `model`, `context_window.context_window_size`
(on PreToolUse/SubagentStop) [PROBE].

### Agent identification — the key question

| Situation | `session_id` | `agent_id` | `agent_type` | Source |
|---|---|---|---|---|
| Tool call by the **main/orchestrator** agent | session | **absent** | absent (present only with `--agent`) | [PROBE] |
| Tool call **inside a subagent** | **same as parent** | `"aed1bdbd8276c42ec"` | `"general-purpose"` | [PROBE] |
| `SubagentStart` / `SubagentStop` | same as parent | same id as the subagent's tool calls | agent type | [PROBE] |
| `PostToolUse` on `Agent` | parent | absent | — | `tool_response.agentId` = subagent's id [PROBE] |

**Conclusion:** `AgentId = (session_id, agent_id.unwrap_or("main"))`. Subagents share the
parent's `session_id`, so per-session budgets naturally include subagents. Agent ids are
stable across the subagent's whole run (same in SubagentStart, its tool calls, SubagentStop).
Internal agents (prompt suggestions, `/btw`) also fire `SubagentStop`, with `agent_type` empty
[DOC]; we ignore empty `agent_type` in F4.

### Event-specific shapes (abridged; full recorded payloads in fixtures)

- `PreToolUse` Bash: `tool_name`, `tool_use_id`, `tool_input = {command, description, timeout?, run_in_background?}` [DOC][PROBE].
- `PreToolUse` Write/Edit/Read: `tool_input.file_path` is **always absolute** (`~` and relative paths expanded before hooks run) [DOC].
- `PostToolUse` Bash: `tool_input` is the **input that actually ran** (i.e. after any `updatedInput` rewrite); `tool_response = {stdout, stderr, interrupted, isImage, noOutputExpected}`; `duration_ms` [PROBE].
- `PostToolUse` Agent, **background** subagent: `tool_response = {isAsync:true, status:"async_launched", agentId, description, prompt, outputFile, resolvedModel, …}` — **no report, no usage** [PROBE]. Foreground: `status:"completed"`, `content` (report), `usage`/`totalTokens` of the **final request only** [DOC].
- `SubagentStop`: `stop_hook_active`, `agent_id`, `agent_type`, `agent_transcript_path`, `last_assistant_message`, `background_tasks`, `session_crons` [DOC][PROBE].
- `SessionStart`: `source`, optional `model`, `agent_type`, `session_title` [DOC][PROBE].

In this Claude Code version the `Agent` tool launched the subagent **in the background by
default** even in `-p` mode [PROBE]; the parent received the report later as a task
notification, which no hook rewrites.

## 3. What a hook can do

| Capability | Mechanism | Status |
|---|---|---|
| Block a tool call | `PreToolUse` → `hookSpecificOutput.permissionDecision:"deny"` + reason (reason shown to Claude), or exit 2 | [DOC] |
| Rewrite tool input | `PreToolUse` → `updatedInput` (whole object) | [DOC], [PROBE] |
| Rewrite tool output | `PostToolUse` → `updatedToolOutput` matching the tool's shape | [PROBE] on Bash |
| Inject context | `additionalContext` on SessionStart, SubagentStart, Pre/PostToolUse, SubagentStop | [DOC] |
| Force a subagent to redo its report | `SubagentStop` → `{"decision":"block","reason":…}`; the subagent continues; next stop has `stop_hook_active:true` | [PROBE] |
| **Return a result without running the tool** | — | **Does not exist.** Only deny (Claude sees a *denial*) |
| **Rewrite a subagent's final report at SubagentStop** | — | **Does not exist** |
| Rewrite a subagent report seen by the parent | `PostToolUse` on `Agent` (foreground only) or `PreToolUse` on `SubagentHandback` (`tool_input.message`, auto mode, CC ≥ 2.1.271) | [DOC] only; foreground-only path is moot when agents run in background |

Limits and caveats [DOC]:

- `additionalContext`, `systemMessage` and plain stdout are each **capped at 10,000 characters**; over the cap Claude gets a file path + 2,000-char preview and is not asked to read the file.
- Stdout must contain only the JSON object; anything else voids the JSON.
- **Permission rules (allow/deny/ask) are evaluated against the rewritten input**, not what Claude sent. A rewrite can therefore change which rule matches.
- Auto mode: `updatedInput` without `permissionDecision` can be denied with "a hook changed this call's input after auto mode reviewed it". Docs say `command` hooks from settings may change Bash calls without this, "but the denial can still appear". The RTK research agent saw exactly this denial for RTK-rewritten `rg`/`grep` calls in our own session [observed, not reproduced].
- Hooks don't fire for `@file` mentions, for skill-injected shell commands (only `PreSkillShellCommand`, block-only), and a Bash-matcher's `allow`/`updatedInput` have no effect on `Monitor` commands.
- `PostToolUse` matching `Edit|Write` does not fire when a Bash command or an external process writes a file.

## 4. Concurrency of hooks — chaining with RTK

- "When an event fires, its matching hooks **run in parallel**." [DOC]
- When several PreToolUse hooks return different `permissionDecision`s: `deny > defer > ask > allow` [DOC]. All `additionalContext` values are delivered [DOC].
- **Two hooks returning `updatedInput`: the one that finishes last wins, the other's rewrite is silently dropped.** [PROBE] Hook A (instant) vs B (sleep 1s) → `FROM_B` ran; swapped delays → `FROM_A` ran. Resolution is by timing, not by declaration order. Undocumented.

**Consequence:** we cannot install a second Bash rewriter next to `rtk hook claude`. Our hook
must be the **only** `updatedInput` producer for Bash and call RTK itself (§6).

## 5. RTK facts

### Licensing [SRC]
- `src/` (the `rtk` CLI, hook core, filters): Apache-2.0.
- `engine/`: BUSL-1.1. **The default `rtk` binary (incl. the user's local 1.3.0) statically links it.** The `rtk-oss` edition is built without it (`--no-default-features`) and is Apache-2.0 only.
- `proxy/`: BUSL-1.1 (separate binary, `proxy/LICENSE`).
- `plugin/`: `Cargo.toml` says BUSL-1.1 (no LICENSE file in the dir) — **not mentioned in the brief; also excluded.**
- Running either binary as a subprocess is not linking or vendoring, so it is compatible with our Apache-2.0 licence. We support both editions and test against whichever is installed.

### `rtk hook claude` [SRC][BIN]
- Reads the hook JSON on stdin. With the engine build, dispatches on `hook_event_name`:
  - **PreToolUse (Bash)**: rewrites `tool_input.command` (e.g. `git status` → `rtk git status`), emits `updatedInput` (full `tool_input`) + `permissionDecisionReason:"RTK auto-rewrite"`. `permissionDecision` is **`allow` only if the user's own allow rules cover every sub-command**, `ask` for fish wraps, otherwise **unset** (normal permission flow). Deny/defer → no output.
  - **PreToolUse (Read)**: only acts when a user pipeline has a read rule (e.g. `delegate-reads` → deny large whole-file reads with a message pointing at `rtk bulk-read`). This is why the user's matcher is `Bash|Read`.
  - **PostToolUse**: engine pipeline filtering via `updatedToolOutput` (fail-open; disabled by `RTK_POSTHOOK=0` / `RTK_DISABLED=1`).
  - **SessionStart**: only starts `rtk-proxy` when `ANTHROPIC_BASE_URL` is loopback.
- Reads `session_id`/`tool_use_id` only for its own decision log. **Never reads `agent_id`/`agent_type`.** No subagent, cross-agent cache or dedup logic exists in `src/` (an engine-side `dedup` strategy is per-output, BUSL, irrelevant to us).
- Skips commands that already start with `rtk`.

### Permission decisions in practice [PROBE] (rtk 1.3.0, 2026-12-16)
Probed with `rtk hook claude` against a scratch project's `.claude/settings.json`:
- RTK checks **every** segment of a chain. `git status; ls` → `allow`; `cd /tmp && ls`
  with only `Bash(ls *)` → no decision; with `Bash(cd *)` added → `allow`. So agents'
  `cd dir && …` and `… | jq` chains need `cd`/`jq` rules (`rma setup --allow-reads`).
- RTK prints **nothing** for a line it doesn't rewrite: `sed -n 1,5p f`, `echo hi`, and any
  line with a file redirect (`cat a > b`, `rg x > out`, `rg x; echo hi >f`). Those reach
  rma as `no-rewrite` and go through rma's own check (`permissions::own_allow`).
- With `Bash(sed -n *)`, `rg x && sed -n -i s/a/b/ f` → **`allow`**. No allow rule can
  express "sed print only", hence rma's `cache.allow_sed_print` (rma's strict
  `sed -n 'N[,M]p' files` check instead of a rule).
- `tail -n 5 f` with `Bash(tail *)` → `allow`, rewritten to `rtk read f --tail-lines 5`:
  RTK matches rules against the **original** command, not its rewrite.

### Rules on the rewritten command [PROBE] (rtk 1.3.0, 2026-12-17)

Pinned by `crates/rma-hook/tests/rtk_contract.rs`. With an allow rule for `git status`:

| extra rule | RTK's answer for `git status` |
|---|---|
| ask `Bash(git status*)` (original form) | rewrite, no decision |
| ask `Bash(rtk git *)` (rewritten form) | rewrite + `allow` (rtk-ai/rtk#4646) |
| deny `Bash(git status*)` | no output |

RTK reads rules from `$CLAUDE_CONFIG_DIR/settings.json` and the project's
`.claude/settings.json` and `.claude/settings.local.json`. Under `bypassPermissions` it
rewrites without a decision. An env prefix is kept (`FOO=1 rtk git status`) and leaves the
call undecided even with a rule for `git status`. rma checks deny/ask rules against the
rewritten form itself before wrapping or allowing (ledger note `rule-on-rewrite`).

### Auto mode and rewrites (rtk-ai/rtk#4627) [PROBE] (Claude Code 2.1.350, 2026-12-17)
`scripts/probe-4627.sh` (haiku and sonnet, 2–3 rounds per mode). The debug log
(`--debug-file`) marks each local classifier request with `classifier_request_started`,
preceded by `[server-classifier] Bash: no server verdict for this call
(server_input_rewritten)`. None of it shows in `total_cost_usd`.
- Rewrite with **no** `permissionDecision` → 1 classifier request per call (Sonnet 5,
  1.5–2.0 s, ~141k chars of context). No rewrite → none.
- Rewrite + hook `permissionDecision: "allow"` → none, also when the rewrite adds a pipe,
  an absolute binary path or an `env --` wrapper, drops `description`, or comes from an
  untrusted workspace's `.claude/settings.local.json`.
- Rewrite with no decision, but an allow rule covers the **rewritten** command → none.
- `permission_mode` is `"auto"` in the PreToolUse payload.
- **Batch effect (not in #4627):** when one response holds several Bash calls and the hook
  rewrites one of them (even with `allow`), a sibling call that needed review and was not
  rewritten loses the server's verdict too and costs a classifier request (3/3,
  `batchallow` vs `batchnone`). In our 1500-call ledger, true parallel Bash calls are
  rare (2 batches within 300 ms, 6 unrewritten siblings within 1 s).

### `rtk rewrite <cmd>` — documented, read-only [SRC][BIN]
Prints the rewrite, exit codes: `0` rewritten + allow rules cover it, `1` no rewrite,
`2` deny rule matched, `3` rewritten, host decides. Verified: `rtk rewrite "git status"` →
`rtk git status`, exit 3. Compound commands are rewritten per segment
(`FOO=1 git status && ls | head` → `FOO=1 rtk git status && rtk ls | head`); heredocs,
`$(…)` and redirects are **not** rewritten (exit 1).

### Installation [SRC]
- `rtk init -g` edits `~/.claude/settings.json`, **appends** `{matcher, hooks:[{type:"command",command:"rtk hook claude"}]}` to each needed event, keeps other hooks, is idempotent, and `refresh_hook_matcher` rewrites the matcher of **its own** entries on re-run. `rtk init -g --uninstall` removes them. `--dry-run` exists.
- Default matcher `Bash`; `Bash|Read` when a pipeline has read rules.
- No integrity check complains about foreign hooks. `hook_check` warns (once per day) if RTK's hook is missing/outdated — **UNVERIFIED** whether a moved/narrowed RTK entry triggers that warning (test in M1).

### Tracking [SRC]
- `~/.local/share/rtk/history.db` (override `RTK_DB_PATH`). Table `commands(timestamp, original_cmd, rtk_cmd, input_tokens, output_tokens, saved_tokens, savings_pct, exec_time_ms, project_path)` — **no session or agent column**. `hook_decisions` has `session_id` but no output sizes.
- Tokens ≈ chars/4. `rtk gain --format json|csv|text` exists.
- `rtk bypass <cmd>` runs unfiltered; `RTK_DISABLED=1` disables; tee recovery files in `~/.local/share/rtk/tee/` (written on failure ≥ 500 bytes by default).

### Tracking details checked in M3 [BIN][PROBE] (rtk 1.3.0)
- `commands` also has `invocation_id TEXT` (filled for ~26% of rows on this machine). It is
  generated by RTK itself; no environment variable sets it (checked the binary's `RTK_*`
  strings). So it can't carry our session/agent id, and correlation stays heuristic.
- `timestamp` is RFC 3339 UTC with nanoseconds (`2026-12-11T17:38:40.630291048+00:00`),
  written when the command finishes.
- `project_path` is RTK's **cwd** (not the repo root).
- `original_cmd` is the segment without `rtk`, **normalized**: `rtk ls` is stored as
  `ls .`. Matching therefore compares the program and subcommand words, not arguments.
- A Bash call with a pipeline produces one row per `rtk` segment.
- Verified end to end with the real binary (`real_rtk_history_correlation` test, using
  `RTK_DB_PATH` to keep the user's history untouched). We only ever open it read-only.

### M4 checks [PROBE]
- `rtk hook claude` prints nothing for commands that already start with `rtk`
  (`rtk git status`, `rtk bulk-read …`): no rewrite and no permission decision.
- With the decision unset, our wrapped command would be checked against the user's rules
  as `rma exec … -- rtk …`. In `dontAsk` (the probe's mode) and auto mode that is a
  denial; in default mode, a prompt. Hence the wrap policy in ARCHITECTURE §4d.
- `rtk_mult_agent mcp` works with Claude Code (`claude -p --strict-mcp-config`, haiku):
  the tool is discovered through tool search, called, and its text result used.

### M5 checks [PROBE] (Claude Code 2.1.345, `scripts/probe-m5.sh`)
- `SubagentStart` `additionalContext` reaches the subagent; it sees it prefixed with
  `SubagentStart hook additional context:`.
- After a `SubagentStop` block, the **parent** receives the rewritten report (sections,
  284 chars in the probe). With a tiny `max_tokens` (60) the rewrite dropped the substance
  of the answer: the budget must leave room for content (default 800).
- Subagent transcripts (`agent_transcript_path`) carry real `usage` on each assistant
  message, plus `agentId`; a message can appear more than once (dedup by message id).
  Undocumented format, but enough for real per-agent token counts without a proxy.
- Project-settings `permissions.allow` is **ignored in an untrusted workspace** ("this
  workspace has not been trusted"); hooks from project/local settings still run. The
  benchmark passes the same rules with `--allowedTools`.
- Benchmark (haiku, 2026-12-11): agents chain shell commands heavily; all 31 Bash calls in
  the rma runs were chains, so none was cacheable. RTK writes one history row per rewritten
  segment, which makes chained calls ambiguous for attribution.
- Unix socket paths are limited to ~104–108 bytes: a long `RMA_HOME`/`XDG_RUNTIME_DIR`
  made `rmad` fail to bind (fixed: deterministic short fallback path).

### M6 checks (multi-session addendum)
- `session_id` is present in every recorded Claude Code 2.1.345 hook payload: all 10
  fixtures (PreToolUse main and subagent, PostToolUse ×3, SessionStart, SubagentStart,
  SubagentStop ×2, PreToolUse Agent) [PROBE]. Ledger, budgets and cache attribution rely on
  it; the main agent has no `agent_id` and is recorded as `main`.
- Only Claude Code is supported. Codex and Cursor have hook systems, but their payloads
  (and whether they carry a session id) are **not verified**; nothing is claimed for them.
- Benchmark finding: RTK emits no decision for commands it doesn't rewrite (e.g. plain
  `sed -n`), so such calls can't be wrapped (`no-rewrite` in the ledger); chains with a
  command outside the user's allow rules get no `allow` from RTK (`not-allowed`).

### M7 checks (different repos)
- `rtk rewrite` (1.3.0) [BIN]: `docker ps` → `rtk docker ps`, `kubectl get pods` →
  `rtk kubectl get pods`, `gh pr list` / `gh api …` → `rtk gh …`, `cat F` → `rtk read F`,
  `rg …` → `rtk rg …`; **no rewrite** for `cargo --version`, `node --help`, `go version`,
  `npm view react version`. Without a rewrite RTK's hook emits no decision, so rma can't
  wrap those calls unless the session bypasses permissions.
- Cargo git checkouts live in `$CARGO_HOME/git/checkouts/<repo>-<hash>/<7-char commit>/`
  and are git working trees (`.git`, `.cargo-ok`) [PROBE, this machine]; Cargo.lock
  records git sources as `git+<url>[?query]#<full commit>` [PROBE].
- Dependency-store layout on this machine [PROBE]: crate sources in
  `~/.cargo/registry/src/index.crates.io-<hash>/<name>-<version>/`, Go modules in
  `~/go/pkg/mod`, pnpm store in `~/.local/share/pnpm/store`.
- End to end through the real hook (rtk 1.3.0 + `rma hook claude`, two sessions in two
  different repos): `cat <anyhow>/src/chain.rs` is rewritten to `rma exec … -- rtk read
  …` in both, and the second is served from the first [PROBE].

- RTK 1.3.0 reads the allow rules from **its process's cwd**, not the payload's `cwd`
  [PROBE]: with a project whose `.claude/settings.json` allows `cat`/`sed`, the same
  payload (cwd = a registry crate) gets `allow` when `rtk hook claude` runs in the
  project and **no decision** when it runs in the crate dir. Hooks run in the Bash
  shell's cwd, which persists after `cd`. Benchmark M7: 18 of 30 dependency reads were
  unwrappable (`not-allowed`) for this reason. rma keeps RTK's cwd: running it from the
  project dir would produce `allow` for reads outside the project and skip Claude Code's
  prompt.

## 6. How we chain with RTK (the plan)

```
Claude Code PreToolUse(Bash) ──▶ rma hook (only Bash rewriter)
                                   ├─ pipes the same stdin to `rtk hook claude` (subprocess)
                                   │     → RTK's updatedInput / permissionDecision / reason
                                   ├─ if the (RTK-rewritten) command is cacheable:
                                   │     updatedInput.command = `rma exec … -- <rtk command>`
                                   └─ emits ONE JSON object, preserving RTK's permissionDecision
```

- `rtk_mult_agent init` **replaces** the Bash part of RTK's PreToolUse entry with ours and leaves RTK's other entries untouched (`Read` matcher, `PostToolUse`, `SessionStart`). E.g. the user's current `Bash|Read → rtk hook claude` becomes `Read → rtk hook claude` + `Bash → rma hook claude`. Uninstall restores the original entry byte-for-byte (we store a backup).
- If our daemon or binary misbehaves, `rma hook` falls back to emitting RTK's output unchanged (fail-open to "RTK only").
- `rtk hook claude` is used rather than `rtk rewrite` because it carries RTK's full behaviour (pipelines, swaps, fish handling, permission logic). `rtk rewrite` is the fallback for `rtk-oss`/older versions if needed.
- Risk: re-running `rtk init -g` re-adds a `Bash` entry → two rewriters race again. `rtk_mult_agent doctor` detects this; `init` is idempotent and repairs it.

## 7. Open items

1. Does `rtk hook check` warn when RTK's entry is narrowed to `Read`? (M1)
2. Does Claude see the rewritten command anywhere (transcript / tool_use block)? Affects how short the wrapper must be. (M1)
3. Which `cwd` does the payload carry after a `cd` inside the persistent Bash shell? **Designed around** (M2): the cache key is computed inside `rma exec` from the real `$PWD`; only repo attribution of writers uses the payload `cwd`.
4. `PostToolUse` timing for `run_in_background: true` Bash calls (fires at launch?). Affects write-window tracking. (M2)
5. ~~Do subagent transcripts carry per-message `usage`?~~ **Answered in M5: yes** (see M5 checks).
6. `PostCompact` / `SessionStart(compact)` inside a subagent: does it carry `agent_id`? (M2, for the "seen" reset)
7. `SubagentHandback` path under auto mode (documented, not probed). Implemented (deny once per agent, M4) and unit-tested; still not probed live.

## 8. Running agents without a terminal (`rma chat`)

Probed on 2026-12-29 with Claude Code 2.1.358 and codex-cli 0.180.0 (ChatGPT login) [PROBE].

- **Live events (2026-12-29).** `claude -p --output-format stream-json --verbose` prints
  `assistant` lines with `tool_use` blocks and the request's `usage`, then the same `result`
  line as `json`. `codex exec --json` prints `item.started`/`item.completed` with
  `command_execution`. Its `file_change` and `web_search` shapes were not seen here.
- **Claude Code's sandbox** (`sandbox.enabled`) can't start on Ubuntu with
  `kernel.apparmor_restrict_unprivileged_userns = 1` (`apply-seccomp … Permission denied`),
  so rma doesn't rely on it.
- **Claude Code.** `claude -p --output-format json` reads the prompt on stdin and prints one
  object: `result`, `session_id`, `is_error`, `usage` (this turn only; `input_tokens`
  excludes cached tokens). `--resume ID` keeps the id. An unknown id: exit 1, stderr `No
  conversation found with session ID`. `--safe-mode --tools "" --strict-mcp-config
  --system-prompt …` leaves about 620 tokens of overhead.
- **Codex.** `codex exec --json … -` prints JSONL: `thread.started` (`thread_id`),
  `item.completed` (`agent_message`; `phase` is `commentary` or `final_answer`),
  `turn.completed` (`usage`), `turn.failed`. `codex exec resume … ID -` continues it and has
  no `--sandbox` flag (`-c sandbox_mode="read-only"` works on both). An unknown id: exit 1,
  stderr `no rollout found for thread id`.
- **Codex's `usage` is the thread's running total**, not the turn's: 9,515 input tokens,
  then 19,061 after a second one-line turn. rma counts the difference.
- **Codex's read-only sandbox reads the whole disk**: it printed a file outside its working
  directory. With `shell_tool`, `unified_exec`, `code_mode_host` and `view_image` disabled it
  could not read it by any tool. That is what `access = "none"` does.
- Codex has about 9,400 tokens of overhead per turn, mostly cached.
- A real debate (2 rounds and a moderator, one short question) used 6.1k input tokens for
  Claude (Haiku) and 18.9k for Codex, and took about 30 s.
- **Editing.** `claude -p --permission-mode acceptEdits` and Codex with
  `sandbox_mode="workspace-write"` both edited a file in their working directory and were
  refused a new file outside it. Claude's result lists refused calls in `permission_denials`.

### Live activity probes (2027-01-01)

Claude Code 2.1.358 with `--include-partial-messages` emitted
`stream_event.event.delta` with `type: text_delta` before the assistant message.
A network failure produced `system/api_retry` with a delay in milliseconds.
Codex CLI 0.180.0 (`exec --ephemeral --json`, one printf) wrapped
`command_execution` in a separate `tool_call` named `exec`. Count the inner
command once. Its completed item carried output and exit code. Commentary and
final text arrived as completed items. No text delta or item.updated appeared
in this probe. See tests/fixtures/activity for trimmed examples and synthetic
split-secret, nested tool and failure cases.

A second probe with Haiku and `printf ok` linked an assistant tool_use to a
user tool_result by tool_use_id (string content, is_error false). The result
reported modelUsage by model, including contextWindow. With gpt-5.6-luna,
adding sample.txt produced file_change at start and completion with the same
id, an absolute path, kind and status, without line counts. Even when asked
to plan, it emitted no plan item. Neither Codex run emitted item.updated or
text deltas. Reasoning, MCP and web search shapes remain unverified here.

In a local sample of 250 recent Claude Code transcripts, 84 string results
started with a complete `Exit code N` line, including 49 on 2.1.358. All
84 were errors linked to Bash by tool_use_id. This is a text convention,
not a structured field. We use only the first line before truncation.
An identical first line from a failed Bash call without a CLI prefix would
be indistinguishable. The nested failure in `tests/fixtures/activity/claude.jsonl`
uses synthetic content in the observed format.

Claude Code's result of an `Edit` carries `tool_use_result.structuredPatch` (hunks with `+`/`-`
lines) beside the message; lines added and removed come from it.

Where a one-word turn spends its time (`scripts/turn-times.py`, median of 3, ms from the start of
the process, 2027-01-01):

| | first line | first text | answer | process gone |
|---|---|---|---|---|
| Claude Code 2.1.358, Haiku | 104 | 1,163 | 1,256 | 1,980 |
| codex-cli 0.180.0, effort low | 91 | 3,735 | 3,735 | 4,622 |
