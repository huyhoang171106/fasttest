# fasttest — Mission Handoff (P0–P9 delivery)

**Date:** 2026-12-10
**Repo:** `/home/hoang/orca/workspaces/fasttest/mission-trial-derive`
**Branch:** `huyhoang171106/mission-trial-derive`
**HEAD:** `b9f83df` — `fix(ecosystem): export projects the output-cap detail (VAL-ECO-001)`
**Mission dir:** `/home/hoang/.factory/missions/cce8091e-5ad4-4035-9243-3335f2ef814f`

> **Status in one line.** All nine phases P0–P9 are implemented and the repository
> gate is green (371 tests across 22 test binaries); five of six milestone scrutiny
> passes are PASS. The mission is **not finished**: end-to-end verification found ten
> real product defects (five fixed, three repairs in flight), and the 160-assertion
> validation contract stands at 38 passed / 10 failed / 112 pending.

Every number in this document was read from the repository or the mission state at
the time of writing, not recalled. Reproduce commands are in §14.

---

## 1. What the mission required

`goal.md` asks for the complete product through phases **P0–P9** — not an MVP. A
phase is done only when every ROADMAP acceptance criterion passes, the repository
verification gate is green, and applicable release gates are satisfied.

The design was frozen in repository docs before implementation began. No settled
decision was reopened except through a new ADR.

---

## 2. What exists now

### 2.1 Code

| Item | Value |
|---|---|
| Crates | 4 — `fasttest` (bin), `fasttest-core`, `fasttest-exec`, `fasttest-store` |
| Rust files | 115 |
| Rust LOC | 50,465 |
| `#[test]` functions | 384 (371 executed in the gate) |
| Test binaries | 22 |
| Golden fixture dirs | 18 frameworks |
| Runtime deps on the critical path | none external (`tokio`/`rmcp` deliberately absent — ADR-002) |
| Binary size | stripped 7.28 MiB (unstripped 13.48 MB), inside the 10 MiB budget |
| Surfaces | CLI (argv, `--json` envelope, exit codes 0–7) + hand-written MCP stdio server (exactly 9 tools) |

Counts are for the **committed tree at `b9f83df`**. At handoff the worktree also holds
an uncommitted 7-file diff from the paused worker (§7), which raises a naive
`wc -l`/`rg -c` measurement to 50,906 LOC and 389 `#[test]` fns. Always measure the
committed tree (`git ls-tree` / `git grep` at HEAD) when quoting these numbers.

The starting point was a 58-line, 4-crate scaffold with 3 trivial tests and zero
external dependencies. Everything above is net-new in this mission.

Framework fixtures: `cargo nextest igl pytest vitest jest tsc go eslint ruff clippy
maven gradle dotnet playwright junit generic` (`generic` = the `wrap` heuristic).

### 2.2 Documentation produced

- **`docs/roadmap/PROGRESS.md`** — 1,201 lines: every P0–P9 criterion, the critical
  path, per-phase reports, a record for every defect fix, OPEN defaults, triage record.
- **`docs/decisions/ADR.md`** — 29 ADRs. New in this mission:
  - ADR-023 dual build-path baseline, toolchain pinning, CI cache, native test parallelism
  - ADR-024 P7 coverage tier deferred (bench-gated)
  - ADR-025 P8 cgroup isolation shipped (opt-in, Linux, `systemd-run` scope)
  - ADR-026 P9 ecosystem dispositions (bench-gated)
  - ADR-027 self-contained redaction — write-time redaction + per-run secret record
  - ADR-028 store corruption is probed on open; recovery rebuilds, never drops
  - ADR-029 core-engine defect fixes (`new`, snippet drift, frameless sites, contradiction synthesis)
- **`docs/verification/bench.md`** — 599 lines, measured numbers only.
- `docs/architecture/{ARCHITECTURE,CONTRACTS}.md`, `docs/engineering/*`,
  `docs/verification/{VERIFICATION,BENCHMARKS,RELEASE_GATES}.md`, and `README.md`
  (current status plus an explicit *Known limitations* list).

---

## 3. Phase delivery — all nine

Sequenced along the critical path **P0 → P1 → P2 → P3 → P6**, then the rest, in four
grouped milestones plus follow-ups.

| Milestone | Contents | Scrutiny |
|---|---|---|
| **M1** `p0-p1-foundation-cli` (P0+P1) | 8 implementation + 4 scrutiny-fix features | **PASS** (round 2) |
| **M2** `p2-p3-mcp-selection` (P2+P3) | 2 implementation + 2 scrutiny-fix features | **PASS** (round 2) |
| **M3** `p6-p4-history-tier2` (P6+P4) | 5 implementation (incl. toolchain) + 1 fix | **PASS** (round 1) |
| **M4** `p5-p7-p8-p9-ecosystem` (P5,P7,P8,P9) | 4 implementation | **PASS** (round 1) |
| `followup-scrutiny-fixes` | 1 fix feature | **PASS** |
| `e2e-defect-fixes` | 6 fix features + 3 repairs queued | **FAIL** (round 1 — §7) |

