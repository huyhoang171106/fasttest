#!/usr/bin/env python3
"""Reproducible interleaved A/B benchmark harness (/benchmark-checklist).

Compares historical Rust release binary (A) vs Blood release binary (B)
using alternating A, B, A, B runs, verifying exit codes and semantic
outputs on every run, reporting median, min..max range, p90, RSS,
stripped/unstripped binary size, and error counts.
"""
import argparse
import json
import os
import pathlib
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

REPO = pathlib.Path(__file__).resolve().parents[1]


def run_once(cmd, cwd):
    t0 = time.perf_counter()
    p = subprocess.run(cmd, cwd=cwd, capture_output=True)
    dt_ms = (time.perf_counter() - t0) * 1000.0
    return dt_ms, p.returncode, p.stdout, p.stderr


def rss_kib(cmd, cwd):
    p = subprocess.run(["/usr/bin/time", "-v", *cmd], cwd=cwd, capture_output=True, text=True)
    for line in p.stderr.splitlines():
        if "Maximum resident set size" in line:
            return int(line.rsplit()[-1])
    return -1


def interleave(name, cmd_a, cmd_b, cwd, n=11, warmup=2, expected_rc=0, verify_fn=None):
    for _ in range(warmup):
        subprocess.run(cmd_a, cwd=cwd, capture_output=True)
        subprocess.run(cmd_b, cwd=cwd, capture_output=True)
    times_a, times_b = [], []
    err_a, err_b = 0, 0
    for i in range(n):
        order = [("a", cmd_a), ("b", cmd_b)] if i % 2 == 0 else [("b", cmd_b), ("a", cmd_a)]
        for side, cmd in order:
            dt, rc, out, err = run_once(cmd, cwd)
            bad = (rc != expected_rc)
            if not bad and verify_fn is not None:
                try:
                    bad = not verify_fn(out, rc)
                except Exception:
                    bad = True
            if side == "a":
                times_a.append(dt)
                if bad:
                    err_a += 1
            else:
                times_b.append(dt)
                if bad:
                    err_b += 1

    def summarize(vals, errs):
        s = sorted(vals)
        return {
            "n": len(vals),
            "median_ms": round(statistics.median(vals), 3),
            "min_ms": round(min(vals), 3),
            "max_ms": round(max(vals), 3),
            "p90_ms": round(s[max(0, int(-(-len(s) * 90 // 100)) - 1)], 3),
            "errors": errs,
        }

    sa = summarize(times_a, err_a)
    sb = summarize(times_b, err_b)
    ratio = round(sa["median_ms"] / max(0.001, sb["median_ms"]), 3)
    return {"metric": name, "rust": sa, "blood": sb, "speedup_x": ratio}


def stripped_size(bin_path, work):
    dst = work / (pathlib.Path(bin_path).name + ".stripped")
    shutil.copy2(bin_path, dst)
    subprocess.run(["strip", str(dst)], check=False, capture_output=True)
    return os.path.getsize(dst)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rust-bin", default="/tmp/ft-baseline/fasttest-rust-release")
    ap.add_argument("--blood-bin", default=str(REPO / ".blood/release/fasttest"))
    ap.add_argument("--n", type=int, default=11)
    ap.add_argument("--out", default="")
    args = ap.parse_args()

    work = pathlib.Path(tempfile.mkdtemp(prefix="ft-bench-ab-"))
    try:
        uptime = subprocess.check_output(["uptime"], text=True).strip()
        nproc = subprocess.check_output(["nproc"], text=True).strip()
        report = {
            "uptime": uptime,
            "nproc": int(nproc),
            "rust_bin": args.rust_bin,
            "blood_bin": args.blood_bin,
            "binary_size_bytes": {
                "rust_unstripped": os.path.getsize(args.rust_bin),
                "blood_unstripped": os.path.getsize(args.blood_bin),
                "rust_stripped": stripped_size(args.rust_bin, work),
                "blood_stripped": stripped_size(args.blood_bin, work),
            },
            "benchmarks": [],
        }

        # 1. CLI --help startup
        report["benchmarks"].append(interleave(
            "cli_help",
            [args.rust_bin, "--help"],
            [args.blood_bin, "--help"],
            REPO, n=max(args.n, 15), warmup=3, expected_rc=0,
            verify_fn=lambda out, rc: b"usage: fasttest" in out,
        ))

        # 2. Warm cache hit on passing pytest project
        py_ok = work / "py_ok"
        py_ok.mkdir()
        (py_ok / "pyproject.toml").write_text('[project]\nname="ok"\nversion="0.1.0"\n')
        (py_ok / "test_ok.py").write_text("def test_pass():\n    assert 1 == 1\n")
        for c in (["git", "init", "-q"], ["git", "config", "user.email", "b@x"], ["git", "config", "user.name", "b"], ["git", "add", "-A"], ["git", "commit", "-qm", "init"]):
            subprocess.run(c, cwd=py_ok, capture_output=True)
        st_a = work / "st_ok_a"
        st_b = work / "st_ok_b"
        subprocess.run([args.rust_bin, "run", "--state-dir", str(st_a), "--runner", "pytest", "--json"], cwd=py_ok, capture_output=True)
        subprocess.run([args.blood_bin, "run", "--state-dir", str(st_b), "--runner", "pytest", "--json"], cwd=py_ok, capture_output=True)
        report["benchmarks"].append(interleave(
            "warm_cache_hit",
            [args.rust_bin, "run", "--state-dir", str(st_a), "--runner", "pytest", "--json"],
            [args.blood_bin, "run", "--state-dir", str(st_b), "--runner", "pytest", "--json"],
            py_ok, n=max(args.n, 15), warmup=3, expected_rc=0,
            verify_fn=lambda out, rc: json.loads(out)["status"]["verdict"] == "passed",
        ))
        report["warm_cache_rss_kib"] = {
            "rust": rss_kib([args.rust_bin, "run", "--state-dir", str(st_a), "--runner", "pytest", "--json"], py_ok),
            "blood": rss_kib([args.blood_bin, "run", "--state-dir", str(st_b), "--runner", "pytest", "--json"], py_ok),
        }

        # 3. 100-failure pytest corpus
        py100 = work / "py100"
        py100.mkdir()
        (py100 / "pyproject.toml").write_text('[project]\nname="p100"\nversion="0.1.0"\n')
        (py100 / "test_fail100.py").write_text("\n".join(
            f'def test_fail_{i}():\n    assert {i} == {i + 1}, "mismatch {i} " + "x" * 60\n'
            for i in range(100)
        ))
        for c in (["git", "init", "-q"], ["git", "config", "user.email", "b@x"], ["git", "config", "user.name", "b"], ["git", "add", "-A"], ["git", "commit", "-qm", "init"]):
            subprocess.run(c, cwd=py100, capture_output=True)
        st100_a = work / "st100_a"
        st100_b = work / "st100_b"
        subprocess.run([args.rust_bin, "run", "--state-dir", str(st100_a), "--runner", "pytest", "--json"], cwd=py100, capture_output=True)
        subprocess.run([args.blood_bin, "run", "--state-dir", str(st100_b), "--runner", "pytest", "--json"], cwd=py100, capture_output=True)

        report["benchmarks"].append(interleave(
            "py100_wrapped",
            [args.rust_bin, "run", "--state-dir", str(st100_a), "--runner", "pytest", "--json"],
            [args.blood_bin, "run", "--state-dir", str(st100_b), "--runner", "pytest", "--json"],
            py100, n=7, warmup=2, expected_rc=1,
            verify_fn=lambda out, rc: json.loads(out)["data"]["totals"]["failed"] == 100,
        ))
        report["py100_rss_kib"] = {
            "rust": rss_kib([args.rust_bin, "run", "--state-dir", str(st100_a), "--runner", "pytest", "--json"], py100),
            "blood": rss_kib([args.blood_bin, "run", "--state-dir", str(st100_b), "--runner", "pytest", "--json"], py100),
        }
        report["benchmarks"].append(interleave(
            "py100_failures_read",
            [args.rust_bin, "failures", "--state-dir", str(st100_a), "--json"],
            [args.blood_bin, "failures", "--state-dir", str(st100_b), "--json"],
            py100, n=args.n, warmup=2, expected_rc=0,
            verify_fn=lambda out, rc: json.loads(out)["data"]["groups_total"] == 100,
        ))
        report["benchmarks"].append(interleave(
            "py100_plan",
            [args.rust_bin, "plan", "--state-dir", str(st100_a), "--runner", "pytest", "--json"],
            [args.blood_bin, "plan", "--state-dir", str(st100_b), "--runner", "pytest", "--json"],
            py100, n=args.n, warmup=2, expected_rc=0,
            verify_fn=lambda out, rc: json.loads(out)["command"] == "plan",
        ))
        report["benchmarks"].append(interleave(
            "cargo_ws_plan",
            [args.rust_bin, "plan", "--state-dir", str(work / "st_cws_a"), "--runner", "cargo", "--json"],
            [args.blood_bin, "plan", "--state-dir", str(work / "st_cws_b"), "--runner", "cargo", "--json"],
            REPO / "benches/selection/fixtures/cargo-ws", n=7, warmup=2, expected_rc=0,
            verify_fn=lambda out, rc: json.loads(out)["command"] == "plan",
        ))

        text = json.dumps(report, indent=2)
        if args.out:
            pathlib.Path(args.out).write_text(text)
        print(text)
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
