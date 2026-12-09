# R4 Final Audit — Reviewer B (neon)

Date: 2026-12-09. Reviewer B. Scope: design docs only; no implementation exists.

Hygiene: did not read `openkodo.txt` or `.env`; no file under `trim-2/` was modified; only this output file was written. `scripts/verify.sh` was executed read-only. Literal result:

```
== trim-2 is unchanged
FAIL: Cargo.toml missing (P0 scaffold not created yet)
EXIT=1
```

This is expected pre-P0, but it means no gate beyond the trim-2 checksum has ever run. Design mechanisms described as enforcing rules are therefore claims, not evidence.

Severity tags: Blocker / High / Medium / Low. Each finding has a concrete fix.

---

## 1. Contradictions between documents (quoted both sides)

### R4-C1 (Blocker) — the mandatory boundary gate points at a directory the design never creates
`scripts/verify.sh:15`:
> `if rg -n 'use crate::(exec|store|select)|fasttest_(exec|store)::' src/cli src/mcp 2>/dev/null; then`

`AGENTS.md:38`:
> `  fasttest/               src/{service,select,config,cli,mcp}/`

`AGENTS.md:34`:
> `crates/`

The bin crate lives at `crates/fasttest/src/{cli,mcp}/`. No top-level `src/` exists or is planned. `2>/dev/null` plus `rg` on a missing path makes the check silently pass: `cli`/`mcp` can import `exec`/`store` and G0/G1 still report green. `STANDARDS.md:22` repeats the wrong path (`src/cli` or `src/mcp`).

Fix: change the gate to `crates/fasttest/src/cli crates/fasttest/src/mcp`, drop `2>/dev/null`, make a missing path a hard failure, and add a self-test that injects `use fasttest_store::x;` into a temp copy and observes the gate fail. Update `STANDARDS.md:22` to the same path.

### R4-C2 (High) — `status` documented to exit outside its own allowed exit set
`docs/architecture/CONTRACTS.md:57`:
> `- **Read-only commands** (`failures`, `detail`, `raw`, `history`, `status`, `plan`) exit with one of 0, 2, 3 or 6; see the error table in §2.`

`docs/architecture/CONTRACTS.md:58`:
> `- **`status`** exits 0 when the tree is verified and 7 otherwise.`

7 is not in `{0,2,3,6}`. A golden built from §1 will disagree with a golden built from §2 for the same command.

Fix: add 7 to the read-only set and carve out `status` explicitly: "`status` exits 0 or 7; all other read-only commands exit 0, 2, 3 or 6."

### R4-C3 (High) — GC lock file path contradicts the state layout
`docs/decisions/ADR.md:239`:
> `  - Takes `std::fs::File::lock` on `.fasttest/gc.lock` (exclusive).`

`docs/architecture/ARCHITECTURE.md:194` (inside `<state_dir>/`):
> `  gc.lock`

`docs/decisions/ADR.md:220`:
> `- **State dir (A2 L-H6; supersedes the in-repo default).** Default `${XDG_STATE_HOME:-~/.local/state}/fasttest/workspaces/<sha256(realpath root)[..16]>/`. `workspace.json` records `root_path` and `git_common_dir`.`

The default state dir is XDG, not `<root>/.fasttest/`. GC either locks a path that is never created or creates a stray in-repo file, which the security rationale forbids.

Fix: rewrite ADR-011 item to `Takes std::fs::File::lock on <state_dir>/gc.lock` and cross-reference ARCHITECTURE §7.

### R4-C4 (High) — P0's first task probes a wrapper the design forbids
`docs/roadmap/ROADMAP.md:40`:
> `  1. **rustix probe crate (ADR-003 gate).** Compile and run `kill_process_group`, `pidfd_open`, `set_child_subreaper`, the parent-death signal and `setrlimit` on the pinned version. The ADR-003 fallback is triggered if any of them fails.`

`docs/decisions/ADR.md:69`:
> `- `RLIMIT_FSIZE` is **not used** (A2 L-B2): it caps every file the child tree writes, not only the logs. See ADR-004 item 10.`

`docs/decisions/OPEN.md:30`:
> `| `RLIMIT_FSIZE` as the output cap | Caps every artifact the tests write; silent truncation at the limit | A2 L-B2 |`