### P0 — Foundation

- `RunStatus::derive` is the **sole constructor**; `RunStatus` has no `Deserialize`, so
  no path can fabricate a verdict. Verified by an exhaustive **288,000-combination**
  sweep plus proptest.
- Rustix 1.1.6 probe passed on the wrappers actually used (process-group kill, pidfd,
  subreaper, `statvfs`), so the ADR-003 `unsafe` fallback was **not** needed.
- Supervised exec engine: own process group, stdin `/dev/null`, 0600 file streams,
  pidfd+poll+self-pipe wait with `try_wait` fallback, SIGINT→SIGTERM→SIGKILL
  escalation rechecked, orphan sweep, combined size cap, disk guard, drop guard.
- Store: migration 0001 exactly matching CONTRACTS §6 STRICT DDL, forward-only
  migrations, newer-DB read-only, state layout 0700/0600 with symlink refusal, WAL
  pragmas, corruption rename + reindex from `meta.json`, ULID ids and prefix refs.
- Recorded gotchas: rustix `set_child_subreaper` needs `Some(getpid())` (`None`
  clears it); `signal-hook`'s `register()` sends a zero-length probe datagram that
  must be drained.

### P1 — Distillation core and Tier-1 CLI

`fp1` fingerprints (VOLATILE/LITERAL masks, strict/stable/cluster, site fallback),
frame classification, grouping, rank order, redaction, sanitization (ADR-022),
snippets (ADR-014, root-jailed), exact-byte budget L0–L2 (ADR-015). Tier-1 adapters
with 47 + 40 real-runner fixture cases. Full Tier-1 CLI/service/config surface with
contract goldens.

### P2 — MCP server

Hand-written stdio JSON-RPC: exactly **9 tools**, `tools/list` measured **3,232 B**
(≤5 KiB), structured content **byte-identical** to CLI `--json`, detached
`__supervise` with soft deadline and long-poll, cancel, notifications, progress,
shutdown survival, 4 MiB frame cap, allowlist/trust/`run_limit`. Verified from **two
clients**: Droid and a raw JSON-RPC script.

Recorded deviation: ADR-004's PDEATHSIG for detached supervisors conflicts with
shutdown survival, so the implementation is subreaper-only
(`prepare_supervisor_session`) with an ADR-004 P2 note.

### P3 — Safe selection

Tree hash via `git ls-files` hashed in Rust, 2 s budget, **no `.git` writes and no
filter execution**. Baseline = last verified manifest per `scope_key`, surviving
`git gc --prune=now`. Every Full carries reasons; a subset is **never** verified;
`plan` selection is identical to `run` selection. Reverse-dependency closure for
cargo and Go, native tiers for vitest/jest, no default selector for pytest.
Doubt resolves to Full. Mutation recall **4/4 = 100%** on the seeded set.

### P6 — History intelligence

Flaky detection from same `tree_hash`+`env_fp` disagreement or rerun flip, EWMA
α 0.1 over a 50-run window (`FLAKY_ALPHA`; ADR-011 specifies EWMA-over-50 but not α,
so the constant is named and recorded). Regression only against a **verified**
ancestor. `--strategy failed-first` (rerun → affected → full, final scope full).
Retention 100 runs or 1 GiB first-hit, `gc.lock`, leases/pinned, `.trash` resume,
`raw_pruned` error, results folding above 1000, reindex from `meta.json`.

### P4 — Tier-2 adapters

Nine adapters: go (`-json` test2json with subtest panic re-attached to the failing
child), jest, eslint, ruff, clippy, Maven, Gradle, dotnet TRX, Playwright — **91
fixtures captured from real runners** (`tests/fixtures/capture-tier2.sh`; go 1.27.1,
jest 29.7.0, eslint 9.39.5, ruff 0.14.0, clippy 0.1.98, Maven 3.8.7/Java 21, Gradle
9.1.0, dotnet 8.0.428, playwright 1.57.0). Stale-artifact protection extended to a
bounded cwd `ArtifactGlob` under the same pre-spawn `(len, mtime)` freshness snapshot
(T10), proven at supervisor and binary level.

### P5 — Reporter plugins

