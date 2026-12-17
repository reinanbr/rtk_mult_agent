#!/usr/bin/env bash
# Reproducible benchmark: no hooks vs RTK vs RTK + rtk_mult_agent, single- and
# multi-channel. Real Claude Code runs: this spends money (MODEL defaults to haiku).
#
# Usage: scripts/bench.sh <outdir> [runs per cell, default 3]
# Env:   MODEL (haiku), RUN_BUDGET_USD (0.40), TOTAL_BUDGET_USD (6), BENCH_COMMIT,
#        CONFIGS ("none rtk rma"; also rmaproxy and the comparison configs set up by
#        scripts/bench-competitors.sh: cte squeez leanctx tokenade),
#        WORKLOADS ("single multi sessions repos"), PERM_MODE (dontAsk; `auto` also keeps
#        a debug log per session, see scripts/bench-4627.py), ALLOW (JSON list of allow rules)
# Workloads: single = one agent; multi = three subagents of one session; pipes = one agent
#            answering with pipelines whose parts aren't all allowed (rtk#4627 A/B);
#            sessions = three independent `claude -p` sessions at once on the same repo
#            (same questions and instructions as multi), served by one rma daemon;
#            repos = three independent sessions at once, each in a DIFFERENT small repo
#            (its own code, all using the anyhow crate from the local Cargo registry),
#            served by one rma daemon. Reported on its own row, never pooled with
#            same-repo numbers.
# Output: <outdir>/<workload>-<config>-<n>/result.json (+ gain.json for rma),
#         <outdir>/summary.json and <outdir>/summary.md (scripts/bench-report.py).
source "$(dirname "$0")/bench-lib.sh"

OUT="${1:?usage: bench.sh <outdir> [runs]}"
mkdir -p "$OUT" && OUT="$(cd "$OUT" && pwd)"  # absolute: RMA_HOME etc. are used from inside the clone
RUNS="${2:-3}"
RUN_BUDGET_USD="${RUN_BUDGET_USD:-0.40}"
TOTAL_BUDGET_USD="${TOTAL_BUDGET_USD:-6}"
CONFIGS="${CONFIGS:-none rtk rma}"
WORKLOADS="${WORKLOADS:-single multi sessions repos}"
mkdir -p "$OUT"

SINGLE='In this repository, find where the cache key for shared command results is computed and list which inputs it hashes. Explore with shell commands (git, grep or rg, ls, cat, head). Answer in at most 10 bullet points.'
MULTI='Use the Agent tool to start three general-purpose subagents in parallel, in the foreground. Give each one of these questions about this repository and tell it to begin with `git status` and `git ls-files`, then explore with shell commands (git, grep or rg, ls, cat, head) and answer in at most 6 bullet points: (a) How does the daemon handle a CacheBegin request? (b) How are per-agent budgets enforced? (c) How is the MCP server started and which tools does it offer? Then combine their answers into at most 15 bullet points.'

# pipes: the shape of most RTK rewrites in a real ledger (rtk-ai/rtk#4627 A/B): chains
# where some part (find, xargs, sort, uniq) has no allow rule.
PIPES='In this repository, answer using shell pipelines only (no Read or Grep tools): (1) the 5 Rust files with the most lines (find crates -name "*.rs" | xargs wc -l | sort -n | tail); (2) the 5 crates most often imported with `use` across crates/ (grep -rhoE "^use [a-z_]+" crates | sort | uniq -c | sort -rn | head); (3) the file and function where the cache key for shared command results is computed (grep -rn with a pattern of your choice | head). Answer in at most 10 bullet points.'

SESSION_INTRO='In this repository, begin with `git status` and `git ls-files`, then explore with shell commands (git, grep or rg, ls, cat, head) and answer in at most 6 bullet points: '
SESSION_QS=('How does the daemon handle a CacheBegin request?'
            'How are per-agent budgets enforced?'
            'How is the MCP server started and which tools does it offer?')

