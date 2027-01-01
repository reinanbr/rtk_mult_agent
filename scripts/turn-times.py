#!/usr/bin/env python3
"""Where the time of an agent's turn goes: process start, first line, first text, answer, exit.

Usage: scripts/turn-times.py [claude|codex] [runs]

Runs the installed CLI with a one-word prompt in an empty directory. Each run spends a
little of the account it is logged in to. Times in ms from the start of the process.
"""
import json
import statistics
import subprocess
import sys
import tempfile
import time

CMD = {
    "claude": ["claude", "-p", "--model", "haiku", "--output-format", "stream-json", "--verbose",
               "--include-partial-messages", "--safe-mode", "--tools", ""],
    "codex": ["codex", "exec", "--json", "--skip-git-repo-check", "--ephemeral", "--effort", "low",
              "-c", 'sandbox_mode="read-only"', "-"],
}


def run(who):
    with tempfile.TemporaryDirectory() as d:
        t0 = time.monotonic()
        p = subprocess.Popen(CMD[who], cwd=d, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             stderr=subprocess.DEVNULL)
        p.stdin.write(b"Say only: ok")
        p.stdin.close()
        t, results = {}, 0
        for line in p.stdout:
            now = round((time.monotonic() - t0) * 1000)
            t.setdefault("first line", now)
            v = json.loads(line)
            # Some system lines have a string in `event`.
            delta = v["type"] == "stream_event" and v["event"].get("delta", {}).get("type") == "text_delta"
            if delta or v.get("item", {}).get("type") == "agent_message":
                t.setdefault("first text", now)
            if v["type"] in ("result", "turn.completed"):
                t["answer"] = now
                results += 1
        p.wait()
        if p.returncode or not results:
            sys.exit(f"{who}: no successful turn (exit {p.returncode})")
        t["exit"] = round((time.monotonic() - t0) * 1000)
        t["answers"] = results
        return t


who = sys.argv[1] if len(sys.argv) > 1 else "claude"
runs = [run(who) for _ in range(int(sys.argv[2]) if len(sys.argv) > 2 else 3)]
print(who, "median of", len(runs))
for k in runs[0]:
    v = [r.get(k, 0) for r in runs]
    print(f"  {k:<11}{statistics.median(v):>7}   {v}")
