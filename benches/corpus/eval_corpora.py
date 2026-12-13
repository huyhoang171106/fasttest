#!/usr/bin/env python3
"""Offline corpus eval: fasttest vs rtk vs headroom vs caveman vs tail -n 60.

Each corpus log is replayed through a shim named after the real runner
(pytest, cargo, go, ...), so every arm sees the same bytes through its own
command path. Competitor outputs are cached by (arm version, log sha256);
the fasttest arm is keyed by the binary's sha256, so a rebuilt binary is
re-measured and an unchanged one is not.

Corpora (cached under --corpora, see benches/corpus/README.md):
  logdx-ci        LogDx-CI cases; tune on dev + v2/dev, everything else blind
  toe-swebench    KRLabsOrg/tool-output-extraction-swebench, build/test/lint types
  bugsinpy-logs   swesynth/BugsInPy-logs (rows.jsonl converted from parquet)
  logchunks       LogChunks (Zenodo 10.5281/zenodo.3632351)
Splits for the last three: sha256(id) % 100 < 70 -> dev, else blind.

Metrics per corpus x split x arm:
  esr        essential signal recall, mean over items of recalled/recallable
             (a signal counts only if it matches the raw log itself)
  loc        file:line recall pooled over recallable location signals
  rootcause  BugsInPy: recall of tracebacks frames in the patched files
  bytes      mean output bytes; cr = total raw bytes / total output bytes
  esr_kb     esr per KB of mean output
  fg         false-greens: failing log, and the arm exits 0 (fasttest) or
             drops every failure marker (all arms); fg_hn on hard negatives
Flaky (fasttest): fail/pass/fail at one tree = flaky; edited tree or
fail/fail/fail = not flaky. Tag = `flaky` in the final text output.

usage: eval_corpora.py --bin <fasttest> [--arms ...] [--split dev|blind|all]
"""
import argparse
import concurrent.futures as cf
import hashlib
import json
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET

ROOT = pathlib.Path("/tmp/fasttest-bench-corpora")
CACHE_REV = "2"  # bump when an arm's argv or the replay shim changes
SHIM = ROOT / "_shim"
HR = "/tmp/ab-competitors/headroom-test"
CAVE = "/tmp/ab-competitors/caveman-test"
FW = {  # fw -> (runner argv, rtk argv prefix or None for `rtk err`)
    "pytest": (["pytest"], ["rtk", "test"]),
    "cargo": (["cargo", "test"], ["rtk"]),
    "cargo_build": (["cargo", "build"], ["rtk"]),
    "go": (["go", "test", "./..."], ["rtk", "test"]),
    "go_build": (["go", "build", "./..."], None),
    "jest": (["jest"], ["rtk"]),
    "vitest": (["vitest", "run"], ["rtk"]),
    "tsc": (["tsc", "--noEmit"], ["rtk"]),
    "eslint": (["eslint", "."], None),
    "mypy": (["mypy", "."], None),
    "ruff": (["ruff", "check", "."], None),
    "gradle": (["gradle", "test"], None),
    "maven": (["mvn", "test"], None),
    "generic": (["ci-log"], None),
}
SHIM_NAMES = {"pytest", "cargo", "go", "jest", "vitest", "tsc", "eslint", "mypy", "ruff", "gradle", "mvn", "ci-log"}
# fasttest has no adapter for these: the documented route is `wrap`.
FT_WRAP = {"generic", "mypy"} | set(filter(None, os.environ.get("FT_EVAL_WRAP", "").split(",")))
ANSI = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07")
GH_TS = re.compile(r"^\d{4}-\d\d-\d\dT[\d:.]+Z ?", re.M)
TOK = re.compile(r"[a-z0-9_]{3,}")
STOP = {"the", "and", "for", "with", "from", "that", "this", "not", "are", "was", "error", "line"}
FAIL_MARK = re.compile(r"(?i)error|fail|panic|traceback|exception|assert|fatal|exit (?:code |status )?[1-9]|✗|×")
VOLATILE = [(re.compile(r"\b[0-9A-HJKMNP-TV-Z]{26}\b"), "R" * 26), (re.compile(r"\b\d+(?:\.\d+)?m?s\b"), "0ms")]
RC_TOOL_TYPES = {
    "build_output": "generic", "cargo_build": "cargo_build", "go_build": "go_build",
    "make_cmake": "generic", "mvn_gradle": "maven", "mypy_pyright": "mypy", "npm_build": "generic",
    "tsc": "tsc", "type_check": "tsc", "test_output": "pytest", "eslint": "eslint",
    "lint_output": "eslint", "python": "pytest",
}
LOGDX_FW = {"cargo": "cargo", "rust": "cargo", "pytest": "pytest", "jest": "jest", "vitest": "vitest",
            "go": "go", "go_test": "go", "tsc": "tsc", "eslint": "eslint", "mypy": "mypy",
            "gradle": "gradle", "maven": "maven"}


