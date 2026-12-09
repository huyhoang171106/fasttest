#!/usr/bin/env bash
# Mission / QA smoke entry point: build the binary and run it once.
# Validation workers (and humans) drive the app through this single script
# instead of guessing commands. Output is logged to .fasttest/smoke.log
# (gitignored) so it can be inspected after the run.
# Contract: exit code is the verdict. The run section asserts the
# built binary executes its CLI surface (`--help` exits 0; a bare
# invocation is a usage error by design since P1).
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
    BIN=.igel/target/debug/fasttest
  else
    BIN=target/debug/fasttest
  fi
  "$BIN" --help >/dev/null

  echo "== smoke OK"
} 2>&1 | tee .fasttest/smoke.log
