# Round 4 Final Design Audit — Reviewer A (`r4-agy-neon`)

**Reviewer:** Reviewer A (Gemini 4 Neon, High)  
**Date:** 2026-12-09  
**Scope audited:** `PLAN.md`, `AGENTS.md`, `docs/decisions/ADR.md`, `docs/decisions/OPEN.md`, `docs/architecture/ARCHITECTURE.md`, `docs/architecture/CONTRACTS.md`, `docs/engineering/{AGENT_WORKFLOW,PERFORMANCE,SECURITY,STANDARDS,TESTING}.md`, `docs/roadmap/ROADMAP.md`, `docs/verification/{BENCHMARKS,RELEASE_GATES,VERIFICATION,bench}.md`, `docs/research/{REVIEW_SUMMARY,RESEARCH,BENCH_ASSUMPTIONS}.md`, `scripts/verify.sh` (cross-checked against `docs/research/reviews/{r2-agy-neon,r2-neon}.md`).  
**Hygiene:** `openkodo.txt` and `.env` were not read. `trim-2/` was not touched. Only `docs/research/reviews/r4-agy-neon.md` was written.

---

## Executive Verdict: **NOT READY FOR P0** (short, surgical pre-P0 fix pass required)

The core architecture (`ADR-001`–`ADR-022`) is coherent and resolved the vast majority of R2 findings. However, **6 Blocker findings** directly affect P0 tasks (`verify.sh`, `fasttest-exec` supervisor lifecycle, `RunStatus::derive`, `fasttest-store` migration 0001, and the MCP trust boundary) and must be fixed in the design docs and `scripts/verify.sh` before P0 code is written. All 6 are small documentation/script edits that can land in a single pre-P0 commit.

### Shortest Must-Fix List to Unblock P0
1. **Fix `scripts/verify.sh` boundary gate & clippy test config (`F-B1`):** Change `src/cli src/mcp` to `crates/fasttest/src/cli crates/fasttest/src/mcp` (and remove `2>/dev/null` masking), add the `fasttest-core` purity check (`std::fs|std::env|std::process|std::net`), update `STANDARDS.md` (`crates/fasttest-core`, `clippy.toml` `allow-unwrap-in-tests = true` / `allow-expect-in-tests = true` so `igl clippy --all-targets -- -D warnings` does not fail on unit tests), and add `rustix` `event` feature to `STANDARDS.md` §2.4.
2. **Fix detached supervisor `PDEATHSIG` contradiction & cross-process cancel (`F-B2`):** Do **not** set `PR_SET_PDEATHSIG(SIGTERM)` on detached `fasttest __supervise` (otherwise `fasttest mcp` shutdown or worker-thread exit kills detached runs, violating `CONTRACTS.md:166`), and specify cross-process cancellation (`SIGTERM` via `pidfd_open` + `supervisor_start_ticks` check) for `fasttest cancel` / MCP `cancel_run`.
3. **Resolve `RunStatus::derive` truth-table contradictions (`F-B3`):** Reconcile `PassedWithFlaky` + `--flaky pass` vs V1/exit 0 (`ADR-007` vs `ADR-008`), forbid `--allow-unverified` + `--allow-empty` from producing exit 0 (`ADR-021`), and define `verify` behavior for `--flaky pass`, `--allow-empty`, and `-- <runner args>` filters.
4. **Fix `CONTRACTS.md` §6 migration `0001` DDL before P0 writes it (`F-B4`):** Add `supervisor_start_ticks INTEGER` and `evidence TEXT` to `runs`, define or remove the ambiguous `runs.kind` column, and specify `raw_merged` (or stream layout) for `cargo test`.
5. **Close the untrusted-repo `[runner.*].args` & in-repo trust-store bypass (`F-B5`):** Gate `[runner.<fw>].args` in repo `fasttest.toml` behind `fasttest trust` (or MCP flag allowlist), mandate that the trust store always lives in user-global XDG state (never inside an opt-in/sandbox `<root>/.fasttest/`), and explicitly exclude `generic` from MCP `runner` enum.
6. **Fix P0 Task 1 & Task 6 in `ROADMAP.md` (`F-B6`):** Remove deleted `setrlimit` from P0 Task 1's rustix probe (and add the actually required `pidfd_send_signal`, `poll`, `eventfd`, `statvfs`), remove `rlimits` from `ARCHITECTURE.md:33`, and update P0 Task 6 and `ADR-011` (`ADR.md:239`) from `.fasttest` / `.fasttest/gc.lock` to `<state_dir>`.

---

## 1. Contradictions Between Documents

### F-B1 (`Blocker`) — `scripts/verify.sh` boundary gate scans non-existent paths and silently passes; `STANDARDS.md` disagrees on crate paths and test lints
- **Quote A (`AGENTS.md:34-38`):**
  > `crates/` → `fasttest-core/`, `fasttest-exec/`, `fasttest-store/`, `fasttest/               src/{service,select,config,cli,mcp}/`
- **Quote B (`scripts/verify.sh:15`):**
  > `if rg -n 'use crate::(exec|store|select)|fasttest_(exec|store)::' src/cli src/mcp 2>/dev/null; then`
- **Quote C (`docs/engineering/STANDARDS.md:22-23`):**
  > `- [script] cli and mcp call only service. verify.sh fails on any use crate::(exec|store|select) match under src/cli or src/mcp.`
  > `- [type] fasttest-core does no I/O. ... (proposed [script]) An rg check for std::fs|std::process|std::net in crates/core.`
- **Quote D (`docs/engineering/STANDARDS.md:35-36,41` vs `scripts/verify.sh:19`):**
  > `unwrap_used = "deny"` / `expect_used = "warn"` / `- unwrap is allowed in tests.`
  > `echo "== clippy"; igl clippy --all-targets -- -D warnings`