Embedded pytest/vitest/jest reporters materialized into the run dir. Opt-in only
(`--plugin` or user-global config; repo config keys rejected `config_untrusted`).
`PYTHONPATH` **appended, never prepended**; JSONL `O_APPEND` xdist-safe; a
missing-`hello` falls back to JUnit with **identical counts**; import failure retried
exactly once with `plugin_failed`; verify never loads plugins (CLI and MCP).

### P7 — Coverage tier (measured, then DEFERRED — ADR-024)

Shipped surface is an opt-in `--select=coverage` that on every path resolves Full with
`coverage_tier_deferred` and **reads no map**, so stale/missing/current behave
identically. Evidence for deferring is in §4.

### P8 — Cgroup isolation (SHIPPED — ADR-025)

`--isolate=cgroup`, opt-in, Linux only: `systemd-run --user --scope` with
`MemoryMax=8G` + `MemorySwapMax=0` + `CPUQuota=400%`; kills via `cgroup.kill` at every
exit kind including `setsid` escapees; unavailability is an honest `exit 3
spawn_failed` naming `systemd-run`, never a silent unisolated run.

### P9 — Ecosystem, bench, release

JSONL export sink; Go `tools/fasttest-trim` sidecar (`replace => trim-2`,
`trim2.Score` ordering) with Rust-side `RankHint` permutation/subset validation,
2 s timeout, 1 MiB cap, deterministic fallback + `sidecar_failed`; 3-repo bench;
own-repo `fasttest verify` exit 0; release packaging. OTLP sink, hermetic cache and
Windows posture **deferred with recorded rationale** (ADR-026). `trim-2/` untouched
and checksum-green.

---

## 4. Measurements actually recorded

Repo rule 12 forbids publishing a performance or token claim that is not measured and
recorded in `docs/verification/bench.md`. These are the recorded ones.

### 4.1 Native test parallelism — adopted

| mode | runs (s, all exit 0) | median |
|---|---|---|
| serial (default `test.jobs=1`) | 38.83 (exec-only), 39.86 (warm full) | ~39 s |
| `igl test --test-jobs 4` | 19.00, 17.53, 15.97 | **17.53 s** |
| `igl test --test-jobs 12` | 17.00 (N=1) | 17.00 s |
| `igl test --schedule tests` | 18.62, 18.18 | 18.40 s |

`--test-jobs 4` is adopted into `scripts/verify.sh` after three repeated full-suite
passes including `fasttest-exec` (pidfd/timeout), `fasttest-store` and `cli_contract`
(which itself spawns nested tool runs). `--schedule tests` was **rejected**: similar
speed, but it splits tests within a binary into separate processes — a semantics
change ~0.9 s does not buy. `build.feature-unification=workspace` measured 5.38 s
selected vs 9.00 s workspace, same 36 units: **no win, deferred**.

### 4.2 Build baseline

Cold, CAS-isolated `igl build --timings`: 39.53 s / 26.28 s, dominated by the
`libsqlite3-sys` C build script (16.32–23.79 s = **60–62 % of wall**). A fully cold
test build is ≈87–100 s of building before any test executes. Incremental relink of
every dependent test binary after a one-crate change: **1.14 s median**.

### 4.3 External linker/cache gate — NOT MET, nothing installed

The gate was pre-registered as *adopt only if timings prove link ≥15 % **and** ≥2 s*.
The largest single bin step (compile+link combined — an upper bound on its link share)
is 4.77–5.20 s, and relinking all dependent test binaries totals 1.11–1.14 s
end-to-end **including** compile. The cold critical path is dominated by the SQLite C
build, which no Rust linker can shorten. This is why mold, sccache and wild were never
installed despite ranking highly on paper.

### 4.4 Distillation win — raw vs summary bytes (3-repo corpus)

| repo | failures | raw B | summary B | ratio |
|---|---|---|---|---|
| cargo-self | 1 | 63,228 | 1,596 | 39.6x |
| cargo-self | 10 | 64,883 | 3,784 | 17.1x |
| cargo-self | 100 | 98,146 | 4,049 | 24.2x |
| pytest | 1 | 1,330 | 1,430 | **0.9x** |
| pytest | 10 | 5,954 | 3,762 | 1.6x |
| pytest | 100 | 52,551 | 4,091 | 12.8x |
| vitest | 1 | 2,646 | 1,407 | 1.9x |
| vitest | 100 | 57,777 | 4,094 | 14.1x |

**Honest reading, exactly as written in bench.md:** at **one** failure the summary can
be *larger* than the raw output (envelope fields cost more than one short traceback).
The win grows with failure count and verbosity, reaching 12.8–24.2x bytes at 100
injected failures on these corpora. Summaries stay within the 4,096 B budget at every
count — the 100-failure rows sit at the cap by design, with the remainder counted in
`truncated` and never printed. No other ratio is claimed anywhere.

