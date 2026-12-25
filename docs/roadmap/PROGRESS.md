# fasttest — Progress (P0–P9)

Single checklist of record for ROADMAP phases. Source of criteria:
`docs/roadmap/ROADMAP.md`. A criterion is checked only with evidence
(test/golden/bench entry); a phase is marked done only under the
close-out rule below. Unchecked means not yet done — at R4 triage the
repo is a P0 scaffold (4 crates, `verify.sh` green, no features yet).

## Critical path

```
P0 -> P1 -> P2 -> P3 -> P6
```

Prerequisite graph (ROADMAP): P0 → P1 → P2 → P3 → P6; P1 → P4 → P5;
P1 → P7 needs P3 (+P6); P8 needs P0 only; P9 needs P3+P4.

## First 5 concrete tasks

1. **rustix probe crate (ADR-003 gate)** — compile and run
   `kill_process_group`, `pidfd_open`, `set_child_subreaper`, the
   parent-death signal and `statvfs` (free-space guard) on the pinned
   rustix version. No `setrlimit` (`RLIMIT_FSIZE` is not used, R4-C4).
   The ADR-003 fallback triggers only if a wrapper actually used fails.
   **Done:** probe in `crates/fasttest-exec/src/probe.rs` on pinned
   rustix 1.1.6 passes all wrappers (incl. `pidfd_send_signal`); no
   fallback needed. Gate result recorded in ADR-003.
2. **Workspace and lints** — including the `clippy.toml` purity
   deliverable for `fasttest-core` (R4-U1): fully qualified
   `disallowed-methods` paths wired through workspace `[lints]`, plus a
   negative test that observes the lint failure.
3. **`Supervised` exec engine** — file-backed streams, escalation
   (SIGINT→SIGTERM→SIGKILL), pidfd wait, orphan sweep (abnormal ends
   only), combined stdout+stderr output-size cap.
   **Done:** `crates/fasttest-exec` implements ADR-004 (process group,
   `/dev/null` stdin, 0600 `O_APPEND` files, pidfd+poll+self-pipe wait
   with 50 ms `try_wait` fallback, rechecked escalation, drop guard,
   subreaper sweep abnormal-only/count-only clean, combined cap +
   `statvfs` guard). Abnormal-for-sweep = escalation reason or death by
   signal; a plain non-zero exit still counts orphans only (build
   daemons survive a failing run too). Real-child tests in
   `crates/fasttest-exec/tests/supervised.rs`.
4. **`RunStatus::derive` truth table** — against the canonical
   `DeriveInput` field list and exit mapping in ARCHITECTURE §2 (R4-P2);
   proptest asserts that exact table.
5. **Store** — migration 0001, the `running` row inserted before spawn,
   `abandoned` recovery on next start.
6. `.fasttest` creation rules (ROADMAP P0 task 6).

## Definition of Done (every phase, ROADMAP)

- [ ] `scripts/verify.sh` is green.
- [ ] The phase acceptance criteria hold (checklist below).
- [ ] The phase gate in `docs/verification/RELEASE_GATES.md` passes.
- [ ] ADRs are updated.
- [ ] No open Blocker or High review finding remains.
- [ ] 5-line phase report recorded in this file under the phase
      (shipped / measured / verify result / known gaps); no perf/token
      number is quoted unless it is in `docs/verification/bench.md`.

## P0: Foundation

**Phase report (final close-out 2026-12-10):** shipped — rustix
probe (ADR-003 gate), `Supervised` exec engine, exhaustive
`derive`, store 0001 + recovery, `.fasttest` rules; verify.sh
trim-2 + boundary gates with self-tests. Measured: wrapper
overhead baseline in bench.md selection/toolchain entries (no
separate P0 number claimed). Verify: green (P9 handoff run).
Known gaps at close-out: none open (macOS/Windows postures are
documented platform limits, ADR-019/026).

- [x] The exec tests pass on Linux: timeout, group kill, escapee swept, SIGINT flush, 1 GB flood capped, stdin EOF, non-UTF-8.
  (P0 tasks 1+3: `igl test -p fasttest-exec` green — 5 probe tests +
  11 unit + 16 real-child integration tests incl. clean-daemon
  count/sweep, drop-guard panic, supervisor SIGINT, second-Ctrl-C
  SIGKILL jump, low-disk guard, fallback wait, merge streams.)
- [x] `derive` is exhaustive. (Canonical `DeriveInput` table: ARCHITECTURE §2.
  Implemented P0 task 4: 144,000-combination sweep + proptest in
  `crates/fasttest-core/tests/derive_prop.rs`, golden rows in
  `tests/derive_truth_table.rs`; resolved collision rows recorded in
  ARCHITECTURE §2.)
- [x] Store migration 0001 exactly CONTRACTS §6 STRICT DDL, forward-only
  one-transaction migrations, newer DB read-only; `running` row before
  spawn + `abandoned` recovery; state-dir resolution/layout 0700/0600
  with symlinked dirs refused (T12); WAL pragmas; corruption rename +
  reindex from `meta.json`; ULID ids and prefix refs. (P0 task 5:
  `igl test -p fasttest-store` green — 34 tests incl. exact-schema dump
  vs §6, induced-migration rollback, kill-and-reopen abandonment,
  2-process writers, corrupt/reindex round trip; VAL-STORE-001..009.
  `RunStatus` is rebuilt via `RunStatus::derive` from stored
  verdict/verified/exit columns or the persisted `DeriveInput` in
  meta.json, never deserialized.)
- [x] `.fasttest` creation rules. (P0 task 6: user-created
  `<root>/.fasttest/` honoured with `.gitignore` `*`; unwritable XDG
  falls back in-repo with `state_in_repo`; covered in the store layout
  tests above.)
- [x] `verify.sh` fails when `trim-2` is modified.
  (Checksum step is first in verify.sh; P9 scratch-copy mutation
  spot-check: appended line under `trim-2/` → exit 1 at the
  checksum step, VAL-CROSS-004.)
- [x] Boundary gate hard-fails on a missing `crates/fasttest/src/cli` or `crates/fasttest/src/mcp` dir and its seeded-violation self-test passes (R4-C1; landed at triage, gate evidence in `scripts/verify.sh`).

Tasks: rustix probe (task 1 above), workspace/lints incl. `clippy.toml`
purity gate, `Supervised`, `derive` truth table, store migrations +
`running`/`abandoned`, `.fasttest` creation rules.
Benchmarks: wrapper overhead baseline (`true`).
Security: T6, T7, T8, T12.

## P1: Distillation core and Tier-1 CLI

**Phase report (final close-out 2026-12-10):** shipped — Tier-1
adapters (cargo/nextest/igl/pytest/vitest/tsc/Generic) with
real-runner goldens, distillation core, full CLI service;
verify green at handoff; known gaps carried forward were
closed by P2–P9 (plan stub → selection, history stubs → P6).
Detail in the slices below.

**Adapter slice (Rust + JUnit, VAL-ADAPT1-001/002/003/008):**
real-runner fixtures captured by `tests/fixtures/capture.sh` (cargo 1.98.1,
nextest 0.9.152, igl 2027.0.0; 47 cases incl. pass/fail/multi/collection/
timeout/empty/malformed/huge/parametrized/unicode, each with `fixture.toml`,
`raw.stdout`/`raw.stderr`/JUnit artifacts, only `*/malformed/*` hand-written);
golden tests in `crates/fasttest-core/tests/adapters_golden.rs` (bless with
`FASTTEST_BLESS=1`) + parser unit tests. ADR-021 rules verified live:
cargo JSON+libtest merged streams with dup-name heuristic; nextest
tool-config JUnit with exit policy 0/4/100/101/102/105 (102/105 are
signal-driven in nextest — not directly triggerable in capture; mapped
per ADR and unit-tested; observed bad-config exit 96 and signals→100);
igl JSON incl. `test-suite-finished` with fallback order JSON→JUnit→text.
Live quirks recorded: igl omits ignored tests from `tests[]` (counts
reconciled), igl runs doctests even when the test target fails to
compile, workspace `package_id` fragments may be version-only. Built
binary e2e (`run`/`verify` for the three Rust runners) recorded in the
feature handoff; full CLI/MCP surfaces remain with later features.

**Scrutiny round-1 fix (VAL-ADAPT1-008, JUnit truncation):** EOF with
unclosed `testsuites`/`testsuite`/`testcase` now sets `incomplete`
with a `parse_error` diagnostic and drops the still-open testcase
(never counted as Passed); declared `tests`/`failures`/`errors`/
`skipped` counts are cross-checked against parsed records on a clean
close. Regression test `junit_truncated_mid_testcase_never_passed`
(fails before the fix) covers mid-testcase/mid-failure truncation,
unclosed suites, declared-count mismatch, and the nextest parser
entry point; existing goldens unchanged.

