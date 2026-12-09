# Fasttest: Reviewer Brief (shared context for all review rounds)

## Product
Fasttest is a single Rust binary with a CLI and an MCP (stdio) interface. It wraps test and build commands for autonomous coding agents.

Goals:
- Run tests and builds reliably.
- Extract structured diagnostics.
- Group failures by root cause with stable fingerprints.
- Return a compact summary of about 4 KB or less, with file:line and a source snippet.
- Offer on-demand detail and preserve raw output.
- Rerun failed tests and select affected tests.
- Keep SQLite history.

Mature-product scope to consider:
- Flaky-test intelligence, regression detection and test prioritization.
- More ecosystems: Jest, Go, JVM, .NET, linters.
- Content-addressed caching and possibly remote or distributed execution.
- Team observability.

## Hard constraints
- Correctness beats test reduction. Never silently skip tests when selection is uncertain; fall back to the full suite and say so.
- No ML, embeddings or network on the critical path. An optional model-based ranking must sit behind an explicit interface.
- Never report success unless verification completed.
- Raw output is always recoverable.
- `trim-2/` (vendored Go code, a GBDT line selector) must not be modified.
- Distinct failures must never merge only because their messages look similar. Every group must trace back to its occurrences.
- The repo uses `igl` (a cargo-compatible Rust build wrapper). Linux is the primary target.

## Verified environment facts (2026-12-09)
- Toolchain and runners:
  - Rust is rustc 1.98.1. cargo-nextest is installed.
  - Go is 1.27.1, Node is 24.21, vitest is 5.1.2, pytest is 9.1.1, and Maven is 3.8.7.
  - tsc and dotnet are not installed globally.
- Crate versions: `rmcp` (the official Rust MCP SDK, tokio-based) is 3.12.1, and `rusqlite` is 0.43.0.
- Disk: 31 GB free.
- Libtest's `--format json` is unstable: it needs nightly or `-Z unstable-options`. nextest offers stable JUnit XML output and experimental `--message-format libtest-json`.
- `cargo build --message-format=json` (compiler diagnostics) is stable.
- Machine-readable outputs by runner:
  - pytest: `--junitxml`
  - vitest: `--reporter=json` and `vitest related <files>`
  - Jest: `--json`
  - Go: `go test -json` (stable)
  - Maven: surefire XML reports
  - .NET: TRX
  - tsc: `--pretty false`

## Prior art (from user research; the claims are not independently benchmarked)
- testmcp (r-marques): an MCP server with progressive disclosure: run_tests → get_failures → get_test_detail, plus rerun_failed, run_affected and parse_log.
- RTK: filters test output (`rtk test <cmd>`): strips ANSI, groups errors, uses per-framework parsers.
- cargo-mcp: structured cargo diagnostics through `--message-format=json`.
- Vitest: native `related` and `--changed`.
- rpytest: a persistent pytest daemon with warm runtime and affected reruns. Its claim is 1.9x on 480 tests.
- pytest-testmon: coverage-based test selection.

## Current draft decisions (to challenge)
See `docs/decisions/ADR.md` (originally `docs/engineering/DECISIONS.md`), `docs/engineering/STANDARDS.md` and `AGENTS.md` in this repo. Summary:
- Single crate, synchronous Rust.
- Prefer machine-readable runner output.
- Fingerprint = sha256(kind + first user frame file:line + normalized message).
- Delegate affected selection to native tools, with a full-suite fallback.
- No cross-run result caching.
- Raw logs saved in `.fasttest/runs/`.
- Exit codes 0–5.
- Four MCP tools that mirror the CLI.
- Open questions Q1–Q7.