`docs/architecture/ARCHITECTURE.md:33`:
> `| `fasttest-exec` | spawn, supervisor, signals, pidfd, subreaper, rlimits, raw files, tail reader | OS | core, rustix, signal-hook |`

`PLAN.md:77` calls this probe the "first task" and the ADR-003 gate. As written, passing or failing `setrlimit` has no bearing on the chosen design, and `rlimits` remains listed in `exec`'s owned surface.

Fix: delete `setrlimit` from ROADMAP:40; delete `rlimits` from ARCHITECTURE:33; if a free-space guard needs a syscall probe, add `statvfs` instead. Keep the fallback trigger only for wrappers actually used.

### R4-C5 (Medium) — `next[]` has two incompatible shapes in one contract file
`docs/decisions/ADR.md:268`:
> `- `next[]` holds structured hints `{tool|command, args}`, rendered per surface.`

`docs/architecture/CONTRACTS.md:67`:
> `  "data": { … }, "warnings": [ {"code":"orphans_killed","count":2} ], "next": ["…"] }`

`docs/architecture/CONTRACTS.md:114`:
> `  "next": [{"command":"detail","args":{"ref":"01JF8Z:a81f3c2e9b04"}}, {"command":"verify","args":{}}]`

The envelope example makes `next` an array of free-form strings. ADR-022:356 says untrusted strings stay in JSON string values and are never interpolated into instruction prose; a string `next[]` is exactly the place an injected runner could place prose. REVIEW_SUMMARY:101 marks L-H8's "structured `next[]`" as resolved; it is not, in the normative example.

Fix: change CONTRACTS:67 to `"next": [{"command":"failures","args":{}}]` and add a golden rule: `next[]` elements must be objects with `tool` or `command` plus `args`; raw strings are forbidden.

### R4-C6 (Medium) — plan claims a completed fourth round that is still pending
`PLAN.md:3`:
> `This plan is the result of a 4-round multi-agent review. The reviewers were:`

`docs/research/REVIEW_SUMMARY.md:117`:
> `## 5. R4 audit`

`docs/research/REVIEW_SUMMARY.md:118`:
> `Pending. Appended after both reviewers audit the docs.`

The authoritative plan describes itself as post-R4 while the summary says R4 has not happened. This mislabels the review status of every decision in the plan.

Fix: change PLAN.md:3 to "3 completed review rounds plus a final R4 audit (in progress)" and update REVIEW_SUMMARY §5 when both audits land.

### R4-C7 (Medium) — MCP tool count differs between plan and roadmap
`PLAN.md:57`:
> `  - A hand-written sync server with 9 tools (incl. `cancel_run`), one active run per workspace by default.`

`docs/roadmap/ROADMAP.md:89`:
> `  - the 8 tools`

ADR-012:248-256 lists nine; CONTRACTS.md:146-156 lists nine. P2's task list is the outlier.

Fix: change ROADMAP:89 to "the 9 tools".

### R4-C8 (Medium) — `--base <ref>` names a git ref that the tree-hash design forbids
`docs/architecture/CONTRACTS.md:15`:
> `fasttest run     [--runner <fw>] [--suite <name>] [--affected [--base <ref>]] [--strategy failed-first]`

`docs/architecture/CONTRACTS.md:22`:
> `fasttest plan    [--runner <fw>] [--base <ref>] [--json]         # Selection, spawns nothing`

`docs/decisions/ADR.md:188`:
> `- **Tree hash (A2 L-B1, B-H3).** fasttest never runs `git add`, `git write-tree`, or anything that applies repo filters, and never writes inside `.git/`:`

`docs/decisions/ADR.md:192`:
> `   4. The run's **manifest** (`path → digest`) is stored in `fasttest-store`. The baseline is the manifest of the last verified run for the `scope_key`; the change set is a manifest diff, so it works in read-only repos and needs no git refs.`

`<ref>` strongly implies `git rev-parse`/`git diff`, which is explicitly rejected. No definition of what `--base` accepts exists anywhere.

