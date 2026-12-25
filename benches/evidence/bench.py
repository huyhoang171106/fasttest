#!/usr/bin/env python3
"""Interleaved A/B evidence-preservation benchmark (ADR-042).

Creates two failing pytest tests whose failure messages are 20 filler lines
followed by an expected/actual line at the tail, then reports the summary and
read payload sizes, cl100k_base token counts (when tiktoken is installed),
whether the expected/actual evidence survived, and alternating read timings.
"""
import argparse
import json
import pathlib
import shutil
import statistics
import subprocess
import tempfile
import time


def run_once(cmd, cwd):
    t0 = time.perf_counter()
    p = subprocess.run(cmd, cwd=cwd, capture_output=True)
    return (time.perf_counter() - t0) * 1000.0, p


def token_count(raw, enc):
    if enc is None:
        return None
    return len(enc.encode(raw.decode("utf-8", "replace")))


def summary(vals):
    s = sorted(vals)
    n = len(s)
    return {
        "n": n,
        "median_ms": round(statistics.median(s), 3),
        "min_ms": round(s[0], 3),
        "max_ms": round(s[-1], 3),
        "p90_ms": round(s[max(0, int(-(-n * 90 // 100)) - 1)], 3),
    }


def timed(cmd, cwd, rounds, expected_rc):
    times = []
    errors = 0
    last = None
    for _ in range(rounds):
        dt, p = run_once(cmd, cwd)
        times.append(dt)
        if p.returncode != expected_rc:
            errors += 1
        last = p
    out = summary(times)
    out["errors"] = errors
    return out, last


def payload_info(p, enc):
    raw = p.stdout
    return {
        "exit_code": p.returncode,
        "bytes": len(raw),
        "tokens": token_count(raw, enc),
    }


def write_fixture(proj):
    proj.mkdir(parents=True)
    (proj / "pyproject.toml").write_text('[project]\nname = "ev"\nversion = "0.1.0"\n')
    (proj / "test_ev.py").write_text(
        'import pytest\n\n\n'
        '@pytest.mark.parametrize("i", [0, 1])\n'
        'def test_fail(i):\n'
        '    filler = "\\n".join(f"debug context line {j}: " + "abcdefghij" * 8 for j in range(20))\n'
        '    tail = "expec" + "ted 200 but got 500"\n'
        '    assert False, filler + "\\n" + tail\n'
    )
    for cmd in (
        ["git", "init", "-q"],
        ["git", "config", "user.email", "b@x"],
        ["git", "config", "user.name", "b"],
        ["git", "add", "-A"],
        ["git", "commit", "-qm", "init"],
    ):
        subprocess.run(cmd, cwd=proj, capture_output=True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--baseline", required=True, help="pre-ADR-042 fasttest binary")
    ap.add_argument("--current", required=True, help="ADR-042 fasttest binary")
    ap.add_argument("--n", type=int, default=11, help="read timing rounds per side")
    ap.add_argument("--run-n", type=int, default=3, help="run timing rounds per side")
    args = ap.parse_args()

    try:
        import tiktoken  # type: ignore

        enc = tiktoken.get_encoding("cl100k_base")
    except Exception:
        enc = None

    work = pathlib.Path(tempfile.mkdtemp(prefix="ft-evidence-bench-"))
    try:
        proj = work / "proj"
        write_fixture(proj)
        bins = {"baseline": pathlib.Path(args.baseline).resolve(), "current": pathlib.Path(args.current).resolve()}
        states = {side: work / f"state_{side}" for side in bins}

        initial = {}
        for side, binary in bins.items():
            dt, p = run_once(
                [str(binary), "run", "--state-dir", str(states[side]), "--runner", "pytest", "--json"],
                proj,
            )
            initial[side] = (dt, p)

        report = {
            "baseline": str(bins["baseline"]),
            "current": str(bins["current"]),
            "binary_size_bytes": {side: b.stat().st_size for side, b in bins.items()},
            "tiktoken": enc is not None,
            "fixture": "2 parametrized failing pytest tests, 20 filler lines then expected/actual tail",
            "cases": {},
        }

        # Summary run.
        run_case = {}
        for side in bins:
            dt, p = initial[side]
            info = payload_info(p, enc)
            try:
                doc = json.loads(p.stdout)
                groups = doc.get("data", {}).get("groups", [])
                info["schema_version"] = doc.get("schema_version")
                info["failed"] = doc.get("data", {}).get("totals", {}).get("failed")
                info["groups_shown"] = len(groups)
                info["expected_line_preserved"] = any(
                    "expected 200 but got 500" in (g.get("message") or "") for g in groups
                )
                info["needs_raw"] = sum(1 for g in groups if g.get("needs_raw"))
                info["evidence"] = sorted({str(g.get("evidence")) for g in groups if g.get("evidence")})
            except Exception as exc:
                info["parse_error"] = str(exc)
            info["median_ms"] = round(dt, 3)
            run_case[side] = info

        # Read commands (repeatable on the stored run).
        for label, argv_after_bin, rc in (
            ("failures", ["failures", "--state-dir", "{state}", "--json"], 0),
            ("detail", ["detail", "{ref}", "--state-dir", "{state}", "--json"], 0),
            ("raw", ["raw", "last", "--state-dir", "{state}", "--stream", "stdout", "--len", "2048", "--json"], 0),
        ):
            case = {}
            for side, binary in bins.items():
                state = str(states[side])
                ref = ""
                if label == "detail":
                    doc = json.loads(initial[side][1].stdout)
                    groups = doc.get("data", {}).get("groups", [])
                    ref = groups[0].get("ref", "") if groups else ""
                argv = [str(binary)] + [
                    part.format(state=state, ref=ref) for part in argv_after_bin
                ]
                tinfo, last = timed(argv, proj, args.n, rc)
                info = payload_info(last, enc)
                info.update(tinfo)
                if label == "detail" and last.returncode == 0:
                    try:
                        info["expected_line_preserved"] = "expected 200 but got 500" in json.loads(last.stdout).get("data", {}).get("message", "")
                    except Exception:
                        pass
                case[side] = info
            report["cases"][label] = case

        run_times = {"baseline": [], "current": []}
        for i in range(args.run_n):
            order = ("baseline", "current") if i % 2 == 0 else ("current", "baseline")
            for side in order:
                dt, p = run_once(
                    [str(bins[side]), "run", "--state-dir", str(states[side]), "--runner", "pytest", "--json"],
                    proj,
                )
                if p.returncode == 1:
                    run_times[side].append(dt)
        run_case["baseline"]["timing"] = summary(run_times["baseline"])
        run_case["current"]["timing"] = summary(run_times["current"])
        report["cases"]["run"] = run_case

        print(json.dumps(report, indent=2))
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
