# Trial mission: `RunStatus::derive` truth table (P0 task 4)

A deliberately small first mission to prove the Mission pipeline (plan ->
implement -> validate) on this repo before running the full `goal.md`.
One feature, one milestone.

## Goal

Implement `RunStatus::derive` in `crates/fasttest-core` as the sole
constructor of `RunStatus`, encoding invariant V1 (ADR-007) and the
ADR-008 exit-code table. Pure function, no I/O, no new dependencies.

## Read first

- `AGENTS.md` (mandatory rules; they win on any conflict)
- `docs/decisions/ADR.md` ADR-007 (V1 conditions) and ADR-008 (exit codes,
  precedence `2>6>3>4>1>5>7>0`, contradiction rules, `--flaky`,
  `--allow-unverified`)
- `docs/architecture/CONTRACTS.md` section 1 (exit-code table is normative)
- `docs/architecture/ARCHITECTURE.md` section 2 (model sketch) and
  `docs/research/reviews/r4-neon.md` finding R4-P2: `DeriveInput` was
  never defined, so defining it concretely is part of this task.

## Deliverables (only these)

1. In `crates/fasttest-core` only:
   - the input/output types the sketch in ARCHITECTURE section 2 needs:
     `Verdict`, a scope-kind representation, `InvocationKind`,
     `Evidence` (ordered `Heuristic < Parsed < Structured`),
     `ExitAgreement` (+ `Contradiction`), `DeriveInput`, `RunStatus`;
   - `DeriveInput` with one named field per ADR-007 V1 condition: scope
     kind, candidate verdict, minimum outcome-bearing evidence,
     exit agreement, invocation kind, `tests_run`, error-severity
     diagnostic count (Build/Lint), doctest-coverage completeness (or
     explicit waiver), plugin-loaded flag, plus the ADR-008 modifiers
     `allow_unverified` and flaky-pass flag;
   - `RunStatus::derive(DeriveInput) -> RunStatus` implementing:
     - `verified` iff **every** V1 condition holds (ADR-007 list);
     - exit 0 iff verified; unverified pass -> 7, except
       `allow_unverified` turns 7 into 0 for Full/Affected/Rerun scopes
       only (never Wrap), JSON-level `verified:false` unchanged;
     - `PassedWithFlaky` -> 1 by default, 0 with the flaky-pass flag;
     - `Failed` or a Contradicts agreement -> 1 (contradiction never
       yields verified/exit 0);
     - `Timeout`/`Interrupted`/`OutputLimit` -> 4; `InfraError` -> 3;
       `Unparsed`/`NoTests` -> 5; `Internal` -> 6;
     - where rules collide, ADR-008 precedence decides
       (`6>3>4>1>5>7>0`); encode that order explicitly, do not rely on
       match-arm order accidents.
2. Tests in the same crate (test-first):
   - one golden row per ADR-008 exit code 0,1,3,4,5,6,7, plus flaky
     default/pass and allow-unverified rows;
   - an exhaustive invariant sweep over the finite input enums
     (verdict x scope kind x evidence x exit agreement x invocation x
     tests_run {0,>0} x plugin x doctest states) asserting:
     (a) `verified => exit_code == 0` and every V1 condition holds;
     (b) `verified` holds **iff** every V1 condition holds;
     (c) never `verified == true` with a Contradicts agreement
     (false-green guard);
   - no new dependencies: a plain exhaustive loop, not proptest
     (STANDARDS section 2.4 would need its own justification).
3. `docs/architecture/ARCHITECTURE.md` section 2: replace the
   `DeriveInput` placeholder with the concrete field list actually
   implemented, so R4-P2 is closed by documentation matching code.

## Hard constraints

- Only `crates/fasttest-core/**` and the ARCHITECTURE section 2 note may
  change. No CLI/MCP/store/exec code, no CONTRACTS.md change, no
  `SCHEMA_VERSION` bump (this implements the existing v1 contract;
  it does not change it), no new crates or dependencies, no `unsafe`.
- Never weaken V1, the exit-code table, or precedence to make a test
  pass. If the spec seems contradictory (e.g. flaky-pass exit 0 vs
  verified=false), encode ADR-008 as written (`verified:false`,
  exit 0) and cover it with a named test.
- Never touch `trim-2/`; never read or commit `.env` / `openkodo.txt`.

## Validation (single milestone)

- `scripts/verify.sh` green, all steps run, literal result reported.
- `scripts/smoke.sh` green (binary still scaffold; this mission changes
  only the pure core, so no user-testing beyond smoke is meaningful).
- False-green stop rule (goal.md): any test showing `verified:true` or
  exit 0 for a run whose V1 conditions do not all hold stops the mission.