**Adapter slice (pytest/vitest/tsc/Generic, VAL-ADAPT1-004/005/006/007/009/010/011/012/013/014/015):**
real-runner fixtures captured by `tests/fixtures/capture-pyjs.sh`
(pytest 9.1.1, vitest 5.1.2, tsc 5.9.3, python3 for wrap; JS via
fixture-local `npm install` in scratch copies only, templates under
`tests/fixtures/projects/{python-single,js-vitest,ts-single}`; 40 cases
incl. pass/fail/multi-fail-same-root/collection/timeout-partial/empty/
malformed/huge/parametrized/unicode per framework, only `*/malformed/*`
hand-written); goldens in `adapters_golden.rs` (`pytest_goldens`,
`vitest_goldens`, `tsc_goldens`, `generic_goldens`,
`pytest_rerun_ids_from_rfe`, `tier1_fixture_matrix_present`).
ADR-021 rules verified live, with two corrections to the probe text:
pytest 9 usage errors exit **4** (SIGINT still exits 2 with a
nameless testcase; collection errors exit 2 with a module-stem
`<error>` testcase reclassified to `Collection` via the
`ERROR collecting` line), and tsc exits **2** on type errors / **1**
on option errors. vitest 5.1.2 JSON keeps the Jest-like shape;
empty runs exit 1 with zero tests (-> `NoTests`). Rerun ids come
from `-rfE` (JUnit classname canonicalized onto node-id shape so
pass/fail share one TestId); suites are canonicalized by dropping
the module-stem prefix of dotted classnames. Injection tiers:
Exact argv rewrite (pytest xunit1+`-rfE`+run-dir junitxml+
faulthandler `wall-15s`; vitest dual reporter with run-dir
`--outputFile` and upward `.bin` resolution; tsc `--pretty false`
with upward `.bin` search, never `npx`), tier-2 `PYTEST_ADDOPTS`
for wrappers, tier-3 text fallback otherwise; `--explain` prints
tier/argv/env/artifacts and spawns nothing. Collision: user
`--junitxml`/`--reporter`/`--outputFile`/`--pretty` (argv or
`addopts` in pyproject/pytest.ini/tox.ini/setup.cfg) never
overridden; outside-root artifacts dropped (T2). Stale fixed-path
artifacts are rejected by a pre-spawn snapshot in exec (T10;
mtime-vs-wallclock proved flaky on coarse timestamps). Wrap is
heuristic-evidence + Wrap scope: pass exits 7, never verified.
Built-binary e2e recorded in the feature handoff (pytest/vitest/
tsc pass+fail, wrap pass=7/fail=1, explain, stale-timeout).

**CLI + service + config slice (VAL-CLI-001..007, 009..015, VAL-SEC-003,
VAL-DOC-003):** full CONTRACTS §1 surface in `crates/fasttest/src/{cli,service,config}` —
`run,verify,failures,detail,raw,rerun,status,wrap,trust,cancel,gc,reindex,doctor,history,flaky`
wired to the store, `plan` present as a no-spawn Full-fallback stub (selection
semantics land in P3), `mcp` present (reads stdin to EOF; protocol lands in P2).
JSON envelope `schema_version: 1` on every command, error envelopes with
code/message/hint and CONTRACTS §2 exits; warnings are `{code}` objects.
Subset pass exits 7 (explicit user filters → `Filtered` scope; `wrap` always;
`--allow-unverified` zeroed for Filtered/Wrap per the derive-model note, honoured
for `rerun`); `verify` exits 0 iff V1, rejects `--allow-unverified`/`--plugin`.
`status` answers verified-at-current-tree only (P1 tree hash: `git ls-files`
content hash with runner-cache dirs filtered; P3 owns the cached production hash).
Scrutiny round-1 fix (VAL-CLI-007/VAL-SEC-003): unscoped `status` in a repo with
configured `[suites]` derives required scopes from `fasttest.toml` (every suite's
`suite:<name>` run verified at the current tree), not from distinct past
frameworks — the framework derivation went green after one suite verified when
suites shared a framework or a suite had never run; regression test
`status_multi_suite_requires_every_configured_suite`. `failures`/`detail`
snippet lines are redacted+sanitized on read like the summary path (stored
snippets hold source lines verbatim); `redaction_covers_summary_and_raw` now
asserts failures/detail stdout and snippet lines carry no seeded secret.
`failures` pages are 1-based and budget-sized; `detail` defaults to limit 50
(max 200, page ≤ 64 KiB) with redacted `fingerprint_inputs`; `raw` is redacted by
default (widened-window core redaction), `--unredacted` CLI-only, `len ≤ 65536`.
Config: `fasttest.toml` with unknown-key rejection (`x_` allowed), env flattening
`FASTTEST_<SECTION>_<KEY>` (never creates suites/runners), precedence
CLI > env > file > default, observable via `--explain`; durations are strict
`90s|5m|1h`. `--idle-timeout` is enforced at the service layer via the exec
progress callback + cancel token; `--isolate cgroup` is rejected (exit 2) until
P8 rather than silently ignored. Core change for `--allow-empty` (ADR-021):
`DeriveInput.allow_empty` (serde-defaulted) maps agreeing `NoTests` on Test
invocations to Passed/exit 7, never 0; exhaustive derive sweep now 288k rows.
Live rerun proofs (previously argv-level only): pytest/cargo/nextest/vitest
rerun exactly the stored failed ids — two adapter bugs found and fixed live
(nextest rerun regenerated its tool-config into the parent JUnit path; vitest
rerun put `-t` after `--` and joined suite names with spaces instead of ` > `).
Scrutiny round-1 fix: pytest `-rfE` remap in `remap_nodeids` now requires
suite equality (in addition to file+name+params) in both remap loops, so
same-name parametrized failures in two classes keep distinct TestIds and a
live rerun targets each class (golden `pytest/two-class-same-name`, real
pytest 9.1.1 capture, plus `rerun_pytest_two_class_same_name_live`).
Contract goldens in `tests/contract/` (help texts + normalized run envelope);
`crates/fasttest/tests/cli_contract` drives the real binary in isolated state
dirs (20 tests incl. live reruns; nextest/vitest gated on toolchain presence).
ADR-021 pytest bullet annotated: usage errors exit 4 on pytest 9.1.1.
Known P1 stubs: `history`/`flaky` are meta scans (EWMA/regression semantics in
P6), `gc` prunes leases only (retention in P6), `--affected`/`--strategy` run
full with `selection_full_fallback` (P3), `cancel` signals the recorded
supervisor pid (detached runs arrive with MCP in P2).

Scrutiny round-1 fixes (distillation): stored snippets are ≤2 KiB even for a
single oversized highlight line (`extract_snippet` truncates the final line on
a char boundary); `snippet_for_site` canonicalizes root+candidate (missing
file -> no snippet) before `confine_path`, so symlink-to-outside is refused
end-to-end; ADR-022 `sanitize()` is now applied alongside redaction to every
derived string on summary/failures/detail surfaces (message, site, tests,
error_type, snippet lines, fingerprint inputs). Regression tests:
`snippet_single_oversized_line_truncated_to_cap`,
`symlink_site_outside_root_snippet_refused`,
`sanitize_crafted_output_binary_level` (all fail-before-fix).

- [x] All goldens pass. (Adapter goldens plus CLI contract goldens in
  `tests/contract/`; see the CLI slice note above.)
- [x] 50 identical failures produce 1 group with count 50.
  (Distillation core: `group_diagnostics` in
  `crates/fasttest-core/src/distill/group.rs`; test
  `fifty_identical_collapse_to_one_group_count_50` in
  `tests/distill_budget.rs`, all 50 occurrences retained. Runner
  fixtures ride with the adapter features.)
- [x] Distinct literal values produce distinct groups (the `401`/`500` fixture).
  (Core: `fp_strict` LITERAL-sensitive / `cluster` invariant under
  proptest in `tests/distill_fp.rs`; 401-vs-500 diagnostics yield 2
  groups, `cluster_size=2`, counts conserved.)
- [x] Every summary is ≤ 4096 B.
  (Core: exact-byte ADR-015 budget L0–L2 in `distill/budget.rs`,
  measured via the caller's exact serialization; tested at
  1024/4096/65536 for 1/10/10000 groups with `Σ shown + truncated`
  conserved. The CLI envelope wiring rides with the CLI feature.)
- [x] A subset pass exits 7.
  (Rust adapters slice: cargo duplicate-name passes derive
  `min_evidence=heuristic` → exit 7 with `duplicate_test_names`;
  nextest `run` without doctests → `doctests_not_run`, exit 7.
  Golden cases `cargo/multi`, `nextest/timeout-partial` etc. plus
  built-binary e2e in this slice.)
- [x] `verify` exits 0 only when V1 holds.
  (CLI slice: `verify` merges the nextest doctest phase unless
  `--no-doctests` waives it, rejects `--allow-unverified`/`--plugin`,
  and contract tests assert exit 0 iff verified across full/filtered/
  wrap matrices.)
- [x] Rerun of pytest, cargo, nextest and vitest reruns exactly the failed ids.
  (CLI slice: `rerun` rebuilds ids from the stored run (`Adapter::rerun`),
  scope `rerun` (pass exits 7), >128 KiB argv falls back to the full suite
  with `selection_full_fallback`. Live-proven against all four real runners
  in `cli_contract::rerun` — see the CLI slice note for the two adapter
  bugs this surfaced and fixed.)

Scope: adapters for cargo, nextest, igl, pytest, vitest, tsc and Generic
(shared JUnit parser, ADR-021 rules); grouping/rank/redaction/budget;
commands `run`, `verify`, `failures`, `detail`, `raw`, `rerun`, `status`.
Benchmarks: raw bytes vs summary bytes on 3 real repos (first `bench.md`
entries). Security: T2, T3, T4, T5, T9, T10, T11.

## P2: MCP server

**Phase report (2026-12-09):** shipped.
- Shipped: hand-written MCP stdio server (`crates/fasttest/src/mcp`,
  NDJSON, 1 reader + 1 writer thread, worker pool `min(4,ncpu)`,
  4 MiB frame cap, const-list version negotiation `2025-11-25` …
  `2024-11-05`), all 9 tools; every run executes under a detached
  `fasttest __supervise` re-exec (`service::detached`), so detach,
  the 50 s soft deadline, `get_run_status` long-poll (≤50 s),
  server-shutdown survival, `cancel_run`, `notifications/cancelled`
  (non-detached only, response suppressed at the writer), and
  2 s `notifications/progress` share one path. Allowlist (T1,
  both `--f v`/`--f=v` forms + per-runner hook denylists incl.
  Tier-2 names), inside-root positionals, trust gate (T1b:
  repo suites need `fasttest trust`; user-global suites trusted),
  and `run_limit` (`max_active_runs`) are enforced in `service`
  before spawn. User-global config (`~/.config/fasttest/config.toml`)
  now loads under the repo file.
- Measured (verified, this host): `tools/list` frame 3365 B ≤ 5120 B
  (3232 B before the round-1 `plan_tests` runner enum, below)
  (golden `tests/contract/mcp-tools-list.json`); CLI/MCP read
  envelopes byte-identical on the same run, run envelopes identical
  modulo run_id/duration/argv-run-dir; detach survived SIGKILL of
  the MCP server with the heartbeat still advancing, then
  long-polled to done; cancel + notifications/cancelled killed the
  whole group (grandchild heartbeat stopped), exit 4.
