<div align="center">

# fasttest

**Verified, distilled test, build and lint runs for AI coding agents.**  
One Rust binary (`7.28 MiB` stripped). It wraps 15+ runners, keeps summaries under `4,096 B`, and stores every raw byte so nothing is lost.

<p>
  <a href="https://github.com/huyhoang171106/fasttest/actions/workflows/ci.yml"><img src="https://github.com/huyhoang171106/fasttest/actions/workflows/ci.yml/badge.svg" alt="verify"></a>
</p>

<p>
  <a href="#results">Results</a> &bull;
  <a href="#install">Install</a> &bull;
  <a href="#usage">Usage</a> &bull;
  <a href="#features">Features</a> &bull;
  <a href="#more-measurements">More measurements</a> &bull;
  <a href="#known-limitations">Limitations</a> &bull;
  <a href="#build-from-source">Build</a>
</p>

</div>

---

Test output is mostly noise for an agent: passing lines, progress bars and the same stack trace repeated many times. fasttest runs the command, groups failures by cause, and gives the agent a short summary with the failing `file:line` and the expected vs actual values. The raw log is stored locally, with secrets redacted, so the agent can open any failure group or byte range when it needs more.

- **Honest exit codes.** `0` means the run is verified green. `1` means failures. `7` means it passed but fasttest could not verify the whole scope. A summary never reports green when the runner failed.
- **Bounded output.** About 4 KB instead of about 100 KB at 100 failures: **12.8–24.2×** smaller.
- **Nothing hidden.** `fasttest failures`, `fasttest detail` and `fasttest raw` drill down from the summary to the exact bytes.

<p align="center">
  <img src=".github/assets/demo.gif" alt="fasttest terminal demo: raw pytest vs fasttest run --runner pytest and fasttest failures" width="820">
</p>

---

## Results

A clean `pi` agent fixed 3 planted bugs per task in a sandbox, 10 trials per tool and task. Every arm used the same model, sandbox and tasks. The arms differed only in how the agent ran tests: the raw command (bare), fasttest, `rtk test`, the headroom and caveman wrappers, or the raw command plus the ponytail skill text in the system prompt.

<p align="center">
  <img src=".github/assets/compare.svg" alt="Median total agent tokens to fix 3 bugs, clean pi, 10 trials per tool and task. hugo: fasttest 112k (2.26x vs bare), caveman 218k, ponytail 220k, bare 254k, rtk 349k, headroom 350k. immer: rtk 524k, fasttest 533k, ponytail 538k, bare 579k, caveman 665k, headroom 842k. Pairs with fewer tokens than bare: fasttest 17/20 (p 0.003), ponytail 15/20 (p 0.041), rtk 11/20, caveman 7/20, headroom 4/20" width="820">
</p>

- **hugo (Go):** fasttest needed 2.26× fewer tokens than bare in this run. Pooled over 30 pairs from three runs: bare 240k vs fasttest 112k, **2.13×**, fasttest used fewer tokens in 29/30 pairs (sign test p < 0.0001). That is about the same as an agent that is told the exact bug lines (111k).
- **immer (TypeScript):** results vary a lot from run to run. This run gave only 1.09×. Pooled over 45 pairs from four runs: bare 635k vs fasttest 421k, **1.51×**, 35/45 pairs (p = 0.0002). All 90 trials passed.
- **Other tools:** only fasttest and ponytail used fewer tokens than bare in a significant share of pairs. rtk, caveman and headroom did not. Caveman failed 2 hugo trials. Every other trial passed.

Method, raw data and per-run tables: [docs/verification/bench.md](docs/verification/bench.md).

---

## Install

[scripts/install.sh](scripts/install.sh) builds `fasttest` into `~/.local/bin`. It also registers the MCP server (`fasttest mcp`) and adds [AGENTS.snippet.md](docs/integrations/AGENTS.snippet.md) to every coding agent it finds: Claude Code, Codex, Factory Droid, Pi, Prime Agent, Antigravity/Gemini, OpenCode and Cursor.

```sh
./scripts/install.sh                     # from a local clone
curl -fsSL https://raw.githubusercontent.com/huyhoang171106/fasttest/main/scripts/install.sh | bash
```

Flags: `--dry-run`, `--skip-build`, `--bin-dir <dir>`, `--no-mcp`, `--no-instructions`, `--uninstall`. Running it again is safe.