Fix: define `--base` as a fasttest run reference (`<run_prefix≥6>`, `last`) selecting a stored manifest, rename the metavariable to `<run>`, and state that `--base` never resolves a git ref. Add one CLI golden for an invalid ref.

### R4-C9 (Low) — response envelope mandates fields the error example omits
`docs/architecture/ARCHITECTURE.md:226`:
> `Every response carries:`

`docs/architecture/ARCHITECTURE.md:229`:
> `- `status{phase, verdict, scope, verified, exit_code}` (`verdict` only when `phase = done`)`

`docs/architecture/ARCHITECTURE.md:230`:
> `- `next[]``

`docs/architecture/CONTRACTS.md:73`:
> `{ "schema_version": 1, "command": "detail", "error": { "code": "group_not_found", "message": "…", "hint": "fasttest failures last" } }`

No `run_id`, no `status`, no `next`. This is R2 finding B-M3, claimed resolved by REVIEW_SUMMARY:115 (see R4-U2).

Fix: either add `"run_id": null, "status": null, "next": []` to the error envelope or amend the rule to "every success response"; pick one and assert it in the goldens.

### R4-C10 (Low) — `run` example violates its own `phase` rule
`docs/architecture/CONTRACTS.md:66`:
> `  "status": { "verdict": "failed", "scope": {"kind":"affected","reasons":["…"]}, "verified": false, "exit_code": 1 },`

`docs/architecture/CONTRACTS.md:123`:
> `- `status.verdict` is terminal. A run still in progress has `status.phase = "running"` and no verdict; `phase ∈ running|done|abandoned`.`

The normative example has no `phase`, so a golden generated from it cannot satisfy the invariant on the next line.

Fix: add `"phase":"done"` to every terminal example and keep `verdict` absent in running examples (CONTRACTS:136 already does this correctly).

---

## 2. R2 findings claimed resolved in REVIEW_SUMMARY.md but not resolved in the docs

### R4-U1 (High) — L-H9 core purity gate claimed enforced; no `clippy.toml` exists
`docs/research/REVIEW_SUMMARY.md:102`:
> `| L-H9 | ADR-001 purity + `disallowed-methods` |`

`docs/decisions/ADR.md:29`:
> `   - `fasttest-core` is pure: model, distill, fingerprint, adapter parsers, budget, redaction. It does no I/O except reading from `Read` arguments it is handed. It never calls `std::env` or `std::fs`: secret values (`&[SecretValue]`) and snippet bytes are collected and root-jailed by `service` and passed in. `clippy.toml` `disallowed-methods` enforces this (A2 L-H9).`

Repository inventory has no `clippy.toml`; only `rustfmt.toml` exists. `docs/engineering/STANDARDS.md:23` still labels the check "**(proposed `[script]`)**" and points it at `crates/core`, while `AGENTS.md:35` names the crate `crates/fasttest-core/`. R2's own `r2-agy-neon.md:355` (B-M2/A-M2 equivalent) already warned that `disallowed-methods` wildcards are invalid clippy config.

Fix: add P0 task 2 deliverable `clippy.toml` with fully qualified paths (`std::fs::read`, `std::fs::read_to_string`, `std::fs::File::open`, `std::env::var*`, …), wire it through workspace `[lints]`, add a negative test that observes lint failure, and correct the path in STANDARDS.md:23. Until then change ADR-001:29 from "enforces" to "will enforce in P0".

### R4-U2 (Medium) — B-M3 (error envelope) is covered only by a blanket row
`docs/research/REVIEW_SUMMARY.md:115`:
> `| B-H1…B-H4, B-M1…B-M4, B-L1 | covered by the rows above or by OPEN rejected alternatives; B-L1 matches ADR-011 leases + `.trash/` |`

`docs/research/reviews/r2-neon.md:181` (B-M3):
> ` "Every JSON response has this envelope" including `run_id`, but the error example omits `run_id`.`

CONTRACTS.md:73 still omits `run_id`, `status` and `next`; ARCHITECTURE.md:226-230 still says every response carries them. No row maps B-M3 to a concrete doc change. B-M1 (8-hex ref) is resolved in fact by the 12-hex refs at CONTRACTS:27 and ADR-010:231, but the blanket row never says so.

