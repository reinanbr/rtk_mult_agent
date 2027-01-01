# Next steps (state at v0.2.25, 2027-01-01)

To pick the work up again, paste the prompt below into a new Claude Code session at the
repo root.

## Chat and cache measurements (2027-01-01)

Keep one CLI per turn for now. In an empty directory, two successive
"Say only ok" turns in one process took 1,351 and 868 ms with Claude Code
(Haiku, stream-json input, tools off), and 3,891 and 2,759 ms with Codex
(app-server over stdio, ephemeral thread, low effort, read-only, approval
policy never). The first time includes launch. One pair per CLI cannot
separate startup from model variance. See VERIFIED_ASSUMPTIONS §8 for the
one-process-per-turn sample.

An opt-in app-server adapter is worth testing for incremental text and tool
output, plan updates and steering. Before switching, map each conversation
to its own thread, persist and resume the thread ID, pass the current cwd,
sandbox and network limits explicitly, and route each approval request to
the existing permission UI. Test denial, cancellation, reconnect after a
crash and concurrent sessions. Keep private turns isolated. Compare repeated
paired turns with identical prompts before changing defaults. Leave the
25 ms process and 100 ms permission checks alone until measured separately.

On Linux with RTK 1.3.0, 100 release runs per case, median git status hit
went from 7.10 ms to 5.41 with one layout query, 4.50 with parallel ref
and status reads, then 3.55 at an ordinary checkout root. Recheck after
execution. Caching layout in the daemon would require detecting replacement
of gitfiles, linked checkouts and config between requests. Avoid that state.
Recursive grep over src hit the cache but took 5.80 ms against 4.22 directly.
Its 60-byte repeat message exceeded the 18-byte result on this tiny fixture.
A search covering .git is intentionally ineligible. Measure larger output
and actual tokens before changing policy.

Later that day, same machine and RTK, medians of v0.2.23 and the build that became v0.2.25:
the hook took 9.07 and 8.89 ms for a command left alone (RTK alone 6.68), 17.18
and 16.53 for git status (RTK 14.04). No regression; 100 interleaved runs each.
With 20,000 files, 60 interleaved runs each, a repeated git status took 15.85 and
12.38 ms (RTK 27.88), a grep with 1,000 matches 27.19 and 26.94 (RTK 55.10). Its
repeat message was 188 bytes against 6,248. First runs looked about twice as
slow as RTK, from one sample only. What is open is in prompt3.md.

Deferred UI work includes full-screen mouse support, a sidebar, themes,
voice and file-changing /rewind and /undo.

## Prompt to continue

```text
Continue rtk_mult_agent from docs/NEXT_STEPS.md (state at v0.2.25). Read README.md
("The configuration that ranked first against RTK", "Benchmark (v0.2.0)", "Lessons
learned") and CHANGELOG.md first. Rules: measure every behavioural change with an
interleaved A/B (scripts/bench.sh, ≥8 rounds, Welch t on cost; |t| ≥ 2 to call it a win);
never claim savings that weren't measured; never run squeez, tokenade or lean-ctx on this
machine (they write into the real HOME); check first-request context size per run
for environment drift and drop runs whose result is a usage-limit error. Then do, in
order:
1. (Done: Sonnet orchestrator + Haiku subagents via `subagent_model` cost 67.8% less than
   RTK, t −25.8, 8 rounds, `bench/results/2026-12-14-sonnet-route`.) Combined with
   `subagent_effort = "low"`: −71.8% (t −41.4); low vs routing alone −7.4% (t −1.19, n.s.).
   Next: a quality check beyond keywords (graded answers) before recommending routing
   for non-exploration subagents.
2. Follow RTK PR rtk-ai/rtk#5498 (`rtk read --range`, issue #4111): answer reviews as
   the same author; I sign the CLA myself.
3. Ask me before publishing to crates.io (`cargo publish --workspace`, irreversible).
```

## State

- **Shipped defaults** (rank 1 vs RTK, cost a statistical tie): shared cache with
  segment-level chains, own allow-rule check, `git ls-files` compaction, short hit
  headers, a subagent-only start note (`[guidance]`), a one-line orientation, map
  injection off.
- **Proxy** (`rma proxy start`, opt-in): real usage per agent (`rma gain --usage`), P2
  dedup, P5 route by agent type, P5b `subagent_model` (header-based, from a subagent's
  first request), P6 `subagent_effort`. The instance id in `/__rma/health` prevents reusing
  a foreign proxy.
- **Bench variants** (`scripts/bench.sh` `rma_extra` / `scripts/bench-lib.sh`
  `start_proxy`): `rma`, `rmamap`, `rmafull`, `rmanoguide`, `rmaproxy`, `rmaeffort`,
  `rmaroute`. Follow a running benchmark with `scripts/bench-watch.sh <outdir>`.
- **Results kept**: `bench/results/2026-12-14-haiku-{final,guidance-ab,effort-ab,
  rma-vs-rtk,context-search-note-rejected}` (summaries only; raw runs are local).

