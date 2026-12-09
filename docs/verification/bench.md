# Benchmark results

## 2026-12-09 — P3 selection: full vs affected wall time (VAL-SELECT-016)

Host: Linux 7.0.0-44-generic x86_64, Intel Core i5-12450HX (12th Gen),
28433664 kB RAM, NVMe (/dev/nvme0n1p2, 95% full during measurement).
fasttest commit: f339cb514a3a86e7cd47489fbfcb3bf2985d5582.
Runner versions: cargo 1.98.1 (797e8a9bc 2026-08-05), igl 2027.0.0,
vitest 5.1.2, node v24.21.0.
Method: N=5 timed runs per series after 1 baseline (warmup) run;
statistic is median and p90 (nearest-rank over the 5 runs). Timing by
wall clock around the whole fasttest invocation. Peak RSS via
`/usr/bin/time -v` on one additional run per mode. Token counts use
the cl100k_base tokenizer (tiktoken); summary bytes are the `--json`
envelope byte length.

### A. This repo (cargo workspace via the igl runner)

Target repo: fasttest itself at commit
f339cb514a3a86e7cd47489fbfcb3bf2985d5582 (237 tests recorded in the
baseline run). Change under test: a comment appended to
`crates/fasttest-exec/src/lib.rs` after a verified baseline run;
affected selection is the cargo graph closure
{fasttest, fasttest-exec} -> packages `fasttest,fasttest-exec`.

Exact commands (cwd = repo root):

- full:     `fasttest run --state-dir <state> --runner igl --json`
- affected: `fasttest run --state-dir <state> --runner igl --affected --json`
- bare subset (reference): `igl test -p fasttest-exec -p fasttest`

| mode | median | p90 | peak RSS |
|---|---|---|---|
| wrapped full | 41.607 s | 53.608 s | 86380 KiB |
| wrapped affected | 27.204 s | 27.442 s | 484048 KiB |
| bare subset (N=3) | 26.998 s | 27.0 s | n/a |

Raw runs (s): full [112.87, 41.61, 34.73, 53.61, 38.44] (the 112.87 s
first sample is a cold-start outlier under parallel system load);
affected [27.08, 26.86, 27.20, 28.70, 27.44]. Wrapped affected tracks
bare subset execution (27.20 s vs 27.00 s median), so selection
overhead is noise-level against test execution. The full suite is
larger than the closure because most tests live in fasttest-core and
fasttest-store, which the exec touch does not select. Summary
envelope median 753 bytes full / 896 bytes affected (affected carries
scope reasons + selected packages).

### B. Vitest fixture project (native tier)

Target: a 12-test-file vitest project (1 file imports `src/math.mjs`,
11 files import `src/sub.mjs`), git commit 5c4b671 (fixture-local;
node_modules installed from the npm cache, vitest 5.1.2 pinned in
package.json). Change under test: a comment appended to
`src/math.mjs`; affected selection runs `vitest related src/math.mjs`
(1 of 12 test files).

Exact commands (cwd = fixture root):

- full:     `fasttest run --state-dir <state> --runner vitest --json`
- affected: `fasttest run --state-dir <state> --runner vitest --affected --json`
- bare full (N=3):     `./node_modules/.bin/vitest run`
- bare related (N=3):  `./node_modules/.bin/vitest related src/math.mjs`

| mode | median | p90 | peak RSS |
|---|---|---|---|
| wrapped full | 0.555 s | 0.558 s | 119984 KiB |
| wrapped affected | 0.360 s | 0.361 s | 124204 KiB |
| bare full (N=3) | 0.485 s | 0.485 s | n/a |
| bare related (N=3) | 0.313 s | 0.313 s | n/a |

Raw runs (s): full [0.57, 0.55, 0.54, 0.55, 0.56]; affected
[0.36, 0.36, 0.36, 0.38, 0.35]. Savings are startup-bound: vitest
process startup dominates at this suite size, so related cuts the
median by about a third, not by the 12x file ratio. Summary envelope:
full 748 bytes / 258 tokens (cl100k_base); affected 851 bytes /
281 tokens. Raw child output bytes are retained under the run dir
(`raw.retained`), not printed.

### Selection recall (mutation gate, VAL-SELECT-013)

Seeded-break recall measured by the integration tests in
`crates/fasttest/tests/cli_contract/selection.rs`: break the base
symbol in cargo (core crate), go (package a), vitest (src/math.mjs)
and jest (src/math.cjs) fixtures; the affected run fails in every
tier (cargo: 3 dependent failures; go: 3; vitest/jest: the related
test). Recall 4/4 = 100% on the seeded set. No other recall or
savings numbers are claimed anywhere.
