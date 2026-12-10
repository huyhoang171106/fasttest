#!/usr/bin/env python3
"""Statistical analysis for fasttest wall-clock benchmarks.

Uses scipy 1.11.4:
- Paired Wilcoxon signed-rank test on log(t_arm / t_bare)
- Hodges-Lehmann median ratio (exp of HL median of log ratios)
- 95% bootstrap confidence interval for the median ratio
"""
import argparse
import json
import math
import random
import statistics
import sys
from collections import defaultdict
from scipy import stats


def hodges_lehmann_log(log_ratios):
    """Exact Hodges-Lehmann estimator for 1-sample: median of pairwise averages (i <= j)."""
    n = len(log_ratios)
    if n == 0:
        return 0.0
    walsh = []
    for i in range(n):
        for j in range(i, n):
            walsh.append(0.5 * (log_ratios[i] + log_ratios[j]))
    return statistics.median(walsh)


def bootstrap_hl_ci(log_ratios, n_boot=2000, seed=42):
    rng = random.Random(seed)
    n = len(log_ratios)
    if n == 0:
        return (1.0, 1.0)
    if n == 1:
        v = math.exp(log_ratios[0])
        return (v, v)
    boots = []
    for _ in range(n_boot):
        sample = [log_ratios[rng.randrange(n)] for _ in range(n)]
        boots.append(math.exp(hodges_lehmann_log(sample)))
    boots.sort()
    lo = boots[int(0.025 * n_boot)]
    hi = boots[min(n_boot - 1, int(0.975 * n_boot))]
    return (lo, hi)


def analyze_pair(bare_times, arm_times, alternative="less"):
    """Compare arm vs bare (paired).

    alternative='less' tests H1: log(t_arm / t_bare) < 0 (i.e. arm is faster than bare).
    Returns dict with median_ratio (arm/bare), speedup (bare/arm), ci_95, p_value, n.
    """
    assert len(bare_times) == len(arm_times), "paired arrays must have same length"
    n = len(bare_times)
    log_ratios = [math.log(max(a, 1e-9) / max(b, 1e-9)) for a, b in zip(arm_times, bare_times)]
    hl_log = hodges_lehmann_log(log_ratios)
    ratio = math.exp(hl_log)
    speedup = 1.0 / ratio if ratio > 0 else float("inf")
    ci_lo, ci_hi = bootstrap_hl_ci(log_ratios)
    speedup_ci = (1.0 / ci_hi if ci_hi > 0 else float("inf"), 1.0 / ci_lo if ci_lo > 0 else float("inf"))

    # Wilcoxon signed-rank on log_ratios
    nonzero = [x for x in log_ratios if abs(x) > 1e-12]
    if len(nonzero) >= 1:
        res = stats.wilcoxon(log_ratios, alternative=alternative, zero_method="wilcox")
        p_val = float(res.pvalue)
    else:
        p_val = 1.0

    return {
        "n": n,
        "bare_median_ms": statistics.median(bare_times) * 1000.0,
        "arm_median_ms": statistics.median(arm_times) * 1000.0,
        "hl_ratio": ratio,
        "speedup": speedup,
        "speedup_ci95": [speedup_ci[0], speedup_ci[1]],
        "p_value": p_val,
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("jsonl", help="Raw JSONL from wall.py")
    ap.add_argument("--baseline", default="bare", help="Baseline arm name (default: bare)")
    ap.add_argument("--json", action="store_true", help="Output JSON")
    args = ap.parse_args()

    grouped = defaultdict(lambda: defaultdict(list))
    with open(args.jsonl) as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            row = json.loads(line)
            if row.get("warmup"):
                continue
            key = (row["repo"], row["scenario"])
            grouped[key][row["arm"]].append(row["wall_s"])

    results = []
    for (repo, scenario), arms in sorted(grouped.items()):
        if args.baseline not in arms:
            continue
        bare = arms[args.baseline]
        for arm, times in sorted(arms.items()):
            if arm == args.baseline:
                continue
            n = min(len(bare), len(times))
            res = analyze_pair(bare[:n], times[:n])
            res["repo"] = repo
            res["scenario"] = scenario
            res["arm"] = arm
            res["baseline"] = args.baseline
            results.append(res)

    if args.json:
        print(json.dumps(results, indent=2))
    else:
        for r in results:
            ci_lo, ci_hi = r["speedup_ci95"]
            print(
                f"{r['repo']:18s} {r['scenario']:16s} {r['arm']:14s} "
                f"bare={r['bare_median_ms']:7.1f}ms arm={r['arm_median_ms']:7.1f}ms "
                f"speedup={r['speedup']:5.2f}x [{ci_lo:.2f}x, {ci_hi:.2f}x] p={r['p_value']:.2e} (N={r['n']})"
            )


if __name__ == "__main__":
    main()
