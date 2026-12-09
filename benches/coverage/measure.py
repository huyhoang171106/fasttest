#!/usr/bin/env python3
"""P7 coverage-tier prototype measurement (bench-gated justify-or-defer).

Reproduces the numbers in docs/verification/bench.md (VAL-COVISO-003).
Run inside a venv that has coverage.py + pytest-cov + pytest:

    python3 -m venv /tmp/cov-venv
    /tmp/cov-venv/bin/pip install coverage pytest-cov pytest
    /tmp/cov-venv/bin/python benches/coverage/measure.py

Method (BENCHMARKS.md selection quality):
- Baseline map: clean-tree run under coverage.py with per-test contexts
  (pytest-cov --cov-context=test). Contexts extracted via the
  coverage.py API (contexts_by_lineno).
- Seeded breakages: one-line semantic mutations applied one at a time
  to copies of fixture/ (the 7 "subset" mutations plus 2 hazard cases
  whose changed line has no per-test attribution).
- Selector: tests whose baseline context covers any changed line
  (positional line diff between baseline and mutated file; insertion/
  deletion over-approximates in the safe direction). Lines covered
  only by the empty (import-time) context are unattributable: a safe
  tier must force Full there (tier_decision=full_unattributed) and
  the mutation is counted caught only under that rule.
- Ground truth: full bare pytest run of the mutated tree.
- Precision = |selected & failing| / |selected| (subset mutations).
- Breakage recall = breakages with >=1 failing test selected (or
  Full-forced) / breakages. Test recall reported per mutation too.
- Timing: bare full vs coverage-context capture, N=20 after 3 warmup
  runs discarded, median + p90 (nearest-rank).

Pre-registered ship criteria (stated before the first run): ship the
pytest tier only if breakage recall == 1.0 across all seeded
breakages AND aggregate subset precision >= 0.50 AND map-capture
overhead < 2x bare wall time. See bench.md/ADR-024 for why the
authors nevertheless deferred (per-repo dep, coverage.py internal
map format, toy-corpus recall transfer, Rust attribution cost).
"""
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

PY = os.environ.get("COVERAGE_BENCH_PY", sys.executable)
SRC = Path(__file__).resolve().parent / "fixture"

MUTATIONS = [
    ("calc_add_sign", "src/calc.py", "return a + b", "return a - b"),
    ("textutil_shout_case", "src/textutil.py", 'return s.upper() + "!"', 'return s.lower() + "!"'),
    ("geo_circle_pi", "src/geo.py", "return math.pi * r * r", "return 3 * r * r"),
    ("logic_pass_threshold", "src/logic.py", "if score >= PASS_MARK:", "if score > PASS_MARK:"),
    ("logic_borderline_threshold", "src/logic.py", "if score >= 50:", "if score >= 60:"),
    ("invoice_total_op", "src/invoice.py", "return calc.mul(price, qty)", "return calc.add(price, qty)"),
    ("calc_mul_op", "src/calc.py", "return a * b", "return a + b"),
    # Hazard cases: changed line has no per-test attribution in the
    # baseline map (import-time only). A safe tier must force Full.
    ("logic_pass_mark_constant", "src/logic.py", "PASS_MARK = 80", "PASS_MARK = 81"),
    ("geo_import_deleted", "src/geo.py", "import math\n", ""),
]


def run_pytest(cwd: Path, extra: list[str]) -> subprocess.CompletedProcess:
    return subprocess.run(
        [PY, "-m", "pytest", "-q", "--tb=no", "-rf", "-p", "no:cacheprovider", *extra],
        cwd=cwd, capture_output=True, text=True, timeout=120,
    )


def failing_ids(proc) -> set[str]:
    out = set()
    for line in proc.stdout.splitlines():
        if line.startswith("FAILED "):
            out.add(line.split()[1].split(" - ")[0])
    return out


def fresh_copy(dst: Path) -> None:
    if dst.exists():
        shutil.rmtree(dst)
    shutil.copytree(SRC, dst, ignore=shutil.ignore_patterns(
        ".coverage", "__pycache__", ".pytest_cache"))


def capture_map(tree: Path) -> dict[str, dict[int, set[str]]]:
    """{relpath: {lineno: {test_id}}} from coverage.py contexts."""
    from coverage import Coverage
    data_file = tree / ".coverage"
    data_file.unlink(missing_ok=True)
    proc = subprocess.run(
        [PY, "-m", "pytest", "-q", "--tb=no", "-p", "no:cacheprovider",
         "--cov=src", "--cov-context=test", "--cov-report="],
        cwd=tree, capture_output=True, text=True, timeout=120,
    )
    assert proc.returncode == 0, proc.stdout + proc.stderr
    cov = Coverage(data_file=str(data_file))
    cov.load()
    data = cov.get_data()
    root = str(tree)
    result: dict[str, dict[int, set[str]]] = {}
    for f in data.measured_files():
        rel = f[len(root) + 1:] if f.startswith(root) else f
        per_line = {}
        for lineno, ctxs in data.contexts_by_lineno(f).items():
            ids = {c.split("|")[0] for c in ctxs if c}
            per_line[lineno] = ids
        result[rel] = per_line
    return result


