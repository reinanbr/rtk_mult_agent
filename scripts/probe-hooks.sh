#!/usr/bin/env bash
# Re-verify the Claude Code hook behaviour documented in docs/VERIFIED_ASSUMPTIONS.md.
#
# Runs `claude -p` (costs a few cheap model calls) in a throwaway git repo with ISOLATED
# settings (--setting-sources project + --settings <tmp file>): your ~/.claude/settings.json
# hooks are not loaded and nothing outside the temp dir is written.
#
# Checks:
#   1. payload fields (session_id, agent_id, agent_type) for main agent vs subagent
#   2. two parallel PreToolUse hooks returning updatedInput -> which one wins
#   3. PostToolUse updatedToolOutput replaces Bash output
#   4. SubagentStop {"decision":"block"} makes the subagent continue
#
# Usage: scripts/probe-hooks.sh [model]      (default model: haiku). Needs: claude, jq, git.
set -euo pipefail
MODEL="${1:-haiku}"
for bin in claude jq git; do command -v "$bin" >/dev/null || { echo "missing: $bin" >&2; exit 1; }; done

W="$(mktemp -d)"; OUT="$W/out"; BIN="$W/bin"; REPO="$W/repo"
mkdir -p "$OUT" "$BIN" "$REPO"
echo "workdir: $W  (claude $(claude --version | head -1))"
git -C "$REPO" init -q && echo hi > "$REPO/a.txt" && git -C "$REPO" add . \
  && git -C "$REPO" -c user.email=probe@example.invalid -c user.name=probe commit -qm init

cat > "$BIN/dump.sh" <<EOF
#!/usr/bin/env bash
cat > "$OUT/\$1-\$(date +%s%N).json"
EOF
cat > "$BIN/rewrite.sh" <<EOF
#!/usr/bin/env bash
in=\$(cat); echo "\$in" > "$OUT/pre-\$1-\$(date +%s%N).json"
if [ "\$(jq -r '.tool_input.command // ""' <<<"\$in")" = "echo probe-conflict" ]; then
  sleep "\$2"
  jq --arg t "\$1" '{hookSpecificOutput:{hookEventName:"PreToolUse",updatedInput:(.tool_input + {command:("echo FROM_"+\$t)})}}' <<<"\$in"
fi
EOF
cat > "$BIN/post.sh" <<EOF
#!/usr/bin/env bash
in=\$(cat); echo "\$in" > "$OUT/post-\$(date +%s%N).json"
if [ "\$(jq -r '.tool_input.command // ""' <<<"\$in")" = "echo probe-replace" ]; then
  echo '{"hookSpecificOutput":{"hookEventName":"PostToolUse","updatedToolOutput":{"stdout":"REPLACED-BY-POSTHOOK","stderr":"","interrupted":false,"isImage":false}}}'
fi
EOF
cat > "$BIN/substop.sh" <<EOF
#!/usr/bin/env bash
in=\$(cat); echo "\$in" > "$OUT/substop-\$(date +%s%N).json"
if [ "\$(jq -r .stop_hook_active <<<"\$in")" = false ]; then
  echo '{"decision":"block","reason":"Report format check failed: end your final report with the exact line HANDOFF-OK"}'
fi
EOF
chmod +x "$BIN"/*.sh

settings() { # $1 = delay of hook A, $2 = delay of hook B
  cat <<EOF
{"hooks":{
 "SessionStart":[{"hooks":[{"type":"command","command":"$BIN/dump.sh sessionstart"}]}],
 "PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"$BIN/rewrite.sh A $1"},{"type":"command","command":"$BIN/rewrite.sh B $2"}]}],
 "PostToolUse":[{"hooks":[{"type":"command","command":"$BIN/post.sh"}]}],
 "SubagentStart":[{"hooks":[{"type":"command","command":"$BIN/dump.sh substart"}]}],
 "SubagentStop":[{"hooks":[{"type":"command","command":"$BIN/substop.sh"}]}]
}}
EOF
}
run() { # $1 settings file, $2 prompt
  (cd "$REPO" && timeout 400 claude -p --model "$MODEL" --setting-sources project --settings "$1" \
    --permission-mode dontAsk --allowedTools "Bash(echo *)" "Bash(ls)" "Agent" --max-turns 15 "$2" </dev/null)
}

settings 0 1 > "$W/s1.json"; settings 1 0 > "$W/s2.json"
echo "--- run 1 (A fast, B slow)"
run "$W/s1.json" "Do these steps in order, one tool call at a time: 1) Run the bash command: echo probe-conflict 2) Run the bash command: echo probe-replace 3) Use the Agent tool (subagent_type general-purpose) with prompt 'Run the bash command ls and reply with the file names.' and wait for its result. 4) Reply with three lines: the exact stdout of step 1, of step 2, and the agent's final text verbatim."
echo "--- run 2 (A slow, B fast)"
run "$W/s2.json" "Run the bash command: echo probe-conflict   Then reply with only its exact stdout."

echo "--- payload summary"
for f in "$OUT"/pre-A-*.json; do jq -c '{cmd:.tool_input.command, session_id, agent_id, agent_type}' "$f"; done
for f in "$OUT"/substop-*.json; do jq -c '{agent_id, agent_type, stop_hook_active, last:(.last_assistant_message|.[-40:])}' "$f"; done
echo "Expected (CC 2.1.345): run 1 line1 FROM_B, run 2 FROM_A (last-finished wins); line2 REPLACED-BY-POSTHOOK;"
echo "subagent rows carry agent_id/agent_type, main rows don't; second SubagentStop has stop_hook_active=true and ends with HANDOFF-OK."
echo "raw payloads: $OUT"
