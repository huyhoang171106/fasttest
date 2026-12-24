# AGENTS.md — fasttest

fasttest is a single Blood binary (migrated from Rust in ADR-039). It wraps test, build and lint commands (cargo, nextest, igl, pytest, vitest, jest, go, tsc, and more) and distills their output into a small, verified, structured summary. It serves the same capabilities over a CLI and an MCP stdio server.

The words MUST and MUST NOT mark mandatory rules. SHOULD marks a recommendation.

## Read before working
1. `PLAN.md`: summary, architecture, critical path.
2. `docs/decisions/ADR.md` and `docs/decisions/OPEN.md`: settled decisions, rejected alternatives and open questions. Do not re-decide a settled item without a new ADR.
3. `docs/architecture/ARCHITECTURE.md` and `docs/architecture/CONTRACTS.md`: the system and the public contracts.
4. `docs/engineering/`: STANDARDS, TESTING, SECURITY, PERFORMANCE and AGENT_WORKFLOW.
5. `docs/roadmap/ROADMAP.md`: the phase you are working on and its acceptance criteria.
6. `docs/verification/`: the matrix, the release gates and the benchmark method.

## Mandatory rules
1. Read the code you change and every caller of a function whose signature you change. Use `rg -n` and `fd`; never use `grep` or `find`.
2. Use `blood` (v0.0.19+) for Blood builds and tests: `blood pkg fetch`, `blood check`, `blood test --release`, `blood build fasttest.main --release -o .blood/release/fasttest`. `scripts/verify.sh` finds Blood on `PATH` or at `/home/hoang/.blood/bin/blood`. Never commit `.blood/` build artifacts.
3. MUST NOT reintroduce vendored Go code or a `RankHint` sidecar (ADR-041). The repository is pure Blood plus the two C FFI shims.
4. MUST NOT read, print, copy or commit `openkodo.txt`, `.env` or any other credential file.
5. Change only what the task needs. No unrelated refactors, renames or reformatting.
6. MUST NOT change a public contract without doing three things in the same change: bump `schema_version`, update the goldens, and add an ADR. Public contracts are the CLI flags, exit codes, JSON schema, MCP tools, config keys and on-disk layout, as defined in `CONTRACTS.md`.
7. Every behavior change ships with a test. Every bug fix ships with a regression test that fails before the fix.
8. MUST NOT weaken V1 (ADR-007), the exit codes (ADR-008) or the fingerprint rules (ADR-006) to make a test pass.
9. Run `scripts/verify.sh` before reporting done. Report its real result. If any step was skipped or failed, say which one.
10. Record decisions in `docs/decisions/ADR.md`, not in code comments or chat.
11. Do not add a dependency without meeting `STANDARDS.md` §2.4.
12. Do not publish performance or token-reduction numbers unless `docs/verification/bench.md` contains the measurement.

## Layout
```
workspace.blood
package.lock
packages/
  fasttest_core/          (caps: [], pure core: model, adapters, distill)
  fasttest_exec/          (Linux process supervisor + pipe/posix_spawnp C FFI shim)
  fasttest_store/         (SQLite WAL store + artifact layout via libsqlite3 C FFI)
  fasttest/               src/{service,select,config,cli,mcp,adapters}/
tests/
  fixtures/<fw>/<case>/
  contract/
scripts/verify.sh
docs/
trim-2/                   (vendored, read-only)
tools/fasttest-trim/      (P9 Go sidecar)
```
