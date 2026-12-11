#!/usr/bin/env bash
# Reproducible benchmark: no hooks vs RTK vs RTK + rtk_mult_agent, single- and
# multi-channel. Real Claude Code runs: this spends money (MODEL defaults to haiku).
#
# Usage: scripts/bench.sh <outdir> [runs per cell, default 3]
# Env:   MODEL (haiku), RUN_BUDGET_USD (0.40), TOTAL_BUDGET_USD (6), BENCH_COMMIT,
#        CONFIGS ("none rtk rma"), WORKLOADS ("single multi")
# Output: <outdir>/<workload>-<config>-<n>/result.json (+ gain.json for rma),
#         <outdir>/summary.json and <outdir>/summary.md (scripts/bench-report.py).
source "$(dirname "$0")/bench-lib.sh"

OUT="${1:?usage: bench.sh <outdir> [runs]}"
mkdir -p "$OUT" && OUT="$(cd "$OUT" && pwd)"  # absolute: RMA_HOME etc. are used from inside the clone
RUNS="${2:-3}"
RUN_BUDGET_USD="${RUN_BUDGET_USD:-0.40}"
TOTAL_BUDGET_USD="${TOTAL_BUDGET_USD:-6}"
CONFIGS="${CONFIGS:-none rtk rma}"
WORKLOADS="${WORKLOADS:-single multi}"
mkdir -p "$OUT"

SINGLE='In this repository, find where the cache key for shared command results is computed and list which inputs it hashes. Explore with shell commands (git, grep or rg, ls, cat, head). Answer in at most 10 bullet points.'
MULTI='Use the Agent tool to start three general-purpose subagents in parallel, in the foreground. Give each one of these questions about this repository and tell it to begin with `git status` and `git ls-files`, then explore with shell commands (git, grep or rg, ls, cat, head) and answer in at most 6 bullet points: (a) How does the daemon handle a CacheBegin request? (b) How are per-agent budgets enforced? (c) How is the MCP server started and which tools does it offer? Then combine their answers into at most 15 bullet points.'

# rma settings for the benchmark: defaults + map injection into subagents + handoff.
RMA_EXTRA=$'[map]\ninject = "subagents"\n[handoff]\nenabled = true'

spent() {
  python3 - "$OUT" <<'EOF'
import glob, json, sys
t = 0.0
for f in glob.glob(f"{sys.argv[1]}/*/result.json"):
    try: t += json.load(open(f)).get("total_cost_usd") or 0
    except Exception: pass
print(f"{t:.4f}")
EOF
}

for n in $(seq 1 "$RUNS"); do
  for w in $WORKLOADS; do
    for c in $CONFIGS; do
      d="$OUT/$w-$c-$n"
      if [ -s "$d/result.json" ]; then continue; fi   # resumable
      total=$(spent)
      if python3 -c "import sys; sys.exit(0 if $total + $RUN_BUDGET_USD > $TOTAL_BUDGET_USD else 1)"; then
        echo "stop: spent \$$total, next run could pass TOTAL_BUDGET_USD=$TOTAL_BUDGET_USD" >&2
        break 3
      fi
      extra=""; [ "$c" = rma ] && extra="$RMA_EXTRA"
      new_run "$d" "$c" "$extra"
      prompt="$SINGLE"; [ "$w" = multi ] && prompt="$MULTI"
      start=$(date +%s)
      run_claude "$d" "$RUN_BUDGET_USD" "$prompt"
      if [ "$c" = rma ]; then
        sleep 6   # let RTK rows settle before correlation
        "$RMA_BIN" gain --by-agent --format json > "$d/gain.json" 2>/dev/null || true
      fi
      echo "$w/$c/$n: $(( $(date +%s) - start ))s, total spent \$$(spent)"
      rm -rf "$d/repo"
    done
  done
done
python3 "$(dirname "$0")/bench-report.py" "$OUT"
