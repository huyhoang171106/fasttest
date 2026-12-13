#!/usr/bin/env python3
"""Warm cache-hit latency vs process-spawn floor (Stage 0.4 proof).

For each synthetic repo: 2 priming runs, N timed warm_nochange runs with
default flags (cache on by default, ADR-034), one FASTTEST_PROFILE trace. Floor = median of
`fasttest --version` (same binary: exec + dynamic link + exit, no work).
usage: warm_floor.py <fasttest-bin> [corpus_dir] [N]
"""
import json, os, pathlib, shutil, statistics, subprocess, sys, tempfile, time


def med_ms(cmd, cwd=None, n=15, env=None):
    xs = []
    for _ in range(n):
        s = time.perf_counter()
        subprocess.run(cmd, cwd=cwd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        xs.append((time.perf_counter() - s) * 1000)
    return round(statistics.median(xs), 2)


def main():
    b = sys.argv[1]
    corpus = pathlib.Path(sys.argv[2] if len(sys.argv) > 2 else "/tmp/perf-corpus/synthetic")
    n = int(sys.argv[3]) if len(sys.argv) > 3 else 15
    env = {k: v for k, v in os.environ.items() if k != "FASTTEST_CACHE"}
    floor = med_ms([b, "--version"], n=n)
    print(json.dumps({"floor_version_ms": floor, "spawn_true_ms": med_ms(["/bin/true"], n=n)}))
    for scale in "SML":
        for eco in ("cargo", "go", "pytest", "vitest"):
            name = f"{eco}-{scale}"
            with tempfile.TemporaryDirectory(prefix="ftw-", dir="/tmp") as tmp:
                repo = pathlib.Path(tmp) / "repo"
                shutil.copytree(corpus / name, repo, symlinks=True)
                cmd = [b, "run", "--state-dir", f"{tmp}/st", "--runner", eco, "--json"]
                rc = [subprocess.run(cmd, cwd=repo, env=env, stdout=subprocess.DEVNULL,
                                     stderr=subprocess.DEVNULL).returncode for _ in range(2)]
                warm = med_ms(cmd, cwd=repo, n=n, env=env)
                prof = f"{tmp}/p.json"
                subprocess.run(cmd, cwd=repo, env={**env, "FASTTEST_PROFILE": prof},
                               stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                d = json.load(open(prof))
                ev = d["traceEvents"] if isinstance(d, dict) else d
                spans = {e["name"]: e.get("dur", 0) for e in ev}
                print(json.dumps({"repo": name, "prime_rc": rc, "warm_med_ms": warm,
                                  "over_floor_ms": round(warm - floor, 2), "spans_us": spans}), flush=True)


if __name__ == "__main__":
    main()
