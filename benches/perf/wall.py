#!/usr/bin/env python3
"""Wall-clock benchmark harness for fasttest (Phase 0 & Phase 4).

Runs N>=15 interleaved iterations (plus 1 warmup) across arms:
- bare: native runner (cargo test, pytest, go test -count=1, vitest run)
- bare_nextest: cargo nextest run (for cargo repos)
- fasttest_7a96262: baseline fasttest binary (if provided via --bin-7a96262)
- fasttest_head: current fasttest release binary

Scenarios:
- warm_nochange: repeated run with no file changes
- edit_leaf: touch/comment a leaf file (1 unit affected)
- edit_core: touch/comment a core file (all units affected)
- change_lockfile: touch/comment lockfile or manifest
- commit_replay: replay N_COMMITS recent commits (default 30) on a repo

Outputs raw JSONL to --out.
"""
import argparse
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import time


def run_once(cmd, cwd, env=None):
    s = time.perf_counter()
    p = subprocess.run(cmd, cwd=cwd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    return time.perf_counter() - s, p.returncode


def bare_cmd(eco, repo_dir):
    if eco == "cargo":
        return ["cargo", "test", "--workspace"]
    if eco == "pytest":
        # `python -m pytest` puts the repo root on sys.path, as fasttest does;
        # bare `pytest` fails collection on these fixtures (exit 2).
        return ["python3", "-m", "pytest", "-q"]
    if eco == "go":
        return ["go", "test", "-count=1", "./..."]
    if eco == "vitest":
        return [str(repo_dir / "node_modules/.bin/vitest"), "run"]
    raise ValueError(f"unknown eco: {eco}")


def runner_name(eco):
    return eco


def touch_leaf(eco, repo_dir, idx):
    if eco == "cargo":
        p = repo_dir / "leaf_0" / "src" / "lib.rs"
    elif eco == "pytest":
        p = repo_dir / "src" / "mod_0.py"
    elif eco == "go":
        p = repo_dir / "pkg0" / "pkg0.go"
    elif eco == "vitest":
        p = repo_dir / "src" / "mod_0.mjs"
    else:
        return
    if p.exists():
        txt = p.read_text()
        marker = "\n// bench_touch\n" if eco != "pytest" else "\n# bench_touch\n"
        base = txt.split(marker)[0]
        p.write_text(base + marker + (f"// {idx}\n" if eco != "pytest" else f"# {idx}\n"))


def touch_core(eco, repo_dir, idx):
    if eco == "cargo":
        p = repo_dir / "core_lib" / "src" / "lib.rs"
    elif eco == "pytest":
        p = repo_dir / "src" / "core.py"
    elif eco == "go":
        p = repo_dir / "core" / "core.go"
    elif eco == "vitest":
        p = repo_dir / "src" / "core.mjs"
    else:
        return
    if p.exists():
        txt = p.read_text()
        marker = "\n// bench_core\n" if eco != "pytest" else "\n# bench_core\n"
        base = txt.split(marker)[0]
        p.write_text(base + marker + (f"// {idx}\n" if eco != "pytest" else f"# {idx}\n"))


def bench_repo(repo_name, eco, repo_dir, arms, n_iters, out_f, scenarios, isolate=False):
    with tempfile.TemporaryDirectory(prefix=f"ft-wall-{repo_name}-") as tmp:
        tmp_path = pathlib.Path(tmp)
        # --isolate-arms: one copy per arm, so no arm reuses build
        # output (e.g. cargo target/) another arm just produced.
        names = list(arms) if isolate else ["repo"]
        work_dirs = {n: tmp_path / f"repo-{n}" for n in names}
        for d in work_dirs.values():
            shutil.copytree(repo_dir, d, symlinks=True)
        dir_of = lambda arm: work_dirs[arm if isolate else "repo"]

        state_dirs = {
            arm: str(tmp_path / f"state-{arm}")
            for arm in arms
            if arm.startswith("fasttest")
        }

        for scenario in scenarios:
            for i in range(n_iters + 1):
                is_warmup = (i == 0)
                for work_dir in work_dirs.values():
                    if scenario == "edit_leaf":
                        touch_leaf(eco, work_dir, i)
                    elif scenario == "edit_core":
                        touch_core(eco, work_dir, i)

                order = list(arms.items())
                if isolate:
                    # Rotate so no arm always runs right after another
                    # arm's heavy build (writeback stalls on a busy disk).
                    k = i % len(order)
                    order = order[k:] + order[:k]
                for arm, arm_bin in order:
                    work_dir = dir_of(arm)
                    if arm == "bare":
                        cmd = bare_cmd(eco, work_dir)
                    elif arm == "bare_nextest":
                        if eco != "cargo":
                            continue
                        cmd = ["cargo", "nextest", "run", "--workspace"]
                    else:
                        cmd = [
                            arm_bin,
                            "run",
                            "--state-dir",
                            state_dirs[arm],
                            "--runner",
                            runner_name(eco),
                            "--json",
                        ]
                    wall_s, rc = run_once(cmd, work_dir)
                    row = {
                        "repo": repo_name,
                        "eco": eco,
                        "scenario": scenario,
                        "arm": arm,
                        "iter": i,
                        "warmup": is_warmup,
                        "wall_s": round(wall_s, 6),
                        "exit": rc,
                    }
                    out_f.write(json.dumps(row) + "\n")
                    out_f.flush()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--corpus", default="/tmp/perf-corpus/synthetic")
    ap.add_argument("--bin-head", default="/home/hoang/fasttest/.igel/target/release/fasttest")
    ap.add_argument("--bin-7a96262", default="", help="Optional baseline binary")
    ap.add_argument("--n", type=int, default=15)
    ap.add_argument("--scales", nargs="+", default=["S", "M"])
    ap.add_argument("--ecos", nargs="+", default=["cargo", "pytest", "go"])
    ap.add_argument("--scenarios", nargs="+", default=["warm_nochange", "edit_leaf", "edit_core"])
    ap.add_argument("--out", required=True)
    ap.add_argument("--isolate-arms", action="store_true",
                    help="Give each arm its own repo copy (no shared build output)")
    args = ap.parse_args()

    arms = {"bare": None, "fasttest_head": args.bin_head}
    if args.bin_7a96262:
        arms["fasttest_7a96262"] = args.bin_7a96262

    out_path = pathlib.Path(args.out)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    corpus = pathlib.Path(args.corpus)

    with open(out_path, "w") as out_f:
        for eco in args.ecos:
            for scale in args.scales:
                rname = f"{eco}-{scale}"
                rdir = corpus / rname
                if not rdir.exists():
                    print(f"Skipping missing {rdir}", file=sys.stderr)
                    continue
                print(f"Benchmarking {rname}...", file=sys.stderr)
                bench_repo(rname, eco, rdir, arms, args.n, out_f, args.scenarios, args.isolate_arms)

    print(f"Wrote {out_path}")


if __name__ == "__main__":
    main()