Fix: split REVIEW_SUMMARY:115 into one row per finding id, with the exact file:line that resolves it. For B-M3 apply the R4-C9 fix.

### R4-U3 (Medium) — L-B2 (RLIMIT_FSIZE) claimed resolved but residue remains
`docs/research/REVIEW_SUMMARY.md:90`:
> `| L-B2 | ADR-003/004 item 10; CONTRACTS `max_raw_bytes = 64MiB` |`

The cap itself is resolved. The claimed removal is not: ROADMAP:40 still probes `setrlimit` (R4-C4), ARCHITECTURE:33 still lists `rlimits` in `exec`, and `STANDARDS.md:68` still pre-approves `rustix (process, fs, pipe)` even though ADR-004:79 says "There are no pipes."

Fix: apply R4-C4 and delete `pipe` from STANDARDS.md:68; keep `rustix process`/`fs`.

### R4-U4 (Low) — L-H8 "structured `next[]`" claimed resolved but normative example regressed
`docs/research/REVIEW_SUMMARY.md:101`:
> `| L-H8 | ADR-012 redaction on all surfaces, widened `read_raw`, `cancel_run`, `max_active_runs`, `verify` flag, cancel race, structured `next[]`; ADR-022 already covered BiDi/`\r` and `isError` |`

ADR-012:268 is structured, but CONTRACTS:67 is a string array. See R4-C5. Fix: apply R4-C5 and add a contract golden asserting `next[0]` is an object.

### R4-U5 (Low) — "All absorbed" overstates REVIEW_SUMMARY §2
`docs/research/REVIEW_SUMMARY.md:18`:
> `  - A R2: 5 blockers, 9 highs, 7 mediums, 3 lows on the lead; 2 blockers, 4 highs, 5 mediums/lows on B. All absorbed in this round; see §4.`

§4 has no row for R2's 14 findings on A/O (r2-neon §5), and the blanket row in §4 covers B's findings without mapping. Fix: either add rows or change "All absorbed" to "Absorbed findings are mapped in §4; §5 findings were not re-audited."

---

## 3. Remaining blockers to starting P0

### R4-P1 (Blocker) — P0 cannot be closed with a working gate (R4-C1)
DoD (`ROADMAP.md:6`) requires `scripts/verify.sh` green, but the boundary gate is a no-op and the script currently exits at `Cargo.toml`. Fix R4-C1 before the first P0 commit; write the gate self-test in the same change.

### R4-P2 (Blocker) — `RunStatus::derive` has no defined input domain, so "exhaustive" is untestable
`docs/decisions/ADR.md:151` through `:159` list V1 conditions in prose. `docs/architecture/ARCHITECTURE.md:76`:
> `impl RunStatus { pub fn derive(i: DeriveInput) -> RunStatus /* sole constructor: V1 + ADR-008 table */ }`

`DeriveInput` is never defined: no field list, no enum domains, no truth table. `docs/roadmap/ROADMAP.md:48` acceptance:
> `   - `derive` is exhaustive.`

`TESTING.md:6` promises a proptest over the `derive` truth table; no table exists to assert against. P0 task 4 cannot be accepted.

Fix: add a `DeriveInput` definition to ARCHITECTURE §2 enumerating every field (`scope`, `verdict`, each `FieldEvidence`, `exit_agreement`, `tests_run`, `invocation`, error-diagnostic count, doctest coverage, plugin flag, `--allow-empty`, `--flaky`, counters) and a canonical verdict/exit table in CONTRACTS §2 before writing code. Make the proptest assert that exact table.

### R4-P3 (High) — first P0 task is a broken gate (R4-C4)
`PLAN.md:77`:
> `- **First task:** the rustix API probe (ADR-003 gate).`

The probe includes a forbidden wrapper. A failure would trigger an ADR-003 fallback for a call nobody uses. Fix R4-C4 before starting task 1.

### R4-P4 (High) — purity enforcement claimed but absent (R4-U1)
P0 task 2 is "Workspace and lints". Without `clippy.toml`, the ADR-001 boundary is review-only, which is what the four-crate split was chosen to avoid. Fix R4-U1 inside P0 task 2.

