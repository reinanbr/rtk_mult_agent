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

# project_settings <repo dir> <config>: read-only allow rules (+ the RTK hook for rtk).
project_settings() {
  local repo="$1" config="$2" hooks='{}'
  mkdir -p "$repo/.claude"
  if [ "$config" = rtk ]; then
    hooks='{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"rtk hook claude"}]}]}'
  fi
  printf '{"permissions":{"allow":%s,"deny":%s},"hooks":%s}\n' "$ALLOW" "$DENY" "$hooks" \
    > "$repo/.claude/settings.json"
}

# new_run <dir> <config: none|rtk|rma> [extra rma config toml]
new_run() {
  local dir="$1" config="$2" extra="${3:-}"
  mkdir -p "$dir" && dir="$(cd "$dir" && pwd)"
  rm -rf "$dir"
  mkdir -p "$dir/home"
  git clone -q "$ROOT" "$dir/repo"
  git -C "$dir/repo" -c advice.detachedHead=false checkout -q "$BENCH_COMMIT"
  project_settings "$dir/repo" "$config"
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

# new_repos_run <dir> <config> <extra rma toml> <n>: n small unrelated Rust repos
# <dir>/repo-1..n (each its own git repo and code, all depending on the anyhow crate from
# the local Cargo registry), one rma home / daemon for all of them.
DEP_SRC="${DEP_SRC:-$(ls -d "${CARGO_HOME:-$HOME/.cargo}"/registry/src/*/anyhow-1.* 2>/dev/null | sort -V | tail -1)}"
new_repos_run() {
  local dir="$1" config="$2" extra="$3" n="$4"
  [ -d "$DEP_SRC" ] || { echo "no anyhow sources in the Cargo registry (set DEP_SRC)" >&2; return 1; }
  mkdir -p "$dir" && dir="$(cd "$dir" && pwd)"
  rm -rf "$dir"
  mkdir -p "$dir/home"
  local kinds=(config http parser) i
  for i in $(seq 1 "$n"); do
    local r="$dir/repo-$i" k="${kinds[$(( (i - 1) % 3 ))]}"
    mkdir -p "$r/src"
    printf '[package]\nname = "%s-tool"\nversion = "0.1.0"\nedition = "2021"\n\n[dependencies]\nanyhow = "1"\n' "$k" > "$r/Cargo.toml"
    case "$k" in
      config) printf '%s\n' 'use anyhow::{bail, Context, Result};' '' \
        'fn load(path: &str) -> Result<String> {' \
        '    let s = std::fs::read_to_string(path).with_context(|| format!("reading {path}"))?;' \
        '    if s.trim().is_empty() { bail!("{path} is empty"); }' '    Ok(s)' '}' '' \
        'fn main() -> Result<()> {' '    let cfg = load("app.toml").context("loading config")?;' \
        '    println!("{}", cfg.len());' '    Ok(())' '}' > "$r/src/main.rs" ;;
      http) printf '%s\n' 'use anyhow::{anyhow, Context, Result};' '' \
        'fn status(line: &str) -> Result<u16> {' \
        '    let code = line.split_whitespace().nth(1).ok_or_else(|| anyhow!("no status in {line:?}"))?;' \
        '    code.parse().context("status is not a number")' '}' '' \
        'fn main() -> Result<()> {' '    let s = status("HTTP/1.1 200 OK")?;' \
        '    for cause in anyhow!("outer").chain() { eprintln!("{cause}"); }' \
        '    println!("{s}");' '    Ok(())' '}' > "$r/src/main.rs" ;;
      parser) printf '%s\n' 'use anyhow::{ensure, Context, Result};' '' \
        'fn parse(input: &str) -> Result<Vec<i64>> {' \
        '    ensure!(!input.is_empty(), "empty input");' \
        '    input.split(",").map(|t| t.trim().parse::<i64>().with_context(|| format!("bad token {t:?}"))).collect()' '}' '' \
        'fn main() -> Result<()> {' '    let v = parse("1, 2, x").map_err(|e| e.context("parsing argv"))?;' \
        '    println!("{v:?}");' '    Ok(())' '}' > "$r/src/main.rs" ;;
    esac
    git -C "$r" init -q
    git -C "$r" add -A
    git -C "$r" -c user.name=bench -c user.email=bench@localhost commit -qm init
    project_settings "$r" "$config"
  done
  printf '[daemon]\nidle_timeout_secs = 600\n%s\n' "$extra" > "$dir/home/config.toml"
  export RMA_HOME="$dir/home" RMA_CONFIG="$dir/home/config.toml" RTK_DB_PATH="$dir/rtk-history.db"
  if [ "$config" = rma ]; then
    for i in $(seq 1 "$n"); do (cd "$dir/repo-$i" && "$RMA_BIN" init >/dev/null); done
  fi
}

# claude_once <dir> <budget-usd> <prompt> <name> [repo subdir, default repo]
#   → writes <dir>/<name>.json (no daemon stop)
claude_once() {
  local dir="$1" budget="$2" prompt="$3" name="$4" repo="${5:-repo}"
  local allow deny
  read -r -a allow <<< "$(cli_rules "$ALLOW")"
  read -r -a deny <<< "$(cli_rules "$DENY")"
  local add=()
  [ -n "${ADD_DIR:-}" ] && add=(--add-dir "$ADD_DIR")
  (cd "$dir/$repo" && timeout 900 claude -p "$prompt" \
      "${add[@]}" \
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
# With SESSION_REPOS=1, session i runs in <dir>/repo-i instead (new_repos_run).
run_sessions() {
  local dir="$1" budget="$2"; shift 2
  local i=0 pids=() repo
  for prompt in "$@"; do
    i=$((i + 1))
    repo=repo; [ "${SESSION_REPOS:-0}" = 1 ] && repo="repo-$i"
    claude_once "$dir" "$budget" "$prompt" "session-$i" "$repo" &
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
