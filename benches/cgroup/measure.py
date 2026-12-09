#!/usr/bin/env python3
"""Measure `--isolate=cgroup` overhead, kill efficacy and honest
degradation through the real fasttest binary (VAL-COVISO-004..006,
ADR-025). Results are recorded in docs/verification/bench.md;
this harness only measures, it never asserts a ship decision.

Usage: python3 benches/cgroup/measure.py [path-to-fasttest]
Defaults to .igel/target/debug/fasttest, then target/debug/fasttest.
"""
import json
import os
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parents[2]
BIN = (
    Path(sys.argv[1])
    if len(sys.argv) > 1
    else next(
        (REPO / p for p in (".igel/target/debug/fasttest", "target/debug/fasttest")
         if (REPO / p).exists()),
        REPO / ".igel/target/debug/fasttest",
    )
)


def med_p90(samples):
    s = sorted(samples)
    return s[len(s) // 2], s[min(len(s) - 1, int(0.9 * len(s) + 0.999))]


def run_ft(proj, state, extra, env_extra=None, timeout=120):
    env = dict(os.environ)
    for k in list(env):
        if k.startswith("FASTTEST_"):
            env.pop(k)
    env.update(env_extra or {})
    t0 = time.monotonic()
    p = subprocess.run(
        [str(BIN), "run", "--state-dir", str(state), "--runner", "pytest",
         "--json", *extra],
        cwd=proj, env=env, capture_output=True, text=True, timeout=timeout,
    )
    wall = time.monotonic() - t0
    data = json.loads(p.stdout) if p.stdout.startswith("{") else {}
    return p.returncode, wall, data, p.stdout, p.stderr


def main():
    proj = Path(tempfile.mkdtemp(prefix="ft-cgbench-"))
    state = proj.parent / (proj.name + "-state")
    subprocess.run(["git", "init", "-q", "."], cwd=proj, check=True)
    (proj / "pyproject.toml").write_text(
        '[project]\nname = "cgbench"\nversion = "0.1.0"\n')
    (proj / "test_ok.py").write_text(
        "def test_a():\n    assert 1 + 1 == 2\n\n"
        "def test_b():\n    assert 'x'.upper() == 'X'\n")
    (proj / "test_limits.py").write_text(
        "def test_limits():\n"
        "    raw = open('/proc/self/cgroup').read().strip()\n"
        "    cg = raw.split('::', 1)[1]\n"
        "    with open('limits.txt', 'w') as f:\n"
        "        f.write(open('/sys/fs/cgroup' + cg + '/memory.max').read())\n"
        "        f.write(open('/sys/fs/cgroup' + cg + '/cpu.max').read())\n"
        "    assert True\n")

    out = {}
    # Warmup (one per mode), then N timed runs per mode.
    for mode, extra in (("none", []), ("cgroup", ["--isolate=cgroup"])):
        run_ft(proj, state, extra + ["--", "-k", "test_a or test_b"])
        walls, envelopes = [], []
        for _ in range(9):
            rc, wall, data5, raw_out, _ = run_ft(
                proj, state, extra + ["--", "-k", "test_a or test_b"])
            # -k filtered scope: unverified pass exits 7 by design.
            assert rc in (0, 7), (mode, raw_out)
            walls.append(wall)
            envelopes.append(len(raw_out.encode()))
        med, p90 = med_p90(walls)
        out[mode] = {"median_s": med, "p90_s": p90, "walls": walls,
                     "envelope_median_bytes": statistics.median(envelopes)}
        print(f"{mode}: median={med:.4f}s p90={p90:.4f}s walls="
              f"{[round(w, 3) for w in walls]}")

    # Peak RSS via /usr/bin/time -v, one run per mode.
    for mode, extra in (("none", []), ("cgroup", ["--isolate=cgroup"])):
        if Path("/usr/bin/time").exists():
            p = subprocess.run(
                ["/usr/bin/time", "-v", str(BIN), "run", "--state-dir",
                 str(state), "--runner", "pytest", "--json", *extra,
                 "--", "-k", "test_a or test_b"],
                cwd=proj, capture_output=True, text=True, timeout=120)
            rss = next((l.split(":")[-1].strip() for l in p.stderr.splitlines()
                        if "Maximum resident" in l), "?")
            out[mode]["peak_rss_kib"] = rss
            print(f"{mode} peak RSS KiB: {rss}")

    # Limits visible inside the cgroup.
    (proj / "limits.txt").unlink(missing_ok=True)
    rc, wall, data, raw_out, _ = run_ft(proj, state, ["--isolate=cgroup", "--", "-k", "test_limits"])
    limits = (proj / "limits.txt").read_text() if (proj / "limits.txt").exists() else "?"
    print(f"limits rc={rc} memory.max/cpu.max in cgroup: {limits!r}")

    # Escapee kill on timeout + death latency after binary exit.
    (proj / "test_hang.py").write_text(
        "import subprocess, time\n\n"
        "def test_hang():\n"
        "    subprocess.Popen(['setsid', 'sh', '-c', "
        "'echo $$ > esc.pid; exec sleep 60'])\n"
        "    time.sleep(60)\n")
    (proj / "esc.pid").unlink(missing_ok=True)
    rc, wall, data, raw_out, _ = run_ft(
        proj, state, ["--isolate=cgroup", "--timeout", "5s", "--", "-k", "test_hang"])
    esc = int((proj / "esc.pid").read_text().strip())
    t_dead = None
    start = time.monotonic()
    while time.monotonic() - start < 10:
        if not Path(f"/proc/{esc}").exists():
            t_dead = time.monotonic() - start
            break
        time.sleep(0.05)
    print(f"escapee rc={rc} wall={wall:.2f}s esc={esc} dead_after_exit_s={t_dead}")

    # Unavailable fallback: PATH without systemd-run.
    rc, wall, data, raw_out, raw_err = run_ft(
        proj, state, ["--isolate=cgroup", "--", "-k", "test_a"],
        env_extra={"PATH": "/fasttest-nonexistent-dir"})
    print(f"unavailable rc={rc} body={raw_out.strip()[:200]}")

    # Versions for the bench entry.
    for tool in (["python3", "--version"], ["pytest", "--version"],
                 ["systemd-run", "--version"]):
        try:
            v = subprocess.run(tool, capture_output=True, text=True, timeout=10)
            print(f"{tool[0]}: {(v.stdout or v.stderr).splitlines()[0]}")
        except Exception as e:  # noqa: BLE001 - record honestly
            print(f"{tool[0]}: unavailable ({e})")
    print(json.dumps(out))


if __name__ == "__main__":
    main()
