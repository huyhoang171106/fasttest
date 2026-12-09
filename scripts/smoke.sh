#!/usr/bin/env bash
# Mission / QA smoke entry point: build the binary and run it once.
# Validation workers (and humans) drive the app through this single script
# instead of guessing commands. Output is logged to .fasttest/smoke.log
# (gitignored) so it can be inspected after the run.
# NOTE: until P1 lands the binary is the P0 scaffold (no CLI surface), so
# this asserts only "builds and exits 0". Extend the run section as the
# CLI grows; keep that contract: exit code is the verdict.
set -euo pipefail
cd "$(dirname "$0")/.."

mkdir -p .fasttest
{
  echo "== build"
  if command -v igl >/dev/null 2>&1; then
    igl build
  else
    echo "igl not found: falling back to cargo (AGENTS.md rule 2)"
    cargo build
  fi

  echo "== run"
  if command -v igl >/dev/null 2>&1; then
    igl run
  else
    ./target/debug/fasttest
  fi

  echo "== smoke OK"
} 2>&1 | tee .fasttest/smoke.log
