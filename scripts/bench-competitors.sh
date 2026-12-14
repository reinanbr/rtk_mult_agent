#!/usr/bin/env bash
# Set up the comparison configs for scripts/bench.sh, without touching your real HOME:
# each tool's own installer runs with HOME pointing at a throwaway directory, and what it
# registered for Claude Code (hooks, MCP servers) is copied into $COMP_DIR/<config>/, with
# every command rewritten to keep using that throwaway HOME. bench.sh then puts those
# hooks in the benchmark clone's project settings only.
#
# Usage: scripts/bench-competitors.sh <bin dir with squeez / lean-ctx / tokenade>
# Configs written: cte (claude-token-efficient CLAUDE.md), squeez, leanctx, tokenade
# (each only if its binary is in <bin dir>).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BIN="$(cd "${1:?usage: bench-competitors.sh <bin dir>}" && pwd)"
COMP_DIR="${COMP_DIR:-$ROOT/bench/competitors}"
mkdir -p "$COMP_DIR"

# capture <config> <fake home>: hooks + MCP servers the installer wrote under <fake home>.
capture() {
  local name="$1" fh="$2" out="$COMP_DIR/$1"
  mkdir -p "$out"
  python3 - "$fh" "$out" "$BIN" <<'EOF'
import json, os, sys, shlex
fh, out, bindir = sys.argv[1:4]
q = shlex.quote
prefix = (f"env HOME={q(fh)} XDG_CONFIG_HOME={q(fh + '/.config')} XDG_DATA_HOME={q(fh + '/.local/share')} "
          f"XDG_STATE_HOME={q(fh + '/.local/state')} XDG_CACHE_HOME={q(fh + '/.cache')} PATH={q(bindir)}:$PATH ")
def load(p):
    try:
        return json.load(open(p))
    except Exception:
        return {}
hooks = {}
for f in (".claude/settings.json", ".claude/settings.local.json"):
    for ev, entries in (load(os.path.join(fh, f)).get("hooks") or {}).items():
        for e in entries:
            for h in e.get("hooks", []):
                if h.get("type") == "command":
                    h["command"] = prefix + h["command"]
            hooks.setdefault(ev, []).append(e)
json.dump(hooks, open(f"{out}/hooks.json", "w"), indent=1)
servers = {}
for f in (".claude.json", ".claude/settings.json", ".mcp.json"):
    servers.update(load(os.path.join(fh, f)).get("mcpServers") or {})
for s in servers.values():
    s.setdefault("env", {})["HOME"] = fh
    if s.get("command") and not os.path.isabs(s["command"]) and os.path.exists(os.path.join(bindir, s["command"])):
        s["command"] = os.path.join(bindir, s["command"])
if servers:
    json.dump({"mcpServers": servers}, open(f"{out}/mcp.json", "w"), indent=1)
    json.dump([f"mcp__{n}" for n in servers], open(f"{out}/allow.json", "w"))
print(f"{os.path.basename(out)}: hooks on {sorted(hooks)}; MCP servers {sorted(servers)}")
EOF
}

fresh_home() {
  local fh="$COMP_DIR/.home-$1"
  rm -rf "$fh" && mkdir -p "$fh/.claude"
  echo "$fh"
}

# in_home <fake home> <cmd…>: run an installer with HOME, XDG dirs *and* the working
# directory inside the fake home (some installers also write project files into the cwd).
in_home() {
  local fh="$1"; shift
  (cd "$fh" && env HOME="$fh" XDG_CONFIG_HOME="$fh/.config" XDG_DATA_HOME="$fh/.local/share" \
     XDG_STATE_HOME="$fh/.local/state" XDG_CACHE_HOME="$fh/.cache" PATH="$BIN:$PATH" "$@")
}

# claude-token-efficient: a project CLAUDE.md (MIT), nothing to run.
mkdir -p "$COMP_DIR/cte"
curl -fsSL https://raw.githubusercontent.com/drona23/claude-token-efficient/main/CLAUDE.md \
  -o "$COMP_DIR/cte/CLAUDE.md" && echo "cte: CLAUDE.md ($(wc -c < "$COMP_DIR/cte/CLAUDE.md") bytes)"

if [ -x "$BIN/squeez" ]; then
  fh=$(fresh_home squeez)
  in_home "$fh" "$BIN/squeez" setup --host=claude-code > "$COMP_DIR/squeez-setup.log" 2>&1 < /dev/null || true
  capture squeez "$fh"
fi
if [ -x "$BIN/lean-ctx" ]; then
  fh=$(fresh_home leanctx)
  in_home "$fh" "$BIN/lean-ctx" init --agent claude > "$COMP_DIR/leanctx-setup.log" 2>&1 < /dev/null || true
  capture leanctx "$fh"
fi
if [ -x "$BIN/tokenade" ]; then
  fh=$(fresh_home tokenade)
  in_home "$fh" env TOKENADE_NO_AUTO_UPDATE=1 "$BIN/tokenade" install --only claude-code \
    > "$COMP_DIR/tokenade-setup.log" 2>&1 < /dev/null || true
  capture tokenade "$fh"
  echo "TOKENADE_NO_AUTO_UPDATE=1" > "$COMP_DIR/tokenade/env"
fi
