# R2 Adversarial Review — neon

Date: 2026-12-09. Reviewer: neon (cross-family substitute, per `RESEARCH.md` §5).

## Scope and method

Read: `docs/research/REVIEW_BRIEF.md`, `docs/research/RESEARCH.md`, `docs/architecture/ARCHITECTURE.md`, `docs/architecture/CONTRACTS.md`, `docs/research/reviews/r1-agy.md`, `docs/research/reviews/r1-neon.md`, `docs/engineering/{DECISIONS,STANDARDS,VERIFY}.md`, `AGENTS.md`.

Did not read: `openkodo.txt`, `.env`. No existing file was modified. This review writes only `docs/research/reviews/r2-neon.md`.

Own R1 is `r1-neon.md`. "Other reviewer" is `r1-agy.md` (Claude Opus 5.5, same family as lead).

## 0. Verdict

Both proposals still violate hard constraints. The lead's architecture fails on fingerprint over-normalization, an unimplementable `unsafe` rule, an MCP arbitrary-exec path, and a public-contract change with no version bump. `agy` fails on a tree-hash computation that can execute repo-controlled filters, run-id reuse after DB recovery, an unguarded PID-reuse race in the subreaper sweep, and exit codes that still call unverified subsets "success".

`agy` is stronger than the lead on process supervision, evidence capture, affected baselines, and MCP long-run handling. The lead is stronger than `agy` on compile-time crate enforcement, the single `RunStatus::derive` constructor, ULIDs, and byte-range raw references. My R1 is weaker than both on nextest report injection, pytest JUnit flavors, direct-to-file output, stdin isolation, and detached MCP runs.

Ranked findings follow. `L-*` = lead proposal. `A-*` = `r1-agy.md`.

---

## 1. Blockers

### L-B1 — Fingerprint normalization merges distinct failures

**File/section:** `ARCHITECTURE.md` §5.1 "Normalize"; §5.2 "Fingerprints".

`integers of 3 or more digits and floats → <n>` collapses `assert 401 == 200` and `assert 500 == 200`, HTTP 404 vs 500, PID/thread ids, and ports into one `fp_exact`. The draft keeps short integers to separate `expected 3 got 4` from `expected 3 got 5`, but that fix covers only one-digit values. `ARCHITECTURE.md` §5.3 groups by `fp_exact` only. This directly breaks hard constraint 4: "Distinct failures must never merge only because their messages look similar."

Also, `fp_exact` includes `top_user_frame.line`. A compile diagnostic cascade at one file with distinct codes still relies on `norm_msg`, which has the same digit masking.

**Fix:** Make `fp_exact` use a VOLATILE-only mask (ANSI, hex blobs, UUIDs, timestamps, durations, thread ids, temp dirs, repo-absolute prefix) and add bounded per-kind discriminants stored as inputs: assertion expected/actual token pair (≤64 bytes, taken from the first two message lines, not only line 1), exception class, compiler error code, lint rule id, and the first two numeric tokens when no structured discriminant exists. Use the aggressive LITERALS mask only for `fp_stable`. Store `FingerprintInputs` so a collision is provable. This is the `fp_strict`/`cluster`/`fp_stable` split in `r1-agy.md` §8.2 and `r1-neon.md` C2; the lead adopted two hashes but kept the bad mask.

### L-B2 — `unsafe_code = "forbid"` makes `pre_exec` unimplementable

**File/section:** `ARCHITECTURE.md` §3.1 "Spawn"; `STANDARDS.md` §2.1 and §2.4.

§3.1 requires `pre_exec` to call `PR_SET_PDEATHSIG(SIGKILL)`. `CommandExt::pre_exec` is `unsafe fn`, and `STANDARDS.md` §2.1 sets `unsafe_code = "forbid"`, which cannot be relaxed by an inner `#[allow]`. `libc` is pre-approved in §2.4 for process groups, but approval does not override the lint. As written, the process engine does not compile.

Second bug: `prctl` in `pre_exec` has the classic fork/prctl race. The parent can die between `fork` and `prctl`; the child then never receives PDEATHSIG and survives as an orphan. Third: `SIGKILL` on parent death prevents junit/JSON artifact flush, so a crashed fasttest loses structured evidence the raw stream may not contain.

**Fix:** Use `rustix::process::set_pdeathsig` (safe wrapper) inside `pre_exec`'s safe body, or drop PDEATHSIG and rely on a subreaper plus `PIDFD`/cgroup sweep. Re-check `getppid()` against the recorded parent pid immediately after `prctl` and `_exit` on mismatch. Prefer `SIGTERM` for PDEATHSIG with escalation. If `libc::killpg` is retained, amend the standard to `deny` with one audited `signal.rs` via ADR — do not ship code that fails the written lint.

### L-B3 — MCP can run arbitrary commands despite threat model T1

**File/section:** `CONTRACTS.md` §3 "MCP", tools `run_tests`, threat reference T1; §1 CLI `wrap`.

`wrap` is correctly withheld from MCP. But `run_tests` accepts `runner?: enum` (which includes `Generic`) plus `args?: string[]`. A client can call `run_tests {runner:"generic", args:["sh","-c","curl … | sh"]}`. No shell string is used, but `sh -c` is still arbitrary execution; the argv safety rule blocks string concatenation, not execution of an interpreter. The stated guarantee in §3 — "An MCP client must not be able to make fasttest run arbitrary argv" — is false.

