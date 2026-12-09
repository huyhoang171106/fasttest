#!/usr/bin/env bash
# P7 Rust-tier probe (bench.md VAL-COVISO-003): does `igl coverage`
# output attribute lines to individual tests in one aggregate run?
# Reproduces the finding behind ADR-024: no — LCOV DA counts and
# llvm-cov JSON segments are suite-aggregate; per-test attribution
# needs one filtered coverage run per test (measured below: the
# filtered run DOES attribute, at ~55 MiB RSS vs ~22 MiB warm bare).
set -euo pipefail
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
mkdir -p "$d/src"
cat > "$d/Cargo.toml" <<'EOF'
[package]
name="covrs"
version="0.1.0"
edition="2021"
EOF
cat > "$d/src/lib.rs" <<'EOF'
pub fn add(a: i32, b: i32) -> i32 { a + b }
pub fn sub(a: i32, b: i32) -> i32 { a - b }
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn t_add() { assert_eq!(add(2,3),5); }
    #[test] fn t_sub() { assert_eq!(sub(5,3),2); }
}
EOF
cd "$d"
echo "== aggregate coverage (one pass, cold) =="
time igl coverage --lcov -o lcov.info >/dev/null 2>&1 || igl coverage --lcov -o lcov.info
echo "-- lcov (aggregate): DA lines carry counts, no test attribution --"
cat lcov.info
echo "== per-test filtered coverage (t_add only) =="
igl coverage t_add --lcov -o l1.info >/dev/null 2>&1 || igl coverage t_add --lcov -o l1.info
echo "-- lcov (t_add only): FNDA:1,covrs::add / FNDA:0,covrs::sub = attribution --"
rg 'FNDA|DA:' l1.info || true
echo "== warm timings (best of 3, CAS-warm; treat as lower bounds) =="
for i in 1 2 3; do /usr/bin/time -f "per-test-cov %e s %M KB" igl coverage t_add --lcov -o l1.info 2>&1 | tail -1; done
for i in 1 2 3; do /usr/bin/time -f "bare-test    %e s %M KB" igl test 2>&1 | tail -1; done
