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

export PATH="/home/hoang/.blood/bin:$PATH"
export TMPDIR="${TMPDIR:-/tmp}"
if [[ ! -d "$TMPDIR" ]]; then
  export TMPDIR="/tmp"
fi

mkdir -p .fasttest .blood/release
{
  echo "== build"
  blood build fasttest.main --release -o .blood/release/fasttest

  echo "== run"
  .blood/release/fasttest --help >/dev/null

  echo "== smoke OK"
} 2>&1 | tee .fasttest/smoke.log
