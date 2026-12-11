#!/usr/bin/env python3
"""Scale safety eval: false-green / false-red on real fail/pass build logs.

Replays each log through the same runner shims as eval_corpora.py and
counts, per dataset and build tool:
  fg    failing log, and the arm exits 0 or drops every failure marker
  fr    passing log, and fasttest exits non-zero and not 7 (a red verdict
        on a green build); other arms pass the runner's exit code through
  cr    total raw bytes / total output bytes; tok_cr uses a word/punct
        token count (approximate, tokenizer-free)

Datasets (downloaded by hand, see bench.md):
  bugswarm    <root>/bugswarm/logs/{buggy,fixed}/*.log  (Travis job logs;
              buggy = failed job, fixed = passed job; tool from log text)
  javabuilds  <root>/java-builds/build-data/{2016,2020}/{builds.csv,logs/}
              (Maven `mvn clean package -DskipTests`, Gradle `gradle clean
              assemble`; exit code from builds.csv, 124 = timeout)

usage: eval_safety.py --bin <fasttest> [--arms ...] [--sample-comparators N]
"""
import argparse
import concurrent.futures as cf
import csv
import json
import os
import pathlib
import random
import re
import shutil
import sys
import tempfile
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import eval_corpora as ec  # noqa: E402

ec.FW.update({
    "maven_build": (["mvn", "clean", "package", "-DskipTests", "--batch-mode"], None),
    "gradle_build": (["gradle", "clean", "assemble", "--no-daemon", "-s", "--console=plain"], None),
})
TOKS = re.compile(r"\w+|[^\w\s]")


def bugswarm_tool(text):
    if re.search(r"(?m)^\$ (?:\./)?gradlew?\b|> Task :|BUILD (?:SUCCESSFUL|FAILED) in ", text):
        return "gradle"
    if re.search(r"(?m)^\$ mvn|\[INFO\] BUILD (?:SUCCESS|FAILURE)|Apache Maven \d", text):
        return "maven"
    return "generic"


def load_bugswarm(root):
    items = []
    for side, rc in (("buggy", 1), ("fixed", 0)):
        for p in sorted((root / "bugswarm" / "logs" / side).glob("*.log")):
            if p.stat().st_size == 0:
                continue
            fw = bugswarm_tool(p.read_text(errors="replace"))
            items.append({"id": f"bugswarm/{side}/{p.name}", "ds": "bugswarm", "tool": fw, "log": str(p), "rc": rc,
                          "fw": fw})
    return items


