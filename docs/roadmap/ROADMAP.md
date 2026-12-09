# Roadmap

Each phase lists its objective, scope, dependencies, tasks, acceptance criteria, tests, benchmarks, security work and risks.

**Definition of Done (DoD) for every phase:**
- `scripts/verify.sh` is green.
- The phase acceptance criteria hold.
- The phase gate in `docs/verification/RELEASE_GATES.md` passes.
- ADRs are updated.
- No open Blocker or High review finding remains.

## Dependency graph
```
P0 ─► P1 ─┬─► P2 ─┬─► P3 ─► P6
          │       └─► P4 ─► P5
          └──────────────► P7 (needs P3)
P8 (isolation) needs P0 only, can run parallel after P1.
P9 needs P3+P4.
```

**Critical path: P0 → P1 → P2 → P3 → P6.** This is the path to a full, agent-usable product: CLI, MCP, safe selection and history.

**Parallel after P1:**
- P4 (more adapters)
- P8 (isolation)
- fixture capture
- the trim sidecar spike (part of P9)

## P0: Foundation
- **Objective.** Workspace, gates, and a process engine whose safety is proven.
- **Scope:**
  - the 4-crate workspace
  - `verify.sh` with the trim-2 guard, boundary `rg` checks, fmt, clippy and test
  - core model types
  - `RunStatus::derive`
  - the `exec` supervisor
  - store migration 0001
- **Dependencies:** none.
- **Tasks:**
  1. **rustix probe crate (ADR-003 gate).** Compile and run `kill_process_group`, `pidfd_open`, `set_child_subreaper`, the parent-death signal and `statvfs` (the free-space guard of ADR-004 item 10) on the pinned version. No `setrlimit`: `RLIMIT_FSIZE` is not used (ADR-003, R4-C4). The ADR-003 fallback is triggered only if a wrapper actually used fails.
  2. Workspace and lints, including the `clippy.toml` purity deliverable for `fasttest-core` (R4-U1): fully qualified `disallowed-methods` paths wired through workspace `[lints]`, plus a negative test that observes the lint failure.
  3. `Supervised` with file-backed streams, escalation, pidfd, orphan sweep (abnormal ends only) and the combined output-size cap.
  4. The `derive` truth table, against the canonical `DeriveInput` field list and exit mapping in ARCHITECTURE §2 (R4-P2); the proptest asserts that exact table.
  5. Store: migrations, the `running` row, `abandoned` recovery.
  6. `.fasttest` creation rules.
- **Acceptance:**
  - The exec tests pass on Linux: timeout, group kill, escapee swept, SIGINT flush, 1 GB flood capped, stdin EOF, non-UTF-8.
  - `derive` is exhaustive.
  - `verify.sh` fails when `trim-2` is modified.
- **Benchmarks:** wrapper overhead baseline (`true`).
- **Security:** T6, T7, T8, T12.
- **Risks:**
  - A rustix API gap. Mitigation: the ADR-003 fallback.
  - macOS differences. Mitigation: document them in `doctor`.

## P1: Distillation core and Tier-1 CLI
- **Objective.** `fasttest run`, `verify`, `failures`, `detail`, `raw`, `rerun` and `status` produce correct, budgeted output for cargo, nextest, igl, pytest, vitest, tsc and Generic.
- **Dependencies:** P0.
- **Tasks:**
  - **Parsing and grouping:**
    - the shared JUnit parser
    - the adapters, with the ADR-021 rules
    - frame classification
    - `fp1` fingerprints
    - grouping, ranking, redaction, sanitization, budget, snippets
  - **Command handling:**
    - the injection tiers and collision rules
    - the exit codes
    - rerun by test ids
    - `wrap`
  - **Fixtures:** captured real fixtures for every case in `TESTING.md`.
- **Acceptance:**
  - All goldens pass.
  - 50 identical failures produce 1 group with count 50.
  - Distinct literal values produce distinct groups (the `401`/`500` fixture).
  - Every summary is ≤ 4096 B.
  - A subset pass exits 7.
  - `verify` exits 0 only when V1 holds.
  - Rerun of pytest, cargo, nextest and vitest reruns exactly the failed ids.