def norm(s):
    return re.sub(r"\s+", " ", GH_TS.sub("", ANSI.sub("", s)).lower())


def toks(s):
    return {t for t in TOK.findall(norm(s)) if t not in STOP}


def hsplit(key):
    return "dev" if int(hashlib.sha256(key.encode()).hexdigest(), 16) % 100 < 70 else "blind"


def loc_re(file, line):
    base = re.escape(pathlib.PurePosixPath(file).name.lower())
    return re.compile(base + r'(?:"?, line |:| line |\(|#l)' + str(int(line)) + r"\b")


def materialize(corpus, iid, text):
    d = ROOT / "_logs" / corpus
    d.mkdir(parents=True, exist_ok=True)
    p = d / (re.sub(r"[^A-Za-z0-9_.-]", "_", iid)[:120] + ".log")
    if not p.exists():
        p.write_text(text, errors="replace")
    return p


def item(corpus, iid, split, fw, log, rc, texts=(), locs=(), rootcause=(), hn=False, nodeids=()):
    return {"corpus": corpus, "id": iid, "split": split, "fw": fw, "log": str(log), "rc": rc,
            "texts": [t for t in texts if len(toks(t)) >= 2], "locs": list(locs),
            "rootcause": list(rootcause), "hn": hn, "nodeids": list(nodeids)}


def load_logdx():
    out = []
    base = ROOT / "logdx-ci" / "cases"
    for sub, split in [("dev", "dev"), ("v2/dev", "dev"), ("holdout", "blind"), ("v2/holdout", "blind"),
                       ("stress", "blind"), ("v2/stress", "blind")]:
        for case in sorted((base / sub).glob("*/case.json")):
            c = json.loads(case.read_text())
            gt = json.loads((case.parent / "ground_truth.json").read_text())
            texts, locs = [], []
            for s in gt.get("required_signals", []):
                if s.get("importance") not in ("critical", "important"):
                    continue
                if s.get("file") and s.get("line"):
                    locs.append((s["file"], int(s["line"])))
                elif s.get("value"):
                    texts.append(str(s["value"]))
            fw = LOGDX_FW.get(str(c.get("framework", "")).lower(), "generic")
            out.append(item("logdx", f"{sub}/{c['case_id']}", split, fw, case.parent / c["raw_log_path"], 1, texts, locs))
    return out


