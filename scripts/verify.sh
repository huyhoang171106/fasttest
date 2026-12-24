#!/usr/bin/env bash
# Repository verification gate (Blood workspace). GitHub Actions mirrors this
# script verbatim; run it locally before pushing or opening a PR (ADR-041).
set -euo pipefail
cd "$(dirname "$0")/.."

if ! command -v blood >/dev/null 2>&1; then
  if [[ -x /home/hoang/.blood/bin/blood ]]; then
    export PATH="/home/hoang/.blood/bin:$PATH"
  else
    echo "FAIL: blood not found on PATH or /home/hoang/.blood/bin/blood" >&2
    exit 1
  fi
fi
export TMPDIR="${TMPDIR:-/tmp}"
if [[ ! -d "$TMPDIR" ]]; then
  export TMPDIR="/tmp"
fi

echo "== no vendored Go sources (ADR-041)"
if git ls-files '*.go' | rg -q .; then
  echo "FAIL: Go source files present; ADR-041 removed trim-2 and the RankHint sidecar" >&2
  exit 1
fi

echo "== blood pkg fetch"
blood pkg fetch

if [[ ! -f workspace.blood ]]; then
  echo "FAIL: workspace.blood missing"; exit 1
fi

echo "== package.lock committed (T13 supply-chain gate, G4)"
if [[ ! -f package.lock ]]; then
  echo "FAIL: package.lock missing (run blood pkg lock)"; exit 1
fi
if ! git ls-files --error-unmatch package.lock >/dev/null 2>&1; then
  echo "FAIL: package.lock is not tracked by git"; exit 1
fi

echo "== boundaries (cli/mcp must call only service; fasttest_core must have caps: [])"
for dir in packages/fasttest/src/cli packages/fasttest/src/mcp; do
  if [[ ! -d "$dir" ]]; then
    echo "FAIL: boundary dir missing: $dir"; exit 1
  fi
done
if ! rg -n 'caps:\s*\[\s*\]' packages/fasttest_core/package.blood >/dev/null; then
  echo "FAIL: packages/fasttest_core/package.blood must declare caps: [] (pure core)"; exit 1
fi
check_boundaries() {
  rg -n 'fasttest_(exec|store)\.|fasttest\.select\.' "$@"
}
boundary_tmp="$(mktemp -d)"
trap 'rm -rf "$boundary_tmp"' EXIT
mkdir -p "$boundary_tmp/cli" "$boundary_tmp/mcp"
printf 'let _ = fasttest_store.sqlite_version()\n' > "$boundary_tmp/cli/mod.blood"
if ! check_boundaries "$boundary_tmp/cli" "$boundary_tmp/mcp" >/dev/null; then
  echo "FAIL: boundary gate self-test (seeded violation not detected)"; exit 1
fi
printf '' > "$boundary_tmp/cli/mod.blood"
if check_boundaries "$boundary_tmp/cli" "$boundary_tmp/mcp" >/dev/null; then
  echo "FAIL: boundary gate self-test (clean tree flagged)"; exit 1
fi
rm -rf "$boundary_tmp"
trap - EXIT
if check_boundaries packages/fasttest/src/cli packages/fasttest/src/mcp; then
  echo "FAIL: cli/mcp must call only service (ARCHITECTURE §1)"; exit 1
fi

echo "== blood check"
blood check

echo "== blood test --release"
blood test --release

echo "== blood build --release"
mkdir -p .blood/release
blood build fasttest.main --release -o .blood/release/fasttest

echo "== help goldens"
diff -u tests/contract/help-main.txt <(.blood/release/fasttest --help) \
  || { echo "FAIL: --help drifted from tests/contract/help-main.txt"; exit 1; }
diff -u tests/contract/help-run.txt <(.blood/release/fasttest run --help) \
  || { echo "FAIL: run --help drifted from tests/contract/help-run.txt"; exit 1; }
diff -u tests/contract/help-verify.txt <(.blood/release/fasttest verify --help) \
  || { echo "FAIL: verify --help drifted from tests/contract/help-verify.txt"; exit 1; }

echo "== MCP contract conformance (raw + node SDK)"
python3 tests/contract/mcp_raw_client.py .blood/release/fasttest
node tests/contract/mcp_node_client.mjs .blood/release/fasttest

echo "OK"
