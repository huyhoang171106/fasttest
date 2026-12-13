#!/usr/bin/env python3
"""Preflight M4 tasks through the harness's own trial setup: the mutated tree
must fail with a >=15 KB log, each mutation alone must fail, and the
unmutated tree must pass.

usage: preflight.py tasks_m4.json [out.json]
"""
import json
import pathlib
import shutil
import subprocess
import sys
import time

import harness

MIN_LOG = 15 * 1024


def run(cmd, tdir, env):
    t0 = time.perf_counter()
    p = subprocess.run(cmd, cwd=tdir, env=env, capture_output=True, timeout=900)
    return p.returncode, len(p.stdout) + len(p.stderr), round(time.perf_counter() - t0, 1)


def main():
    tasks = json.loads(pathlib.Path(sys.argv[1]).read_text())
    out = []
    for task in tasks:
        tdir, env = harness.setup_trial_dir("preflight", 0, f"preflight__{task['id']}", task)
        try:
            rc, size, secs = run(task["bare_cmd"], tdir, env)
            for m in task["mutations"]:  # revert -> must pass
                f = tdir / m["file"]
                f.write_text(f.read_text().replace(m["new"], m["old"], 1))
            rc_ok, _, secs_ok = run(task["bare_cmd"], tdir, env)
            each_fails = []  # each mutation alone must break the suite, else it is a dead bug
            for m in task["mutations"]:
                f = tdir / m["file"]
                f.write_text(f.read_text().replace(m["old"], m["new"], 1))
                each_fails.append(run(task["bare_cmd"], tdir, env)[0] != 0)
                f.write_text(f.read_text().replace(m["new"], m["old"], 1))
        finally:
            shutil.rmtree(tdir, ignore_errors=True)
        rec = {"id": task["id"], "fail_rc": rc, "fail_log_bytes": size, "fail_secs": secs,
               "fixed_rc": rc_ok, "fixed_secs": secs_ok, "each_fails": each_fails,
               "ok": rc != 0 and size >= MIN_LOG and rc_ok == 0 and all(each_fails)}
        print(json.dumps(rec), flush=True)
        out.append(rec)
    if len(sys.argv) > 2:
        pathlib.Path(sys.argv[2]).write_text(json.dumps(out, indent=1) + "\n")
    sys.exit(0 if all(r["ok"] for r in out) else 1)


if __name__ == "__main__":
    main()
