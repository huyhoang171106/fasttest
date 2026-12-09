# fasttest — Consolidated Plan (authoritative)

This plan is the result of 3 completed review rounds plus a final R4 audit (`r4-neon`), triaged in `docs/research/REVIEW_SUMMARY.md` §5. The reviewers were:
- **A:** agy with Gemini 4 Neon (High).
- **B:** opencode via `orca-cli`; canonical provenance (requested/served model) is in `REVIEW_SUMMARY.md` §1 — the served model is not independently confirmed (R4-F6).
- **Supplementary:** an R1 from agy with Claude Opus 5.5, superseded by user directive.

The reviews are in `docs/research/reviews/` and summarized in `docs/research/REVIEW_SUMMARY.md`.

## 1. Problem and thesis
Coding agents run test and build commands and receive tens to hundreds of KB of noisy output: ANSI codes, dependency frames, and the same failure repeated many times. They waste context, rerun full suites, and sometimes declare success on partial or unparsed results.

fasttest returns a **verified, budgeted, grouped** result:
- a summary of at most 4 KiB, with drill-down
- raw output that can always be recovered
- honest selection that never skips needed tests

How much this reduces token usage is a hypothesis until it is measured (`docs/research/BENCH_ASSUMPTIONS.md`).

## 2. Non-negotiables
These map to the verification matrix:
1. Never silently skip tests.
2. Never report success without full verification (V1, exit 7).
3. Never merge distinct failures (`fp_strict`).
4. Raw output stays recoverable within retention.
5. No ML and no network on the critical path.
6. Bounded memory.
7. No `unsafe`.

## 3. Architecture (detail: `docs/architecture/`)
- **Workspace** (ADR-001): 4 crates, one binary.
  - `core`: pure.
  - `exec`: supervisor; rustix, no unsafe.
  - `store`: SQLite WAL.
  - `fasttest` bin: service, select, config, cli, mcp.
- **Execution** (ADR-004):
  - Process group, stdin `/dev/null`, output written straight to files.
  - pidfd wait, SIGINT → SIGTERM → SIGKILL escalation, orphan sweep after abnormal ends, combined stdout+stderr size cap (no `RLIMIT_FSIZE`).
  - Optional cgroup isolation.
- **Adapters** (ADR-005, 021):
  - Structured sources first: JSON, JUnit, igl events.
  - Three injection tiers (argv, env/tool-config, text fallback) with collision rules.
  - A shared JUnit parser.
- **Distillation** (ADR-006, 015, 022):
  - `fp1` fingerprints: strict for grouping, stable for history, cluster as a hint only.
  - Exact-byte budget with levels L0–L2.
  - Redaction and sanitization.
- **Verdict** (ADR-007, 008):
  - V1 truth table.
  - Exit codes 0–7 with precedence `2>6>3>4>1>5>7>0`.
- **Selection** (ADR-009):
  - Baseline = the file manifest of the last verified run, hashed in Rust from `git ls-files` (no `git add`, no refs, no repo filters).
  - Graph and native tiers.
  - The classifier forces a full run whenever it is in doubt.
- **Storage** (ADR-010, 011): `$XDG_STATE_HOME/fasttest/workspaces/<hash>/` by default (in-repo `.fasttest/` only on opt-in), ULID ids, leases, resumable GC, `raw_pruned`.
- **MCP** (ADR-002, 012):
  - A hand-written sync server with 9 tools (incl. `cancel_run`), one active run per workspace by default.
  - Long runs return early and keep running (deadline-then-detach); `get_run_status` long-polls them.
  - No arbitrary commands over MCP: per-adapter flag allowlist; repo suites need `fasttest trust`.
- **Optional intelligence** (ADR-016): opt-in sidecars only. trim-2 is used untouched, via the Go sidecar.

## 4. Roadmap (detail: `docs/roadmap/ROADMAP.md`)
| Phase | Content |
|---|---|
| P0 | foundation and process engine |
| P1 | distillation + Tier-1 CLI |
| P2 | MCP |
| P3 | safe selection |
| P4 | Tier-2 adapters |
| P5 | reporter plugins |
| P6 | history intelligence |
| P7 | coverage selection (opt-in) |
| P8 | cgroup isolation |
| P9 | ecosystem and team |

- **Critical path:** P0 → P1 → P2 → P3 → P6.
- **First task:** the rustix API probe (ADR-003 gate).
- **Release gates:** v0.1 after P2, v1.0 after P6 (`docs/verification/RELEASE_GATES.md`).

## 5. Open questions (`docs/decisions/OPEN.md`)
U1–U6 each have a default, so none of them blocks P0.

## 6. Blockers
None block P0. Known risks:
- rustix API coverage; there is a fallback.
- Some runner behaviours (A R1 probes) are reviewer-verified only. The lead re-verifies them at fixture capture.
