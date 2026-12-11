# Final scorecard: full-spectrum gauntlet (2026-12-12)

This page collects the results of one gauntlet run of fasttest on a single day. Each section names the binary it measured. Every result is in `benches/perf/results/2026-12-12/gauntlet/`. The decision log is at `benches/perf/results/2026-12-12/gauntlet/decisions.tsv`.

Commit chain:
- `52603e1` is the base, tagged `ckpt-gauntlet-base`.
- `b073115` is the Phase 2 Maven fix, tagged `ckpt-gauntlet-p2`.
- `ckpt-gauntlet-ship` is the commit that adds this page.

The gauntlet made one product change: Maven `[WARNING] File.java:[l,c]` lines are no longer read as compile errors (see section 2).

Host: 12 cores, Linux. On every arm: `CARGO_BUILD_JOBS=2`, `RUST_TEST_THREADS=2`, `GOMAXPROCS=2`. All temporary data lived under `/tmp`.

## Ship verdict

| Target (live, bare vs fasttest, 40 pairs) | bare | fasttest | Met |
|---|---:|---:|:---:|
| pass_rate ≥ bare | 0.950 | **0.975** | yes |
| first_loc ≥ bare | 0.175 | **0.250** | yes |
| median turns ≤ bare | 11.0 | **10.0** | yes |
| median wall clock ≤ bare | 79.7 s | **71.3 s** | yes |
| median total tokens ≤ bare | 308k | **275k** | yes |
| false greens, all offline sets | | **0** | yes |

