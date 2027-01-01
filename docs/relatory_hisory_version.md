# Bug history by version

Every bug found and fixed in rtk_mult_agent, grouped by the release that shipped the fix.
For each one: what went wrong, how it showed up, and what changed. Commit hashes point at
the fix. New features are in [CHANGELOG.md](../CHANGELOG.md); this file covers bugs only.

| Version | Date | Bugs fixed | Area |
|---|---|---|---|
| [0.2.25](#0225--2027-01-01) | 2027-01-01 | 2 | a turn lost after the agent's CLI failed late; Codex commands shown without their last quote |
| [0.2.24](#0224--2027-01-01) | 2027-01-01 | 4 | the chat flickered and its clock froze; terminal left raw by a signal; Codex refusing the hook's rewrites |
| [0.2.23](#0223--2026-12-31) | 2026-12-31 | 3 | a part one agent handed another never done; a message for both answered by one; builds failing in Codex's sandbox |
| [0.2.22](#0222--2026-12-30) | 2026-12-30 | 3 | terminal closing (full in-memory /tmp), orphaned agents, nothing could be copied |
| [0.2.21](#0221--2026-12-30) | 2026-12-30 | 2 | adb and local ports blocked in Codex's sandbox without a word; empty `/tmp/.git` taken for a repository |
| [0.2.19](#0219--2026-12-30) | 2026-12-30 | 1 | empty task board shown outside team work |
| [0.2.18](#0218--2026-12-30) | 2026-12-30 | 1 | `rma mcp` seemed stuck when run by hand |
| [0.2.17](#0217--2026-12-30) | 2026-12-30 | 4 | `rma chat` screen: typing mixed with output, broken commands, empty cards; `rma one` not doing the work |
| [0.2.16](#0216--2026-12-29) | 2026-12-29 | 3 | `rma chat`: replies cut, agents losing their memory, folders left by Codex |
| [0.2.15](#0215--2026-12-29) | 2026-12-29 | 2 | `rma chat`: conversation lock, Windows lint (found before release) |
| [0.2.14](#0214--2026-12-18) | 2026-12-18 | 1 | peers channel not loaded from `--mcp-config` (found before release) |
| [0.2.13](#0213--2026-12-17) | 2026-12-17 | 1 | proxy refused to start after an update |
| [0.2.12](#0212--2026-12-17) | 2026-12-17 | 2 | rules on rewritten commands; RTK hook forms from upstream PRs |
| [0.2.11](#0211--2026-12-17) | 2026-12-17 | 0 | (feature release: auto mode keeps only allowed rewrites, rtk-ai/rtk#4627) |
| [0.2.10](#0210--2026-12-16) | 2026-12-16 | 2 | Windows permission tests, expanding arguments in own check |
| [0.2.9](#029--2026-12-16) | 2026-12-16 | 1 | own permission check refused regex arguments |
| [0.2.8](#028--2026-12-16) | 2026-12-16 | 1 | `rma gain` label for `unsupported-syntax` |
| [0.2.7](#027--2026-12-16) | 2026-12-16 | 2 | cache idle after `--allow-reads`, `rma gain` reasons |
| [0.2.6](#026--2026-12-16) | 2026-12-16 | 1 | tests that depended on the user's Claude settings |
| [0.2.5](#025--2026-12-16) | 2026-12-16 | 0 | (feature release: `rma gain` explains an idle cache) |
| [0.2.4](#024--2026-12-15) | 2026-12-15 | 3 | `rma gain` accounting and labels, a test that depended on the machine |
| [0.2.3](#023--2026-12-15) | 2026-12-15 | 0 | (feature release: `rma setup`) |
| [0.2.2](#022--2026-12-15) | 2026-12-15 | 1 | CLI messages |
| [0.2.1](#021--2026-12-14) | 2026-12-14 | 1 | release workflow |
| [0.2.0](#020--2026-12-14) | 2026-12-14 | 9 | daemon socket, hook permissions, cache, proxy, Windows, macOS |

---

## 0.2.25 — 2027-01-01

1. **A CLI that failed after answering cost the next turn** (`1a015fc`). Since 0.2.24 an answer
   is shown before its CLI exits, and the next turn of the session waits for that exit. If the
   CLI then failed, or hung until its time was up, that turn ended with "agent CLI failed after
   answering" instead of running. Once the old process is known to be gone, the session is now
   resumed with a notice. While it may still be running, the session stays blocked.
2. **Codex's commands were shown altered** (`1a015fc`). Every quote at either end was removed,
   so `echo 'x'` lost its last one, and any ` -lc ` was taken for a shell's, so `grep -lc` lost
   its start. Only a shell's `-lc` and the pair of quotes around its command are removed.

---

## 0.2.24 — 2027-01-01

1. **The chat flickered** (`ca534a9`). Every key and event erased the panel and drew it again in a
   second write; in between it was empty (967 bytes and one erased screen per key). Rows that
   changed are now written over, in one write.
2. **Time and spinner stood still while an agent was silent** (`ca534a9`). The timer had been taken
   out in 0.2.22 because drawing everything undid the user's selection. Once a second only the
   rows with a clock are written.
3. **A signal left the terminal in raw mode** (`ca534a9`). It is restored first.
4. **Codex refused the hook's rewrites** (`ca534a9`): "updatedInput without permissionDecision:allow".
   `rma hook codex` asked RTK's Claude adapter, which may leave the decision open; Codex needs an
   explicit allow. It now asks RTK's Codex adapter and drops undecided rewrites.

---

## 0.2.23 — 2026-12-31

1. **A part handed to the other agent was never done** (`050d94b`). Codex ended its answer with
   `question @claude: apply the recommendations…`, the turn was over and the user had to write
   "claude, do what was said". The question was only recorded. Now the agent it is for takes it
   up at once, told what the user asked; three hand-offs at most in a row.
2. **"codex, the UI; claude, the code" was answered by Codex alone** (`050d94b`). A message
   starting with an agent's name went to that agent only, whoever else it spoke to. It goes to
   everyone when it also calls another by name.
3. **Flutter's tests failed in Codex's sandbox** (`050d94b`). The sandbox let Codex write only in
   the project, and Flutter, Gradle, Cargo and npm write to caches outside it ("Read-only file
   system"). The caches that exist on the machine are now writable to it.

---

## 0.2.22 — 2026-12-30

1. **The terminal closed by itself** (`3b35148`). The agents' builds, APKs and test files went to
   `/tmp`, which on the user's machine is a 16 GB tmpfs with a per-user quota. Once it was full,
   GNOME Terminal aborted ("Disk quota exceeded" loading an icon) and every tab closed, twice in
   five minutes. Each conversation now gives its agents a temporary directory on disk.
2. **Agents went on working after their terminal closed** (`3b35148`). They run in a process group
   of their own, so the hangup never reached them: their answer was lost and the conversation
   did not know a turn was cut off. They now stop with rma, and the turn can be continued.
3. **Nothing on the screen could be copied while the agents worked** (`3b35148`). The panel was
   redrawn every 250 ms for its clocks, which took the selection away. It is now redrawn only
   when something happens.

---

## 0.2.21 — 2026-12-30

1. **adb and `flutter test` failed in Codex's sandbox with nothing said** (`80474d0`). The
   sandbox of codex-cli 0.180.0 has no network and no local ports unless allowed, so adb
   could not reach its server ("could not install *smartsocket* listener: Operation not
   permitted") and `flutter test` could not open its socket. Reported by the user on a
   Flutter app with a phone on USB; Claude Code, outside that sandbox, read the phone fine.
   `/allow network` existed but nothing pointed to it. rma now recognises the failure and asks
   in the chat; Codex is told it is its sandbox. Checked with a real Codex run: with the
   network allowed, `adb devices -l` lists the phone.
2. **An empty `/tmp/.git` made every path under `/tmp` a git repository** (`80474d0`). Codex's
   sandbox creates it while it runs. The hook then wrapped commands outside any repository and
   dependency reads under `/tmp` got the wrong cache key; it showed as two tests failing only
   while a Codex session was open. A `.git` now counts only as a file or a directory with
   `HEAD`.

---

## 0.2.19 — 2026-12-30

1. **An empty "Tasks 0/0" board appeared above the box** (`09966ae`). Since 0.2.17 the panel
   redrew the board whenever an agent began or ended a turn, also when there was no task, as in
   a plain conversation. Found while trying agents called by name in a terminal. The board is
   now drawn only when there are tasks.

---

## 0.2.18 — 2026-12-30

1. **`rma mcp` seemed stuck when run by hand** (`91e01fb`). It is a stdio server for an MCP
   client and waited for JSON-RPC without a word, so in a terminal it looked frozen. With a
   terminal on stdin it now says what it is for, prints `claude mcp add …` for the flag used,
   and exits with code 2. Over a pipe nothing changes.

---

## 0.2.17 — 2026-12-30

1. **Text typed while the agents worked was mixed with their output** (`6df39a8`). Their lines
   were printed over the line being written, which could then be sent half written. The box to
   write in now stays at the bottom and their output is printed above it.
2. **Long commands in code blocks were broken over lines** (`6df39a8`). They were wrapped like
   prose and could not be copied. Code lines are no longer wrapped.
3. **Replies without text were shown as empty cards** (`6df39a8`). A reply holding only notes
   for rma produced a card with nothing in it. Such replies are no longer printed.
4. **`rma one` could end without doing the work** (`576d7e0`). A plan whose tasks were written
   loosely (without the word `task`, or over several lines) was not understood, so the answer
   was given and nothing was done. Those tasks are understood now.

---

## 0.2.16 — 2026-12-29

1. **A reply that mentioned `<notes>` in its text was cut there** (`b24df8b`). The notes
   block was looked for anywhere in the reply. Found in the blind test of fusion mode. The
   tag now has to begin a line.
2. **Agents that work on files lost their memory between turns** (`6c989a4`). A CLI session
   was renewed by the tokens of all requests of a turn added up, not by its real size.
3. **Stopping Codex during a command left empty `.git`, `.agents`, `.codex` and `.aws`
   folders** of its sandbox in the project and in `/tmp` (`6c989a4`). rma now removes those
   that are empty and were not there before the turn.

## 0.2.15 — 2026-12-29

1. **A chat just closed could be reported as "open in another rma chat"** (`0889b34`, fixed
   before release). A child process being started by another thread holds a copy of the
   lock file until its `exec`. A stress test failed 474 of 3000 times; the lock is now
   retried for up to 500 ms, and the test passes.
2. **The Windows build failed** (`ae9e553`, fixed before release): a `mut` only Unix needs,
   with warnings as errors in CI.

## 0.2.14 — 2026-12-18

1. **`rma account run --channel` loaded no channel** (`c73be98`, fixed before release).
   The peers server came through `--mcp-config`. Claude Code's
   `--dangerously-load-development-channels server:rma-peers` doesn't count those, and
   printed "no MCP server configured with that name". Found in the live test with an
   interactive session in tmux. Messages still arrived in that run, so the warning is
   misleading rather than fatal. Fixed: `rma account add`/`run` now register the server in
   the account (`claude mcp add --scope user`); `default` keeps `--mcp-config`, because rma
   doesn't edit the user's own `~/.claude.json`.

## 0.2.13 — 2026-12-17

1. **`rma proxy start` refused to start after an rma update or a config change** (`b6ea87f`).
   The proxy's instance id hashes the whole config and the data dir; new config fields
   changed it, so the user's own proxy from v0.2.4 was taken for a foreign one and the
   `claude` function from `rma setup` failed with "another rma-proxy … is listening".
   Now a proxy whose pid this data dir recorded, and that is still an `rma-proxy`, is
   restarted.

## 0.2.12 — 2026-12-17

Two bugs, found by the new contract tests against the real RTK (`d5f46cc`):

1. **A deny/ask rule on RTK's rewritten command was lost.** RTK matches those rules
   against the original command only (rtk-ai/rtk#4646), so it allows `git status` even
   with ask `Bash(rtk git *)`; rma's `rma exec` wrap (or its auto-mode `allow`) then hid
   the rewritten form from the rule. rma now checks it itself (`rule-on-rewrite`).
2. **`rma init --global` missed RTK's hook in the forms proposed upstream** (rtk-ai/rtk
   #2577, #3483): quoted paths, `rtk.exe`, and `"command": "rtk"` + `"args"`. Both hooks
   then ran on Bash. Uninstall now restores RTK's hook object as it was.

## 0.2.11 — 2026-12-17

No bugs fixed. Auto mode keeps only allowed RTK rewrites (`e5973e7`, see CHANGELOG and the
README section "Claude Code auto mode").

## 0.2.10 — 2026-12-16

Also: `allow_sed_print` on by default, read-only `$(…)`, background reads (see CHANGELOG).

### Windows CI failed on the v0.2.9 permission tests (`a717517`)

**Symptom.** `own_allow_is_conservative` and
`absolute_paths_inside_the_project_and_sed_print` failed on `windows-latest`; v0.2.9
was released with CI red.

**Cause.** On Windows `/etc/passwd` is not absolute (no drive), so `path_ok` took it for
a relative path inside the project. The test's own `cd <project>` used a `\\?\C:\…`
path, whose backslashes the shell parser reads as escapes.

**Fix.** A path with a root or drive prefix that is not absolute (`\x`, `C:x`) counts as
outside the project; the `cd <project>` assertion runs on Unix only.

### rma's own check allowed expanding arguments (`a717517`)

**Symptom.** `wc -l $HOME/x` passed `own_allow` with a `Bash(wc:*)` rule.

**Cause.** `path_ok` looks at the literal text; `$HOME/x` is neither absolute nor `..`.

**Fix.** Any segment with an expansion (`$VAR`, `$(…)`) is left to Claude Code.

## 0.2.9 — 2026-12-16

Also adds `[cache] allow_sed_print` and more `--allow-reads` rules (see CHANGELOG).

### rma's own permission check refused every regex (`c0471e7`)

**Symptom.** Measuring which `not-allowed` reads rma could allow itself, 111 lines
failed the check with no rule missing, for example `rg -n "a\.b" src`.

**Cause.** `path_ok` (`crates/rma-hook/src/permissions.rs`) refused any argument
containing a backslash, to stop Windows paths like `..\..\x`. On Unix a backslash is
part of a name or a regex and can't climb out of the project.

**Fix.** A backslash is refused only on Windows. Absolute paths are accepted when they
are inside the project. Test: `absolute_paths_inside_the_project_and_sed_print`.

## 0.2.8 — 2026-12-16

Mostly a parser change (heredocs, here-strings, assignments before `&&`/`|`; see
CHANGELOG). One bug fixed:

### `rma gain` blamed pipes and chains for `unsupported-syntax` (`467d460`)

**Symptom.** `rma gain` said 328 calls were uncached because of "pipes/chains it can't
split safely".

**Cause.** The label predates chain support. Pipes and `&& || ;` have been split and
wrapped segment by segment since then; in a real ledger, 252 of those calls were
heredocs, and the rest `$( )`, subshells, `{ }` groups and assignments before `&&`.

**Fix.** The label now reads "$( ), subshells or { } groups it can't check", and heredocs
and assignments are parsed (`crates/rma-core/src/cmdline.rs`).

## 0.2.7 — 2026-12-16

### Chains of reads were never cached after `--allow-reads` (`38295e0`)

**Symptom.** After `rma setup --allow-reads`, `rma gain` still showed 0 calls served from
the cache. Since the rules were added, 107 calls were recorded as `not-allowed`, all of
them chains (`cd dir && rg …`, `sed -n … ; grep …`, `… | jq`).

**Cause.** RTK returns `"permissionDecision": "allow"` for a chain only when every part has
an allow rule. `cd` and `jq` had none, so `cd /tmp && ls` got no decision even with
`Bash(ls *)`, and rma, which wraps only calls RTK allowed, left it alone.

**Fix.** `READ_ONLY_ALLOW` (`crates/rma-cli/src/settings.rs`) also has `Bash(cd *)` and
`Bash(jq *)`. Running `rma setup --allow-reads` again adds them.

### Writes were reported as `not-allowed` (`38295e0`)

**Symptom.** `rma gain` listed `sed -i … && git commit` and `ssh …` under `not-allowed`
and suggested `--allow-reads`, which would not have made them cacheable.

**Cause.** `try_wrap` (`crates/rma-hook/src/lib.rs`) returned `not-allowed` before
classifying the command, so any call without a rule got that reason.

**Fix.** The command is classified (`wrap_points`, repo check) first and the permission is
checked last, so a write is recorded as `writes` whatever the rules say. Test:
`ledger_records_why_a_call_was_not_wrapped`.

## 0.2.6 — 2026-12-16

### Tests read the user's own Claude settings (`c40830f`)

**Symptom.** After adding `Bash(git status *)` and other read-only rules to
`~/.claude/settings.json`, three tests failed on that machine:
`real_rtk_output_is_forwarded_unchanged` (`crates/rma-cli/tests/hook_passthrough.rs`) and,
in `crates/rma-hook/src/tests.rs`, `not_wrapped_when_rtk_did_not_rewrite_or_asked_or_not_cacheable`
and `missing_rtk_fails_open_with_no_output`. CI passed, because it has no user rules.

**Cause.** `permissions::Rules::load` reads the user's allow rules from `CLAUDE_CONFIG_DIR`
or `~/.claude`, and so does RTK. The `rma-hook` tests did not set `CLAUDE_CONFIG_DIR`, so
`own_wrap` allowed and wrapped `git status`. In the passthrough test, the harness isolated
`rma hook` but the direct `rtk hook claude` call it compares against did not, so RTK added
`"permissionDecision": "allow"` on one side only.

**Fix.** The `rma-hook` test helper points `CLAUDE_CONFIG_DIR` at an empty directory once
per process, and the direct RTK call gets the same `CLAUDE_CONFIG_DIR` as the harness.

## 0.2.5 — 2026-12-16

No bugs fixed. `rma gain` now says why the shared cache served nothing (see CHANGELOG).

## 0.2.4 — 2026-12-15

### `rma gain` counted images by their base64 size (`4135d2c`)

**Symptom.** One session showed ~221k tokens of "tool output read" when the agent had run
only a few small commands. In total, 9 Read calls made up 213k of the ~348k tokens
reported. Five of them read PNG screenshots, and one 571×462 screenshot alone showed as
~98k tokens.

**Cause.** `HookPayload::tool_output_bytes` (`crates/rma-core/src/payload.rs`) measures a
Read by `tool_response.file.content`. An image Read returns
`{"type":"image","file":{"base64":…,"dimensions":{…}}}` instead, with no `content`, so the
code fell through to the size of the whole serialized response, base64 included, and the
ledger divided that by 4. The model is not billed for base64 text. It is billed about
`width × height / 750` tokens per image, and Anthropic resizes larger images down to about
1600 tokens.

**Fix.** For `type: "image"`, the ledger records `min(w × h / 750, 1600)` tokens, as bytes
× 4. It uses the display dimensions, or the original ones when display is missing, and
1600 tokens when there are none. Unit test: `image_read_counts_image_tokens_not_base64`.
Checked live: a 150×100 PNG Read is now recorded as 20 tokens.

**Impact.** It overstated "Tool output read" and understated the savings percentage. In the
session that exposed it, the real figure was ~150k, not ~348k, and the savings ~15%, not 7%.
Rows already in the ledger keep the old count: the ledger does not store the response, so
it cannot be recomputed.

### Two different "savings %" with no stated base

**Symptom.** The `rma gain` panel said **7%** and `rma gain --by-agent` said **48%** for the
same data.

**Cause.** Both numbers were right, but each had a different base that neither one stated.
The panel divides tokens saved by all tool output (`saved ÷ (received + saved)`). The
table's `RTK%` divides by only the raw output of the calls RTK filtered and that matched
RTK's history.

**Fix.** The panel now reads `7% of all tool output`, and the RTK line reads
`48% of ~56.6k raw in 77 matched calls`. The `--by-agent` footer now explains how `RTK%` is
calculated.

### `map_tool_and_errors_are_tool_errors` failed on any machine running `rmad`

**Symptom.** `cargo test --workspace` failed in `rma-mcp` on a developer machine with the
global hook installed: `no daemon: tool error, not a crash`, `left: false, right: true`.

**Cause.** The test expected `rma_board_post` to fail because no daemon was running. But the
client finds the daemon through the user's real socket (`$XDG_RUNTIME_DIR`), so a live
`rmad` accepted the post. That made the test fail, and it also wrote a test message to the
real board.

**Fix.** The test checks the no-daemon path only when no daemon answers, and it never posts
to a live one.

---

## 0.2.3 — 2026-12-15

No bugs fixed. Feature release: `rma setup`.

---

## 0.2.2 — 2026-12-15

### Messages named the old binary (`5a8a47a`)

**Symptom.** `rma doctor`, `rma sessions` and the race warning in `rma init` told users to
run `rtk_mult_agent …`, the long binary name that the docs had stopped using. The `init`
warning did not name a binary at all.

**Fix.** All messages say `rma`, and the race warnings point at `rma init --global`.

---

## 0.2.1 — 2026-12-14

### macOS x86_64 release binary never built

**Symptom.** The v0.2.0 GitHub release had no `x86_64-apple-darwin` archive. Its job stayed
queued and never started.

**Cause.** The workflow asked for `macos-13` runners, which GitHub has retired.

**Fix.** The target is cross-built on `macos-latest`.

---

## 0.2.0 — 2026-12-14

The first public release. These bugs were found during milestones M5–M8 and the benchmarks,
before anything was published.

### Long socket paths made every hook fail open without a trace (`4342da6`)

**Symptom.** With a deep `$RMA_HOME` or `$XDG_RUNTIME_DIR`, nothing was cached or recorded.
No error appeared anywhere.

**Cause.** Unix socket paths are limited by `sun_path`, about 108 bytes. `rmad` failed to
bind and exited, and the hooks are fail-open by design, so they silently ran without it.

**Fix.** Long paths are mapped to a private short directory, and fatal `rmad` errors are
written to `rmad.log`.

### Wrapping undecided commands triggered permission prompts or denials (`ed4d0e0`)

**Symptom.** In auto or `dontAsk` mode, commands that would normally have run were denied,
and in the default mode users got unexpected prompts for `rma exec … -- rtk …`.

**Cause.** Claude Code checks permission rules against the *rewritten* command. Wrapping a
call that RTK had not already allowed changed what the rules saw.

**Fix.** The hook wraps a call only when RTK allowed it or when permissions are bypassed.

### Stale "unchanged" pointer for the same agent (M6, `0cb800f`)

**Symptom.** An agent could be told "output unchanged since your last run" when the output
had in fact changed.

**Cause.** An entry could be stored again under the same key with different output, after a
write that the key cannot see. The pointer only compared keys.

**Fix.** The pointer now compares a hash of the output itself.

### A cache hit from another session named the wrong agent (M7, `7c1aea4`)

**Symptom.** A hit served from a different session said "the main agent's identical run",
which suggested it came from the current session's main agent.

**Fix.** It now says "another session's identical run".

### A wrapped command chain wiped the repo cache (`8947033`)

**Symptom.** In the benchmark, 0 of 31 chained segments were served from the cache.

**Cause.** After a chain finished (`rma exec … -- a && rma exec … -- b`), its PostToolUse was
treated as a write. That bumped the repo epoch, which discarded every cached entry.

**Fix.** A finished wrapped chain no longer counts as a write.

### RTK history did not match on macOS (`4fde9ff`)

**Symptom.** On macOS, calls run under `/var/…` (temp dirs, the test suite) were not
matched to RTK's history, so their RTK savings were not counted.

**Cause.** RTK records `/private/var/…`, the real path behind the `/var` symlink. The two
strings differ even though they name the same directory.

**Fix.** Paths are compared in canonical form. Socket-only tests are gated to Unix.

### Windows: absolute paths were content-keyed (`2732630`)

**Symptom.** Found by Windows CI: the content-keying logic (hashing the files a command
reads, to key its cache entry) assumed Unix paths and did not handle Windows absolute paths.

**Fix.** Absolute paths are never content-keyed, and content and dependency keys are
Unix-only.

### `rma proxy start` reused someone else's proxy (`c538992`)

**Symptom.** After an upgrade, or with two data dirs, `rma proxy start` attached to an old
`rma-proxy` that was already on the port. That proxy ran an older binary and wrote to a
different ledger.

**Fix.** The health endpoint carries an instance id, and only the caller's own proxy is
reused.

---

## Known limitations (not bugs)

- **`sed -n`, `cat` and other raw reads are not filtered.** RTK does not rewrite them, so
  their output reaches the agent in full. These are the largest unfiltered Bash outputs in
  real sessions. Better: `rtk read`, or the Read tool with `offset`/`limit`.
- **Estimates are bytes ÷ 4.** The real API token counts come from `rma gain --usage`, which
  needs `rma proxy`.