def load_bugsinpy():
    out = []
    for line in (ROOT / "bugsinpy-logs" / "rows.jsonl").read_text().splitlines():
        r = json.loads(line)
        log = r["problem_statement"]
        texts, locs, rc_locs = [], [], []
        name = r["run_test"].split("::")[-1].split()[0] if "::" in r["run_test"] else ""
        if name:
            texts.append(name.replace("_", " ") + " " + name)
        e_lines = [l for l in log.splitlines() if l.startswith("E ") and re.search(r"\w(Error|Exception|Exit)\b", l)]
        if e_lines:
            texts.append(e_lines[-1][2:].strip()[:200])
        tf = r.get("test_file") or ""
        if tf:
            m = list(re.finditer(re.escape(pathlib.PurePosixPath(tf).name) + r":(\d+):", log))
            if m:
                locs.append((tf, int(m[-1].group(1))))
        for pf in sorted(set(re.findall(r"^diff --git a/(\S+)", r["patch"], re.M))):
            for m in re.finditer(re.escape(pathlib.PurePosixPath(pf).name) + r":(\d+):", log):
                rc_locs.append((pf, int(m.group(1))))
        rc = 1 if FAIL_MARK.search(log) else 0
        p = materialize("bugsinpy", r["instance_id"], log)
        out.append(item("bugsinpy", r["instance_id"], hsplit(r["instance_id"]), "pytest", p, rc, texts, locs,
                        sorted(set(rc_locs))[:3], nodeids=re.findall(r"\S+\.py::\S+", r["run_test"])))
    return out


def load_toe():
    out = []
    for sp in ("dev", "test"):
        for line in (ROOT / "toe-swebench" / f"canonical_{sp}.jsonl").read_text().splitlines():
            r = json.loads(line)
            fw = RC_TOOL_TYPES.get(r["tool_type"])
            if not fw:
                continue
            # Tool types name a role, not a tool: python repos' type
            # checks are mypy, their lint is ruff.
            if fw == "tsc" and re.search(r"^\S+\.py:\d+: error:", r["tool_output"], re.M):
                fw = "mypy"
            if fw == "eslint" and re.search(r"^\S+\.py:\d+:\d+: [A-Z]+\d+", r["tool_output"], re.M):
                fw = "ruff"
            lines = r["tool_output"].splitlines()
            gold = [lines[i - 1] for s in r.get("gold_spans") or [] for i in range(s["start_line"], s["end_line"] + 1)
                    if 0 < i <= len(lines) and len(lines[i - 1].strip()) >= 6][:15]
            locs = []
            for g in gold:
                m = re.search(r"([\w./-]+\.\w{1,5})[:(](\d+)", g)
                if m:
                    locs.append((m.group(1), int(m.group(2))))
            iid = f"{sp}/{r['instance_id']}/{r['tool_type']}/{hashlib.sha256(r['tool_output'].encode()).hexdigest()[:8]}"
            rc = 1 if FAIL_MARK.search(r["tool_output"]) else 0
            p = materialize("toe", iid, r["tool_output"])
            out.append(item("toe", iid, hsplit(iid), fw, p, rc, gold, locs[:5], hn=bool(r["is_irrelevant"])))
    return out


def load_logchunks():
    out = []
    lc = ROOT / "logchunks" / "x" / "LogChunks"
    for xf in sorted((lc / "build-failure-reason").glob("*/*.xml")):
        for ex in ET.parse(xf).getroot().iter("Example"):
            rel = (ex.findtext("Log") or "").strip()
            p = lc / "logs" / rel
            if not p.exists():
                continue
            chunk = [l for l in (ex.findtext("Chunk") or "").splitlines() if len(l.strip()) >= 6][:15]
            out.append(item("logchunks", rel, hsplit(rel), "generic", p, 1, chunk))
    return out


def write_shims():
    SHIM.mkdir(parents=True, exist_ok=True)
    body = ('#!/bin/sh\ncase "$1" in --version|-V|-vV|version|env|list|metadata) echo "shim 0.0.0"; exit 0;; esac\n'
            'cat "$FT_REPLAY_LOG"\nexit "${FT_REPLAY_RC:-1}"\n')
    for n in SHIM_NAMES:
        p = SHIM / n
        if not p.exists() or p.read_text() != body:
            p.write_text(body)
            p.chmod(0o755)


def file_sha(p):
    # A missing comparator only matters when its arm runs; its key then
    # never matches a cached result, so nothing stale is reused.
    try:
        return hashlib.sha256(pathlib.Path(p).read_bytes()).hexdigest()[:16]
    except FileNotFoundError:
        return "missing"