### R4-P5 (High) — two public-contract contradictions remain in P0-facing docs
R4-C2 (`status` exit set) and R4-C3 (`gc.lock`) affect P0's CLI grammar and on-disk layout respectively. Both are text-only fixes; do them before goldens are written in P1.

Non-blockers noted: `TESTING.md:14` references `scripts/e2e.sh` and `BENCHMARKS.md:23` references `benches/gen/`, neither of which exists yet; both are P1 deliverables. `AGENTS.md:26`'s verify.sh requirement cannot be satisfied until P0 creates `Cargo.toml`.

---

## 4. Unverifiable or unlabeled claims (fact vs hypothesis)

`REVIEW_SUMMARY.md:23` defines `[V]` (reviewer probe) and `[H]` (hypothesis); `:12` says `[V]` claims are not facts until the lead re-verifies them. The following claims lack a tag or an evidence pointer.

### R4-F1 (Medium) — disk claim contradicts a labeled environment fact and sets public defaults
`docs/decisions/ADR.md:235`:
> `- Defaults: 100 runs **or** 1 GiB raw, whichever comes first. The disk on this machine is tight. With `max_raw_bytes = 64MiB` combined, at least 16 maximal runs fit (A2 L-M3).`

`docs/research/REVIEW_BRIEF.md:36`:
> `- Disk: 31 GB free.`

"Tight" is an unlabeled judgment used to justify 64 MiB/1 GiB defaults; 31 GB free is the only recorded measurement. The arithmetic (1 GiB / 64 MiB = 16) is sound.

Fix: mark "disk is tight" `[H]`, or record the measurement in `bench.md` and state the number. Do not present it as a verified fact.

### R4-F2 (Medium) — decision-matrix security row has no fact/hypothesis tag
`docs/research/REVIEW_SUMMARY.md:29`:
> `| security (no docker-context / tarball leak of unredacted logs) | − | + |`

`docs/research/REVIEW_SUMMARY.md:35`:
> `**Decision: XDG state by default**, in-repo on opt-in and as the sandbox fallback. This reverses the lead's R1 choice. A argued for XDG in R1 and R2; B accepted in-repo in R1. The security row decided it.`

The row that decided the default location is untagged, while adjacent rows carry `[V]`/`[H]`. The underlying evidence is `r2-agy-neon.md:162-163` `[V]` for `git clean -fdx`, but Docker/tarball behavior at `:163` has no `[V]` marker.

Fix: tag the row `[V] (git clean -fdx)` and `[D/H] (docker context)` and point to the exact probe.

### R4-F3 (Low) — dependency claim marked "verified" with no evidence pointer
`docs/decisions/ADR.md:40`:
> `  - `rmcp` 3.12.1 (verified on crates.io 2026-12-02; requires tokio and futures)`

`docs/research/REVIEW_BRIEF.md:35` records the version but not the dependency requirement. Fix: add the source URL to the ADR line or downgrade to `[H]`.

### R4-F4 (Low) — size estimate stated as fact
`docs/decisions/ADR.md:50`:
> `  - The tools-only stdio surface is about 700 lines.`

Fix: tag `[H]`; it is an estimate, not a measurement.

### R4-F5 (Low) — design judgment stated as fact
`docs/decisions/ADR.md:34`:
> `- **Why.** Cargo turns illegal imports into compile errors. Four crates give the purity and OS-isolation boundaries that matter. Nine crates added build and boilerplate cost without new guarantees, since `select`, `config` and `mcp` have one consumer each.`

The first two sentences are mechanism facts; "without new guarantees" is an unlabeled judgment. Fix: split into a `[D]` mechanism statement and an `[H]` cost estimate.

### R4-F6 (Low) — reviewer provenance differs between the plan and the summary
`PLAN.md:5`:
> `- **B:** opencode with a DeepSeek-family model (the TUI showed "Hy4 flash").`

`docs/research/REVIEW_SUMMARY.md:9`:
> `| B | opencode via `orca-cli` | `9router/openkodo/deepseek-v4.1-flash-1017` (routing through a proxy; the served model is not independently confirmed) | R1, R2 | `reviews/r1-neon.md`, `reviews/r2-neon.md` |`

