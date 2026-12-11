#!/usr/bin/env bash
# M5 live checks (docs/VERIFIED_ASSUMPTIONS.md, "M4 checks"):
#  1. SubagentStart additionalContext (rma repo map) reaches the subagent.
#  2. After a SubagentStop block, the parent receives the *rewritten* report.
# Usage: scripts/probe-m5.sh <workdir>   (costs a few cents with haiku)
source "$(dirname "$0")/bench-lib.sh"

DIR="${1:?usage: probe-m5.sh <workdir>}"
new_run "$DIR" rma $'[map]\ninject = "subagents"\nmax_chars = 3000\n[handoff]\nenabled = true\nmax_tokens = 60\nslack_pct = 0'

PROMPT='Use the Agent tool exactly once, in the foreground (not in the background), with subagent_type "general-purpose" and this prompt: "Do not use any tools. Reply with two parts. PART 1: the exact first line of any text in your context that starts with [rma repo map, or the word NONE. PART 2: a detailed 400-word explanation of what a hash function is." When it returns, reply with the subagent result copied verbatim and nothing else.'
run_claude "$DIR" 0.30 "$PROMPT"

python3 - "$DIR/result.json" <<'EOF'
import json, sys
r = json.load(open(sys.argv[1]))
out = r.get("result") or ""
print("cost_usd:", r.get("total_cost_usd"), "is_error:", r.get("is_error"))
print("1. map reached subagent:", "[rma repo map" in out)
print("2. parent got rewritten report (sections, short):", "## Summary" in out, f"({len(out)} chars)")
print("--- parent's final text ---")
print(out[:1500])
EOF