REPOS_Q='This repository uses the anyhow crate; its source is at %s (read-only). Begin with `git ls-files` and read src/main.rs, then explore the anyhow source with shell commands (rg or grep, cat, head, sed -n) and answer in at most 8 bullet points: (1) what this program does with anyhow; (2) how the `Context` trait (`context` / `with_context`) wraps an error inside anyhow; (3) how `Error::chain` walks the chain of causes.'

# rma variants: rma = defaults (RTK + shared cache); rmamap = + a compact repo map injected
# into every agent; rmafull = + full map and handoff; rmaproxy = defaults + API proxy;
# rmanoguide = defaults without the start-of-agent notes ([guidance] enabled = false);
# rmaeffort = defaults + API proxy lowering subagent effort to "low" (P6);
# rmaroute = defaults + API proxy running every subagent on Haiku (P5b);
# rmaroutelow = rmaroute + subagent effort "low" (P5b + P6).
rma_extra() {
  case "$1" in
    rmamap) printf '[map]\ninject = "all"\nmax_chars = 1500\n' ;;
    rmafull) printf '[map]\ninject = "all"\n[handoff]\nenabled = true\n' ;;
    rmanoguide) printf '[guidance]\nenabled = false\n' ;;
    # rtk-ai/rtk#4627 A/B (PERM_MODE=auto): rmaauto = defaults (auto_mode_rewrites =
    # "allowed-only"), rmaautoall = every RTK rewrite kept, as before v0.2.11.
    rmaautoall) printf '[rtk]\nauto_mode_rewrites = "all"\n' ;;
    *) ;;
  esac
}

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
      cell_budget=$RUN_BUDGET_USD
      [ "$w" = sessions ] || [ "$w" = repos ] && cell_budget=$(python3 -c "print(3 * $RUN_BUDGET_USD)")
      if python3 -c "import sys; sys.exit(0 if $total + $cell_budget > $TOTAL_BUDGET_USD else 1)"; then
        echo "stop: spent \$$total, next run could pass TOTAL_BUDGET_USD=$TOTAL_BUDGET_USD" >&2
        break 3
      fi
      extra="$(rma_extra "$c")"
      export BENCH_CONFIG="$c"
      if [ "$w" = repos ]; then new_repos_run "$d" "$c" "$extra" 3; else new_run "$d" "$c" "$extra"; fi
      start=$(date +%s)
      case "$w" in
        single) run_claude "$d" "$RUN_BUDGET_USD" "$SINGLE" ;;
        pipes) run_claude "$d" "$RUN_BUDGET_USD" "$PIPES" ;;
        multi) run_claude "$d" "$RUN_BUDGET_USD" "$MULTI" ;;
        sessions)
          run_sessions "$d" "$RUN_BUDGET_USD" \
            "$SESSION_INTRO${SESSION_QS[0]}" "$SESSION_INTRO${SESSION_QS[1]}" "$SESSION_INTRO${SESSION_QS[2]}" ;;
        repos)
          q=$(printf "$REPOS_Q" "$DEP_SRC")
          ADD_DIR="$DEP_SRC" SESSION_REPOS=1 run_sessions "$d" "$RUN_BUDGET_USD" "$q" "$q" "$q" ;;
      esac
      if [ "$c" = rmaproxy ] || [ "$c" = rmaeffort ] || [ "$c" = rmaroute ] || [ "$c" = rmaroutelow ]; then
        "$RMA_BIN" daemon start >/dev/null 2>&1 || true
        "$RMA_BIN" gain --usage --format json > "$d/usage.json" 2>/dev/null || true
      fi
      if [[ "$c" == rma* ]]; then
        sleep 6   # let RTK rows settle before correlation
        "$RMA_BIN" gain --by-agent --format json > "$d/gain.json" 2>/dev/null || true
        "$RMA_BIN" gain --by-repo --format json > "$d/gain-repos.json" 2>/dev/null || true
      fi
      echo "$w/$c/$n: $(( $(date +%s) - start ))s, total spent \$$(spent)"
      rm -rf "$d/repo" "$d"/repo-*
    done
  done
done
python3 "$(dirname "$0")/bench-report.py" "$OUT"