### 4.5 Wrapper overhead — a recorded limitation

Wrapped-minus-bare deltas on the pytest corpus at 0 / 10 / 100 failures were
~0.21 s / ~0.51 s / ~3.13 s, i.e. roughly **30 ms per additional failure group**,
cause **[H] hypothesis, not profiled** (finalize-side annotation / group persistence).
Recorded as a follow-up in PROGRESS. No verdict depends on it, but it bounds any
"wrapper is free" claim — none is made.

### 4.6 P7 coverage tier — deferred on evidence

Breakage recall 9/9 = 1.000 **only** with forced-Full rules on unattributed lines;
subset aggregate precision **9/13 = 0.692** (mean 0.821, **worst 0.25**); map capture
overhead **1.60x** (0.1377 s → 0.2197 s median). Rust `igl` coverage exposes no
per-test attribution (filtered per-test runs needed, ~2.5x RSS warm). Revisit criteria
are published with the deferral.

### 4.7 P8 cgroup cost

**+10 ms median** (+2.9 %), peak RSS identical, hard memory bound proven:
`MemorySwapMax=0` produced an OOM kill (exit 137), whereas without it the toucher
survived via swap reclaim.

---

## 5. The validation contract is the real gate

`validation-contract.md`: **160 assertions**, 16 areas — DOC 8, CORE 10, EXEC 11,
STORE 9, DISTILL 14, ADAPT1 15, CLI 15, MCP 20, SELECT 16, HIST 8, ADAPT2 7,
PLUGIN 5, COVISO 6, ECO 8, SEC 4, CROSS 4.

`validation-state.json` at handoff:

| status | count |
|---|---|
| `passed` | **38** |
| `failed` | **10** |
| `pending` | **112** |

The coverage invariant — every assertion claimed by **exactly one** feature's
`fulfills`, no duplicates and no orphans — is enforced by script and currently holds.
The four `e2e-verify-*` features own all 160; the earlier implementation features had
their `fulfills` reassigned when the verification milestone was created.

**Why the plan changed:** the runner never auto-injected a user-testing validator for
any milestone; `validation/` contains scrutiny directories only. Rather than declare
success on per-feature probes, the user was asked and **chose end-to-end verification
over an override**. That decision is the direct reason the ten defects below were
found — every one of them coexisted with green unit tests, green goldens and four
green scrutiny passes.

---

## 6. The ten defects end-to-end verification found

Verified at `fb181c3` through the built binary and MCP stdio: 38 passed / 10 failed /
0 blocked. Report: mission `validation/e2e-verification/e2e/e2e-verify-core-engine.json`.

| Assertion | Defect | Fix |
|---|---|---|
| **VAL-CORE-007** | **FALSE GREEN.** nextest's `<flakyFailure>` was ignored by the shared JUnit parser, so a retry-hidden failure reported `verdict:passed`, `verified:true`, **exit 0**. `PassedWithFlaky` was unreachable from any adapter, and `--flaky pass` / `--flaky fail` were byte-identical. | `e67d53a` |
| **VAL-SEC-003** | Env-secret redaction was computed from the **reading** process's environment, so a secret present only in the producing run leaked in plaintext on `failures`, `detail` and MCP reads — and persisted in `meta.json`. | `d3904d8` |
| **VAL-EXEC-008** | The output cap was enforced only by a 250 ms size poll, so a child finishing first was never capped: a 200 MB writer was recorded as a clean **pass** with 200,000,000 B on disk (2.98x cap); at `--max-raw-bytes 2MiB` it reached 188,696,508 B (90x). | `1f2660d` |
| **VAL-STORE-003** | `store_recovered` warning never emitted — `let _ = store.recover_abandoned();` discarded the ids. | `43cfbfd` |
| **VAL-STORE-008** | Header-valid **mid-file** corruption was not recovered: `reindex` exited 6 internal and left the DB permanently broken. | `43cfbfd` |
| **VAL-DISTILL-006** | `new` was **inverted** on `failures` (missing negation), absent from `detail`, and disagreed with `summary`. | `42c4ae9` |
| **VAL-DISTILL-011** | A deleted source file still reported `changed_since_run:false`. | `42c4ae9` |
| **VAL-CORE-010 / VAL-DISTILL-012** | Frameless crashes from two different crates merged into **one** group with an empty site (`:0`). | `42c4ae9` |
| **VAL-CORE-005** | Contradiction groups were synthesized for only 7 of 11 runners, so pytest/vitest/tsc/generic contradictions exited 1 with `groups_total:0`. | `42c4ae9` |
| (VAL-SEC-003 related) | Rendered `cluster_id` was `fp_stable[..12]` instead of the core `cluster_id()`, so parametrized siblings disagreed with actual DB cluster membership. | `42c4ae9` |

