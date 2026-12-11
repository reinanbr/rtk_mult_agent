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

ALLOW='["Bash(git:*)","Bash(rtk:*)","Bash(ls:*)","Bash(cat:*)","Bash(head:*)","Bash(tail:*)","Bash(wc:*)","Bash(grep:*)","Bash(rg:*)","Bash(find:*)","Bash(tree:*)","Read","Grep","Glob","Agent","Task"]'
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

# run_claude <dir> <budget-usd> <prompt>  → writes <dir>/result.json
run_claude() {
  local dir="$1" budget="$2" prompt="$3"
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
      --output-format json < /dev/null) > "$dir/result.json" 2> "$dir/stderr.log" || true
  "$RMA_BIN" daemon stop >/dev/null 2>&1 || true
}
