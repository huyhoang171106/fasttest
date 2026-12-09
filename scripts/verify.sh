#!/usr/bin/env bash
# Repository verification gate. See docs/verification/VERIFICATION.md.
set -euo pipefail
cd "$(dirname "$0")/.."

echo "== trim-2 is unchanged"
# LC_ALL=C: byte order must not depend on the host locale (en_US collates
# LICENSE-go after go.mod; C collates it first). The checksum file is
# stored in LC_ALL=C order.
(cd trim-2 && fd -t f -x sha256sum {} | LC_ALL=C sort -k2) | diff -u docs/engineering/trim-2.sha256 - \
  || { echo "FAIL: trim-2/ was modified"; exit 1; }

if [[ ! -f Cargo.toml ]]; then
  echo "FAIL: Cargo.toml missing (P0 scaffold not created yet)"; exit 1
fi

echo "== Cargo.lock committed (T13 supply-chain gate, G4)"
if [[ ! -f Cargo.lock ]]; then
  echo "FAIL: Cargo.lock missing (dependency versions must be pinned and committed)"; exit 1
fi
if ! git ls-files --error-unmatch Cargo.lock >/dev/null 2>&1; then
  echo "FAIL: Cargo.lock is not tracked by git"; exit 1
fi

echo "== boundaries"
# R4-C1: the gate points at the bin crate's real dirs, a missing dir is a
# hard failure (never a silent pass), and a self-test proves the gate bites.
for dir in crates/fasttest/src/cli crates/fasttest/src/mcp; do
  if [[ ! -d $dir ]]; then
    echo "FAIL: boundary dir missing: $dir"; exit 1
  fi
done
check_boundaries() {
  rg -n 'use crate::(exec|store|select)|fasttest_(exec|store)::' "$@"
}
boundary_tmp="$(mktemp -d)"
trap 'rm -rf "$boundary_tmp"' EXIT
mkdir -p "$boundary_tmp/cli" "$boundary_tmp/mcp"
printf 'use fasttest_store::x;\n' > "$boundary_tmp/cli/mod.rs"
if ! check_boundaries "$boundary_tmp/cli" "$boundary_tmp/mcp" >/dev/null; then
  echo "FAIL: boundary gate self-test (seeded violation not detected)"; exit 1
fi
printf '' > "$boundary_tmp/cli/mod.rs"
if check_boundaries "$boundary_tmp/cli" "$boundary_tmp/mcp" >/dev/null; then
  echo "FAIL: boundary gate self-test (clean tree flagged)"; exit 1
fi
rm -rf "$boundary_tmp"
trap - EXIT
if check_boundaries crates/fasttest/src/cli crates/fasttest/src/mcp; then
  echo "FAIL: cli/mcp must call only service (ARCHITECTURE §1)"; exit 1
fi
echo "== fmt";    igl fmt --check
echo "== clippy"; igl clippy --all-targets -- -D warnings
# --test-jobs 4: measured 2026-12-10 (docs/verification/bench.md, ADR-023):
# serial execution median ~39s vs --test-jobs 4 median ~17.5s over repeated
# full-suite passes incl. fasttest-exec/fasttest-store/cli_contract.
# Per-binary process semantics are kept (--schedule tests was not adopted).
echo "== test";   igl test --test-jobs 4
echo "OK"
