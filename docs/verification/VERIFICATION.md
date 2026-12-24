# Verification Matrix

This file supersedes `docs/engineering/VERIFY.md`.

Before reporting any work done, or before pushing / opening a PR:
1. Run `bash scripts/verify.sh`. It runs, in order:
   1. the no-Go-vendored-source guard (ADR-041)
   2. `blood pkg fetch`
   3. `workspace.blood` and `package.lock` committed checks (T13 supply-chain gate, G4)
   4. the boundary `rg` checks
   5. `blood check`
   6. `blood test --release`
   7. `blood build fasttest.main --release -o .blood/release/fasttest`
   8. `--help` contract goldens
   9. MCP contract conformance (raw Python client + Node SDK client)
2. Report the literal result. Name any skipped or failed step.
3. Check the touched requirements in the matrix below.

## Local / CI parity (ADR-041)

`scripts/verify.sh` is the single verification gate. `.github/workflows/ci.yml`
installs Blood and the system packages, then runs `bash scripts/verify.sh` with no
extra checks, and `main` requires the `verify` status check (strict).

To enforce the gate locally:
- `scripts/install-hooks.sh` sets `core.hooksPath=.githooks`, so `.githooks/pre-push` runs `scripts/verify.sh` before every push.
- `scripts/create-pr.sh` refuses a dirty tree or `main`, runs `scripts/verify.sh`, pushes the branch, and only then calls `gh pr create`. If the local gate fails, no push and no PR happen.

| Requirement (hard constraint) | Mechanism | Evidence |
|---|---|---|
| Never silently skip tests | classifier → Full with reasons; S1–S3 | P3 fixture repos + mutation test |
| Never report success without verification | V1, exit codes 7 and 5, contradiction rules | `derive` truth table; contract goldens |
| Never merge distinct failures | `fp_strict` over the full message, masking VOLATILE only; cluster never merges | proptest + the `401`/`500` and `assert_eq` fixtures |
| Raw output recoverable | direct-to-file capture before parsing; `raw_pruned` error after retention | exec SIGKILL test; GC test |
| Every failure traceable | all occurrences stored; `detail` pagination | 10k-occurrence fixture |
| Bounded memory | line, message and frame caps; streaming parse | 100 MiB RSS test |
| No ML or network on the critical path | pure Blood core + no Go sidecar (ADR-041); no HTTP crate in core/exec/store | verify.sh no-Go guard + dependency list |
| No `unsafe` | `forbid` | lint |
| Summary ≤ budget | exact serialization measure | proptest |
| CLI and MCP agree | parity test | contract suite |
| Secrets not leaked | redaction + `read_raw` redaction | redaction goldens |

**Acceptance criteria per phase:** `docs/roadmap/ROADMAP.md`.

**Gates:** `RELEASE_GATES.md`.