def arm_versions(bin_path):
    rtk = subprocess.run(["rtk", "--version"], capture_output=True, text=True).stdout.strip()
    return {"fasttest": file_sha(bin_path), "rtk": rtk, "headroom": file_sha(HR),
            "caveman": file_sha("/tmp/ab-competitors/caveman-engine"), "tail": "tail60-v1"}


def arm_argv(arm, it, bin_path, repo, state):
    argv, rtk = FW[it["fw"]]
    if arm == "fasttest":
        if it["fw"] in FT_WRAP:
            return [bin_path, "wrap", "--root", repo, "--state-dir", state, "--", *argv]
        return [bin_path, "run", "--root", repo, "--state-dir", state, "--", *argv]
    if arm == "rtk":
        return [*rtk, *argv] if rtk else ["rtk", "err", *argv]
    if arm == "headroom":
        return [HR, *argv]
    if arm == "caveman":
        return [CAVE, *argv]
    raise ValueError(arm)


def run_arm(arm, it, bin_path, versions, env, scratch):
    raw = pathlib.Path(it["log"]).read_bytes()
    route = "wrap" if arm == "fasttest" and it["fw"] in FT_WRAP else ""
    key = hashlib.sha256(f"{arm}|{versions[arm]}|{CACHE_REV}|{it['fw']}|{it['rc']}{route}".encode() + raw).hexdigest()
    cpath = ROOT / "_cache" / arm / key[:2] / f"{key}.json"
    if cpath.exists():
        return json.loads(cpath.read_text())
    t0 = time.perf_counter()
    if arm == "tail":
        out, ec = b"\n".join(raw.splitlines()[-60:]).decode("utf-8", "replace"), it["rc"]
    else:
        work = pathlib.Path(tempfile.mkdtemp(prefix="ev-", dir=scratch))
        (work / "repo").mkdir()
        e = {**env, "FT_REPLAY_LOG": it["log"], "FT_REPLAY_RC": str(it["rc"])}
        try:
            p = subprocess.run(arm_argv(arm, it, bin_path, str(work / "repo"), str(work / "st")), cwd=work / "repo",
                               env=e, capture_output=True, timeout=120)
            out, ec = (p.stdout + p.stderr).decode("utf-8", "replace"), p.returncode
        except subprocess.TimeoutExpired:
            out, ec = "<timeout>", -9
        shutil.rmtree(work, ignore_errors=True)
    for rx, rep in VOLATILE:
        out = rx.sub(rep, out)
    res = {"out": out, "ec": ec, "ms": round((time.perf_counter() - t0) * 1000, 1)}
    cpath.parent.mkdir(parents=True, exist_ok=True)
    cpath.write_text(json.dumps(res))
    return res


def score(it, out, ec, raw_text):
    rn, on = norm(raw_text), norm(out)
    rt, ot = toks(raw_text), toks(out)
    rec = tot = 0
    for t in it["texts"]:
        st = toks(t)
        if len(st & rt) / len(st) < 0.7:
            continue  # not recallable from the raw log itself
        tot += 1
        rec += len(st & ot) / len(st) >= 0.7
    lrec = ltot = 0
    for f, l in it["locs"]:
        rx = loc_re(f, l)
        if rx.search(rn):
            ltot += 1
            lrec += bool(rx.search(on))
    tot += ltot
    rec += lrec
    rcr = rct = 0
    for f, l in it["rootcause"]:
        rx = loc_re(f, l)
        if rx.search(rn):
            rct += 1
            rcr += bool(rx.search(on))
    fg = it["rc"] != 0 and (ec == 0 or not FAIL_MARK.search(out))
    return {"rec": rec, "tot": tot, "lrec": lrec, "ltot": ltot, "rcr": rcr, "rct": rct, "fg": fg,
            "ob": len(out.encode()), "rb": len(raw_text.encode())}