Every fix shipped with a regression test **proven to fail on the pre-fix code** (by
stashing only product files, or keeping the pre-fix binary), and **none** weakened V1
(ADR-007), exit precedence (ADR-008) or `fp1` (ADR-006). New ADRs: 027, 028, 029.

The false green is precisely the failure mode `goal.md` declares a stop rule for. It
is now fixed, and the contract's 1 / 0 / 1 exit ladder is reachable and tested.

---

## 7. Open work — the queue as it stands

`features.json` execution order (first pending runs next):

1. **`fix-redaction-write-paths-rerun-mcp` — in progress, paused.** Two write paths
   still bypass write-time redaction:
   - **rerun**: `read.rs run_rerun` builds `RunRequest::new` and never sets
     `redact_patterns`/`extra_env`, nor merges the parent run's recorded secrets.
     Measured: rerun with `FASTTEST_REDACT_EXTRA_PATTERNS` stored **4 plaintext hits**
     where the original run stored 0; allowlisted values kept by `run` became
     `[redacted]` after rerun and `env_fp` changed (irreversible over-redaction).
   - **MCP**: `SuperviseSpec` has no `redact_patterns` field and `supervise_main`
     rebuilds the request without it. Measured: MCP `run_tests` stored **3 plaintext
     hits** in `meta.json` plus rows in `state.db`, and leaked on `get_failures`, while
     an identical CLI run stored 0.

   In-flight diff at handoff (uncommitted, 7 files, +444/−3): `cli/mod.rs` (+6),
   `mcp/tools.rs` (+2), `service/detached.rs` (+21), `service/mod.rs` (+16),
   `service/read.rs` (+21), `tests/cli_contract/rerun.rs` (+249),
   `tests/mcp_contract.rs` (+132).

2. **`fix-output-cap-evidence-preservation`** — truncation destroys evidence and goes
   unrecorded unless the reason was `MaxRawBytes`: a timeout run under a 2 MiB cap left
   2,097,152 B with `raw_limit: null` and no warning; head-only truncation deletes a
   SIGINT **flush tail** (colliding with VAL-EXEC-004); stdout-first budgeting zeroed
   31 KB of stderr holding the only diagnosis.
3. **`fix-store-recovered-warning-budget`** — `store_recovered.ids` breaches the
   CONTRACTS §2 `summary_max_bytes` invariant: **4,699 B** at the 4096 default with 145
   ids, **1,654 B** at a 1024 cap with 40 ids — and `render_minimal` dropped
   `data.totals`, `duration_ms` and `tree_hash` while still over budget.
4. **`scrutiny-validator-e2e-defect-fixes`** — re-run once 1–3 land (round 1 = FAIL).
5. **`e2e-verify-core-engine`** — re-verify the 48 core assertions (round 1: 38/10/0).
6. **`e2e-verify-cli-adapters`** — 50 assertions (VAL-CLI, VAL-ADAPT1, VAL-ADAPT2,
   VAL-PLUGIN, VAL-DOC). Never run.
7. **`e2e-verify-mcp-selection-history`** — 44 assertions (VAL-MCP, VAL-SELECT,
   VAL-HIST). Never run.
8. **`e2e-verify-ecosystem-crossflows`** — 18 assertions (VAL-COVISO, VAL-ECO,
   VAL-CROSS). Never run.

Then the end-of-mission gate: **all 160 `passed`**, and README current (it already is).

Expect `VAL-COVISO-005`'s macOS half to come back `blocked`: it is code-pathed and
doctor-surfaced but cannot execute on this Linux host. Record blocked — never passed.

---

## 8. Scrutiny history — what each round caught

Six scrutiny runs; five PASS, one FAIL. The pattern matters: **every round found real
problems the authors' own tests missed.**

- **M1 round 1 → FAIL (7 blockers).** An oversized single snippet line exceeded 2 KiB;
  snippet symlink confinement was not canonicalized; `sanitize()` had **zero callers**
  in the binary; JUnit EOF truncation counted a still-open testcase as Passed; pytest
  nodeid remap matched on name without suite equality; unscoped `status` reported green
  from past frameworks instead of configured suites; snippet lines leaked secrets.
- **M2 round 1 → FAIL (4 blockers).** A stale `Shared.active` wedged `run_limit`; Go
  multi-char single-dash flags (`-run`, `-count`) were falsely rejected; `include_*!`
  target changes did not force Full; the selection bench was not reproducible.
