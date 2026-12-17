#!/usr/bin/env python3
"""Summarize an auto-mode A/B for rtk-ai/rtk#4627 (scripts/bench.sh with PERM_MODE=auto).

Usage: scripts/bench-4627.py <outdir> [config A] [config B]   (default: rmaauto rmaautoall)

Per run <workload>-<config>-<n>: session cost and wall time (result.json), Claude Code's
local classifier requests from the sessions' debug logs (`classifier_request_started`,
their `durationMs` and `classifierChars`; none of this is in total_cost_usd), RTK's saved
tokens and calls rma left unrewritten (gain.json). Each classifier request is attributed,
through the run's ledger, to an undecided rewrite (rtk-ai/rtk#4627 proper) or to a call
left alone whose sibling within 1.5 s was rewritten (the batch effect). Per workload: mean of each metric for
both configs, the difference B - A, and Welch's t (|t| >= 2 to call it a difference).
Writes <outdir>/summary-4627.md and prints it.
"""
import glob
import json
import math
import os
import re
import sqlite3
import statistics
import sys


def welch(a, b):
    if len(a) < 2 or len(b) < 2:
        return float("nan")
    va, vb = statistics.variance(a), statistics.variance(b)
    se = math.sqrt(va / len(a) + vb / len(b))
    if se == 0:
        return 0.0 if statistics.mean(a) == statistics.mean(b) else float("inf")
    return (statistics.mean(b) - statistics.mean(a)) / se


def run_metrics(d):
    try:
        r = json.load(open(os.path.join(d, "result.json")))
    except (OSError, ValueError):
        return None
    m = {
        "cost_usd": r.get("total_cost_usd") or 0.0,
        "wall_s": (r.get("duration_ms") or 0) / 1000,
        "turns": r.get("num_turns") or 0,
        "error": bool(r.get("is_error")),
        "classifier_reqs": 0,
        "classifier_s": 0.0,
        "classifier_kchars": 0.0,
        "cls_rewritten": 0,
        "cls_sibling": 0,
    }
    classified = []
    for log in glob.glob(os.path.join(d, "*.debug.log")):
        with open(log, errors="replace") as f:
            for line in f:
                if "classifier_request_started" in line:
                    m["classifier_reqs"] += 1
                elif "new action being classified" in line:
                    x = re.search(r"id=(toolu_\w+)", line)
                    if x:
                        classified.append(x.group(1))
                elif "classifier_request_finished" in line:
                    x = re.search(r"durationMs=(\d+)", line)
                    m["classifier_s"] += int(x.group(1)) / 1000 if x else 0
                elif "classifierChars=" in line:
                    x = re.search(r"classifierChars=(\d+)", line)
                    m["classifier_kchars"] += int(x.group(1)) / 1000 if x else 0
    db = os.path.join(d, "home", "rma.db")
    if classified and os.path.exists(db):
        con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
        rows = {
            r[0]: (r[1] == 1 or r[2] != "bypass", r[3])
            for r in con.execute(
                "select tool_use_id, rtk_rewritten, cache_status, ts_ms from ledger "
                "where tool_name = 'Bash'"
            )
        }
        for i in classified:
            if i not in rows:
                continue
            rewritten, ts = rows[i]
            if rewritten:
                m["cls_rewritten"] += 1
            elif any(k != i and rw and abs(t - ts) < 1500 for k, (rw, t) in rows.items()):
                m["cls_sibling"] += 1
    try:
        g = json.load(open(os.path.join(d, "gain.json")))
        t = g.get("total") or {}
        m["rtk_saved_tok"] = (t.get("rtk") or {}).get("saved_tokens_est") or 0
        m["cache_served"] = (t.get("rma") or {}).get("cache_served_calls") or 0
        unc = g.get("uncached_bash_calls") or {}
        if isinstance(unc, dict):
            m["unrewritten"] = unc.get("auto-unrewritten", 0)
        else:
            m["unrewritten"] = sum(
                (x.get("calls") or x.get("count") or 0)
                for x in unc
                if (x.get("reason") or x.get("note")) == "auto-unrewritten"
            )
    except (OSError, ValueError):
        pass
    return m


def main():
    out = sys.argv[1]
    ca = sys.argv[2] if len(sys.argv) > 2 else "rmaauto"
    cb = sys.argv[3] if len(sys.argv) > 3 else "rmaautoall"
    runs = {}
    for d in sorted(glob.glob(os.path.join(out, "*-*-*"))):
        if not os.path.isdir(d):
            continue
        w, c, _n = os.path.basename(d).rsplit("-", 2)
        m = run_metrics(d)
        if m is not None:
            runs.setdefault((w, c), []).append(m)
    metrics = ["classifier_reqs", "cls_rewritten", "cls_sibling", "classifier_s", "classifier_kchars", "cost_usd", "wall_s",
               "turns", "rtk_saved_tok", "cache_served", "unrewritten"]
    lines = [f"# rtk-ai/rtk#4627 A/B: A = {ca}, B = {cb}", ""]
    for w in sorted({w for w, _ in runs}):
        a, b = runs.get((w, ca), []), runs.get((w, cb), [])
        errs = sum(x["error"] for x in a + b)
        lines += [f"## {w} (n = {len(a)} / {len(b)}, errors {errs})", "",
                  "| metric | A mean | B mean | B - A | Welch t |", "|---|---|---|---|---|"]
        for k in metrics:
            va = [x[k] for x in a if k in x]
            vb = [x[k] for x in b if k in x]
            if not va or not vb:
                continue
            ma, mb = statistics.mean(va), statistics.mean(vb)
            lines.append(f"| {k} | {ma:.3f} | {mb:.3f} | {mb - ma:+.3f} | {welch(va, vb):+.2f} |")
        lines.append("")
    text = "\n".join(lines)
    open(os.path.join(out, "summary-4627.md"), "w").write(text + "\n")
    print(text)


if __name__ == "__main__":
    main()
