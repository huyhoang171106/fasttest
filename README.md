# fasttest

[![verify](https://github.com/huyhoang171106/fasttest/actions/workflows/ci.yml/badge.svg)](https://github.com/huyhoang171106/fasttest/actions/workflows/ci.yml)

A single Rust binary that wraps test/build/lint commands and returns a small,
verified, structured summary (plus recoverable raw output). See `PLAN.md` for
the authoritative plan and `docs/` for architecture, ADRs and contracts.

Status: **P0–P9 complete.** CLI + MCP (9 tools) over cargo, nextest,
igl, pytest, vitest, jest, go, tsc, eslint, ruff, clippy, Maven,
Gradle, dotnet and Playwright; safe selection (`--affected`),
history/flaky intelligence, reporter plugins (opt-in), opt-in
cgroup isolation (Linux), JSONL export sink, and the optional
Go RankHint sidecar in `tools/fasttest-trim/`. `fasttest verify`
on this repo exits 0. Phase-by-phase evidence (gates, tests,
measurements) is in `docs/roadmap/PROGRESS.md`; every performance
number is in `docs/verification/bench.md` (e.g. stripped release
binary 7.28 MiB, and 12.8–24.2x raw-vs-summary bytes at 100
injected failures — under 1x at 1 failure, honestly).

## Layout

```
crates/fasttest-core/    pure domain core (no I/O)
crates/fasttest-exec/    process supervisor (rustix, no unsafe)
crates/fasttest-store/   SQLite WAL store
crates/fasttest/         bin: src/{service,select,config,cli,mcp}
tools/fasttest-trim/     optional RankHint Go sidecar (ADR-016/026)
trim-2/                  vendored Go code, read-only (ADR-016)
```

## Known limitations (honest list)

- **Windows: unsupported.** Job Objects are not shipped;
  `fasttest doctor` says so. No Linux guarantee (pidfd, subreaper,
  cgroup) applies there.
- **macOS: best-effort.** Process-group supervision only, orphans
  reported as unknown, no cgroup. The macOS code paths are
  exercised only by unit-level wording tests — they are recorded
  as unexecuted-on-host in PROGRESS.md, never claimed as run.
- **OTLP sink and hermetic cache: deferred** (measured rationale
  in bench.md P9 entry / ADR-026). JSONL export ships instead.
- **`cargo deny` has not been run** — the tool is absent on the
  build host (known G4 gap, listed in CHANGELOG.md).
- Coverage-tier selection (`--select=coverage`) is deferred:
  always Full with `coverage_tier_deferred` (ADR-024).

## Build and verify

Requires `igl`, `fd` and `rg` (`cargo` works as a fallback if `igl` fails).

```sh
scripts/verify.sh   # trim-2 guard + boundary check + igl fmt/clippy/test
scripts/smoke.sh    # build + run the binary once; log in .fasttest/smoke.log
```

`scripts/smoke.sh` is the single entry point for exercising the app the way
a user would (builds, then runs `--help` as the smoke probe).
GitHub Actions runs the same gate via `cargo` (`.github/workflows/ci.yml`);
`pre-commit install` runs `verify.sh` locally; `.devcontainer/` gives the
reproducible Rust environment.

## Agents and Missions

Agent instructions live in `AGENTS.md`. The repo has an `origin` remote, so
`/readiness-report` can score it. A small bounded trial mission
(`RunStatus::derive`, P0 task 4) is ready to run headless:

```sh
droid exec --mission -f docs/missions/trial-derive.md
```

The full P0-P9 build brief is `goal.md`; do not run it as a first trial.

Never edit `trim-2/`. Never commit `.env` or `openkodo.txt` (both gitignored).
Read `AGENTS.md` before changing anything.
