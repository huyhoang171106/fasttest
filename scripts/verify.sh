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

echo "== boundaries"
if rg -n 'use crate::(exec|store|select)|fasttest_(exec|store)::' crates/fasttest/src/cli crates/fasttest/src/mcp; then
  echo "FAIL: cli/mcp must call only service (ARCHITECTURE §1)"; exit 1
fi
echo "== fmt";    igl fmt --check
echo "== clippy"; igl clippy --all-targets -- -D warnings
echo "== test";   igl test
echo "OK"