These are not the same identifier, and the summary itself says the served model is unconfirmed. Fix: keep one canonical provenance entry in REVIEW_SUMMARY and have PLAN.md cite it rather than restating a TUI display string.

### R4-F7 (Low) — verification mechanism described but not implemented
`docs/verification/VERIFICATION.md:23`:
> `| No ML or network on the critical path | dependency list; no HTTP crate in core/exec/store | `cargo tree` check in verify.sh (proposed) |`

`scripts/verify.sh` has no `cargo tree` check. Fix: change "Evidence" to "(proposed; not yet in verify.sh)" and add it to P0 task 2 or drop the row until implemented.

### R4-F8 (Low) — planned artifacts written as existing commands
`docs/engineering/TESTING.md:14`:
> `| E2E | real repos: a Rust workspace, a pytest repo, a vitest repo, a go module | `scripts/e2e.sh` | release |`

`docs/verification/BENCHMARKS.md:23`:
> `- Synthetic corpus. The 10k-test and 100 MiB log generators live in `benches/gen/`.`

Neither path exists. Fix: prefix with "P1 will create" to keep the docs honest pre-implementation.

---

## 5. Public contract gaps

### CLI
- **R4-G1 (Medium).** `CONTRACTS.md:16` has bare `[--plugin]`, but `ADR-017:305-306` defines two plugin families (pytest module, vitest/jest reporter). No value means no way to select one, and no rule says which is loaded. Fix: `[--plugin <pytest|vitest|jest>]` with a default of none and an error if a plugin is requested in `verify`.
- **R4-G2 (Low).** `CONTRACTS.md:25-33`: `cancel`, `trust`, `gc`, `reindex`, `doctor` lack `[--json]`, though ARCHITECTURE:226 says every response carries an envelope. Fix: add `[--json]` or state these are text-only and excluded from the envelope rule.
- **R4-G3 (Low).** `CONTRACTS.md:17` permits both `--suite <name>` and `-- <runner args>` on `verify`; MCP forbids the combination at `:160`. Fix: state CLI precedence or make the combination a usage error, matching MCP.
- **R4-G4 (Medium).** `ADR-008:180`: "`--flaky pass` makes it exit 0", but no doc says whether `verified` stays true when retries hid a failure. V1 (ADR-007:151-159) does not include a flake condition. Fix: define `verified: false` for `PassedWithFlaky` regardless of exit code, and add a golden.

### Exit codes
- **R4-G5 (High).** R4-C2: `status` exit 7 outside its declared set. Fix as above.
- **R4-G6 (Low).** `CONTRACTS.md:48` lists `PassedWithFlaky` under exit 1 unconditionally, contradicting `ADR-008:180` when `--flaky pass` is set. Fix: qualify the table row "(default; see `--flaky pass`)".

### JSON
- **R4-G7 (Medium).** R4-C5: `next[]` string-vs-object. Fix as above.
- **R4-G8 (Medium).** R4-C9: error envelope omits mandated fields. Fix as above.
- **R4-G9 (Low).** R4-C10: terminal example omits `phase`. Fix as above.
- **R4-G10 (Low).** `ADR-015:293` states `sum(counts rendered) + truncated == totals`, but `CONTRACTS.md:111` defines `truncated` as `{"groups":0,"tests":47}`. It is unclear whether the invariant adds group counts, group numbers, or test counts. Fix: restate the invariant in terms of the actual JSON fields: `sum(groups[].count) + truncated.tests == totals.failed + totals.errored + ...` and `shown_groups + truncated.groups == groups_total`.

### MCP
- **R4-G11 (Medium).** `CONTRACTS.md:148` declares `runner?: enum` without enumerating values; `ARCHITECTURE.md:52` includes `Generic`, while `ADR-012:264` says ad-hoc `wrap` is CLI-only. A client may legitimately send `runner:"generic"`. Fix: enumerate the MCP runner enum in CONTRACTS and exclude `Generic`.
- **R4-G12 (Medium).** R4-C7: 8 vs 9 tools. Fix as above.
- **R4-G13 (Low).** `CONTRACTS.md:151` `limit?: 1..200` on `get_failure_detail`, while `:133` caps a page at 64 KiB. No statement that the byte cap wins after rendering. Fix: "server truncates to 64 KiB and reports `truncated`".

