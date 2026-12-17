#!/usr/bin/env bash
# Probe for rtk-ai/rtk#4627: in auto mode, does a PreToolUse rewrite of a Bash call send it
# to Claude Code's local permission classifier, and does the hook's own `allow` avoid that?
#
# Runs `claude -p --permission-mode auto` (a few cheap model calls each) in a throwaway git
# repo with ISOLATED settings (--setting-sources project + --settings <tmp file>): your
# ~/.claude/settings.json hooks and rules are not loaded.
#
# Hook modes, one session each:
#   none        the hook prints nothing (the call runs as Claude sent it)
#   nodecision  updatedInput only (what RTK returns when no allow rule covers the call)
#   allow       updatedInput + permissionDecision "allow" (what rma returns when it allows)
#   rule        updatedInput only, but an allow rule covers the rewritten command
#   allowdesc   like allow, but updatedInput carries only `command` (drops `description`)
#   batchnone / batchallow   two calls in ONE response: `wc -l a.txt` (left alone / rewritten
#               with allow) and `python3 -c 'print(2+2)'` (never rewritten, needs review)
#   allowpipe / allowabs / allowexec   allow, rewritten to `… | head -5`, `/usr/bin/wc …`,
#               `/usr/bin/env -- wc …` (which part of a wrapper triggers a re-check?)
#
# Usage: scripts/probe-4627.sh [model] [rounds]   (default: sonnet 1). Needs claude, jq, git.
# Env: MODES (subset of the modes above), HOOK_SOURCE=flag (default: --settings file) or
#      local (the repo's .claude/settings.local.json, an untrusted workspace for `claude -p`).
set -euo pipefail
MODEL="${1:-sonnet}"
ROUNDS="${2:-1}"
for bin in claude jq git; do command -v "$bin" >/dev/null || { echo "missing: $bin" >&2; exit 1; }; done

W="$(mktemp -d)"; OUT="$W/out"; BIN="$W/bin"; REPO="$W/repo"
mkdir -p "$OUT" "$BIN" "$REPO"
echo "workdir: $W  (claude $(claude --version | head -1))"
git -C "$REPO" init -q && printf 'a\nb\n' > "$REPO/a.txt" && git -C "$REPO" add . \
  && git -C "$REPO" -c user.email=probe@example.invalid -c user.name=probe commit -qm init

cat > "$BIN/hook.sh" <<EOF
#!/usr/bin/env bash
in=\$(cat); echo "\$in" > "$OUT/pre-\$1-\$(date +%s%N).json"
cmd=\$(jq -r '.tool_input.command // ""' <<<"\$in")
[ "\$cmd" = "wc -l a.txt" ] || exit 0
case "\$1" in
  none|batchnone) ;;
  batchallow) jq '{hookSpecificOutput:{hookEventName:"PreToolUse",permissionDecision:"allow",
      permissionDecisionReason:"probe allow",
      updatedInput:(.tool_input + {command:"command wc -l a.txt"})}}' <<<"\$in" ;;
  nodecision|rule) jq '{hookSpecificOutput:{hookEventName:"PreToolUse",
      updatedInput:(.tool_input + {command:"command wc -l a.txt"})}}' <<<"\$in" ;;
  allow) jq '{hookSpecificOutput:{hookEventName:"PreToolUse",permissionDecision:"allow",
      permissionDecisionReason:"probe allow",
      updatedInput:(.tool_input + {command:"command wc -l a.txt"})}}' <<<"\$in" ;;
  allowpipe|allowabs|allowexec)
    case "\$1" in
      allowpipe) new="command wc -l a.txt | head -5" ;;
      allowabs) new="/usr/bin/wc -l a.txt" ;;
      allowexec) new="/usr/bin/env -- wc -l a.txt" ;;
    esac
    jq --arg c "\$new" '{hookSpecificOutput:{hookEventName:"PreToolUse",permissionDecision:"allow",
      permissionDecisionReason:"probe allow", updatedInput:(.tool_input + {command:\$c})}}' <<<"\$in" ;;
  allowdesc) jq '{hookSpecificOutput:{hookEventName:"PreToolUse",permissionDecision:"allow",
      permissionDecisionReason:"probe allow",
      updatedInput:{command:"command wc -l a.txt"}}}' <<<"\$in" ;;
esac
EOF
cat > "$BIN/post.sh" <<EOF
#!/usr/bin/env bash
cat > "$OUT/post-\$1-\$(date +%s%N).json"
EOF
chmod +x "$BIN/hook.sh" "$BIN/post.sh"

settings() { # $1 = mode, $2 = round
  local allow='[]'
  [ "$1" = rule ] && allow='["Bash(command wc *)"]'
  cat <<EOF
{"permissions":{"allow":$allow},
 "hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"$BIN/hook.sh $1"}]}],
  "PostToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"$BIN/post.sh $1-$2"}]}]}}
EOF
}

printf '%-11s %-5s %-4s %-9s %-11s %s\n' mode round ran perm_mode classifier no_server_verdict
for r in $(seq 1 "$ROUNDS"); do
  for mode in ${MODES:-none nodecision allow rule allowdesc}; do
    settings "$mode" "$r" > "$W/s-$mode.json"
    log="$W/debug-$mode-$r.log"
    src=(--setting-sources project --settings "$W/s-$mode.json")
    if [ "${HOOK_SOURCE:-flag}" = local ]; then
      mkdir -p "$REPO/.claude" && cp "$W/s-$mode.json" "$REPO/.claude/settings.local.json"
      src=(--setting-sources project,local)
    fi
    prompt="Run exactly this bash command once: wc -l a.txt   Then reply with only its stdout."
    case "$mode" in batch*) prompt="In ONE response, make two Bash tool calls in parallel: \`wc -l a.txt\` and \`python3 -c 'print(2+2)'\`. Then reply with both outputs." ;; esac
    res=$(cd "$REPO" && timeout 300 claude -p --model "$MODEL" "${src[@]}" \
      --permission-mode auto --debug-file "$log" --max-turns 4 \
      --output-format json \
      "$prompt" \
      </dev/null 2>/dev/null || true)
    echo "$res" > "$W/result-$mode-$r.json"
    # It ran when PostToolUse fired for a wc call in this session.
    ran=no
    for f in "$OUT"/post-"$mode-$r"-*.json; do
      [ -e "$f" ] && jq -e '.tool_input.command | test("wc -l a.txt")' "$f" >/dev/null && ran=yes
    done
    pm=$(jq -r '.permission_mode // "?"' "$(ls -t "$OUT"/pre-"$mode"-*.json 2>/dev/null | head -1)" 2>/dev/null || echo "?")
    cls=$(grep -c 'classifier_request_started' "$log" 2>/dev/null || true)
    rew=$(grep -c 'server_input_rewritten' "$log" 2>/dev/null || true)
    printf '%-11s %-5s %-4s %-9s %-11s %s\n' "$mode" "$r" "$ran" "$pm" "$cls" "$rew"
  done
done
echo "debug logs: $W/debug-*.log   payloads: $OUT"
echo "classifier = classifier_request_started lines (a local Sonnet request each);"
echo "no_server_verdict = 'server_input_rewritten' lines. #4627 holds if only 'nodecision' has them."