---

## Usage

### CLI

Put `fasttest` in front of the command you already use:

```sh
fasttest cargo test
fasttest pytest -x
fasttest npx vitest run
fasttest go test ./...
```

Then drill down:

```sh
fasttest failures                 # failure groups, grouped by cause
fasttest detail <group-ref>       # every occurrence of one group
fasttest raw last --stream stdout # raw bytes, redacted
fasttest rerun <run-id>           # rerun only the failed tests
fasttest verify                   # full scope, no plugins, exits 0 only when verified
```

| Exit | Meaning |
|---:|---|
| 0 | Verified pass, or a pass of the scope you asked for |
| 1 | Test, build or lint failures |
| 2 | Usage or config error |
| 3 | Infra error (spawn failed, runner aborted) |
| 4 | Timeout, interrupt or output limit |
| 5 | Unverifiable (unparsed output, zero tests) |
| 6 | fasttest internal error (raw output kept) |
| 7 | Passed, but not verified (`rerun`, `--affected`, `wrap`) |

### MCP server

```json
{
  "mcpServers": {
    "fasttest": { "command": "fasttest", "args": ["mcp"] }
  }
}
```

9 tools over stdio: `run_tests`, `rerun_failed`, `get_run_status` (long-polls up to 50 s), `get_failures`, `get_failure_detail`, `read_raw` (redacted window of at most 64 KiB), `plan_tests`, `test_history`, `cancel_run`.

---

## Features

| | |
|---|---|
| **Runners** | `cargo`, `nextest`, `igl`, `pytest`, `vitest`, `jest`, `go`, `tsc`, `eslint`, `ruff`, `clippy`, Maven, Gradle, `dotnet`, Playwright |
| **Summaries** | Failures grouped by fingerprint. Each group lists the failing site `file:line` and expected vs actual. Small failing logs come back as one contiguous raw excerpt. |
| **Hermetic cache** | On by default for `run`. An unchanged tree replays the stored pass in about 5 ms. The cache key covers the toolchain, the installed packages and the ignored files. Turn it off with `--no-cache` or `FASTTEST_CACHE=0`. `verify` never uses the cache. |
| **Selection** | `--affected [--base <run>]`, `--strategy failed-first`, and `fasttest plan` (a dry run that starts nothing) |
| **History** | SQLite WAL store: `fasttest history`, `fasttest flaky`, `fasttest gc` |
| **Supervision** | `rustix` with no `unsafe`, `--timeout`, `--idle-timeout`, `--sweep-orphans`, optional Linux `cgroup` isolation (`--isolate cgroup`) |
| **Extensions** | Reporter plugins (`--plugin`, opt-in), JSONL export (`fasttest export`) |

---

## More measurements

Every number here is recorded in [docs/verification/bench.md](docs/verification/bench.md), [final-scorecard.md](docs/verification/final-scorecard.md) or [PROGRESS.md](docs/roadmap/PROGRESS.md).

### Summary size

<p align="center">
  <img src=".github/assets/bytes.svg" alt="Bar chart: at 100 failures, raw output is 98,146 B (cargo), 57,777 B (vitest), 52,551 B (pytest); fasttest summaries are about 4,050-4,094 B, 12.8x to 24.2x smaller" width="820">
</p>

| Corpus | Failures | Raw bytes | Summary bytes | Summary tokens | Raw / summary |
|---|---:|---:|---:|---:|---:|
| `cargo-self` | 1 | 63,228 | 1,596 | 507 | 39.6× |
| `cargo-self` | 100 | 98,146 | 4,049 | 1,609 | **24.2×** |
| `pytest` | 1 | 1,330 | 1,430 | 440 | 0.9× |
| `pytest` | 100 | 52,551 | 4,091 | 1,661 | **12.8×** |
| `vitest` | 1 | 2,646 | 1,407 | 484 | 1.9× |
| `vitest` | 100 | 57,777 | 4,094 | 1,619 | **14.1×** |

With 1 short failure the JSON envelope can be larger than the raw output (pytest, 0.9×). The savings grow with the number of failures and with how verbose the runner is.

### Accuracy on logged failures

