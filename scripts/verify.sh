#!/usr/bin/env bash
# Repository verification gate (Blood workspace). See docs/verification/VERIFICATION.md.
set -euo pipefail
cd "$(dirname "$0")/.."

export PATH="/home/hoang/.blood/bin:$PATH"
export TMPDIR="${TMPDIR:-/tmp}"
if [[ ! -d "$TMPDIR" ]]; then
  export TMPDIR="/tmp"
fi

echo "== trim-2 is unchanged"
# LC_ALL=C: byte order must not depend on the host locale (en_US collates
# LICENSE-go after go.mod; C collates it first). The checksum file is
# stored in LC_ALL=C order.
(cd trim-2 && fd -t f -x sha256sum {} | LC_ALL=C sort -k2) | diff -u docs/engineering/trim-2.sha256 - \
  || { echo "FAIL: trim-2/ was modified"; exit 1; }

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
