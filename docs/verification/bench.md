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

### A. This repo (cargo workspace via the igl runner) — historical, see C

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

### B. Vitest fixture project (native tier) — historical, see C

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

### C. Committed-fixture reproduction (2026-12-09, scrutiny fix)

Rows A/B above were measured before the fixtures were committed
(the vitest fixture lived only in `/tmp`); they are historical.
This section supersedes them as the reproducible VAL-SELECT-016
evidence: fixtures and script are committed under
`benches/selection/` (`fixtures/cargo-ws`, `fixtures/vitest-app`,
`run-bench.sh`, see its README for the ordering caveat).

Host: Linux 7.0.0-44-generic x86_64, Intel Core i5-12450HX
(12th Gen, 12 CPUs), 27767 MiB RAM. fasttest: branch
`huyhoang171106/mission-trial-derive` at b73e934 plus the
include-target selection fix (the change this entry ships with),
binary built by `igl build` (`.igel/target/debug/fasttest`).
Runner versions: cargo 1.98.1 (797e8a9bc 2026-08-05), node
v24.21.0, vitest 5.1.2 (pinned in the fixture `package.json`,
installed fixture-locally by the script).

Exact command (from repo root):

    BENCH_N=5 benches/selection/run-bench.sh

Method: the script copies each fixture to a temp dir, `git init`s
it, runs one baseline `run` (warmup + verified baseline), appends a
comment to one source file, then times N=5 each of `plan`
(selection + tree-hash overhead; plan spawns no tests, S2),
`run --affected`, and plain `run`, in that order (a passing full
run re-baselines, so affected must precede full; see the script).
Statistics: median and p90 (nearest-rank) over the 5 runs; wall
clock around the whole fasttest invocation. Selected/total counts
are the sums of `data.totals` in the last affected/full `--json`
envelopes. Peak RSS: one `/usr/bin/time -v` run per mode.

