# fasttest

[![verify](https://github.com/huyhoang171106/fasttest/actions/workflows/ci.yml/badge.svg)](https://github.com/huyhoang171106/fasttest/actions/workflows/ci.yml)

A single Rust binary that wraps test/build/lint commands and returns a small,
verified, structured summary (plus recoverable raw output). See `PLAN.md` for
the authoritative plan and `docs/` for architecture, ADRs and contracts.

Status: **P0 scaffold only.** The 4-crate workspace compiles and the
verification gate is green; domain logic (P0 tasks 1-6 in
`docs/roadmap/ROADMAP.md`) is not implemented yet.

## Layout

```
crates/fasttest-core/    pure domain core (no I/O)
crates/fasttest-exec/    process supervisor (rustix, no unsafe)
crates/fasttest-store/   SQLite WAL store
crates/fasttest/         bin: src/{service,select,config,cli,mcp}
trim-2/                  vendored Go code, read-only (ADR-016)
```

## Build and verify

Requires `igl`, `fd` and `rg` (`cargo` works as a fallback if `igl` fails).

```sh
scripts/verify.sh   # trim-2 guard + boundary check + igl fmt/clippy/test
scripts/smoke.sh    # build + run the binary once; log in .fasttest/smoke.log
```

`scripts/smoke.sh` is the single entry point for exercising the app the way
a user would (currently: builds and exits 0; extend it as the CLI lands).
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