- **Impact:** Under the 4-crate workspace layout, `src/cli` and `src/mcp` do not exist; `rg` exits 2, `2>/dev/null` hides the error, and `if rg ...` takes the false branch — so the boundary gate never runs. Meanwhile `crates/core` does not match `crates/fasttest-core`, `std::env` is omitted from the purity check (violating `ADR-001` line 29), and `igl clippy --all-targets -- -D warnings` will fail on test `.unwrap()`/`.expect()` unless `clippy.toml` sets `allow-unwrap-in-tests = true` and `allow-expect-in-tests = true`.
- **Concrete fix:** Update `scripts/verify.sh:15` to require `crates/fasttest/src/cli` and `crates/fasttest/src/mcp` to exist (fail if missing, no `2>/dev/null`), check qualified `crate::(exec|store|select|config)::` as well as `use`, add the `rg` purity gate on `crates/fasttest-core/src` for `std::(fs|env|process|net)`, add `crates/fasttest-core/clippy.toml` with explicit `disallowed-methods`, and add workspace `clippy.toml` with `allow-unwrap-in-tests = true` / `allow-expect-in-tests = true`. Update `STANDARDS.md:22-23` to match.

### F-B2 (`Blocker`) — `PR_SET_PDEATHSIG(SIGTERM)` on `fasttest __supervise` kills detached MCP runs
- **Quote A (`docs/decisions/ADR.md:75-76`):**
  > `- **MCP and detached runs.** fasttest re-execs fasttest __supervise <run_dir>. The supervisor:`
  > `  - sets the parent-death signal to SIGTERM on itself and re-checks getppid() to close the race`
- **Quote B (`docs/architecture/CONTRACTS.md:166`):**
  > `- **Soft deadline.** Default 50 s, configurable; returns the running envelope. The supervisor continues. A fasttest mcp shutdown does **not** kill detached runs.`