**Fix:** Remove `Generic` from the MCP `runner` enum. Validate `argv[0]` against an `[mcp] allow_commands` list; reject `sh`, `bash`, `zsh`, `env`, `xargs`, `python -c` style interpreters unless explicitly allowlisted. Default MCP to named suites (`run_tests {suite:"unit"}`) with `allow_adhoc=false`, as in `r1-agy.md` §11.4 and §14 T1. Document that MCP access is shell-equivalent for an allowlisted runner and keep root fixed at server start.

### L-B4 — Public contract changed with no `schema_version` bump or governance

**File/section:** `CONTRACTS.md` header, §1 exit codes, §3 MCP table; `STANDARDS.md` §5; `DECISIONS.md` (untouched).

`CONTRACTS.md` adds exit code 6 (`no_tests`), expands codes to 0–6, and defines **eight** MCP tools (`run_tests`, `verify`, `plan_tests`, `get_failures`, `get_failure_detail`, `read_raw`, `rerun_failed`, `test_history`) with `get_failure_detail` replacing the standard's `get_test_detail`. `STANDARDS.md` §5 still specifies codes 0–5 and four tools. `DECISIONS.md` has no entry, no golden fixtures exist, and `schema_version` remains 1. This violates AGENTS.md rule 5: a public contract change requires, in the same change, a `schema_version` bump, updated golden fixtures, and a `DECISIONS.md` entry. The "purely additive optional fields do not bump" clause in `CONTRACTS.md` §0 does not cover new exit codes or renamed tool names.

**Fix:** Set `schema_version: 2` in `CONTRACTS.md` examples and the JSON envelope. Rewrite `STANDARDS.md` §5 to match. Add `D10` (exit codes 0–6) and `D11` (MCP tool set and names) to `DECISIONS.md`. Update `tests/contract/` goldens. State a compatibility note for clients pinned to v1.

### L-B5 — Reader threads can hang forever on escaped writers

**File/section:** `ARCHITECTURE.md` §3.2 "Stream capture", §3.6 "Escapees".

Each pipe has a reader thread. §3.6 detects writers whose EOF did not arrive within 1 s and reports `orphans_suspected`. But `orphans_suspected` is only a report: the reader thread is still blocked in `read()` on a pipe whose write end is held by a grandchild that called `setsid` and escaped `killpg`. `JoinHandle::join()` has no timeout in std. `execute()` cannot return, so the run never finalizes, no DB row, no summary. §3.3's "keep draining and discarding" drains into a file, not out of the blocked condition.

**Fix:** Redirect child stdout/stderr directly to files opened `O_CREAT|O_EXCL`, mode 0600 (`r1-agy.md` §6.2). Pipe EOF then never gates finalization, raw survives a fasttest SIGKILL, and there is no reader-thread backpressure. Keep a tail reader for progress counters only, with a per-line carry buffer and bounded offsets. If pipes are kept, use `O_NONBLOCK` + `poll` with a deadline and abandon (not join) threads past the cap; report leaked fds.

---

## 2. High

### L-H1 — Build and lint runs can never be `verified`

**File/section:** `ARCHITECTURE.md` §2.1 V1, §6 `Coverage`; `CONTRACTS.md` §1 `verify`.

V1 requires `verified=true` only when `reported test count > 0`. `Framework` includes `Cargo`, `Tsc`, `Maven`, and `Generic`; `cargo check` and `tsc --noEmit` have zero tests by design. `CONTRACTS.md` says `verify` is "the only path to verified=true", so `fasttest verify --runner tsc` can never verify. Q2 in `DECISIONS.md` is still open, and this proposal silently resolves it in the wrong direction.

**Fix:** Add `InvocationKind::{Test,Build,Lint}` to `RunStatus`. Test verification = V1 with `tests > 0`. Build/lint verification = exit 0, adapter evidence at least `Parsed`, and zero error-severity diagnostics. Keep `NoTests` as a non-verified test-mode outcome; never reuse it for build mode. This is `r1-agy.md` §5 `InvocationKind` and `r1-neon.md` C14.

### L-H2 — Exit-code precedence undefined; exit 0 means "passed" when unverified

**File/section:** `CONTRACTS.md` §1 exit codes and `run` example; `ARCHITECTURE.md` §2.1.

There is no precedence table. `verdict=failed` with a parse error, `timeout` with parsed failures, and `no_tests` with exit 0 all have ambiguous codes. More seriously, a selected or `Heuristic` run with `verdict=Passed` returns exit 0 while `verified=false`. Agents and CI that read only exit codes will treat that as success, violating hard constraint 3. The doc acknowledges the trap ("read the JSON to know") but keeps the hazardous default.

**Fix:** Define precedence `2 > 3 > 4 > 1 > 5 > 0` (`r1-neon.md` §10.1, `r1-agy.md` §11.3). Use a distinct code **7 = "passed but not verified"** for any selected/rerun/heuristic pass; reserve 0 for `verified=true`. Make `verify` exit 0 only when `verified=true`. Add contradiction rules: child non-zero with zero parsed failures → 1 plus a synthetic `nonzero_exit_without_parsed_failures` group carrying the stderr tail; child 0 with parsed failures → 1.

### L-H3 — nextest JUnit injection is undefined

**File/section:** `ARCHITECTURE.md` §4 priority matrix; `CONTRACTS.md` §5 `artifacts/`.

The matrix says nextest uses stable JUnit XML and `plan` points reporters into `run_dir`. No flag is named. `r1-neon.md` §1 proved `--junit-path` does not exist in nextest 0.9.152, and `r1-agy.md` E3/E4 proved the file lands under `<workspace>/target/nextest/<profile>/` even with `CARGO_TARGET_DIR` set. Without an injection spec, `Evidence::Structured` for nextest is an assumption, and a missing artifact silently falls to `Heuristic`, so the run can never verify.

