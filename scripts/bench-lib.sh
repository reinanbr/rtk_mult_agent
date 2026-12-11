# shellcheck shell=bash
# Shared setup for scripts/bench.sh and scripts/probe-m5.sh. Source it, don't run it.
#
# Every run gets: a fresh clone of this repo at a fixed commit, project-only settings
# (your user settings, CLAUDE.md and global hooks are not loaded), read-only allow rules,
# `dontAsk` permission mode, and its own rma home / daemon / RTK history.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
RMA_BIN="${RMA_BIN:-$ROOT/target/release/rma}"
BENCH_COMMIT="${BENCH_COMMIT:-1099506}"
MODEL="${MODEL:-haiku}"

ALLOW='["Bash(git:*)","Bash(rtk:*)","Bash(ls:*)","Bash(cat:*)","Bash(head:*)","Bash(tail:*)","Bash(sed:*)","Bash(echo:*)","Bash(cd:*)","Bash(pwd:*)","Bash(wc:*)","Bash(grep:*)","Bash(rg:*)","Bash(find:*)","Bash(tree:*)","Read","Grep","Glob","Agent","Task"]'
DENY='["Bash(rm:*)","Edit","Write","NotebookEdit","WebFetch","WebSearch"]'

# new_run <dir> <config: none|rtk|rma> [extra rma config toml]
new_run() {
  local dir="$1" config="$2" extra="${3:-}"
  mkdir -p "$dir" && dir="$(cd "$dir" && pwd)"
  rm -rf "$dir"
  mkdir -p "$dir/home"
  git clone -q "$ROOT" "$dir/repo"
  git -C "$dir/repo" -c advice.detachedHead=false checkout -q "$BENCH_COMMIT"
  mkdir -p "$dir/repo/.claude"
  local hooks='{}'
  if [ "$config" = rtk ]; then
    hooks='{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"rtk hook claude"}]}]}'
  fi
  printf '{"permissions":{"allow":%s,"deny":%s},"hooks":%s}\n' "$ALLOW" "$DENY" "$hooks" \
    > "$dir/repo/.claude/settings.json"
  printf '[daemon]\nidle_timeout_secs = 600\n%s\n' "$extra" > "$dir/home/config.toml"
  export RMA_HOME="$dir/home" RMA_CONFIG="$dir/home/config.toml" RTK_DB_PATH="$dir/rtk-history.db"
  if [ "$config" = rma ]; then
    (cd "$dir/repo" && "$RMA_BIN" init >/dev/null)
  fi
}

# Project-settings permissions are ignored in an untrusted workspace (Claude Code 2.1.345),
# so the same rules also go on the command line. RTK still reads them from the project
# file to decide its own `allow`.
cli_rules() {
  python3 -c 'import json,sys; print(" ".join(json.loads(sys.argv[1])))' "$1"
}

# claude_once <dir> <budget-usd> <prompt> <name>  → writes <dir>/<name>.json (no daemon stop)
claude_once() {
  local dir="$1" budget="$2" prompt="$3" name="$4"
  local allow deny
  read -r -a allow <<< "$(cli_rules "$ALLOW")"
  read -r -a deny <<< "$(cli_rules "$DENY")"
  (cd "$dir/repo" && timeout 900 claude -p "$prompt" \
      --allowedTools "${allow[@]}" \
      --disallowedTools "${deny[@]}" \
      --model "$MODEL" \
      --setting-sources project,local \
      --strict-mcp-config \
      --permission-mode dontAsk \
      --max-budget-usd "$budget" \
      --output-format json < /dev/null) > "$dir/$name.json" 2> "$dir/$name.stderr.log" || true
}

# run_claude <dir> <budget-usd> <prompt>  → writes <dir>/result.json
run_claude() {
  claude_once "$1" "$2" "$3" result
  "$RMA_BIN" daemon stop >/dev/null 2>&1 || true
}

# run_sessions <dir> <budget-usd per session> <prompt>...  → N independent `claude -p`
# processes started together in the same clone (one rma daemon serves them all), then
# <dir>/result.json = their sum (cost, tokens, turns), wall time = the slowest.
run_sessions() {
  local dir="$1" budget="$2"; shift 2
  local i=0 pids=()
  for prompt in "$@"; do
    i=$((i + 1))
    claude_once "$dir" "$budget" "$prompt" "session-$i" &
    pids+=($!)
  done
  wait "${pids[@]}" || true
  "$RMA_BIN" daemon stop >/dev/null 2>&1 || true
  python3 - "$dir" <<'EOF'
import glob, json, sys
d = sys.argv[1]
agg = {"total_cost_usd": 0.0, "num_turns": 0, "duration_ms": 0, "is_error": False,
       "result": "", "usage": {}, "sessions": 0}
for f in sorted(glob.glob(f"{d}/session-*.json")):
    try:
        r = json.load(open(f))
    except Exception:
        agg["is_error"] = True
        continue
    agg["sessions"] += 1
    agg["total_cost_usd"] += r.get("total_cost_usd") or 0
    agg["num_turns"] += r.get("num_turns") or 0
    agg["duration_ms"] = max(agg["duration_ms"], r.get("duration_ms") or 0)
    agg["is_error"] |= bool(r.get("is_error"))
    agg["result"] += (r.get("result") or "") + "\n"
    for k, v in (r.get("usage") or {}).items():
        if isinstance(v, (int, float)):
            agg["usage"][k] = agg["usage"].get(k, 0) + v
json.dump(agg, open(f"{d}/result.json", "w"))
EOF
}
