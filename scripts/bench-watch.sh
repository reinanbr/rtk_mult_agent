#!/usr/bin/env bash
# Follow a running benchmark from another terminal: progress, spend, the last runs and
# the current overall ranking, refreshed every few seconds. Read-only.
#
# Usage: scripts/bench-watch.sh [outdir] [seconds]
#   outdir  default: the most recent bench/results/* directory
#   seconds default: 10
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
OUT="${1:-$(ls -dt "$ROOT"/bench/results/*/ 2>/dev/null | head -1)}"
OUT="${OUT%/}"
EVERY="${2:-10}"
LOG="$ROOT/bench/results/compare-run.log"
[ -d "$OUT" ] || { echo "no results directory: $OUT" >&2; exit 1; }

while true; do
  report="$(python3 "$ROOT/scripts/bench-report.py" "$OUT" 2>/dev/null)"
  clear
  printf 'rma benchmark  %s  (every %ss, Ctrl-C to quit)\n' "$(date +%T)" "$EVERY"
  printf 'results: %s\n\n' "$OUT"
  python3 - "$OUT" <<'EOF'
import collections, glob, json, os, sys
out = sys.argv[1]
done = collections.Counter()
spent = 0.0
for f in glob.glob(f"{out}/*/result.json"):
    w, c, _ = os.path.basename(os.path.dirname(f)).split("-")
    done[(w, c)] += 1
    try:
        spent += json.load(open(f)).get("total_cost_usd") or 0
    except Exception:
        pass
ws = sorted({w for w, _ in done})
cs = sorted({c for _, c in done})
print(f"runs done: {sum(done.values())}   spent: ${spent:.2f}\n")
print("config".ljust(10) + "".join(w.rjust(10) for w in ws))
for c in cs:
    print(c.ljust(10) + "".join(str(done[(w, c)]).rjust(10) for w in ws))
EOF
  if [ -f "$LOG" ]; then
    printf '\nlast runs:\n'
    grep -E '^[a-z]+/[a-z]+/[0-9]+:|stop:|exit=' "$LOG" | tail -n 5 | sed 's/^/  /'
  fi
  if pgrep -f "scripts/bench.sh" >/dev/null; then
    printf '\nstatus: running\n'
  else
    printf '\nstatus: not running\n'
  fi
  printf '\n%s\n' "$(printf '%s\n' "$report" | sed -n '/### Overall rank/,$p')"
  sleep "$EVERY"
done