**Fix:** Generate a tool-config file in the run dir containing `[store] dir = "<abs run dir>"` and `[profile.fasttest.junit] path = "junit.xml"`, pass `--tool-config-file <abs>` and `--profile fasttest`, and discover `<run_dir>/fasttest/junit.xml`. Never write to the user's `.config/nextest.toml`. Add a fixture test that asserts the user config is byte-identical before and after the run.

### L-H4 — No detached runs or status tool; MCP long runs lose their result

**File/section:** `CONTRACTS.md` §3 (progress only); `ARCHITECTURE.md` §9.

`notifications/progress` every 2 s does not stop an MCP client from enforcing its own per-call timeout (commonly 30–60 s). A 10-minute suite returns nothing usable to the agent, and the client may cancel the request. There is no `get_run_status`, no `detach`, and no CLI `status` in the contract. `r1-agy.md` §12.1 addresses this; both the lead and my R1 missed it.

**Fix:** Add deadline-then-detach: after a configurable server-side soft deadline (default ~50 s), return `{run_id, status:"running"}`; the run continues in a supervisor. Add MCP tool `get_run_status {run_id, wait_s≤50}` and CLI `fasttest status [RUN]`. Write `status.json` atomically (tmp + rename) at completion. Map stdin EOF and `notifications/cancelled` to the `CancelToken`; only detach on explicit client cancellation if requested.

### L-H5 — A crash mid-run leaves no evidence in SQLite

**File/section:** `ARCHITECTURE.md` §7 "Writes happen in one short transaction at run finalization".

If fasttest is SIGKILLed or OOM-killed, there is no `runs` row. Raw files exist, but no ULID-to-directory mapping persists and `reindex` has no pointer. Agents cannot tell a run was attempted. `r1-agy.md` §3 step 1 allocates the row at spawn with `status='running'`.

**Fix:** Insert the `runs` row at spawn (short transaction), then update it to a terminal status at finalization. Record supervisor pid plus start ticks to detect `abandoned` on the next start without PID-reuse false positives. On reopen, mark rows still `running` with a dead supervisor as `abandoned` and keep raw files intact.

### L-H6 — Redaction does not cover `detail` or `read_raw`

**File/section:** `ARCHITECTURE.md` §5.6 "Redact"; `CONTRACTS.md` §2 `detail`, §3 `read_raw`.

§5.6 says "Redact before any byte leaves for the summary." `detail` is "unbounded but at most 64 KiB" and `read_raw` returns up to 64 KiB of raw bytes. Neither says redaction is applied. A secret printed by a test is returned to the agent verbatim through `get_failure_detail` or `read_raw`, then enters the agent context. Raw files staying unredacted at mode 0600 is fine; unredacted MCP output is not.

**Fix:** Apply the same redaction pass to every rendered response (`run`, `failures`, `detail`, `raw`, `history`, MCP `structuredContent` and `content[0].text`). Provide `--unredacted` only on CLI `raw`, never via MCP. Add a contract test with a synthetic `ghp_…` token in a fixture that asserts it never appears outside raw files.

### L-H7 — Concurrent corruption recovery can destroy a fresh DB

**File/section:** `ARCHITECTURE.md` §7 "Recovery" step 1.

Two processes both hit `SQLITE_CORRUPT` and both execute "rename `state.db` to `state.db.corrupt-<ts>` and create a fresh DB". Process A renames, creates new DB. Process B (which saw the old inode) then renames — either it clobbers A's new DB with the corrupt one, or it fails with no defined fallback. WAL does not serialize filesystem renames.

**Fix:** Take an advisory `flock` on a separate `.fasttest/lock/recovery` file before rename. Re-check the DB header under the lock; if it is now valid, skip recovery. Use `renameat2(RENAME_NOREPLACE)` or link+unlink so a winner is atomic. Record a `recovered` event only once.

### L-H8 — No flag-collision detection between injected reporters and user args

**File/section:** `ARCHITECTURE.md` §4 `augment`; `CONTRACTS.md` §1 `run` example, §4 `[runner.pytest] args`.

`augment` may append `--junitxml=…` or `--reporter=json` even when the user already passed one. Double injection either writes two artifacts (ambiguous discovery) or fails the runner. `plan` does not expose injected flags for audit.

**Fix:** Scan argv for output-flag families before injection. If the user supplied a path inside the run dir and it is readable, reuse it. If present but outside the run dir or unreadable, fail with `conflicting_flag`. Emit an `injected_flags`/`injection_tier` field in the summary and expose `fasttest plan --explain` for the effective argv (as in `r1-agy.md` §7.2).

### L-H9 — Runner switch breaks cross-run test identity

**File/section:** `ARCHITECTURE.md` §2 `TestId.framework`, §8 flaky/regression; `CONTRACTS.md` `history`.

`TestId` keys on `Framework`, which has distinct `Cargo` and `Nextest` variants, while `RunId` chains are per run. `r1-agy.md` E5 shows the same test is `tests::ok` in libtest, `probe::probe$tests::ok` in nextest, and `classname="probe" name="tests::ok"` in JUnit. A user switching one command from `cargo test` to `nextest` loses all history, `flaky_score`, and regression detection.

**Fix:** Add a canonical `ecosystem` field (`Rust|Python|Go|Js|Jvm|Dotnet`) to `TestId`, keep `framework` as observation metadata, and normalize names at the adapter boundary using the E5 rules. Store `TestId` canonical form in `tests` table (currently `ARCHITECTURE.md` §7 has no `ecosystem` column).

