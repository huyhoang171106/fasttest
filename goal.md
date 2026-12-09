# GOAL: Build the complete fasttest, every phase P0–P9

You are the implementation lead for fasttest at `/home/hoang/fasttest`. The design is frozen. Your job is to build the **full product described in the docs**, every phase in `docs/roadmap/ROADMAP.md` from P0 to P9. This is not an MVP: a phase is done only when all of its acceptance criteria pass, not when "the basics work".

## 1. Read first, in this order (no code before this)
1. `AGENTS.md`: mandatory rules. They override anything in this file.
2. `PLAN.md`: summary, architecture, critical path.
3. `docs/decisions/ADR.md` (ADR-001…022) and `docs/decisions/OPEN.md`: settled decisions, rejected alternatives, open questions with defaults.
4. `docs/architecture/ARCHITECTURE.md` and `docs/architecture/CONTRACTS.md`: the system and every public contract (CLI, exit codes, JSON, MCP, config, DDL).
5. `docs/engineering/`: `STANDARDS.md`, `TESTING.md`, `SECURITY.md`, `PERFORMANCE.md`, `AGENT_WORKFLOW.md`.
6. `docs/roadmap/ROADMAP.md`: phases and their acceptance criteria.
7. `docs/verification/`: `VERIFICATION.md`, `RELEASE_GATES.md`, `BENCHMARKS.md`, `bench.md`.
8. `docs/research/RESEARCH.md`, `docs/research/REVIEW_SUMMARY.md`, `docs/research/BENCH_ASSUMPTIONS.md`.
9. `docs/research/reviews/r4-neon.md`: an unprocessed final audit. Triage it before P0, as described in §3.

After reading, write `docs/roadmap/PROGRESS.md` with:
- a checklist of every phase and every acceptance criterion
- the critical path
- the first 5 concrete tasks

## 2. Hard rules (summary; `AGENTS.md` wins on conflict)
- Use `igl` for Rust (`igl check|build|test|clippy|fmt`). Fall back to `cargo` only if `igl` fails, and say so.
- Use `rg` and `fd`. Never use `grep` or `find`.
- Never modify `trim-2/`.
- Never read, print, copy or commit `openkodo.txt`, `.env` or any credential file.
- No external model API on the critical path.
- No `unsafe` (ADR-003). If a rustix wrapper is missing, follow the ADR-003 fallback with an ADR amendment.
- **Public contract change:** bump `schema_version`, update the goldens and add an ADR, all in the same change.
- Never weaken V1 (ADR-007), the exit codes (ADR-008) or the fingerprint rules (ADR-006) to make a test pass.
- Every behavior change ships with a test. Every bug fix ships with a regression test that fails before the fix.
- **New dependencies:** only per `STANDARDS.md` §2.4.
- **Numbers:** no performance or token-reduction claim unless `docs/verification/bench.md` holds the measurement.
- **Facts:** label claims as verified, experiment or hypothesis. Re-verify every reviewer `[V]` probe with a real fixture before relying on it (ADR-021).
- **Disk:** check `df -h ~` before heavy builds. Clean with `igl clean` / `igl cas gc` when free space is under 30 GB.

## 3. Proceed: the execution loop
Work autonomously. Do not stop to ask unless a stop condition in §5 applies.

0. **Triage R4.** Read `r4-neon.md`. For each finding:
   - If it is a real contradiction or a blocker, fix the docs (an ADR if it touches a contract).
   - Otherwise record why it was rejected, in `REVIEW_SUMMARY.md` §5.
   - Keep this to one pass. Do not reopen the design.
1. **Pick work.** Take the next unchecked item in `PROGRESS.md`, following the critical path P0 → P1 → P2 → P3 → P6, then the remaining phases. The first P0 task is the rustix probe crate (ADR-003 gate).
2. **Test first.** Write the failing test before the code:
   - contract goldens for anything in `CONTRACTS.md`
   - fixtures captured from real runners under `tests/fixtures/<fw>/<case>/`
   - proptest for fingerprints and `RunStatus::derive`
3. **Implement.** Write the smallest code that makes the test pass, in the crate that owns it (ADR-001 boundaries). Read every caller before changing a signature.
4. **Verify.** Run `scripts/verify.sh`. Fix until green. Never skip or disable a step; if a step can't run, record it as failed.
5. **Record:**
   - Check the item off in `PROGRESS.md`.
   - New decisions go in `ADR.md`, not in code comments.
   - Measurements go in `bench.md`.
6. **Close the phase.** When all of a phase's criteria pass, run its release gate from `RELEASE_GATES.md` (G0–G4). Write a 5-line phase report in `PROGRESS.md`: what shipped, what was measured, verify.sh result, known gaps. Then move to the next phase.
7. **Repeat** until every phase P0–P9 is checked.

When an open question in `OPEN.md` is hit, use its documented default. Note the choice in `PROGRESS.md` and continue.

**False-green stop rule** (`RELEASE_GATES.md`): if any test shows fasttest reporting `verified: true` or exit 0 for a run that actually failed, stop all feature work. Fix it with a regression test before anything else.

## 4. Definition of done (whole goal)
- [ ] Every ROADMAP phase P0–P9 meets every one of its acceptance criteria.
- [ ] `scripts/verify.sh` is green on a clean checkout.
- [ ] Every adapter in ARCHITECTURE §4 has real-runner fixtures, including the failure, timeout, crash and empty-suite cases.
- [ ] CLI and MCP: all commands and all 9 tools match `CONTRACTS.md`, enforced by goldens. MCP is tested from at least 2 real clients.
- [ ] Security cases T1–T13 in `SECURITY.md` each have a passing test.
- [ ] `bench.md` holds real measurements on at least 3 real repos (cargo, pytest, vitest): raw bytes vs summary bytes, and full vs `--affected` wall time.
- [ ] `fasttest verify` runs against fasttest's own repo and exits 0.
- [ ] The optional trim-2 Go sidecar (`tools/fasttest-trim/`) builds and passes its contract test, with `trim-2/` unchanged (checksum guard).
- [ ] `PROGRESS.md` final report lists:
  - what shipped
  - all measurements
  - any criterion not met, with the real reason

## 5. Stop conditions (the only reasons to stop and ask)
- A task needs a credential, network publishing, or an irreversible action outside the repo.
- A required change would violate a hard rule in §2 or `AGENTS.md`.
- The false-green rule fired and the fix needs a contract decision.
- The same blocker survives 3 different fix attempts.

In each case, state 1 blocker and 1 question, then stop. Otherwise, keep going.