def flaky_eval(bin_path, items, env, scratch, n=24):
    # The pass replay must name the same tests (a real run's junit
    # does); BugsInPy run_test gives the node ids when it is not a
    # bare file.
    pool = sorted((i for i in items if i["corpus"] == "bugsinpy" and i["rc"] == 1 and i["nodeids"]),
                  key=lambda i: i["id"])[:n]
    pass_dir = ROOT / "_logs" / "pass"
    pass_dir.mkdir(parents=True, exist_ok=True)

    def pass_log_for(it):
        p = pass_dir / (hashlib.sha256(it["id"].encode()).hexdigest()[:16] + ".log")
        ids = it["nodeids"]
        p.write_text("============================= test session starts ==============================\n"
                     f"collected {len(ids)} items\n\n" + "." * len(ids) + " [100%]\n\n"
                     "=========================== short test summary info ============================\n"
                     + "".join(f"PASSED {n}\n" for n in ids)
                     + f"============================== {len(ids)} passed in 0.10s ===============================\n")
        return str(p)

    def seq(it, kind):
        work = pathlib.Path(tempfile.mkdtemp(prefix="fl-", dir=scratch))
        repo = work / "repo"
        repo.mkdir()
        subprocess.run(["git", "init", "-q", str(repo)], check=True)
        (repo / "a.txt").write_text("0")
        pass_log = pass_log_for(it)
        steps = {"flaky": [(it["log"], 1, 0), (pass_log, 0, 0), (it["log"], 1, 0)],
                 "edited": [(it["log"], 1, 0), (pass_log, 0, 1), (it["log"], 1, 2)],
                 "stable": [(it["log"], 1, 0), (it["log"], 1, 0), (it["log"], 1, 0)]}[kind]
        out = ""
        for log, rc, ver in steps:
            (repo / "a.txt").write_text(str(ver))
            e = {**env, "FT_REPLAY_LOG": log, "FT_REPLAY_RC": str(rc)}
            p = subprocess.run([bin_path, "run", "--root", str(repo), "--state-dir", str(work / "st"), "--", "pytest"],
                               cwd=repo, env=e, capture_output=True, timeout=120)
            out = (p.stdout + p.stderr).decode("utf-8", "replace")
        shutil.rmtree(work, ignore_errors=True)
        return kind == "flaky", bool(re.search(r"(?i)\bflaky\b", out))

    with cf.ThreadPoolExecutor(4) as ex:
        res = list(ex.map(lambda a: seq(*a), [(it, k) for it in pool for k in ("flaky", "edited", "stable")]))
    tp = sum(g and t for g, t in res)
    fp = sum(t and not g for g, t in res)
    fn = sum(g and not t for g, t in res)
    prec = tp / (tp + fp) if tp + fp else 0.0
    recall = tp / (tp + fn) if tp + fn else 0.0
    f1 = 2 * prec * recall / (prec + recall) if prec + recall else 0.0
    return {"pairs": len(pool), "tp": tp, "fp": fp, "fn": fn, "precision": round(prec, 3),
            "recall": round(recall, 3), "f1": round(f1, 3)}


