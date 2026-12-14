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
1. Sonnet benchmark of per-subagent routing: multi workload, MODEL=sonnet,
   CONFIGS="rtk rma rmaroute" (rmaroute = proxy with subagent_model = Haiku), 8 rounds.
   First make scripts/bench.sh save usage.json for rmaroute too (it does for rmaproxy
   and rmaeffort). Report cost, tokens, answer keywords and t per workload; update the
   README benchmark section and the winning-config section only if the result is
   significant.
2. If (1) wins, consider rmaeffort + rmaroute together, same protocol.
3. Ask me before publishing to crates.io (`cargo publish --workspace`, irreversible).
4. Upstream contribution to rtk-ai/rtk (only after I confirm): issue #4111,
   `rtk read FILE --range A,B` + rewrite of the strict read-only `sed -n 'A,Bp' FILE`,
   branch feat/read-line-range on develop, Conventional Commits, author
   Reinan Bezerra (GitHub reinanbr; email from my git config / local memory); I sign their
   CLA myself; show me the exact
   commit and PR text before forking or pushing anything.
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
| Sonnet orchestrator benchmark | where per-subagent model and effort should pay off; not measured yet |
| crates.io | `cargo publish --workspace --dry-run` passes in CI; publishing needs explicit approval |
| RTK #4111 contribution | paused by the user until rma work is done; previous partial clone was in a temporary dir and may be gone |
| Larger workloads | many subagents reading the same files, long sessions: where cache and pointers should show token savings |