- **Benchmarks:** raw bytes vs summary bytes on 3 real repos (first `bench.md` entries).
- **Security:** T2, T3, T4, T5, T9, T10, T11.
- **Risks:** runner-version drift. Mitigation: `fixture.toml` versions and a `doctor` version check.

## P2: MCP server
- **Objective.** Agent-native access with the same JSON as the CLI.
- **Dependencies:** P1.
- **Tasks:**
  - the hand-written JSON-RPC server
  - the 9 tools (CONTRACTS §3 / ADR-012, incl. `cancel_run`)
  - deadline-then-detach and `get_run_status`
  - cancel
  - progress
  - named suites
  - `command_not_allowed`
  - conformance transcripts from 2 clients
- **Acceptance:**
  - CLI/MCP parity is byte-identical.
  - A 10-minute run survives a 60 s client timeout through detach and long-poll.
  - Cancel kills the group within the grace period.
  - `tools/list` is ≤ 5 KB.
- **Security:** T1, T3, T5.
- **Risks:** MCP spec churn. Mitigation: the const version list and the ADR-002 trigger.

## P3: Safe selection
- **Objective.** `run --affected` never skips a needed test.
- **Dependencies:** P1. P2 is optional.
- **Tasks:**
  - tree hash and baseline refs
  - `scope_key`
  - the classifier
  - the cargo and go graph tiers
  - vitest and jest native tiers
  - `plan`
  - `--strategy failed-first`
- **Acceptance:**
  - Fixture repos prove each full-suite trigger.
  - A reverse-dependency crate change selects its dependents.
  - The baseline survives `git gc --prune=now`.
  - Worktrees work.
  - Every `Full` result has reasons.
  - A mutation test passes: an injected break in a dependent crate is always caught.
- **Benchmarks:** wall time full vs affected on 2 real repos.
- **Risks:** a missed dependency kind. Mitigation: the "unmapped → full" rule.

## P4: Tier-2 adapters
- **Scope:** go, jest, eslint, ruff, clippy, Maven, Gradle, dotnet TRX, playwright.
- **Dependencies:** P1.
- **Acceptance:** goldens for each, plus the stale-artifact test.

## P5: Reporter plugins
- **Scope:** the pytest plugin, plus vitest/jest reporters for streaming per-test events and exact ids (ADR-017).
- **Dependencies:** P4.
- **Acceptance:**
  - With the plugin missing, fasttest falls back to JUnit.
  - The plugin works under xdist.
  - It does not shadow repo modules.

## P6: History intelligence
- **Scope:** flaky scoring, regression detection, `history`, `flaky`, the `failed-first` ordering by risk, retention and GC with leases.
- **Dependencies:** P3.
- **Acceptance:**
  - A deterministic SQL test suite.
  - A flaky fixture is detected at the same tree.
  - A regression is detected only against a verified ancestor.

## P7: Coverage-tier selection (opt-in)
- **Scope:** `--select=coverage` for pytest (coverage.py contexts) and for Rust (`igl coverage`).
- **Dependencies:** P3, P6.
- **Acceptance:**
  - It is never the default.
  - A stale map forces a full run.
  - Its precision and recall are measured before it is exposed.

## P8: Strong isolation
- **Scope:** `--isolate=cgroup` (systemd-run scope, `cgroup.kill`), memory and CPU limits, and macOS parity notes.
- **Dependencies:** P0.

## P9: Ecosystem and team
- **Scope:**
  - the JSONL/OTLP export sink
  - the `fasttest-trim` sidecar and `RankHint`
  - the hermetic cache research spike
  - Windows Job Objects
  - release packaging

  Each item ships only when its benchmark justifies it.
- **Dependencies:** P3, P4.

## Work categories

| Category | Phases |
|---|---|
| Core engine | P0, P1 |
| Agent surface | P2 |
| Correctness/selection | P3, P7 |
| Breadth | P4, P5 |
| Intelligence | P6, P9 |
| Ops/platform | P8, P9 |