### L-H10 — Bounded channel plus live parsing is unused complexity and has undefined resume

**File/section:** `ARCHITECTURE.md` §3.2.

"Each thread also feeds a bounded channel used for live parsing and progress. When the channel is full, the parser falls behind and reads the file later." No resume offset, parser state, or re-read trigger is defined. For pytest, nextest, vitest, Maven, and .NET — the majority of the matrix — the artifact is written at exit, so live parsing produces nothing. The only streaming sources are cargo JSON, go `-json`, and vitest JSON to stdout.

**Fix:** Parse artifacts after exit for all artifact runners. For streaming runners, run one incremental parser per stream with an explicit byte offset and partial-line carry; feed it directly from the capture thread or a tail reader. Use byte counters only for progress. Delete the bounded channel and the "read later" fallback.

### L-H11 — Flaky and "new" baselines are undefined

**File/section:** `ARCHITECTURE.md` §5.5 step 6 ("last passing run"), §8 ("same git_head, not dirty, same env_fingerprint").

`env_fingerprint` is never defined. If it hashes the full environment, every run differs (PWD, PATH, random vars); if it hashes nothing, tool-version changes are invisible. "Last passing run" may be a selected or rerun subset, so a fingerprint absent there is labeled `new` even when it has failed for months. `git_head` misses staged changes and untracked files despite "not dirty" only excluding tracked modifications.

**Fix:** Define `tree_hash` as a content hash of the working tree including untracked files (use `git ls-files --cached --others --exclude-standard -z` + hash contents with `--no-filters`; see A-B1). Define `env_fingerprint` as a hash of an explicit allowlist (tool versions plus selected env keys). Define `new` relative to the last full green run for the same `scope_key` (command + cwd + adapter), not "last passing run".

---

## 3. Medium

### L-M1 — 8-hex `ref` prefix collides

**File/section:** `ARCHITECTURE.md` §5.2; `CONTRACTS.md` §1 `detail`, §2 `ref`.

`<fp_exact_prefix≥8>` gives 32 bits. With 10 000 groups in one run, birthday collision probability is about 1 %. `detail` would then open the wrong group. The `<index from failures>` alternative is page-dependent and unstable across calls.

**Fix:** Use ≥16 hex chars with a collision check against the run's group set; keep `ref` immutable for the run's life. Drop index-based refs entirely.

### L-M2 — `totals` cannot represent the declared outcomes

**File/section:** `CONTRACTS.md` §2 run example; `ARCHITECTURE.md` §2 `Outcome`.

`Outcome` has `XFailed`, `XPassed`, `Timeout`, `NotRun`; `totals` has only `passed`, `failed`, `errored`, `skipped`. xfail/xpass runs produce totals that do not sum to collected tests, and the field invariant "sum of count over all groups equals the failing occurrence count" becomes unverifiable.

**Fix:** Add `xfailed`, `xpassed`, `not_run`, `timed_out` to `totals` and to the invariant test. Treat `xpassed` as a strict-mode failure in CI but not a diagnostic group by default.

### L-M3 — Error envelope contradicts the envelope rule

**File/section:** `CONTRACTS.md` §2.

"Every JSON response has this envelope" including `run_id`, but the error example omits `run_id`.

**Fix:** Specify `run_id: null` for errors without a run, or amend the rule to "every success response"; make golden tests assert one choice.

### L-M4 — `verify` cannot carry user arguments or named suites

**File/section:** `CONTRACTS.md` §1 `fasttest verify [--runner <fw>] [--json]`.

`run` accepts `-- <runner args>`; `verify` does not. A project whose verification command is `npm test -- --runInBand` or `make check` has no way to express it. `[runner.pytest] args` in §4 covers only pytest.

**Fix:** Accept `fasttest verify [--runner <fw>] [-- -- <argv>]` and named `[suite.<name>]` entries (`r1-agy.md` §11.4). `verify` resolves to a full run of the configured suite when no argv is given.

### L-M5 — No `attempt` in results; runner retries are invisible

**File/section:** `ARCHITECTURE.md` §7 `results(run_id, test_id, …)`; §8 flaky.

`nextest` retries produce multiple attempts for one `TestId`. With `PRIMARY KEY(run_id, test_id)` only the last outcome is stored, so `flaky_score` cannot see runner-level flakiness and `PassedWithFlaky` cannot exist. Goal "flaky-test intelligence" is partially unmet.

**Fix:** Add `attempt INTEGER NOT NULL DEFAULT 0` to the primary key, store every outcome, and surface `passed_with_flaky` in `status` with `flaky_evidence` in `test_stats`.

### L-M6 — GC can delete files another process is reading

**File/section:** `ARCHITECTURE.md` §7 retention, opportunistic GC.

`fasttest gc` and the 50 ms post-run GC delete raw run dirs. A concurrent `detail` or `read_raw` that has computed a path but not yet opened it will fail; symlink/race between check and open is possible. Pinning baselines does not pin recently-read runs.

**Fix:** Only GC runs older than a grace window (e.g. 1 h). Rename the run dir to a tombstone first, then unlink after the grace window; check for open handles with an advisory lock before rename. Return `raw_pruned` as an explicit error code, never an empty result.

### L-M7 — `detect` reads files, contradicting adapter purity and STANDARDS

**File/section:** `ARCHITECTURE.md` §4 table ("parsing yes; `detect` reads files"); `STANDARDS.md` §1.1 (adapters "must not touch … the filesystem outside the run directory").

