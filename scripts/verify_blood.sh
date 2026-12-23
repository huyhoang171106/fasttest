#!/usr/bin/env bash
# Blood workspace verification gate (mirrors scripts/verify.sh for the Blood migration).
set -euo pipefail
cd "$(dirname "$0")/.."

export PATH="/home/hoang/.blood/bin:$PATH"
export TMPDIR="${TMPDIR:-/tmp}"
if [[ ! -d "$TMPDIR" ]]; then
  export TMPDIR="/tmp"
fi

echo "== trim-2 is unchanged"
(cd trim-2 && fd -t f -x sha256sum {} | LC_ALL=C sort -k2) | diff -u docs/engineering/trim-2.sha256 - \
  || { echo "FAIL: trim-2/ was modified"; exit 1; }

if [[ ! -f workspace.blood ]]; then
  echo "FAIL: workspace.blood missing"; exit 1
fi

echo "== package.lock present (supply-chain gate G4)"
if [[ ! -f package.lock ]]; then
  echo "FAIL: package.lock missing (run blood pkg lock)"; exit 1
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

echo "== binary smoke"
.blood/release/fasttest --help >/dev/null

echo "OK"
