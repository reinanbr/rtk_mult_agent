# Next steps (state at v0.2.10, 2026-12-16)

To pick the work up again, paste the prompt below into a new Claude Code session at the
repo root.

## Prompt to continue

```text
Continue rtk_mult_agent from docs/NEXT_STEPS.md (state at v0.2.10). Read README.md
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
| RTK upstream triage | open issues/PRs reviewed 2026-12-16 for breaking changes and opportunities (see below once filled in) |
| Larger workloads | many subagents reading the same files, long sessions: where cache and pointers should show token savings |