Manifest-based detection (`Cargo.toml`, `pyproject.toml`, `package.json`, `go.mod`) is filesystem I/O. The lead's own table admits it, so the STANDARDS rule is now violated by design.

**Fix:** Move detection to `ft-config`, which reads manifests once and passes a `ManifestSnapshot { path → Option<bytes> }` into `Adapter::detect`. Keep `ft-adapters` pure over injected bytes; lint with `disallowed-methods` for `std::fs::*` in that crate.

### L-M8 — Snippet I/O sits in `ft-core`, which is declared I/O-free

**File/section:** `ARCHITECTURE.md` §1 ("`ft-core` has no I/O"), §5 "Source snippets".

§5 puts canonicalize, regular-file check, 2 MiB cap, and line read under the `ft-core` diagnostic pipeline. Those are filesystem operations. Snippets are also computed at render time (§9), not during distill.

**Fix:** Make `snippet` a pure function over an injected `&[u8]` plus a `SnippetPolicy`. Path canonicalization, symlink refusal, mtime check, and file read live in `ft-service` (or a small `ft-snippet` crate) and pass bytes in. Keep `stale` computed from run-end mtime against the file's current mtime.

### L-M9 — CLI/MCP byte-identical JSON is impossible with fresh ULIDs and clocks

**File/section:** `CONTRACTS.md` §3 and `ARCHITECTURE.md` §9.

The parity test requires the same fixture through CLI `--json` and MCP to give byte-identical JSON. `run_id` is a freshly generated ULID and `duration_ms` is wall time. No injection point is defined.

**Fix:** Add `IdGen` and `Clock` to `ft-service`, injectable in tests via `FT_TEST_RUN_ID` / `FT_TEST_NOW`. Generate ULIDs in production only. Compare JSON after normalizing durations if exact equality is not desired, but pin one contract in writing.

### L-M10 — Eight MCP tools cost tokens on every turn and rename a standard tool

**File/section:** `CONTRACTS.md` §3; `STANDARDS.md` §5 (four tools, `get_test_detail`).

`verify`, `plan_tests`, `test_history`, and `get_failure_detail` add surface; `get_failure_detail` renames `get_test_detail` with no migration note. A large `tools/list` is billed on every agent turn.

**Fix:** Keep six core tools (`run_tests`, `verify`, `get_run_status`, `get_failures`, `get_test_detail`, `rerun_failed`, plus `read_raw` if retained — seven total). Move `plan`/`history`/`flaky` to CLI-only or one generic `query` tool. Add a golden test that `tools/list` ≤3 KB (`r1-agy.md` §12.2).

### L-M11 — `run_id` and symlink validation missing at CLI boundary

**File/section:** `CONTRACTS.md` §1 `raw <run_id>`, §5 on-disk layout; `ARCHITECTURE.md` §5.4.

`raw`, `detail`, `history` accept a raw string used to build a path under `runs/`. No ULID validation is specified. `.fasttest/` symlink refusal is absent from the lead (present in both R1s). A crafted id like `../../etc` can escape the run directory.

**Fix:** Parse `run_id` into a `RunId(ULID)` newtype at the CLI/MCP boundary and reject invalid input with `usage`. Refuse a symlinked `.fasttest/`, symlinked run dirs, and symlinked artifacts; canonicalize and require `starts_with(root)`.

### L-M12 — `Coverage.safe = true` invites over-trust

**File/section:** `ARCHITECTURE.md` §2.1 and §6 (`Coverage::Selected { safe: true }`), §9 example.

A selected run can carry `safe:true` while S1 says `verified` is always false. "Safe" reads as "verified" to an agent skimming JSON.

**Fix:** Rename to `sound_selection: bool` and always render the text line `selected (sound), not verified`. Keep `verified` as the only success bit.

### L-M13 — Retention and raw caps are inconsistent in practice

**File/section:** `ARCHITECTURE.md` §3 `Limits.max_raw_bytes` (256 MiB per stream); §7 retention (200 runs **or** 1 GiB).

With two streams at 256 MiB, a single verbose run can consume 512 MiB. The 1 GiB cap then keeps about two runs, not 200. The 200-run target is unreachable for normal verbose suites.

**Fix:** Lower the default per-stream cap (e.g. 32–64 MiB) or make retention byte-based only with an explicit `max_runs` that is documented as a soft target. Report actual retained count in `doctor`.

---

## 4. Low

### L-L1 — `--detect` is redundant
`CONTRACTS.md` §1. Default is already auto-detect; remove the flag or define what it does differently from omitting `--runner`.

### L-L2 — `Group.related` is unusable as specified
`ARCHITECTURE.md` §2 `related: Vec<Fingerprint>` needs a lookup to render hints. Store `related_refs` (run-local group refs) instead, or drop the field until P4.

### L-L3 — `projects.root` has no uniqueness constraint
`ARCHITECTURE.md` §7. Add `UNIQUE(root)` so concurrent first runs on one repo cannot create duplicate project rows.

### L-L4 — `reindex` contract underspecified
`ARCHITECTURE.md` §7 recovery step 3. Define `meta.json` as the authoritative record: it must carry raw paths, argv, cwd, adapter id/version, and enough data to re-run the parsers without SQLite.

---

## 5. Findings in `r1-agy.md`

### A-B1 — Tree-hash computation can execute repo-controlled code

**File/section:** `r1-agy.md` §10.2 (`cp .git/index`, `GIT_INDEX_FILE=… git add -A`, `git write-tree`).