- **Impact:** On Linux, `PR_SET_PDEATHSIG` delivers `SIGTERM` when the spawning **thread** (not merely process!) terminates, and certainly when `fasttest mcp` exits. Setting `PDEATHSIG(SIGTERM)` on `__supervise` guarantees that detached runs die when `fasttest mcp` shuts down (or when an MCP worker thread exits), breaking `CONTRACTS.md:166` and P2 acceptance. Furthermore, `ARCHITECTURE.md:97` specifies only an in-process `cancel eventfd`, leaving no cross-process cancellation path for `fasttest cancel <run>` or MCP `cancel_run`.
- **Concrete fix:** Remove `PDEATHSIG` from detached `fasttest __supervise` (put `__supervise` in its own session/process group so MCP shutdown never kills it; keep `PDEATHSIG` only for non-detached child supervision if ever re-execed from a dedicated thread). Specify cross-process cancellation: `fasttest cancel` / `cancel_run` reads `(supervisor_pid, supervisor_start_ticks)` from SQLite, opens `pidfd_open(supervisor_pid)`, verifies `/proc/<pid>/stat` starttime matches, and sends `SIGTERM` via `pidfd_send_signal` (which wakes `__supervise`'s signal self-pipe to run the normal escalation sequence).

### F-B3 (`Blocker`) — `RunStatus::derive` contradictions: `PassedWithFlaky` + `--flaky pass`, `--allow-empty` + `--allow-unverified`, and `verify` runtime flags
- **Quote A (`docs/decisions/ADR.md:151-153,166`):**
  > `- **Invariant V1.** verified = true iff **all** of these hold:` / `- scope == full` / `- verdict == passed`
  > `| 0 | verified pass (V1) |`
- **Quote B (`docs/decisions/ADR.md:180`):**
  > `- PassedWithFlaky (runner retries hid a failure) gives **exit 1 by default**. --flaky pass makes it exit 0 (B A12).`
- **Quote C (`docs/decisions/ADR.md:352` vs `docs/architecture/CONTRACTS.md:17,20,59`):**
  > `ADR.md:352`: `- **--allow-empty.** Makes NoTests an acceptable pass for test invocations, with exit 7, never 0.`
  > `CONTRACTS.md:17,20`: `fasttest verify ... [RUNTIME] ...` where `RUNTIME` contains `[--flaky fail|pass]` and `[--allow-empty]`.
  > `CONTRACTS.md:59`: `- **--allow-unverified** turns 7 into 0 for run and rerun only.`
- **Impact:** `RunStatus::derive` (P0 Task 4) cannot satisfy both ADR-007 and ADR-008: if `PassedWithFlaky` + `--flaky pass` exits `0` with `verified: false`, it violates exit `0` == V1; if it sets `verified: true`, it violates `verdict == passed`. Similarly, `fasttest run --allow-empty --allow-unverified` turns exit `7` into `0`, violating `ADR.md:352` ("never 0"), and `verify` syntactically accepts `--allow-empty`, `--flaky pass`, and `-- <runner args>` (e.g. `-k foo`) without defining whether those fail usage (exit 2) or exit 7.
- **Concrete fix:**
  1. Lock `PassedWithFlaky` + `--flaky pass` to exit `7` (`verified: false`, never `0` — or explicitly amend ADR-007 V1 if flaky retries are allowed to satisfy V1; do not leave exit `0` with `verified: false`).
  2. Document that `--allow-empty` never upgrades to exit `0` even with `--allow-unverified` (and exclude `--allow-empty` from `verify`, or document it exits 7).
  3. Define `fasttest verify -- <runner args>`: if runner args contain filter flags, either reject with exit `2` (`usage`) or downgrade `scope` to `filtered` (exiting 7, never 0), and align with MCP `run_tests.verify` (`CONTRACTS.md:160`).

### F-B6 (`Blocker`) — P0 Task 1 still probes deleted `setrlimit` (missing actual syscalls/features), and P0 Task 6 / `ADR-011` still hardcode `.fasttest`
- **Quote A (`docs/decisions/ADR.md:69`):**
  > `- RLIMIT_FSIZE is **not used** (A2 L-B2): it caps every file the child tree writes, not only the logs. See ADR-004 item 10.`
- **Quote B (`docs/roadmap/ROADMAP.md:40` & `docs/architecture/ARCHITECTURE.md:33`):**
  > `ROADMAP.md:40`: `1. **rustix probe crate (ADR-003 gate).** Compile and run kill_process_group, pidfd_open, set_child_subreaper, the parent-death signal and setrlimit on the pinned version. The ADR-003 fallback is triggered if any of them fails.`
  > `ARCHITECTURE.md:33`: `| fasttest-exec | spawn, supervisor, signals, pidfd, subreaper, rlimits, raw files, tail reader | OS | core, rustix, signal-hook |`
- **Quote C (`docs/engineering/STANDARDS.md:68`):**
  > `- rustix (process, fs, pipe), signal-hook`
- **Quote D (`docs/decisions/ADR.md:220` vs `docs/decisions/ADR.md:239` & `docs/roadmap/ROADMAP.md:45`):**
  > `ADR.md:220`: `- **State dir (A2 L-H6; supersedes the in-repo default).** Default ${XDG_STATE_HOME:-~/.local/state}/fasttest/workspaces/<sha256(realpath root)[..16]>/.`
  > `ADR.md:239`: `- Takes std::fs::File::lock on .fasttest/gc.lock (exclusive).`
  > `ROADMAP.md:45`: `6. .fasttest creation rules.`
- **Impact:** P0 Task 1 (the very first task!) would probe an unused syscall (`setrlimit`) and potentially trigger the `unsafe` fallback unnecessarily, while failing to probe `pidfd_send_signal`, `poll`, `eventfd`, and `statvfs` — and `STANDARDS.md:68` omits the `rustix` `event` feature required by `ARCHITECTURE.md:97`. Meanwhile, P0 Task 6 and `ADR-011` still point to `.fasttest/` instead of `<state_dir>`.
- **Concrete fix:** Replace `setrlimit` in `ROADMAP.md:40` with `pidfd_send_signal`, `eventfd`, `poll`, and `statvfs`; remove `rlimits` from `ARCHITECTURE.md:33`; add `event` to `rustix` features in `STANDARDS.md:68`; change `.fasttest/gc.lock` (`ADR.md:239`) to `<state_dir>/gc.lock` and `ROADMAP.md:45` to `<state_dir> creation rules (XDG default, workspace.json, opt-in .fasttest/, sandbox fallback)`.

### F-H1 (`High`) — `ADR-005` contradicts `ADR-021` on nextest `--profile fasttest`
- **Quote A (`docs/decisions/ADR.md:106`):**
  > `- nextest: --tool-config-file fasttest:<file> with [store] dir and a fasttest profile (O E4)`
- **Quote B (`docs/decisions/ADR.md:345`):**
  > `fasttest never forces --profile: the generated tool-config adds junit to the active profile (A2 L-H3).`
- **Concrete fix:** Update `ADR.md:106` to match `ADR.md:345` (`[store] dir` and `[profile.<active>.junit]` on the active profile, never forcing `--profile fasttest`).

### F-H2 (`High`) — `ADR-005` drops to Tier 3 on outside-root user artifact, contradicting `CONTRACTS.md` `output_flag_conflict` (exit 2)
- **Quote A (`docs/decisions/ADR.md:110`):**
  > `It reads the user's artifact if that resolves inside the root. Otherwise it drops to tier 3.`
- **Quote B (`docs/architecture/CONTRACTS.md:79`):**
  > `| usage, config_invalid, root_not_found, runner_not_detected, runner_ambiguous, output_flag_conflict, ... | 2 |`
- **Concrete fix:** Pick one rule and state it in both files: e.g., outside-root artifact path on CLI fails with `output_flag_conflict` (exit 2, matching threat `T2` in `SECURITY.md:19`), while an unreadable/non-structured inside-root artifact drops to Tier 3 with a warning (or remove `output_flag_conflict` if Tier-3 fallback is always used).

### F-H3 (`High`) — `ADR-009` bans `.git/` writes and git refs, but `ROADMAP.md` P3 and `TESTING.md` still mandate git baseline refs
- **Quote A (`docs/decisions/ADR.md:188,192`):**
  > `fasttest never runs git add, git write-tree, or anything that applies repo filters, and never writes inside .git/`
  > `The baseline is the manifest of the last verified run for the scope_key; the change set is a manifest diff, so it works in read-only repos and needs no git refs.`
- **Quote B (`docs/roadmap/ROADMAP.md:108,118` & `docs/engineering/TESTING.md:11`):**
  > `ROADMAP.md:108`: `- tree hash and baseline refs`
  > `ROADMAP.md:118`: `- The baseline survives git gc --prune=now.`
  > `TESTING.md:11`: `baseline ref survives git gc, worktree index path`
- **Concrete fix:** Replace "baseline refs" / "`git gc`" / "worktree index path" in `ROADMAP.md:108,118` and `TESTING.md:11` with stored SQLite manifests, read-only repo baseline test, and `.gitattributes` clean-filter safety test (`T1c`).

### F-H4 (`High`) — `CONTRACTS.md` JSON envelope omits `status.phase`, disagrees with itself and `ADR-012` on `next[]`, and omits raw paths mandated by `ADR-015` / `STANDARDS.md`
- **Quote A (`docs/architecture/ARCHITECTURE.md:229` & `docs/architecture/CONTRACTS.md:123` vs `CONTRACTS.md:66,93`):**
  > `ARCHITECTURE.md:229`: `- status{phase, verdict, scope, verified, exit_code} (verdict only when phase = done)`
  > `CONTRACTS.md:66`: `"status": { "verdict": "failed", "scope": {"kind":"affected","reasons":["…"]}, "verified": false, "exit_code": 1 },` (`phase` missing; also missing at line 93)
- **Quote B (`docs/architecture/CONTRACTS.md:67` vs `CONTRACTS.md:114` vs `ADR.md:268-269`):**
  > `CONTRACTS.md:67`: `..., "next": ["…"] }` (strings)
  > `CONTRACTS.md:114`: `"next": [{"command":"detail","args":{"ref":"01JF8Z:a81f3c2e9b04"}}, {"command":"verify","args":{}}]` (objects)
  > `ADR.md:268-269`: `` `next[]` holds structured hints `{tool|command, args}`, rendered per surface. `` / `` `structuredContent` is byte-identical to the CLI `--json` output. ``
- **Quote C (`docs/decisions/ADR.md:285` & `docs/engineering/STANDARDS.md:77` vs `CONTRACTS.md:112`):**
  > `ADR.md:285`: `- raw paths, truncated, next`
  > `STANDARDS.md:77`: `- Raw output is written before parsing, and every summary lists the raw paths.`
  > `CONTRACTS.md:112`: `"raw": { "stdout_bytes": 183211, "stderr_bytes": 912, "retained": true }` (no paths!)
- **Impact:** If `next[]` renders `command` on CLI and `tool` on MCP, `structuredContent` cannot be byte-identical to CLI `--json`. And `tests/contract/` goldens cannot satisfy both `CONTRACTS.md:66-67,112` and `ADR-015`/`ARCHITECTURE.md`.
- **Concrete fix:** Add `"phase": "done"` to `CONTRACTS.md:66,93`; standardize `next[]` to one surface-neutral key (e.g. `{"action": "detail", "args": {...}}`) in `CONTRACTS.md:67,114` and `ADR.md:268` so CLI `--json` and MCP `structuredContent` stay byte-identical (human text rendering formats it per surface); either add `stdout_path`/`stderr_path` (or `dir`) to `raw` in `CONTRACTS.md:112`, or amend `ADR-015`/`STANDARDS.md:77` to say summaries carry `run_id` + `raw` byte counts/retention status.

### F-H5 (`High`) — Roadmap phase contradictions (`go`/`jest` P2 vs P4 vs P3 dependency; `clippy` P1 vs P4; MCP tool count 8 vs 9; `--strategy failed-first` P3 vs P6)
- **Quote A (`docs/architecture/ARCHITECTURE.md:137-138` vs `docs/roadmap/ROADMAP.md:106,111-112,126`):**
  > `ARCHITECTURE.md:137-138`: `| go test | ... | P2 |` and `| jest | ... | P2 |`
  > `ROADMAP.md:106,111-112` (P3): `Dependencies: P1. P2 is optional.` ... `- the cargo and go graph tiers` / `- vitest and jest native tiers`
  > `ROADMAP.md:126` (P4): `Scope: go, jest, eslint, ruff, clippy, Maven, Gradle, dotnet TRX, playwright.`
- **Quote B (`docs/architecture/ARCHITECTURE.md:129` vs `139`):** `clippy` is assigned to **both** P1 (line 129) and P4 (line 139).
- **Quote C (`PLAN.md:57` vs `docs/roadmap/ROADMAP.md:89`):** `PLAN.md:57` says `9 tools (incl. cancel_run)`; `ROADMAP.md:89` says `the 8 tools`.
- **Quote D (`docs/decisions/ADR.md:217` vs `docs/roadmap/ROADMAP.md:114,139`):** `ADR-009` places `--strategy failed-first` in **P6**; `ROADMAP.md:114` puts it in **P3** (and P6 line 139 adds risk-ordered `failed-first`).
- **Concrete fix:** Move `go` and `jest` selection tiers to P4 (or move `go`/`jest` adapters to P3) so P3 has no forward dependency on P4; align `ARCHITECTURE.md:137-139` phases with `ROADMAP.md`; clarify `clippy` is P1 (via cargo `--message-format=json`) and remove duplicate from P4; fix `ROADMAP.md:89` to `9 tools` (and add `fasttest trust`, `max_active_runs`, `config_untrusted` to P2 tasks); pick one phase for `--strategy failed-first` (basic in P3, risk-ordered in P6, and state that in `ADR-009`).

### F-M1 (`Medium`) — `CONTRACTS.md` §1 omits `--allow-unverified` on `rerun`, and §1 exit-code rule contradicts itself on `status`
- **Quote A (`docs/decisions/ADR.md:182` & `docs/architecture/CONTRACTS.md:59` vs `CONTRACTS.md:29`):**
  > `CONTRACTS.md:59`: `--allow-unverified turns 7 into 0 for run and rerun only.`
  > `CONTRACTS.md:29`: `fasttest rerun   [<run>|last] [--json]` (missing `--allow-unverified` and `[RUNTIME]`)
- **Quote B (`docs/architecture/CONTRACTS.md:57` vs `58`):**
  > `CONTRACTS.md:57`: `- **Read-only commands** (failures, detail, raw, history, status, plan) exit with one of 0, 2, 3 or 6`
  > `CONTRACTS.md:58`: `- **status** exits 0 when the tree is verified and 7 otherwise.`
- **Concrete fix:** Add `[RUNTIME] [--allow-unverified]` to `fasttest rerun` (`CONTRACTS.md:29`); remove `status` from the `0, 2, 3 or 6` list at line 57 (or write "0, 2, 3, 6, plus 7 for `status`").

### F-M2 (`Medium`) — `ARCHITECTURE.md` envelope rule contradicts `CONTRACTS.md` error envelope
- **Quote A (`docs/architecture/ARCHITECTURE.md:226-230`):**
  > `Every response carries: schema_version, run_id, status{phase, verdict, scope, verified, exit_code}, next[]`
- **Quote B (`docs/architecture/CONTRACTS.md:73`):**
  > `{ "schema_version": 1, "command": "detail", "error": { "code": "group_not_found", "message": "…", "hint": "fasttest failures last" } }`
- **Concrete fix:** Amend `ARCHITECTURE.md:226` to "Every **success** response carries..." and explicitly specify the error envelope fields (including optional `run_id` for `run_limit` per `ADR.md:258`).

### F-L1 (`Low`) — Stale `AGENTS.md` rule-number citations and `BENCHMARKS.md` vs `bench.md` pointer
- **Quotes:**
  - `CONTRACTS.md:5` cites `AGENTS.md rule 5` → actual rule is **rule 6** (`AGENTS.md:23`).
  - `TESTING.md:27` cites `AGENTS.md rule 6` → actual rule is **rule 7** (`AGENTS.md:24`).
  - `BENCHMARKS.md:3` cites `AGENTS.md rule 10` → actual rule is **rule 12** (`AGENTS.md:29`).
  - `RESEARCH.md:39` says `until docs/verification/BENCHMARKS.md has measurements` → measurements go in `docs/verification/bench.md` (`BENCHMARKS.md:3`, `AGENTS.md:29`).
- **Concrete fix:** Update the four references.

---

## 2. R2 Findings Claimed Resolved in `REVIEW_SUMMARY.md` That Are Not Actually Resolved

| R2 ID | Claim in `REVIEW_SUMMARY.md` | Actual state in docs | Severity & Concrete Fix |
|---|---|---|---|
| **A2 `L-B3`** | §4 line 91: "ADR-012 allowlist, trust gate, annotations; SECURITY T1/T1b" | **Bypassed in two ways (F-B5):** (1) `CONTRACTS.md:206-207` allows `[runner.pytest] args = []` in repo-committed `fasttest.toml`, while `ADR.md:265` and `CONTRACTS.md:211` gate only `[suites.*]` behind `fasttest trust` — an untrusted repo can inject `-p evil` / `-exec` / `--config` via `[runner.<fw>].args` on `run_tests { runner: ... }`; (2) `ADR.md:265` stores the trust hash in "the user's state dir", which under opt-in or sandbox fallback (`ADR.md:222,225`) is `<root>/.fasttest/` — allowing a repo to pre-commit a fake trust record! Also `CONTRACTS.md:148` never excludes `generic` from MCP `runner?: enum`. | **Blocker.** Gate `[runner.*].args` behind `fasttest trust` (or enforce the MCP allowlist on them); store trust records exclusively in user-global XDG state/config (`~/.local/state/fasttest/trusted.json`), never in `<root>/.fasttest/`; explicitly exclude `generic` from MCP `runner` enum. |
| **A2 `L-B2`** | §4 line 90: "ADR-003/004 item 10; CONTRACTS `max_raw_bytes = 64MiB`" | `ROADMAP.md:40` still probes `setrlimit` in P0 Task 1 (triggering `unsafe` fallback on failure) and `ARCHITECTURE.md:33` still assigns `rlimits` to `fasttest-exec`. | **Blocker (F-B6).** Remove `setrlimit`/`rlimits` from `ROADMAP.md:40` and `ARCHITECTURE.md:33`. |
| **A2 `L-B5`** | §4 line 93: "`RunPhase`, totals, `diagnostics_total`, `--summary-max-bytes`/`--max-raw-bytes`, `verify -- args`" | (1) `CONTRACTS.md:66,93` still omit `"phase": "done"`; (2) `CONTRACTS.md:148` MCP `run_tests` still uses `max_bytes` (and `PERFORMANCE.md:13` still says `max_bytes`) instead of `summary_max_bytes`; (3) `CONTRACTS.md:111` `"truncated": {"groups": 0, "tests": 47}` breaks the `sum(shown) + truncated == totals` conservation invariant (`ADR-015` line 293) because `truncated.groups` counts omitted groups (not their occurrence sum) while `truncated.tests` counts hidden test names inside a *shown* group; (4) `CONTRACTS.md:101-110` example has `groups_shown: 2` with only 1 group (count 49) vs `totals.failed: 50`. | **High.** Add `"phase": "done"` to `CONTRACTS.md:66,93`; rename MCP `max_bytes` → `summary_max_bytes`; add `truncated.occurrences` (occurrences in omitted groups) distinct from per-group `tests` truncation; fix the `CONTRACTS.md:97-111` example math so golden tests can actually pass it. |
| **B2 `L-H5`** | §2 line 17: "All absorbed earlier" | `CONTRACTS.md:226` has `supervisor_pid INTEGER` with **no `supervisor_start_ticks`** (`ADR.md:232` only checks if pid is dead). On PID reuse after a crash, a dead `running` row looks alive forever and permanently trips `max_active_runs = 1` (`run_limit`)! | **Blocker (F-B4).** Add `supervisor_start_ticks INTEGER` to `runs` in `CONTRACTS.md:226` and require matching starttime in `abandoned` recovery and `cancel`. |
| **B2 `L-H7`** | §2 line 17: "All absorbed earlier" | `ARCHITECTURE.md:206` still says *"Rename the DB to `state.db.corrupt-<ts>`"* with zero advisory lock, zero header re-check under lock, and zero atomic rename (`RENAME_NOREPLACE`), leaving the concurrent-recovery DB-clobber race wide open. | **High.** Specify taking `File::lock` on `<state_dir>/recovery.lock`, re-checking DB validity under the lock, and atomic rename before creating a fresh DB (`ARCHITECTURE.md:206`, `ADR-010`). |
| **B2 `L-M3`** | §2 line 17: "All absorbed earlier" | `ARCHITECTURE.md:226-230` still claims every response carries `run_id`, `status`, `next`, contradicting `CONTRACTS.md:73` error envelope. | **Medium (F-M2).** Clarify success vs error envelopes in `ARCHITECTURE.md:226` and `CONTRACTS.md:71-74`. |
| **B2 `L-M9`** | §2 line 17: "All absorbed earlier" | Neither `ARCHITECTURE.md`, `CONTRACTS.md`, nor `TESTING.md` specifies `IdGen`/`Clock` injection (or normalization) for the byte-identical CLI/MCP parity test. | **Medium.** Add injectable `IdGen` and `Clock` to `[bin] service` in `ARCHITECTURE.md` / `TESTING.md` so the parity test is implementable. |
| **B2 `A-M6` / `C13`** | §2 line 17: "All absorbed earlier" | No fallback is defined when SQLite is locked/unavailable at run start (`ARCHITECTURE.md:94` requires inserting `running` row before spawn; `CONTRACTS.md:80` exits 3 on `store_unavailable`; no `store_locked` / `history_not_saved` warning exists). | **Medium.** Specify generating `RunId` in memory first and degrading to an in-memory/file-backed summary with warning `history_not_saved` (or explicitly state that locked store aborts before spawn with exit 3). |
| **B2 `A-M5`** | §2 line 17: "All absorbed earlier" | `ADR-011` (`ADR.md:237,243`) pins baselines for raw GC, but `results older than the newest 1000 runs fold into test_stats` does not explicitly exempt pinned baseline runs' `results` and `manifests` from folding/pruning. | **Medium.** Explicitly exempt pinned runs from `results` folding and `manifests` pruning in `ADR-011`. |
| **B2 `L-M11`** | §2 line 17: "All absorbed earlier" | `ADR-010` (`ADR.md:226`) refuses symlinked state dirs, but `CONTRACTS.md` / `SECURITY.md` never specify validating `<run>` / `run_id` syntax (Crockford Base32 ULID prefix or `last`) or refusing symlinked run dirs / artifacts. | **Medium.** Require strict `RunId` prefix parsing at CLI/MCP boundary (rejecting `/` or `..` with `usage`) and symlink refusal on run dirs and artifacts in `SECURITY.md` T12 / `CONTRACTS.md` §5. |
| **A2 `L-H3`** | §4 line 96: "ADR-021 pytest xunit1/SIGINT/faulthandler, nextest exit policy and profile..." | (1) `ADR.md:106` still contradicts `ADR.md:345` on nextest `--profile fasttest` (`F-H1`); (2) `ADR.md:341` injects `-rfE` (failed/error only), so **passing** pytest tests get JUnit `classname` while **failing** tests get `-rfE` nodeids — splitting `TestId` across pass/fail runs and breaking flaky/regression history! | **High.** Fix `ADR.md:106`, and inject `-rA` (all outcomes, matching `ARCHITECTURE.md:133`) or canonicalize all pytest tests from xunit1 `file` + suffix so passing and failing tests share one `TestId`. |
| **A2 `L-H6`** | §4 line 99: "ADR-010; ARCH §7; OPEN" | `ADR.md:239` still hardcodes `.fasttest/gc.lock` and `ROADMAP.md:45` still says `.fasttest creation rules`. | **Blocker (F-B6).** Update both to `<state_dir>`. |
| **A2 `L-H8`** | §4 line 101: "ADR-012 ... structured `next[]`" | `ADR.md:268` (`{tool|command, args}`, rendered per surface) contradicts `ADR.md:269` / `CONTRACTS.md:141` (byte-identical `structuredContent`). | **High (F-H4).** Use one surface-neutral key in JSON. |
| **A2 `L-H9`** | §4 line 102: "ADR-001 purity + `disallowed-methods`" | `STANDARDS.md` §2.1 omits `clippy.toml` `disallowed-methods` completely, `STANDARDS.md:23` points to non-existent `crates/core` and omits `std::env`, and `verify.sh` has no purity check. | **Blocker (F-B1).** Add per-crate `crates/fasttest-core/clippy.toml` (explicit paths, no wildcards) and `verify.sh` `rg` gate on `crates/fasttest-core/src`. |
| **A2 `L-M1`** | §4 line 103: "ADR-003 self-pipe; ARCH §3 step 4" | `STANDARDS.md:68` lists `rustix (process, fs, pipe)` — missing the `event` feature required for `poll` and `eventfd`. | **Blocker (F-B6).** Add `event` to `STANDARDS.md:68`. |
| **A2 `L-M6`** | §4 line 108: "ADR-008 `--allow-unverified`" | Missing from `CONTRACTS.md:29` (`rerun`) and conflicts with `ADR.md:352` (`--allow-empty` "never 0"). | **Medium (F-M1) / Blocker (F-B3).** Add flag to `rerun` and lock `--allow-empty` precedence. |

---

## 3. Remaining Blockers to Starting P0 Implementation

All P0-specific blockers are consolidated below:

1. **`F-B1` (`Blocker`) — Broken `scripts/verify.sh` gate & clippy test conflict:** `verify.sh:15` silently skips boundary checking (`src/cli src/mcp` do not exist under `crates/fasttest/src/`), lacks the `fasttest-core` purity check, and `igl clippy --all-targets -- -D warnings` will reject `.unwrap()`/`.expect()` in unit tests under `STANDARDS.md:35-36,41` without `clippy.toml` test exemptions.
2. **`F-B2` (`Blocker`) — `fasttest-exec` detached supervisor lifecycle bug:** `ADR-004` (`ADR.md:75-76`) sets `PR_SET_PDEATHSIG(SIGTERM)` on `fasttest __supervise`, which kills detached runs on `fasttest mcp` exit (or worker-thread exit), directly contradicting `CONTRACTS.md:166`. Cross-process cancellation for `fasttest cancel` / `cancel_run` is also undefined (`eventfd` is in-process only).
3. **`F-B3` (`Blocker`) — `RunStatus::derive` truth-table contradictions:** `PassedWithFlaky` + `--flaky pass` → exit `0` (`ADR.md:180`) contradicts V1 (`ADR.md:153,166`); `--allow-empty --allow-unverified` contradicts `ADR.md:352` ("never 0"); `verify` accepting `--flaky pass`, `--allow-empty`, and `-- <runner args>` lacks defined semantics. Also `ExitAgreement::Unknown` (exit 0 + parsed pass) has no defined row (exit 5 vs 7) in `derive`.
4. **`F-B4` (`Blocker`) — Migration `0001` DDL defects (`CONTRACTS.md:222-227`):** `runs` is missing `supervisor_start_ticks INTEGER` (needed in P0 Task 5 for PID-reuse-safe `abandoned` recovery and for `cancel`), missing `evidence TEXT` (needed by `ADR-009` line 215 for baseline qualification), has an undefined `kind TEXT NOT NULL` alongside `invocation TEXT NOT NULL`, and has no `raw_merged` flag for `cargo test` (`ADR-021`). Fixing `0001` before P0 starts avoids violating `AGENTS.md` Rule 6 immediately.
5. **`F-B5` (`Blocker`) — Untrusted repo `[runner.<fw>].args` & in-repo trust store bypass:** `CONTRACTS.md:206-207,211` leaves `[runner.*].args` outside `fasttest trust`, and storing the trust hash in `<state_dir>` is unsafe whenever `<state_dir>` is in-repo `.fasttest/` (opt-in or sandbox fallback).
6. **`F-B6` (`Blocker`) — Wrong P0 Task 1 probe list & stale Task 6 state-dir rules:** `ROADMAP.md:40` probes deleted `setrlimit` and omits `pidfd_send_signal`, `eventfd`, `poll`, `statvfs`; `STANDARDS.md:68` omits `rustix` `event` feature; `ROADMAP.md:45` and `ADR.md:239` still hardcode `.fasttest`.

---

## 4. Unverifiable or Unlabeled Claims (Facts vs Hypotheses)

1. **`PLAN.md:3,84` (`Medium`) — Premature claims:** Line 3 claims *"This plan is the result of a 4-round multi-agent review"* while Round 4 is still pending (`REVIEW_SUMMARY.md:118`). Line 84 claims *"None block P0"*, contradicted by `F-B1`–`F-B6`. **Fix:** Update after R4 fixes land and both reviewers sign off.
2. **`ADR.md:189` (`High`) — Unverified submodule claim in `ADR-009`:** *"List files with `git ls-files --cached --others --exclude-standard -z`. This runs no `clean`/`smudge` filters and handles worktrees and submodules."* In reality, `git ls-files --cached` emits a submodule directory entry (mode `160000` gitlink), NOT the files inside it; attempting to hash its contents with `std::fs::read` fails with `EISDIR`! **Fix:** Tag `[D]`/`[H]` until P3 fixture test, and specify gitlink handling (e.g. detect submodule directories via `is_dir()`/gitlink and either hash submodule `HEAD` + dirty state or trigger `Full` with reason `submodule_present`).
3. **`ADR.md:329-353` (`Low`) — Mixed provenance in `ADR-021`:** Line 329 attributes the whole section to "Reviewer A ran these probes on this host", but `tsc` (`ADR.md:349`) is NOT installed on this host (`RESEARCH.md:7`), so `tsc` continuation-line and upward lookup rules are `[D]`/`[H]`, not host-probed `[V]`. **Fix:** Tag each `ADR-021` bullet `[V-A]` (reviewer-probed, lead re-verifies in P1) vs `[D]` (documented, not probed).
4. **`REVIEW_SUMMARY.md:28-31,40-49,72` (`Low`) — Inconsistent `[V]`/`[H]` tagging:** Security/cost cells in §3.1–3.2 are unlabeled, and §3.6 tags A's `nextest` probe `[V]` despite line 12 stating the lead does not count reviewer probes as verified facts until P1. **Fix:** Use `[V-A]` for reviewer probes and tag unlabeled cells `[D]` or `[H]`.
5. **`ADR.md:50` & `ADR.md:301` / `OPEN.md:35` (`Low`) — Unlabeled LOC estimates:** *"about 700 lines"* for MCP server (`ADR.md:50`) and *"about 6k lines"* for `trim-2` (`ADR.md:301`) have no `[H]` or measured provenance. **Fix:** Label `[H]` (or measure `trim-2/` once if keeping the number as fact).
6. **`ADR.md:40` vs `RESEARCH.md:3,9` (`Low`) — Verification date mismatch:** `ADR.md:40` says `rmcp 3.12.1 (verified on crates.io 2026-12-02)`, while `RESEARCH.md:3,9` says `verified locally on 2026-12-09`. **Fix:** Reconcile date.
7. **`RESEARCH.md:41-55` (`Low`) — Contradictory present-tense log:** Lines 42–48 assert Gemini 4 Neon is unavailable and agy runs Opus 5.5, then lines 50–55 reverse it. **Fix:** Mark lines 42–48 as *(historical — superseded by Update below)*.
8. **`RELEASE_GATES.md:8` (`Low`) — Unverifiable dogfooding criterion in G3:** *"30 days of dogfooding on the fasttest repo itself with no false green observed"* has no objective evidence rule (how many runs, where logged). **Fix:** Define concrete evidence (e.g. ≥30 distinct calendar days with logged `fasttest verify` runs recorded in a dogfood log, zero false greens).

---

## 5. Public Contract Gaps (`CONTRACTS.md`)

### 5.1 CLI (`CONTRACTS.md` §1)
- **`High` — `cargo test` `merge_streams = true` (`ADR.md:331`) has no `raw` / `read_raw` contract:** When `merge_streams = true`, it is unspecified which file holds the merged bytes (`stdout`? `merged`?), what `raw --stream stderr` returns (empty vs error), and whether JSON `raw` exposes `"merged": true`. **Fix:** Specify that merged output writes to `stdout`, `stderr_bytes` is `0`, `raw` JSON includes `"merged": true`, and `raw --stream stderr` returns 0 bytes with a `streams_merged` warning (or add `stream: "merged"`).
- **`Medium` — Missing CLI flags/options:**
  - `fasttest raw` (`CONTRACTS.md:28`) lacks `--json` (needed for CLI/MCP parity), default `--offset` (`0`), and default `--len` (e.g. `65536`).
  - `fasttest plan` (`CONTRACTS.md:22`) lacks `--suite <name>`.
  - `fasttest cancel` (`CONTRACTS.md:25`) lacks `--json`, `last` support, and idempotency semantics on an already-`done`/`abandoned` run.
  - `fasttest trust` (`CONTRACTS.md:24`) lacks `--json` and `--check`/`--status`.
  - `fasttest mcp` (`CONTRACTS.md:33`) does not state that `--root` is fixed at server start.
  - Internal `fasttest __supervise <run_dir>` (`ADR.md:75`) is not noted as a reserved hidden subcommand.
  - No `<run>` / `<group_ref>` input-charset validation rule (`usage` exit 2 on path traversal).
  - **Fix:** Add these to `CONTRACTS.md` §1 before P1/P2 goldens freeze.

### 5.2 Exit Codes (`CONTRACTS.md` §1 & §2)
- **`Blocker` — `PassedWithFlaky` + `--flaky pass`, `--allow-empty` + `--allow-unverified`, `verify` flags, `ExitAgreement::Unknown`:** See `F-B3`.
- **`Medium` — Unmapped commands & errors:** Exit codes for `flaky`, `gc`, `reindex`, `doctor`, `trust`, `cancel` are omitted from `CONTRACTS.md:57-59`; error codes for canceling a non-running run, out-of-range `raw` offset, or locked store at run start are unspecified. **Fix:** Add a complete command-to-exit-code note and error rows in `CONTRACTS.md` §1–§2.

### 5.3 JSON (`CONTRACTS.md` §2)
- **`High` — Missing `status.phase`, inconsistent `next[]`, missing `raw` paths, broken `truncated` conservation, and broken example math:** See `F-H4` and §2 (`L-B5`).
- **`High` — Missing JSON schemas for `failures`, `raw`, `plan`, `status`, `history`, `flaky`, `cancel`, `gc`, `reindex`, `doctor`:** `CONTRACTS.md` §2 only specifies `run`/`verify`/`rerun`, `detail`, and the MCP running envelope. In particular, `status` (multi-suite verification state), `raw` (non-UTF-8 encoding rule: lossy UTF-8 vs base64, plus byte-offset progression under redaction when secret length != `[REDACTED]` length!), and `failures` (page size & pagination fields) must be defined before P1 contract goldens. **Fix:** Add concise schema examples for P1 commands (`failures`, `raw`, `status`) before P1, and P2/P3/P6 commands before their phases; specify raw byte-offset progression and lossy UTF-8 + `non_utf8: bool` (or base64) for `raw`/`read_raw`.
- **`Medium` — Error envelope missing optional `run_id` / `details`:** `ADR-012` (`ADR.md:258`) states `run_limit` returns the active `run_id`, but `CONTRACTS.md:73` has no field for it. **Fix:** Add optional `details` (or `run_id`) to the error envelope in `CONTRACTS.md:73`.

### 5.4 MCP (`CONTRACTS.md` §3)
- **`Blocker` — Detached `PDEATHSIG` contradiction (`F-B2`) & untrusted `[runner.*].args` / `generic` enum (`F-B5`).**
- **`Medium` — Parameter & protocol gaps:**
  - Rename `run_tests.max_bytes` (`CONTRACTS.md:148`) to `summary_max_bytes` (matching CLI `--summary-max-bytes`).
  - `get_failures` (`CONTRACTS.md:150`) uses `page?: int` with undefined page size and no lower bound (`≥1`), while `get_failure_detail` uses `offset`/`limit`.
  - `CONTRACTS.md:178` omits the concrete const list of supported MCP protocol versions and JSON-RPC error codes for unknown method, unsupported version, and frame > 4 MiB.
  - **Fix:** Align parameter names/bounds and document the supported protocol versions and JSON-RPC error codes in `CONTRACTS.md` §3 before P2.

### 5.5 Configuration (`CONTRACTS.md` §4)
- **`Blocker` — Untrusted repo `[runner.<fw>].args` bypasses `fasttest trust` (`F-B5`).**
- **`High` — Ambiguous `[redact] env_allowlist` (`CONTRACTS.md:205`):** Placed under `[redact]`, which reads as "exempt from redaction", whereas `ADR-009` (`ADR.md:198`) requires a configurable env-var allowlist for `env_fingerprint`! **Fix:** Rename/split explicitly: `[select] env_fingerprint_vars = []` (or `[run] env_fingerprint_vars = []`) and remove or clearly name `[redact] ignore_env_vars` if redaction exemptions are actually intended (recommend NOT supporting redaction exemptions in repo `fasttest.toml` for security!).
- **`Medium` — Missing config keys & user-global schema:** `ADR-021` (`ADR.md:351`) defines `--idle-timeout` (missing `idle_timeout` in `[run]`); `ADR-004` (`ADR.md:83`) says "grace periods are configurable" (plural), but `[run]` has only `grace = "2s"`; `CONTRACTS.md:211` hardcodes `~/.config/fasttest/config.toml` instead of `${XDG_CONFIG_HOME:-~/.config}/fasttest/config.toml` and omits its schema (sidecar/plugin keys); `CONTRACTS.md:212` omits how array/table keys behave under `FASTTEST_<SECTION>_<KEY>`. **Fix:** Document these in `CONTRACTS.md` §4.

### 5.6 SQLite DDL (`CONTRACTS.md` §6)
- **`Blocker` (`F-B4`) — Missing columns & ambiguous `runs.kind` in migration `0001`:** Add `supervisor_start_ticks INTEGER`, `evidence TEXT`, `raw_merged INTEGER NOT NULL DEFAULT 0` to `runs`; define or remove `runs.kind`.
- **`High` — `manifests` bloat & missing stat-cache storage:** Storing 10k `manifests` rows per run × 100 runs = 1M rows, threatening `PERFORMANCE.md:11` (≤50 ms finalize). And `ADR-009` (`ADR.md:190`) caches per-file digests by `(mtime_ns, ctime_ns, size, inode)`, which has no table in §6. **Fix:** Key `manifests` by `tree_hash` (or persist only for verified baseline runs) and add `file_digest_cache` (can be migration `0002` in P3, noted now).
- **`Medium` — `test_stats` nullability/fields & `occurrences.test_id` FK:** Add `NOT NULL DEFAULT 0` to `test_stats.{runs,fails,flips}`, add `aggregated_runs INTEGER NOT NULL DEFAULT 0` (for `ADR-011` `history` `aggregated` / `window`), add `REFERENCES tests(id)` to `occurrences.test_id`, and add `dotnet|other` to the `tests.ecosystem` comment (`CONTRACTS.md:228`).