def load_javabuilds(root):
    items = []
    base = root / "java-builds" / "build-data"
    for year in ("2016", "2020"):
        for row in csv.DictReader(open(base / year / "builds.csv")):
            if row["tool"] not in ("Maven", "Gradle") or row["code"] == "NA":
                continue
            stem = row["name"].replace("/", "_")
            rc = int(row["code"])
            p = base / year / "logs" / f"{stem}.{'pass' if rc == 0 else 'fail'}"
            if not p.exists():
                continue
            fw = "maven_build" if row["tool"] == "Maven" else "gradle_build"
            items.append({"id": f"javabuilds/{year}/{p.name}", "ds": "javabuilds", "tool": row["tool"].lower(),
                          "log": str(p), "rc": rc, "fw": fw, "timeout": rc == 124})
    return items


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    ap.add_argument("--root", default=str(ec.ROOT))
    ap.add_argument("--arms", default="fasttest,tail,rtk,headroom,caveman")
    ap.add_argument("--sample-comparators", type=int, default=600,
                    help="per dataset, stratified fail/pass sample for non-fasttest/tail arms")
    ap.add_argument("--workers", type=int, default=4)
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    t0 = time.perf_counter()
    root = pathlib.Path(a.root)
    bin_path = str(pathlib.Path(a.bin).resolve())
    ec.write_shims()
    items = load_bugswarm(root) + load_javabuilds(root)
    rnd = random.Random(20261212)
    sampled = set()
    for ds in ("bugswarm", "javabuilds"):
        for fail in (True, False):
            pool = [i["id"] for i in items if i["ds"] == ds and (i["rc"] != 0) == fail]
            rnd.shuffle(pool)
            sampled.update(pool[: a.sample_comparators // 2])
    arms = a.arms.split(",")
    versions = ec.arm_versions(bin_path)
    env = {k: v for k, v in os.environ.items() if not k.startswith("FASTTEST_")}
    env.update(PATH=f"{ec.SHIM}:{env['PATH']}", TMPDIR="/tmp", NO_COLOR="1", HEADROOM_STORE=str(ec.ROOT / "_hr_store"))
    scratch = tempfile.mkdtemp(prefix="evals-", dir="/tmp")
    jobs = [(arm, it) for it in items for arm in arms if arm in ("fasttest", "tail") or it["id"] in sampled]
    rows, misses = {}, []
    with cf.ThreadPoolExecutor(a.workers) as ex:
        futs = {ex.submit(ec.run_arm, arm, it, bin_path, versions, env, scratch): (arm, it) for arm, it in jobs}
        for f in cf.as_completed(futs):
            arm, it = futs[f]
            res = f.result()
            out, code = res["out"], res["ec"]
            raw = pathlib.Path(it["log"]).read_text(errors="replace")
            fail = it["rc"] != 0
            fg = fail and (code == 0 or not ec.FAIL_MARK.search(out))
            fr = (not fail) and code not in (0, 7) if arm == "fasttest" else (not fail) and code != 0
            r = {"fg": fg, "fr": fr, "fail": fail, "rb": len(raw.encode()), "ob": len(out.encode()),
                 "rt": len(TOKS.findall(raw)), "ot": len(TOKS.findall(out)), "timeout": it.get("timeout", False)}
            rows.setdefault((it["ds"], it["tool"], arm), []).append(r)
            if arm == "fasttest" and (fg or fr):
                misses.append({"id": it["id"], "fg": fg, "fr": fr, "ec": code, "out": out[-1500:]})
    shutil.rmtree(scratch, ignore_errors=True)
    summary = {}
    for (ds, tool, arm), rs in sorted(rows.items()):
        nf = sum(r["fail"] for r in rs)
        npass = len(rs) - nf
        summary[f"{ds}|{tool}|{arm}"] = {
            "n_fail": nf, "n_pass": npass, "n_timeout": sum(r["timeout"] for r in rs),
            "fg": sum(r["fg"] for r in rs), "fr": sum(r["fr"] for r in rs),
            "fg_rate": round(sum(r["fg"] for r in rs) / nf, 4) if nf else None,
            "fr_rate": round(sum(r["fr"] for r in rs) / npass, 4) if npass else None,
            "cr": round(sum(r["rb"] for r in rs) / max(1, sum(r["ob"] for r in rs)), 1),
            "tok_cr": round(sum(r["rt"] for r in rs) / max(1, sum(r["ot"] for r in rs)), 1),
            "mean_out_bytes": round(sum(r["ob"] for r in rs) / len(rs)),
        }
    result = {"versions": versions, "elapsed_s": round(time.perf_counter() - t0, 1), "n_items": len(items),
              "n_comparator_sample": len(sampled), "summary": summary, "fasttest_misses": misses}
    pathlib.Path(a.out).write_text(json.dumps(result, indent=1))
    print(f"{'ds|tool|arm':<30} {'fail':>5} {'pass':>5} {'fg':>4} {'fr':>4} {'cr':>7} {'tok_cr':>7} {'bytes':>8}")
    for k, v in summary.items():
        print(f"{k:<30} {v['n_fail']:>5} {v['n_pass']:>5} {v['fg']:>4} {v['fr']:>4} {v['cr']:>7} {v['tok_cr']:>7} "
              f"{v['mean_out_bytes']:>8}")
    print(f"items={len(items)} fasttest_misses={len(misses)} elapsed={result['elapsed_s']}s")


if __name__ == "__main__":
    main()