- Verify: `igl test -p fasttest` green (cli_contract 21, mcp_contract
  8, unit 22); full `scripts/verify.sh` green at handoff (see commit).
- Known gaps: P3 selection (`affected` falls back to full +
  `selection_full_fallback`, as in P1 CLI); Tier-2 runners
  (go/jest/…) enum-valid but `runner_not_detected` until P4 —
  their hook flags still yield `command_not_allowed`;
  `content[0].text` for `get_run_status` running is the short
  running line. Two-client conformance: raw JSON-RPC script
  (`tests/contract/mcp_raw_client.py`, all PASS) + Droid client
  (`droid mcp list` connected, 9 tools, protocol 2025-11-25;
  plan/run/failures/status called live, then removed).

**Scrutiny round-1 fixes (VAL-MCP-013/010, synthesis p2-mcp-server):**
run_limit wedge fixed by pruning `Shared.active` in
`check_run_limit` against store meta/pid liveness
(`service::detached::run_still_active`): detached, soft-deadline
and cancelled runs that finish without a `get_run_status` poll no
longer block new runs on the same server (regression tests
`detach_complete_unpolled_then_new_run_succeeds`,
`cancelled_unpolled_then_new_run_succeeds`,
`soft_deadline_complete_unpolled_then_new_run_succeeds`, each
failing before the fix; a genuinely-running run still hits
run_limit). Go multi-char single-dash flags
(`-run/-count/-timeout/-tags/-parallel/-cpu/-bench/-short`) are
matched in full before the attached-short assumption in
`validate_mcp_args`, so the space form is accepted while
`-exec`/`-toolexec` stay rejected in both forms (unit tests in
`service/detached.rs` plus a live `go test` fixture test).
Non-blocking synthesis items dispositioned: bad-bool coercion
fixed (`opt_bool` errors now propagate as usage at every call
site instead of `unwrap_or(false)`); `plan_tests` schema now
carries the contracted 15-name runner enum (golden updated,
frame 3365 B); check-then-register race fixed with an admission
gate (`Shared.run_gate`) held across check → spawn → register
(`pipelined_run_tests_only_one_admitted`). Deferred, recorded:
a missing `protocolVersion` still negotiates the newest version
(lenient by design in `mcp::negotiate`; unsupported-only offers
are still rejected per VAL-MCP-009) — no contract clause
requires rejecting a missing version; revisit only if
CONTRACTS §3 changes.

- [x] CLI/MCP parity is byte-identical.
- [x] A 10-minute run survives a 60 s client timeout through detach and long-poll.
- [x] Cancel kills the group within the grace period.
- [x] `tools/list` is ≤ 5 KB.

Scope: hand-written JSON-RPC server, the 9 tools (CONTRACTS §3 / ADR-012,
incl. `cancel_run` — R4-C7), deadline-then-detach and `get_run_status`,
cancel, progress, named suites, `command_not_allowed`, conformance
transcripts from 2 clients. Security: T1, T3, T5.

## P3: Safe selection

**Phase report:** done (commit f339cb5). Selection lives in
`crates/fasttest/src/select/` and is shared by CLI run, `--explain`,
`plan`, MCP `run_tests` and MCP `plan_tests` (S2: one computation;
plan spawns no runner and writes no run row). Tree hash: `git
ls-files` output hashed in Rust inside a 2 s budget (T1c: no
`.git` writes, no filter execution — proven by the evil-filter
test). Baseline: last verified run manifest per `scope_key`
(cwd-relative root, framework, normalized argv, env allowlist with
resolved tool binary + version), stored in fasttest manifests, so
it survives `git gc --prune=now`. Classifier (S3): every Full
carries machine-readable reasons (lockfile, toolchain, CI,
env-file, `build.rs`, proc-macro crate, `include_*!`,
`//go:embed`, configs, deletion, rename, >30% sources, unmapped
files, `always_full_globs`, no/missing baseline, not-git,
evidence below parsed). Tiers: cargo/nextest/igl reverse-dep
graph closure (`-p` + `--no-fail-fast`), go graph via
`go list -deps -test -json`, vitest `related` and jest
`--findRelatedTests` native tiers (tool absent → Full with
reason); pytest has no default selector and resolves Full.
Subsets never verify (S1): a passing affected run exits 7.
`--strategy failed-first` fell back to full with
`selection_full_fallback` in P3; the risk-ordered strategy
(rerun -> affected -> full) landed in P6.
New `go` and `jest` adapters land with this phase (full Tier-2
goldens remain P4). Scope JSON grew optional `reasons`/`tier`/
`selected` fields; plain full serializes exactly as before
(schema_version 1 unchanged). Benchmarks:
`docs/verification/bench.md` (full vs affected on this repo and a
vitest project; mutation recall 4/4 across tiers in
`cli_contract/selection.rs`). Known sharp edges: a lockfile
generated by the baseline run itself (e.g. first-ever
`Cargo.lock`) is absent from its manifest, so the next plan
reports `lockfile_changed` until a verified run records it;
`scope_key` in plan output can be redacted when an env secret
value is a substring of it (selection is behavioral, keyed on the
unredacted value in the store). The tree-hash 2 s timeout path is
covered by a zero-budget unit test rather than a
timing-dependent live fixture.

**Scrutiny round-1 fix (VAL-SELECT-001/016):** the classifier now
also scans every snapshot `.rs` file for literal
`include!`/`include_str!`/`include_bytes!` targets (mirroring the
`go:embed` scan), so a target-only change forces Full with
`include_target_changed:<target>` even when the including file is
unchanged (regression test `include_target_only_change_forces_full`,
fails before the fix). The VAL-SELECT-016 bench is now committed
and reproducible: `benches/selection/` (cargo-ws + vitest-app
fixtures, `run-bench.sh`) with per-row selected/total counts and
direct `plan` selection/tree-hash overhead (cargo 31 ms, vitest
44 ms median) in `bench.md` section C; sections A/B are historical.

- [x] Fixture repos prove each full-suite trigger.
- [x] A reverse-dependency crate change selects its dependents.
- [x] The baseline survives `git gc --prune=now`.
- [x] Worktrees work.
- [x] Every `Full` result has reasons.
- [x] A mutation test passes: an injected break in a dependent crate is always caught.

Scope: tree hash and baseline refs (manifests, never git refs — R4-C8),
`scope_key`, the classifier, cargo and go graph tiers, vitest and jest
native tiers, `plan`, `--strategy failed-first`.
Benchmarks: wall time full vs affected on 2 real repos.

## P4: Tier-2 adapters

**Phase report:** shipped. All nine Tier-2 adapters (go test2json
with subtest-panic attach, jest `--json`, eslint, ruff, clippy,
Maven/Gradle shared JUnit XML, dotnet TRX, playwright JUnit) land
with pure core parsers in `fasttest-core/src/adapters/` and bin
adapters (detect/plan/rerun) in `crates/fasttest/src/adapters/`.
Shared JUnit-family parsing reuses Tier-1 `parse_junit` (one
reader, totals cannot diverge); artifact discovery extends the
supervisor with bounded cwd globs under the same pre-spawn
`(len, mtime)` freshness snapshot (T10). Collision rules keep
user output flags sovereign (user formats/loggers/reporters are
never overridden; in-root user artifacts are reused, out-of-root
falls back to runner text). Exit contradictions synthesize a
`nonzero_exit_without_parsed_failures` harness diagnostic (or a
`crash` diagnostic with the possible-OOM hint for unsent-signal
kills) in every Tier-2 parser. CLI/MCP `--runner` accepts all 15
registered runners; `cargo clippy` runs as `--runner clippy`
(cargo args split at the first rustc flag back behind `--`).
Fixtures captured from real runners by
`tests/fixtures/capture-tier2.sh` (go 1.27.1, jest 29.7.0,
eslint 9.39.5, ruff 0.14.0, clippy 0.1.98, Maven 3.8.7/Java 21,
Gradle 9.1.0, dotnet 8.0.428, playwright 1.57.0): 91 cases
(pass/fail/multi-fail-same-root/collection/timeout-partial/
empty/malformed/huge/parametrized/unicode per runner, plus go
subtest-panic crash), golden-checked in `adapters_golden.rs`
with a parser-never-panics truncation sweep. Stale artifacts are
covered at supervisor level (glob variant) and end-to-end
through the binary with a fake `mvn` (VAL-ADAPT2-002), including
the user `-Dsurefire.reportsDirectory` in-root collision.

**P4 follow-up fix (cargo/clippy contradiction synthesis):** the
shared Tier-1 `CargoParser` never called `synthesize_contradictions`,
so the clippy malformed golden reported
`Contradicts(nonzero_exit_without_parsed_failures)` with zero
diagnostics (exit code still derived failed/1 correctly). The
cargo parser now synthesizes at the end of `parse` (stderr tail,
8192-byte cap, same as the Tier-2 parsers); clippy delegates to it,
so both Framework paths are covered, including the
unsent-signal `crash` diagnostic. Only `clippy/malformed`
re-blessed (diagnostic addition only; verdict/totals/verified/exit
unchanged); all cargo goldens unchanged. Regression test
`cargo_clippy_nonzero_without_failures_synthesizes_contradiction`
(fails before the fix).

ROADMAP acceptance, verbatim: goldens for each, plus the stale-artifact test.

- [x] Goldens for each Tier-2 adapter: go, jest, eslint, ruff, clippy, Maven, Gradle, dotnet TRX, playwright.
- [x] The stale-artifact test passes (an artifact with mtime before run start is never read as current).

Dependencies: P1.

## P5: Reporter plugins