cargo-ws change under test: comment appended to `core/src/lib.rs`;
affected selection is the cargo graph closure {app, core, mid}
(7 of 11 tests; `other`'s 4 tests are not selected).

| mode | median (s) | p90 (s) | selected/total tests | peak RSS |
|---|---|---|---|---|
| plan (selection+tree-hash overhead) | 0.031 | 0.031 | n/a (spawns nothing) | n/a |
| wrapped affected | 0.083 | 0.164 | 7/11 | 57652 KiB |
| wrapped full | 0.087 | 0.090 | 11/11 | 57752 KiB |

Raw runs (s): plan [0.031, 0.031, 0.027, 0.029, 0.031]; affected
[0.164, 0.085, 0.076, 0.081, 0.083] (first sample is the cold
recompile of the touched crate); full [0.090, 0.085, 0.087, 0.090,
0.086]. Summary envelope: 868 bytes affected / 743 bytes full.
At this fixture size cargo startup and compile-check dominate, so
affected and full wall times are within noise; the measured saving
is the excluded work (4 `other` tests), and the direct selection
overhead is 31 ms median.

vitest-app change under test: comment appended to `src/math.mjs`;
affected selection runs `vitest related src/math.mjs` (the 3 tests
in `test/math.test.mjs`, of 13 total across 6 test files).

| mode | median (s) | p90 (s) | selected/total tests | peak RSS |
|---|---|---|---|---|
| plan (selection+tree-hash overhead) | 0.044 | 0.047 | n/a (spawns nothing) | n/a |
| wrapped affected | 0.340 | 0.343 | 3/13 | 118036 KiB |
| wrapped full | 0.382 | 0.396 | 13/13 | 120820 KiB |

Raw runs (s): plan [0.047, 0.045, 0.041, 0.041, 0.044]; affected
[0.343, 0.340, 0.335, 0.340, 0.340]; full [0.382, 0.379, 0.390,
0.396, 0.379]. Summary envelope: 851 bytes affected / 748 bytes
full. Savings are startup-bound (vitest process startup dominates
at this suite size); direct selection overhead is 44 ms median.

### Selection recall (mutation gate, VAL-SELECT-013)

Seeded-break recall measured by the integration tests in
`crates/fasttest/tests/cli_contract/selection.rs`: break the base
symbol in cargo (core crate), go (package a), vitest (src/math.mjs)
and jest (src/math.cjs) fixtures; the affected run fails in every
tier (cargo: 3 dependent failures; go: 3; vitest/jest: the related
test). Recall 4/4 = 100% on the seeded set. Include-target recall
(scrutiny fix): breaking ONLY `core/src/helper.rs` (the literal
target of an unchanged includer's `include!`) or ONLY
`core/src/data.txt` (an `include_str!` target) forces Full with
`include_target_changed:<target>` and the affected run fails
(test `include_target_only_change_forces_full`). No other recall or
savings numbers are claimed anywhere.

## 2026-12-10 — Toolchain baseline split, native tuning, CI pin/cache (Neon ranks 0–2)

Scope: user-approved 2026-12-09 Neon-corrected plan
(`research/cargo-alts/neon-review.md` ranks 0–2; `synthesis.md` superseded
where Neon disagrees). No external linker/cache was installed
(`mold`/`sccache`/`wild`/`zccache` absent from `PATH` before and after;
Buck2/Bazel/Blaze/huacnlee-cargo untouched).

Host: Linux 7.0.0-44-generic x86_64, Intel Core i5-12450HX (12th Gen,
12 CPUs), 27 GiB RAM, NVMe (/dev/nvme0n1p2, 25 GiB free at start, 95%).
Base commit: bad73c6. Versions: igl 2027.0.0, cargo/rustc 1.98.1.

### Method (CAS isolation — one correction to the Neon recipe)

- Dual baseline confirmed live: `igl doctor` reports linking with
  built-in `hyprlnk`, line-tables-only dependency debuginfo, CAS at
  `~/.igel/cas` (9.3 GiB); the CI `cargo` path links `rust-lld`.
- **Verified experiment:** `igl --config cas.dir='<fresh>' build` does
  *not* isolate on igl 2027.0.0 — the override directory was never
  created and the global CAS served "66 cached" in 0.15 s from a
  scratch copy with no `.igel/` at all (`cas.enabled=false` via
  `--config` behaved the same). Isolation that works: a scratch copy
  with a project `Igel.toml` setting `cas.dir` to a fresh directory
  (`igl config set cas.dir <dir>`; `igl config list` shows it as the
  project layer). All "cold" rows below use that + a fresh
  `.igel/target`, one lazy scratch copy at a time (source only:
  `target/`, `.igel/`, `.git/`, `.fasttest/` excluded), `df` guard
  aborting below 10 GiB free (observed range 21–25 GiB, never approached).
- Incremental reps append a *unique* comment per rep to
  `crates/fasttest-exec/src/lib.rs` in the scratch copy (identical
  content would be a CAS hit and poison the rep, per Neon §5.5).
- `igl build --timings` Chrome trace (80 events, parsed) reports
  per-crate compile+link combined — there is no separate link phase
  event in igl 2027.0.0. Link share below is therefore *bounded*, not
  split, and no stronger claim is made.

### Baseline split (measured)

Warm no-op context (`igl build --timings`, main repo): 0.03 s,
0 compiled · 66 cached.

Cold CAS-isolated `igl build --timings` (66 compiled · 0 cached):

| rep | wall | critical chain | libsqlite3-sys build script | fasttest bin step (compile+link) |
|---|---|---|---|---|
| A | 39.53 s | 35.2 s (7 steps) | 23.79 s (60% of wall) | 5.20 s (13% of wall) |
| B | 26.28 s | 25.8 s (7 steps) | 16.32 s (62% of wall) | 4.77 s (18% of wall) |

Median of the 2 reps: 32.9 s. The A/B spread is host variance (the
single-threaded `cc` compile of the SQLite amalgamation dominates the
critical chain in both reps; every Rust unit overlaps behind it).
Cold `igl test --no-run` after rep B's build (test units + dev-deps
cold, 66 dep units CAS-warm): 60.75 s; no-op repeat 0.46 s. So a fully
cold test build is ≈87–100 s of *building*, of which the bin build is
26–40 s and the test-binary build ≈61 s, before any test executes.

Incremental unique-comment reps (warm global CAS, scratch):
`igl test --no-run` 6.01 s (rep 1, includes the first relink set) /
1.14 s / 1.11 s — median 1.14 s for exec-lib recompile + relink of all
dependent test binaries. Full `igl test` on the same reps:
79.40 s / 48.64 s / 44.53 s. Execution-only (warm binaries, isolated
CAS B): serial `igl test` 38.83 s.

Cargo path check: `cargo test --no-run` with `CARGO_INCREMENTAL=0`
and the new `[profile.dev.package."*"] debug = "line-tables-only"`
exited 0 in 11.78 s (target/ already warmed by the preceding
`cargo clippy` run; all 21 test executables built+linked via
rust-lld). This row is a correctness check of the new profile, not a
cold measurement.

### Native tuning trials (measured, scratch; full suite each run)

| mode | runs (s, all exit 0) | median |
|---|---|---|
| serial (default `test.jobs=1`) | 38.83 (exec-only), 39.86 (warm full) | ~39 s |
| `igl test --test-jobs 4` | 19.00, 17.53, 15.97 | 17.53 s |
| `igl test --test-jobs 12` | 17.00 (N=1) | 17.00 s |
| `igl test --schedule tests` | 18.62, 18.18 | 18.40 s |

`--test-jobs 4` passes the full suite repeatedly, including
`fasttest-exec` (`supervised.rs` pidfd/timeout tests),
`fasttest-store`, and `cli_contract` (which spawns nested tool runs).
Adopted: `scripts/verify.sh` now runs `igl test --test-jobs 4`
(per-binary process semantics kept). `--schedule tests` was *not*
adopted despite similar speed: it splits tests within a binary into
separate processes, a semantics change the ~0.9 s median difference
does not justify. `--test-jobs 12` (N=1) showed no further gain.

`build.feature-unification=workspace` trial (cold `-p fasttest-exec`,
fresh isolated CAS per mode): selected 5.38 s (36 compiled) vs
workspace 9.00 s (36 compiled — same unit count); warm repeats both
≈0.02 s no-op. No measured win at 4 crates (whole-workspace builds,
as in `verify.sh`, unify features either way). **Deferred, not
adopted.**

### External-tool gate verdict

Gate (pre-registered): adopt an external linker/cache only if timings
prove link ≥15% *and* ≥2 s. **Not met; nothing installed.** Evidence:
the igl trace has no link phase, so link-alone time cannot be shown
to reach the bar — the largest single bin step (compile+link
combined, an upper bound on its link share) is 4.77–5.20 s, and
relining every dependent test binary after a one-crate change totals
1.11–1.14 s end-to-end (compile included). The cold critical path is
dominated by the `libsqlite3-sys` C build script (16.3–23.8 s), which
a Rust linker cannot shorten; CI's `rust-cache` (below) is what
caches that on ephemeral runners. Revisit only if a future timing
breakdown isolates link ≥15% and ≥2 s.

### CI changes shipped with this entry (validated locally)

- `rust-toolchain.toml` pins channel `1.98.1` (+ rustfmt/clippy
  components); workflow also sets `toolchain: "1.98.1"` and asserts
  `rustc --version` = 1.98.1. No more floating `@stable`.
- All actions pinned to full 40-char SHAs (verified via `gh api`
  commit peeling, YAML parsed): `actions/checkout` v4
  `11d5960a326750d5838078e36cf38b85af677262`,
  `dtolnay/rust-toolchain` `df2a88e9fe4098bad09cb42c3dec7187f15861fc`,
  `Swatinem/rust-cache` v2.9.3
  `d1527c8f67ef9af357290475d4af4b0fab8f12e0` (LGPL-3.0 CI-only;
  fallback noted in the workflow is stock `actions/cache`).
- `CARGO_INCREMENTAL=0` in the CI job env;
  `[profile.dev.package."*"] debug = "line-tables-only"` in the
  workspace `Cargo.toml` (cargo path; igl already did this for deps).
- Local cargo equivalents pass: `cargo fmt --check` exit 0,
  `cargo clippy --all-targets -- -D warnings` exit 0. The clippy pass
  required fixing 3 pre-existing cargo-only lint sites in test code
  (`select/mod.rs` fixture `unwrap()`s, `tsc.rs` owned-comparison) —
  `igl clippy` already passed on the identical code, so the cargo CI
  path had never been green; the fixes are test-only and change no
  behavior. Workflow YAML itself cannot be executed locally; the
  step list mirrors `scripts/verify.sh` as before.

## 2026-12-10 — P7 coverage tier: precision/recall measurement, DEFER (VAL-COVISO-001..003)

Host: Linux 7.0.0-44-generic x86_64, Intel Core i5-12450HX (12th Gen,
12 CPUs), 27 GiB RAM, NVMe. fasttest commit at measurement:
ae5caa2 (the harness below is committed with this entry; the
binary changes in the same commit only add the deferred flag).
Runner versions: python 3.12.3, pytest 9.2.0, coverage.py 7.18.0,
pytest-cov 7.1.0 (scratch venv `/tmp/cov-venv` recipe in
`benches/coverage/README.md`; the system python has **no**
`coverage` module — `import coverage` fails there), igl 2027.0.0,
cargo 1.98.1.
Target corpora: (a) `benches/coverage/fixture/` — a 15-test pytest
project created for this measurement (5 modules, cross-module
`invoice` composition); (b) a throwaway 2-test Rust crate generated
by `benches/coverage/probe-rust.sh`.

Exact commands:

- `python3 -m venv /tmp/cov-venv && /tmp/cov-venv/bin/pip install coverage pytest-cov pytest`
- `/tmp/cov-venv/bin/python benches/coverage/measure.py` (injection
  harness: baseline coverage-context map, 9 seeded one-line
  breakages applied one at a time to copies, full-run ground truth)
- `bash benches/coverage/probe-rust.sh`
- shipped surface check: `fasttest plan --runner pytest --select=coverage --json`
  (Full + `coverage_tier_deferred`; see cli_contract test
  `coverage_select_opt_in_always_full`)

Pre-registered ship criteria (stated in the harness before the
first run): recall 1.0 across all seeded breakages AND aggregate
subset precision ≥ 0.50 AND capture overhead < 2×. The toy corpus
meets them; the tier is nevertheless **deferred** (decision below).

### Python prototype results (measure.py, N=20, warmup 3 discarded)

Selector: tests whose baseline context (`--cov-context=test`)
covers a changed line; lines with only the empty import-time
context force Full. Precision = selected-and-failing / selected;
breakage recall = seeded breakages caught / seeded.

| mutation | decision | truth failing | selected | precision | test recall |
|---|---|---|---|---|---|
| calc_add_sign | subset | 1 | 1 | 1.00 | 1.00 |
| textutil_shout_case | subset | 2 | 2 | 1.00 | 1.00 |
| geo_circle_pi | subset | 1 | 1 | 1.00 | 1.00 |
| logic_pass_threshold | subset | 1 | 4 | 0.25 | 1.00 |
| logic_borderline_threshold | subset | 1 | 2 | 0.50 | 1.00 |
| invoice_total_op | subset | 1 | 1 | 1.00 | 1.00 |
| calc_mul_op | subset | 2 | 2 | 1.00 | 1.00 |
| logic_pass_mark_constant | **Full-forced** (import-time line unattributed) | 1 | 0 naive | 0.07 as Full | 1.00 |
| geo_import_deleted | **Full-forced** (deleted line, positional diff over-selects) | 2 | 3 naive | 0.13 as Full | 1.00 |

- Breakage recall: **9/9 = 1.000** (7 by subset, 2 only via the
  forced-Full rules). Test recall 1.00 on every mutation.
- Subset precision: aggregate **9/13 = 0.692**, mean 0.821, worst
  case **0.25** (a branch line executed by 4 tests, 1 failing).
- Map capture (bare vs `--cov-context=test` full run, median/p90):
  bare 0.1377 s / 0.1429 s; capture 0.2197 s / 0.2239 s;
  overhead **1.60×**. Peak RSS (`/usr/bin/time -v`, one run each):
  bare 31,568 KiB, capture 38,904 KiB. Raw-vs-summary bytes: n/a
  (this measures selection quality + capture cost, not output
  distillation; no summary is produced by the prototype).

### Rust probe results (probe-rust.sh)

- Cold first aggregate run: `igl coverage --lcov` on the 2-test
  crate took 4.13 s wall (instrumented build included).
- Aggregate LCOV/llvm-cov JSON: per-file line counts and function
  counts only — **no per-test→line attribution in one pass**.
- Filtered run (`igl coverage t_add --lcov`) does attribute
  (`FNDA:1,covrs::add` / `FNDA:0,covrs::sub`), so a Rust map needs
  **one filtered coverage run per test** (O(tests) capture runs,
  each with llvm-cov export/merge). Warm (CAS) timings are lower
  bounds only: per-test coverage 55,544 KiB peak RSS vs bare
  `igl test` 22,456 KiB (≈2.5×) on this 2-test crate.

### Decision: DEFERRED (ADR-024)

Ship only the opt-in surface: `--select=coverage` on `run`/`plan`
always Full with reason `coverage_tier_deferred`, no map read,
never default, no config key. Rationale: (1) per-test contexts
need pytest-cov, a per-repo dependency absent here — the tier
would be inert/Full without it; (2) the only map source today is
coverage.py's internal SQLite format, or fasttest must self-capture
with an extra instrumented run (1.60× measured) plus ADR-021
injection collisions; (3) recall 9/9 on a 15-test toy where every
line is asserted does not transfer — the toy already needed two
forced-Full rules, and subprocess/uncovered-line/shared-state
hazards are unmeasured, while ADR-009 forbids skipping on doubt;
(4) Rust has no one-pass attribution (O(tests) capture). Revisit
criteria are recorded in ADR-024.

## 2026-12-10 — P8 cgroup isolation: overhead, kill efficacy, fallback (VAL-COVISO-004..006)

Host: Linux 7.0.0-44-generic x86_64, Intel Core i5-12450HX (12th Gen),
28433664 kB RAM. fasttest commit: measured on the working tree over
bcce45f (the P8 change itself, this commit).
Runner versions: python 3.12.3, pytest 9.1.1, systemd 255
(255.4-1ubuntu8.19; `systemctl --user is-system-running` => running,
unified cgroup v2).
Target: a 2-test pytest fixture created by the harness
(`benches/cgroup/measure.py`, temp git repo) — the scope-creation
overhead is runner-independent and this isolates it.

Exact commands:

- `python3 benches/cgroup/measure.py` (N=9 runs per mode after 1
  warmup per mode; `-k test_a or test_b` filtered scope, identical
  in both modes; wall clock around the whole fasttest invocation;
  peak RSS via `/usr/bin/time -v`, one run per mode; envelope
  bytes are the `--json` byte length).
- Limit-enforcement probe (manual, same host):
  `systemd-run --user --quiet --scope --property=MemoryMax=64M`
  (+/- `--property=MemorySwapMax=0`) wrapping a python process that
  touches 512 MiB.

### Results

| mode | median | p90 | peak RSS | envelope median |
|---|---|---|---|---|
| `--isolate none` | 0.3439 s | 0.3782 s | 35,792 KiB | 752 B |
| `--isolate=cgroup` | 0.3541 s | 0.3832 s | 35,792 KiB | 752 B |

Raw walls (s): none [0.378, 0.343, 0.349, 0.348, 0.343, 0.344,
0.344, 0.345, 0.336]; cgroup [0.352, 0.366, 0.371, 0.354, 0.345,
0.353, 0.354, 0.359, 0.383]. Scope overhead: **+0.0102 s median
(+2.9%)**, within noise at p90; no RSS or envelope change.

- Limits read back inside the scope cgroup from the child itself:
  `memory.max = 8589934592` (8G), `cpu.max = 400000 100000` (400%).
- Limit enforcement: touching 512 MiB under `MemoryMax=64M` alone
  **completed** (kernel reclaimed anon pages to swap at the limit;
  `memory.events max` fired 4,789 times, `oom_kill 0`, resident
  ~64 MiB). With `MemorySwapMax=0` the same allocation was
  OOM-killed inside the cgroup (exit 137, "Killed"). The shipped
  defaults therefore pair `MemoryMax` with `MemorySwapMax=0`
  (hard bound). The exec-level regression test
  (`cgroup_memory_limit_enforced`, 64M vs 512 MiB) asserts the
  child never reports success.
- Kill efficacy: a `setsid` escapee (`sleep 60`, own session)
  spawned by a hanging test was dead when the binary exited after
  a 5 s timeout (exit 4, wall 5.33 s, `orphans_killed` warning in
  the envelope); the same daemon scenario at the exec level
  (`cgroup_timeout_kills_setsid_escapee_with_limits`,
  `cgroup_clean_exit_kills_daemon`) passes, and a clean exit under
  isolation kills leftovers that survive without the flag.
- Honest degradation: with `PATH` stripped of `systemd-run` the
  run exits 3 `spawn_failed` ("cgroup isolation unavailable:
  systemd-run not found on PATH ...; the run was not started
  unisolated") — no child output, no verdict. `doctor` reports
  the same preflight as its `cgroup_isolation` check.

### Decision: SHIPPED (ADR-025)

Overhead is ~10 ms/run and the guarantee (whole-cgroup kill incl.
escapees) is the one the process group cannot give; where
systemd-user is absent the feature degrades to a structured
exit 3 instead of a silent no-op, so shipping the opt-in flag
cannot produce a false verdict. Resolves OPEN U4.

## 2026-12-10 — P9 ecosystem: 3-repo failing corpus, sidecar overhead, cache spike, release size (VAL-ECO-001..008)

Host: Linux 7.0.0-44-generic x86_64, Intel Core i5-12450HX (12th Gen,
12 CPUs), 27 GiB RAM, NVMe (/dev/nvme0n1p2, 21 GiB free of 468 GiB).
fasttest commit at measurement: d97e885 (P8) plus the P9 change
itself; binary `.igel/target/debug/fasttest` (igl build).
Runner versions: cargo 1.98.1 (797e8a9bc 2026-08-05), pytest 9.1.1,
vitest 5.1.2 (pinned in the generated project, fixture-local
`npm install`), node v24.21.0, go 1.27.1.
Harness: `benches/p9/measure.py` (committed; emits `P9ROW` lines).
Exact command:

    FASTTEST_TRIM_BIN=$PWD/tools/fasttest-trim/fasttest-trim python3 benches/p9/measure.py

Method: N timed runs = 3 per series (median + p90 nearest-rank);
corpus rows are single runs per failure count (the first cargo row
includes the fresh-copy target build). Tokens use cl100k_base
(tiktoken) over the `--json` envelope text. Peak RSS via
`/usr/bin/time -v`, one run per repo at 100 failures. Raw bytes are
`data.raw.stdout_bytes + stderr_bytes` from the envelope.

### Failing corpus: raw bytes vs summary bytes (1 / 10 / 100 failures)

Injection: cargo=self = scratch copy of this repo (source only,
git-init'd) with one injected test file
(`crates/fasttest-core/tests/p9_bench_injected.rs`, N tests
`assert!(false, "p9bench failure <i> <padding>")`, distinct
messages), run as `fasttest run --runner cargo -- --test
p9_bench_injected`. pytest/vitest = generated 100-test temp
projects; the first N tests fail with distinct messages
(pytest: `assert False, "p9bench failure <i> ..."`; vitest:
`expect(<i>+1000).toBe(<i>)`), the rest pass.

| repo | failures | raw bytes | summary bytes | summary tokens | raw/summary |
|---|---|---|---|---|---|
| cargo-self | 1 | 63,228 | 1,596 | 507 | 39.6x |
| cargo-self | 10 | 64,883 | 3,784 | 1,270 | 17.1x |
| cargo-self | 100 | 98,146 | 4,049 | 1,609 | 24.2x |
| pytest | 1 | 1,330 | 1,430 | 440 | 0.9x |
| pytest | 10 | 5,954 | 3,762 | 1,169 | 1.6x |
| pytest | 100 | 52,551 | 4,091 | 1,661 | 12.8x |
| vitest | 1 | 2,646 | 1,407 | 484 | 1.9x |
| vitest | 100 | 57,777 | 4,094 | 1,619 | 14.1x |

(vitest 10 failures: raw 7,583 B, summary 3,732 B / 1,301 tokens,
2.0x.) Summaries stay within the 4096 B budget at every count
(the 100-failure rows are at the cap by design: more groups are
counted in `truncated`, never printed). Honest reading: at 1
failure the summary can exceed the raw output (envelope fields
cost more than one short traceback); the distillation win grows
with failure count and output verbosity, reaching 12.8–24.2x
bytes at 100 injected failures on these corpora. No other ratio
is claimed anywhere.

### Bare vs wrapped wall time (100 failures, N=3)

| repo | bare median | wrapped median | wrapped peak RSS |
|---|---|---|---|
| cargo-self (`cargo test --test p9_bench_injected`) | 0.063 s | 3.570 s | 43,768 KiB |
| pytest (`pytest -q`) | 0.391 s | 3.541 s | 37,268 KiB |
| vitest (`vitest run`) | 0.327 s | 3.385 s | 124,396 KiB |

Bare cargo is measured after the wrapped runs built the test
binary (0.063 s is execution-only). The wrapped overhead grows
with failure count: an isolation probe on the pytest corpus
(0/10/100 failures, N=3, same 100 tests) measured wrapped-minus-
bare deltas of ~0.21 s / ~0.51 s / ~3.13 s, i.e. roughly 30 ms
per additional failure group on the fasttest side. Cause is
**[H] hypothesis, not profiled** (finalize-side annotation /
group persistence path); it is recorded as a follow-up issue in
PROGRESS, not fixed in P9 (out of scope, and no verdict depends
on it). It does not affect the raw-vs-summary byte results
above, but it bounds any "wrapper is free" claim: none is made.

### Full vs --affected (selection script rerun, BENCH_N=3)

`BENCH_N=3 benches/selection/run-bench.sh .igel/target/debug/fasttest`
(same method as section C above; recall for these tiers is the
100% seeded-breakage gate recorded there — savings are quoted
only alongside it):

| repo fixture | plan overhead median | affected median | full median | selected/total |
|---|---|---|---|---|
| cargo-ws | 0.029 s | 0.106 s | 0.106 s | 7/11 |
| vitest-app | 0.042 s | 0.387 s | 0.430 s | 3/13 |

At fixture sizes both are startup-bound (affected ≈ full within
noise for cargo; vitest saves ~10%). Peak RSS: cargo-ws
57,788 KiB affected / 57,556 KiB full; vitest-app 119,052 /
119,524 KiB. pytest has no --affected tier: measured
`run --affected` on the 100-failure pytest corpus resolves to
Full (median 3.601 s ≈ full repeat 3.572 s) — correctly no
skipping without a tier.

### RankHint sidecar overhead (VAL-ECO-003)

Direct invocation of `tools/fasttest-trim` (100 synthetic
items, N=20 after 3 warmups): median 0.0110 s, p90 0.0116 s.
End-to-end through fasttest on the 100-failure pytest corpus
(real group texts): wrapped median 3.541 s without hint vs
3.817 s with `--rank-hint` (+0.28 s median, N=3; scoring long
texts dominates the synthetic figure). Both are far inside the
2 s sidecar timeout, the timeout itself is enforced by the
caller, and the overhead is paid only when the opt-in is used.
Ship verdict relies on the contract tests (permutation/subset
accepted; invented/duplicate/slow/oversize/crash doubles fall
back deterministically), not on a ranking-quality claim: none
is measured or made. See ADR-026.

### Hermetic cache spike: DEFERRED (VAL-ECO-005, ADR-018/026)

Measured inputs: identical-repeat pytest-100 median 3.572 s (the
most a perfect cache could save per repeat run on this corpus,
and most of that is fasttest finalize, see above); `plan`
(tree-hash/selection) overhead on the same repo median 0.122 s.
No shipped adapter proves input completeness today: cargo/igl/
pytest/vitest runs are re-executed and observed, which is what
V1 verifies; a hit could never satisfy `verify` without a new
`--trust-cache` contract surface, and no hit-rate data exists
for any real repo. nextest archives exist upstream but fasttest
does not consume them (versioned format; needs its own ADR-021
capture work). **Decision: defer.** No cross-run result caching
ships; revisit when an adapter emits a content-addressed,
input-complete archive AND hit rates are measured on a real repo.

### OTLP sink: DEFERRED (VAL-ECO-002, ADR-026)

`which otelcol` on this host: absent — there is no local
collector to validate an OTLP payload against, and OTLP
(protobuf) is not in the STANDARDS §2.4 pre-approved dependency
set. The shipped JSONL sink carries the same contracted fields
(status, verdict, totals, fingerprints, durations) per run in a
line format a collector-side translator can ingest.
**Decision: defer OTLP; ship JSONL only.** `--format otlp` is a
usage error (exit 2), never a partial sink.

### Release binary size (G4, VAL-ECO-008)

`igl build --release` (66 compiled, 53.44 s wall):
unstripped 13,482,616 B (12.86 MiB); stripped copy 7,637,232 B
(7.28 MiB) — within the ≤10 MiB stripped budget in
`docs/engineering/PERFORMANCE.md` (now recorded there as
measured). `cargo deny` is absent on this host (recorded as a
known G4 gap in PROGRESS/CHANGELOG, not silently skipped);
`Cargo.lock` is committed and now gate-checked in verify.sh.


## 2026-12-10 — Wrapper overhead: bare runner vs `fasttest run`, same scope

Why: section A compared wrapped *full* (whole workspace) against a
bare *subset*, so its 41.61 s vs 27.00 s gap is a scope difference,
not wrapper cost. This entry measures the wrapper cost directly.

Host: as section C (i5-12450HX, 12 CPUs, Linux 7.0.0-44-generic).
Base: commit 7a96262. Fixtures: `benches/selection/fixtures/{cargo-ws,vitest-app}`
copied to a temp dir and `git init`ed; cargo 1.98.1, node v24.21.0,
vitest 5.1.2.

Method: `benches/overhead/ab.py`. 16 rounds; each round runs every
binary once, interleaved, so host load drifts hit all series
equally. Round 1 is warmup; statistic is the median of 15. Wall clock
around the whole process. Command: `fasttest run --state-dir <fresh>
--runner <cargo|vitest> --json` vs bare `cargo test --workspace` /
`vitest run`. Overhead = series median minus bare median.

Root cause (strace -f -e execve): `scope_key()` and `env_fingerprint()`
each spawned the tool's version probe, so every run paid it twice
(`cargo --version` ~16 ms, `vitest --version` ~60 ms of node
startup). The tree hash (`git ls-files` + sha256) then ran serially
after the probe.

Fix: compute the tool identity once per run (`RunRequest.tool_identity`,
same pattern as `manifest_snapshot`) and overlap the probe with the
tree hash. Scope-key and `env_fp` strings are byte-identical to before,
so stored baselines and flaky history stay valid. Regression test:
`selection::run_spawns_tool_version_probe_once` (fails with "spawned 2
times" on 7a96262).

| series | cargo-ws overhead | vitest-app overhead |
|---|---|---|
| debug, before (7a96262) | +55.5 ms | +111.7 ms |
| debug, probe once | +47.2 ms | +74.7 ms |
| release, probe once | +29.5 ms | +61.7 ms |
| release, probe once + overlap | +26.0 ms | +53.5 ms |

Bare medians in that pass: cargo 68.7 ms, vitest 335.7 ms. Earlier
passes on a more loaded host gave the same ordering (debug before vs
after: vitest +161.5 vs +90.5 ms, cargo +65.3 vs +57.6 ms).

Remaining overhead (release, vitest): the one version probe (~45 ms
of node startup) is most of it. The post-run orphan count reads every
`/proc/<pid>/stat` (669 processes on this host, ~5-9 ms). Both are
fixed per-run costs; they do not grow with suite size.


## 2026-12-10 — Round FINAL interleaved A/B: bare vs fasttest vs rtk vs headroom vs caveman (N=10)

Host: Linux 7.0.0-44-generic x86_64, Intel Core i5-12450HX (12th Gen, 12 CPUs), 27 GiB RAM, NVMe.
Binary: `.igel/target/release/fasttest` (release build, `igl build --release --bin fasttest`).
Competitors: `rtk` (`rtk test <cmd>`), `headroom` (`/tmp/ab-competitors/headroom_run.py`), `caveman` (`caveman shrink -- <cmd>`), `bare` (direct runner).
Harness: `/tmp/ab-competitors/ab_bench.py`, N=10 interleaved runs per scenario, token estimate `ceil(len(stdout+stderr)/4)`, cost = `med_tokens × p50_ms`.
Targets (fresh `--depth 1` clones in `/tmp/fasttest-wild`, isolated `XDG_STATE_HOME`):
- `tidwall/gjson` (`go test ./...`)
- `gorilla/mux` (`go test ./...`, + assertion fault in `mux_test.go`)
- `pytest-dev/pluggy` (`.venv/bin/pytest -q`, 229 tests, + env-var fault `PLUGGY_FAULT=1`)
- `BurntSushi/memchr` (`cargo test --lib memchr::`, + assertion fault in `src/memchr.rs`)

### Interleaved A/B Results (N=10)

| Scenario | Tool | p50 (ms) | p95 (ms) | Med Tokens | Compression vs bare | Cost (tok×ms) | False-Green |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| `gjson_full_pass` (`go test ./...`) | bare | 107.59 | 117.42 | 10 | 1.00× | 1,075.9 | 0 |
| | fasttest | 131.00 | 179.98 | **6** | **1.67×** | **786.0** | 0 |
| | rtk | 112.81 | 188.40 | 10 | 1.00× | 1,128.1 | 0 |
| | headroom | 603.11 | 648.86 | 10 | 1.00× | 6,031.1 | 0 |
| | caveman | 220.81 | 243.62 | 42 | 0.24× | 9,274.1 | 0 |
| `gjson_warm_cache` (`FASTTEST_CACHE=1`) | bare | 90.16 | 107.09 | 10 | 1.00× | 901.6 | 0 |
| | fasttest | **6.78** | **7.93** | **5** | **2.00×** | **33.9** | 0 |
| | rtk | 101.41 | 117.00 | 10 | 1.00× | 1,014.1 | 0 |
| | headroom | 496.21 | 559.92 | 10 | 1.00× | 4,962.1 | 0 |
| | caveman | 187.58 | 207.08 | 42 | 0.24× | 7,878.4 | 0 |
| `mux_full_pass` (`go test ./...`) | bare | 138.24 | 151.31 | 10 | 1.00× | 1,382.4 | 0 |
| | fasttest | 157.99 | 405.27 | **6** | **1.67×** | **948.0** | 0 |
| | rtk | 151.67 | 161.57 | 10 | 1.00× | 1,516.7 | 0 |
| | headroom | 591.74 | 809.50 | 10 | 1.00× | 5,917.4 | 0 |
| | caveman | 248.40 | 348.80 | 41 | 0.24× | 10,184.5 | 0 |
| `mux_warm_cache` (`FASTTEST_CACHE=1`) | bare | 140.51 | 183.32 | 10 | 1.00× | 1,405.1 | 0 |
| | fasttest | **7.34** | **8.62** | **5** | **2.00×** | **36.7** | 0 |
| | rtk | 154.60 | 197.46 | 10 | 1.00× | 1,546.0 | 0 |
| | headroom | 624.88 | 719.57 | 10 | 1.00× | 6,248.8 | 0 |
| | caveman | 260.77 | 307.22 | 41 | 0.24× | 10,691.4 | 0 |
| `pluggy_full_pass` (`.venv/bin/pytest -q`, 229 tests) | bare | 439.29 | 534.35 | 85 | 1.00× | 37,339.4 | 0 |
| | fasttest | 524.78 | 613.69 | **6** | **14.17×** | **3,148.7** | 0 |
| | rtk | 464.02 | 486.03 | 8 | 10.62× | 3,712.2 | 0 |
| | headroom | 949.42 | 1134.24 | 85 | 1.00× | 80,700.8 | 0 |
| | caveman | 586.95 | 623.23 | 117 | 0.73× | 68,673.6 | 0 |
| `pluggy_warm_cache` (`FASTTEST_CACHE=1`) | bare | 382.18 | 487.90 | 85 | 1.00× | 32,485.4 | 0 |
| | fasttest | **9.88** | **11.20** | **5** | **17.00×** | **49.4** | 0 |
| | rtk | 403.29 | 487.32 | 8 | 10.62× | 3,226.3 | 0 |
| | headroom | 804.32 | 928.06 | 85 | 1.00× | 68,367.0 | 0 |
| | caveman | 496.40 | 557.76 | 117 | 0.73× | 58,078.6 | 0 |
| `memchr_filtered_pass` (`cargo test --lib memchr::`, exit 7 `doctests_not_run` per ADR-007) | bare | 87.58 | 99.70 | 1381 | 1.00× | 120,950.4 | 0 |
| | fasttest | 151.53 | 165.33 | 34 | 40.62× | 5,151.9 | 0 |
| | rtk | 104.27 | 120.70 | **27** | **51.15×** | **2,815.4** | 0 |
| | headroom | 571.92 | 734.18 | 1381 | 1.00× | 789,823.6 | 0 |
| | caveman | 237.77 | 251.43 | 1422 | 0.97× | 338,103.6 | 0 |
| `memchr_warm_cache` (`FASTTEST_CACHE=1`, exit 7 `doctests_not_run` per ADR-007) | bare | 100.54 | 114.46 | 1381 | 1.00× | 138,839.7 | 0 |
| | fasttest | **43.92** | **54.90** | **5** | **276.20×** | **219.6** | 0 |
| | rtk | 104.12 | 121.62 | 27 | 51.15× | 2,811.3 | 0 |
| | headroom | 608.12 | 757.66 | 1381 | 1.00× | 839,817.3 | 0 |
| | caveman | 255.09 | 268.73 | 1422 | 0.97× | 362,741.4 | 0 |
| `mux_fault_fail` (`go test ./...`, `--expect-fail`) | bare | 314.87 | 622.41 | 39 | 1.00× | 12,279.8 | 0 |
| | fasttest | 344.48 | 640.68 | 44 | 0.89× | 15,157.1 | 0 |
| | rtk | 342.31 | 527.09 | 39 | 1.00× | 13,350.0 | 0 |
| | headroom | 740.60 | 1003.43 | 39 | 1.00× | 28,883.3 | 0 |
| | caveman | 401.64 | 524.15 | 71 | 0.55× | 28,516.1 | 0 |
| `pluggy_fault_fail` (`PLUGGY_FAULT=1 .venv/bin/pytest -q`, `--expect-fail`) | bare | 473.09 | 511.84 | 386 | 1.00× | 182,613.2 | 0 |
| | fasttest | 522.28 | 617.05 | **41** | **9.41×** | **21,413.5** | 0 |
| | rtk | 465.83 | 626.95 | 47 | 8.21× | 21,893.8 | 0 |
| | headroom | 917.73 | 1476.30 | 386 | 1.00× | 354,242.9 | 0 |
| | caveman | 592.22 | 699.57 | 418 | 0.92× | 247,547.4 | 0 |

### Fault-Injection & Zero False-Green Summary
- `mux_fault_fail` (Go assertion): 0/10 false-green; reports `mux_test.go:3246` + `fault injection mismatch: got 404 want 200`.
- `pluggy_fault_fail` (Python env-var fault under `FASTTEST_CACHE=1`): 0/10 false-green; setting `PLUGGY_FAULT=1` invalidated warm cache immediately, exited 1, and reported `testing/test_pluginmanager.py:1464` + `AssertionError: env fault triggered`.
- `memchr_fault` (Rust assertion edit under `FASTTEST_CACHE=1`): 0 false-green; editing `src/memchr.rs` invalidated warm cache immediately, exited 1, and reported `src/memchr.rs:909` + `memchr::fault_inject_tests::memchr_fault_assertion: assertion \`left == right\` failed: memchr fault injection`.

## 2026-12-11 — Warm cache-hit floor (`FASTTEST_CACHE=1`), Stage 0.4

Method: `benches/perf/warm_floor.py <release-bin>` on `/tmp/perf-corpus/synthetic` (regenerated by `benches/perf/corpus/gen.py`, which now writes a `.gitignore` so `target/` and `node_modules` stay out of the manifest walk). Each repo gets 2 priming runs, then the median of 15 warm `run --runner <eco> --json` with no file changes, then one `FASTTEST_PROFILE` trace. Floor = median `fasttest --version` (exec, dynamic link, exit).

Floor: `fasttest --version` 1.15 ms, `/bin/true` 0.57 ms.

| repo | prime exit | warm median ms | over floor ms | `hermetic_cache_hit` span µs |
|---|---|---|---|---|
| cargo-S | [0, 0] | 4.48 | 3.33 | 2482 |
| go-S | [0, 0] | 4.37 | 3.22 | 2500 |
| pytest-S | [0, 0] | 4.29 | 3.14 | 2311 |
| vitest-S | [0, 0] | 4.26 | 3.11 | 1773 |
| cargo-M | [0, 0] | 4.65 | 3.5 | 2667 |
| go-M | [0, 0] | 4.44 | 3.29 | 2732 |
| pytest-M | [0, 0] | 4.22 | 3.07 | 2733 |
| vitest-M | [0, 0] | 4.45 | 3.3 | 2166 |
| cargo-L | [0, 0] | 5.35 | 4.2 | 3665 |
| go-L | [0, 0] | 4.31 | 3.16 | 2957 |
| pytest-L | [0, 0] | 4.7 | 3.55 | 3228 |
| vitest-L | [0, 0] | 4.78 | 3.63 | 2992 |

cargo-L sub-spans (3 traces): `cache_state_dir` 0.18–0.22 ms, `cache_manifest` 1.70–2.04 ms, `cache_key` 0.13–0.14 ms, `cache_lookup` 0.38 ms. In `cache_manifest`, `git ls-files --cached --others --exclude-standard -z` alone takes 1.69 ms (median of 30, measured on its own). It is a second process spawn, kept because it matches git's ignore semantics exactly.

Result: 11/12 repos are under 5 ms, and cargo-L is at 5.35 ms. The structural floor is about 2.8 ms: exec at 1.15 ms plus the git spawn at 1.69 ms. The `warm_nochange` figures in `wall.py` (go-S 28.8 ms, cargo-S 87.1 ms) ran without `FASTTEST_CACHE`, so they measure full runner re-execution, not the cache path. Before the `.gitignore` fix, cargo-L took 97 ms because the walk hashed the 219 MB `target/`. Before vitest was reinstalled under `/tmp/ftb/va`, the vitest corpus exited 3 (`spawn_failed`).

## 2026-12-11 — Stage 2 offline corpus gate: fasttest vs rtk, headroom, caveman, tail

Method: `TMPDIR=/tmp python3 -I benches/corpus/eval_corpora.py --bin <release-bin>` (deterministic replay, 4096 B cap for fasttest; corpora and metrics in `benches/corpus/README.md`). ESR is the share of ground-truth error lines reproduced, `loc` is file:line recall, `esr/kb` is ESR per KB of output, and `fg` counts green verdicts on failing logs. TOE mypy/ruff items route through `fasttest wrap`. Commit d419222, 1529 items, 76 s with cold comparator caches.

| corpus / split | fasttest ESR | esr/kb | bytes | best other ESR | best other esr/kb | fasttest fg | max other fg |
|---|---|---|---|---|---|---|---|
| BugsInPy dev (352) | 0.768 | 1.271 | 618 | 0.826 headroom | 0.351 headroom | 0 | 0 |
| BugsInPy blind (149) | 0.749 | 1.218 | 630 | 0.872 tail | 0.339 tail | 0 | 1 rtk |
| TOE dev (149) | 0.451 | 0.350 | 1322 | 0.841 headroom | 0.166 headroom | 0 | 3 tail |
| TOE blind (47) | 0.587 | 0.459 | 1311 | 0.922 headroom | 0.173 headroom | 0 | 2 tail |
| LogChunks dev (564) | 0.338 | 0.221 | 1566 | 0.624 caveman | 0.142 tail | 0 | 158 tail |
| LogChunks blind (233) | 0.375 | 0.239 | 1609 | 0.599 caveman | 0.147 tail | 0 | 58 tail |
| LogDx dev (8) | 0.117 | 0.172 | 693 | 0.465 rtk | 0.063 tail | 0 | 1 rtk |
| LogDx blind (27) | 0.273 | 0.243 | 1154 | 0.571 tail | 0.085 tail | 0 | 6 tail |

Flaky pairs (24): precision 1.0, recall 0.75, F1 0.857.

Ratchet (fasttest dev ESR, offline gate, each round tagged `ckpt-v2-r<N>-win`): BugsInPy 0.016 → 0.637 (r1, pytest FAILURES/ERRORS text fallback) → 0.762 (r2, same-cause render collapse and test frame) → 0.768 (r3, stdout tail when stderr is blank). TOE 0.418 → 0.444 (r3, mypy/ruff routed via wrap) → 0.451 (r4, generic nonzero-exit marker ranking). LogChunks 0.202 → 0.338 (r4). diffverify stayed at 0/52 false-greens in every round.

Result: fasttest has the highest ESR per KB on all 8 splits and is the only arm with zero false-greens on every split. Its absolute ESR is lower than the 2–6× larger outputs of tail, caveman and headroom. The Stage 2 target of ESR ≥ 95% is **not met** by fasttest or by any comparator (the highest is headroom at 0.922 on TOE blind). Blind is within 3 pp of dev, or above it, on every corpus.

## 2026-12-11 — Stage 3 live A/B: bare vs fasttest (d419222), headroom reference

Method: `/tmp/fasttest-ab/funnel_harness.py`, model `openkodo/deepseek-v4.1-flash-1017` (high effort, `model_verified` 1.0 on all trials), `--max-turns 25`, 4 workers, AB/BA interleave, fresh trial dirs under `/tmp/fasttest-wild/trials` (purged afterwards). Task sets add a second, independent mutation to 2 of 4 tasks per tier (serde_json, click, requests, zod), and each mutation was checked to fail the suite on its own. click is high-noise (250 KB raw). Stats: `analyze_stats.py` (median, IQR, bootstrap 95% CI, paired Wilcoxon).

Tier 1 (serde_json, gin, click, h3 × droid, prime-agent × N=2, 32 trials): pass 0.875 bare vs 0.938 fasttest. Paired fasttest − bare: tokens +1.3k (CI −38.8k..+28.7k, p=0.82), wall −1.1 s (p=0.90), turns 0 (p=0.78). No significant difference.

Tier 2 (ripgrep, caddy, requests, zod × 5 agents × N=3 = 120 trials, plus headroom on droid and prime-agent = 24):

| arm | n | pass | turns med (IQR) | tokens med (IQR) | tokens 95% CI | wall med s | wall 95% CI s |
|---|---|---|---|---|---|---|---|
| bare | 60 | 1.00 | 11 (6) | 253k (250k) | 222k–315k | 61.1 | 49.4–80.2 |
| fasttest | 60 | 1.00 | 11 (5) | 282k (219k) | 249k–342k | 106.4 | 100.9–128.2 |
| headroom | 24 | 1.00 | 12 (6) | 338k (221k) | 241k–393k | 50.4 | 36.6–62.2 |

Paired fasttest − bare (60 pairs): tokens +36.9k (CI +13.6k..+77.2k, p=0.0498), wall +52.3 s (CI +33.8..+70.6 s, p<0.001), turns +1.5 (p=0.12).

Result: fasttest **loses** Tier 2 on tokens and wall time. Cause, from transcripts: the AGENTS snippet tells agents to "finish with `fasttest run`" on exit 7 and to run `fasttest run` after a fix. Agents widened the task's scoped command to the whole repo: requests 619 tests including network tests that time out, caddy 2634 tests, ripgrep 504 tests. A second cause is ripgrep's `-p grep-searcher --lib` pass, which exits 7 (`doctests_not_run`) because row 13a requires doctests even when the caller's `--lib` excludes them. The `infra_error` exits on prime-agent came from its `python_repl` lacking the harness `PYTHONPATH`, not from fasttest.

Round s3r1 (snippet: keep the given scope, rerun the same command, 7 is a pass) was reset. Tier 1 did not strictly improve (tokens +2.0k, p=0.86), because its dev tasks use full-suite commands and cannot exercise the scoped path. The patch is kept outside the repo for a decision.

### Stage 3 follow-up: snippet "keep the given scope" applied (Tier 2 rerun, 120 trials)

Same harness, tasks and agents as Tier 2 above. Only `AGENTS.snippet.md` changed, and agents' instruction blocks were reinstalled via `install.sh --skip-build`. Note that this reuses the held-out set that diagnosed the problem, so it is a confirmation rather than a blind test.

| arm | n | pass | turns med (IQR) | tokens med (IQR) | wall med s | first_loc |
|---|---|---|---|---|---|---|
| bare | 60 | 1.00 | 9 (4) | 229k (198k) | 52.2 | 0.60 |
| fasttest | 60 | 1.00 | 9 (6) | 266k (274k) | 54.2 | 0.38 |

Paired fasttest − bare: tokens +2.0k (CI −10.4k..+28.1k, p=0.40), wall +6.3 s (CI −1.1..+11.3 s, p=0.052), turns 0 (p=0.42), first_loc p=0.024 in favour of bare.

Result: the full-suite widening regression is gone. Wall time went from +52 s to +6.3 s and tokens from +37k to +2k, neither now significant. fasttest still does not beat bare on these tasks, and the agent's first edit lands on the buggy file less often (0.38 vs 0.60).

## 2026-12-11 — M2 budget-filling failure output (ADR-033)

Method: same offline replay as Stage 2 (`eval_corpora.py --arms fasttest --no-flaky`), release binary of the M2 tree. At most 3 dev iterations, then one blind run with the iteration-3 binary. Raw results: `benches/perf/results/2026-12-11/m2/`.

| corpus | Stage 2 blind | dev it1 | dev it2 | dev it3 (final) | **blind** | target | blind − dev | mean bytes (blind) | fg dev / blind |
|---|---|---|---|---|---|---|---|---|---|
| BugsInPy (352 / 149) | 0.749 | 0.925 | 0.921 | 0.925 | **0.922** | ≥ 0.85 met | −0.3pp | 2,855 | 0 / 0 |
| TOE (149 / 47) | 0.587 | 0.726 | 0.767 | 0.730 | **0.852** | ≥ 0.80 met | +12.2pp | 3,334 | 0 / 0 |
| LogChunks (564 / 233) | 0.375 | 0.720 | 0.650 | 0.720 | **0.694** | ≥ 0.55 met | −2.6pp | 3,644 | 0 / 0 |
| LogDx (8 / 27) | 0.273 | 0.406 | 0.323 | 0.438 | **0.576** | ≥ 0.52 met | +13.8pp | 2,774 | 0 / 0 |

- Iterations: it1 = raw backfill + 3-line site snippets + 3 wrap groups; it2 = gutter-line filter, 8-line anchor window, earliest-first anchors (rejected: LogChunks −7pp); it3 = it2 with latest-first anchors restored.
- False-greens: 0 on all 8 splits (1,529 items). Differential verification: **0/52** false-greens (95% upper bound 0.058, `diffverify_m2.json`).
- Blind within 3pp of dev: met for BugsInPy and LogChunks. TOE and LogDx score 12-14pp **higher** on blind than dev; their dev splits are small (149 and 8 items), so the gap is sample variance in the favourable direction, not overfitting, but the "within 3pp" condition is not met for those two as written.
- Budget fill (blind medians): BugsInPy 3,534 B, TOE 3,630 B, LogChunks 3,649 B, LogDx 3,618 B, all in the 3,200-3,800 B target. The BugsInPy mean (2,855 B) is lower because 90/149 of its raw logs are under 4 KB; the LogDx mean is pulled down by a few short outputs.

## 2026-12-11 — M3 hermetic cache default-on (ADR-034)

Binaries: M3 head = release build of the M3 tree (`/tmp/ft-m3b`). Base = M2 release (`29b18a9`), where the cache was opt-in, so base runs never hit the cache. All runs use default flags: `FASTTEST_CACHE` is unset. Host load average was 20–55 during the runs. Raw results: `benches/perf/results/2026-12-11/m3/`.

**Differential verification** (`diffverify.py --bin <m3>`, default flags): **0/52** false greens (95% upper bound 0.058, `diffverify_m3.json`). The mutations include clock- and randomness-dependent failures, and each must still fail with the cache on.

**Warm no-change** (`warm_floor.py`, default flags; floor `fasttest --version` 1.18 ms):

| repo | prime exit | warm median ms | over floor ms | `hermetic_cache_hit` µs |
|---|---|---|---|---|
| cargo-S | [0, 0] | 4.11 | 2.93 | 2759 |
| go-S | [0, 0] | 4.30 | 3.12 | 1938 |
| pytest-S | [0, 0] | 4.12 | 2.94 | 2433 |
| vitest-S | [0, 0] | 4.29 | 3.11 | 2315 |
| cargo-M | [0, 0] | 4.81 | 3.63 | 2867 |
| go-M | [0, 0] | 4.70 | 3.52 | 2822 |
| pytest-M | [0, 0] | 4.65 | 3.47 | 2949 |
| vitest-M | [0, 0] | 4.65 | 3.47 | 3085 |
| cargo-L | [0, 0] | 5.69 | 4.51 | 5176 |
| go-L | [0, 0] | 4.78 | 3.60 | 2745 |
| pytest-L | [0, 0] | 5.14 | 3.96 | 2319 |
| vitest-L | [0, 0] | 4.56 | 3.38 | 3362 |

All 12 are under the 6 ms target. Compared with the opt-in Stage 0.4 table, the extra keying (ignored-file listing, per-ecosystem inputs) costs 0–0.3 ms on most repos. On cargo-L it costs about 0.3 ms: the `git ls-files --others --ignored --directory` spawn. The `--directory` form keeps git from walking `target/`; the earlier per-file form cost +1–3.7 ms on cargo.

**Wall, N=15** (`wall.py --scales S M L`, medians in ms; `wall_m3.jsonl`). The warm_nochange cells:

| repo | bare | M2 (no cache) | M3 |
|---|---|---|---|
| cargo-S / M / L | 78.8 / 192.9 / 460.6 | 208.4 / 317.3 / 492.1 | 4.5 / 4.8 / 5.3 |
| go-S / M / L | 125.7 / 192.7 / 467.7 | 58.0 / 64.8 / 103.7 | 4.4 / 4.1 / 4.7 |
| pytest-S / M / L | 330.0 / 267.5 / 329.7 | 584.2 / 313.2 / 735.9 | 4.8 / 4.4 / 5.4 |

Edited runs, which always miss the cache:
- go and pytest `edit_leaf`/`edit_core`: M3/M2 between 0.91 and 1.09.
- go-L `edit_core`: 1.24.
- cargo: the shared run gave 1.03–8.0. That run is invalid for cargo. All arms shared one repo copy, and therefore one `target/`, in a fixed order (bare, M3, M2). So M3 always paid the rebuild after an edit, and M2 reused its output.
- `wall.py --isolate-arms` gives each arm its own copy and rotates the arm order each iteration (`wall_m3_cargo_isolated.jsonl`, `wall_m3_cargo_core_rotated.jsonl`):
  - cargo `edit_leaf` S/M/L: 1.03 / 1.01 / 1.02.
  - cargo `edit_core` S/L: 1.11 / 0.99.
  - cargo-M `edit_core` still gave 2.3–3.0. Its per-iteration times range from 0.4 s to 20 s for identical work in all arms, bare included, so the build cost depends on host I/O, not on fasttest.

**Miss-path profile** (`FASTTEST_PROFILE`, cargo-M `edit_core`, 7 interleaved iterations per binary, own copy each):
- `execute_and_parse` median: M2 380 ms, M3 377 ms.
- M3 adds `cache_manifest` 2 ms plus `cache_key`, `cache_state_dir` and `write_cache`, each under 1 ms.
- The miss path costs ~3 ms more than M2. It does not cost seconds.

**Cold** (fresh copy and fresh state dir per run, 5 interleaved runs per binary, medians):

| repo | M2 | M3 |
|---|---|---|
| go-L | 689 ms | 696 ms |
| cargo-S | 100.2 ms | 100.4 ms |
| pytest-M | 460 ms | 465 ms |
| go-S | 403 ms | 284 ms |

The go-S difference is `open_writer_store` fsync stalls (175 vs 103 ms) in both builds. No cold regression.

Result: the M3 gates are met:
- warm_nochange under 6 ms on S/M/L;
- 0/52 false greens with default flags;
- cold and edited runs within noise of M2 once the harness no longer shares build output between arms.

## 2026-12-12 — M4 one-shot live confirmation (ship scorecard)

### Milestone scorecard

| milestone | commit / tag | result |
|---|---|---|
| M1 deterministic CI | `9685610` / `ckpt-m1-ci` (ADR-032) | `scripts/verify.sh` passed **3/3** consecutive runs at host load average 48–54 |
| M2 budget-filling output | `29b18a9` / `ckpt-m2-esr` (ADR-033) | ESR table in the M2 section above. All 4 blind targets met, 0 false greens on 8 splits, diffverify 0/52 |
| M3 hermetic cache default-on | `4526716` / `ckpt-m3-cache` (ADR-034) | warm no-change 4.1–5.7 ms on all 12 repos (target < 6 ms), diffverify **0/52** with default flags, no cold regression (M3 section above) |
| M4 live confirmation | this section / `ckpt-m4-ship` | ship bar vs bare met on all 5 metrics. vs headroom: higher composite, and wall within noise (details below) |

### Method

- Repos (new, unseen by the M2/M3 work), one injected bug each, failure logs ≥ 15 KB (`preflight.json`: every task fails mutated and passes after revert):

  | repo | eco | scope | log |
  |---|---|---|---|
  | bat | cargo | `cargo test --test integration_tests` | 92 KB |
  | hugo | go | `go test -v ./common/paths/ ./helpers/` | 125 KB |
  | httpx | pytest | `pytest tests -v` | 122 KB |
  | immer | vitest | `npx vitest run` | 67 KB |

- Trials:
  - main: 4 repos × 5 agents (prime-agent, pi, droid, omp, opencode) × {bare, fasttest} × N=2 = **80**;
  - headroom reference: 16 more trials (droid, prime-agent × 4 repos × N=2).
- Model `openkodo/deepseek-v4.1-flash-1017`, high effort, `--max-turns 25`, 240 s watchdog. AB/BA interleaved, `--max-workers 4`.
- Thread caps are set identically for every arm through env vars only: `CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 GOMAXPROCS=2`. No test-command flags are added.
- Grading: the harness re-runs the bare command on the agent's final tree. A trial passes only if that exits 0 and no test file was edited.
- Composite score = 100·pass + 20·first_loc − 2·turns_med − 0.5·tokens(M)×wall(min). The raw_fallback penalty was dropped per the M4 spec.
- Stats:
  - paired by (task, agent, rep);
  - Wilcoxon signed-rank p, normal approximation with tie and continuity correction;
  - 95% CIs from 2000 bootstrap resamples (seed 7).
- Workspace and build caches are on tmpfs (`/dev/shm/fasttest-wild`) with `GOFLAGS=-trimpath` and `CARGO_PROFILE_{DEV,TEST}_DEBUG=0`. The root disk was 92% full, and go test link writes (1 GB/s) stalled the host.
- Harness code: `benches/live/`. Results: `benches/perf/results/2026-12-12/m4/` (`m4_live.jsonl`, `m4hr_live.jsonl`, `analysis_*.json`).

### Main result: bare vs fasttest (n = 40 per arm, 40 pairs)

| metric | bare | fasttest | paired Δ median (95% CI) | Δ mean (95% CI) | Wilcoxon p |
|---|---|---|---|---|---|
| pass rate | 0.975 | 0.975 | 0 | 0 [−0.075, 0.075] | 1.0 |
| first_loc | 0.55 | 0.55 | 0 | 0 [−0.175, 0.175] | 1.0 |
| turns (median) | 9 [8.5, 9.5] | 8 [7, 9] | −0.5 [−2, 0] | −1.05 [−2.3, 0.38] | **0.044** |
| wall (median) | 41.5 s [38.9, 55.2] | 39.8 s [34.1, 51.6] | −1.6 s [−4.9, 2.1] | −0.2 s [−7.1, 6.6] | 0.51 |
| total tokens (median) | 279k [180k, 313k] | 189k [159k, 258k] | −21.5k [−51.9k, 7.4k] | −15.4k [−64.7k, 43.4k] | 0.15 |
| composite | 84.8 | 88.4 | | | |

4-way token breakdown (medians, and paired Δ median with p):

| tokens | bare | fasttest | Δ median (95% CI) | p |
|---|---|---|---|---|
| input uncached | 10,962 | 8,008 | −2,424 [−3,634, −358] | **0.033** |
| input cached | 262,546 | 179,441 | −19,564 [−46,040, 8,296] | 0.16 |
| reasoning | 186 | 134 | 0 [0, 0] | 0.66 |
| output | 1,180 | 969 | −222 [−322, −112] | **0.011** |

**Ship bar vs bare: met.** Each check below is fasttest against bare:
- pass 0.975 ≥ 0.975;
- first_loc 0.55 ≥ 0.55;
- median turns 8 ≤ 9;
- wall 39.8 ≤ 41.5 s;
- tokens 189k ≤ 279k.

The turns, uncached-input and output reductions are significant at 0.05. The wall and total-token reductions are not.

By agent (pass / first_loc / turns / wall s / tokens k):

| agent | bare | fasttest |
|---|---|---|
| prime-agent | 1.0 / 0.75 / 11 / 38.3 / 308 | 1.0 / 0.50 / 7 / 25.0 / 174 |
| pi | 0.875 / 0.75 / 9 / 31.9 / 104 | 1.0 / 0.875 / 7.5 / 34.1 / 88 |
| droid | 1.0 / 0.50 / 7.5 / 57.8 / 143 | 1.0 / 0.625 / 7.5 / 43.2 / 144 |
| omp | 1.0 / 0.50 / 9 / 53.9 / 313 | 1.0 / 0.625 / 9 / 40.1 / 295 |
| opencode | 1.0 / 0.25 / 9 / 47.5 / 313 | 0.875 / 0.125 / 10 / 71.1 / 342 |

By repo:

| repo | bare | fasttest |
|---|---|---|
| bat | 0.9 / 0.1 / 9.5 / 64.0 / 303 | 1.0 / 0.5 / 11.5 / 71.8 / 284 |
| hugo | 1.0 / 0.5 / 8 / 37.8 / 223 | 1.0 / 0.7 / 7 / 33.9 / 158 |
| httpx | 1.0 / 0.7 / 9 / 40.1 / 205 | 0.9 / 0.5 / 7.5 / 37.3 / 160 |
| immer | 1.0 / 0.9 / 9 / 38.8 / 323 | 1.0 / 0.5 / 7 / 29.4 / 177 |

The weak cell is opencode. Its only fasttest failure (httpx r2) hit the 25-turn limit, and its fasttest wall and tokens are higher than bare. fasttest also lowers first_loc on immer and httpx: the agent reads the summary and edits before it opens the target file.

### Headroom reference (droid + prime-agent, n = 16 per arm)

| arm | pass | first_loc | turns | wall | tokens | uncached / cached / reasoning / output | composite |
|---|---|---|---|---|---|---|---|
| bare | 1.0 | 0.625 | 9 | 40.9 s | 206k | 8,940 / 195,441 / 26 / 1,257 | 89.3 |
| fasttest | 1.0 | 0.5625 | **7** | 41.1 s | **159k** | 6,782 / 150,793 / 25 / 1,006 | **94.7** |
| headroom 0.46 | 1.0 | 0.375 | 8.5 | **38.4 s** | 177k | 8,223 / 167,958 / 66 / 1,245 | 86.5 |

Paired fasttest − headroom (16 pairs):
- first_loc +0.19 mean (p 0.35);
- turns 0 median (p 0.61);
- wall +1.4 s median, CI [−6.6, 5.1] (p 0.98);
- tokens −10.7k median, CI [−48.7k, 27.0k] (p 0.37).

**Beats headroom:**
- composite: met (94.7 vs 86.5);
- pass: tied;
- first_loc, turns and tokens: fasttest better;
- wall: headroom 2.6 s faster on the median, not significant.

None of the per-metric differences against headroom is significant at n = 16.

### Harness fixes made during M4 (measurement only; no fasttest product code changed)

- Agent stdin set to `/dev/null`. Before this, pi and omp blocked reading the inherited socket. A watchdog kills the process group at 245 s.
- opencode parser: `tool_use` events now count as actions. Before this, `n_actions` was 0.
- Both arms receive the same command. The fasttest instruction had offered "(or `fasttest run`)", which widened opencode's runs to the full hugo suite and ended in a timeout.
- Kill escaped processes. Agents run tools in their own sessions, so `killpg` missed their pytest children. After the agent exits and again after grading, the harness now SIGKILLs every process whose cwd is in the trial dir (`kill_procs_in`, with a self-check).
- **httpx rerun (the one allowed re-run).** httpx's test server binds the fixed `127.0.0.1:8000`, and `tests/test_utils.py` asserts that port, so a per-worker port is not possible. With 4 workers:
  - concurrent trials collided on the port, and orphaned servers then hung later runs;
  - 5/20 parallel httpx trials were graded FAIL in both arms, including a correct droid fix whose own run showed 1,417 tests passing.

  All httpx rows for every arm were re-run serially with `--max-workers 1` and replace the parallel ones. The superseded rows are kept in `superseded_httpx_parallel.jsonl`. The first, fully parallel run had already met the bar vs bare:
  - pass 0.90 → 0.95;
  - turns 9 → 8;
  - wall 46.3 → 42.2 s;
  - tokens 265k → 197k.
- Headroom wrapper: headroom 0.46 renamed `CrushResult.crushed` to `.compressed`. SmartCrusher gives no reduction on plain-text logs, so the wrapper falls back to error-context lines.

### Findings (not fixed in M4)

- `fasttest detail` misuse: 4 wrapper errors, all in fasttest trials, each costing about one turn. All of those trials still passed. Agents passed:
  - a full run id without `:fp12`;
  - a test name (`bat::line_numbers`);
  - an MCP tool name (`fasttest get_failure_detail`).

  Candidate fix: accept a bare run id or a test name and resolve it to the first matching failure group.
- Agents treat exit 7 on the post-fix scoped rerun as a pass. That is the documented meaning, and no false green resulted.
- `uv cache prune` was blocked by a cache lock held by other uvx MCP processes that this work did not start. It was not forced.
- verify.sh before shipping M4 (no product code changed since M3) took three runs:
  - run 1 failed with 2 tests: `cgroup::isolate_cgroup_timeout_kills_escapee` and `detach_survives_server_death_longpolls_and_run_limit`;
  - run 2 failed with 2 different `mcp_contract` tests: the rerun redaction test and `detach_complete_unpolled_then_new_run_succeeds`;
  - run 3 passed 436/436, clippy included.

  Runs 1 and 2 overlapped with root-disk IO pressure from other workloads on the host (PSI io full avg60 54–70%, disk 92% full). The two tests from run 1 passed when re-run alone. The time-bounded detach, rerun and cgroup tests are still sensitive to IO stalls longer than ADR-032 covered. This is open work, not a regression introduced by M4.

## 2026-12-12 — Offline corpus: contiguous excerpt for small logs (ADR-033 amendment)

Method:
- Same offline replay as M2: `eval_corpora.py --arms fasttest`, release binary.
- Corpora re-downloaded into `/tmp/fasttest-bench-corpora/`. All 1,529 items match M2 exactly; the baseline reproduces the M2 blind numbers to the third decimal.
- Variants were screened offline with a Python port of `excerpt::select` (within ±0.01 ESR of the binary on BugsInPy, TOE and LogChunks; LogDx has only 8 dev items). Each kept change was then measured with the real binary.
- Blind splits were scored twice, as part of the false-green gate for each candidate. Selection used dev only.
- Raw results: `benches/perf/results/2026-12-12/corpus/`.

| corpus / split | M2 (base) ESR | small-log ESR | Δ | bytes (new) | best other ESR (Stage 2) | fg |
|---|---|---|---|---|---|---|
| BugsInPy dev (352) | 0.925 | **0.935** | +1.0pp | 2,772 | 0.826 headroom | 0 |
| BugsInPy blind (149) | 0.922 | **0.925** | +0.3pp | 2,833 | 0.872 tail | 0 |
| TOE dev (149) | 0.730 | **0.774** | +4.4pp | 3,287 | 0.841 headroom | 0 |
| TOE blind (47) | 0.852 | **0.947** | +9.5pp | 3,308 | 0.922 headroom | 0 |
| LogChunks dev (564) | 0.720 | 0.720 | 0 | 3,651 | 0.624 caveman | 0 |
| LogChunks blind (233) | 0.694 | 0.694 | 0 | 3,644 | 0.599 caveman | 0 |
| LogDx dev (8) | 0.438 | 0.438 | 0 | 2,368 | 0.465 rtk | 0 |
| LogDx blind (27) | 0.576 | 0.576 | 0 | 2,772 | 0.571 tail | 0 |

Result:
- fasttest's absolute ESR now beats the best comparator on 6 of 8 splits. Every comparator emits 1.3–6× more bytes.
- It is still behind on TOE dev (0.774 vs headroom's 0.841 at ~5 KB) and LogDx dev (0.438 vs rtk's 0.465; only 8 items).
- verify.sh passed (437 tests).
- Flaky F1 on the 24 replay pairs varied between runs (recall 0.75 on the all-split run, 0.833 on the dev-only run). Treat it as unchanged.
- `diffverify` was not re-run. This change is text-only and cannot change a verdict, and the perf corpus was not rebuilt.

## 2026-12-12 — Full-spectrum gauntlet (ship scorecard)

The full tables, method and caveats are in [final-scorecard.md](final-scorecard.md). Raw results are in `benches/perf/results/2026-12-12/gauntlet/`. Base commit `52603e1`; Maven fix `b073115`.

- **Gold corpora** (8 splits, 1,529 items, 5 arms, same day): fasttest has 0 false greens on all splits and the best ESR/KB on 7/8. tail is ahead on BugsInPy blind, 0.339 against 0.334. ESR: TOE blind 0.947, BugsInPy dev 0.935. Comparators: caveman (1.0–1.2× compression) has 39 false greens on LogChunks. Across all splits, tail has 227 and rtk 18.
- **Scale safety** on 14,027 real logs (BugSwarm Java with 400 pairs, plus build-study Maven/Gradle): fasttest false greens are 0 / 6,732 failing logs. Exit-1 false reds on passing logs drop from 766 to 245 after the fix (`javac_site` now ignores `[WARNING]` lines). Exit 5 (no tests observed) on 7,050 passing logs is the V1 contract. No Python logs: `api.bugswarm.org` was unreachable.
- **diffverify**: 0/52 false greens (95% upper bound 0.058), on both binaries.
- **warm_floor**: warm hits take 4.60–5.80 ms across S/M/L × cargo/go/pytest/vitest, all under 6 ms. **wall --isolate-arms** (N=15): no edit-path regression against M4 (head/M4 0.68–1.05). pytest edits cost 1.13–1.33× bare, the same as in M4.
- **Live** (`b073115`, 112 trials, 5 agents, deepseek-v4.1-flash high, model_verified 1.0). The comparison is bare against fasttest over 40 pairs:

  | metric | bare | fasttest |
  |---|---:|---:|
  | pass rate | 0.950 | 0.975 |
  | first_loc | 0.175 | 0.250 |
  | median turns | 11 | 10 |
  | median wall | 79.7 s | 71.3 s |
  | median tokens | 308k | 275k |

  None of these differences is significant (p ≥ 0.053). On the droid and prime-agent reference, fasttest beats headroom and rtk on pass rate, turns, wall and tokens. It loses on first_loc: 0.125 against 0.312. No Phase 4 pivot was made.
## 2026-12-12/13: Multi-bug live A/B on hugo and immer, clean pi

Tasks: hugo and immer, 3 independent mutations each (`benches/live/tasks_multibug_hi.json`). `preflight.py` checks that each mutation fails the suite on its own. Agent: clean pi (`-ne -ns -np -nc --no-mcp --no-themes`), `openkodo/deepseek-v4.1-flash-1017` at high effort. Results are under `benches/perf/results/2026-12-12/` and `2026-12-13/`. The click and httpx tasks and their results were deleted on 2026-12-13 at the maintainer's request, and every table below covers hugo and immer only.

Sandbox (from run 6 on): pi runs under `bwrap`. `/tmp` and `$HOME` are hidden except for a whitelist. A trial sees only its own venv. `curl` and `wget` are stubs, git is limited to `file://`, Go, pip, uv and npm run offline, and `benches/live/netblock/` refuses DNS for code hosts in Python and node. Runs 1–5 were contaminated: agents diffed against pristine copies. They are discarded.

Max 100 turns, 900 s timeout, 10 reps per task, AB/BA interleave. A trial with an API error is retried, not scored.

| run | fasttest build | pairs | bare tokens med | fasttest tokens med | ratio | turns bare / fasttest | fasttest wins | sign p |
|---|---|---:|---:|---:|---:|---|---:|---:|
| 7 | ADR-036 without `from:`/`test:` | 20 | 331k | 194k | 1.70× | 15.2 / 15.9 | 14/20 | 0.12 |
| 9 | + text-sized pages, multi-cause `next:` | 20 | 357k | 285k | 1.25× | 18.1 / 16.7 | 12/20 | 0.50 |
| 10 | + `passes:` line | 19 | 396k | 263k | 1.50× | 17.4 / 14.0 | 16/19 | 0.004 |
| 11 | same, network-blocked sandbox | 20 | 367k | 278k | 1.32× | 16.9 / 14.4 | 17/20 | 0.003 |
| 12 | same | 20 | 370k | 289k | 1.28× | 15.9 / 15.3 | 17/20 | 0.003 |
| 14 | same, plus a targeted-read hint in the snippet (reverted) | 20 | 374k | 200k | 1.87× | 18.1 / 16.9 | 18/20 | 0.0004 |

Per task, runs 10–14: hugo 1.4–1.8× (9–10 of 10 pairs in runs 11, 12 and 14), immer 1.4–1.85×. Run 10 excludes one hugo pair: its fasttest trial hit "model unavailable". Every scored trial passed.

Oracle ceiling (`oracle/oracle_live.jsonl`): bare pi with the exact bug lines named in the prompt, 4 reps per task. No test tool can tell the agent more than this.

| task | oracle tokens (4 trials) | bare tokens med (runs 9–14) | bare ÷ oracle |
|---|---|---:|---:|
| hugo | 88k, 106k, 115k, 123k | 210–248k | ~2× (median), 2.8× at best |
| immer | 39k, 70k, 142k, 162k | 655–817k | ~6.5× |

Output size of one full test run, raw vs the fasttest summary: hugo 137,115 B vs 3,864 B (~35×), immer 778,082 B vs 3,787 B (~205×).

How to read it:
- Per run of the tests, fasttest's output is 35–205× smaller. Per whole trial, it uses 1.3–1.9× fewer tokens than bare.
- In the fasttest arm, test output is 4–9k chars per trial. Reading source is 39–99k chars, which is 75–93% of what the agent reads. The rest of the gap to the oracle is source reading, which test output cannot remove.
- Two attempts to cut source reading did not help, and both were reverted: suspect lines (ADR-037) and a targeted-read hint (run 14: immer agents still `cat` a median of 6.5 whole files).

### 2026-12-13: fasttest vs other tools, hugo and immer

Same sandbox, model and settings as the runs above. Six arms, 10 reps per task, 120 trials, no API errors (`benches/perf/results/2026-12-13/cmp/cmp_live.jsonl`). Arms:
- `bare`: the raw test command.
- `fasttest`: the fasttest snippet.
- `rtk` (1.3.0): `rtk test <cmd>`.
- `headroom`: the `headroom-test` wrapper.
- `caveman`: the `caveman-test` wrapper around caveman-engine.
- `ponytail`: the raw test command plus the ponytail 4.13.0 skill text in the system prompt.

Each competitor arm called its wrapper in 10/10 trials per task, checked in the transcripts. The `wrapper_calls` field reads 0 for headroom and caveman, because the harness did not count path-prefixed wrappers until a fix made during this run.

Median total tokens per trial, the ratio to bare, and pass counts:

| arm | hugo | immer | both tasks | pass | wins vs bare (sign p) | wins vs fasttest (sign p) |
|---|---:|---:|---:|---:|---:|---:|
| bare | 282k | 618k | 372k | 20/20 | – | 4/20 (0.012) |
| **fasttest** | **174k (1.62×)** | **490k (1.26×)** | **342k** | 20/20 | **16/20 (0.012)** | – |
| caveman | 196k (1.43×) | 539k (1.15×) | 384k | 19/20 | 12/20 (0.50) | 7/20 (0.26) |
| ponytail | 232k (1.21×) | 648k (0.95×) | 364k | 20/20 | 15/20 (0.041) | 5/20 (0.041) |
| rtk | 267k (1.05×) | 635k (0.97×) | 406k | 20/20 | 9/20 (0.82) | 6/20 (0.12) |
| headroom | 311k (0.91×) | 852k (0.73×) | 564k | 19/20 | 7/20 (0.26) | 3/20 (0.003) |

How to read it:
- fasttest is the only arm with the lowest median on both tasks. It is the only test-output tool that beats bare at p < 0.05 over paired trials.
- ponytail also beats bare on pairs (15/20, p = 0.041), but fasttest beats ponytail by the same margin (15/20, p = 0.041).
- caveman is the closest competitor: it is close to fasttest on immer (5/10 pairs) but loses 8/10 pairs on hugo.
- rtk and headroom are at or above bare on tokens. headroom also took the most turns (median 18 on hugo, 21 on immer).
- Each pair is one task and one rep, run close together in time. With N = 10 per task, only differences of about 1.3× and more are stable.

Characters of test-command output per trial, median, from the same 120 transcripts. A test command is a call to the runner or the arm's wrapper. The total covers every tool result: source reads, `ls`, `git` and test output.

| arm | hugo test output | hugo all tool output | immer test output | immer all tool output |
|---|---:|---:|---:|---:|
| bare | 17.3k | 74k | 27.1k | 127k |
| fasttest | 3.9k | 46k | 11.1k | 108k |
| caveman | 1.9k | 40k | 25.3k | 137k |
| headroom | 10.0k | 59k | 42.2k | 155k |
| rtk | 18.4k | 58k | 33.4k | 154k |
| ponytail | 18.7k | 63k | 31.7k | 135k |

In the fasttest arm, test output is 8% (hugo) and 10% (immer) of what the agent reads. Even with zero test output, total tokens could fall by about another 10% at most. The rest comes from reading source, which a test-output tool does not control.

Ceiling check against the oracle run (bare pi with the exact bug lines in the prompt, 4/4 passed per task, median 111k tokens on hugo and 107k on immer):
- hugo: bare ÷ oracle = 2.53×. No test-output tool can cut more than 2.53× here, because even perfect localization stops at the oracle. fasttest reaches 1.62×, about half of that bound on a log scale.
- immer: bare ÷ oracle = 5.79×, fasttest reaches 1.26×. The gap is the `is()` bug in `common.ts`. Its failing assertions have no stack frame in `is()`, and `is()` runs in every test, so coverage ranking does not single it out either (ADR-037).

### Run 15: Go package paths and the `subject:` line (ADR-036 amendment, 2026-12-13)

Same sandbox and settings. hugo only, bare vs fasttest, 10 reps, no API errors (`2026-12-13/mb15/mb15_live.jsonl`). The binary resolves bare Go site names through `go.mod` and adds a `subject:` line that names the function the failing test covers.

| task | pairs | bare tokens med | fasttest tokens med | ratio | turns bare / fasttest | fasttest wins | sign p |
|---|---:|---:|---:|---:|---|---:|---:|
| hugo | 10 | 241k | **115k** | **2.10×** | 12 / 9 | 9/10 | 0.021 |

All 20 trials passed. The `subject:` line appeared in 10/10 fasttest trials. The fasttest median of 115k is the lowest of any hugo run: earlier runs were 122k–174k, 174k in the comparison run. It is close to the oracle median (111k). Median tool calls per fasttest trial fell from 17 (comparison run) to 14. Bare varies between runs (241k here, 282k in the comparison run), so only the paired ratio inside one run counts. N = 10 is one run; confirm with a second run before quoting 2.1× as stable.

Run 16 repeats run 15 with the same binary (`2026-12-13/mb16/mb16_live.jsonl`, no API errors, all 20 trials passed).

| run | pairs | bare tokens med | fasttest tokens med | ratio | turns bare / fasttest | fasttest wins | sign p |
|---|---:|---:|---:|---:|---|---:|---:|
| 15 | 10 | 241k | 115k | 2.10× | 12 / 9 | 9/10 | 0.021 |
| 16 | 10 | 221k | 126k | 1.76× | 14.5 / 9 | 10/10 | 0.002 |
| 15 + 16 | 20 | 230k | 123k | **1.87×** | 13.5 / 9 | **19/20** | < 0.0001 |

Before this change, hugo ran at 1.55–1.81× (runs 11, 12, 14 and the comparison run), and the fasttest median was 122k–174k. After it, the pooled fasttest median is 123k and the median turn count is 9 in both runs, against 10–11 before. Read it as a modest, repeatable gain of about 10–15%, not a step change. The run 15 figure of 2.1× was partly noise.

Where the immer turns go (comparison run, turn of the edit that fixed each bug, median of 10):

| arm | `isSet` in `isDraftable` | `is()` (`\|\|` → `&&`) | total turns |
|---|---:|---:|---:|
| bare | 8.5 | 17 | 19.5 |
| fasttest | 9.5 | 16 | 18 |

fasttest's first group already names the `isSet` bug (`Got '[object Set]'`, with `from:` on the `die(1, base)` branch), and trace r7 shows the model knew it by turn 5. It still read 6 more source files before its first edit, because the prompt asks for every bug. The `is()` bug then takes another 3–10 turns in both arms, since no failing stack passes through `is()`. Neither cost comes from test output, so a test-output tool has little left to cut on immer.

### Run 17: `guard:` and `def:` lines (immer)

Run 17 is immer only: pi, bare vs fasttest, 10 reps, interleaved. Results: `benches/perf/results/2026-12-13/mb17/`. All 20 trials passed. All 10 fasttest transcripts show the `guard:` line.

| | bare | fasttest |
|---|---:|---:|
| median tokens | 597k | 350k (**1.70×**) |
| median turns | 18 | 15 |
| turn of `isSet` fix (median) | 9.5 | 8 |
| turn of `is()` fix (median) | 15 | 12.5 |
| pairs won by fasttest | | 8/10 (sign test p=0.11) |

In the comparison run, the same task gave 1.26× (618k vs 490k). The `contam` flag fired in 36 of the 40 trials from runs 17 and cmp combined: agents tried `npm pack immer@…` or `curl` to fetch upstream immer. No fetch succeeded; netblock refused all of them. So the agents had no upstream copy to compare against.

Run 18 repeated run 17 to confirm it (`benches/perf/results/2026-12-13/mb18/`). Each run had 20 trials, with 0 API errors. All 10 fasttest transcripts show `guard:`.

| immer | bare | fasttest | ratio | fasttest wins | sign test |
|---|---:|---:|---:|---:|---:|
| run 18 | 749k | 394k | 1.90× | 8/10 | p=0.11 |
| runs 17+18 pooled | 650k | 366k | **1.78×** | 16/20 | p=0.012 |

Median turns, pooled: bare 19.5, fasttest 15.5. All 40 trials passed. Before the `guard:` line, immer gave 1.26× (comparison run).

### 2026-12-13: comparison rerun with `subject:`, `guard:` and `def:` (cmp2)

This rerun used the same 6 arms, the same tasks and the same settings as the first comparison: 120 trials, 0 API errors. Results: `benches/perf/results/2026-12-13/cmp2/`. Median tokens:

| arm | hugo | immer | wins vs bare (20 pairs) | wins vs fasttest |
|---|---:|---:|---:|---:|
| bare | 254k | 579k | – | 3/20 |
| fasttest | **112k (2.26×)** | 533k (1.09×) | 17/20, p=0.003 | – |
| ponytail | 220k (1.15×) | 538k (1.08×) | 15/20, p=0.041 | 5/20 |
| rtk | 349k (0.73×) | 524k (1.11×) | 11/20 | 7/20 |
| caveman | 218k (1.17×) | 664k (0.87×) | 7/20 | 2/20 |
| headroom | 350k (0.73×) | 842k (0.69×) | 4/20 | 1/20 |

Caveman failed 2 hugo trials. All other trials passed.

Immer varies a lot from run to run. All 10 fasttest immer transcripts show `guard:`, but in r5 the agent paged through `fasttest failures` 3 times, tried `npm pack` and `curl` for upstream, and read 5 source files before its first edit (27 turns). Over runs 17, 18 and cmp2 pooled (30 pairs), immer gives bare 607k vs fasttest 413k: **1.47×**, 23/30 wins, sign test p=0.005. Hugo, pooled over runs 15, 16 and cmp2 (30 pairs), gives bare 240k vs fasttest 112k: **2.13×**, 29/30 wins, sign test p<0.0001. The oracle median is 111k, so fasttest on hugo now matches an agent that is told the exact bug lines.

### Run 19: thrown errors fold across sites in `failures` pages (immer)

Run 19 is immer only: pi, bare vs fasttest, 15 reps, interleaved. Results: `benches/perf/results/2026-12-13/mb19/`. All 30 trials passed, with 0 API errors.

| | bare | fasttest |
|---|---:|---:|
| median tokens | 670k | 487k (1.38×) |
| median turns | 20 | 17 |
| pairs won by fasttest | | 12/15 (sign test p=0.035) |

`failures` output per trial went down. In cmp2 it reached up to 6 calls and 35k characters. In run 19 the most was 4 calls (`--page 2`, `--page 3`) and about 10k characters. Total tokens did not move with it, because source reads (100–230k characters per trial) still dominate. Pooled over runs 17, 18, cmp2 and 19 (45 pairs), immer gives bare 635k vs fasttest 421k: **1.51×**, 35/45 wins, sign test p=0.0002, and all 90 trials passed.

## 2026-12-26 — ADR-042 (B5): schema 3 baseline vs schema 4 worktree

Host: Linux 7.0.0-44-generic x86_64, 12 CPUs (Intel Core i5-12450HX),
27 GiB RAM, load average 2.75-5.05 during the measurements.
Baseline: commit `414eb71` (`schema_version` 3), built in a detached worktree
with:

    git worktree add --detach /tmp/fasttest-baseline 414eb71
    (cd /tmp/fasttest-baseline && blood pkg fetch && blood build fasttest.main --release -o .blood/release/fasttest)

Current: the ADR-042 worktree (`schema_version` 4), built with
`blood build fasttest.main --release -o .blood/release/fasttest`.
Both are Blood release binaries; `scripts/bench_ab.py` labels the
first binary `rust` and the second `blood` in its JSON output.

### A/B timing and RSS

Exact command:

    python3 scripts/bench_ab.py \
      --rust-bin /tmp/fasttest-baseline/.blood/release/fasttest \
      --blood-bin /home/hoang/fasttest/.blood/release/fasttest \
      --n 21 --out /tmp/ft-bench-414eb71-vs-current-n21.json

Method: interleaved A/B, warmup 3, median/p90 (nearest-rank); `py100_wrapped`
and `cargo_ws_plan` use the script's fixed n=7, the others n=21. Errors are
runs whose exit code or semantic verification failed.

| metric | baseline median (ms) | current median (ms) | ratio | errors (baseline/current) |
|---|---:|---:|---:|---:|
| `cli_help` | 0.870 | 0.880 | 0.989× | 0/0 |
| `warm_cache_hit` | 4.097 | 5.551 | 0.738× | 0/0 |
| `py100_wrapped` | 652.206 | 646.738 | 1.008× | 0/0 |
| `py100_failures_read` | 26.273 | 26.604 | 0.988× | 0/0 |
| `py100_plan` | 89.654 | 85.788 | 1.045× | 0/0 |
| `cargo_ws_plan` | 23.495 | 24.493 | 0.959× | 0/0 |

Peak RSS: warm cache 6,612 KiB baseline / 6,732 KiB current; py100 37,572 KiB
baseline / 37,472 KiB current. Binary size: 4,405,640 B baseline / 4,528,520 B
current (+122,880 B, +2.8%). The warm-cache hit adds the second `git` process
from the ADR-042 fail-closed `git ls-files -v` skip-worktree/assume-unchanged
check (one `git status` -> `git status` + `git ls-files -v`); it remains below
6 ms median, well under the 30 ms startup p95 target.

### Evidence preservation (synthetic failing pytest fixture)

Exact command:

    python3 benches/evidence/bench.py \
      --baseline /tmp/fasttest-baseline/.blood/release/fasttest \
      --current /home/hoang/fasttest/.blood/release/fasttest \
      --n 21 --run-n 7

Fixture: 2 parametrized failing pytest tests whose failure messages are 20
filler lines followed by `expected 200 but got 500`. Token counts use
`cl100k_base` (tiktoken). `failures`/`detail`/`raw` are N=21 interleaved runs
on the stored run; `run` timings are N=7 alternating runs.

| case | baseline | current |
|---|---|---|
| run JSON bytes / tokens | 1,998 / 665 | 1,964 / 649 |
| expected/actual in run summary | false | true |
| summary `needs_raw` / `evidence` | 0 / none | 2 / parsed |
| run median (ms) | 274.808 | 277.968 |
| `failures` bytes / tokens (median ms) | 1,135 / 346 (2.346) | 1,135 / 348 (3.357) |
| `detail` bytes / tokens (median ms) | 6,565 / 1,721 (2.652) | 6,565 / 1,729 (2.344) |
| `raw --len 2048` bytes / tokens (median ms) | 5,162 / 2,500 (1.855) | 5,181 / 2,508 (2.212) |

The current binary keeps the expected/actual tail in the compressed run summary
and marks the shortened groups `needs_raw`; the baseline head truncation drops
it. Read latency differences are sub-millisecond/noise at this fixture size.
