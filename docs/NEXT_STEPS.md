# Next steps (state at v0.2.0, 2026-12-14)

To pick the work up again, paste the prompt below into a new Claude Code session at the
repo root.

## Prompt to continue

```text
Continue rtk_mult_agent from docs/NEXT_STEPS.md (state at v0.2.0). Read README.md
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

## Open items

| item | notes |
|---|---|
| Sonnet orchestrator benchmark | done: −67.8% cost with Haiku subagents (P5b) |
| crates.io | `cargo publish --workspace --dry-run` passes in CI; publishing needs explicit approval |
| RTK #4111 contribution | PR rtk-ai/rtk#5498 open (fork reinanbr/rtk, branch feat/read-line-range); CLA to be signed by the user |
| Larger workloads | many subagents reading the same files, long sessions: where cache and pointers should show token savings |
