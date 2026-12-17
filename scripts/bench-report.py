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
    "pipes": ["cachekey", "serde"],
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


def transcripts(result_files):
    """Session transcripts (main + subagents) of the claude -p runs behind a result."""
    home = os.path.expanduser(os.environ.get("CLAUDE_CONFIG_DIR", "~/.claude"))
    out = []
    for f in result_files:
        try:
            sid = json.load(open(f)).get("session_id")
        except Exception:
            continue
        if not sid:
            continue
        out += glob.glob(f"{home}/projects/*/{sid}.jsonl")
        out += glob.glob(f"{home}/projects/*/{sid}/subagents/*.jsonl")
    return out


# List prices, $/MTok (Anthropic first-party, 2026-11). Cache writes: 1.25x input (5 min),
# 2x input (1 h). Used to price each request by the model that actually served it: when
# the rma proxy routes a subagent to another model, Claude Code still prices it at the
# model it asked for, so its total_cost_usd is wrong for routed runs.
PRICES = {
    "opus": {"inp": 4.0, "out": 20.0, "cr": 0.20},
    "sonnet": {"inp": 2.0, "out": 10.0, "cr": 0.10},
    "haiku": {"inp": 0.10, "out": 0.50, "cr": 0.01},
}


def request_cost(model, u):
    fam = next((k for k in PRICES if k in (model or "")), None)
    if fam is None:
        return None
    p = PRICES[fam]
    cc = u.get("cache_creation") or {}
    w5, w1 = cc.get("ephemeral_5m_input_tokens"), cc.get("ephemeral_1h_input_tokens")
    if w5 is None and w1 is None:
        w5, w1 = u.get("cache_creation_input_tokens") or 0, 0
    return ((u.get("input_tokens") or 0) * p["inp"] + (w5 or 0) * p["inp"] * 1.25
            + (w1 or 0) * p["inp"] * 2 + (u.get("cache_read_input_tokens") or 0) * p["cr"]
            + (u.get("output_tokens") or 0) * p["out"]) / 1e6


def context_metrics(paths):
    """Per model request: context size = input + cache write + cache read tokens.
    Tool results: bytes of tool output that entered the context."""
    sizes, tool_bytes, main_peak, out_tokens = [], 0, 0, 0
    real_cost, priced = 0.0, True
    for p in paths:
        seen = set()
        for line in open(p, errors="replace"):
            try:
                e = json.loads(line)
            except Exception:
                continue
            msg = e.get("message") or {}
            if e.get("type") == "assistant" and isinstance(msg.get("usage"), dict):
                mid = msg.get("id")
                if mid in seen:
                    continue
                seen.add(mid)
                u = msg["usage"]
                ctx = sum(u.get(k) or 0 for k in ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"))
                sizes.append(ctx)
                out_tokens += u.get("output_tokens") or 0
                c = request_cost(msg.get("model"), u)
                if c is None:
                    priced = False
                else:
                    real_cost += c
                if "/subagents/" not in p:
                    main_peak = max(main_peak, ctx)
            elif e.get("type") == "user" and isinstance(msg.get("content"), list):
                for b in msg["content"]:
                    if isinstance(b, dict) and b.get("type") == "tool_result":
                        c = b.get("content")
                        if isinstance(c, str):
                            tool_bytes += len(c)
                        elif isinstance(c, list):
                            tool_bytes += sum(len(x.get("text") or "") for x in c if isinstance(x, dict))
    if not sizes:
        return {}
    return {
        "requests": len(sizes),
        "peak_context": max(sizes),
        "main_peak_context": main_peak,
        "mean_context": sum(sizes) / len(sizes),
        "tool_result_bytes": tool_bytes,
        # Every request of every agent (main + subagents): context read + output.
        "all_agent_tokens": sum(sizes) + out_tokens,
        # Priced per serving model (None if a model wasn't in PRICES).
        "real_cost_usd": real_cost if priced else None,
        "agents": len(paths),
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
        d = os.path.dirname(f)
        runs = sorted(glob.glob(f"{d}/session-*.json")) or [f]
        row.update(context_metrics(transcripts(runs)))
        # Report the cost of the models that actually served the requests.
        real = row.pop("real_cost_usd", None)
        if real is not None:
            row["claude_code_cost_usd"] = row["cost_usd"]
            row["cost_usd"] = real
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
    lines += ranking(summary)
    open(f"{out}/summary.md", "w").write("\n".join(lines) + "\n")
    print("\n".join(lines))


# (metric, label, lower is better)
RANKED = [
    ("cost_usd", "cost", True),
    ("all_agent_tokens", "tokens, all agents", True),
    ("input_tokens", "input tokens (main)", True),
    ("output_tokens", "output tokens", True),
    ("peak_context", "peak context", True),
    ("mean_context", "mean context", True),
    ("tool_result_bytes", "tool output in context", True),
    ("keywords_found", "answer keywords", False),
]


def pct(a, b):
    return "-" if not b else f"{(a - b) / b:+.1%}"


def ranking(summary):
    """Savings vs `none` and vs `rtk`, then a rank per workload and an overall rank
    (mean of per-metric ranks; ties share the better rank)."""
    lines = []
    by_w = {}
    for name, cell in summary.items():
        w, c = name.split("/")
        by_w.setdefault(w, {})[c] = cell
    overall = {}
    for w, cells in by_w.items():
        mean = lambda c, k: (cells[c].get(k) or {}).get("mean")
        lines += ["", f"### {w}: change vs `none` (and vs `rtk`), means", "",
                  "| config | " + " | ".join(l for _, l, _ in RANKED) + " |",
                  "|---|" + "---|" * len(RANKED)]
        for c in cells:
            row = [c]
            for k, _, _ in RANKED:
                v = mean(c, k)
                if v is None:
                    row.append("-")
                    continue
                vs_none = pct(v, mean("none", k)) if "none" in cells else "-"
                vs_rtk = pct(v, mean("rtk", k)) if "rtk" in cells else "-"
                row.append(f"{vs_none} ({vs_rtk})" if c not in ("none",) else "baseline")
            lines.append("| " + " | ".join(row) + " |")
        ranks = {c: [] for c in cells}
        for k, _, lower in RANKED:
            vals = {c: mean(c, k) for c in cells if mean(c, k) is not None}
            order = sorted(vals.values(), reverse=not lower)
            for c, v in vals.items():
                ranks[c].append(order.index(v) + 1)
        lines += ["", f"### {w}: rank (1 = best; mean rank over the metrics above)", "",
                  "| rank | config | mean rank | " + " | ".join(l for _, l, _ in RANKED) + " |",
                  "|---|---|---|" + "---|" * len(RANKED)]
        scored = sorted(((sum(r) / len(r), c) for c, r in ranks.items() if r))
        for i, (score, c) in enumerate(scored, 1):
            overall.setdefault(c, []).append(score)
            lines.append(f"| {i} | {c} | {score:.2f} | " + " | ".join(str(x) for x in ranks[c]) + " |")
    if overall:
        lines += ["", "### Overall rank (mean of the per-workload mean ranks)", "",
                  "| rank | config | score | workloads |", "|---|---|---|---|"]
        for i, (score, c) in enumerate(sorted((sum(v) / len(v), c) for c, v in overall.items()), 1):
            lines.append(f"| {i} | {c} | {score:.2f} | {len(overall[c])} |")
    return lines


if __name__ == "__main__":
    main(sys.argv[1])