- **M3 round 1 → PASS.** One follow-up: the clippy malformed case lacked the shared
  contradiction diagnostic because `CargoParser` never called
  `synthesize_contradictions`.
- **M4 round 1 → PASS.** Three concrete follow-ups: the sidecar's 2 s timeout did not
  bound the stdin write (a non-reading sidecar blocked **35.4 s**);
  `capture_cgroup_path` returning None silently disabled cgroup handling; and the "MCP
  parity flake" was **not a flake** — `complete_run` stamped totals before recording
  groups, so a status read inside that window rendered `groups:[]` with correct totals.
- **`followup-scrutiny-fixes` → PASS.**
- **`e2e-defect-fixes` round 1 → FAIL (4 blockers).** Two of my own fixes were
  incomplete and one introduced a leak. Details in §7.

---

## 9. Hard rules to preserve

1. **`igl`** for Rust (`igl check|build|test|clippy|fmt`); fall back to `cargo` only if
   igl fails **and say so**. `rg`/`fd` only — never `grep`/`find`.
2. **Never modify `trim-2/`** (vendored Go, checksum-guarded by the gate).
3. **Never read, print, copy or commit** `openkodo.txt`, `.env`, or any credential file.
4. **No external model API on the critical path** (ADR-016).
5. **No `unsafe`** (ADR-003): OS calls through `rustix`, signals through `signal-hook`.
6. **Public contract change** = `schema_version` bump + updated goldens + ADR, in the
   same change. Since v0.1 `schema_version` is **1**; additive optional fields kept it
   at 1 throughout.
7. **Never weaken** V1 (ADR-007), exit codes/precedence `2>6>3>4>1>5>7>0` (ADR-008), or
   `fp1` fingerprint rules (ADR-006).
8. **Every behavior change ships a test; every bug fix ships a regression test that
   fails before the fix.** Keep a pre-fix binary or stash product files to prove it.
9. **New dependency** only per `STANDARDS.md` §2.4. Pre-approved: serde, serde_json,
   quick-xml, regex, sha2, thiserror, clap, toml, rusqlite (bundled), ulid, rustix,
   signal-hook; dev: proptest, insta. **`libc` is not approved.**
10. **No performance or token claim** without a measured entry in
    `docs/verification/bench.md`.
11. **Label claims** verified / experiment / hypothesis. Re-verify reviewer probes with
    real fixtures (ADR-021).
12. **False-green stop rule:** if fasttest reports `verified:true` or exit 0 on an
    actually failed run, **stop feature work** and fix it with a regression test first.
13. **OPEN defaults in use:** U1 subset exits **7** (not 0); U2 `PassedWithFlaky` exits
    **1** unless `--flaky pass`; U3 `fasttest.toml` may be committed; U4 cgroup opt-in,
    Linux only (resolved by ADR-025); U5 orphan sweep after abnormal ends, clean-exit
    orphans counted only unless `--sweep-orphans`; U6 release binaries.

---

## 10. Environment facts

- **Toolchain:** `igl 2027.0.0`; cargo/rustc/clippy/rustfmt **1.98.1**, now pinned in
  `rust-toolchain.toml` and asserted in CI; node v24.21.0; python 3.12.3 / pytest 9.1.1;
  go 1.27.1; java/mvn 21/3.8.7; `cargo nextest` 0.9.152 (**no bare `nextest`**);
  fd 9.0.0; rg 13.0.0. Host: 12 CPUs, 27 GiB RAM.
- **Two build paths — do not conflate them** (ADR-023). Local `igl` links with the
  built-in **`hyprlnk`** and caches in `~/.igel/cas` (~9.3 GiB). CI uses plain `cargo`
  + `rust-lld`, previously uncached, now pinned to 1.98.1 with SHA-pinned actions,
  `Swatinem/rust-cache` v2.9.3, `CARGO_INCREMENTAL=0` and `line-tables-only`
  dependency debuginfo.
- **Stale-binary trap:** `igl build` can print "66 cached" while
  `.igel/target/debug/fasttest` is hours old. Check the binary's mtime before any manual
  probe. Paths differ by tool: `.igel/target/debug/fasttest` (igl) vs
  `target/debug/fasttest` (cargo).
- **`igl --config cas.dir=…` overrides are ineffective** on 2027.0.0 — cold isolation
  needs a project `Igel.toml` with `cas.dir=<scratch>` in a scratch copy. igl CAS can
  also serve a **cross-tree** cached test binary carrying a stale `CARGO_MANIFEST_DIR`,
  so path-sensitive golden-mutation spot-checks in scratch copies must use the cargo
  path.