All five live targets are met. None of the paired differences is statistically significant at N=2 per cell: the smallest Wilcoxon p is 0.053 (output tokens) and the 95% CIs include 0. Read the live result as "no worse than bare, and better on the median", not as a proven win. No Phase 4 product pivot was made; the reason is in [Live showdown](#4-live-5-agent-blind-showdown).

## 1. Gold corpora (8 splits, 1,529 items, all 5 arms the same day)

Binary: `52603e1`. The script is `benches/corpus/eval_corpora.py`. Scoring is the same for every arm: ESR counts a gold error line as recovered when ≥70% of its tokens appear in the output, and `fg` is a nonzero-exit log that an arm reports as green or as having no failure marker.

ESR / output bytes / false greens:

| split | n | fasttest | caveman | headroom | rtk | tail |
|---|---:|---|---|---|---|---|
| BugsInPy blind | 149 | 0.925 / 2,833 / 0 | 1.000 / 8,109 / 0 | 0.788 / 3,587 / 0 | 0.015 / 433 / 1 | 0.872 / 2,633 / 0 |
| BugsInPy dev | 352 | 0.935 / 2,772 / 0 | 1.000 / 9,909 / 0 | 0.844 / 4,208 / 0 | 0.023 / 402 / 2 | 0.824 / 2,684 / 0 |
| LogChunks blind | 233 | 0.694 / 3,644 / 0 | 0.969 / 208,734 / 5 | 0.598 / 32,182 / 0 | 0.467 / 44,220 / 1 | 0.551 / 3,843 / 58 |
| LogChunks dev | 564 | 0.720 / 3,651 / 0 | 0.975 / 187,578 / 34 | 0.634 / 33,822 / 0 | 0.505 / 25,806 / 4 | 0.563 / 4,053 / 158 |
| LogDx blind | 27 | 0.576 / 2,772 / 0 | 0.992 / 1,241,066 / 0 | 0.529 / 384,563 / 0 | 0.330 / 77,769 / 6 | 0.571 / 6,852 / 6 |
| LogDx dev | 8 | 0.438 / 2,368 / 0 | 1.000 / 515,013 / 0 | 0.529 / 98,917 / 0 | 0.465 / 21,378 / 1 | 0.419 / 6,782 / 0 |
| TOE blind | 47 | 0.947 / 3,308 / 0 | 0.952 / 13,710 / 0 | 0.881 / 8,022 / 0 | 0.739 / 8,827 / 1 | 0.502 / 3,524 / 2 |
| TOE dev | 149 | 0.774 / 3,287 / 0 | 0.982 / 11,286 / 0 | 0.858 / 7,419 / 0 | 0.705 / 7,554 / 2 | 0.579 / 3,679 / 3 |

ESR per KB of output:

| split | fasttest | caveman | headroom | rtk | tail |
|---|---:|---:|---:|---:|---:|
| BugsInPy blind | 0.334 | 0.126 | 0.225 | 0.035 | **0.339** |
| BugsInPy dev | **0.345** | 0.103 | 0.205 | 0.059 | 0.314 |
| LogChunks blind | **0.195** | 0.005 | 0.019 | 0.011 | 0.147 |
| LogChunks dev | **0.202** | 0.005 | 0.019 | 0.020 | 0.142 |
| LogDx blind | **0.213** | 0.001 | 0.001 | 0.004 | 0.085 |
| LogDx dev | **0.189** | 0.002 | 0.005 | 0.022 | 0.063 |
| TOE blind | **0.293** | 0.071 | 0.113 | 0.086 | 0.146 |
| TOE dev | **0.241** | 0.089 | 0.118 | 0.096 | 0.161 |

File:line location recall for fasttest:
- BugsInPy: 0.900 blind, 0.945 dev.
- TOE: 0.861 blind, 0.653 dev.
- LogDx: 0.500 blind, 0.000 dev (n=8).

Flaky detection: precision 1.0, recall 0.75 (24 pairs).

How to read this table:
- fasttest is the only arm with zero false greens on all eight splits.
- fasttest has the best ESR/KB on 7 of 8 splits. On BugsInPy blind, tail edges it (0.339 against 0.334).
- caveman scores the highest raw ESR because it keeps almost every byte: its compression ratio is 1.0–1.2×, up to 1.24 MB per item on LogDx. That costs 39 false greens on LogChunks.
- After the Phase 2 fix, the post-fix binary reproduces fasttest's ESR, bytes and fg on every split (`corpus.txt`).

Comparator versions:
- rtk 1.3.0.
- headroom 0.46.0, through its SmartCrusher wrapper.
- tail: the last 40 lines.
- caveman: rebuilt from upstream v5.1.0 `caveman-engine compress`. The earlier caveman arm used `caveman shrink -- <cmd>`, so its numbers are not comparable to this run.

## 2. Scale safety (real CI logs, plus adversarial cache mutations)

### BugSwarm Java + build-study Maven/Gradle (14,027 logs)

Script: `benches/corpus/eval_safety.py`. fasttest and tail ran on every log. rtk, headroom and caveman ran on a stratified sample of 600 logs per dataset, half fail and half pass.

Sources:
- BugSwarm: 400 fail/pass pairs (Maven 393, Gradle 7) of original Travis logs from `ucd-plse/On-the-Reproducibility@8268285`.
- build-study (OSF `umk3w`): 6,332 failing and 6,895 passing Maven/Gradle compile builds, including timeouts (code 124).

| dataset · tool | fail / pass logs | fasttest fg | tail fg | caveman fg | headroom fg | rtk fg | fasttest byte cr | fasttest token cr |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| BugSwarm · Maven | 393 / 393 | **0** | 3 | 0 | 0 | 0 | 129× | 150× |
| BugSwarm · Gradle | 7 / 7 | **0** | 0 | 0 | 0 | 0 | 80× | 88× |
| build-study · Maven | 4,884 / 5,770 | **0** | 8 | 3 | 1 | 1 | 10.9× | 10.4× |
| build-study · Gradle | 1,448 / 1,125 | **0** | 3 | 1 | 1 | 0 | 5.6× | 5.5× |

False-green rate on failing logs: **0 / 6,732 = 0.0%**. Compression ratios for the other arms are in `safety.txt`. On BugSwarm Maven, headroom reaches 10.5× and rtk 5.0×.

False reds on passing logs (7,295):

| exit | before fix (`52603e1`) | after fix (`b073115`) | meaning |
|---|---:|---:|---|
| 1 (red) | 766 | **245** | a passing log reported as failed |
| 5 (unverifiable) | 6,529 | 7,050 | no tests were observed |

- The fix: Maven prints compiler warnings such as deprecation and unchecked notes as `[WARNING] /x/File.java:[7,20] …`. `javac_site` read those lines as compile errors. It now accepts only `[ERROR]` lines. A regression test covers the change (`junit_fw.rs::tests`).
- The 245 exit-1 logs that remain have a real `error:` line in a build that still passed, for example javadoc or annotation-processor errors that do not fail the build. fasttest reports this as an exit/parse contradiction, by contract (ADR-008).
- Exit 5 is the V1 contract. build-study runs `-DskipTests`, so zero tests is expected. On BugSwarm, Travis logs carry no surefire XML, and the Maven text fallback reads failures but not pass counts. This is a known gap. It is conservative, because it never produces a false green.
- Blocker: no BugSwarm Python logs. `api.bugswarm.org` was unreachable from this host. The public reproducibility archive holds Java only.

### Adversarial cache hermeticity

`benches/perf/diffverify.py` on a freshly built `/tmp/perf-corpus/synthetic` gave **0/52 false greens** (95% upper bound 0.058). The result was the same on `52603e1` and on `b073115`.

## 3. Speed and cache floor

Binary: `52603e1`. The Phase 2 fix changes only javac line parsing, so these timings were not rerun.

`warm_floor.py`: warm cache-hit medians against a process floor of 1.09 ms (`fasttest --version`).

| scale | cargo | go | pytest | vitest |
|---|---:|---:|---:|---:|
| S | 4.86 ms | 4.73 ms | 4.84 ms | 4.60 ms |
| M | 4.97 ms | 4.98 ms | 4.94 ms | 4.93 ms |
| L | 5.80 ms | 5.10 ms | 5.31 ms | 5.11 ms |

All twelve are under 6 ms.

`wall.py --isolate-arms`, N=15, comparing the head binary with the M4 binary (`ckpt-m4-ship`). The table shows medians in ms.

| repo | edit_core bare / head | warm bare / head | head vs M4 on edits |
|---|---|---|---:|
| go S/M/L | 198 / 71 · 423 / 85 · 1,041 / 146 | 193 / 4.7 · 434 / 4.8 · 1,035 / 5.4 | 0.98–1.01 |
| pytest S/M/L | 203 / 233 · 262 / 316 · 538 / 717 | 203 / 4.9 · 261 / 4.8 · 543 / 5.7 | 0.99–1.02 |
| cargo S/M/L | 333 / 619 · 3,848 / 11,554 · 20,545 / 15,794 | 82 / 4.7 · 213 / 5.3 · 506 / 95 | 0.68–1.05 |

- No edit path regressed against M4.
- pytest edits cost 1.13–1.33× bare. The same overhead was present in M4.
- cargo edit_core is dominated by compile variance (bare cargo-M ranged 1.5–14.5 s).
- The cargo-L warm median of 95 ms comes from the first ~9 iterations. The steady state is about 6 ms on both binaries.
- One bench fix: bare pytest now runs as `python -m pytest`, because plain `pytest` failed collection on these fixtures with exit 2.

## 4. Live 5-agent blind showdown

Binary: `b073115` (sha256 `c2dc27e5…`), installed with `./scripts/install.sh --skip-build`.

Setup:
- Model: `openkodo/deepseek-v4.1-flash-1017` at high effort. `model_verified` was 1.0 on all 112 trials.
- `--max-turns 25`, `--max-workers 4`. httpx ran with 1 worker because its tests bind port 8000.
- pi ran clean: `-ne -ns -np -nc --no-mcp --no-themes --no-session`.
- Paired AB/BA interleave.

Tasks are new, blind, and use different files from M4 (`benches/live/tasks_gauntlet.json`). Each task was preflight-verified: it fails when mutated and passes when reverted.

| task | mutation | failing raw output |
|---|---|---:|
| bat `src/preprocessor.rs` | tab-width off by one | 31.9 KB |
| hugo `common/paths/path.go` | `Sanitize` hyphen tracking | 124.9 KB |
| httpx `httpx/_utils.py` | 2 bugs: bool casing + `unquote` | 230.2 KB |
| immer `src/utils/common.ts` | `is()` signed-zero logic | 624.6 KB |

The immer/droid rep-2 pair hit `Connection error` on both arms before the first turn. That pair was rerun once, and the rerun replaces it. This was the only rerun.

### Core matrix: 4 repos × 5 agents × 2 arms × N=2 (80 trials, 40 pairs)

| metric | bare med [IQR] | fasttest med [IQR] | paired median Δ (ft − bare) | 95% CI | Wilcoxon p |
|---|---|---|---:|---|---:|
| pass_rate | 0.950 | 0.975 | 0 (mean +0.025) | [0, 0.075] (mean) | 1.00 |
| first_loc | 0.175 | 0.250 | 0 (mean +0.075) | [−0.10, 0.25] (mean) | 0.46 |
| turns | 11.0 [5.2] | 10.0 [8.2] | −1 | [−2, 1] | 0.92 |
| wall clock | 79.7 s [47.7] | 71.3 s [57.5] | −5.6 s | [−20.6, 4.1] s | 0.13 |
| total tokens | 308k | 275k | −28.6k | [−52.8k, 6.2k] | 0.43 |
| input uncached | 10,508 | 11,459 | −258 | [−1,313, 1,385] | 0.95 |
| input cached | 294,132 | 263,871 | −29.2k | [−51.8k, 7.1k] | 0.43 |
| reasoning | 378 | 442 | 0 | [0, 0] | 0.15 |
| output | 1,712 | 1,548 | −185 | [−365, −38] | 0.053 |

raw_fallbacks:
- fasttest: 1 (opencode, immer r1).
- bare: not counted, because it runs the runner by design.

Per agent (bare / fasttest):

| agent | pass | first_loc | turns | wall | tokens |
|---|---|---|---|---|---|
| pi | 0.88 / **1.00** | 0.00 / **0.75** | 9.0 / **8.0** | 65.9 / **57.6** s | 90k / **54k** |
| prime-agent | 1.00 / 1.00 | 0.25 / 0.25 | 14.5 / **11.0** | 79.6 / **66.8** s | 403k / **305k** |
| droid | 1.00 / 1.00 | **0.38** / 0.00 | 9.5 / **9.0** | 68.9 / **62.6** s | 193k / **189k** |
| omp | 1.00 / 1.00 | 0.12 / 0.12 | **9.0** / 14.5 | 94.8 / **72.3** s | **308k** / 483k |
| opencode | 0.88 / 0.88 | 0.12 / 0.12 | **12.5** / 16.5 | **83.3** / 85.9 s | **478k** / 596k |

Per repo (bare / fasttest):

| repo | pass | turns | wall | tokens |
|---|---|---|---|---|
| bat | 1.00 / 1.00 | 8.5 / 8.0 | 103.7 / 102.1 s | 245k / 238k |
| hugo | 1.00 / 1.00 | 10.5 / 8.5 | 59.7 / 43.1 s | 301k / 250k |
| httpx | 0.80 / 0.90 | 13.5 / 14.0 | 99.3 / 68.3 s | 378k / 404k |
| immer | 1.00 / 1.00 | 13.5 / 15.0 | 64.1 / 86.9 s | 360k / 356k |

Failures:
- bare pi on httpx r1 timed out after one turn.
- opencode hit max_turns on httpx r2 in both arms.

### Reference matrix: droid + prime-agent × headroom/rtk × N=2 (32 trials)

This table compares against the core-matrix bare and fasttest rows for the same two agents, n=16 per arm.

| arm | pass | first_loc | turns | wall | tokens | input uncached | input cached | reasoning | output |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| bare | 1.000 | **0.312** | 12.0 | 68.9 s | 297k | 10,217 | 282,764 | 87 | 1,802 |
| **fasttest** | **1.000** | 0.125 | **10.0** | **63.3 s** | **249k** | **8,981** | **237,302** | 200 | 1,704 |
| headroom | 0.938 | **0.312** | 12.0 | 97.8 s | 318k | 11,034 | 305,305 | 107 | 1,682 |
| rtk | 0.938 | **0.312** | 14.5 | 67.9 s | 375k | 12,080 | 360,344 | 146 | 1,946 |

- On these two agents, fasttest beats headroom and rtk on pass rate, turns, wall clock and every input-token column.
- fasttest loses on first_loc. The loss comes entirely from droid: 0.38 on bare, 0.00 on fasttest, n=8. In the fasttest arm, droid opens the failing test file first after the summary.

### Why there was no Phase 4 pivot

Every core ship target is met. The gaps are first_loc for droid and turns/tokens for omp and opencode. Each gap rests on n=8 and no gap is significant. A product change chasing one of them, confirmed at N=2, would be overfitting.

Caveats:
- `first_loc` counts the first file inspected after the first test run. On these four tasks the failing assertion is in the test file, so a low value in either arm usually means the agent read the test first.
- openkodo reports reasoning as 0 or 1 for pi, omp and prime-agent, so the reasoning column is a lower bound for those agents.

## Reproduce

```sh
python3 benches/corpus/eval_corpora.py --bin <fasttest> --arms fasttest,tail,rtk,headroom,caveman --split all
python3 benches/corpus/eval_safety.py --bin <fasttest> --out safety.json
python3 benches/perf/diffverify.py --bin <abs fasttest> --out diffverify.json
python3 benches/perf/warm_floor.py <fasttest>
python3 benches/perf/wall.py --isolate-arms ...
python3 benches/live/preflight.py benches/live/tasks_gauntlet.json
python3 benches/live/harness.py --tier <t> --tasks <tasks> --agents prime-agent,pi,droid,omp,opencode --arms bare,fasttest --reps 2 --max-workers 4 --interleave-ab --out <out>
python3 benches/live/analyze.py <live.jsonl>... --pair bare,fasttest --by-agent --by-repo
```

Transcripts for all 114 live runs (112 counted, plus the 2 network-error trials that were replaced) are in `/tmp/m4_final_transcripts.tar.zst`. That archive is outside the repo.
