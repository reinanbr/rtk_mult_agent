# Benchmark

`scripts/bench.sh <outdir> [runs]` clones this repository at a fixed commit and runs
`claude -p` (model haiku) on two read-only workloads in three configurations:

- `none`: no hooks;
- `rtk`: RTK's own hook (`rtk hook claude`);
- `rma`: rtk_mult_agent, which calls RTK itself, plus map injection and handoff.

Workloads: `single` (one agent explores), `multi` (three subagents in parallel, each told
to start with `git status` and `git ls-files`) and `sessions` (three independent
`claude -p` sessions at once on the same clone, same questions). The brief suggested one
orchestrator + four subagents; three keep each run under the cost cap, and the scenario
can be widened by editing the prompts. Each run has a USD cap; the script stops at a
total cap. `scripts/bench-report.py <outdir>` writes `summary.md` and `summary.json` (mean and
min–max over runs). Raw runs stay local (see `.gitignore`).

Results: [results/2026-12-11-haiku/summary.md](results/2026-12-11-haiku/summary.md);
discussion in the main README.