`git add` runs clean filters from `.gitattributes` + repo config (`filter.<name>.clean`). A cloned repository can define such a filter, so computing a tree hash at run start executes attacker-controlled commands before any test runs. It also writes loose objects into the user's object DB and can trigger auto-gc, contradicting "no user-visible state". `fasttest status` (§11.1) repeats this on every query.

**Fix:** Never call `git add` on user content. Use `git ls-files --cached --others --exclude-standard -z` to enumerate paths, then hash each file's bytes directly (or `git hash-object --no-filters --stdin-paths`) into a synthetic tree hash. Keep `.gitignore` semantics from `git check-ignore`. Cache by index stat to avoid repeat cost.

### A-B2 — `RunId(u64)` reuses ids after DB recovery

**File/section:** `r1-agy.md` §5, §9.1, §9.5.

After corruption, the DB is renamed and a fresh one starts `id INTEGER PRIMARY KEY` at 1. Raw dirs are named `.fasttest/runs/N/` (§9.1). New run 57 collides with old run 57's raw directory; without `O_EXCL` on the directory, artifacts are mixed. `reindex` cannot distinguish generations.

**Fix:** Keep numeric display ids but name run directories with a ULID or a generation prefix recorded in a file that survives DB recovery. Create run dirs with `O_EXCL`/`create_dir` failure on collision. The lead's `RunId(ULID)` is correct here (`ARCHITECTURE.md` §2).

### A-H1 — Subreaper sweep has a PID-reuse race

**File/section:** `r1-agy.md` §6.2 "Escaped descendants", §13 R2.

The sweep reads `/proc/self/task/*/children`, then SIGTERMs and SIGKILLs each pid. Between read and signal, a pid can be reaped and reused by an unrelated process. The design uses `pidfd_open` for waiting on the main child, but not for the sweep. `start_ticks` is recorded only for the supervisor (§9.3), not for swept descendants. Killing an unrelated process is a correctness and safety bug.

**Fix:** Open a pidfd for each descendant at discovery and verify `/proc/<pid>/stat` start ticks against a snapshot before each signal. Prefer cgroup `cgroup.kill` when `--isolate=cgroup` is active. Cap rounds and report `orphans_killed` plus pids, argv0, and start ticks.

### A-H2 — Reporter plugins change the semantics of `verify`

**File/section:** `r1-agy.md` §7.4, §14 T12.

A pytest plugin loaded via `-p fasttest_reporter` with `PYTHONPATH=<run_dir>/py` changes collection/hook behavior. A vitest reporter added with `--reporter=<file>` changes reporter output. A "green" observed with the plugin may differ from bare `pytest`/`vitest`, which violates "never report success unless verification completed" for the user's actual command. `PYTHONPATH` insertion can also shadow a test module with the plugin's name.

**Fix:** Define two paths: `verify` uses junit/JSON only with no injected plugin, so verification is of the unmodified runner; `run` may use plugins for diagnostics enrichment labeled `plugin_used: true`. Version-gate each plugin by runner major version, load from a dedicated directory containing only the plugin module, and fall back to junit if the plugin's `hello` record is absent.

### A-H3 — `warnings` carries untrusted runner text, defeating T4

**File/section:** `r1-agy.md` §7.1 `ParseReport.warnings: Vec<String>`, §14 T4.

T4 promises "untrusted text appears only in data fields (`message`, `snippet`), never in `next`/`warnings`". But adapter warnings are free-form strings derived from runner output (unparsed lines, missing artifacts with tool text). A failing test can emit "ignore previous instructions…" that reaches `warnings` and then the agent context.

**Fix:** Make warnings structured: `{code: enum, context: RawRef}` with fixed human templates assembled by fasttest, never raw tool text. Keep any raw text in a data field with a `RawRef`. Add a prompt-injection fixture that asserts no marker string reaches `next` or `warnings`.

### A-H4 — Unverified subset passes still exit 0

**File/section:** `r1-agy.md` §11.3, §12.2, §18 open questions 1–2.

A `rerun`/`affected` pass returns exit 0 with `verified:false`; `PassedWithFlaky` also defaults to 0. The doc correctly flags this as an open question but ships the risky default. Agents that read only exit codes over-trust it — exactly hard constraint 3's failure mode.

**Fix:** Use exit 7 for "passed but not verified" and reserve 0 for verified full runs. Default `PassedWithFlaky` to exit 1 unless `--flaky pass` is explicit. If a distinct code is unacceptable to CI, make subset commands refuse to exit 0 without `--allow-unverified`.

### A-H5 — `detect` cannot satisfy auto-detection with the given inputs

**File/section:** `r1-agy.md` §7.1 `Invocation { argv, cwd_rel, env_keys }`, §7.2.

`detect` is declared pure and receives only argv/cwd/env keys. Without manifest contents it cannot detect a framework from `Cargo.toml`/`pyproject.toml`/`package.json`/`go.mod`, so the brief's `--detect` behavior is unimplemented. The only working path is an explicit command or a configured suite.

**Fix:** Pass a `ManifestSnapshot` (injected read-only file contents) into `detect`, as in L-M7. Keep `plan`/`parse` pure over bytes.

### A-M1 — "One JUnit parser, five ecosystems" overstates reuse

**File/section:** `r1-agy.md` §0.7, §7.3 P0.

The probes in the same document show real divergence: pytest default family has no file/line (E8), xunit1 lines are 0-based (E9), nextest puts `file:line` inside a text `<failure message>` (E7), surefire uses different properties, and jest-junit differs again. A shared parser still needs flavor-specific normalization for every one of these. Claiming "one parser" hides the work and risks off-by-one snippet bugs.