- **Why the cache served nothing (v0.2.5–v0.2.10).** On a real 27 h ledger (1074 Bash
  calls, 0 cache hits): 467 `not-allowed`, 328 `unsupported-syntax`, 107 `writes`.
  - `not-allowed`: rma wraps only what RTK allowed, and RTK allows a chain only when every
    part has a rule (see VERIFIED_ASSUMPTIONS §5). Fixes: `--allow-reads` rules (git
    reads, ls, cat, head, wc, rg, grep, cd, jq, echo, tail, cut, tr, which, du);
    `cache.allow_sed_print` (on by default since v0.2.10) for `sed -n 'N,Mp'`; regex
    arguments no longer fail rma's own check. Of 314 cacheable `not-allowed` lines,
    ~234 now pass; the other 80 use paths outside the project, `$VAR`, `~` or `..`, and
    stay with Claude Code on purpose.
  - `unsupported-syntax`: 252 were heredocs (`python3 - <<EOF`, `cat > f <<EOF`), now
    parsed and reported as `writes`. `$(…)` is accepted when its inner line is
    read-only (v0.2.10). What is left (subshells, `{ }`, loops) is almost all writes,
    network or shell state: not worth parsing for the cache.
  - `writes` resets the repo's cache on every `sed -i`/`python3`; that, not parsing, is
    now the main limit on hits.
  - Background commands that only wait or read (`sleep`, `gh run watch`, `curl` without
    file output) no longer make the repo volatile for 10 minutes (v0.2.10).

## Open items

| item | notes |
|---|---|
| Sonnet orchestrator benchmark | done: −67.8% cost with Haiku subagents (P5b) |
| crates.io | `cargo publish --workspace --dry-run` passes in CI; publishing needs explicit approval |
| RTK #4111 contribution | PR rtk-ai/rtk#5498 open (fork reinanbr/rtk, branch feat/read-line-range); CLA to be signed by the user |
| Remaining `not-allowed` | 80 of 314 lines: paths outside the project, `$VAR`, `~`, `..`; would need rma to approve more on its own (security call) |
| RTK upstream triage | 954 issues / 808 PRs open, reviewed 2026-12-16; see "RTK upstream watch" below |
| Larger workloads | many subagents reading the same files, long sessions: where cache and pointers should show token savings |

## RTK upstream watch (triage 2026-12-16, rtk 1.3.0)

Reproductions in these issues were not verified unless noted.

- **#4627 (probed, done in v0.2.11):** in auto mode, a rewrite with no
  `permissionDecision` costs a local classifier request; rma now keeps only allowed
  rewrites there (`[rtk] auto_mode_rewrites`). The `--allow-reads` rules had already cut
  undecided rewrites from 91% to 11%. New finding, worth reporting on #4627 /
  anthropics/claude-code#102469: a rewrite (even allowed) in a response with parallel
  Bash calls costs a classifier request for each unrewritten sibling that needed review.
  It is the only cost left in our A/B; a fix would need rma to see sibling calls.
- **Could break rma if merged:** #1648 (no `permissionDecision` under
  bypassPermissions), #4646 (ask rules matched on the original command), #2577/#3483
  (hook registered without shell wrapper / absolute path: `is_rtk_hook`), #4450/#4786/
  #5021 (permission lexer changes), #5113/#5079/#5080/#5117/#4493 (rewrites of
  compounds), #4909/#4375/#2615 (history.db creation, tracking opt-out, retention).
  Covered by contract tests against the real rtk (v0.2.12): bypass with no decision,
  ask/deny on original and rewritten commands (rma now checks the rewritten form itself),
  hook paths and the `args` form in `is_rtk_hook`, the `commands` columns. Weekly run
  against RTK develop: `.github/workflows/rtk-contract.yml`.
- **RTK bugs that touch rma:** #3764 (assignment prefixed with `rtk`), #5090/#3644
  (backslash-newline and heredocs), #1347 (pipe target without rule → ask), #3431/#2915
  (concurrent tee/curl writes, multi-agent), #3339/#2805 (`rtk gain` over-counts).
- **Could use:** #4722 (`rtk gain --format jsonl` instead of reading history.db),
  #5138 (post-hook records output once), #1313 (lossless mode), #5254 (`read --strip-ansi`).
- **Overlaps rma:** #1493 (sqz dedup cache), #2948 (dedup_repeats), #1372 (`rtk mcp-serve`),
  #1511 (native `rtk sed`), #4153/#3132/#4042 (read head/tail, same file as our #5498).
- **Our PR #5498:** open, BLOCKED, review required, 0 reviews, checks skipped. Keep
  `allow_sed_print` until it merges; then `sed -n` becomes `rtk read --range` and
  `permissions.rs` needs a second look.
- **Upstream candidates from rma:** the heredoc/assignment parser (#3764, #5090, #3644).
