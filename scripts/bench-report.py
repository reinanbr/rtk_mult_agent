#!/usr/bin/env python3
"""Summarize scripts/bench.sh output: <outdir>/summary.json and <outdir>/summary.md.

Per (workload, config): mean and min-max of cost, tokens, turns and wall time, plus a
keyword check on the answer (a crude correctness guard, not a quality score).
"""
import glob
import json
import os
import sqlite3
import statistics
import sys

KEYWORDS = {
    "single": ["blake3", "git status", "cwd"],
    "multi": ["cachebegin", "budget", "mcp"],
    "sessions": ["cachebegin", "budget", "mcp"],
    "repos": ["context", "chain", "source"],
}


def load(path):
    r = json.load(open(path))
    u = r.get("usage") or {}
    inp = (u.get("input_tokens") or 0) + (u.get("cache_creation_input_tokens") or 0) + (
        u.get("cache_read_input_tokens") or 0
    )
    text = (r.get("result") or "").lower()
    return {
        "cost_usd": r.get("total_cost_usd") or 0.0,
        "input_tokens": inp,
        "output_tokens": u.get("output_tokens") or 0,
        "turns": r.get("num_turns") or 0,
        "duration_s": (r.get("duration_ms") or 0) / 1000,
        "error": bool(r.get("is_error")),
        "answer": text,
    }


def stats(vals):
    if not vals:
        return None
    return {"mean": statistics.mean(vals), "min": min(vals), "max": max(vals)}


def main(out):
    cells = {}
    for f in sorted(glob.glob(f"{out}/*/result.json")):
        name = os.path.basename(os.path.dirname(f))
        workload, config, _ = name.split("-")
        try:
            row = load(f)
        except Exception:
            continue
        kws = KEYWORDS[workload]
        answer = row.pop("answer")
        row["keywords_found"] = sum(k in answer for k in kws) / len(kws)
        gain = os.path.join(os.path.dirname(f), "gain.json")
        if os.path.exists(gain):
            try:
                t = json.load(open(gain))["total"]
                row["rma_cache_served"] = t["rma"]["cache_served_calls"]
                asked = t["rma"].get("cache_segments", 0)
                row["cache_segments"] = asked
                row["served_segments"] = t["rma"].get("served_segments", 0)
                if asked:
                    row["hit_rate"] = row["served_segments"] / asked
                row["rma_pointer_tokens"] = t["rma"]["pointer_saved_tokens_est"]
                row["rtk_saved_tokens"] = t["rtk"]["saved_tokens_est"]
                row["bash_calls"] = t["calls"] - t["read_calls"]
            except Exception:
                pass
        db = os.path.join(os.path.dirname(f), "home", "rma.db")
        if os.path.exists(db):
            con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
            cmds = [c or "" for (c,) in con.execute("SELECT final_cmd FROM ledger WHERE tool_name = 'Bash'")]
            con.close()
            row["chained_calls"] = sum(any(op in c for op in ("&&", "||", "|", ";")) for c in cmds)
            # Bash calls reading the dependency (registry path in the command): how many
            # had a cache lookup and how many were served from it.
            con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
            dep = con.execute(
                "SELECT COALESCE(SUM(cache_segments),0), COALESCE(SUM(served_segments),0), COUNT(*) "
                "FROM ledger WHERE tool_name = 'Bash' AND final_cmd LIKE '%/registry/src/%'"
            ).fetchone()
            con.close()
            if workload == "repos":
                row["dep_calls"], row["dep_lookups"], row["dep_served"] = dep[2], dep[0], dep[1]
                if dep[0]:
                    row["dep_hit_rate"] = dep[1] / dep[0]
        cells.setdefault((workload, config), []).append(row)

    summary = {}
    for (w, c), rows in sorted(cells.items()):
        keys = sorted({k for r in rows for k in r if k != "error"})
        summary[f"{w}/{c}"] = {
            "runs": len(rows),
            "errors": sum(r["error"] for r in rows),
            **{k: stats([r[k] for r in rows if k in r]) for k in keys},
        }
    json.dump(summary, open(f"{out}/summary.json", "w"), indent=2)

    def m(cell, k, fmt):
        s = cell.get(k)
        return "-" if not s else f"{fmt.format(s['mean'])} ({fmt.format(s['min'])}–{fmt.format(s['max'])})"

    # Each workload is its own row: subagents (multi), independent sessions (sessions)
    # and single are never pooled.
    lines = [
        "| workload | config | runs | cost USD | input tokens | output tokens | turns | wall s | keywords |",
        "|---|---|---|---|---|---|---|---|---|",
    ]
    for name, cell in summary.items():
        w, c = name.split("/")
        lines.append(
            f"| {w} | {c} | {cell['runs']}{' (' + str(cell['errors']) + ' err)' if cell['errors'] else ''} "
            f"| {m(cell, 'cost_usd', '{:.4f}')} | {m(cell, 'input_tokens', '{:,.0f}')} "
            f"| {m(cell, 'output_tokens', '{:,.0f}')} | {m(cell, 'turns', '{:.1f}')} "
            f"| {m(cell, 'duration_s', '{:.0f}')} | {m(cell, 'keywords_found', '{:.0%}')} |"
        )
    rma = [(n, c) for n, c in summary.items() if c.get("bash_calls")]
    if rma:
        lines += ["", "| rma run | bash calls | chained | cache lookups | served | hit rate | pointer tokens saved | RTK saved tokens (matched) |", "|---|---|---|---|---|---|---|---|"]
        for n, c in rma:
            lines.append(
                f"| {n} | {m(c, 'bash_calls', '{:.1f}')} | {m(c, 'chained_calls', '{:.1f}')} "
                f"| {m(c, 'cache_segments', '{:.1f}')} | {m(c, 'served_segments', '{:.1f}')} | {m(c, 'hit_rate', '{:.0%}')} "
                f"| {m(c, 'rma_pointer_tokens', '{:,.0f}')} | {m(c, 'rtk_saved_tokens', '{:,.0f}')} |"
            )
    dep = [(n, c) for n, c in summary.items() if c.get("dep_calls")]
    if dep:
        lines += ["", "Dependency reads (commands on the anyhow sources), repos workload only:", "",
                  "| rma run | dependency calls | cache lookups | served | hit rate |", "|---|---|---|---|---|"]
        for n, c in dep:
            lines.append(
                f"| {n} | {m(c, 'dep_calls', '{:.1f}')} | {m(c, 'dep_lookups', '{:.1f}')} "
                f"| {m(c, 'dep_served', '{:.1f}')} | {m(c, 'dep_hit_rate', '{:.0%}')} |"
            )
    open(f"{out}/summary.md", "w").write("\n".join(lines) + "\n")
    print("\n".join(lines))


if __name__ == "__main__":
    main(sys.argv[1])