**Phase report:** shipped. Stock reporters are embedded in the
binary and materialized into the run dir (`service/plugin.rs` +
`service/plugins/`): pytest `fasttest_reporter` (JSONL via
O_APPEND `os.write`, records: `hello`, `collected`,
`collection_error` with `reprcrash`, per-phase `test` records,
`sessionfinish`) loaded through `PYTEST_ADDOPTS=-p
fasttest_reporter` with the plugin dir **appended** to
`PYTHONPATH`; vitest reporter (`.mjs`, collects via
`onTestCaseResult`, flushes final `task.result` states at
module/run end — vitest 5.1.2 fires the case hook before results
settle, verified live) and jest reporter (`.cjs`, streams per-file
`onTestResult` events) added alongside the default reporter with
`--outputFile`/JSONL only inside the run dir. Loading is opt-in
only (`--plugin[=<path>]` or the user-global `[run] plugin` key;
a repo `fasttest.toml` plugin key is rejected `config_untrusted`,
T1b; no env mapping). `verify` (and MCP `verify:true`) never
loads a plugin. pytest plugins are skipped under
`PYTHONSAFEPATH`, `-I`, or `-E` (incl. `python -I -m pytest`
detection). A missing `hello` falls back to JUnit/JSON with
identical verdict/counts (the `-rfE` injection grew `-rfExX` so
JUnit xfail cases remap to XFailed like the plugin path). A
plugin import/load failure (no hello, no outcomes, raw streams
name the plugin) retries exactly once without it and warns
`plugin_failed`. Loaded plugins set `plugin_loaded`, so V1 never
verifies on plugin evidence (a plugin pass exits 7). Fixtures
captured from real runners through the built binary by
`tests/fixtures/capture-plugin.sh` (pytest 9.1.1, pytest-xdist
3.8.0 venv, vitest 5.1.2, jest 29.7.0): `pytest/plugin-{pass,
fail,collection,fallback,xdist}`, `vitest/plugin-{pass,fail}`,
`jest/plugin-{pass,fail}` goldens in `adapters_golden.rs` plus
binary e2e in `tests/cli_contract/plugin.rs` (attempt-counted
import failure, repo-module shadowing, guards, config trust,
broken JS reporters). No bench.md entry: P5 is acceptance-gated
(ROADMAP), not bench-gated; no perf numbers are claimed.

- [x] With the plugin missing, fasttest falls back to JUnit.
- [x] The plugin works under xdist.
- [x] It does not shadow repo modules.

Scope: the pytest plugin, plus vitest/jest reporters for streaming
per-test events and exact ids (ADR-017). Dependencies: P4.

## P6: History intelligence

