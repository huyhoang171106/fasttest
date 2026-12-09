#!/usr/bin/env python3
"""P9 bench harness (VAL-ECO-007/003/005), method per
docs/verification/BENCHMARKS.md. Emits grep-able P9ROW lines.

Measures, on 3 local repos:
  cargo=self  — scratch copy of this repo (source only, git-init'd)
                + injected failing test file (1/10/100 failures)
  pytest      — generated 100-test temp project (1/10/100 failing)
  vitest      — generated 100-test temp project (1/10/100 failing)
For each: raw bytes vs summary envelope bytes (+ cl100k_base
tokens), and at 100 failures bare-vs-wrapped wall time (N timed
runs, median+p90) and peak RSS (/usr/bin/time -v, one run).
Plus: pytest --affected fallback timing, RankHint sidecar
invocation overhead (direct + through fasttest), and the
hermetic-cache spike inputs (identical-repeat cost vs plan
overhead). Full-vs-affected for cargo/vitest is measured by
benches/selection/run-bench.sh (recorded alongside in bench.md).

Env: FASTTEST_BIN (default <repo>/.igel/target/debug/fasttest),
FASTTEST_TRIM_BIN (built tools/fasttest-trim binary; sidecar
rows skipped when absent), BENCH_N_TIMED (default 3),
BENCH_KEEP_WORK=1 to keep the temp dir.
"""
import json
import os
import pathlib
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

REPO = pathlib.Path(__file__).resolve().parents[2]
BIN = os.environ.get("FASTTEST_BIN") or str(REPO / ".igel/target/debug/fasttest")
TRIM = os.environ.get("FASTTEST_TRIM_BIN", "")
N_TIMED = int(os.environ.get("BENCH_N_TIMED", "3"))


def run_timed(cmd, cwd, env=None):
    start = time.monotonic()
    p = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, env=env)
    return time.monotonic() - start, p


