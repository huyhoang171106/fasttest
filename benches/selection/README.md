# Selection bench (VAL-SELECT-016)

Reproducible full-vs-affected measurement for safe selection
(ADR-009), replacing the earlier `/tmp`-only measurement. Fixtures
and script are committed here; `docs/verification/bench.md` records
the numbers from a run of this script.

## Run it

```sh
igl build   # or: cargo build
benches/selection/run-bench.sh            # uses target/debug/fasttest or .igel/target/debug/fasttest
BENCH_N=5 benches/selection/run-bench.sh path/to/fasttest
```

Requirements: `cargo`, `node`+`npm` (vitest is installed fixture-locally
into the script's temp copy from the npm cache/registry; vitest 5.1.2
is pinned in `fixtures/vitest-app/package.json`), `python3`, `git`.
`/usr/bin/time -v` is used opportunistically for peak RSS.

Env: `BENCH_N` (timed runs per series, default 5), `FASTTEST_BIN`,
`BENCH_KEEP_WORK=1` (keep the temp work dir).

## What it measures

Per repo, after one baseline (warmup) `run` and a one-line comment
touch to a single source file:

- `plan_overhead`: N× `fasttest plan` — the plan spawns no tests
  (S2), so this is the direct selection + tree-hash + baseline-diff
  overhead.
- `affected`: N× `fasttest run --affected` — wall time and the
  selected test count (sum of `data.totals` in the JSON envelope).
- `full`: N× `fasttest run` — wall time and the total test count.
- `RSS`: one `/usr/bin/time -v` run per mode, peak RSS KiB.
- `SUMMARY_BYTES`: `--json` envelope byte length of the last run.

Fixtures: `cargo-ws` is a 4-crate workspace (core <- mid <- app,
plus unrelated `other`; 11 tests total, touching `core` selects the
7 tests in core+mid+app). `vitest-app` has 6 test files / 13 tests
(touching `src/math.mjs` selects the 3 tests in
`test/math.test.mjs` via `vitest related`).

Ordering caveat (also in the script): the affected series runs
BEFORE the full series, because a passing full run is verified and
re-baselines the tree hash; affected passes exit 7 unverified and
never re-baseline, so the affected series is repeatable against the
same baseline. The script asserts the plan/affected scope kind is
`affected` and fails loudly otherwise.

The script copies fixtures to a temp dir and `git init`s them there,
so no `target/`, `node_modules/`, `Cargo.lock`, or `.git` ever lands
in the committed fixtures.