**Phase report:** shipped. History intelligence lives in
`fasttest-store/src/history.rs` (SQL, deterministic) with the
service layer (`service/history.rs`) supplying git ancestry.
Observations collapse per (run, test) at the highest attempt over
`done` runs; a counted flip is a polarity change between
consecutive eligible observations at the same `tree_hash` and
same `env_fp`, or a rerun flipping its parent at the same tree.
Flaky iff same-(tree, env) outcomes disagree or a rerun flips;
`flaky_score` is an EWMA (alpha 0.1, seed 0) over counted-flip
indicators of the last 50 eligible observations, exposed as
`flaky:{flips, window}` and recomputed deterministically in
`test_stats` (cumulative across results folding via folded-base
accounting). Regression only when a test fails now and passed in
the last verified run at a different tree whose `git_head` is an
ancestor of the current head (never unverified, divergent, or
same-tree). Runs now record the real ADR-011 `env_fp`
(tool@version + env allowlist) and `git_head`; `group_view`/`detail`
annotate `new`/`flaky`/`regression` per stored run (detached
reconstruction matches foreground). `history [--test|--group]
[--limit] [--json]` and `flaky [--json]` are store-backed,
redacted, carry `history_depth` and `aggregated`, and match MCP
`test_history` byte-identically (read parity test). Retention
defaults 100 runs / 1 GiB (`[retention]` in `fasttest.toml`),
first-hit, oldest unpinned first; GC pins active leases, the last
verified baseline and latest failing run per `scope_key`, and
running runs, warns `retention_pinned_exceeds_budget` and deletes
nothing pinned when pins exceed budget, prunes raw under
`gc.lock` via resumable `.trash/<id>` (crash leftovers resumed
first), folds results older than the newest 1000 runs into
`test_stats` (`aggregated:true`), and a pruned run's raw reads as
`error.code="raw_pruned"` exit 3, never empty success. `reindex`
rebuilds from `meta.json` alone (corrupt DB renamed
`state.db.corrupt-<ts>`). `--strategy failed-first` is implemented
(risk-ordered rerun -> affected -> full, final scope full, phases
recorded under `data.strategy.phases`; P3's full fallback retired).
schema_version stays 1 (additive optional fields only;
`run-envelope.json` golden refreshed for truthful `new` and the
new optional `regression`).

Measured: `scripts/verify.sh` green, 262 tests (store
`history.rs` suite 9 deterministic SQL tests VAL-HIST-001..008,
plus 6 binary-level tests in `cli_contract/history.rs`: same-tree
flaky fixture, regression vs verified ancestor / divergent /
unverified controls, GC prune + `raw_pruned`, failed-first
phases, history redaction). Manual binary exercise confirmed:
same-tree flip annotated `flaky:true, regression:false`,
`flaky` score 0.1 flips 1/window 2, failed-first phases
rerun/affected/full with final scope full, gc warning
`retention_pinned_exceeds_budget` with 3 pinned runs retained.
Known gaps: the meta-missing DB fallback in `group_view` still
reports `flaky`/`regression` false (annotations need the store +
git, only computed on the meta path); the rerun phase run carries
the pre-existing coarse `rerun:<parent>` scope key. The live
>2 s tree-hash proof remains the zero-budget unit path (disk-tight
workspace).

- [x] A deterministic SQL test suite.
- [x] A flaky fixture is detected at the same tree.
- [x] A regression is detected only against a verified ancestor.

Scope: flaky scoring, regression detection, `history`, `flaky`, the
`failed-first` ordering by risk, retention and GC with leases.
Dependencies: P3.

## P7: Coverage-tier selection (opt-in)

**Phase report:** deferred (bench-gated justify-or-defer, ADR-024).
Measured before exposure on a 15-test pytest corpus (9 seeded
breakages, harness `benches/coverage/measure.py`): breakage recall
9/9 only with forced-Full rules on unattributed lines, subset
aggregate precision 9/13 = 0.69 (worst case 0.25), map capture
1.60× bare wall time. Rust probe: `igl coverage` aggregate output
has no per-test attribution in one pass (one filtered run per test
required). Decision: do not ship the subset tier — pytest-cov is a
per-repo dependency absent here, the map would be coverage.py's
internal SQLite format or a self-captured instrumented run, toy
recall does not transfer to subprocess/uncovered-line hazards, and
ADR-009 forbids skipping on doubt. Shipped instead: `--select=coverage`
on `run`/`plan` as an explicit deferred opt-in that always
resolves to Full with reason `coverage_tier_deferred` and reads no
coverage map (stale, missing and current maps alike). Full
measurement and rationale: `docs/verification/bench.md`
2026-12-10 entry and ADR-024. Schema stays 1 (additive flag).

- [x] It is never the default.
- [x] A stale map forces a full run. (No map is ever trusted in the
  deferred tier; stale/missing/current all resolve Full.)
- [x] Its precision and recall are measured before it is exposed.
  (Measured; exposure deferred per ADR-024, not shipped.)

Scope: `--select=coverage` for pytest (coverage.py contexts) and for Rust
(`igl coverage`). Dependencies: P3, P6.

## P8: Strong isolation

**Phase report (2026-12-10, ADR-025):**
- Shipped: `--isolate=cgroup` opt-in Linux via `systemd-run --user
  --scope` (exec-in-place; pidfd/group machinery unchanged),
  INT->TERM->`cgroup.kill` escalation, and a post-exit
  `cgroup.kill` of all leftovers at every exit kind before the
  subreaper sweep accounts survivors (VAL-COVISO-004).
- Measured (`bench.md` 2026-12-10, `benches/cgroup/`): +10 ms
  median (+2.9%) per run, no RSS/envelope change; limits read back
  in-scope (8G / 400%); `MemorySwapMax=0` makes `MemoryMax` a hard
  bound (512 MiB under 64M: swapped-through without it, OOM-killed
  with it).
- Verify: exec cgroup tests + binary cli_contract tests green
  (see commit); full `scripts/verify.sh` result in the commit
  report.
- Known gaps: macOS branch is code-pathed + `doctor`-surfaced but
  not executable on this Linux host (errors exit 3, orphans
  unknown, never faked); MCP has no isolate input (frozen §3);
  limits are exec-API fields with no CLI surface.

ROADMAP states no separate acceptance list for P8; its scope items are
the checklist:

- [x] `--isolate=cgroup` (systemd-run scope, `cgroup.kill`) is implemented.
- [x] Memory and CPU limits are implemented.
  (`MemoryMax=8G` + `MemorySwapMax=0` + `CPUQuota=400%` defaults,
  overridable at the exec API; enforcement tested.)
- [x] macOS parity notes are documented.
  (`doctor` platform/cgroup checks + ADR-019/025; `--isolate=cgroup`
  errors exit 3 there, orphans reported unknown.)

Dependencies: P0. Can run parallel after P1.

## P9: Ecosystem and team

**Phase report (2026-12-10, ADR-026):**
- Shipped: JSONL export sink (`export` command), `fasttest-trim`
  Go sidecar + RankHint with permutation/subset validation and
  deterministic fallback, release-packaging evidence (G4), and
  the pytest `src.`-import fix (below). Deferred with measured
  rationale: OTLP sink, hermetic cache, Windows/Job Objects.
- Measured: 3-repo failing corpus raw-vs-summary bytes
  (12.8–24.2x at 100 failures, worse than 1x at 1 failure on
  pytest — all in bench.md), bare-vs-wrapped/full-vs-affected
  timing, sidecar overhead (11 ms direct / +0.28 s at 100 real
  groups), stripped release binary 7.28 MiB.
- Verify: `scripts/verify.sh` green at handoff (this section
  landed with the green run); `fasttest verify` on this repo
  exits 0 (328 passed, verified:true).
- Known gaps: `cargo deny` absent on host (G4 gap, recorded);
  macOS VAL-COVISO-005 branch unexecuted-on-host; Windows
  unsupported; ~30 ms/group finalize overhead at 100 failures
  ([H] cause, follow-up issue below).
- `trim-2/` untouched (checksum guard green throughout).

ROADMAP scope items, dispositioned per bench.md (ADR-026):

- [x] The JSONL export sink. (`export` ships; OTLP deferred —
  no collector on host to validate against, measured.
  VAL-ECO-001 shipped branch, VAL-ECO-002 deferral branch.)
- [x] The `fasttest-trim` sidecar and `RankHint`.
  (`tools/fasttest-trim/` Go sidecar via `replace` to trim-2;
  core permutation/subset validation; contract tests with
  valid/subset/superset/duplicate/slow/oversize/crash doubles
  at the real binary. VAL-ECO-003/004.)
- [x] The hermetic cache research spike. (Measured and
  DEFERRED: repeat cost vs plan overhead in bench.md; no
  adapter proves input completeness; ADR-018 kept.
  VAL-ECO-005 deferral branch.)
- [x] Windows Job Objects. (NOT shipped — documented
  unsupported; `doctor` says so, unit-tested wording.
  VAL-ECO-006.)
- [x] Release packaging. (Cargo.lock committed + gate-checked,
  stripped binary 7.28 MiB measured, CHANGELOG.md with
  contract changes, own-repo `verify` exit 0; `cargo deny`
  absent recorded as known gap. VAL-ECO-008/G4.)

### Final audit (P9 close-out, VAL-SEC-001/004, VAL-CROSS-001..004, VAL-DOC-007)

**FINAL-AUDIT NOTE 1 (pytest `src.` imports, from P7 bcce45f) —
disposition: FIXED.** Adapter appends repo root to PYTHONPATH
(append, never prepend) in plan/rerun/wrapper tiers; Tier-1
goldens re-validated (17 golden tests green), core rank_hint
units green, live regression
`pytest_src_prefixed_imports_collect_live` (fails before the fix
with a collection error — safe direction, never false-green —
and passes after). Recorded in ADR-026.

**FINAL-AUDIT NOTE 2 (macOS VAL-COVISO-005 branch, from P8
d97e885) — disposition: known unexecuted-on-host branch.**
The macOS `doctor`/IsolationUnavailable posture is code-pathed
and unit-worded (`platform_detail` tests) but cannot execute on
this Linux host; no macOS CI job was added (CI scope is the
Linux verify mirror, and an unexecuted job we cannot verify
would be a weaker claim than the honest record). Never claimed
as executed; stated here and in README.

**Security completeness T1–T13 (VAL-SEC-001/004).** Every row
maps to an implemented mitigation, a live ADR, and a named
test resolved in the tree this session (one honest gap: T13's
`cargo deny` is absent on host — gap recorded, lockfile gate
now in verify.sh):

| ID | Mitigation (short) | ADR | Named test |
|---|---|---|---|
| T1 | allowlist, trust, argv0 registry | 012 | `allowlist_trust_and_cardinality`, `go_space_form_flags_accepted_live_and_exec_rejected` (mcp_contract) |
| T1b | trust gate; plugin/sidecar paths global-or-CLI only | 012/016/017 | same fn (`config_untrusted` cases); `plugin_key_trusted_global_only_repo_rejected`, `sidecar_key_trusted_global_only_repo_rejected` (config units) |
| T1c | ls-files + Rust hashing, no git filters | 009 | `tree_hash_never_executes_filters_or_writes_git` (cli_contract/selection) |
| T2 | output_flags denylist; inside-root artifacts | 005 | `allowed_flags_exclude_output_flags` (adapter units); `plan_injects_and_collision_rules` (pytest adapter) |
| T3 | redaction all surfaces; 0600/0700 state | 010/012 | `redaction_covers_summary_and_raw` (cli_contract); `p9::export_jsonl_matches_run_and_redacts`; distill_redact_sanitize suite |
| T4 | canonicalize + inside-root + size cap | 014 | `snippet_confinement_rejects_traversal_and_outside`, `snippet_symlink_to_outside_rejected_after_canonicalize` (distill_frames_snippet) |
| T5 | sanitize injection controls; JSON-string confinement | 022 | `sanitize_strips_injection_controls` (distill_redact_sanitize) |
| T6 | 64 MiB combined cap, free-space guard, run limits | 004/011/012 | `flood_capped_combined_artifact_intact`, `low_disk_guard_triggers_output_limit` (exec); `detach_survives_server_death_longpolls_and_run_limit` (mcp) |
| T7 | process group + subreaper/pidfd sweep; opt-in cgroup | 004 | `setsid_escapee_swept_after_timeout`, `cgroup_timeout_kills_setsid_escapee_with_limits` (exec) |
| T8 | pidfd before ppid+starttime check; signal via pidfd | 004 | `probe_pidfd_open_poll_send_signal` (exec probe) + escapee sweep tests |
| T9 | V1 + exit precedence + contradiction rules | 007/008 | derive truth-table + proptest suites (fasttest-core); P9 false-green spot probe below |
| T10 | per-run artifact dirs; freshness snapshot | 005/021 | `stale_surefire_xml_rejected` (cli_contract/tier2) |
| T11 | ids after `--`; leading-dash rejected | 009 | `rerun_nodeids_and_hostile_ids` (pytest adapter units); `validate_rerun_segment` |
| T12 | symlinked state dir refused; 0700 create | 010 | `symlinked_state_dir_is_refused_and_nothing_written_through` (store layout) |
| T13 | pre-approved deps only; Cargo.lock committed | STANDARDS §2.4 | verify.sh Cargo.lock gate (added P9); **gap: `cargo deny` absent on host** |

**Cross-flow (VAL-CROSS-002):** scripted
`run -> failures -> detail -> raw -> rerun -> history` green
end-to-end as `p9::cross_flow_run_failures_detail_raw_rerun_history`
(live pytest fixture, consistent refs; rerun = exactly the 2
failed ids; history reflects both runs).

**False-green stop rule (VAL-CROSS-001):** zero open false-green
findings. Spot probe this session: `verify` on a failing pytest
fixture exits 1 (`verdict: failed, verified: false`). V1/exit
precedence unchanged (no derive changes in P9).

**Negative gates bite (VAL-CROSS-004),** mutations in a scratch
copy only, reverted after: (a) one appended line under
`trim-2/` makes `scripts/verify.sh` exit 1 at the checksum step;
(b) failing-fixture `verify` exits 1 (above); (c) mutating
`tests/contract/help-main.txt` makes `help_goldens_match` fail
(cargo path, exit 101) and pass again after revert. Method note:
the igl CAS served a cross-tree cached test binary with the
original `CARGO_MANIFEST_DIR` in the scratch copy, so (c) was
run via the documented cargo fallback; in the real tree the
igl path is the gate (verify.sh green).

**Phase close-out audit (VAL-DOC-007):** P0/P1 phase reports
added below; P2–P8 reports were already recorded. No perf/
token number is quoted in README/PROGRESS except bench.md
entries (selection, toolchain, coverage, cgroup, P9).

**Follow-up issue (non-blocking):** wrapped overhead grows
~30 ms per failure group at 100 failures (bench.md P9 entry,
[H] cause in finalize/annotation). Fix candidate: profile
`history::annotate_groups` + group persistence; not a P9
correctness issue (verdicts unaffected).

Dependencies: P3, P4. (Both done; P5–P8 also done.)

## Toolchain native tuning + CI cache (2026-12-10, ADR-023)

Neon-corrected dual baseline (local igl+hyprlnk+CAS vs CI cargo+rust-lld)
measured in `docs/verification/bench.md`: cold CAS-isolated build
26.3–39.5 s dominated by the libsqlite3-sys C build script;
`--test-jobs 4` adopted in `scripts/verify.sh` (serial ~39 s → median
17.53 s, full suite repeatedly green incl. exec/store/cli_contract);
`build.feature-unification=workspace` deferred (no measured win);
external-linker gate (link ≥15% and ≥2 s) not met — nothing installed.
CI pinned to rustc 1.98.1 (`rust-toolchain.toml` + workflow assertion),
all actions to 40-char SHAs, `Swatinem/rust-cache` v2.9.3 added,
`CARGO_INCREMENTAL=0`, line-tables-only dependency debuginfo for the
cargo path. Three pre-existing cargo-only clippy sites in test code
fixed so the cargo CI path is green (igl clippy already passed).

## M4 scrutiny follow-ups (2026-12-10)

From `validation/p5-p7-p8-p9-ecosystem/scrutiny/synthesis.json` (all
PASS, three concrete non-blocking notes):

1. **Sidecar deadline covered the stdin write.** `service/sidecar.rs`
   wrote the request inline before the 2 s deadline was created, so a
   double that never reads stdin blocked past the bound once the 64 KiB
   pipe buffer filled. The write now runs on a writer thread while the
   main thread enforces the deadline from before spawn (spawn+write+
   response), and the child is killed on timeout, which breaks the pipe.
   Regression: `p9::sidecar_never_reading_double_large_request_falls_
   back_within_bound` (150 real pytest failures, ~310 KiB request) plus
   a `service::sidecar` unit test. Measured before-fix 35.4 s
   (write blocked until the 30 s double exited), after-fix 12.6 s
   wall for the whole test (sidecar bound 2 s, <10 s asserted).
2. **Cgroup capture failure is retried and warned, never silent.**
   `capture_cgroup_path` `None` used to disable cgroup handling for the
   whole run with no signal. The supervisor now retries
   `try_capture_cgroup_path` from its wait loop for a bounded 5 s window
   (registration precedes exec; retrying at the 1 ms isolated cadence
   for a 30-min suite would only burn `/proc` reads), arms the drop
   guard + membership snapshot on a late capture, and reports
   `ExecOutcome::cgroup_capture_failed` → `cgroup_capture_failed`
   warning (additive contract code, `schema_version` 1, verdict/exit
   unchanged; ADR-025 follow-up + CONTRACTS §2 warning list).
   Coverage: exec unit + `cgroup_capture_failure_is_surfaced_not_silent`
   (fake `systemd-run` registering no scope) and
   `cli_contract::isolate_cgroup_capture_failure_warns_not_silent`.
3. **MCP parity flake root-caused, not merely stress-tested.**
   Signature (`MCP groups=[]`/`diagnostics_total=0` vs CLI `groups=[1]`,
   identical totals) matched `complete_run` flipping meta/DB to `done`
   and stamping totals BEFORE `record_groups`/`record_occurrences`
   (annotation needs the done run). A status reader landing in that
   window rendered a group-less terminal envelope; the 150 ms poll made
   the window wider under parallel load. Fix:
   `detached::done_still_finalizing` reports running while the
   supervisor lives and the recorded groups/occurrences do not yet
   account for `totals.diagnostics_total`; a dead supervisor renders the
   stored done record as-is. Regression
   `done_meta_still_finalizing_reads_as_running` (fails before the fix
   with exactly the flake envelope). Stress evidence: `igl test -p
   fasttest --test-jobs 4` 3x green (133 tests each) and the single
   parity test 10x green under 8 spinning background processes
   (0/10 failures), all after the fix. Full `scripts/verify.sh`
   (334 tests) green afterward.

`scripts/verify.sh` green at handoff; V1/exits/fp1 and the
sidecar/cgroup/MCP goldens otherwise unchanged.

## E2E defect fix: retry-hidden failure was a false green (2026-12-10)

From the `e2e-verify-core-engine` round-1 report (VAL-CORE-007 FAIL,
the mission's false-green stop rule).

**Defect.** nextest `retries > 0` (`.config/nextest.toml`) writes the
failed attempts as `<flakyFailure>`/`<flakyError>` children of a
testcase whose final outcome is `Passed`, and the run exits 0. The
shared JUnit parser ignored those elements, so a retry-hidden failure
became `verdict: passed`, `verified: true`, exit 0 — reproducibly, with
a real nextest 0.9.152 fixture. `PassedWithFlaky` was unreachable from
any adapter, and `--flaky pass`/`--flaky fail` produced byte-identical
envelopes (the contract's 1/0/1 ladder did not exist).

**Fix (V1 and the exit table untouched).** The shared JUnit parser
recognises `<flakyFailure>`/`<flakyError>` (and self-closing forms) as
a *retried-then-passed* signal: the testcase record stays `Passed`,
`JunitOutcome::flaky` counts it, and the nested `<system-out>`/
`<system-err>` are not captured as the passing case's failure text.
`<rerunFailure>`/`<rerunError>` (which follow a real failure) are not
flaky. `TestTotals` gained a `flaky` field (additive, `schema_version`
1) and `ParsedFacts.flaky` feeds `ExitPolicy::assess`, which maps a
clean test exit with hidden retries to `PassedWithFlaky` (a real
failure or timeout still wins). nextest's text fallback also maps the
`FLAKY` progress line. `merge_doctest_results` keeps
`PassedWithFlaky` (the `verify` doctest phase must not launder it), and
`service::execute_core` re-applies `candidate_with_flaky` and stores
`totals.flaky`. `detached::outcome_from_meta` and `render_json` now
surface the stored flaky count instead of hardcoding 0. Per U2,
`PassedWithFlaky` exits 1 by default, 0 only under `--flaky pass`, and
is never `verified`.

**Fixtures.** `tests/fixtures/nextest/flaky/` captured from real
cargo-nextest 0.9.152 with `.config/nextest.toml` `retries = 1` (test
fails on `NEXTEST_ATTEMPT=1`, deterministic by attempt, not timing);
re-runnable via `tests/fixtures/capture.sh`. Only the new fixture's
`expected.json` was eyeballed-then-blessed by hand; the other 188
adapter goldens were re-blessed by the harness and the diff is exactly
the additive `"flaky": 0` line.

**Tests (all fail before the fix).** `adapters_unit::
junit_flaky_failure_is_retried_then_passed`,
`adapters_unit::flaky_facts_assess_to_passed_with_flaky`,
`adapters_unit::merge_doctest_preserves_passed_with_flaky`, the
`nextest/flaky` golden, and the end-to-end
`cli_contract::flaky::nextest_retry_hidden_failure_is_never_verified` /
`flaky::flaky_exit_ladder_pass_and_fail` (replay the captured real
JUnit through a fake `cargo` on PATH so the real adapter, parser,
service, derive and exit table run). Verified live against the real
nextest fixture: `verify --json` → `passed_with_flaky`,
`verified: false`, exit 1; `--flaky pass` exit 0; `--flaky fail` exit 1;
the same verdict/totals over MCP `run_tests` and `get_run_status`.

## E2E defect fix: output cap bypass for fast writers (2026-12-10)

From the `e2e-verify-core-engine` round-1 report (VAL-EXEC-008 FAIL).

**Defect.** `--max-raw-bytes` was enforced only by the 250 ms size
poll inside the wait loop, so a child that wrote its whole output and
exited inside one poll window was never capped: a 200 MB unbuffered
writer recorded as a clean pass with 200000000 bytes on disk (2.98x the
64 MiB default, reproducible twice), a 100 MB burst likewise, and
`--max-raw-bytes 2MiB` reached 188696508 bytes (90x). A child that
outlived the poll had the cap fire, but it kept writing through the
escalation grace, so the on-disk artifact was still unbounded, and the
overshoot lived only on `ExecOutcome::overshoot_bytes` — never on the
CLI/MCP envelope.

**Fix (V1 and the exit table untouched).** The supervisor re-checks
the combined size once after the child is gone and before the service
parses. If the cap was crossed and no escalation had fired, it
synthesises `OutputLimit` (no signal — the child already exited) so a
fast flood cannot post-date the poll; in both shapes it records the
true overshoot measured against the dead child's files and truncates
the raw files back to the cap, keeping the stream prefixes. Artifacts
the tests write are untouched. The service surfaces the detail as an
additive `data.raw.limit {reason, cap_bytes, overshoot_bytes,
truncated, after_exit}` object on the run envelope (CLI `--json`, MCP
`structuredContent`, and text mode), stores it in `meta.json` as
`raw_limit`, and re-renders it from the stored record on later reads;
`schema_version` stays 1 (additive fields only).

**Consequence for the existing flood test.** `flood_capped_combined_
artifact_intact` asserted `overshoot_bytes == on-disk - cap`. With a
bounded artifact the on-disk size stops at the cap while the recorded
overshoot is the true byte count, so that assertion became a
non-zero-overshoot plus `<= cap` check.

**Tests (all fail before the fix).**
`fasttest-exec` `supervised::fast_writer_flood_capped_after_exit`
(no-sleep 200 MB burst at the 64 MiB default and at a 2 MiB override;
artifact intact) and `supervised::low_disk_limit_is_not_a_byte_overshoot`,
`fasttest-store` `lifecycle::raw_limit_round_trips_through_meta_and_reindex`,
`cli_contract::output_limit::*` (fast python write loop and `head`
burst at both caps → exit 4 `output_limit`, bounded envelope and
on-disk raw, stored limit + reindex, retained prefix), and
`mcp_contract::capped_run_surfaces_limit_on_mcp_envelopes`
(`run_tests` + `get_run_status`). Verified live on the built binary:
the 200 MB python burst and the `head` burst both exit 4 with
`raw.limit.reason=max_raw_bytes`, on-disk 2097152 B at a 2 MiB cap;
a paced writer records a ~1 MiB overshoot and `truncated: false`.

## E2E defect fix: cross-session env-secret redaction (2026-12-10)

From the `e2e-verify-core-engine` round-1 report (VAL-SEC-003 FAIL).

**Defect.** Secret redaction was computed from the *reading* process
environment (`service::collect_secrets` → `core::secrets_from_env`).
A token that existed only in the producing run's shell was therefore
dumped in plaintext by every later read: `failures`, `detail`, `raw`,
CLI text mode, and MCP `get_failures`/`get_failure_detail`/`read_raw`.
Because the raw message was persisted, the leak was durable — it
survived reindex, and `meta.json` held 2 plaintext occurrences for a
one-line failing assertion. Same-session reads were clean, which is
exactly why the earlier redaction tests passed.

**Fix (ADR-027).** Redaction is now self-contained at write time.
`service::execute_core` applies the run's secrets and configured
`redact_extra_patterns` to every derived string before persisting
(representative message/`error_type`/symbol, occurrence diagnostics,
frame functions, `fp_inputs` JSON, stored snippet lines), and records
the producing values in `runs/<ulid>/secrets.json` (0600, additive
layout, `schema_version` stays 1). Read paths merge that record with
their own environment (`read::secrets_for_run`, and
`read::secrets_for_dir` for the run-spanning `history`/`flaky`/
`export`), so a later session still redacts the raw stream window and
freshly-read snippet source lines. `render_run_text` gained the same
redaction the JSON path already had (text mode previously had none).
Fingerprints, cluster ids, test ids and site/frame file+line stay
verbatim, so grouping, rerun, history and `changed_since_run` are
unaffected — the snippet comparison redacts the current lines before
comparing. Raw bytes on disk stay verbatim (VAL-EXEC-009) and
`--unredacted` is unchanged.

**Why `shape_patterns` is cached.** Redaction now runs per group and
per occurrence (it ran once per surface before), and `collect_spans`
compiled its nine shape regexes on every call. They are compiled once
into a `OnceLock` so the write path does not recompile them per
group. This is a correctness/overhead fix, not a benchmark result:
no timing is claimed here, and `docs/verification/bench.md` carries no
redaction measurement (AGENTS.md rule 12).

**Tests (fail before the fix).**
`cli_contract::env_secret_redaction_survives_a_different_session`
(produce with `MY_API_TOKEN` exported, then read `failures`, `detail`,
`raw` and text mode from a process with the variable removed; assert
the stored `meta.json` and `state.db` carry no plaintext),
`cli_contract::redacted_snippet_does_not_report_a_spurious_change`,
and `mcp_contract::mcp_reads_redact_secrets_from_a_prior_session`
(`get_failures`, `get_failure_detail`, `read_raw`).

**Known residual (recorded, not fixed).** A secret that a runner puts
in a *test id* (a pytest parameter value) still persists in
`meta.json`/`results` and the rerun `argv`, because test identity
must stay verbatim for rerun and history (ADR-027). Rendered read
surfaces show it redacted (`test_param[[redacted]]`). The reported
defect — secrets in diagnostic messages leaking across sessions — is
fixed on every surface.

## E2E defect fix: redaction on every write path (rerun, MCP supervise) (2026-12-10)

From scrutiny round 1 of `e2e-defect-fixes` (blocking findings 1–2 on
`fix-secret-redaction-cross-session`).

**Defect 1 (rerun).** `read::rerun` built `RunRequest::new` and never
set `redact_patterns` or `extra_env`, and never merged the parent
run's recorded secrets. Measured: a rerun with
`FASTTEST_REDACT_EXTRA_PATTERNS` stored 4 plaintext pattern hits in
`meta.json` (the producing `run` stored 0) and leaked 1 hit each on
`failures`/`detail` when read without the pattern; an allowlisted
value kept by `run` became `[redacted]` after the rerun and `env_fp`
changed (irreversible over-redaction).

**Defect 2 (MCP).** `detached.rs` set `req.redact_patterns` for the
spawner, but `SuperviseSpec` had no such field and `supervise_main`
rebuilt the request without it (`spawn_rerun` also hardcoded an empty
`extra_env`). Measured: MCP `run_tests` stored 3 plaintext pattern
hits in `meta.json` plus 1 row in `state.db` and leaked 1 on
`get_failures`, while an identical CLI run stored 0.

**Fix (ADR-027 amendments).** Every write path forwards the same
`[redact]` inputs. `RerunRequest` carries `redact_patterns`/
`extra_env` (populated in the CLI, MCP and `--strategy failed-first`
rerun phase), `read::rerun` copies them onto the new request and
merges the parent's recorded secrets/patterns into the write-time
set (`RunRequest::inherited_secrets`), and `SuperviseSpec` gained
`#[serde(default)] redact_patterns`, populated in both `spawn_run`
and `spawn_rerun` and applied in `supervise_main` beside `extra_env`.
The producing run's `extra_patterns` are now recorded in
`runs/<ulid>/secrets.json` (additive field) so pattern redaction is
self-contained too: a reader with a different config still redacts
`raw` windows and fresh snippet source
(`read::patterns_for_run`/`patterns_for_dir`, applied in
`failures`/`detail`/`raw`/`history`/`flaky`/`export`, MCP
`get_run_status` and MCP text mode).

**Tests (fail before the fix).**
`cli_contract::rerun_persists_redacted_pattern_hits` (rerun with the
pattern env set; 0 plaintext in `meta.json`/`state.db`, then 0 on
`failures`/`detail` read without it),
`cli_contract::rerun_inherits_parent_secrets_from_a_scrubbed_session`
(rerun from a shell without the variable; 0 plaintext anywhere and
still clean reads later),
`cli_contract::rerun_preserves_env_allowlist_semantics` (allowlisted
value stays literal, `env_fp` unchanged),
`mcp_contract::mcp_run_tests_applies_configured_redaction_patterns`
(0 plaintext in the MCP `meta.json`/`state.db` and on
`get_failures`/`get_failure_detail`/`read_raw` from a later session)
and `mcp_contract::mcp_rerun_failed_applies_configured_redaction_patterns`.
Measured pre-fix failures: rerun meta.json kept the pattern hit;
allowlist value read `[redacted]`; MCP meta.json kept the hit.

## E2E defect fix: abandoned recovery warning and mid-file DB corruption (2026-12-10)

From the `e2e-verify-core-engine` round-1 report (VAL-STORE-003 and
VAL-STORE-008 FAIL).

**Defect 1 (VAL-STORE-003).** Recovery itself worked — a stale
`running` row whose supervisor pid was dead flipped to `abandoned`
with no verdict/exit invented. But the mandated `store_recovered`
warning never appeared: `open_writer_store` did
`let _ = store.recover_abandoned();`, discarding the returned
`Vec<RunId>` that `store.rs` documents as feeding the warning, and the
string `store_recovered` did not exist anywhere in `crates/fasttest`.
Only a writer recovers (readers leave the row `running`), so the
recovering invocation's envelope was the only place it belonged.

**Fix 1.** `open_writer_store` no longer re-runs recovery (the writer
open already did it) and `service::recovery_warning` reads
`Store::last_recovery()` into the outcome's new `recovered_runs`;
`render::warning_objects` attaches the ids to the
`store_recovered` object (`{"code":"store_recovered","ids":[…]}`, so a
caller can tell which runs were reclaimed). The run path, `trust`,
`gc` and the `--strategy failed-first` composite (ids gathered across
phases onto the final envelope) all carry it. The recovering run also
records the ids in its own `meta.json` (`recovered_runs`, additive and
omitted when empty), so an MCP terminal envelope reconstructed after a
server restart re-renders the same warning. No verdict or exit is
fabricated for the abandoned run, and readers still never recover.

**Defect 2 (VAL-STORE-008).** Only a bad SQLite *header* triggered
rename + reindex (`looks_corrupt_file`). With a valid header but 7
garbage bytes at offset 4096 (WAL checkpointed), the DB opened clean
and only failed on first read, so `reindex --json` exited 6
`internal` ("database disk image is malformed") and left `state.db`
un-renamed and permanently broken.

**Fix 2.** Corruption is now the `SQLITE_CORRUPT`/`SQLITE_NOTADB`
class *plus* a failed `PRAGMA quick_check` on open, so a header-valid
DB with torn pages is caught before this process writes. A writer
renames it aside, recreates it and rebuilds from
`runs/*/meta.json` in the same transaction the old separate `reindex`
used (`rebuild_from_metas`, shared with `Store::reindex`). The file is
preserved as `state.db.corrupt-<ts>`, raw files are untouched, and
skipped metas are reported, never deleted. `quick_check` was measured
on a 308 MB STRICT DB at ~0.12 s, so the open probe is not a
path-length cost; recovery only rebuilds the (small) runs index, not
raw output.

**Tests (all fail before the fix).**
`fasttest-store` `reindex::header_valid_mid_file_corruption_is_
recovered_by_open_writer` and `…_reindex_recovers_losslessly` (garbage
at offset 4096 with the header intact; before: `Err(DatabaseCorrupt)`
and an un-renamed file), and `cli_contract::recovery::
killed_supervisor_run_is_abandoned_and_next_writer_warns_store_
recovered` (two invocations against the real binary: kill the
supervisor of a `wrap` run, a reader still reports `running`, the next
writer warns `store_recovered` with the abandoned id, a third does not
re-warn, and the abandoned run has no verdict) and `…_mid_file_
corruption_reindexes_losslessly` (before: exit 6 `internal`; after:
exit 0, `state.db.corrupt-*` present, `failures`/`history` identical
to pre-corruption). `recovery::
a_reader_on_a_mid_file_corrupt_db_names_reindex` (a reader reports
`store_unavailable` with a `reindex` hint rather than `internal`; the
next writer rebuilds). `recovery::
recovered_run_surfaces_store_recovered_over_mcp` (kill a detached
supervisor, a new server's run records the ids, `get_run_status`
reconstructed from meta still carries `store_recovered` with the
abandoned id), and `lifecycle::
recovery_ids_recorded_on_the_recovering_run_survive_meta_and_reindex`.
`schema_version` stays 1 (additive warning detail and optional meta
field).

## E2E defect fix: distillation `new`/snippet/site/cluster and contradiction groups (2026-12-10)

From the `e2e-verify-core-engine` round-1 report (VAL-DISTILL-006,
VAL-DISTILL-011, VAL-DISTILL-012, VAL-CORE-005 and VAL-CORE-010 FAIL;
ADR-029).

**Defect 1 (VAL-DISTILL-006).** `read.rs::group_view` set
`is_new = store.seen_fp_stable_before(..)` without the negation
`history::annotate_groups` applies, so `failures` reported the exact
inverse of the run summary; a first-ever run said `new: false`
everywhere; and `detail` had no `new` key at all.

**Fix 1.** One definition, `service::history::is_new_group` (the
negated store query), now backs the summary, `failures` and `detail`.
`detail` gained the flag (additive). While wiring it, `detail` was
keying the query on `fp_strict` (which carries line/params) instead of
`fp_stable`; the regression test caught it, so a repeat failure no
longer reads as new.

**Defect 2 (VAL-DISTILL-011).** `snippet_value` matched
`(stored, current)` with `_ => false`, swallowing the
`(Some, None)` case, so deleting the source file between `run` and
`detail` still reported `changed_since_run: false`.

**Fix 2.** A file that can no longer be read is a change: the
`(Some(_), None)` arm is `true`. Stored lines are still shown and
redaction is unchanged.

**Defect 3 (VAL-CORE-010/VAL-DISTILL-012).** Two frameless `SIGABRT`
crashes from different crates merged into one group rendered `":0"`
with `fingerprint_inputs.site_file: ""`. nextest's JUnit testcase for
a frameless abort carries `classname` but no `file`, so `resolve_site`
took the test branch with an empty file and both packages hashed
identically.

**Fix 3.** The test branch substitutes the diagnostic's package/crate
scope (test suite, else the test file's directory) when `file` is
empty, then the run scope, then the origin — before fingerprinting.
ADR-006's rule is unchanged; the code now implements it. Captured a
real fixture (`tests/fixtures/nextest/frameless-crash/`, nextest
0.9.152, 2-crate workspace, each `tests::boom` aborts) and replay it
through a fake `cargo` so the binary test needs no Rust build.

**Defect 4 (VAL-CORE-005).** `synthesize_contradictions` was called by
cargo/junit-family/jest/eslint/ruff/go/dotnet only, so pytest, vitest,
tsc and `wrap` exited 1 with `groups_total: 0` — a failure with nothing
to open.

**Fix 4.** The service runs it once after `Parser::parse` for every
parser (parsers stay pure). To avoid double-counting, the synthetic
group is skipped when the parse already produced a non-harness
failure diagnostic, which keeps the generic/wrap text heuristic owning
its own lines. `wrap -- sh -c 'kill -SEGV $$'` now yields the `crash`
group with the possible-OOM hint.

**Defect 5 (cluster_id).** `render.rs` and `read.rs` emitted
`fp_stable[..12]` as `cluster_id`, so sibling parameterized cases
(same cluster, different params) showed different ids while the store
had them in one cluster. Both surfaces now call
`fasttest_core::fingerprint::cluster_id(&group.cluster)`.

**Tests (all fail before the fix).** `cli_contract::defects::
new_flag_agrees_across_summary_failures_detail` (two-run pytest: run 1
all `new: true`, run 2 gamma true / alpha false, `detail` agrees;
before: inverted on `failures`, absent on `detail`),
`…::deleted_source_reports_changed_since_run` (before: `false`),
`…::frameless_crashes_stay_distinct_groups_per_package` (before: one
group, site `":0"`, empty `site_file`),
`…::contradiction_group_for_every_runner` (pytest/vitest/tsc/generic
plus the SEGV crash; before: `groups_total: 0`),
`…::parametrized_siblings_share_cluster_id_and_keep_distinct_refs`
(before: two different ids), and core
`distill_frames_snippet::frameless_crash_test_site_falls_back_to_
package_scope` plus `adapters_unit::every_runner_synthesizes_
contradiction_groups` / `…_not_duplicated_when_parse_found_failures`.
`schema_version` stays 1 (additive `detail` keys).

## E2E defect fix: export projects the output-cap detail (2026-12-10)

From the `fix-output-cap-fast-writer` handoff suggestion.

**Defect.** The JSONL export sink rendered `status.verdict=output_limit`
and `raw_bytes`, but not the `raw_limit` object that commit 1f2660d
persists in `meta.json`, so a capped run's sink line was not a lossless
projection of its stored record (VAL-ECO-001: "fields equal source
records").

**Choice (recorded as required by the feature).** Export is made
lossless: the additive optional object ships (`raw.limit`), not the
documented-omission branch. `schema_version` stays 1 because the field
is additive and optional.

**Fix.** `read::export_record` projects `meta.raw_limit` as
`raw{limit{reason, cap_bytes, overshoot_bytes, truncated, after_exit}}`,
built from the stored record field by field, so the sink matches the
run envelope's `data.raw.limit` (§2) and `meta.json` `raw_limit`
exactly. An uncapped run omits `raw` entirely, exactly as `meta.json`
omits `raw_limit`. Redaction still runs over the whole record (T3).
CONTRACTS §export documents the field; ADR-004 item 10's note is
unchanged in substance.

**Golden.** There is no separate export golden file; the P9 contract
test is the sink golden. It now also asserts `raw` is absent for an
uncapped run, and the new capped/uncapped case pins the exact object.

**Tests (fail before the fix).**
`cli_contract::output_limit::export_carries_raw_limit_for_capped_runs_
only` — a 200 MB burst at a 2 MiB cap exports `raw.limit` equal to
`meta.json` `raw_limit` key for key, while an under-cap run's record has
no `raw` key (before: `missing key raw`); plus the extended
`p9::export_jsonl_matches_run_and_redacts`. Verified live on the built
binary: capped (`head -c 200000000` at 2 MiB) export →
`raw.limit{reason: max_raw_bytes, cap_bytes: 2097152,
overshoot_bytes: 197902848, truncated: true, after_exit: true}` with
`schema_version: 1`, identical to `meta.json`; under-cap export has no
`raw` key and its `meta.json` has no `raw_limit`.

## E2E defect fix: output-cap evidence preservation and never-silent cuts (2026-12-10)

From scrutiny round 1 of `e2e-defect-fixes` (blocking finding 3 on
`fix-output-cap-fast-writer`).

**Defect.** Post-exit truncation kept only stream prefixes, budgeted
stdout first (zeroing a 31 KiB stderr diagnosis under a 3 MB stdout
flood), dropped SIGINT flush tails (colliding with VAL-EXEC-004), and
left `raw_limit: null` with no warning whenever a non-`MaxRawBytes`
reason (`Timeout`, `Cancelled`, `LowDisk`) ended an over-cap run.

**Fix (ADR-004 amendment).** `allocate_stream_budgets` reserves a 25%
stderr floor (`(cap / 4).max(1)` for `cap >= 2`, two-pass
water-filling). `truncate_stream_head_tail` keeps `keep / 2` head +
`keep - head` tail in-place in 64 KiB chunks (0600 and non-UTF-8
intact). Pre-truncation `overshoot_bytes` is recorded across all
truncated exit reasons; `service/mod.rs` persists `raw_limit` and
emits deduplicated `output_truncated` whenever
`limit_reason.is_some() || raw_truncated` (and `detached.rs`
reconstructs `output_truncated` from `meta.raw_limit.truncated`).

**Tests (fail before the fix).** 2 unit tests (`supervisor.rs`), 4
supervised tests (`supervised.rs`), and 3 CLI contract tests
(`output_limit.rs`) covering timeout, cancel, low-disk, fast burst,
SIGINT flush survival, and 31 KiB stderr + 3 MB stdout floor.

## E2E defect fix: store_recovered warning budget (2026-12-10)

From scrutiny round 1 of `e2e-defect-fixes` (blocking finding 4 on
`fix-store-recovered-warning-budget`).

**Defect.** `store_recovered.ids` serialized an unbounded id list
outside the `summary_max_bytes` check, breaching CONTRACTS §2 (4,699 B
at 4096 with 145 ids; 1,654 B at 1024 with 40 ids) and causing
`render_minimal` to drop `data.totals`, `duration_ms`, and `tree_hash`.

**Fix (ADR-028 item 3).** `warning_objects_bounded` caps inline `ids`
at `STORE_RECOVERED_MAX_IDS = 5` with exact `count` and `truncated`
(`ids.len() + truncated == count`), measured inside `render_json`'s
budget check (shrinking down to 0 if needed before `apply_budget`).
`render_minimal` retains `data.totals`, `duration_ms`, `tree_hash`,
`invocation`, `evidence`, and exact `truncated.tests`.

**Tests (fail before the fix).** 2 unit tests (`render.rs`) and
`cli_contract::recovery::store_recovered_warning_respects_summary_max_bytes_and_preserves_totals`
(145 ids @ 4096, 40 @ 1024, 145 @ 1024).

## E2E verification completion & VAL-MCP-019 two-client conformance (2026-12-10)

All 44 mission features are complete and `scrutiny-validator-e2e-defect-fixes`
passed round 2 at `4c1b268` (`scripts/verify.sh`: 389 passed across 22 test
binaries).

**VAL-MCP-019 fix (`fd39a50`).** Expanded `tests/contract/mcp_raw_client.py`
to cover the full 11-step MCP conformance matrix (unsupported version,
`initialize`, `tools/list`, `plan_tests`, passing/failing `run_tests` +
`get_failures`/`get_failure_detail`/`read_raw`, `detach` + `run_limit` +
long-poll `get_run_status`, `cancel_run`, `command_not_allowed`,
`config_untrusted`, unknown method), added an independent Node.js client
(`tests/contract/mcp_node_client.mjs`), and live-captured byte-identical
normalized goldens (`tests/contract/mcp-conformance-raw.json` and
`tests/contract/mcp-conformance-node.json`, 35/35 checks each).

**End-to-end validation contract (`validation-state.json`, 160 assertions):**
- `e2e-verify-core-engine`: 48 / 48 `passed` (`4c1b268`)
- `e2e-verify-cli-adapters`: 50 / 50 `passed` (`4c1b268`)
- `e2e-verify-mcp-selection-history`: 44 / 44 `passed` (`fd39a50`)
- `e2e-verify-ecosystem-crossflows`: 17 `passed` / 0 `failed` / 1 `blocked` (`4c1b268`)
- **Total:** **159 passed / 0 failed / 1 blocked** (`VAL-COVISO-005` macOS
  runtime half on Linux host, pending user disposition). Zero false greens.

## Open defaults in use (OPEN.md)

- U1 exit 7 kept, `--allow-unverified` for `run`/`rerun` only.
- U2 flaky-fail default (`PassedWithFlaky` exits 1 unless `--flaky pass`;
  never `verified`, R4-G4).
- U3 config optional and committed (`fasttest.toml`).
- U4 cgroup isolation opt-in, Linux (P8) — shipped per ADR-025.
- U5 orphan sweep automatic after abnormal ends only.
- U6 release binaries (P9 packaging).

## Triage record

R4 (`docs/research/reviews/r4-neon.md`) was triaged in one pass before
P1 goldens; dispositions (Fixed / Fixed-as-deliverable / Deferred /
Rejected) are in `docs/research/REVIEW_SUMMARY.md` §5. Deferred R4 rows
are owned by their named phase (G1→P5, G13→P1, G17/G18/G19→P0 task 5,
F2/F3/F5→next edit of their document) and must be ticked off there.


## Evidence-preserving feedback (ADR-042, B5) — 2026-12-26

**Phase report:** shipped — evidence-preserving compression, `needs_raw` and
`evidence` provenance, per-field evidence persistence, regression/evidence
ranking, honest raw paging and detail budgets, redact-before-truncate, extended
collision-free group refs, and fail-closed selection/cache (opaque includes,
graph/config failures, recursive dependency-tree fingerprints).
Measured: `evidence_tests` plus adapter/select/read regressions; no token or
latency number is claimed here (see `docs/verification/bench.md`).
Verify: `scripts/verify.sh` green; `blood test --release` 289/289.
Known gaps: none open from the R4 audit triage; deferred R4 rows remain owned
by their named phases.
