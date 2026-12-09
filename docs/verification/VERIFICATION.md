# Verification Matrix

This file supersedes `docs/engineering/VERIFY.md`.

Before reporting any work done:
1. Run `scripts/verify.sh`. It runs, in order:
   1. the trim-2 sha256 guard
   2. the boundary `rg` checks
   3. `igl fmt --check`
   4. `igl clippy --all-targets -- -D warnings`
   5. `igl test`
2. Report the literal result. Name any skipped or failed step.
3. Check the touched requirements in the matrix below.

| Requirement (hard constraint) | Mechanism | Evidence |
|---|---|---|
| Never silently skip tests | classifier → Full with reasons; S1–S3 | P3 fixture repos + mutation test |
| Never report success without verification | V1, exit codes 7 and 5, contradiction rules | `derive` truth table; contract goldens |
| Never merge distinct failures | `fp_strict` over the full message, masking VOLATILE only; cluster never merges | proptest + the `401`/`500` and `assert_eq` fixtures |
| Raw output recoverable | direct-to-file capture before parsing; `raw_pruned` error after retention | exec SIGKILL test; GC test |
| Every failure traceable | all occurrences stored; `detail` pagination | 10k-occurrence fixture |
| Bounded memory | line, message and frame caps; streaming parse | 100 MiB RSS test |
| No ML or network on the critical path | dependency list; no HTTP crate in core/exec/store | `cargo tree` check in verify.sh (proposed; not yet in verify.sh, R4-F7) |
| No `unsafe` | `forbid` | lint |
| Summary ≤ budget | exact serialization measure | proptest |
| CLI and MCP agree | parity test | contract suite |
| Secrets not leaked | redaction + `read_raw` redaction | redaction goldens |

**Acceptance criteria per phase:** `docs/roadmap/ROADMAP.md`.

**Gates:** `RELEASE_GATES.md`.