- **Disk is the binding constraint:** ~18–30 GB free of 468 GB. Check `df -h ~`;
  isolate `--state-dir` and fixture trees; clean any `node_modules`/`target` you create.
- **Fixture gaps:** `pytest-xdist` is not installed for system python3 (the xdist e2e
  test skips; coverage comes from a captured venv fixture — install it in a venv on
  PATH to run it live). `cargo-deny` was absent (G4 deny run recorded as a gap).
  Gradle's cached 8.9 dist is broken here; fixtures use 9.1.0.
- **Probe traps that cost real time** (written up in mission
  `library/e2e-core-engine-verification.md`): global flags must follow the subcommand;
  purge `__pycache__`/`.pytest_cache` between pytest edits; `--affected` stays
  `scope=full` with `lockfile_changed:Cargo.lock` until `Cargo.lock` is committed;
  `status` takes no positional ref while `failures|detail|raw|history` do; MCP
  `run_tests` takes `args` (a wrong field name silently runs the default argv and looks
  like an allowlist bypass); repo `[suites.x]` uses `argv = [...]`.

---

## 11. Where things live

Repository:

| Path | Contents |
|---|---|
| `crates/fasttest/` | binary: `service/`, `cli/`, `mcp/`, `adapters/`, `select/`, `config/` |
| `crates/fasttest-core/` | model + `RunStatus::derive`, `adapters/` parsers, `distill/` |
| `crates/fasttest-exec/` | supervisor, cgroup, signals |
| `crates/fasttest-store/` | migrations, meta, reindex, history, GC |
| `tests/fixtures/` | 18 framework fixture trees + `capture*.sh` |
| `tests/contract/` | CLI/MCP envelope goldens |
| `benches/` | `selection/`, `coverage/`, `cgroup/`, `p9/` |
| `tools/fasttest-trim/` | Go sidecar (calls `trim-2/`, read-only) |
| `scripts/verify.sh` | the gate (§13) |
| `docs/` | roadmap, decisions, architecture, engineering, verification, research |

Mission dir (`/home/hoang/.factory/missions/cce8091e-5ad4-4035-9243-3335f2ef814f`):
`mission.md`, `architecture.md`, `validation-contract.md`, `validation-state.json`,
`features.json` (44 features; array order = execution order), `AGENTS.md`,
`services.yaml`, `skills/` (`core-worker`, `adapter-worker`, `surface-worker`,
`e2e-verifier`), `library/` (15 topic notes — start with `environment.md`,
`user-testing.md`, `persistence-invariants-write-paths.md`,
`e2e-core-engine-verification.md`), `research/`, `validation/<milestone>/…`,
`handoffs/` (every worker handoff JSON).

---

## 12. Known limitations — stated, not hidden

Also recorded in `README.md`:

- macOS branches of cgroup/orphan reporting are code-pathed and doctor-surfaced but
  **unexecuted** on this Linux host.
- `cargo-deny` absent, so G4's deny run is a recorded gap (VAL-ECO-008 permits recorded
  absence); `Cargo.lock`-committed is enforced in `verify.sh` and CI as the substitute.
- Wrapper overhead grows ~30 ms per failure group at 100 failures — measured, cause
  hypothesised, not profiled (§4.5).
- A secret embedded in a **test id** (a pytest parametrize value) still persists in 0600
  state files (`meta.json` test params, results rows, rerun argv). Every read surface
  redacts it. Redacting it at rest would change `fp_stable`/test identity and break
  rerun — deliberately out of VAL-SEC-003's scope per ADR-027.
- No fuzz target exists (`cargo-fuzz` is listed as *proposed* in TESTING.md), so
  VAL-DISTILL-013's 60 s smoke could not run.
- `--schedule tests` was measured but rejected on semantics; it remains the open lever
  if more wall-clock parallelism is wanted.

---

## 13. Reproduce the state

```bash
cd /home/hoang/orca/workspaces/fasttest/mission-trial-derive
git log --oneline 18747a1..HEAD | wc -l      # 35 commits landed this mission
bash scripts/verify.sh                       # trim-2 checksum, Cargo.lock gate,
                                             # boundaries(+self-test), fmt,
                                             # clippy -D warnings, 371 tests
.igel/target/debug/fasttest verify --runner igl --json   # own-repo dogfood → exit 0
```

`scripts/verify.sh` runs, in order: trim-2 checksum (`LC_ALL=C`, locale-independent) →
`Cargo.lock` tracked → crate-boundary `rg` gate with a seeded-violation self-test
(a missing boundary dir is a **hard** failure, never a silent pass) → `igl fmt
--check` → `igl clippy --all-targets -- -D warnings` → `igl test --test-jobs 4`.

