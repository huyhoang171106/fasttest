# P9 bench harness

`measure.py` produces the VAL-ECO-007/003/005 measurements in
`docs/verification/bench.md` (2026-12-10 P9 entry): failing-corpus
raw-vs-summary bytes on 3 local repos (cargo=self scratch copy,
generated pytest and vitest projects), bare-vs-wrapped timing,
peak RSS, RankHint sidecar overhead, and hermetic-cache spike
inputs. Full-vs-affected wall time for cargo/vitest comes from
`benches/selection/run-bench.sh` (run alongside, recorded in the
same bench.md entry).

```sh
igl build
(cd tools/fasttest-trim && go build -o fasttest-trim .)
FASTTEST_TRIM_BIN=$PWD/tools/fasttest-trim/fasttest-trim \
  python3 benches/p9/measure.py
```

Env: `FASTTEST_BIN`, `FASTTEST_TRIM_BIN`, `BENCH_N_TIMED`
(default 3), `BENCH_KEEP_WORK=1`. Output lines are grep-able
(`P9ROW ...`). The cargo=self row builds a scratch copy of this
repo (source only) so the committed tree is never mutated; the
injected failing tests exist only in that copy.