def summarize(rows):
    agg = {}
    for (corpus, split, arm), rs in rows.items():
        esr_items = [r["rec"] / r["tot"] for r in rs if r["tot"]]
        esr = sum(esr_items) / len(esr_items) if esr_items else 0.0
        lt = sum(r["ltot"] for r in rs)
        rct = sum(r["rct"] for r in rs)
        mob = sum(r["ob"] for r in rs) / len(rs)
        agg[f"{corpus}|{split}|{arm}"] = {
            "n": len(rs), "n_scored": len(esr_items), "esr": round(esr, 4),
            "loc": round(sum(r["lrec"] for r in rs) / lt, 4) if lt else None, "loc_n": lt,
            "rootcause": round(sum(r["rcr"] for r in rs) / rct, 4) if rct else None, "rootcause_n": rct,
            "bytes": round(mob, 1), "cr": round(sum(r["rb"] for r in rs) / max(1, sum(r["ob"] for r in rs)), 2),
            "esr_kb": round(esr / max(mob / 1024, 1e-9), 4),
            "fg": sum(r["fg"] and not r["hn"] for r in rs), "fg_hn": sum(r["fg"] and r["hn"] for r in rs),
            "hn": sum(r["hn"] for r in rs)}
    return agg


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", required=True)
    ap.add_argument("--arms", default="fasttest,rtk,headroom,caveman,tail")
    ap.add_argument("--split", default="all", choices=["dev", "blind", "all"])
    ap.add_argument("--corpora", default="logdx,toe,bugsinpy,logchunks")
    ap.add_argument("--workers", type=int, default=4)
    ap.add_argument("--no-flaky", action="store_true")
    ap.add_argument("--out", default="/tmp/fasttest-ab/eval_corpora.json")
    ap.add_argument("--dump", help="write per-item outputs for one arm to this jsonl")
    a = ap.parse_args()
    t0 = time.perf_counter()
    bin_path = str(pathlib.Path(a.bin).resolve())
    write_shims()
    loaders = {"logdx": load_logdx, "toe": load_toe, "bugsinpy": load_bugsinpy, "logchunks": load_logchunks}
    items = [i for c in a.corpora.split(",") for i in loaders[c]()]
    if a.split != "all":
        items = [i for i in items if i["split"] == a.split]
    arms = a.arms.split(",")
    versions = arm_versions(bin_path)
    env = {k: v for k, v in os.environ.items() if not k.startswith("FASTTEST_")}
    env.update(PATH=f"{SHIM}:{env['PATH']}", TMPDIR="/tmp", NO_COLOR="1", HEADROOM_STORE=str(ROOT / "_hr_store"))
    # Ephemeral per-item state dirs on tmpfs: a fresh store pays ~3 fsyncs
    # (~100 ms each on a busy disk), which is store creation, not distillation.
    scratch = tempfile.mkdtemp(prefix="evalc-", dir="/dev/shm" if os.path.isdir("/dev/shm") else "/tmp")
    raws = {i["log"]: pathlib.Path(i["log"]).read_text(errors="replace") for i in items}
    rows, dump = {}, []
    with cf.ThreadPoolExecutor(a.workers) as ex:
        futs = {ex.submit(run_arm, arm, it, bin_path, versions, env, scratch): (arm, it) for it in items for arm in arms}
        for f in cf.as_completed(futs):
            arm, it = futs[f]
            res = f.result()
            s = score(it, res["out"], res["ec"], raws[it["log"]])
            s["hn"] = it["hn"]
            rows.setdefault((it["corpus"], it["split"], arm), []).append(s)
            if a.dump and arm == a.arms.split(",")[0]:
                dump.append({"id": it["id"], "corpus": it["corpus"], "split": it["split"], **s, "out": res["out"]})
    flaky = None if a.no_flaky or "fasttest" not in arms else flaky_eval(bin_path, items, env, scratch)
    shutil.rmtree(scratch, ignore_errors=True)
    agg = summarize(rows)
    result = {"versions": versions, "elapsed_s": round(time.perf_counter() - t0, 1), "n_items": len(items),
              "summary": dict(sorted(agg.items())), "flaky": flaky}
    pathlib.Path(a.out).write_text(json.dumps(result, indent=1))
    if a.dump:
        pathlib.Path(a.dump).write_text("\n".join(json.dumps(d) for d in sorted(dump, key=lambda d: d["id"])) + "\n")
    print(f"{'corpus|split|arm':<28} {'n':>4} {'esr':>6} {'loc':>6} {'root':>6} {'bytes':>8} {'cr':>7} {'esr/kb':>7} {'fg':>3} {'fgHN':>4}")
    for k, v in sorted(agg.items()):
        f = lambda x: "  -   " if x is None else f"{x:6.3f}"
        print(f"{k:<28} {v['n']:>4} {v['esr']:6.3f} {f(v['loc'])} {f(v['rootcause'])} {v['bytes']:8.0f} "
              f"{v['cr']:7.1f} {v['esr_kb']:7.3f} {v['fg']:>3} {v['fg_hn']:>4}")
    if flaky:
        print("flaky(fasttest):", flaky)
    print(f"items={len(items)} elapsed={result['elapsed_s']}s")


if __name__ == "__main__":
    sys.exit(main())