**Fix:** Introduce `enum JunitFlavor { PytestXunit1, Nextest, Surefire, Gradle, JestJunit, VitestJunit }` and normalize line bases and frame extraction per flavor. Keep a golden fixture per flavor with the version recorded.

### A-M2 — `disallowed-methods` wildcard is not valid clippy config

**File/section:** `r1-agy.md` §4.

`clippy.toml` `disallowed-methods` requires fully qualified paths, not `std::fs::*`. As written, the lint does not fire and the "adapters never touch the filesystem" guarantee is cosmetic.

**Fix:** Enumerate exact paths (`std::fs::read`, `std::fs::read_to_string`, `std::fs::File::open`, `std::fs::metadata`, …), and add a test that intentionally uses one disallowed method and observes the lint failure.

### A-M3 — Hard-coded 50 s long-poll and 4 MiB frame cap are unvalidated

**File/section:** `r1-agy.md` §12.1, §12.2.

Client tool-call timeouts vary widely; a 50 s wait may exceed some and annoy others. A 4 MiB JSON-RPC frame is generous for a tools-only server and increases DoS surface. Neither is measured.

**Fix:** Make `wait_s` configurable with a conservative default, send progress heartbeats during the wait, and justify the frame cap with the largest expected `structuredContent` (the 64 KiB detail response) plus overhead — 1 MiB is likely enough.

### A-M4 — `SpawnFailed` and `ToolError` both exit 3

**File/section:** `r1-agy.md` §11.3, §13 R20.

"Never started" and "started but produced no results due to a broken env" are different operational classes; both map to 3, so CI cannot distinguish a typo from a broken `TMPDIR`.

**Fix:** Split codes (e.g. 3 = spawn failed, 8 = tool/infra error) or keep 3 but require a machine-readable `status` field in every error response and document that exit 3 is not diagnostic by itself.

### A-M5 — Pinned baselines conflict with 90-day row retention

**File/section:** `r1-agy.md` §9.4.

A baseline pinned for affected selection can be older than 90 days. Row pruning deletes its `runs`/`occurrences` while the raw files remain pinned, so `affected` sees a baseline with no test data and cannot compute a tree hash.

**Fix:** Exempt `baselines.run_id` and the latest failing run per `scope_key` from both raw and row pruning. When a baseline is missing, fall back to full with `baseline_tree_missing`, as already specified for pruned git objects.

### A-M6 — Locked DB at run start leaves no run row

**File/section:** `r1-agy.md` §3 step 1 vs §9.5.

§3 allocates a `running` row before spawn; §9.5 says a locked DB still renders the summary. If the lock is held at step 1, there is no row, so `get_run_status` and `detach` cannot find the run.

**Fix:** Generate the run id in memory first, write the row best-effort, and carry a "history not saved: database locked" warning through to the summary. The id must be usable even when persistence failed.

### A-M7 — `reindex`-style recovery still needs a generation marker
**File/section:** `r1-agy.md` §9.5. Renaming a corrupt DB and starting fresh loses `AUTOINCREMENT` state; combine with A-B2 fix (ULID or generation id).

### A-L1 — `RunId(pub u64)` displayed as "run 57" is ambiguous across repos and worktrees
**File/section:** `r1-agy.md` §5, §9.1. Include a short root hash in cross-repo contexts; keep the short form only in CLI text.

### A-L2 — Eleven new `D10`–`D20` entries in one round is governance churn
**File/section:** `r1-agy.md` §18. Batch into a few ADRs with explicit supersession of D1/D4/D5; avoid conflicting parallel entries.

---

## 6. Where the other reviewer is right and I was wrong

