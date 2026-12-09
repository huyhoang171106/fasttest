#!/usr/bin/env bash
# VAL-SELECT-016 bench: full vs --affected wall time, selected-vs-total
# test counts, and direct selection/tree-hash overhead, on 2 local
# fixture repos committed under benches/selection/fixtures/:
#   cargo-ws    cargo workspace core <- mid <- app, plus unrelated
#               `other` (11 tests; a core touch selects 7)
#   vitest-app  6 test files / 13 tests (a math.mjs touch selects the
#               3 tests in test/math.test.mjs via `vitest related`)
#
# Usage: benches/selection/run-bench.sh [path-to-fasttest-binary]
# Env:   BENCH_N        timed runs per series (default 5)
#        FASTTEST_BIN   binary path (else $1, else a built binary, else
#                       `igl build` / `cargo build` is run)
#        BENCH_KEEP_WORK=1  keep the temp work dir (printed at exit)
#
# The fixtures are COPIED to a temp dir and git-init'd there; the
# committed fixtures stay clean (no target/, node_modules/, Cargo.lock,
# or .git ever lands in them). Per repo the script:
#   1. baseline `run` (the warmup; also the verified baseline selection
#      diffs against),
#   2. appends a harmless comment to one source file (the change under
#      test),
#   3. times `plan` N times  -> selection + tree-hash overhead (plan
#      spawns no tests, S2),
#   4. times `run --affected` N times -> selected test count from the
#      last run's totals,
#   5. times plain `run` N times -> total test count from totals,
#   6. one /usr/bin/time -v run per mode for peak RSS (if available).
# Order matters: a passing FULL run re-baselines (it is verified), so
# the affected series must run BEFORE the full series; affected passes
# exit 7 unverified and never re-baseline, so step 4 is repeatable.
# Output lines are grep-able: RAW / ROW / COUNT / RSS / SUMMARY_BYTES.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
N="${BENCH_N:-5}"
WORK="$(mktemp -d)"
if [[ "${BENCH_KEEP_WORK:-}" == "1" ]]; then
  echo "WORK=$WORK (kept)"
else
  trap 'rm -rf "$WORK"' EXIT
fi

FT_BIN="${1:-${FASTTEST_BIN:-}}"
if [[ -z "$FT_BIN" ]]; then
  for cand in "$REPO_ROOT/target/debug/fasttest" "$REPO_ROOT/.igel/target/debug/fasttest"; do
    [[ -x "$cand" ]] && FT_BIN="$cand" && break
  done
fi
if [[ -z "$FT_BIN" ]]; then
  echo "no fasttest binary found; building (igl, fallback cargo)..." >&2
  if (cd "$REPO_ROOT" && igl build >/dev/null 2>&1); then
    FT_BIN="$REPO_ROOT/.igel/target/debug/fasttest"
  else
    (cd "$REPO_ROOT" && cargo build >/dev/null)
    FT_BIN="$REPO_ROOT/target/debug/fasttest"
  fi
fi
[[ -x "$FT_BIN" ]] || { echo "FAIL: fasttest binary not executable: $FT_BIN" >&2; exit 1; }

echo "fasttest=$FT_BIN"
"$FT_BIN" --version 2>/dev/null || true
echo "host=$(uname -srpo) cpu=$(nproc) commit=$(git -C "$REPO_ROOT" rev-parse --short HEAD 2>/dev/null || echo unknown)"
cargo --version 2>/dev/null | sed 's/^/cargo=/'
node --version 2>/dev/null | sed 's/^/node=/'
[[ -d "$SCRIPT_DIR/fixtures/vitest-app/node_modules" ]] && echo "note: vitest from fixture copy" || true

