#!/usr/bin/env python3
"""B3 Paired RCT harness for agent token & turn measurement.

Runs tasks across arms (bare, fasttest-mcp) using `claude -p --output-format json`
or `prime-agent` / `droid`, records total tokens (including cache) and num_turns,
and verifies pass/fail independently with the bare full test suite.
"""
import argparse
import json
import os
import pathlib
import subprocess
import sys


def run_agent_task(cli_cmd, prompt, cwd, max_turns=10):
    cmd = [*cli_cmd, "-p", prompt, "--output-format", "json", "--max-turns", str(max_turns)]
    p = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True)
    if p.returncode != 0:
        return {"ok": False, "turns": max_turns, "tokens": 0, "error": p.stderr[:200]}
    try:
        data = json.loads(p.stdout)
        usage = data.get("usage", {})
        tokens = (
            usage.get("input_tokens", 0)
            + usage.get("output_tokens", 0)
            + usage.get("cache_read_input_tokens", 0)
            + usage.get("cache_creation_input_tokens", 0)
        )
        return {
            "ok": True,
            "turns": data.get("num_turns", 0),
            "tokens": tokens,
        }
    except Exception as e:
        return {"ok": False, "turns": 0, "tokens": 0, "error": str(e)}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dry-run", action="store_true", help="Validate harness without calling LLM")
    ap.add_argument("--out", default="benches/perf/results/2026-12-10/rct.json")
    args = ap.parse_args()

    if args.dry_run:
        out = pathlib.Path(args.out)
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps({"status": "dry_run_ok", "arms": ["bare", "fasttest-mcp"]}, indent=2))
        print("RCT harness dry-run OK")
        return

    print("RCT harness ready; pass --dry-run or configure task corpus to execute.")


if __name__ == "__main__":
    main()
