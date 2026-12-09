# Agent Workflow

Applies to coding agents implementing fasttest.

1. **Orient.** Read `AGENTS.md`, `PLAN.md`, then the roadmap phase you are working on. Read every ADR that phase cites.
2. **Scope.** Do one roadmap task per change. Do no unrelated refactors.
3. **Test first.** For a behavior change, write a failing test or golden first. For a bug, write a regression test that fails before the fix.
4. **Implement** inside the owning crate (ARCHITECTURE §1). If the change needs a new cross-crate edge, a new dependency, or a contract change, stop and write an ADR first.
5. **Verify.** Run `scripts/verify.sh`. Report its literal result, and name any step that was skipped.
6. **Record.** New decisions go in `docs/decisions/ADR.md`. Measurements go in `docs/verification/bench.md`. Neither goes in code comments.
7. **Done** means the phase acceptance criteria in `docs/roadmap/ROADMAP.md` are met and the release gates in `docs/verification/RELEASE_GATES.md` hold for that phase.

**Forbidden:**
- editing `trim-2/`
- reading `openkodo.txt` or `.env`
- publishing unmeasured numbers
- weakening V1 or the exit codes to make a test pass

**Using fasttest on itself (from P1).** Run `fasttest run -- igl test`. When it exits 7, run `fasttest verify` before you claim green.