def changed_lines(base: Path, mutated: Path, rel: str) -> list[int]:
    a = (base / rel).read_text().splitlines()
    b = (mutated / rel).read_text().splitlines()
    changed = []
    for i in range(max(len(a), len(b))):
        la = a[i] if i < len(a) else None
        lb = b[i] if i < len(b) else None
        if la != lb:
            changed.append(i + 1)
    return changed


def median_p90(xs: list[float]) -> tuple[float, float]:
    s = sorted(xs)
    return statistics.median(s), s[min(len(s) - 1, int(0.9 * len(s)))]


def timed(cmd: list[str], cwd: Path, n: int, warmup: int) -> list[float]:
    for _ in range(warmup):
        subprocess.run(cmd, cwd=cwd, capture_output=True, timeout=120)
    times = []
    for _ in range(n):
        t0 = time.perf_counter()
        subprocess.run(cmd, cwd=cwd, capture_output=True, timeout=120)
        times.append(time.perf_counter() - t0)
    return times


def tool_versions() -> dict:
    import coverage
    import pytest_cov  # noqa: F401
    out = subprocess.run([PY, "-m", "pytest", "--version"],
                         capture_output=True, text=True, timeout=60)
    pytest_line = out.stdout.splitlines()[0] if out.stdout else "unknown"
    import importlib.metadata as md
    return {
        "python": sys.version.split()[0],
        "coverage.py": coverage.__version__,
        "pytest-cov": md.version("pytest-cov"),
        "pytest": pytest_line,
    }


def main() -> int:
    work_root = Path(tempfile.mkdtemp(prefix="covbench-"))
    results = {"mutations": [], "timing": {}, "versions": tool_versions()}
    try:
        work = work_root / "clean"
        fresh_copy(work)
        covmap = capture_map(work)
        all_tests = sorted({t for per in covmap.values() for ids in per.values() for t in ids})
        results["total_tests"] = len(all_tests)

        caught = 0
        for name, rel, old, new in MUTATIONS:
            mut = work_root / f"mut-{name}"
            fresh_copy(mut)
            text = (mut / rel).read_text()
            assert old in text, (name, rel)
            (mut / rel).write_text(text.replace(old, new, 1))

            truth = failing_ids(run_pytest(mut, []))
            lines = changed_lines(work, mut, rel)
            selected: set[str] = set()
            unattributed = False
            for ln in lines:
                ids = covmap.get(rel, {}).get(ln, set())
                if not ids:
                    unattributed = True
                selected |= ids
            tier_decision = "full_unattributed" if unattributed else "subset"
            effective = set(all_tests) if unattributed else selected
            hits = effective & truth
            precision = (len(hits) / len(effective)) if effective else 0.0
            breakage_caught = len(hits) > 0
            test_recall = (len(hits) / len(truth)) if truth else 1.0
            if breakage_caught:
                caught += 1
            results["mutations"].append({
                "name": name, "file": rel, "changed_lines": lines,
                "ground_truth_failing": sorted(truth),
                "selected": sorted(selected),
                "tier_decision": tier_decision,
                "precision": round(precision, 4),
                "test_recall": round(test_recall, 4),
                "breakage_caught": breakage_caught,
                "unattributed_changed_line": unattributed,
            })
            print(f"{name}: truth={sorted(truth)} selected={sorted(selected)} "
                  f"P={precision:.2f} Rtest={test_recall:.2f} caught={breakage_caught}")

        subset = [m for m in results["mutations"] if m["tier_decision"] == "subset"]
        results["breakage_recall"] = caught / len(MUTATIONS)
        results["subset_aggregate_precision"] = (
            sum(len(set(m["selected"]) & set(m["ground_truth_failing"])) for m in subset)
            / max(1, sum(len(m["selected"]) for m in subset))
        )
        results["subset_mean_precision"] = (
            statistics.mean(m["precision"] for m in subset) if subset else 0.0
        )

        bare = [PY, "-m", "pytest", "-q", "-p", "no:cacheprovider"]
        cov = bare + ["--cov=src", "--cov-context=test", "--cov-report="]
        n = 20
        b_times = timed(bare, work, n, warmup=3)
        c_times = timed(cov, work, n, warmup=3)
        b_med, b_p90 = median_p90(b_times)
        c_med, c_p90 = median_p90(c_times)
        results["timing"] = {
            "n": n, "warmup": 3,
            "bare_full_median_s": round(b_med, 4), "bare_full_p90_s": round(b_p90, 4),
            "coverage_capture_median_s": round(c_med, 4),
            "coverage_capture_p90_s": round(c_p90, 4),
            "capture_overhead_x": round(c_med / b_med, 3) if b_med else None,
        }
        print("timing:", results["timing"])
        print(f"breakage_recall={results['breakage_recall']:.3f} "
              f"subset_aggregate_precision={results['subset_aggregate_precision']:.3f}")
        print(json.dumps(results, indent=2))
        return 0
    finally:
        shutil.rmtree(work_root, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