def stats(vals):
    vals_sorted = sorted(vals)
    n = len(vals_sorted)
    p90 = vals_sorted[max(0, int(-(-n * 90 // 100)) - 1)]
    return statistics.median(vals), p90


def tokens(text):
    try:
        import tiktoken

        return len(tiktoken.get_encoding("cl100k_base").encode(text))
    except Exception:
        return -1


def rss_once(cmd, cwd):
    if not os.path.exists("/usr/bin/time"):
        return -1
    p = subprocess.run(
        ["/usr/bin/time", "-v", *cmd], cwd=cwd, capture_output=True, text=True
    )
    for line in p.stderr.splitlines():
        if "Maximum resident set size" in line:
            return int(line.rsplit()[-1])
    return -1


def git_init(d):
    for c in (
        ["git", "init", "-q"],
        ["git", "config", "user.email", "bench@example.invalid"],
        ["git", "config", "user.name", "bench"],
        ["git", "add", "-A"],
        ["git", "commit", "-qm", "bench fixture"],
    ):
        subprocess.run(c, cwd=d, capture_output=True, check=False)


def wrapped(repo_dir, state, runner, extra):
    wall, p = run_timed(
        [BIN, "run", "--state-dir", str(state), "--runner", runner, "--json", *extra],
        repo_dir,
    )
    env = json.loads(p.stdout) if p.stdout.strip() else {}
    return wall, p.returncode, env, p.stdout


def corpus_row(label, failures, wall, code, env, summary_text):
    data = env.get("data", {})
    raw = data.get("raw", {})
    raw_bytes = int(raw.get("stdout_bytes", 0)) + int(raw.get("stderr_bytes", 0))
    summary_bytes = len(summary_text.encode())
    tok = tokens(summary_text)
    failed = data.get("totals", {}).get("failed", -1)
    print(
        f"P9ROW repo={label} failures={failures} exit={code} wall_s={wall:.3f} "
        f"failed={failed} raw_bytes={raw_bytes} summary_bytes={summary_bytes} "
        f"summary_tokens_cl100k={tok} "
        f"ratio_raw_per_summary={raw_bytes / max(1, summary_bytes):.1f}",
        flush=True,
    )
    return raw_bytes, summary_bytes


def timed_series(label, mode, fn, n=N_TIMED):
    vals = []
    for _ in range(n):
        vals.append(fn())
    med, p90 = stats(vals)
    print(
        f"P9ROW timeseries repo={label} mode={mode} n={n} "
        f"median_s={med:.3f} p90_s={p90:.3f} raw=[{', '.join(f'{v:.3f}' for v in vals)}]",
        flush=True,
    )
    return med


# ---------------------------------------------------------------- cargo=self
def cargo_self(work):
    print("== cargo=self (scratch copy, injected p9_bench_injected.rs)", flush=True)
    d = work / "cargo-self"
    ignore = shutil.ignore_patterns(
        ".git", "target", ".igel", ".fasttest", "node_modules", "*.log"
    )
    shutil.copytree(REPO, d, ignore=ignore)
    git_init(d)
    state = work / "state-cargo"
    pad = "p9bench padding text to make the raw failure output sizable " * 3
    for failures in (1, 10, 100):
        body = "".join(
            f'#[test]\nfn p9_fail_{i}() {{ assert!(false, "p9bench failure {i} {pad}"); }}\n'
            for i in range(failures)
        )
        (d / "crates/fasttest-core/tests/p9_bench_injected.rs").write_text(body)
        wall, code, env, text = wrapped(
            d, state, "cargo", ["--", "--test", "p9_bench_injected"]
        )
        corpus_row("cargo-self", failures, wall, code, env, text)
        if failures == 100:
            timed_series(
                "cargo-self",
                "wrapped100",
                lambda: wrapped(d, state, "cargo", ["--", "--test", "p9_bench_injected"])[0],
            )
            timed_series(
                "cargo-self",
                "bare100",
                lambda: run_timed(
                    ["cargo", "test", "--test", "p9_bench_injected"], d
                )[0],
            )
            rss = rss_once(
                [BIN, "run", "--state-dir", str(state), "--runner", "cargo",
                 "--json", "--", "--test", "p9_bench_injected"],
                d,
            )
            print(f"P9ROW repo=cargo-self mode=wrapped100 peak_rss_kib={rss}", flush=True)


# ---------------------------------------------------------------- pytest
def pytest_repo(work):
    print("== pytest (generated 100-test project)", flush=True)
    d = work / "pytest-proj"
    d.mkdir(parents=True)
    (d / "pyproject.toml").write_text('[project]\nname = "p9bench"\nversion = "0.1.0"\n')
    state = work / "state-pytest"

    def gen(failures):
        lines = []
        for i in range(100):
            if i < failures:
                lines.append(
                    f'def test_p9_{i}():\n    assert False, "p9bench failure {i} ' + "padding " * 12 + '"\n'
                )
            else:
                lines.append(f"def test_p9_{i}():\n    assert {i} == {i}\n")
        (d / "test_p9.py").write_text("\n".join(lines))

    for failures in (1, 10, 100):
        gen(failures)
        wall, code, env, text = wrapped(d, state, "pytest", [])
        corpus_row("pytest", failures, wall, code, env, text)
    gen(100)
    timed_series("pytest", "wrapped100", lambda: wrapped(d, state, "pytest", [])[0])
    timed_series(
        "pytest", "bare100", lambda: run_timed(["pytest", "-q"], d)[0]
    )
    rss = rss_once(
        [BIN, "run", "--state-dir", str(state), "--runner", "pytest", "--json"], d
    )
    print(f"P9ROW repo=pytest mode=wrapped100 peak_rss_kib={rss}", flush=True)

    # --affected on pytest: no graph/native tier -> Full fallback.
    git_init(d)
    subprocess.run(
        [BIN, "run", "--state-dir", str(state), "--runner", "pytest", "--json"],
        cwd=d, capture_output=True, check=False,
    )
    timed_series(
        "pytest",
        "affected100",
        lambda: wrapped(d, state, "pytest", ["--affected"])[0],
    )
    # Hermetic-cache spike inputs: identical-repeat cost vs plan.
    timed_series(
        "pytest", "repeat_identical100", lambda: wrapped(d, state, "pytest", [])[0]
    )
    timed_series(
        "pytest",
        "plan_overhead",
        lambda: run_timed(
            [BIN, "plan", "--state-dir", str(state), "--runner", "pytest", "--json"], d
        )[0],
    )
    return d, state


# ---------------------------------------------------------------- vitest
def vitest_repo(work):
    print("== vitest (generated 100-test project)", flush=True)
    d = work / "vitest-proj"
    d.mkdir(parents=True)
    (d / "package.json").write_text(
        json.dumps({
            "name": "p9bench-vitest", "private": True, "type": "module",
            "devDependencies": {"vitest": "5.1.2"},
        })
    )
    subprocess.run(
        ["npm", "install", "--no-audit", "--no-fund"],
        cwd=d, capture_output=True, check=True,
    )
    state = work / "state-vitest"

    def gen(failures):
        lines = ['import { test, expect } from "vitest";']
        for i in range(100):
            if i < failures:
                lines.append(
                    f'test("p9_{i}", () => {{ expect({i + 1000}).toBe({i}); }});'
                )
            else:
                lines.append(f'test("p9_{i}", () => {{ expect({i}).toBe({i}); }});')
        (d / "p9.test.mjs").write_text("\n".join(lines))

    for failures in (1, 10, 100):
        gen(failures)
        wall, code, env, text = wrapped(d, state, "vitest", [])
        corpus_row("vitest", failures, wall, code, env, text)
    gen(100)
    timed_series("vitest", "wrapped100", lambda: wrapped(d, state, "vitest", [])[0])
    timed_series(
        "vitest",
        "bare100",
        lambda: run_timed(["./node_modules/.bin/vitest", "run"], d)[0],
    )
    rss = rss_once(
        [BIN, "run", "--state-dir", str(state), "--runner", "vitest", "--json"], d
    )
    print(f"P9ROW repo=vitest mode=wrapped100 peak_rss_kib={rss}", flush=True)


# ---------------------------------------------------------------- sidecar
def sidecar_rows(pyproj, pystate):
    if not TRIM or not os.path.exists(TRIM):
        print("P9ROW sidecar=skipped reason=no FASTTEST_TRIM_BIN binary", flush=True)
        return
    items = [
        {"id": f"fp{i:062d}", "text": f"failure {i} login database network timeout"}
        for i in range(100)
    ]
    req = json.dumps({"schema_version": 1, "items": items}).encode()

    def once():
        start = time.monotonic()
        p = subprocess.run([TRIM], input=req, capture_output=True, check=False)
        dt = time.monotonic() - start
        assert p.returncode == 0, p.stderr[:200]
        return dt

    vals = [once() for _ in range(3)] + [once() for _ in range(20)]
    med, p90 = stats(vals[3:])
    print(
        f"P9ROW sidecar direct100 median_s={med:.4f} p90_s={p90:.4f} n=20 "
        f"raw=[{', '.join(f'{v:.4f}' for v in vals[3:])}]",
        flush=True,
    )
    timed_series(
        "pytest",
        "wrapped100_rankhint",
        lambda: wrapped(pyproj, pystate, "pytest", ["--rank-hint", TRIM])[0],
    )


def main():
    print(f"P9ROW header bin={BIN} trim={TRIM or 'none'} n_timed={N_TIMED}", flush=True)
    for cmd in (["uname", "-srpo"], ["cargo", "--version"], ["pytest", "--version"],
                ["node", "--version"], ["go", "version"]):
        p = subprocess.run(cmd, capture_output=True, text=True)
        print(f"P9ROW version {' '.join(cmd)} = {p.stdout.strip()}", flush=True)
    p = subprocess.run(["git", "-C", str(REPO), "rev-parse", "--short", "HEAD"],
                         capture_output=True, text=True)
    print(f"P9ROW fasttest_commit={p.stdout.strip()}", flush=True)
    which = subprocess.run(["which", "otelcol"], capture_output=True, text=True)
    print(f"P9ROW otelcol_present={bool(which.stdout.strip())}", flush=True)

    work = pathlib.Path(tempfile.mkdtemp(prefix="fasttest-p9bench-"))
    print(f"P9ROW work={work}", flush=True)
    try:
        cargo_self(work)
        pyproj, pystate = pytest_repo(work)
        vitest_repo(work)
        sidecar_rows(pyproj, pystate)
    finally:
        if os.environ.get("BENCH_KEEP_WORK") == "1":
            print(f"P9ROW kept_work={work}", flush=True)
        else:
            shutil.rmtree(work, ignore_errors=True)
    print("P9ROW DONE", flush=True)


if __name__ == "__main__":
    sys.exit(main())