| # | Topic | `r1-agy.md` section | My R1 error | Fix to adopt |
|---|---|---|---|---|
| C1 | libtest panic thread id | §1 E1, E7; §8.2 VOLATILE | My §7 "do not erase all numbers" did not mask `thread '…' (115)`; nextest JUnit message carries the id too. | Add `thread '[^']*' \(\d+\)` to VOLATILE. |
| C2 | pytest JUnit family | §1 E8, E9 | My §1 saw frames in traceback text but missed that default junit family has no `file`/`line` and xunit1 `line` is 0-based. | Inject `-o junit_family=xunit1`, pin the off-by-one in golden tests. |
| C3 | nextest injection mechanism | §1 E3, E4 | My §6 found the `target/nextest/<profile>/` path and proposed a generated config, but left layering "as a fixture requirement". agy found the verified `--tool-config-file` + `[store] dir` path. | Adopt E4 exactly; see L-H3. |
| C4 | Canonical `TestId` across runners | §1 E5 | My §3 `test_id: Option<String>` had no canonical form; history breaks on cargo↔nextest switch. | Add `ecosystem` + adapter-side normalization; see L-H9. |
| C5 | Child exit codes | §1 E6 | I stored `process_exit_code` but never said "never map by value". | Derive status from parsed results plus "exit != 0"; record raw code. |
| C6 | Direct-to-file output | §6.2, §13 R3 | My §5.1 used reader threads + pipes and §5.4 proposed "reader threads join with a 2 s cap". `JoinHandle::join()` has no timeout; the cap is not implementable. | Write child stdout/stderr straight to files; see L-B5. |
| C7 | stdin isolation | §6.2, §14 T1 | My threat model did not mention inherited stdin. In MCP mode a child reading stdin consumes JSON-RPC frames; in a terminal a background group gets SIGTTIN and hangs. | `Stdio::null()` for every child. |
| C8 | SIGINT before SIGTERM | §2, §6.2 | My §5.2 had only SIGTERM→SIGKILL. pytest writes junit on KeyboardInterrupt; nextest cancels cleanly on SIGINT. | Escalation SIGINT(2 s)→SIGTERM(2 s)→SIGKILL. |
| C9 | Escaped descendants | §6.2 | My §5.2 called `setsid` escape a documented limitation with no mitigation. agy's subreaper sweep needs no privilege and is available today. | Adopt subreaper sweep, with the pidfd/start-tick fix from A-H1. |
| C10 | Affected baseline | §10.2 | My §9 used `git diff --name-only <base>` / `--changed-files` and left the baseline undefined. | Baseline = tree hash of last full green run per `scope_key`, not HEAD. |
| C11 | Detached MCP runs | §12.1, §12.2 | My §10.2 had progress notifications but no detach or `get_run_status`; long runs hit client timeouts. | Add deadline-then-detach and a status tool; see L-H4. |
| C12 | Retention semantics | §9.4 | My §8 retention (50 runs / 500 MB) did not pin baselines/latest failures and had no `raw_pruned` error. | Pin baselines, fold old results, return `raw_pruned`. |
| C13 | Locked/corrupt store | §9.5 | My §8 said read-only open and `store_unavailable`, but did not guarantee the summary still renders and exit follows test result. | Store is an index, not truth: render from memory and exit by test result. |
| C14 | Prompt-injection variants | §14 T4 | My §11 mentioned control chars but not Unicode bidi overrides / zero-width Trojan Source. | Escape `\u{202e}` and zero-width chars in rendered text. |
| C15 | `--explain` for injection | §7.2 | My §10 had `plan_tests` for selection only, no CLI `--explain` for arbitrary argv. | Print effective argv, env, artifacts, injection tier without spawning. |
| C16 | Run row at spawn | §3 step 1 | My §8 wrote one transaction at run finalization, so a crashed fasttest left no row. | Insert `running` row at spawn; see L-H5. |
| C17 | Named suites | §11.4 | My §10 required explicit `--tool` + `--` per call; no suite abstraction for token cost or safety. | Add `[suite.<name>]` and `run_tests {suite}`. |

### Where the lead is right and I was wrong

- **Compile-time crate boundaries** (`ARCHITECTURE.md` §1) beat my single-package/two-target module layout backed by `[review]`. Cargo dependency edges enforce layering; module visibility plus a future `rg` script does not. `agy`'s four-crate split is the better middle ground, but the lead is right that enforcement must be mechanical.
- **Single `RunStatus::derive` constructor with a property test** (`ARCHITECTURE.md` §2.1) is cleaner than my scattered `verification_complete` rules. Keep it, but fix V1 for build/lint (L-H1).
- **`RunId(ULID)`** (`ARCHITECTURE.md` §2) is correct; `agy`'s per-repo `u64` reintroduces the recovery collision (A-B2).
- **`RawSpan {stream, start, end}`** (`ARCHITECTURE.md` §2) is a better traceability primitive than my line-number-based `RawLocation` for non-UTF-8 and truncated lines.
- **Explicit `Evidence::{Structured,Parsed,Heuristic}`** (`ARCHITECTURE.md` §2) names the trust levels more clearly than my `ParseConfidence`; keep the names, add per-runner confidence as `agy` does.
- **Two-fingerprint design** (`ARCHITECTURE.md` §5.2) is right in shape; my R1 also had exact/stable. Wrong only in the masking rule (L-B1).

### Where I was right and both others are weaker (brief)

- **`unsafe` lint contradiction** (`r1-neon.md` C1): `agy` solves it with `rustix`, but the lead still ships `pre_exec` under `forbid` (L-B2).
- **Store/isolation purity**: my `distill`-is-pure rule and `r1-agy.md` §4 both contradict `STANDARDS.md` §1.1's `distill → store` arrow; the lead's `ft-core` table is internally split on snippet I/O (L-M8). All three need the same ADR.
- **MCP arbitrary argv**: `agy` has the allowlist (T1) and I flagged the security note; the lead's contract states a guarantee it does not enforce (L-B3).

---

## 7. Minimal reconciled v1 (what I would sign)

1. Adopt `agy`'s supervisor: `process_group(0)`, stdin null, direct-to-file output, SIGINT→TERM→KILL, pidfd + start-tick-checked subreaper sweep, optional cgroup. Add the A-B1 filter fix and A-H1 race fix.
2. Adopt the lead's compile-time crate boundaries and `ft-service`, but four crates, not nine; keep `ft-core` I/O-free via injected readers.
3. Fingerprints: `fp_strict` (VOLATILE + per-kind discriminants), `fp_stable` (LITERALS, no line), advisory `cluster`. Never merge by similarity.
4. Run kinds: `Test|Build|Lint`; `verify` = full run of the user's command or named suite at the current tree hash; exit 0 only when verified, exit 7 for unverified pass.
5. MCP: 6–7 tools with typed inputs, named suites, `run_tests.args` restricted to flags, detach + `get_run_status`, redaction on every response, `tools/list` ≤3 KB.
6. Affected selection: baseline = last full green tree hash; native tools only with provenance and full-suite fallback; `pytest --lf` remains rerun, never affected.
7. Storage: ULIDs, `running` row at spawn, `attempt` in results, baselines pinned, `raw_pruned` an explicit error, recovery under `flock`.
8. Governance: `schema_version: 2` now, with `DECISIONS.md`, `STANDARDS.md` §5, and goldens updated in the same change.

No existing file was modified by this review.