### Configuration
- **R4-G14 (Medium).** `CONTRACTS.md:212`: "`Env mapping` is `FASTTEST_<SECTION>_<KEY>`, for example `FASTTEST_RUN_TIMEOUT`", but nested tables `[suites.unit]` (`CONTRACTS.md:185`) and `[runner.pytest]` (`:206`) have no defined key-joining or escaping rule. Fix: define the join (e.g. `FASTTEST_SUITES_UNIT_ARGV`) and forbid env-only suite creation.
- **R4-G15 (Low).** `[run]` in `CONTRACTS.md:187-195` has no keys for `--idle-timeout` (`ADR-021:351`), `--isolate`, `--allow-empty`, `--explain` or `--plugin`. Precedence rule at `:213` says CLI > env > file > default, but these flags have no file/default counterpart. Fix: mark them CLI-only explicitly.

### DDL
- **R4-G16 (High).** R4-C3: lock path outside the state dir. Fix as above.
- **R4-G17 (Low).** `CONTRACTS.md:251` `CREATE INDEX runs_scope ON runs(scope_key, started_at DESC);` supports "last run per scope", but baseline lookup needs "last *verified done* run per scope_key" (`ADR-009:192`). No index on `(scope_key, status, verified, started_at)`. Fix: add a covering index or record `baseline_run_id` in `workspace.json` and document it as the lookup.
- **R4-G18 (Low).** `CONTRACTS.md:227` declares `status TEXT NOT NULL /* running|done|abandoned */` and `:225` `verified INTEGER NOT NULL DEFAULT 0` with no CHECK constraints; STRICT enforces types only. Any writer can persist `status='green'`. Fix: add CHECK constraints for `status`, `verdict`, `invocation`, `outcome` and `origin`, or state that Rust enums are the only validation layer.
- **R4-G19 (Low).** `CONTRACTS.md:236-237` stores `mode INTEGER` per manifest path but `ADR-009:190` hashes `(rel_path, mode, symlink target or sha256(content))`. There is no column for the symlink target; it must be packed into `digest` or it will be unverifiable. Fix: add `symlink_target TEXT NOT NULL DEFAULT ''` to `manifests`.
- **R4-G20 (Low).** `CONTRACTS.md:248-249` `leases(run_id, holder_pid)` has no uniqueness on `holder_pid`; a single reader can hold many run leases, and nothing enforces `max_active_runs` at the DDL layer. Fix: document that `max_active_runs` is enforced in `service`, not SQLite, or add a partial unique index on active leases.

---

## 6. Verdict

**NOT READY for P0.** The design is close: the R2 blockers are genuinely addressed in the main ADRs, and no fundamental architecture flaw remains. But two P0 acceptance gates cannot work as written, and four High findings would be encoded into goldens before anyone notices.

Shortest must-fix list before P0 starts:

1. **R4-C1 / R4-P1** — repoint the `verify.sh` boundary gate to `crates/fasttest/src/{cli,mcp}`, fail on a missing path, and add a self-test.
2. **R4-P2** — define `DeriveInput` and the complete verdict/exit truth table so "`derive` is exhaustive" has something to assert against.
3. **R4-C4 / R4-U3** — remove `setrlimit` from ROADMAP:40 and `rlimits` from ARCHITECTURE:33; keep the ADR-003 gate to wrappers actually used.
4. **R4-U1 / R4-P4** — add `clippy.toml` with fully qualified `disallowed-methods` paths, fix the `crates/core` path in STANDARDS.md:23, and change ADR-001:29 from "enforces" to "will enforce in P0" until it exists.
5. **R4-C2 / R4-G5** — fix the `status` exit-set contradiction (CONTRACTS.md:57 vs :58).
6. **R4-C3 / R4-G16** — fix the GC lock path to `<state_dir>/gc.lock` (ADR-011).

Medium items R4-C5, R4-C6, R4-C7, R4-C8, R4-U2 and R4-G14 should be fixed in the same documentation pass because they are text-only and P1 will freeze goldens from these examples. Nothing in this audit requires reopening a settled ADR decision.