Mission-side checks used throughout:

```bash
cd /home/hoang/.factory/missions/cce8091e-5ad4-4035-9243-3335f2ef814f
python3 - <<'PY'
import json, collections
d = json.load(open("features.json"))
print(collections.Counter(f["status"] for f in d["features"]))
vs = json.load(open("validation-state.json"))["assertions"]
print(collections.Counter(v.get("status") for v in vs.values()))
PY
```

After any feature edit, re-assert the coverage invariant: every assertion ID in
`validation-contract.md` is claimed by **exactly one** feature's `fulfills`.

---

## 14. Recommended next moves

1. **Resume** the paused worker on `fix-redaction-write-paths-rerun-mcp` — it retains
   session context and already has a 7-file diff in flight; then land features 2 and 3.
2. Re-run `scrutiny-validator-e2e-defect-fixes`. Do not let it pass by relabelling:
   require the four blocked findings to be reproduced as actually fixed.
3. Re-run all four `e2e-verify-*` features **in order and sequentially**; each merges
   only its own keys into `validation-state.json`.
4. Close the mission only when the state file shows 160/160 `passed` — or a documented
   `blocked` with a user-approved disposition for the macOS branch.
5. Keep the false-green stop rule ahead of everything. It already fired once, and it
   was the single most valuable find of the mission.

---

## 15. Side research recorded this mission

### Blaze (`indexable-inc/blaze`) — rejected / deferred

No `x86_64-unknown-linux-gnu` binary release exists despite the README's claim
(verified three independent ways), and the source build needs a stage-0 Blaze
bootstrap. It is a clean-slate Rust compiler, not a cargo wrapper, so it cannot supply
`cargo fmt`, cannot provide clippy passthrough with workspace-lint parity, has no
compatible `--message-format=json`, and ignores the project's pinned 1.98.1 in favour of
its own nightly. Install path is `curl | sh` with checksums served from the same bucket
as the binaries. Revisit only for a stable x86_64 Linux asset, a 1.0 gate, and proven
lint/format/JSON parity. Full note: mission `research/blaze.md`.

### Cargo alternatives — independent Neon High review

An independent review (`gemini-4-neon-high`, summoned via Orca) corrected the first
synthesis's central premise: **local `igl` is already a standalone cargo replacement**
with its own linker (`hyprlnk`) and content cache, so the 27 s baseline never ran on
`rust-lld`, and **mold was not the top pick for local `verify.sh`**.

Corrected ranking, and what was actually done:

| Rank | Recommendation | Outcome |
|---|---|---|
| 0 | Document the dual baseline; pin CI toolchain and action SHAs | **Adopted** (`0e812eb`) |
| 1 | Native `igl`/cargo tuning (`--test-jobs`, feature unification, CI incremental/debuginfo) | **Adopted** `--test-jobs 4`; feature unification deferred on measurement |
| 2 | CI caching (SHA-pinned `rust-cache` or `actions/cache`) | **Adopted** |
| 3 | mold — conditional pilot only if link ≥15 % and ≥2 s | **Gate not met; nothing installed** |
| 4 | sccache — CI remote cache only | Not needed (local CAS already caches) |
| 5 | Keep `cargo-nextest` as a product runner, never in `verify.sh` | **Kept** |
| 6 | Wild — defer | Deferred (source MSRV 1.99 > pinned 1.98.1) |
| 7–13 | zccache, Buck2, Cranelift, GCCJIT, huacnlee/cargo, Bazel, Blaze | **Rejected** |

Rejection reasons worth keeping: zccache is AGPL-3.0-only; Buck2 is prerelease-only and
its PID-namespace sandbox changes the exact pidfd/subreaper semantics this repo tests;
Cranelift and GCCJIT are nightly-only and default to `panic=abort`, which breaks libtest
per-test isolation; huacnlee/cargo takes over `~/.cargo/bin/cargo` machine-wide,
installs a self-reinstalling guard, auto-updates silently, injects `RUSTC_BOOTSTRAP=1`
and ignores `--target-dir`.

Review confidence: high (90–95 %) on the factual corrections and all rejections;
medium-high (75–85 %) on ranking native tuning and CI caching above mold (the ranking
would flip if timings had shown linking ≥20 % of wall time); medium (65–75 %) on igl's
internal `RUSTFLAGS`/`RUSTC_WRAPPER` behaviour under `build.linker=default`, which was
never executed.

**`research/cargo-alts/neon-review.md` supersedes `synthesis.md` wherever they
disagree.** Note the mission-dir `synthesis.md` still carries the superseded framing
(mold as #1, rust-lld as the local baseline); treat the review as authoritative.