<p align="center">
  <img src=".github/assets/gold.svg" alt="Gold corpora, 1,529 logs over 8 splits: false greens fasttest 0, headroom 0, rtk 18, caveman 39, tail 227; mean error recall per KB fasttest 0.252, tail 0.175, headroom 0.088, caveman 0.050, rtk 0.042" width="820">
</p>

| Test set | Result |
|---|---|
| Gold corpora: 1,529 logs, 8 splits, compared with rtk, headroom, caveman and `tail` | 0 false greens on every split. Best error recall per KB on 7 of 8 splits. |
| Real CI logs: 14,027 BugSwarm and Maven/Gradle build logs | 0 false greens on 6,732 failing logs |
| Cache hermeticity (`diffverify`) | 0 false greens in 52 cases |
| Warm cache hit (S/M/L × 4 runners) | 4.6–5.8 ms |

### Earlier live A/B runs (bare vs fasttest)

<p align="center">
  <img src=".github/assets/multibug.svg" alt="Multi-bug live A/B, 3 bugs per task, 18 pairs on clean pi: pass rate 0.83 vs 0.94, first file opened is a bug site 0.39 vs 0.56, median tokens 269k vs 232k, median turns 14 vs 15, median wall clock 86 s vs 87 s; token saving CI excludes zero, Wilcoxon p 0.089" width="820">
</p>

<p align="center">
  <img src=".github/assets/live.svg" alt="Live A/B over 40 paired trials, bare vs fasttest: pass rate 0.950 vs 0.975, first file opened is the bug 0.175 vs 0.250, median turns 11 vs 10, median wall clock 79.7 s vs 71.3 s, median tokens 308k vs 275k; no difference is significant" width="820">
</p>

| Run | Result (bare → fasttest) |
|---|---|
| Multi-bug, clean pi, 18 pairs, 3 bugs per task | Pass rate 0.83 → 0.94. Median tokens 269k → 232k (paired saving 57k, 95% CI [7k, 130k], p = 0.089). Turns and wall clock about even. |
| Single bug, 5 agents, 40 pairs | Pass rate 0.950 → 0.975. Median turns 11 → 10. Wall clock 79.7 s → 71.3 s. Tokens 308k → 275k. None of these differences is significant. |

### Project status

- P0–P9 are complete. `fasttest verify` on this repo exits `0`.
- E2E suite: 159 passed, 0 failed, 1 blocked (`VAL-COVISO-005`, a macOS branch that cannot run on a Linux host).
- Binary: `7.28 MiB` stripped (`12.86 MiB` unstripped). The budget is 10 MiB.

---

## Known limitations

- **Windows is not supported.** Job Objects are not implemented, and `fasttest doctor` says so.
- **macOS support is best effort.** fasttest supervises the process group only, reports orphans as unknown, and has no `cgroup` isolation. The macOS code paths are covered only by unit tests that check the wording of messages. They are not run on a Mac.
- **The cache can replay a stale pass** when a test depends on the network, the clock, randomness or files outside the repo and the toolchain directories. Use `--no-cache`, or run `verify`, which never replays (ADR-034).
- **There is no OTLP export.** JSONL export ships instead (ADR-026).
- **`--select=coverage` is not implemented yet.** It always runs the full scope and reports `coverage_tier_deferred` (ADR-024).
- **`cargo deny` has not been run.** The tool is not installed on the build host. This gap is listed in `CHANGELOG.md`.

---

## Build from source

Requires Blood v0.0.19+, `fd`, `rg`, `python3`, `node`, and `libsqlite3-dev`.

```sh
bash scripts/verify.sh      # no-Go guard, pkg fetch, check, test, build, goldens, MCP conformance
```

### Local verification and PR gate

`scripts/verify.sh` is the single gate for both local and GitHub Actions (`verify`). Branch protection requires `verify` on `main`.

```sh
scripts/install-hooks.sh    # pre-push hook runs scripts/verify.sh
scripts/create-pr.sh        # refuses dirty tree/main, runs verify, pushes, then gh pr create
```

If the local gate fails, `create-pr.sh` pushes nothing and opens no PR.

```
packages/fasttest_core/    pure domain core, no I/O
packages/fasttest_exec/    process supervisor + C FFI shim
packages/fasttest_store/   SQLite WAL store + C FFI shim
packages/fasttest/         CLI and MCP binary
```

[PLAN.md](PLAN.md) is the authoritative plan. [docs/](docs/) has the architecture, the ADRs and the public contracts.