# median + p90 (nearest-rank) of N seconds passed as arguments.
stats() {
  python3 -c '
import statistics, sys
orig = [float(x) for x in sys.argv[1:]]
vals = sorted(orig)
n = len(vals)
p90 = vals[max(0, int(-(-n * 90 // 100)) - 1)]
print(f"median={statistics.median(vals):.3f} p90={p90:.3f} n={n} raw=[{", ".join(f"{v:.3f}" for v in orig)}]")
' "$@"
}

# Sum of all totals fields in a run --json envelope file = tests run.
total_tests() {
  python3 -c '
import json, sys
d = json.load(open(sys.argv[1]))
t = d["data"]["totals"]
print(sum(int(t.get(k, 0)) for k in ("passed","failed","errored","skipped","xfailed","xpassed","timeout","not_run")))
' "$1"
}

scope_kind() {
  python3 -c '
import json, sys
d = json.load(open(sys.argv[1]))
print(d["data"].get("scope", {}).get("kind") or d.get("status", {}).get("scope", {}).get("kind", "?"))
' "$1"
}

# time_series <repo-label> <mode> <workdir> <outfile> <cmd...>
# Runs the command N times, printing RAW + ROW lines. Times are wall
# seconds around the whole fasttest invocation. Non-zero exits are
# expected for affected passes (7) and recorded, not fatal.
time_series() {
  local label="$1" mode="$2" dir="$3" outfile="$4"
  shift 4
  local times=() i start end code
  for ((i = 1; i <= N; i++)); do
    start="$(date +%s%N)"
    code=0
    (cd "$dir" && "$@" >"$outfile" 2>"$WORK/last-stderr.txt") || code=$?
    end="$(date +%s%N)"
    times+=("$(( (end - start) / 1000000 ))")
    echo "RAW repo=$label mode=$mode run=${i} ms=${times[-1]} exit=$code"
  done
  # times are milliseconds; convert to seconds for stats
  local secs=()
  for t in "${times[@]}"; do secs+=("$(python3 -c "print($t / 1000)")"); done
  echo "ROW repo=$label mode=$mode $(stats "${secs[@]}")"
}

rss_once() {
  # rss_once <label> <mode> <dir> <cmd...>
  local label="$1" mode="$2" dir="$3"
  shift 3
  if [[ -x /usr/bin/time ]]; then
    (cd "$dir" && /usr/bin/time -v "$@" >"$WORK/rss-out.json" 2>"$WORK/rss-err.txt") \
      || true
    local rss
    rss="$(awk '/Maximum resident set size/ {print $NF}' "$WORK/rss-err.txt" || true)"
    [[ -n "$rss" ]] && echo "RSS repo=$label mode=$mode peak_kib=$rss"
  fi
}

git_fixture() {
  local dir="$1"
  git -C "$dir" init -q
  git -C "$dir" config user.email bench@example.invalid
  git -C "$dir" config user.name bench
  git -C "$dir" add -A
  git -C "$dir" commit -qm fixture
}

summary_bytes() {
  # summary_bytes <label> <mode> <file>
  echo "SUMMARY_BYTES repo=$1 mode=$2 bytes=$(wc -c <"$3")"
}

### A. cargo workspace fixture #########################################
CARGO_DIR="$WORK/cargo-ws"
cp -R "$SCRIPT_DIR/fixtures/cargo-ws" "$CARGO_DIR"
(cd "$CARGO_DIR" && cargo generate-lockfile -q)
git_fixture "$CARGO_DIR"
CSTATE="$WORK/state-cargo"

baseline_code=0
(cd "$CARGO_DIR" && "$FT_BIN" run --state-dir "$CSTATE" --runner cargo --json >"$WORK/cargo-baseline.json" 2>"$WORK/cargo-baseline.err") || baseline_code=$?
[[ "$baseline_code" == "0" ]] || { echo "FAIL: cargo baseline exit=$baseline_code" >&2; cat "$WORK/cargo-baseline.err" >&2; exit 1; }
echo "COUNT repo=cargo-ws mode=baseline tests=$(total_tests "$WORK/cargo-baseline.json")"

printf '// bench touch\n' >>"$CARGO_DIR/core/src/lib.rs"

time_series cargo-ws plan_overhead "$CARGO_DIR" "$WORK/cargo-plan.json" \
  "$FT_BIN" plan --state-dir "$CSTATE" --runner cargo --json
[[ "$(scope_kind "$WORK/cargo-plan.json")" == "affected" ]] \
  || { echo "FAIL: cargo plan scope=$(scope_kind "$WORK/cargo-plan.json"), want affected" >&2; exit 1; }

time_series cargo-ws affected "$CARGO_DIR" "$WORK/cargo-affected.json" \
  "$FT_BIN" run --state-dir "$CSTATE" --runner cargo --affected --json
[[ "$(scope_kind "$WORK/cargo-affected.json")" == "affected" ]] \
  || { echo "FAIL: cargo affected scope=$(scope_kind "$WORK/cargo-affected.json")" >&2; exit 1; }
AFFECTED_TESTS_CARGO="$(total_tests "$WORK/cargo-affected.json")"
summary_bytes cargo-ws affected "$WORK/cargo-affected.json"

time_series cargo-ws full "$CARGO_DIR" "$WORK/cargo-full.json" \
  "$FT_BIN" run --state-dir "$CSTATE" --runner cargo --json
FULL_TESTS_CARGO="$(total_tests "$WORK/cargo-full.json")"
summary_bytes cargo-ws full "$WORK/cargo-full.json"
echo "COUNT repo=cargo-ws selected=$AFFECTED_TESTS_CARGO total=$FULL_TESTS_CARGO"

rss_once cargo-ws affected "$CARGO_DIR" \
  "$FT_BIN" run --state-dir "$CSTATE" --runner cargo --affected --json
rss_once cargo-ws full "$CARGO_DIR" \
  "$FT_BIN" run --state-dir "$CSTATE" --runner cargo --json

### B. vitest fixture #################################################
VITEST_DIR="$WORK/vitest-app"
cp -R "$SCRIPT_DIR/fixtures/vitest-app" "$VITEST_DIR"
(cd "$VITEST_DIR" && npm install --no-audit --no-fund >/dev/null)
VSTATE="$WORK/state-vitest"
git_fixture "$VITEST_DIR"

baseline_code=0
(cd "$VITEST_DIR" && "$FT_BIN" run --state-dir "$VSTATE" --runner vitest --json >"$WORK/vitest-baseline.json" 2>"$WORK/vitest-baseline.err") || baseline_code=$?
[[ "$baseline_code" == "0" ]] || { echo "FAIL: vitest baseline exit=$baseline_code" >&2; cat "$WORK/vitest-baseline.err" >&2; exit 1; }
echo "COUNT repo=vitest-app mode=baseline tests=$(total_tests "$WORK/vitest-baseline.json")"

printf '// bench touch\n' >>"$VITEST_DIR/src/math.mjs"

time_series vitest-app plan_overhead "$VITEST_DIR" "$WORK/vitest-plan.json" \
  "$FT_BIN" plan --state-dir "$VSTATE" --runner vitest --json
[[ "$(scope_kind "$WORK/vitest-plan.json")" == "affected" ]] \
  || { echo "FAIL: vitest plan scope=$(scope_kind "$WORK/vitest-plan.json"), want affected" >&2; exit 1; }

time_series vitest-app affected "$VITEST_DIR" "$WORK/vitest-affected.json" \
  "$FT_BIN" run --state-dir "$VSTATE" --runner vitest --affected --json
[[ "$(scope_kind "$WORK/vitest-affected.json")" == "affected" ]] \
  || { echo "FAIL: vitest affected scope=$(scope_kind "$WORK/vitest-affected.json")" >&2; exit 1; }
AFFECTED_TESTS_VITEST="$(total_tests "$WORK/vitest-affected.json")"
summary_bytes vitest-app affected "$WORK/vitest-affected.json"

time_series vitest-app full "$VITEST_DIR" "$WORK/vitest-full.json" \
  "$FT_BIN" run --state-dir "$VSTATE" --runner vitest --json
FULL_TESTS_VITEST="$(total_tests "$WORK/vitest-full.json")"
summary_bytes vitest-app full "$WORK/vitest-full.json"
echo "COUNT repo=vitest-app selected=$AFFECTED_TESTS_VITEST total=$FULL_TESTS_VITEST"

rss_once vitest-app affected "$VITEST_DIR" \
  "$FT_BIN" run --state-dir "$VSTATE" --runner vitest --affected --json
rss_once vitest-app full "$VITEST_DIR" \
  "$FT_BIN" run --state-dir "$VSTATE" --runner vitest --json

echo "DONE bench_n=$N work=$WORK"
