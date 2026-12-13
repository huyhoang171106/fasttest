#!/usr/bin/env python3
"""Summarize live A/B trials: per-arm medians/IQR, bootstrap 95% CIs, paired
Wilcoxon signed-rank (normal approx., continuity correction, two-sided).

usage: analyze.py <live.jsonl>... [--pair bare,fasttest] [--by-agent] [--by-repo]
"""
import argparse
import json
import math
import random
import statistics
import sys

TOK4 = ("input_uncached", "input_cached", "reasoning_tokens", "output_tokens")
PAIRED = ("passed", "first_loc", "turns", "wall_clock_ms", "total_tokens") + TOK4


def num(v):
    return int(v) if isinstance(v, bool) else (v or 0)


def median_iqr(xs):
    if not xs:
        return 0.0, 0.0
    if len(xs) < 2:
        return float(xs[0]), 0.0
    q = statistics.quantiles(xs, n=4, method="inclusive")
    return float(statistics.median(xs)), float(q[2] - q[0])


def bootstrap_ci(xs, stat=statistics.median, b=2000, seed=7):
    if not xs:
        return 0.0, 0.0
    rng = random.Random(seed)
    vals = sorted(stat([rng.choice(xs) for _ in xs]) for _ in range(b))
    return float(vals[int(0.025 * b)]), float(vals[int(0.975 * b) - 1])


def wilcoxon_signed_rank_p(diffs):
    d = [x for x in diffs if x != 0]
    n = len(d)
    if n == 0:
        return 1.0
    order = sorted(range(n), key=lambda i: abs(d[i]))
    ranks = [0.0] * n
    i = 0
    ties = 0.0
    while i < n:
        j = i
        while j + 1 < n and abs(d[order[j + 1]]) == abs(d[order[i]]):
            j += 1
        r = (i + j) / 2 + 1
        for k in range(i, j + 1):
            ranks[order[k]] = r
        t = j - i + 1
        ties += t**3 - t
        i = j + 1
    w = sum(r for r, x in zip(ranks, d) if x > 0)
    mean_w = n * (n + 1) / 4
    var_w = n * (n + 1) * (2 * n + 1) / 24 - ties / 48
    if var_w <= 0:
        return 1.0
    z = (abs(w - mean_w) - 0.5) / math.sqrt(var_w)
    return round(min(1.0, max(0.0, math.erfc(max(0.0, z) / math.sqrt(2.0)))), 4)


def summarize_group(rows):
    n = len(rows)
    if n == 0:
        return {}
    pass_rate = sum(1 for r in rows if r["passed"]) / n
    first_loc = sum(1 for r in rows if r.get("first_loc")) / n
    out = {"n": n, "pass_rate": round(pass_rate, 4), "first_loc": round(first_loc, 4)}
    for key, name in (("turns", "turns"), ("wall_clock_ms", "wall_ms"), ("total_tokens", "tokens")):
        xs = [num(r.get(key)) for r in rows]
        med, iqr = median_iqr(xs)
        out[f"{name}_med"], out[f"{name}_iqr"] = round(med, 1), round(iqr, 1)
        out[f"{name}_ci95"] = [round(x, 1) for x in bootstrap_ci(xs)]
    for key in TOK4:
        out[f"{key}_med"] = round(median_iqr([num(r.get(key)) for r in rows])[0], 1)
    tw = median_iqr([num(r["total_tokens"]) * num(r["wall_clock_ms"]) / 1e9 for r in rows])[0]
    # Composite (higher is better). No raw-fallback term (M4 spec).
    out["composite_score"] = round(100 * pass_rate + 20 * first_loc - 2 * out["turns_med"] - 0.5 * tw, 3)
    out["raw_fallbacks_total"] = sum(num(r.get("raw_runner_fallbacks")) for r in rows)
    out["wrapper_errors_total"] = sum(num(r.get("wrapper_errors")) for r in rows)
    out["model_verified_rate"] = round(sum(1 for r in rows if r.get("model_verified")) / n, 4)
    return out


def paired_compare(rows, arm_a, arm_b):
    a = {(r["task_id"], r["agent"], r["rep"]): r for r in rows if r["arm"] == arm_a}
    b = {(r["task_id"], r["agent"], r["rep"]): r for r in rows if r["arm"] == arm_b}
    keys = sorted(set(a) & set(b))
    if not keys:
        return {}
    out = {"n_pairs": len(keys)}
    for m in PAIRED:
        diffs = [num(b[k].get(m)) - num(a[k].get(m)) for k in keys]
        med, iqr = median_iqr(diffs)
        lo, hi = bootstrap_ci(diffs)
        lo_m, hi_m = bootstrap_ci(diffs, stat=statistics.fmean)
        out[m] = {
            "median_delta_b_minus_a": round(med, 3),
            "mean_delta": round(statistics.fmean(diffs), 3),
            "iqr_delta": round(iqr, 3),
            "ci95_median": [round(lo, 3), round(hi, 3)],
            "ci95_mean": [round(lo_m, 3), round(hi_m, 3)],
            "wilcoxon_p": wilcoxon_signed_rank_p(diffs),
        }
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("files", nargs="+")
    ap.add_argument("--pair", default="bare,fasttest")
    ap.add_argument("--by-agent", action="store_true")
    ap.add_argument("--by-repo", action="store_true")
    a = ap.parse_args()
    rows = []
    for f in a.files:
        rows += [json.loads(l) for l in open(f) if l.strip()]
    arm_a, arm_b = a.pair.split(",")
    rep = {"overall": {arm: summarize_group([r for r in rows if r["arm"] == arm])
                       for arm in sorted({r["arm"] for r in rows})},
           "paired": paired_compare(rows, arm_a, arm_b)}
    for flag, key in ((a.by_agent, "agent"), (a.by_repo, "repo")):
        if not flag:
            continue
        rep[f"by_{key}"] = {}
        for g in sorted({r.get(key, r["task_id"]) for r in rows}):
            sub = [r for r in rows if r.get(key, r["task_id"]) == g]
            rep[f"by_{key}"][g] = {
                "arms": {arm: summarize_group([r for r in sub if r["arm"] == arm]) for arm in sorted({r["arm"] for r in sub})},
                "paired": paired_compare(sub, arm_a, arm_b),
            }
    json.dump(rep, sys.stdout, indent=1)
    print()


if __name__ == "__main__":
    # self-check: identical arms -> p=1; consistent shift -> small p
    assert wilcoxon_signed_rank_p([0, 0, 0]) == 1.0
    assert wilcoxon_signed_rank_p([-5] * 12) < 0.01
    main()
