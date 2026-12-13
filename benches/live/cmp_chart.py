"""Render the multi-arm live comparison as an SVG card.

usage: python3 cmp_chart.py <cmp_live.jsonl> <out.svg>

One panel per task: median total tokens per arm (lower is better), with
the ratio to bare and the pass count. Trials with an API error are left out.
"""
import collections
import json
import math
import statistics
import sys

ARMS = ["bare", "fasttest", "rtk", "headroom", "caveman", "ponytail"]
COLOR = {"fasttest": "#58a6ff"}
GREY = "#6e7681"
TASKS = [("mb_hugo", "hugo (Go, 3 bugs)"), ("mb_immer", "immer (TypeScript, 3 bugs)")]


def load(path):
    by = collections.defaultdict(list)
    for line in open(path):
        r = json.loads(line)
        if not r.get("api_error"):
            by[(r["task_id"], r["arm"])].append(r)
    return by


def esc(s):
    return s.replace("&", "&amp;").replace("<", "&lt;")


def sign_p(k, n):
    """Two-sided sign test p-value for k wins out of n pairs."""
    tail = sum(math.comb(n, i) for i in range(max(k, n - k), n + 1)) / 2**n
    return min(1.0, 2 * tail)


def footer(by, y):
    """Paired wins vs bare per arm over (task, rep) pairs; returns (svg, next y)."""
    parts = []
    for arm in [a for a in ARMS if a != "bare"]:
        k = n = 0
        for task, _ in TASKS:
            bare = {r["rep"]: r["total_tokens"] for r in by.get((task, "bare"), [])}
            for r in by.get((task, arm), []):
                if r["rep"] in bare:
                    n += 1
                    k += r["total_tokens"] < bare[r["rep"]]
        if n:
            parts.append((arm, k, n, sign_p(k, n)))
    parts.sort(key=lambda t: -t[1])
    fmt = lambda a, k, n, p: f"{a} {k}/{n}" + (f" (p = {p:.3f})" if p < 0.05 and 2 * k > n else "")
    lines = [
        "Pairs with fewer tokens than bare: " + ", ".join(fmt(*t) for t in parts[:3]) + ",",
        ", ".join(fmt(*t) for t in parts[3:]) + ". Sign test, two-sided. Trials with an API error are left out.",
    ]
    out = "".join(
        f"<text x='28' y='{y + 20 * i}' fill='#8b949e' font-size='12'>{esc(t)}</text>" for i, t in enumerate(lines)
    )
    return out, y + 20 * (len(lines) - 1) + 8


def render(by):
    W, row, bar_x, bar_w = 820, 30, 150, 430
    panels = []
    y = 104
    for task, title in TASKS:
        stats = []
        for arm in ARMS:
            rs = by.get((task, arm), [])
            if rs:
                med = statistics.median(r["total_tokens"] for r in rs)
                stats.append((arm, med, sum(bool(r["passed"]) for r in rs), len(rs)))
        if not stats:
            continue
        bare = next((m for a, m, _, _ in stats if a == "bare"), None)
        top = max(m for _, m, _, _ in stats)
        stats.sort(key=lambda s: s[1])
        out = [f"<text x='28' y='{y}' fill='#e6edf3' font-size='15' font-weight='700'>{esc(title)}</text>"]
        y += 14
        for arm, med, ok, n in stats:
            w = max(4, round(bar_w * med / top))
            fill = COLOR.get(arm, GREY)
            bold = " font-weight='700'" if arm == "fasttest" else ""
            label = "#a5d6ff" if arm == "fasttest" else "#c9d1d9"
            ratio = f"  ·  {bare / med:.2f}× vs bare" if bare and arm != "bare" else ""
            out.append(f"<text x='28' y='{y + 15}' fill='{label}' font-size='13'{bold}>{arm}</text>")
            out.append(f"<rect x='{bar_x}' y='{y + 2}' width='{w}' height='18' rx='4' fill='{fill}'/>")
            out.append(
                f"<text x='{bar_x + w + 8}' y='{y + 15}' fill='{label}' font-size='12'{bold}>"
                f"{med / 1000:.0f}k{ratio}  ·  {ok}/{n} pass</text>"
            )
            y += row
        y += 22
        panels.append("".join(out))
    foot, y = footer(by, y + 4)
    H = y + 10
    n = max((len(v) for v in by.values()), default=0)
    head = (
        f"<svg xmlns='http://www.w3.org/2000/svg' width='{W}' height='{H}' viewBox='0 0 {W} {H}' "
        "font-family='ui-sans-serif,Segoe UI,Helvetica,Arial,sans-serif'>"
        f"<rect width='{W}' height='{H}' rx='14' fill='#0d1117'/>"
        "<text x='28' y='40' fill='#e6edf3' font-size='20' font-weight='700'>"
        "Total agent tokens to fix 3 bugs: fasttest vs bare and other tools</text>"
        f"<text x='28' y='64' fill='#8b949e' font-size='13'>Median tokens per trial, lower is better. "
        f"Clean pi agent, sandboxed, up to {n} trials per tool and task.</text>"
    )
    return head + "".join(panels) + foot + "</svg>"


if __name__ == "__main__":
    open(sys.argv[2], "w").write(render(load(sys.argv[1])))
