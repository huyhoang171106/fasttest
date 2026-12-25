# Changelog

Contract changes are listed per release gate G4
(`docs/verification/RELEASE_GATES.md`).

## Unreleased — schema_version 4 (ADR-042)

### Breaking contract changes
- Bumped `schema_version` from 3 to 4 and updated all contract goldens.
- Added `next_offset` to `raw`; `offset`, `next_offset`, `total_bytes` and
  `truncated` are in original byte space, while `len` is post-redaction bytes.
- Summary groups carry additive `needs_raw` (omitted when false) and L2
  `evidence`; `detail` accepts 12..64-hex fingerprints and lists
  collision-extended refs.

### Added
- Evidence-preserving message compression (`distill/evidence.blood`), honest
  `needs_raw` provenance, per-field evidence persistence, regression/evidence
  ranking, redact-before-truncate on read/excerpt paths, and fail-closed
  selection/cache handling for opaque includes, incomplete graphs and
  unhashable dependency trees (ADR-042).

## Unreleased — schema_version 3 (ADR-041)

### Breaking contract changes
- Removed `--rank-hint`, `[run] sidecar`, and the `sidecar_failed` warning code.
- Removed the vendored Go `trim-2/` scorer and `tools/fasttest-trim/` sidecar; the repository is now pure Blood plus the two C FFI shims.
- Bumped `schema_version` from 2 to 3 and updated all contract goldens.

### Developer workflow
- `scripts/verify.sh` is the single gate for local and GitHub Actions (`blood pkg fetch`, no-Go guard, check, test, build, help goldens, MCP conformance).
- `scripts/install-hooks.sh` installs a local `pre-push` gate; `scripts/create-pr.sh` verifies locally before push and `gh pr create`.

## Unreleased (P9 ecosystem + final audit, ADR-026)

### Fixed
- Env-secret redaction is now self-contained at write time
  (ADR-027): the producing run's secrets are applied to every
  derived string before it is stored, and recorded in
  `runs/<ulid>/secrets.json` (0600) so a reader in a later session
  that never exported the variable still redacts `failures`,
  `detail`, `raw`, `history`, `flaky`, `export`, CLI text mode and
  every MCP read surface. Previously redaction was derived from the
  *reading* process environment, so a secret present only in the
  producing shell leaked in plaintext and `meta.json` kept it
  durably (VAL-SEC-003, T3).
- Every write path applies that same write-time redaction. `rerun`
  (CLI, MCP and the `--strategy failed-first` rerun phase) forwards
  the configured `[redact] extra_patterns`/`env_allowlist` and merges
  the parent run's recorded secrets and patterns, so it no longer
  stores plaintext the producing `run` stored redacted, no longer
  over-redacts an allowlisted value, and keeps `env_fp` stable across
  the rerun. MCP `run_tests`/`rerun_failed` now carry the same inputs
  through `SuperviseSpec` into the detached supervisor. The producing
  run's `extra_patterns` are recorded in `runs/<ulid>/secrets.json`
  alongside its secret values, so a later session with a different
  config still redacts `raw` windows and `fingerprint_inputs`.
- `export` is a lossless projection of `meta.json` for a run the
  output cap ended: the JSONL record now carries the additive,
  optional `raw{limit{reason,cap_bytes,overshoot_bytes,truncated,
  after_exit}}` object (the same shape as the envelope's
  `data.raw.limit`). Uncapped runs omit `raw` exactly as `meta.json`
  omits `raw_limit`; `schema_version` stays 1 (VAL-ECO-001).
- Over-cap raw truncation now preserves head + tail per stream and a
  25% stderr floor (so SIGINT flush markers and stderr-only diagnoses
  survive stdout floods), and records `raw.limit` / `meta.raw_limit`
  plus the `output_truncated` warning for every truncated exit reason
  (`MaxRawBytes`, `Timeout`, `Cancelled`, `LowDisk`) so no cut is
  ever silent (ADR-004, VAL-EXEC-004/008).
- `store_recovered` warnings now emit exact `count`, a bounded sample
  of `ids` (at most 5 by default, shrunk down to 0 if needed), and
  `truncated` when omitted, and are measured inside `summary_max_bytes`
  so large recovery bursts stay strictly within budget and never drop
  `data.totals` (ADR-028, CONTRACTS §2).

### Added
- `fasttest export [<run>|last] [--format jsonl] [--out <file>]`
  — JSONL export sink: one self-contained, redacted,
  schema-stamped JSON object per run (VAL-ECO-001). CLI only.
- `--rank-hint <path>` on `run`/`verify` and user-global config
  key `[run] sidecar` — opt-in RankHint sidecar
  (`tools/fasttest-trim/`, Go, imports `trim-2/` via `replace`)
  with permutation/subset post-validation and deterministic
  fallback to `sidecar_failed` (VAL-ECO-003, ADR-016).
- `Cargo.lock` presence/tracking gate in `scripts/verify.sh`
  and CI (T13).

### Changed
- pytest adapter appends the repo root to `PYTHONPATH` (never
  prepends), so `src.`-prefixed imports collect under the bare
  `pytest` spawn exactly as under `python -m pytest`
  (final-audit fix; Tier-1 goldens re-validated).
- `doctor` platform check states Windows as unsupported
  (Job Objects not shipped) instead of generic best-effort
  wording (VAL-ECO-006).

### Deferred (no surface shipped)
- OTLP export sink: deferred, no collector to validate against
  (VAL-ECO-002). `--format otlp` is a usage error.
- Hermetic content-addressed cache: spike measured, deferred
  (VAL-ECO-005, ADR-018 kept). No result caching ships.
- Windows/Job Objects: unsupported, documented honestly
  (VAL-ECO-006).

### Contract changes requiring a schema bump
- None. `schema_version` stays 1 (additive CLI/config surface).

### Release gates (G4) status
- `Cargo.lock` committed: yes (now gate-checked).
- trim-2 checksum unchanged: yes (`scripts/verify.sh` guard).
- Stripped release binary: 7.28 MiB measured (≤10 MiB budget).
- `cargo deny`: **not run — the tool is absent on the build
  host** (known gap, recorded here and in PROGRESS.md per
  VAL-ECO-008; install and run before the first tagged release).
