# Architecture Decision Records

Each ADR has:
- **Problem**
- **Options**
- **Decision**
- **Why**
- **Failure modes / cost**
- **Reconsider when**

Reviewer references:
- `A` = agy-Neon (`reviews/r*-agy-neon.md`)
- `B` = opencode (`reviews/r*-neon.md`)
- `O` = the supplementary Opus R1 (`reviews/r1-agy-opus.md`)

ADRs supersede `docs/engineering/DECISIONS.md` (now removed); the old ids D1–D9 are mapped in the index at the end.

Round-2 amendments from Reviewer A (`reviews/r2-agy-neon.md`, ids `L-B*`, `L-H*`, `L-M*`, `L-L*`) are applied in place and tagged `(A2 <id>)`. The resolution of each finding is in `docs/research/REVIEW_SUMMARY.md`.

---

## ADR-001: Four-crate workspace, one binary
- **Problem.** Module boundaries enforced only by review decay over time.
- **Options:**
  - single crate, with `[review]` rules (old D1)
  - 9 crates (lead draft)
  - 4 crates (O §4, B L8)
- **Decision.** Workspace with one binary:
  - `fasttest-core` is pure: model, distill, fingerprint, adapter parsers, budget, redaction. It does no I/O except reading from `Read` arguments it is handed. It never calls `std::env` or `std::fs`: secret values (`&[SecretValue]`) and snippet bytes are collected and root-jailed by `service` and passed in. `clippy.toml` `disallowed-methods` will enforce this in P0 (A2 L-H9): the ROADMAP P0 task-2 deliverable is a `clippy.toml` with fully qualified paths (`std::fs::read`, `std::fs::read_to_string`, `std::fs::File::open`, `std::env::var`, `std::env::var_os`, and the other `std::fs`/`std::env`/`std::process`/`std::net` entry points), wired through workspace `[lints]`, plus a negative test that introduces a forbidden call and observes the lint failure (R4-U1/P4). No `clippy.toml` exists yet at R4 triage, so until that task lands this enforcement is a deliverable definition, not a fact.
  - **Adapter split (A2 L-B5).** `fasttest_core::Parser` holds the pure half (`parse`, `exit_policy`). The bin's `Adapter` holds `detect(&ManifestSnapshot)`, `plan`, `rerun`, `allowed_flags`, `output_flags` and `parser()`. Neither core nor exec imports the other.
  - `fasttest-exec` covers process supervision and OS calls.
  - `fasttest-store` covers SQLite.
  - `fasttest` (bin) holds the `service`, `select`, `config`, `cli` and `mcp` modules.
- **Why.** Cargo turns illegal imports into compile errors. Four crates give the purity and OS-isolation boundaries that matter. Nine crates added build and boilerplate cost without new guarantees, since `select`, `config` and `mcp` have one consumer each.
- **Cost.** Slightly more `Cargo.toml` upkeep.
- **Reconsider when.** A second consumer appears, such as a library API for IDEs. Then split `service` out.

## ADR-002: Synchronous core; hand-written MCP server on threads
- **Options:**
  - `rmcp` 3.12.1 (verified on crates.io 2026-12-02; requires tokio and futures)
  - a hand-written JSON-RPC 2.0 server over stdio
- **Decision.** Hand-written. The server has:
  - one stdin reader thread
  - one stdout writer thread that takes frames from an mpsc channel, so frames never interleave
  - a worker pool of `min(4, ncpu)`
  - a cancel map from request id to `CancelToken`
  - a 4 MiB frame cap
- **Why.**
  - Process supervision blocks by nature.
  - The tools-only stdio surface is about 700 lines [H] (R4-F4: an estimate, not a measurement).
  - Pulling in tokio and a fast-moving 3.x major for that surface adds churn exactly where the public contract must be stable.
- **Failure modes.** Spec drift. Mitigation:
  - protocol versions come from a const list
  - conformance goldens are recorded from at least 2 real clients, re-recorded each quarter
  - a schema test covers every tool
- **Reconsider when.** HTTP or SSE transport, auth, or resources/subscriptions come into scope (the P9 team server). `rmcp` would then live in a separate crate and the core stays sync.

## ADR-003: No `unsafe`; OS calls through `rustix`, signals through `signal-hook`
- **Problem.** `unsafe_code = "forbid"` conflicts with `libc::killpg`/`prctl` and with `pre_exec` (O, B L2).
- **Decision.** Keep `forbid`. Use these safe wrappers:
  - `rustix::process` for `kill_process_group`, `pidfd_open`, `set_child_subreaper` and `set_parent_process_death_signal` (on the supervisor itself)
  - `signal-hook` with its **self-pipe** registration, so a signal wakes the same `poll()` that waits on the pidfd and the cancel eventfd. A plain `AtomicBool` flag would not wake `poll` (A2 L-M1).
  - `std::process::CommandExt::process_group(0)`, which needs no `pre_exec`

  `libc` is removed from the pre-approved list.
- **Gate (P0 task 1).** A probe crate compiles and runs each wrapper on the pinned rustix version (B A4).
- **Fallback if any wrapper is missing.** An ADR amendment changes the lint to `deny` and adds one audited module, `fasttest-exec/src/sys.rs`, with SAFETY comments.
- `CommandExt::pre_exec` is an `unsafe fn` and is never called (A2 B-B2).
- `RLIMIT_FSIZE` is **not used** (A2 L-B2): it caps every file the child tree writes, not only the logs. See ADR-004 item 10.
- **P0 gate result (pinned rustix 1.1.6, `crates/fasttest-exec`):** the probe
  (`src/probe.rs`, run by `igl test -p fasttest-exec`) compiles and runs
  every wrapper actually used — `kill_process_group`, `pidfd_open`,
  `pidfd_send_signal` (with pidfd `poll`), `set_child_subreaper`,
  `set_parent_process_death_signal`, `statvfs` — against real children,
  under `unsafe_code = "forbid"` with no `pre_exec`. **No fallback needed.**
  Two notes for future readers: (1) the `event` rustix feature is enabled
  for `poll`/`PollFd` (ADR-004's pidfd+poll wait needs it; same pre-approved
  crate, no new dependency). (2) rustix's `set_child_subreaper` forwards its
  `Option<Pid>` as the prctl arg2, so `Some(own_pid)` sets the attribute on
  the calling process and `None` clears it; the getter returns the boolean
  as `Some(Pid(1))` when set. Signal wakeups use `signal-hook`'s pipe
  registration on a datagram socketpair; registration itself sends a
  zero-length probe datagram, which the supervisor drains at install so it
  is not mistaken for a signal.

## ADR-004: Process model
- **Decision.**
  1. Every run executes under a **supervisor**:
     - **CLI.** The CLI process becomes the supervisor.
     - **MCP and detached runs.** fasttest re-execs `fasttest __supervise <run_dir>`. The supervisor:
       - sets the parent-death signal to SIGTERM on itself and re-checks `getppid()` to close the race
       - marks itself subreaper (Linux)
  2. The child gets `process_group(0)` and `stdin = /dev/null`. A child that inherits the MCP stdin would eat JSON-RPC frames, and a background group reading the TTY hangs on SIGTTIN.
  3. **stdout and stderr go straight to files** (`runs/<id>/stdout|stderr`), opened O_APPEND with mode 0600. There are no pipes. Raw output therefore survives if fasttest is SIGKILLed, a grandchild holding the write end cannot hang a reader, and no backpressure deadlock is possible.
  4. **Wait.**
     - `pidfd_open` + `poll`, which is free of PID reuse.
     - Fallback (macOS, old kernels): `try_wait` every 50 ms, and `try_wait()` again immediately before every signal (B L7).
  5. **Escalation.** SIGINT, then a 2 s grace, then SIGTERM, then 2 s, then SIGKILL, all sent to the process group. SIGINT first lets pytest and nextest flush their partial reports. The grace periods are configurable.
  6. **Orphan sweep** (Linux subreaper; A2 L-H5).
     - **Automatic** only after timeout, cancel, output limit or abnormal termination.
     - **After a clean exit** fasttest only counts leftovers and warns `orphans_remaining`. Build daemons (sccache, Gradle, Bazel) survive. `--sweep-orphans` kills them too.
     - **PID-reuse check.** For each PID: `pidfd_open`, **then** read `/proc/<pid>/stat` and require `ppid == getpid()` and the recorded starttime, then `pidfd_send_signal`. The pidfd pins the process, so the check cannot race. Without pidfd there is no sweep, only the warning.
     - Killed PIDs are reported as `orphans_killed`.
  7. **Opt-in `--isolate=cgroup`.** Runs under `systemd-run --user --scope` and kills via `cgroup.kill`. This is the only kill-everything guarantee.
  8. **Progress.** A tail reader polls file sizes every 250 ms and keeps a partial-line carry buffer (B A8). Its counts are **approximate and progress-only**. The authoritative parse runs once over the finished files (B L17).
  9. **Inner timeouts.** Runner timeouts are injected at `wall - 15s`:
     - go `-timeout`
     - pytest `-o faulthandler_timeout`
     - nextest `slow-timeout`

     A hang then reports where it hung.
  10. **Output cap (A2 L-B2).** The supervisor loop checks `stdout_bytes + stderr_bytes` every 250 ms. Past `max_raw_bytes` (default 64 MiB combined) it runs the normal escalation with verdict `OutputLimit`. A `statvfs` guard does the same when free space on the state volume falls below 1 GiB. The overshoot is at most one poll interval of output and is recorded. The same code runs in CLI and supervisor modes. Artifacts the tests write are never capped.
     **Post-exit recheck (VAL-EXEC-008, 2026-12-10).** The 250 ms poll alone did not bound the cap: a child that wrote a whole burst and exited inside one poll window was never capped (a 200 MB unbuffered writer recorded as a clean pass, 3x the default and 90x a 2 MiB override), and a child that outlived the poll kept writing through the escalation grace. The supervisor therefore re-checks the combined size once after the child is gone and before the service parses: past the cap with no escalation reason yet, it synthesises `OutputLimit` (`output_limit_after_exit`, no signal — the child already exited); in both shapes it records the true overshoot (measured against the dead child's files) and truncates the raw files back to the cap. Additive: the service surfaces `data.raw.limit {reason, cap_bytes, overshoot_bytes, truncated, after_exit}` on the run envelope (CLI and MCP) and stores it in `meta.json` as `raw_limit`; `schema_version` stays 1.
     **Evidence preservation & never-silent cuts (VAL-EXEC-004/008, amended 2026-12-10).** Truncation preserves evidence instead of keeping only stdout prefixes: `allocate_stream_budgets` reserves a guaranteed 25% stderr floor (`(cap / 4).max(1)` for `cap >= 2`, with two-pass water-filling so unused budget flows to the other stream) so a stdout flood never zeroes a stderr-only diagnosis; `truncate_stream_head_tail` retains `keep / 2` head + `keep - head` tail in-place in 64 KiB chunks (0600 and non-UTF-8 byte fidelity intact) so SIGINT/cancel flush markers and final crash tails survive. Every cut across all exit reasons (`MaxRawBytes`, `Timeout`, `Cancelled`, `LowDisk`) records pre-truncation `overshoot_bytes`, persists `raw_limit` in `meta.json` (and `data.raw.limit` on the envelope / `raw.limit` on `export`), and emits the `output_truncated` warning (reconstructed from `meta.raw_limit.truncated` on detached reads) without reclassifying verdicts.
- **Trade-off.** stdout and stderr lose their exact interleaving. Structured adapters do not need it, and text parsers parse each stream on its own.
- **Reconsider when.** Windows support arrives (Job Objects; ADR-019).
- **P2 note (2026-12-09).** The `__supervise` process spawned by the
  MCP server deliberately does **not** set the parent-death signal,
  and the spawner puts it in its own process group instead
  (`fasttest_exec::prepare_supervisor_session`, subreaper only):
  CONTRACTS §3 requires detached runs to survive `fasttest mcp`
  shutdown, which PDEATHSIG would defeat. `prepare_detached_supervisor`
  remains for callers that do want parent-death cleanup. Signal
  wakeups still use the signal-hook self-pipe; `register()`'s
  zero-length probe datagram is drained at install
  (`SignalSource::install`) so registration never cancels a run,
  and `set_child_subreaper(Some(getpid()))` is used throughout
  (`None` would clear the attribute, ADR-003 probe).

## ADR-005: Flag injection tiers (resolves old Q1)
1. **Argv rewrite** only when argv *is* the runner (`Detection::Exact`): `pytest`, `python -m pytest`, `uv run pytest`, `cargo test`, `cargo nextest run`, `igl test|check|build|clippy` (A2 L-H1), `go test`, `vitest` / `vitest run` (bare `vitest` gets `--run`, never watch mode), `jest`, `tsc`, `mvn test`.
2. **Env or tool-config injection** for wrappers such as `npm test`, `make` or a script:
   - pytest: `PYTEST_ADDOPTS` (O E12)
   - go: `GOFLAGS=-json` (O E15)
   - nextest: `--tool-config-file fasttest:<file>` with `[store] dir` and a `fasttest` profile (O E4)
   - Maven and Gradle: report discovery by mtime ≥ run start
3. **Text fallback** at `confidence: low`.

Collision rule: if the user already passes an output flag (`--junitxml`, `--reporter`, `--outputFile`, `--message-format`), fasttest never overrides it. The check also reads `addopts` in `pyproject.toml`, `pytest.ini`, `tox.ini` and `setup.cfg` (A2 L-H3). It reads the user's artifact if that resolves inside the root. Otherwise it drops to tier 3.

User-supplied args are checked against a per-adapter **output-flag list**, so artifacts cannot be written outside the run dir (B L5).

`fasttest run --explain` prints the plan and spawns nothing.

## ADR-006: Fingerprints `fp1`: strict, stable and cluster (supersedes old D4)
- **Problem.** Masking numbers and strings merges distinct failures, which violates a hard constraint (B L1, A2; O §8.2).
- **Definitions:**
  ```
  VOLATILE = ANSI | UUID | ISO-8601/epoch timestamps | durations | thread ids "thread '…' (N)" | goroutine N | pid=N
           | host:port ephemeral | temp dirs (/tmp/…, pytest-of-*/pytest-N, /var/folders/…) | repo-absolute prefix
           | hex ≥6 ONLY in address context ("at 0x…", "0x… in", backtrace frame addresses)
  LITERALS = VOLATILE + all numbers + quoted strings + all hex
  site     = innermost user frame (crash site); else the test's own location; else (file of test, test name)
  fp_strict = sha256("fp1\0" origin \0 kind \0 error_type \0 site.file:site.line \0 mask(message[..8 KiB], VOLATILE))
  fp_stable = sha256("fp1\0" origin \0 kind \0 error_type \0 site.file \0 site.symbol_or_test_id \0 mask(first_line, LITERALS))
  cluster   = (origin, kind, site.file:site.line, mask(first_line, LITERALS))
  discriminant = mask(first_line, LITERALS); if first_line is boilerplate (Rust "assertion `left == right` failed",
                 pytest "assert …" rewrites) the first non-boilerplate line is appended, capped at 200 B (A2 L-H4)
  ```
  `fp_stable` uses `discriminant` in place of `mask(first_line, LITERALS)`.
- **Site fallback (A2 L-H4).** When there is neither a user frame nor a test, `site` is the non-empty scope (crate, package or target) plus the origin. It is never empty, so two frameless crashes in different packages never share a group. A test whose own `file` is empty (nextest records a frameless abort with `classname` only) takes the same package-scope fallback *before* fingerprinting (ADR-029).
- **Group = `fp_strict`.** It covers the *full* message up to 8 KiB, so `assert_eq!` left/right values on later lines keep failures apart.
- **Cluster** is a presentation hint and **never merges**. JSON keeps a flat `groups[]`; each group carries `cluster_id` and `cluster_size`. Every `fp_strict` group stays addressable and counted. Text output may indent siblings under the first (A2 L-H4).
- **`fp_stable`** carries no line number, so it is suitable for history. History lookups key on `(fp_stable, test_id)` (B L22).
- **Compiler diagnostics:** `fp_strict = sha256(fp1, origin=build, code, file:line:col, mask(message, VOLATILE))`.
- Fingerprint inputs are stored, so a collision can be shown. There is no rehash rule: SHA-256 collisions are not a design case, and rehashing would make ids depend on insertion order (A2 L-H4).
- Over-splitting is the safe failure direction.
- **Proof obligations** (proptest):
  - `fp_strict` is invariant under VOLATILE rewrites and changes under LITERAL rewrites
  - `cluster` is invariant under LITERAL rewrites
- Version bump rule: any change to the masks writes `fp2` and never rewrites `fp1` rows.

## ADR-007: Scope, verification and `verified`
- **Scopes:**
  - `full`: the user's suite, unchanged
  - `affected`: a selection (ADR-009)
  - `rerun`: the exact failed TestIds
  - `filtered`: the user passed their own filters
  - `wrap`: an arbitrary command, parsed heuristically
- **Invariant V1.** `verified = true` iff **all** of these hold:
  - `scope == full`
  - `verdict == passed`
  - every outcome-bearing field has evidence ≥ `parsed` (evidence is tracked **per field**: outcome, message, frames, location; the run value is the minimum; B L13)
  - `exit_agreement == agrees` (computed by the adapter from a per-framework exit policy, e.g. cargo 101 and nextest 100, and passed into the pure `RunStatus::derive`; B L14)
  - for `InvocationKind::Test`, `tests_run > 0`
  - for Build and Lint, zero error-severity diagnostics
  - **coverage complete (A2 L-B4):** no known-skipped test class. nextest does not run doctests; when `cargo metadata` shows a target with `doctest: true`, `verify` runs a second phase `cargo test --doc` (or `igl test --doc`) and merges it. A plain `run` with nextest instead warns `doctests_not_run` and sets `verified = false`. `--no-doctests` waives this explicitly.
  - no reporter plugin was loaded (ADR-017)
- `fasttest verify` is shorthand for "full scope, fail unless verified". A plain full `run` **can** also be verified. This removes the contradiction in the draft (B L3).
- `fasttest status` answers "is the current tree verified green?". The answer is yes only when a verified run exists at the current `tree_hash` (ADR-009). With `--suite`/`--runner` it checks that scope. Without them, in a repo with several configured suites, **every** suite must be verified (A2 L-M2).

## ADR-008: Exit codes, with precedence
| Code | Meaning |
|---|---|
| 0 | verified pass (V1) |
| 1 | failures: tests, build/lint errors, crash or contradiction (see below) |
| 2 | usage or config error |
| 3 | infra or tool error: spawn failed, runner aborted with no results (e.g. pytest collection abort, Go work-dir error; O E11, E16) |
| 4 | timeout, interrupt, or output limit |
| 5 | unverifiable: exit 0 but unparsed, zero tests, or missing artifact |
| 6 | fasttest internal error (panic, store or invariant failure); raw output is preserved |
| 7 | **unverified pass**: a passing `affected`, `rerun`, `filtered` or `wrap` scope, or heuristic evidence |

- Precedence: `2 > 6 > 3 > 4 > 1 > 5 > 7 > 0`.
- Contradiction rules:
  - The child exits non-zero but no failures were parsed: exit 1, plus a synthetic group `nonzero_exit_without_parsed_failures` holding the stderr tail.
  - The child exits 0 but failures were parsed: exit 1.
  - The child was killed by a signal we did not send: exit 1, with a `crash` group and an "possible OOM" hint.
- `PassedWithFlaky` (runner retries hid a failure) gives **exit 1 by default**. `--flaky pass` makes it exit 0 (B A12). `verified` stays `false` for `PassedWithFlaky` regardless of the exit code: a hidden failure means the verdict is not `Passed`, so V1 never holds (R4-G4/G6).
- **Why code 7.** Agents that read only exit codes must not mistake a subset pass for green (hard constraint 3). CI scripts run full scope and never see 7.
- **`--allow-unverified` (A2 L-M6).** For human shell use, `run` and `rerun` may return 0 instead of 7. The JSON still says `verified: false`. `verify` and `status` do not accept the flag.

## ADR-009: Test selection (supersedes old D5)
- There are three features: `rerun`, `affected` and `full` (O §10.1). `pytest --lf` is *rerun*, not *affected*.
- **Rerun.** Built from fasttest's own DB: the exact TestIds through `Adapter::rerun`. If the argv would exceed 128 KiB, fasttest uses the runner's arg-file or filter-file. If neither exists, it runs the full suite and prints the reason.
- **Change set.** Diff against the **baseline tree**: the tree hash of the last verified run for this `scope_key`.
- **Tree hash (A2 L-B1, B-H3).** fasttest never runs `git add`, `git write-tree`, or anything that applies repo filters, and never writes inside `.git/`:
  1. List files with `git ls-files --cached --others --exclude-standard -z`. This runs no `clean`/`smudge` filters and handles worktrees and submodules.
  2. For each path, hash `(rel_path, mode, symlink target or sha256(content))` in Rust. Per-file digests are cached by that file's own `(mtime_ns, ctime_ns, size, inode)`, never by `.git/index` stat.
  3. `tree_hash` = sha256 over the sorted entries.
  4. The run's **manifest** (`path → digest`) is stored in `fasttest-store`. The baseline is the manifest of the last verified run for the `scope_key`; the change set is a manifest diff, so it works in read-only repos and needs no git refs.
  5. The work is time-boxed to 2 s. Past that, run full with reason `tree_hash_timeout`.
- **`scope_key`** = sha256 of:
  - the root-relative cwd
  - the normalized argv, with verbosity flags and user test filters removed (A2 L-M2)
  - the adapter
  - the env fingerprint: an explicit allowlist (`PATH` toolchain dirs, `PYTHONPATH`, `NODE_OPTIONS`, `RUSTFLAGS`, `GOFLAGS`, `CARGO_*`, `VIRTUAL_ENV`, plus a configurable list)
  - tool versions

  (B A10, L22)
- **Selectors:**
  - Rust: graph tier. Crates that own the changed files, plus their **workspace reverse-dependency closure**, passed as `-p` or as nextest `rdeps()`.
  - Go: graph tier. `go list -deps -test -json` reverse closure.
  - vitest and jest: native tier, via `related` / `--findRelatedTests`.
  - pytest: **no selector until P7**. Coverage tier, opt-in `--select=coverage` only, never the default (B L9).
- **Full-suite triggers:**
  - lockfiles, toolchain files, CI and env files
  - build scripts (`build.rs`), proc-macro crates, `include_*!` / `//go:embed` targets
  - config (`vitest.config.*`, `tsconfig*`, `conftest.py`, `pytest.ini` / `pyproject` `[tool.pytest]`)
  - deletes and renames
  - more than 30 % of tracked source files changed
  - unmapped files, and `always_full_globs`
  - no baseline, not a git repo, or the baseline tree is missing
  - previous full-run evidence below `parsed`
- Every `Full` result carries machine-readable `reasons[]`. **Never** run a subset when uncertain.
- **Composite strategy** (P6, `--strategy failed-first`): rerun, then affected, then full, in one run whose final scope is `full`.

## ADR-010: Storage location, IDs, concurrency (resolves old Q7)
- **State dir (A2 L-H6; supersedes the in-repo default).** Default `${XDG_STATE_HOME:-~/.local/state}/fasttest/workspaces/<sha256(realpath root)[..16]>/`. `workspace.json` records `root_path` and `git_common_dir`.
  - Override: `--state-dir` or `FASTTEST_STATE_DIR`.
  - In-repo opt-in: if the user created `<root>/.fasttest/`, it is used, and fasttest writes `.fasttest/.gitignore` containing `*`.
  - Why not in-repo by default: raw logs are unredacted, and an in-repo dir leaks into `docker build .` contexts and tarballs, is wiped by `git clean -fdx`, and triggers file watchers.
  - Never `$XDG_CACHE_HOME`: history and baselines are state, not cache.
  - Sandbox fallback: if the XDG dir is not writable (agent sandboxes that allow writes only inside the repo), fasttest uses `<root>/.fasttest/` and warns `state_in_repo`.
  - Directory mode 0700, file mode 0600. Symlinked state dirs are refused.
- Each worktree has its own workspace (its realpath differs). Sharing `test_stats` across worktrees through `git_common_dir` is a P8 option.
- `run_id` is a ULID string: collision-resistant, sortable, and safe to rebuild with no counter (B A5, L25). There is still a `UNIQUE` constraint, with retry.
- CLI references:
  - runs: a unique prefix of at least 6 characters, or `last`
  - groups: `<run_prefix>:<fp_strict 12 hex>`. Index refs from `failures` are ephemeral and never persisted (B L15).
- SQLite runs with WAL, `synchronous=NORMAL`, `busy_timeout=5000`, `foreign_keys=ON` and STRICT tables. A run row with status `running` is inserted **before spawn**. A later start finds stale `running` rows whose supervisor pid is dead and marks them `abandoned`.
- Implementation notes (P0 store, clarifying not amending): group refs are emitted with a 12-char run prefix (contract minimum is 6; back-to-back ULIDs share a 6-char timestamp-bucket prefix for minutes, which would make refs ambiguous). `RunStatus` is rebuilt from the stored verdict/verified/exit columns by synthesizing the minimal `DeriveInput` and re-running `derive` (fabricated triples are rejected); `meta.json` additionally persists the exact `DeriveInput`, which is authoritative for `reindex`. `fasttest-store` depends on the pre-approved `ulid`/`sha2`/`serde_json` for ids, workspace hashing and meta.json, beside `rusqlite`.

## ADR-011: Retention and GC (resolves old Q4; qualifies old D7)
- Defaults: 100 runs **or** 1 GiB raw, whichever comes first. The disk on this machine is tight [H] (R4-F1; the only recorded measurement is the brief's free-disk figure, not a `bench.md` entry). With `max_raw_bytes = 64MiB` combined, at least 16 maximal runs fit (A2 L-M3).
- If pinned runs alone exceed the budget, GC deletes nothing pinned and warns `retention_pinned_exceeds_budget`.
- Pinned runs: baselines, the latest failing run per `scope_key`, and runs that hold an active **reader lease**.
- GC:
  - Takes `std::fs::File::lock` on `<state_dir>/gc.lock` (exclusive; `<state_dir>` is the resolved state dir of ADR-010, see ARCHITECTURE §7 — never a path inside the repo by default) (R4-C3/G16).
  - Renames each run dir to `.trash/<id>` and only then deletes it, so GC can resume after an interruption.
  - Marks rows `raw_pruned=1` (B L11, L12).
- A pruned run returns `error.code = "raw_pruned"`, never empty bytes.
- `results` older than the newest 1000 runs fold into `test_stats`. `history` responses include `history_depth` and `aggregated` (B A11).
- "Raw output always recoverable" is restated as **recoverable within retention**.

## ADR-012: MCP surface and trust boundary
- Tools:
  - `run_tests`
  - `get_run_status`
  - `get_failures`
  - `get_failure_detail` (occurrences paginated; B L10, A3)
  - `read_raw` (redacted)
  - `rerun_failed`
  - `plan_tests`
  - `test_history`
  - `cancel_run` (A2 L-H8)
- **`run_tests.verify: bool`** runs full scope with V1 gating, like CLI `verify`.
- **Concurrency.** At most `max_active_runs` (default 1) active runs per workspace; another request gets `error.code = "run_limit"` with the active `run_id`.
- **Deadline-then-detach.** `run_tests` and `rerun_failed` take `detach?`. A server-side soft deadline (default 50 s) returns `{run_id, status:"running"}` while the supervisor keeps going. `get_run_status{run_id, wait_s≤50}` long-polls.
- **No arbitrary commands over MCP.** `run_tests` accepts:
  - a `suite` name defined in `fasttest.toml`, **or**
  - a detected runner intent plus `args[]`, checked against a **per-adapter allowlist** of selection, filter and verbosity flags (A2 L-B3). Every other flag, in `--f v` and `--f=v` form, is `command_not_allowed`. Positional paths must resolve inside the root. Examples that are rejected: go `-exec`/`-toolexec`, cargo `--config`, pytest `-p`/`-o`/`-c`/`--rootdir`, vitest `--globalSetup`/`--setupFiles`/`--config`, nextest `--config-file`/`--tool-config-file`, maven `-D…`.

  Ad-hoc argv (`wrap`) is CLI-only. Package-runner primitives (`npx`, `uv run`, `go run`, `npm exec`) are never auto-allowed (B A1).
- **Repo config is untrusted (A2 L-B3).** `[suites.*]` from a committed `fasttest.toml` run over MCP only after a human runs `fasttest trust`, which stores sha256 of the file in the user's state dir. A changed file needs trust again. `argv[0]` must be a registered runner, never a shell or package runner. User-global config (`~/.config/fasttest/config.toml`) is trusted.
- **Annotations.** `run_tests`, `rerun_failed` and `cancel_run`: `openWorldHint=true`, `destructiveHint` unset. Tests are project code and fasttest does not sandbox them.
- **Redaction (A2 L-H8)** applies to every derived surface: summary, `failures`, `detail` (message, snippet, `fingerprint_inputs`), `history` and MCP `read_raw`. `read_raw` redacts a window widened to line boundaries plus 512 B each side, then slices, so a secret split across two requests is still caught. The raw bytes on disk are verbatim. Only the CLI can use `--unredacted` (B L5).
- `next[]` holds structured hints `{tool|command, args}`, rendered per surface.
- `structuredContent` is byte-identical to the CLI `--json` output. `tools/list` must stay within 5 KB, measured by a golden (A2 L-L1).
- **Cancel race.** When `notifications/cancelled` arrives, the server sends no response for that request id, even one already queued.

## ADR-013: Unified diagnostics model (resolves old Q2)
- One `Group` model with `origin ∈ {build, lint, test, collection, crash, harness}`. A single ranking and budget pass ranks build errors before test failures.
- `InvocationKind ∈ {Test, Build, Lint}` defines the success rule (ADR-007).

## ADR-014: Snippets are stored with a content hash
- At finalization, fasttest stores snippets for the top 50 ranked groups only; others are read on demand (A2 L-M5). A stored snippet is the text (±5 lines, at most 2 KiB) plus the sha256 of that region. A deleted or shortened file renders the stored text with `changed_since_run: true`. At render time it re-hashes the current region. On mismatch it shows the stored text with `changed_since_run: true` (B L19).
- Snippet reads:
  - require canonicalize, an inside-root check, a regular file of at most 2 MiB, and lossy UTF-8
  - convert pytest xunit1 0-based lines to 1-based (O E9)

## ADR-015: Budgeted summary
- Every summary always carries:
  - envelope, status, scope, verified, counts
  - raw paths, `truncated`, `next`
- Each group then renders at one of three levels:
  - **L0:** `ref`, kind, count
  - **L1:** adds a message of at most 100 B and the site
  - **L2:** message up to 240 B, a 3-line snippet, and at most 3 tests plus "+N"
- Filling:
  1. Reserve the envelope first (`summary_max_bytes ≥ 1024` is enforced). Pass 1 adds groups at L0 in rank order **only while** the measured size stays within budget; the rest count in `truncated` (A2 L-M4).
  2. Pass 2 upgrades groups, sizing each with an **exact** `serde_json::to_vec` measurement (B L23).
- Invariant: `sum(counts rendered) + truncated == totals`.
- Golden tests use 1, 10 and 10 000 groups.

## ADR-016: Optional intelligence stays off the critical path
- `LineSelector` trait with `Deterministic` and `TrimSidecar` implementations, so there are two from day one.
- `RankHint` (external process, JSON over stdio).
- Both are opt-in by CLI flag or user-global config, **never** by repo `fasttest.toml` (A2 L-M7). They receive **redacted** input and can only reorder or select. They can never drop, merge or relabel groups or change the verdict.
- Sidecar contract: JSON over stdio, 2 s timeout, 1 MiB output cap. The result is post-validated as a permutation or subset of the input ids. Any failure falls back to `Deterministic` with a warning.
- `trim-2` is a GBDT, which counts as ML. It is reached only through a separately built `fasttest-trim` Go sidecar that imports `trim-2/` through a `replace` directive. `trim-2/` stays untouched and its checksum guard holds. It is **not ported**: about 6k lines plus a parity file would make a permanently drifting port for an optional feature.
- No OpenAI-compatible or OpenCode provider is used by the product. They were used only for design review. Keys are never read by fasttest.

## ADR-017: Reporter plugins (P5)
- pytest plugin: `fasttest_reporter`, loaded through `PYTEST_ADDOPTS=-p fasttest_reporter`, with the plugin dir **appended** to `PYTHONPATH` so it cannot shadow repo modules (B A14). It writes JSONL with O_APPEND, which is xdist-safe. Its records include a `hello` record, `reprcrash`, the collected count and the phase.
- vitest/jest reporter module: added alongside the default reporter.
- If the `hello` record is missing, fall back to JUnit.
- **Opt-in only (A2 L-H7).** Plugins load only with `--plugin`. `verify` never loads them, so the suite runs unmodified. They are skipped when `PYTHONSAFEPATH`, `-I` or `-E` is in effect. A plugin import failure retries once without the plugin.

## ADR-018: Caching and distribution
- No cross-run result caching in core (old D6 kept).
- A hermetic content-addressed cache is a P9 research item, only for adapters that can prove their inputs (nextest archives, Bazel). Cache hits render `cached` and never satisfy V1 without `--trust-cache`.
- **No own distributed execution or remote cache service.** Delegate to nextest `--partition`, pytest-xdist and Bazel RBE.
- Why: our verification guarantee depends on observing execution, and building a remote executor duplicates mature tools.

## ADR-019: Platforms
- Linux is fully supported.
- macOS: best-effort. Process groups work. There is no subreaper and no cgroup, so `orphans` is reported as `unknown`. `doctor` states this.
- Windows: not before P9. Job Objects slot into `fasttest-exec`.

## ADR-020: Config (resolves part of old Q3)
- An optional committed `fasttest.toml`.
- Unknown keys are an error, except keys prefixed `x_`.
- Env mapping is `FASTTEST_<SECTION>_<KEY>`, with every key documented in CONTRACTS.
- Precedence: CLI > env > file > default.

## ADR-021: Runner-specific capture rules (from the Reviewer A R1 probes)

Reviewer A ran these probes on this host. The lead re-verifies each one in P1 fixture capture.

- **cargo test ordering.** Plain `cargo test` prints `Running unittests <target>` on stderr and the libtest blocks on stdout. Separate files lose which crate a test belongs to. Fix: the adapter sets `CommandSpec.merge_streams = true`, so one file receives both fds and order is kept. Raw stays byte-exact; it is just one stream. Other adapters keep the streams separate.
- **igl test.** `igl test --message-format=json` emits `test-suite-finished` events with a status for each test. This makes it the preferred structured source for Rust when `igl` is the runner. The fallback order is:
  1. igl JSON
  2. nextest JUnit
  3. libtest text
- **pytest:**
  - Always inject `-o junit_family=xunit1`; the default xunit2 has no `file`/`line` (A2 L-H3).
  - On SIGINT pytest exits 2, the same as a usage error, and writes a nameless `<testcase/>`. The supervisor's own signal state decides between `Interrupted` and a usage error; nameless test cases are ignored.
  - `faulthandler_timeout` only dumps stacks. It never ends the run; the wall timeout does.
  - A second `--junitxml` suppresses the user's file, so the ADR-005 collision rule applies.
  - JUnit `classname` is not a node id. Rerun ids come instead from the `-rfE` short summary (`FAILED path::id`), which is always injected. From P5 they come from the reporter plugin. (P5 amendment: the injected summary flag is `-rfExX`; the added XFAIL/XPASS lines let the parser remap JUnit `<skipped>` xfail cases onto XFailed outcomes, keeping JUnit-fallback counts identical to the plugin path per VAL-PLUGIN-001.)
  - JUnit is absent after a timeout or kill. The text parser then supplies partial results, marked `evidence: parsed`, and the verdict stays `Timeout`.
  - Exit 5 means `NoTests`.
  - Usage errors exit **4** on pytest 9.1.1 (live-verified 2026-12, P1 adapter pass), not 2 as the earlier probe wording implied. The parser maps exit 4 with no parsed results to `InfraError`; exit 2 remains ambiguous with SIGINT and is disambiguated by the supervisor's own signal state (see the SIGINT bullet above).
- **vitest 5.** `--reporter=json` without `--outputFile` writes `.vitest/json/output.json` into the repo, so `--outputFile=<run_dir>/…` is always given. A suite-level error appears as an empty `assertionResults` together with `status: failed`, which is parsed as origin `Collection`.
- **nextest.** Full exit policy: 0 pass, 4 `NoTests`, 100 test failure, 101 build failure, 102 setup error, 105 interrupted. Doctests are not run; see V1 (ADR-007). fasttest never forces `--profile`: the generated tool-config adds `junit` to the active profile (A2 L-H3).
- **nextest retries are a failure signal, never a clean pass** (VAL-CORE-007, false-green stop rule; 2026-12-10 fix). With `retries > 0` in `.config/nextest.toml`, nextest writes each failed earlier attempt as `<flakyFailure>`/`<flakyError>` under a testcase whose final outcome is `Passed`, and the run exits 0. The shared JUnit parser parses those elements (and self-closing forms) into `JunitOutcome::flaky`: the record stays `Passed`, the count is folded into `TestTotals::flaky`, and `ExitPolicy::assess` maps a clean test exit with hidden retries to `PassedWithFlaky` (exit 1 by default, 0 only under `--flaky pass`, never `verified`). A real failure or timeout still outranks flakiness. The text fallback maps nextest's `FLAKY` progress line the same way. `<rerunFailure>`/`<rerunError>` follow a real `<failure>`/`<error>` and are not flaky. The `verify` doctest merge preserves `PassedWithFlaky`.
- **vitest stdout.** Inject `--reporter=default --reporter=json --outputFile=…`, so the text stream exists for progress and for the fallback after a timeout (A2 L-H3).
- **cargo test duplicates.** When two crates hold the same test name and the merged stream is ambiguous, location evidence drops to `heuristic` and V1 fails; nextest or igl is suggested (A2 L-H2).
- **go.** A subtest's panic stack is printed under its parent. The parser attaches it to the failing child and suppresses the duplicate failure on the parent.
- **tsc.** Indented continuation lines are joined onto the preceding diagnostic. The binary is searched upward from cwd to the root in `node_modules/.bin`, then `PATH`. `npx` is never used.
- **doctest paths.** In edition 2024, `/tmp/rustdoctest*/doctest_bundle_2024.rs` paths are mapped back to the source file using the `src/x.rs - item (line N)` header.
- **Idle timeout.** `--idle-timeout <dur>` is off by default. The tail reader watches file growth and kills the run on no output, with verdict `Timeout{kind: idle}`.
- **`--allow-empty`.** Makes `NoTests` an acceptable pass for test invocations, with exit 7, never 0.
- **Signals.** SIGPIPE is ignored, so a broken pipe surfaces as EPIPE. A second Ctrl-C escalates straight to SIGKILL.

## ADR-022: Output sanitization against prompt injection
- Untrusted strings in summaries are always JSON string values. They are never interpolated into instruction prose.
- **Removed:**
  - ANSI
  - `\r`
  - NUL
  - BiDi controls `U+202A–202E` and `U+2066–2069`
  - zero-width characters
- **Escaped:** other C0 controls.
- MCP tool descriptions state that `message`, `snippet` and `raw` fields are untrusted program output.
- MCP `isError` is true only for exit codes 2, 3 and 6, and for tool-level errors. Test failures are normal results.

## ADR-023: Dual build-path baseline, toolchain pinning, CI cache, native test parallelism

- **Baseline (Neon-corrected, verified 2026-12-10):** two distinct build
  paths. Local `igl` (verify.sh) invokes rustc directly, links with
  built-in `hyprlnk`, caches in `~/.igel/cas`, and compiles dependencies
  with line-tables-only debuginfo. CI uses plain `cargo` (rust-lld).
  Neither path is a wrapper of the other; tuning one does not tune the
  other. Measurements: `docs/verification/bench.md` 2026-12-10 entry.
- **Toolchain pin:** `rustc`/`cargo` 1.98.1 is pinned in
  `rust-toolchain.toml` and in CI (`dtolnay/rust-toolchain` with
  `toolchain: "1.98.1"`, plus a version assertion step) instead of
  floating `@stable`. All CI actions are pinned to full 40-char commit
  SHAs (checkout v4, rust-toolchain master, Swatinem/rust-cache v2.9.3).
- **CI cache:** `Swatinem/rust-cache` v2.9.3 (SHA-pinned) caches the
  cargo registry/target on ephemeral runners; LGPL-3.0 applies to the
  action only (CI-only, not shipped). Fallback if objected to: stock
  `actions/cache`. `CARGO_INCREMENTAL=0` in CI, and
  `[profile.dev.package."*"] debug = "line-tables-only"` in the
  workspace manifest mirrors igl's dependency debuginfo on the cargo
  path.
- **CAS isolation caveat:** on igl 2027.0.0, `--config cas.dir=…` /
  `cas.enabled=false` per-run overrides are *not* effective (verified:
  override dir never created, global CAS serves). Cold measurements
  must use a project `Igel.toml` `cas.dir` (or accept warm-CAS labels).
- **Test parallelism:** `scripts/verify.sh` runs
  `igl test --test-jobs 4` (measured serial ~39 s vs jobs4 median
  17.53 s over repeated full-suite passes incl. exec/store/
  cli_contract). `--schedule tests` and `--test-jobs 12` were not
  adopted (no meaningful further gain; schedule changes intra-binary
  process sharing). `build.feature-unification=workspace` showed no
  measured win at 4 crates and is deferred.
- **External tools gate:** no mold/sccache/wild/zccache/Buck2/Bazel/
  Blaze/huacnlee-cargo. Adoption requires timings proving link ≥15%
  and ≥2 s; the 2026-12-10 baseline does not meet it (cold critical
  path is dominated by the libsqlite3-sys C build script; igl traces
  have no separate link phase and incremental relink totals ~1.1 s).

## ADR-024: P7 coverage tier deferred (bench-gated justify-or-defer)
- **Decision:** the `--select=coverage` subset tier is **not shipped**.
  The flag exists on `run`/`plan` (CLI only, never MCP, never the
  default, no repo-config key) as an explicitly deferred opt-in:
  every coverage request resolves to Full with machine-readable
  reason `coverage_tier_deferred`, runs the full suite, and reads
  no coverage map — stale, missing and current maps are equally
  untrusted, so a stale map trivially forces Full (VAL-COVISO-001..003,
  deferral branch). Additive optional flag; `schema_version`
  unchanged (no envelope field added or changed).
- **Measurement** (`docs/verification/bench.md` 2026-12-10 entry,
  harness `benches/coverage/`): on a 15-test pytest corpus with 9
  seeded one-line breakages, a coverage-context prototype reached
  breakage recall 9/9 (two hazards only via forced-Full rules) and
  subset aggregate precision 9/13 = 0.69 (worst case 0.25 on a
  shared branch line), at 1.60x map-capture overhead. On Rust,
  `igl coverage` aggregate output carries no per-test→line
  attribution in one pass; attribution needs one filtered coverage
  run per test (probe measured on a 2-test crate).
- **Why defer despite toy-corpus recall 1.0:** (1) per-test contexts
  require pytest-cov (`--cov-context=test`), a per-repo dependency
  absent from this environment's Python — the tier would be inert
  or Full on repos without it; (2) the map would be coverage.py's
  internal SQLite format (a versioned schema owned by another
  tool) or would force fasttest to capture maps itself with an
  extra instrumented full run and ADR-021 argv/env injection
  collisions; (3) recall 9/9 on a 15-test toy where every line is
  asserted does not transfer — the toy already needed two
  forced-Full rules (import-time lines, deleted lines), and
  subprocess/uncovered-line/shared-state hazards remain unmeasured,
  while ADR-009 forbids skipping on doubt and the graph/native
  tiers hold 100% recall structurally; (4) Rust capture is
  O(tests) filtered runs with no one-pass attribution.
- **Revisit when:** a maintained per-test coverage export fasttest
  can read without parsing coverage.py's database exists; recall
  is measured on ≥2 non-toy corpora including subprocess,
  uncovered-line and shared-state hazards with the forced-Full
  rules enumerated; and Rust per-test capture cost is measured on
  a mid-size crate. Until then `--select=coverage` stays Full-only.

## ADR-025: P8 cgroup isolation shipped (opt-in, Linux, systemd-run scope)
- **Decision:** `--isolate=cgroup` is **shipped** as an opt-in Linux
  flag (CLI `run`/`verify` RUNTIME; never MCP, never the default,
  no config key — CLI-only per CONTRACTS §4). The supervisor spawns
  the child via `systemd-run --user --quiet --scope
  --expand-environment=no --unit=fasttest-<unique>` with
  `MemoryMax=8G`, `MemorySwapMax=0`, `CPUQuota=400%` properties
  (exec-API overridable via `CommandSpec::cgroup_*`; no CLI surface
  for the limits). `systemd-run --scope` registers the scope and
  execs the command in place (same pid, cwd, stdio, process group),
  so the pidfd/poll/escalation machinery is unchanged; the INT ->
  TERM -> KILL ladder ends in `cgroup.kill` instead of plain group
  SIGKILL, and at every exit (clean included) anything still in the
  cgroup is killed via `cgroup.kill` before the subreaper sweep
  accounts survivors. Additive behaviour change to a flag already
  in CONTRACTS §1; `schema_version` unchanged; executes the
  ADR-004 item 7 choose (resolves OPEN U4).
- **Measurement** (`docs/verification/bench.md` 2026-12-10 entry,
  harness `benches/cgroup/measure.py`): median wall overhead
  0.3541 s vs 0.3439 s unisolated (+10 ms, +2.9%) on a 2-test pytest
  fixture (N=9, warmup 1), peak RSS identical (35,792 KiB);
  `memory.max=8589934592` / `cpu.max=400000 100000` read back inside
  the scope; a `setsid` escapee on a 5 s timeout was dead at
  binary exit and reported as `orphans_killed`; with `systemd-run`
  unreachable the run exits 3 `spawn_failed` naming systemd-run
  (VAL-COVISO-006). Limit enforcement probe: touching 512 MiB under
  `MemoryMax=64M` completed by swapping when `MemorySwapMax` was
  unset (anon pages reclaimed at the limit, no OOM), and was
  OOM-killed (exit 137) with `MemorySwapMax=0` — hence the shipped
  hard bound.
- **Preflight, never silent:** before spawn the supervisor requires
  Linux, a unified cgroup v2 hierarchy, `systemd-run` on the
  spec's effective PATH (a stripped PATH honestly fails), and a
  user bus (`DBUS_SESSION_BUS_ADDRESS`/`XDG_RUNTIME_DIR`, or a
  synthesised `/run/user/<uid>`). Failure is
  `IsolationUnavailable` -> exit 3 `spawn_failed`, the run is not
  started unisolated, and `doctor`'s `cgroup_isolation` check
  reports the same reason. Under `EnvDelta::clear` the launcher
  keeps only the bus variables (documented in `cgroup.rs`); the
  spec's set/remove otherwise apply to the launcher environment,
  which the exec'd child inherits.
- **macOS parity is stated, not faked (ADR-019):** no cgroup, no
  subreaper — `--isolate=cgroup` errors exit 3 on macOS, orphan
  accounting stays `orphans_unknown`, and `doctor`'s `platform`
  check names the limitation. (VAL-COVISO-005 macOS branch is
  code-pathed and `doctor`-surfaced; it cannot be executed on this
  Linux host.)
- **Follow-up (M4 scrutiny, capture failure is never silent):**
  the spawn-time `capture_cgroup_path` poll could miss a slow
  systemd registration, and a `None` result then silently
  disabled cgroup handling for the whole run (backstopped only
  by systemd teardown + the subreaper sweep). The supervisor now
  retries capture from its wait loop for a bounded 5 s window
  (arming the drop guard + membership snapshot on a late
  capture); systemd registration precedes exec, so a path not
  visible in that window never appears, and retrying for a
  30-min suite would only re-read `/proc` at the 1 ms isolated
  cadence. A still-uncaptured isolated run surfaces
  `cgroup_capture_failed` (new warning code, additive;
  `schema_version` unchanged, verdict/exit unchanged) via
  `ExecOutcome::cgroup_capture_failed`. Preflight failures stay
  exit 3 before spawn.
- **Revisit when:** a host class without systemd-user is targeted
  (direct cgroupfs containment would need delegated-subtree
  discovery), or the default limits (8G/400%) prove wrong for real
  suites — they are exec-API fields, so tuning needs no contract
  change.

## ADR-026: P9 ecosystem dispositions (bench-gated justify-or-defer)
- **JSONL sink shipped (VAL-ECO-001).** New CLI-only command
  `fasttest export [<run>|last] [--format jsonl] [--out <file>]`:
  one self-contained, redacted, `schema_version`-stamped JSON
  object per run (status/totals/tree hash/tests/groups with
  `fp_strict` refs), oldest first, from `meta.json` records.
  Redaction uses the same collector as every read surface
  (invoking-process env secrets + configured patterns, T3).
  Additive command; `schema_version` unchanged; no MCP tool.
- **Export projects the output-cap detail (2026-12-10).** The sink is
  the lossless projection of `meta.json` the contract promises, so a
  run the output cap ended now carries
  `raw{limit{reason,cap_bytes,overshoot_bytes,truncated,after_exit}}`
  — the same object the run envelope shows as `data.raw.limit`
  (ADR-004 item 10). Uncapped runs omit `raw` exactly as `meta.json`
  omits `raw_limit`. Additive and optional; `schema_version` stays 1;
  no new golden file (the P9 sink contract test pins the field).
- **OTLP sink deferred (VAL-ECO-002).** No collector exists on
  the measurement host (`otelcol` absent — measured, bench.md
  P9 entry), so there is nothing to validate a payload against,
  and OTLP/protobuf is outside the STANDARDS §2.4 pre-approved
  dependency set. JSONL carries the contracted fields.
  `--format otlp` exits 2 with this ADR cited; no partial sink.
  Revisit when a local collector exists to test against.
- **`fasttest-trim` sidecar + RankHint shipped (VAL-ECO-003).**
  `tools/fasttest-trim/` (Go, `replace trim2 => ../../trim-2`)
  scores redacted group texts with `trim2.Score` and returns an
  id order. Rust side: `--rank-hint <path>` or user-global
  `[run] sidecar` only (repo keys rejected `config_untrusted`,
  T1b; never MCP), 2 s timeout, 1 MiB cap, caller-side
  redaction, and core post-validation
  (`validate_rank_hint`: permutation/subset, no duplicates or
  invented ids) before any reorder. Any violation crashes back
  to deterministic order + `sidecar_failed`; verdict/groups/
  counts are never touched (ADR-016). Measured overhead:
  11 ms direct (100 synthetic items), +0.28 s end-to-end at 100
  real groups — opt-in only, no ranking-quality claim made.
  `trim-2/` untouched (checksum guard, VAL-ECO-004).
- **Hermetic cache deferred (VAL-ECO-005, ADR-018 kept).** Spike
  measured in bench.md P9 entry: repeat cost 3.572 s vs plan
  overhead 0.122 s on the pytest corpus, no adapter emitting an
  input-complete archive, and hits could never satisfy V1
  without a new `--trust-cache` contract. No caching ships.
- **Windows deferred as unsupported (VAL-ECO-006, ADR-019
  kept).** Job Objects are not shipped in P9 (no Windows host
  exists to test them on); `doctor`'s platform check says
  "Windows: unsupported (Job Objects not shipped)" and no
  Linux guarantee is claimed there. macOS posture unchanged
  (best-effort, orphans unknown); the VAL-COVISO-005 macOS
  branch remains code-pathed but unexecuted on this Linux host
  (recorded in PROGRESS/README, never claimed as executed).
- **pytest `src.` imports fixed (final-audit note).** The
  adapter now appends the repo root to PYTHONPATH (appended,
  never prepended) at plan/rerun/wrapper tiers, so bare
  `pytest` collection matches `python -m pytest` for
  `src.`-prefixed imports. Tier-1 goldens re-validated green
  (17 golden tests) + live cli_contract regression
  (`pytest_src_prefixed_imports_collect_live`).
- **Release packaging evidence (VAL-ECO-008, G4).** Stripped
  release binary 7.28 MiB measured (≤10 MiB budget);
  `Cargo.lock` committed and gate-checked in verify.sh;
  CHANGELOG.md records contract changes; `cargo deny` absent on
  this host — recorded as a known gap, not skipped silently.
  `fasttest verify` on this repo exits 0 (dogfood).

## ADR-027: Self-contained redaction — write-time redaction + per-run secret record

**Problem (VAL-SEC-003, T3).** Redaction was derived from the
*reading* process environment (`service::collect_secrets`), so a
secret that existed only in the producing run's environment was
printed in plaintext by every later read: `failures`, `detail`,
`raw`, text mode, and MCP `get_failures`/`get_failure_detail`/
`read_raw`. `meta.json` stored the raw message, so the leak was
durable and survived reindex. Same-session reads were clean, which is
why the earlier tests passed.

**Decision.** Redaction is self-contained at write time; the reading
environment is only a supplement.

1. **Redact before persisting.** In `service::execute_core` the run's
   secrets (`redact::env_secrets`, `[redact] env_allowlist` excluded)
   and configured `redact_extra_patterns` are applied to every derived
   string *before* the record is written: group representative
   message/`error_type`/site symbol, occurrence diagnostics, frame
   function names, `fp_inputs` JSON (keys included), and the stored
   snippet lines. `meta.json`, `state.db` and reindexed views
   therefore hold only `[redacted]` text.
2. **Record the producing run's secrets** in
   `runs/<ulid>/secrets.json` (mode 0600, written only when
   non-empty). Read paths merge it with their own environment
   (`service::read::secrets_for_run`, `secrets_for_dir` for
   run-spanning surfaces `history`/`flaky`/`export`). This is what
   lets a later session still redact the raw stream window
   (`raw`, ADR-012 widening) and any freshly-read snippet source line.
3. **Structural identity is untouched.** Fingerprints
   (`fp_strict`/`fp_stable`), cluster ids, test ids, site file+line
   and frame file/line are persisted verbatim; rerun, history,
   grouping and `changed_since_run` keep working. `changed_since_run`
   redacts the freshly read lines before comparing, so redacted
   storage alone never reports an edit.
4. **Raw bytes stay verbatim on disk** (VAL-EXEC-009). Only derived
   surfaces are redacted; `--unredacted` (CLI-only) still returns the
   raw window unchanged.
5. **Text mode redacts too.** `render::render_run_text` now applies
   the same redaction+sanitize as the JSON path, so CLI text output
   and MCP `content[0].text` never leak what `--json` hides.

**On-disk layout.** `runs/<ulid>/secrets.json` is additive;
`schema_version` stays 1. A missing or unparsable file is treated as
"no recorded secrets" (fail-open on availability, fail-closed on
redaction for anything the reader's own environment still holds).
Deleting it degrades a later session to the old behaviour for that
run; it never changes grouping, fingerprints or verdicts.

**Consequences.** `secrets.json` itself contains secret values by
design, so it is 0600 and lives inside the 0700 state directory.
`depth`/GC treat it as part of the run directory. Collecting the run's
secrets costs one `vars_os` pass per run, and `shape_patterns` is
compiled once (`OnceLock`) because redaction now runs per group and
per occurrence.

**Every write path (amended 2026-12-10).** Decision 1 above is only
true if *every* path that persists derived text applies the same
inputs. Three paths build a `RunRequest` independently: CLI `run`,
CLI/MCP `rerun` (`read::rerun`) and the detached supervisor
(`SuperviseSpec` → `supervise_main`). The initial implementation
threaded the inputs through the first only, so `rerun` and MCP
`run_tests` persisted raw pattern matches (and a rerun from a session
without the producing variables persisted their values) while an
identical `run` stored `[redacted]`; rerun also dropped the
`env_allowlist`, over-redacting an allowlisted value and changing
`env_fp`. All paths now forward `redact_patterns`/`extra_env`, and
rerun merges the parent's recorded secrets and patterns (the
composite `--strategy failed-first` rerun phase included). Adding a
new persistence input requires threading it through `RerunRequest`
and `SuperviseSpec`, not just `RunRequest`.

**Patterns are recorded too (amended 2026-12-10).** Decision 2
recorded only env-secret *values*. A reader in a later session may
also lack the producing `[redact] extra_patterns` (they can come from
`FASTTEST_REDACT_EXTRA_PATTERNS`), and surfaces that re-read raw
bytes (`raw`, fresh snippet source, `fingerprint_inputs`) could then
not redact config patterns. `secrets.json` therefore carries the
producing `patterns` as well (additive field, older files deserialize
empty), and read paths merge them with their own config
(`read::patterns_for_run`/`patterns_for_dir`). Read-time pattern
*values* are never user input from a repo; they are the operator's own
config, so recording them is no wider an exposure than the secrets
already stored in the same 0600 file.

**Known residual (deliberate).** Test identity is persisted verbatim,
so a secret that a runner embeds *in a test id* — e.g. a pytest
parameter value `test_param[Xk9token_live_ABC12345]` — is still
stored in `meta.json` (`tests[].test.params`), the `results` rows and
the rerun `argv`. Redacting it would change `fp_stable`/test identity
and break rerun (the node id is reconstructed from the stored id) and
history attribution, which VAL-SEC-003 does not require and VAL-CROSS-002
demands keeps working. Rendered surfaces still redact it
(`failures`/`detail` show `test_param[[redacted]]`), so the leak is
confined to the 0600 state files, not any read surface. The
primary defect this ADR fixes — secrets in diagnostic messages — is
closed at every surface.

## ADR-028: Store corruption is probed on open; recovery rebuilds, never drops

**Context.** ADR-010/ARCHITECTURE §7 fix the on-disk contract
(`state.db.corrupt-<ts>`, `reindex` from `runs/*/meta.json`) and
VAL-STORE-003/008 require the `store_recovered` warning and a
lossless mid-file recovery, but the implementation only recognised a
bad 16-byte SQLite header. A header-valid DB with torn pages (a
partial disk failure / interrupted write) opened clean, failed on
first read, and left the file un-renamed and permanently unusable.
Separately, `open_writer_store` discarded `recover_abandoned`'s
return value, so the warning was never emitted.

**Decision.**

1. **Corruption classification.** A `Store` open probes
   `PRAGMA quick_check` (cheap; it validates btree structure without
   the index pass `integrity_check` does — measured ~0.12 s on a
   308 MB STRICT DB) in addition to the `SQLITE_CORRUPT`/`SQLITE_NOTADB`
   error class and the header sniff. A failed probe on a writer is a
   corruption event, not a first-write failure.
2. **Recovery is rebuild, not reset.** A writer renames `state.db`
   (and its WAL/SHM) to `state.db.corrupt-<ts>`, recreates the DB and
   re-inserts every parsed `meta.json` in the same transaction the
   standalone `reindex` uses (one shared `rebuild_from_metas`).
   Readers never rename or rebuild; they surface the failure so a
   caller can run `reindex`. A meta that fails to parse or whose
   done-triple does not re-derive is skipped and reported, never
   deleted from disk.
3. **`store_recovered` carries a bounded summary of its ids.** Recovery
   returns the abandoned `RunId`s; the service renders them as
   `{"code":"store_recovered","count":N,"ids":[…first K]}` (with
   `"truncated": N-K` whenever `K < N`, `K ≤ 5` by default, shrunk down
   to 0 in `render_json` before overflowing `summary_max_bytes` so
   L0..L2 group budgeting runs and `data.totals` is never dropped).
   This is additive warning detail, so `schema_version` stays 1 and the
   run-envelope golden is unchanged (it has no stale runs). Recovery is
   one-shot per stale row, and it is a *writer* concern: read-only
   commands never recover.
4. **The recovering run records the ids on its own meta.** The
   writer open that recovered stale rows has already happened when a
   new run begins, so `NewRun.recovered_runs` copies those ids into
   `runs/<ulid>/meta.json` (optional, additive, absent when empty).
   A later reconstruction — MCP `get_run_status` after a server
   restart, or any terminal envelope rebuilt from meta — re-renders
   the identical `store_recovered` warning instead of silently
   dropping it. `reindex` preserves the field because it copies meta
   records verbatim.

**Consequences.** Every writer open pays one `quick_check`; recovery
pays the meta rebuild (small: the run index, not raw output). A
header-valid corruption that also defeats `quick_check` still fails
closed with an error rather than silently rewriting runs.
Fabricating a verdict for an abandoned run remains forbidden
(ADR-007); the warning only reports the lifecycle transition.

## ADR-029: Core-engine defect fixes (`new`, snippet drift, frameless sites, contradiction synthesis)
The core-engine verification round (e2e `e2e-verify-core-engine`) reported
five defects in surfaces that were already shipped. Each was a violation
of an existing settled rule, not a new decision, so the fixes below only
make the code obey ADR-006/011/012 and the CONTRACTS they define.

1. **`new` has one definition.** `new` is "the group's `fp_stable`
   appears in no run started before this one" (ADR-011). `failures`
   computed `seen_fp_stable_before(..)` without negating it, so it
   reported the exact inverse of the run summary, and the first-ever run
   said `new: false` on every surface. All three surfaces (summary,
   `failures`, `detail`) now call `service::history::is_new_group`, which
   is the negated store query; the surfaces cannot drift again because
   there is no second derivation left to drift from.
2. **`detail` carries `new`.** The read surface was missing the flag
   entirely, so a reader could not tell a first-seen failure from a
   recurring one. This is an additive field on `detail.data`:
   `schema_version` stays 1 and the `detail` golden is unchanged (it
   asserts presence, not an exact key set).
3. **A deleted source file is a change.** `snippet.changed_since_run`
   compared the stored snippet with the current file and mapped
   `(stored, missing)` to `false` through a `_ => false` arm, so deleting
   the file between `run` and `detail` reported no drift. A file that can
   no longer be read is now `changed_since_run: true` (the stored lines
   are still shown; the comparison is what changed, never the redaction
   rule from ADR-027).
4. **Frameless sites fall back to the package scope before
   fingerprinting.** ADR-006 already says a site is never empty, but
   `resolve_site` returned the *test's* location whenever a test id
   existed, even with an empty `file`. nextest's frameless aborts are
   exactly that case: the JUnit `testcase` has `classname` but no `file`,
   so two packages' identical `SIGABRT` crashes hashed to one group with
   site `":0"` and an empty `fingerprint_inputs.site_file`. The test
   branch now substitutes the diagnostic's package/crate scope (test
   suite first, then the test file's directory) when `file` is empty,
   then the run scope, then the origin. The ADR-006 rule is unchanged;
   this closes the gap between it and the code.
5. **Contradiction groups are synthesized for every runner.** The
   contract requires an addressable group for a non-zero exit with no
   parsed failure and for a kill by an unsent signal, but
   `synthesize_contradictions` was called by only some adapters
   (cargo/junit-family/jest/eslint/ruff/go/dotnet). pytest, vitest, tsc
   and `wrap` exited 1 with `groups_total: 0`. The service now runs it
   once, after `Parser::parse`, for every parser — parsers stay pure
   (no I/O, no exit knowledge outside `ParseCtx`). To avoid
   double-counting, the synthetic group is skipped when the parse already
   produced a failure-bearing diagnostic (a non-harness origin), which is
   why the generic/wrap text heuristic keeps owning its own lines.
6. **`cluster_id` renders from the cluster key.** `render.rs` and
   `read.rs` emitted `fp_stable[..12]` as `cluster_id`, so sibling
   parameterized cases (same cluster, different params) showed different
   cluster ids while the store had them in one cluster. Both surfaces now
   call `fasttest_core::fingerprint::cluster_id(&group.cluster)` (6 hex).
   The `fp_stable` prefix is not a cluster id and no longer pretends to
   be one.

**Consequences.** `detail` grows two additive keys (`new`, `cluster_id`);
`cluster_id` values change for groups whose `fp_stable` differed (they
were never stable ids — they are a presentation hint, ADR-006). Every
consumer that read `cluster_id` as an opaque string keeps working.
`cluster_id` is now derivable only from the cluster key, so two groups
that share a DB cluster always render the same id.

Regression coverage: `cli_contract/defects.rs` (all five defects through
the built binary, including the captured
`tests/fixtures/nextest/frameless-crash/`) plus core unit tests for
`resolve_site` and the shared synthesizer. Each test was confirmed to
fail before its fix.

## ADR-030: Agent ergonomics from real-repo A/B trials (runner aliases, JS detection, pytest subtests, crash sites, next-step line)
- **Problem.** Trials with coding agents (prime-agent, pi, droid) on real repos showed avoidable friction: `fasttest cargo test` / `fasttest run pytest -x` were usage errors; a vitest repo that also lists `typescript` was `runner_ambiguous`; pytest >= 9 subtests inflate JUnit `tests=`/`failures=` without `<testcase>` elements, so a green suite was `unparsed` (exit 5); the pytest site was the `def` line, not the crash frame ADR-006 defines; text mode dropped expected/actual lines; a filtered pass printed `ok` with exit 7, which agents read as a crash.
- **Decision.**
  - `fasttest <runner word> ...` is `fasttest run -- <runner word> ...`, and on `run`/`verify` the first positional runner word starts the runner args. Runner words: cargo, igl, pytest, py.test, python, python3, uv, go, npx, pnpm, npm, yarn, bun, bunx, vitest, jest, tsc, eslint, ruff, mvn, gradle, gradlew, dotnet, playwright. Additive: `schema_version` unchanged; every previously valid argv parses identically.
  - JS detection: a test runner (vitest/jest) outranks `typescript`; `scripts.test` breaks a vitest+jest tie; only a real tie is `runner_ambiguous`.
  - pytest JUnit whose only defect is a declared-count mismatch is re-verified against pytest's terminal summary (test-level total minus `SUBFAILED` lines). Equal means nothing was lost; otherwise it stays `parse_error`. V1 is not weakened: completeness is still checked exactly, against an independent authority.
  - pytest site = last repo-relative `path.py:N:` frame of the traceback (ADR-006 "innermost user frame"). Several `<failure>` bodies in one testcase are concatenated.
  - Text mode prints up to 4 evidence lines under each headline and one trailing line for exit 7 (`unverified pass (exit 7, not a crash): <why>. next: <cmd>`) and for failed runs. Text is not a contract surface. Exit codes are unchanged (ADR-008).
  - An explicit program that no adapter parses (`fasttest python3 -m unittest ...`, `run -- python3 -m unittest ...`) runs as `wrap`, without `--runner`/`--suite`/`--affected`/`--select`/`--strategy`. Before, it fell back to the root runner and became that runner's arguments (`pytest python3 -m unittest ...`).
  - Full `cargo test` runs add `--no-fail-fast` unless the argv already has it. Plain `cargo test` stops at the first failing test binary, and an agent then fixes one bug per run.
  - `spawn_failed` names the program that failed to start. When pytest cannot be imported (`No module named '_pytest'`), the harness parse error says so in plain words: the run never started, so the repo is not at fault.
  - Bare pytest runs use the first launcher that starts (`--version` succeeds): `.venv/bin/python -m pytest`, `pytest`, then `python3 -m pytest`. A `pytest` script on PATH can belong to an interpreter without pytest. It is probed once per process.
  - Text group lines print the full ref (`<run_prefix>:<fp12>`) that `fasttest detail` takes. Text `detail` prints user frames, the site snippet, and the `fasttest raw` command. Go goroutine/runtime frames and repeated lines are dropped from evidence lines.
  - MCP: `initialize` returns `instructions`; `run_tests`/`rerun_failed` descriptions state the loop and the exit-7 meaning. Golden updated; tools/list stays under 5 KB.
- **Rejected.** Exiting 0 on filtered passes (breaks ADR-008/V1); treating trailing fasttest flags after a runner word as fasttest flags (ambiguous with runner flags).

## ADR-031: Explicitly scoped passes exit 0 (`scoped_pass`), supersedes ADR-030's rejection
- **Problem.** In the 120-trial held-out A/B (5 agents, `ckpt-r1-win`), agents ran the task's scoped command (`fasttest go test ./caddyconfig/caddyfile/...`, `fasttest pytest -q tests/test_x.py`). The pass exited 7 and printed `next: fasttest run (full suite)`; agents obeyed and paid a full monorepo build/test (+47-73 s wall-clock per trial). The scope was the caller's explicit choice, so the nudge cost time and carried no information the caller lacked.
- **Decision.**
  - New `DeriveInput.scoped_pass` (serde default `false`), set by the service only for `run` (not `verify`) on `Filtered` scope: runner args or a config filter selected part of the suite. `RunRequest::scoped_pass` is the one predicate; the cache-hit path derives through the same predicate.
  - New derive row 13a: candidate `Passed`, `scoped_pass`, scope `Filtered`, and every V1 conjunct except `scope_kind == Full` holds (evidence >= Parsed, exit agrees, tests_run > 0 / no error diagnostics, doctests complete, no plugin). Result: `Passed`, `verified: false`, exit 0.
  - V1 (ADR-007) is unchanged: a scoped pass is never `verified`. Precedence still sends zero tests / unknown agreement to 5, heuristic evidence / plugin / incomplete doctests to 7, failures and contradictions to 1.
  - Exit 7 stays for `rerun`, `--affected`, `verify`, `wrap`, heuristic evidence and `--allow-empty`. `status` is unchanged.
  - Text: a scoped pass prints `status: scoped_pass (full suite not run)` and no `next:` line. MCP instructions and the `run_tests` description state the new meaning (golden updated).
  - `schema_version` 1 -> 2: the exit table is a public contract (CONTRACTS §1). The JSON envelope shape is unchanged; consumers that keyed "exit 0 means verified" must read `status.verified`.
- **Rejected.** Exiting 0 for `rerun`/`--affected` (fasttest chose the subset, not the caller, so the full-suite nudge is real information). Exiting 0 for `wrap` (no parsed scope to trust). Marking scoped passes `verified` (breaks V1).
- **Supersedes.** The ADR-030 "Rejected: exiting 0 on filtered passes" line. That rejection assumed exit 0 implies verified; row 13a keeps `verified: false`, which is the property V1 protects.

## ADR-032: Store survives fsync stalls (deterministic `verify.sh`)
- **Problem.** `verify.sh` failed 1-15 tests per run with `database is locked`, mostly in mcp_contract. Sampling `/proc/locks` and BUSY backtraces showed the holder of the SQLite EXCLUSIVE lock sitting in D state at `jbd2_log_wait_commit` for more than 5 s (loaded, 92%-full ext4). Two windows hold that lock across an fsync: the rollback-to-WAL switch of a fresh `state.db`, and the checkpoint-on-close of the last connection. Every other reader and writer then exceeded `busy_timeout`. A read-only open that lands while a fresh DB is still in rollback mode also deadlocks against the writer's `journal_mode=WAL`.
- **Decision.**
  - `busy_timeout` is 30000 ms on writer and read-only connections (supersedes the 5000 in the store pragmas decision above; measured stalls exceeded 5 s). `peek_user_version` and the writer's `journal_mode` read/switch retry `SQLITE_BUSY`/`SQLITE_LOCKED` for the same 30 s (`retry_busy`).
  - The WAL switch runs with `synchronous = OFF`, and a writer `Store` sets `synchronous = OFF` on drop, so neither window waits on fsync. `synchronous = NORMAL` stays in force for all ordinary writes. Crash exposure: an OS crash during those two windows can lose the index. `state.db` is an index rebuilt from `runs/*/meta.json` by recovery (ADR-028), so nothing that is not already on disk elsewhere is lost.
  - `run_status_snapshot` reports a retryable `run_not_found` until `state.db` has a WAL header (bytes 18-19 == 2), so a poller never opens the DB mid-switch.
  - MCP `wait_for_run`: a `run_not_found` past the soft deadline while the supervisor pid is alive returns a synthetic `running` envelope instead of an error.
  - MCP `cancel_run` falls back to this server's own supervisor pid when the run row is not yet visible (the soft-deadline running envelope can precede the supervisor's insert during a stall).
  - Cancel during supervisor start-up: a `notifications/cancelled` or `cancel_run` SIGTERM that reached `__supervise` before `execute` installed its self-pipe killed the supervisor by the default action, leaving the run `running` forever. `__supervise` now arms `signal_hook::flag` handlers as its first action and `SignalSource::install` re-raises a signal that arrived early. `signal_supervisor` (also used by `read::cancel`) first waits, bounded at 10 s, until `/proc/<pid>/status` lists SIGTERM in `SigCgt`. Masking the signal across exec was rejected: `pre_exec` is unsafe and the workspace forbids unsafe code (ADR-003). Regression: `signals::tests::early_sigterm_is_replayed_on_install`.
  - Tests: supervisor grace periods in the flush and escalation timing tests were raised to 120 s and the SIGINT flushes halved to 1.5 MB (still over the 1 MiB cap; dirty-page throttling on the saturated disk was measured at ~70 KB/s during a stall; the trap exits when done, so a long grace costs nothing when fast); the MCP progress wait is 60 s and the flood test's soft deadline 120 s; the cgroup escapee test's timeout is 20 s; the low-disk test appends 4 MiB chunks (≤64 MiB) until it crosses a floor 8 MiB below measured free space, since other processes free and fill the shared disk; the escalation test's graces are 5 s; `sigint_flush_preserves_partial_output` gets a 30 s grace; the p9 sidecar bound is measured against the baseline run; the MCP recovery test waits until the SIGKILLed supervisor has actually exited (a D-state process is still alive and its run still counts). MCP waits poll rather than sleep a fixed interval: heartbeat advance after server death polls up to 30 s, terminal-meta waits allow 180 s, reply and pid deadlines 30–60 s. Hang guards: the 200 MB flood test bound is 180 s; the never-reading sidecar double sleeps 600 s and the fallback bound is baseline + 120 s.
- **Rejected.** `SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE` (leaves a `-wal` file after close; corruption tests and reindex assume a single-file DB). A PASSIVE checkpoint on drop (breaks the reindex history round trip). Raising `busy_timeout` alone (several BUSY paths skip the busy handler, and the WAL-switch/close windows held the lock across a full fsync).
- **Gap.** No deterministic regression test reproduces the fsync stall; the gate is `verify.sh` 3/3 on the loaded machine.

## ADR-033: Failing text output fills the budget with raw evidence (M2)
- **Problem.** Failing-run text used a median 540-1,440 B of the 4,096 B budget. Ground-truth error lines the parsers did not lift into a group were simply absent, which capped corpus ESR (BugsInPy 0.75, TOE 0.59, LogChunks 0.38, LogDx 0.27 blind).
- **Decision.**
  - Text rendering only; JSON, MCP structured content and `schema_version` are unchanged (text is not schema-bound, CONTRACTS.md).
  - On a failing run (exit not 0 and not 7) whose text is under ~3,500 B, a `raw:` block backfills up to 3,700 B total from the run's raw stdout+stderr (last 1 MiB of each). Selection (`service/excerpt.rs`): ANSI and GitHub timestamps stripped, blank and pure gutter lines (`|`, `^^^`) dropped, lines capped at 240 chars, lines already shown skipped; the last 8 lines, then windows (2 before, 8 after) around the strongest failure markers, later lines first on ties, then the tail extended backwards. Gaps print as `…`. Every line goes through the same redaction as the rest of the output.
  - The top 3 failure groups show the site with ±1 context lines (3-line snippet); `wrap` (generic) output lists 3 groups instead of 8 so the raw block gets the room.
  - Passing and exit-7 runs are unchanged (compact).
- **Rejected.** Earliest-first anchor order (dev iteration 2): TOE +4pp but LogChunks −7pp and LogDx −11pp; CI failures sit at the end of the log.
- **Tests.** `excerpt::tests` (windows, tail, budget, dedup, timestamps, decoration), `render::tests::failing_text_backfills_raw_within_budget_and_redacts` (raw block present, secret redacted, 3,000-4,096 B; passing run has no `raw:`).
- **Evidence.** `docs/verification/bench.md`, "M2 budget-filling failure output".
- **Amendment (2026-12-12, small logs).** When the raw stdout+stderr is under 12,000 bytes (measured before line capping, so a CI log full of long progress lines still counts as large), the `raw:` block is one contiguous run that starts 2 lines before the first failure marker. Leftover budget then goes to the lines just before that run. Marker windows split a short log's failure block into pieces, and the corpus gold often sits in the unmarked lines between them (mypy notes, build context).
  - Measured on dev:
    - TOE 0.730 → 0.774;
    - BugsInPy 0.925 → 0.935;
    - LogChunks and LogDx unchanged;
    - 0 false greens on all 8 splits.
  - Rejected variants:
    - a 20-32 KB threshold: LogChunks −3 to −8pp;
    - requiring a strong marker (score ≥ 3) to start the run: BugsInPy −3pp;
    - measuring size after capping: LogChunks −4pp.
  - Tests: `excerpt::tests::small_log_renders_contiguously_from_first_marker`, plus the render budget test, which covers a small log with its marker at the end.

## ADR-034: Hermetic cache on by default with strict input completeness (M3)
- **Problem.** The hermetic pass cache (`service/cache.rs`) was opt-in behind an undocumented `FASTTEST_CACHE=1`, so agents never saw `warm_nochange` replays. Its key also missed inputs that change a test outcome without touching tracked files: the active rustup toolchain behind the `cargo` proxy, `$CARGO_HOME` config, installed Python packages, `node_modules` state, `go.work`, path dependencies outside the repo, and gitignored files the tests read.
- **Decision.**
  - On by default for `run` (never for `verify`, `--affected`, `--select=coverage` or `--base`). Opt out per call with `--no-cache` (additive run flag; `schema_version` unchanged, as for earlier additive flags) or per environment with `FASTTEST_CACHE=0`.
  - Only a stored `pass` replays. A hit returns the stored run's `run_id`, `duration_ms: 0`, and the same derived status a live pass at that scope gets, so `verified` keeps its V1 meaning (ADR-007): the replayed run was a verified pass of byte-identical inputs. `verify` always executes, which supersedes the ADR-026 deferral line ("No caching ships") for `run` only.
  - Key = scope + adapter/invocation + tool identity + the whole environment (minus `FASTTEST_CACHE`, `FASTTEST_PROFILE`, `XDG_STATE_HOME`, `OLDPWD`, `SHLVL`, `_`) + user args + the tracked/untracked manifest + per-framework inputs:
    - every gitignored file outside tool-owned dirs (`.git`, `target`, `.igel`, `node_modules`, `.venv`, `venv`, caches), as path+size+mtime. One `git ls-files --others --ignored --directory`, spawned in parallel with the manifest walk, reports a wholly ignored dir as one entry; owned dirs are dropped by name and other ignored dirs are walked in Rust (pathspec excludes alone still made git walk a 219 MB `target/`: 5.2 ms vs 1.8 ms);
    - Cargo family: rustup `settings.toml` and `toolchains/` stat, `$CARGO_HOME/config{,.toml}` digest;
    - Go: `go.work`, `go.work.sum`;
    - JS: install markers (`node_modules/.modules.yaml`, `.yarn-integrity`, `.pnp.cjs`, `.yarn/install-state.gz`) and the `node` binary;
    - pytest: mtime of every reachable `site-packages`/`dist-packages` dir (venv, `.venv`, `venv`, user site, system; install, upgrade and uninstall add, rename or remove dist-info entries) and the `python3`/`python` binaries.
  - Auto-bypass (no lookup, no write) when the inputs cannot be closed: a Cargo `path =` dependency or Go `replace` escaping the repo root, an ancestor `go.work`, a JS project with no install marker, a pytest project with no site dir, `node`/`python` missing from PATH, a failing git listing, more than 2,000 entries inside ignored non-owned dirs, or a manifest walk that times out or is incomplete.
- **Ceiling.** Network, wall-clock time, randomness and files read outside the repo and the listed toolchain dirs are not keyed. A test that depends on them can replay a stale pass; `--no-cache`/`FASTTEST_CACHE=0` is the escape hatch, and `verify` never replays.
- **Rejected.** Hashing site-packages entry names (+0.5 ms per hit; the dir mtime keys the same events). Hashing gitignored file contents (cost scales with build output size; size+mtime matches the manifest's own fast path). Keying the `cargo` proxy only (it does not change when `rustup default` does).
- **Tests.** `cache::tests` (`out_of_tree_path_inputs_are_non_hermetic`, `pytest_inputs_track_installed_packages`, `js_without_install_marker_is_non_hermetic`, `ignored_dirs_are_walked_except_owned_and_capped`), `cli_contract::history::hermetic_cache_default_on_keys_ignored_inputs_and_opts_out` (default hit replays the stored run, `--no-cache` and `FASTTEST_CACHE=0` re-run, a gitignored input change re-runs and fails), golden `tests/contract/help-run.txt`. `history::gc_prunes_oldest_and_raw_pruned_is_error` now passes `--no-cache` on its second identical run, which would otherwise replay the first.
- **Evidence.** `docs/verification/bench.md`, "M3 hermetic cache default-on".

## ADR-035: `failures` is a dense index; `detail` carries the full message
- **Problem.** In a live multi-bug A/B (pi, httpx with 3 bugs in 2 files, 52 failing tests in 50 groups), the fasttest arm passed 1/6 against 6/6 for bare. `fasttest failures` sized its page on each group's full JSON: the pytest message, up to 1 KiB of source dump, plus the snippet. Page 1 held 2 of 50 groups. The text line printed the message's first line, which for pytest is source such as `@pytest.mark.anyio`, not the error. Agents could not see how widely the failures were spread, so they fell back to raw pytest.
- **Decision.**
  - Each `failures` group carries `message` = the error headline: pytest's first `E` line, a Rust panic reason, or the first non-empty line, capped at 300 bytes. `snippet` is `null`. The page is still sized on these views against the summary budget, so a 4 KiB page now holds about 11 groups (httpx: 11 of 50, previously 2).
  - `detail` gains an additive `message` field: the full representative message, capped at 4 KiB. Its text output prints the headline. `detail` keeps the snippet, so nothing that `failures` drops is lost.
  - `schema_version` stays 2. The envelope shape is unchanged: `snippet` was already nullable (DB-only fallback, out-of-root sources), `message` was already a capped string, and `detail.message` is additive, as in ADR-011.
- **Rejected.** Sizing pages on the text rendering while keeping full JSON views: MCP `structuredContent` would grow to tens of KiB per page. Merging groups that share a site and error type: that changes fingerprints (ADR-006).
- **Tests.** `cli_contract::failures_list_is_a_dense_index_with_error_headlines` (12 pytest groups with long source dumps: ≥10 per page, headline messages, page ≤ 4 KiB, `detail` keeps the full message; fails before the fix with 2/12). `redaction_covers_summary_and_raw` now asserts the list snippet is null and checks snippet redaction through `detail`.
- **Evidence.** `benches/perf/results/2026-12-12/multibug/`.

## ADR-036: Text summaries roll failures up by cause and list every cause

Status: accepted (2026-12-12)

**Problem.** In the multi-bug live A/B (3 bugs per task), the trace showed fasttest agents spending 5–13 turns discovering the failures. The httpx run had 50 groups but only 11 causes. The run text showed 8 groups, then "+42 more groups". In 4 of 6 trials those 8 groups included the same `_auth.py:258 KeyError` group several times. pytest leaves `error_type` empty, and the old "same cause" merge required it. On immer, all 8 slots went to one library bug that showed up at 8 test lines, which hid the other two bugs. `fasttest failures` printed "groups 50 (page 1)" over 11 rows without saying how to reach page 2. Agents then tried `--all` (which does not exist), piped `raw` through grep, or paged by hand. The go raw excerpt printed `go test -json` envelopes.

**Decision.** These are text-only changes. JSON envelopes, groups and fingerprints (ADR-006) do not change, so `schema_version` stays 2.
- Run text keys a cause as (origin, kind, anchor, masked headline), and applies this to test failures only.
  - The anchor is the site. When the site is a test file, the anchor is the first source frame instead.
  - The masked headline replaces quoted literals and digit runs.
- Run text details causes until about 1.9 KB once there are more than 4 causes. It then lists each remaining cause on one line under `more causes:` (`xN site headline (+k similar)`) while the budget lasts.
- `failures` text merges the rows on a page by (kind, site, masked headline). It ends with `page P/N: next \`fasttest failures --page P+1\`` when more pages exist.
- The raw excerpt decodes go `-json` events to their `Output` and drops pass/run/pause progress frames. Cargo JSON messages are dropped, except compiler messages, which render as their `rendered` text.
- `failures` index entries cap each test label to its last 100 chars (`…` prefix). Vitest describe chains made each label about 200 chars, so a 4 KB page held 3 groups, and the immer agent paged through 13 pages. `detail` keeps the full labels. Only string lengths change, not the shape.
- A detailed cause from a pytest long traceback adds an `args:` line: the crashing frame's argument values, without `self`, capped at 240 chars. In the trace, `challenge = _DigestAuthChallenge(algorithm='MD5"', …)` and `request = Request('GET', '//example.org/')` pointed at upstream bugs that never appear in the stack.
- `src:` for pytest picks the caller nearest the crash. pytest prints frames outermost first, so this is the last matching frame. Before, it was the outermost frame, e.g. `client.get` → `return await self.request(`, which says nothing.
- Go quicktest prints `got:` on one line and its value on the next. Detail lines now join each bare `label:` with its value and drop the `stack:` section. `detail` text also prints the message body (pytest `E` lines, otherwise the message, up to 40 lines) and the `args:` line. Before, `detail` showed only the headline and the label. In a trace, the hugo agent spent 6 turns grepping the go JSON in `raw` for `got "/test" want "/test/"`.

- Bug fix (rerun, vitest/jest): `-t` joined suites with ` > `, which only vitest 5 accepts. vitest 3.2 and jest join the full name with a space, so on immer `fasttest rerun` matched 0 tests and returned `no_tests`; the agent then reran the whole suite. The pattern now joins the escaped parts with `(?: > | )`. Checked live on vitest 3.2.6: 2/2 matched, against 0 before.
- `from:` line (2026-12-12): when the `src:` frame is a bare `throw`/`raise` (an error helper such as immer's `die()`), the text summary also prints the caller one frame out (`from: src/core/immerClass.ts:135 | } else die(1, base)`). The helper's line only repeats the message; the caller holds the check that failed. Found by tracing live immer trials, where the model read unrelated plugins before reaching `isDraftable`. Text output only; the JSON schema is unchanged.
- `test:` code (2026-12-12): the `test:` frame now carries its source line, prefixed by an enclosing `with ...:` header (`test: tests/client/test_async_client.py:36 | with pytest.raises((httpx.UnsupportedProtocol, httpx.LocalProtocolError)): await client.get(url)`). When the crash is an unexpected exception, the expected one was otherwise invisible; a traced httpx trial spent 13 turns reading transport code for it. Text output only.
- Text-sized `failures` pages (2026-12-12): a page holds the largest prefix of groups whose *text rows* fit the summary budget. A group that folds into a row already on the page costs nothing. The JSON page keeps the 64 KiB cap. Before this, pages were sized by the JSON view, and its five test labels made each view about 400 bytes. In run 8, the httpx agent paged 5 times through text pages of 200–800 bytes to see 50 groups. Only the value of `page_size` changes, not the envelope shape, so `schema_version` stays 2.
- Multi-cause `next:` (2026-12-12): when the summary shows more than one cause, a second line follows `next:`. It reads: `one bug often fails many groups: fix what the sites show, and if a cause is unclear, fix the top one and rerun before reading more code`. In run 8 on immer (314 failures, 50 groups), the agent `cat`-ed 14 whole source files before its first edit. One fix plus a rerun left 21 failures in 3 groups.
- `passes:` line (2026-12-12): each of the top three detailed causes can get a `passes:` line. It lists the variants of the failing test that pass: same file and name, differing in exactly one suite part or in the params. The part chosen is the one with the most variants. Up to 3 values are shown, each capped at 100 chars, followed by `(P of N variants pass)`. Tests that only share a suite are not variants. The line uses outcomes the run already parsed.
  - httpx: `test_get_invalid_url[asyncio-no-host]` → `passes: [asyncio-scheme-not-http(s)], [asyncio-no-scheme], … (4 of 6 variants pass)`.
  - immer: pop/shift → `passes: [base functionality - array-plugin=true:…] (1 of 9 variants pass)`.
  - In the run 8 trace the agent worked this contrast out for itself ("fails in 8 of 9 configs").

- Go package paths and `subject:` line (2026-12-13): go prints `t.Errorf` sites as a bare file name (`path_test.go:182`), relative to the test's package dir. Run text now resolves the name through `go.mod` (`module` + the package import path) to a repo path (`common/paths/path_test.go:182`), so the site's code lines show as for other runners. When the site is a `_test.go` file, a `subject:` line names the function the test is named after (`TestDir/sub` → `subject: common/paths/path.go:276 | func Dir(s string) string`). It looks in the package's non-test files, plain functions before methods, then the lower-case name. Text only: the stored site and fingerprints do not change. In the cmp hugo trace (`mb_hugo__pi__fasttest__r9`), the agent spent turns 4, 6, 7 and 9 of 13 grepping for `func Dir`, `func MakePath` and `func AddContextRoot`. Test: `render::tests::go_bare_site_resolves_to_package_dir_and_names_the_subject`.

- `guard:` and `def:` lines (2026-12-13): when the `from:` line is a bare `else` branch (`} else die(1, base)`), the text also prints the `if` header at the same indent above it (`guard: src/core/immerClass.ts:106 | if (isDraftable(base)) {`). If the condition starts with a call, it then prints where that function is defined (`def: src/utils/common.ts:46 | export function isDraftable(value: any): boolean`). The search covers the guard file's top-level dir, same extension, non-test files, at most 500 entries. In the comparison-run immer trace (`mb_immer__pi__fasttest__r7`), the summary showed only the `else`, and the agent read 6 source files before editing `isDraftable`. Text only. Test: `render::tests::else_branch_caller_names_its_guard_and_the_guard_callee_definition`.

- Thrown errors fold across sites in `failures` pages (2026-12-13): a group whose headline is at least 40 characters and is not an assertion (`AssertionError`, `expected…`, `assert…`) folds with groups of the same kind and masked headline at other sites. The row reads `(+N similar at K sites)`. Assertion texts still fold per site only, because the same comparison at two sites is often two causes. Page size now shrinks until every page, not only the first, fits the text budget, since later pages fold less. In the cmp2 immer traces, agents paged up to 6 `failures` pages (21–36k characters kept in context for the rest of the trial), and 29 of the 83 groups were one `Got '[object Set]'` throw. After the change, the same run has 3 pages totalling 9.3k characters. JSON views, refs and fingerprints do not change. Tests: `render::tests::failures_page_folds_one_thrown_error_across_sites_but_not_assertions`, `cli_contract::failures_pages_fold_one_thrown_error_and_every_page_fits`.

**Rejected.**
- A `failures --all` flag: it is a new public CLI flag, and the one-line cause list makes it unnecessary.
- Merging groups in the store: that would change fingerprints (ADR-006).
- Masking inside the fingerprint: same reason.

**Tests.**
- `render::tests::render_run_text_rolls_untyped_causes_up_and_lists_every_cause`: 12 causes × 4 untyped groups; every cause site appears within 4 KB.
- `mask_literals_keys_one_cause_with_different_values`.
- `cli_contract::failures_text_names_the_next_page`.
- `excerpt::tests::go_json_events_render_their_output` (also covers cargo JSON).
- `render::tests::crash_args_reads_pytest_frame_locals`.
- `render::tests::quicktest_got_want_fit_in_details_and_detail_body`.
- `adapters::vitest::tests::full_name_pattern_accepts_vitest3_and_vitest5_separators`.
- `render::tests::throw_helper_frame_also_names_its_caller`.
- `render::tests::test_frame_code_shows_the_expected_raise`.
- `cli_contract::failures_index_keeps_long_test_labels_short`.
- `cli_contract::failures_text_page_is_sized_by_the_text_it_prints`: 120 groups in 24 causes, all on one text page (12 before the fix).
- `render::tests::next_line_says_fix_the_top_cause_and_rerun_when_causes_are_many`.
- `render::tests::passing_variants_names_the_params_and_configs_that_pass`.

**Evidence.** On the multibug repos:
- httpx: 8 groups + "+42" → all 11 causes.
- hugo: 8 groups, mostly TestRelURL subtests → all 4 causes.
- immer: 1 cause repeated 8 times → 16 distinct causes.

The live result is in `docs/verification/bench.md`.

## Index of superseded drafts
| Old | Status |
|---|---|
| D1 | changed by ADR-001 |
| D2 | kept, in ADR-016 |
| D3 | refined by ADR-005 |
| D4 | replaced by ADR-006 |
| D5 | replaced by ADR-009 |
| D6 | kept, in ADR-018 |
| D7 | qualified by ADR-011 |
| D8 | kept, in ADR-002 |
| D9 | refined by ADR-016 |

## Unresolved (need a human decision)
See `docs/decisions/OPEN.md`.

## ADR-037: Suspect lines for failing pytest runs (spectrum-based fault localization)

Status: rejected after measurement (2026-12-13); the code was removed

**Problem.** After ADR-036, test output stopped being the main cost of a live trial. Per trial (runs 12 and 12c), test output in the fasttest arm is 3.8–9.3k chars. Source the agent reads to find the bug is 39–97k chars: 75–93% of what the agent reads. When the oracle gives the agent the bug's lines, tokens drop 2–6.5×. A shorter summary cannot reach that gain; pointing at the right lines can.

**Decision.** When a pytest run fails with at least one group, fasttest reruns the same command once under coverage.py, with `dynamic_context = test_function`.
- The rerun only happens when the first run took at most 60 s. It has a limit of 2× that time plus 30 s.
- It uses its own rcfile, data file and JUnit file in `runs/<id>/suspects/`, and adds `-p no:cacheprovider -p no:cov`.
- Each source line a failing test ran gets an Ochiai score: `ef / sqrt(nf × (ef + ep))`. Files under `test`/`tests`/`testing`, `test_*.py`, `*_test.py`, `conftest.py` and site-packages are skipped.
- Lines of one file with the same score and at most 3 lines apart merge into one range. The top 6 ranges go to `runs/<id>/suspects.txt`.
- The text summary prints them before the raw excerpt: `suspects: src/click/types.py:603-612, … (lines run mostly by failing tests)`.
- Text output only. JSON, groups and fingerprints do not change, so `schema_version` stays 2.
- The step is skipped without a message when coverage.py is not importable by the run's interpreter, or when the launcher is neither `python -m pytest` nor a `pytest` script with a python shebang.

**Evidence.** On click 8.1.8 with the 3 multibug mutations, two of the three mutated lines fall in the ranges shown (`types.py:603-612`, `formatting.py:74`). The third (`shell_completion.py:499`) is also run by many passing tests, so it ranks low. The whole command took 3.9 s, against 1.2 s for the test run.

**Rejected.**
- Running the first pass under coverage: it would slow every run, passing ones included.
- vitest/jest/go for now: they lack cheap per-test coverage contexts; revisit if pytest results hold.
- A config key or flag to turn it off: it would be a new public contract. The time gate and the coverage.py requirement already bound the cost.

**Risk.** The tests run twice. A suite with external side effects (a shared DB, network calls) repeats them once on failure.

**Outcome.** Run 13 on click (10 pairs, `mb13c`): bare 202k against fasttest 239k median tokens, 0.84×, fasttest won 3/10 pairs (sign p 0.34). The `suspects:` line appeared in every fasttest trial. Traces show it did not change where turns went. Agents found the types.py and formatting.py bugs quickly in both arms. Most turns went to the `shell_completion.py` bug, which SBFL ranks low because passing tests run that line too. The feature adds run time, runs side effects twice and showed no gain, so it was removed. Revisit only with a localization method that ranks such lines.

## ADR-038: Only `run` reads or writes the hermetic cache; key version v2

Status: accepted (2026-12-15)

**Problem.** A passing `rerun` wrote its pass into the hermetic cache (ADR-034). A rerun narrows the suite through the adapter's argv, which the key does not include, so the entry landed under the same key as a full `run` of the same tree. The next `fasttest pytest` replayed it as a verified pass: on a 53-test demo, `ok 12 passed (0ms)`, exit 0. That is a false green, which breaks V1 (ADR-007).

**Decision.**
- One predicate, `cache_eligible`, gates both the lookup and the write. It requires `kind == "run"`, plus the earlier exclusions (`verify`, `--affected`, `--select=coverage`, `--base`, input-incomplete frameworks). This matches what ADR-034 already said ("on by default for `run`"). The two gates had drifted apart before, which is how the write side missed the rerun case.
- The cache key gets a `v2` prefix, so entries that older binaries wrote from a rerun never replay. The key is an internal digest, not a public contract: the DB schema and `schema_version` do not change.

**Rejected.** Adding the rerun's selected test ids to the key. A cached rerun pass is never worth replaying: it is unverified and the agent's next step is a full run anyway.

**Tests.** `cli_contract::rerun::rerun_pass_is_not_replayed_as_full_run` (fail, fix, `rerun` exits 7, then `run` must run both tests with a new run id). Before the fix, `run` returned the rerun's run id.


---

## ADR-039: Full Migration from Rust Workspace to Blood v0.0.19

- **Status:** Accepted (2026-12-23)
- **Context:** `fasttest` was originally implemented as a 4-crate Rust workspace (`crates/{fasttest-core,fasttest-exec,fasttest-store,fasttest}`). We migrated the entire codebase to Blood (`https://github.com/anomalyco/blood`, v0.0.19) to obtain a single-language algebraic-effect architecture, enforce pure-core capability isolation (`caps: []` in `packages/fasttest_core/package.blood`), shrink binary size, and cut verification wall-clock time while preserving 100% of public contracts (`CONTRACTS.md`, `schema_version = 2`).
- **Decision:**
  1. **Workspace layout:** Replaced `Cargo.toml`, `Cargo.lock`, and `crates/` with `workspace.blood`, `package.lock`, and `packages/{fasttest_core,fasttest_exec,fasttest_store,fasttest}`.
  2. **Pure core enforcement:** `packages/fasttest_core/package.blood` declares `caps: []`, making I/O, FFI, and subprocess access a compile-time error in the distillation, fingerprinting (`fp1`), redaction, masking, and adapter-parsing core.
  3. **Minimal C FFI shims:**
     - `packages/fasttest_exec/csrc/exec_shim.c`: Linux process-group/pidfd/subreaper supervision, wall/idle timeout enforcement, and `pipe2` + `posix_spawnp` stdout capture (`ft_exec_capture_stdout`).
     - `packages/fasttest_store/csrc/sqlite_shim.c`: thin C bridge to system `libsqlite3` preserving the WAL schema, prepared-statement bindings, and atomic run commit/recovery invariants.
  4. **Public contract preservation:** `schema_version = 2`, all CLI flags and help goldens (`tests/contract/help-{main,run,verify}.txt`), exit-code precedence (`2>6>3>4>1>5>7>0`, ADR-008), V1 invariant (ADR-007), `fp1` fingerprinting (ADR-006), all 9 MCP stdio tools (`mcp_raw_client.py` 40/40 and `mcp_node_client.mjs` 40/40), config keys, and on-disk layout remain unchanged.
  5. **Two latent Rust bugs resolved during parity diffing:**
     - JUnit XML entity decoding now unescapes `&gt;` (the Rust parser missed `&gt;`).
     - `tree_hash` / `compute_manifest` uses a single consistent SHA-256 over sorted manifest entries (ADR-009) instead of double-hashing or diverging from `git:HEAD`.
  6. **Verification gate:** `scripts/verify.sh` enforces `trim-2` SHA-256 immutability, tracked `package.lock`, boundary self-test + check (`cli`/`mcp` -> `service` only; `fasttest_core` `caps: []`), `blood check`, `blood test --release`, `blood build --release`, exact byte-for-byte help golden diffs, and both raw + Node SDK MCP conformance suites.
- **Consequences:**
  - Unstripped release binary drops from 14.16 MB (Rust) to 4.20 MB (Blood, 3.37x smaller).
  - Full `scripts/verify.sh` gate drops from ~182s (Rust) to <20s (Blood).
  - `trim-2/` remains untouched and read-only.

---

## ADR-040: Restore ADR-036 Text Rendering in Blood and Add Code-Quality Signals

- **Status:** Accepted (2026-12-24)
- **Context:** The Blood migration (ADR-039) preserved JSON envelopes, V1, exit codes, and `fp1` fingerprints, but left `packages/fasttest/src/service/render.blood` with a simplified text renderer. `render_read_text_for` dumped raw JSON for `failures`, `detail`, `status`, `plan`, `history`, `flaky`, `trust`, `cancel`, and `gc`/`reindex`/`doctor`. `render_run_text_for` omitted ADR-036 cause roll-up, diverse cause ordering, source-context chains (`src:`/`from:`/`guard:`/`def:`/`test:`/`subject:`/`args:`/`passes:`), and aligned `failures` text paging. In addition, agents diagnosing build, lint, and type-check failures lacked error-code badges, compiler `help:`/`note:` guidance, `regression` tags, passing-run lint warning counts, and build/lint-aware `next:` instructions.
- **Decision:** Text-only changes; JSON envelopes, `schema_version = 2`, V1 (ADR-007), exit codes (ADR-008), `fp1` fingerprints (ADR-006), and CLI help goldens do not change.
  1. **Module split (`packages/fasttest/src/service/render_text.blood`):** Pure text-analysis helpers (`CauseCluster`, `CodeHint`, `cause_key`, `mask_literals`, `is_thrown_error`, `select_diverse_order`, `failures_row_key`, `diagnostic_code_badge`, `details_for_text_with_limit`, `body_for_detail`, `fold_labels`, `render_read_text_structured`) live separately from `ExecFfi` source-inspection helpers (`FileCache`, `site_context_lines`, `causal_src_frame`, `thrower_caller`, `else_guard`, `guard_callee_def`, `test_frame_code`, `go_subject`). Every disk read is confined to `root` via `fasttest_core.distill.confine_path` (T4) and every emitted line passes through `derived_text` redaction.
  2. **ADR-036 parity in `render.blood` and `read.blood`:** Restores cause roll-up, `more causes:` listing, `+N similar [leaf...]` folding, `args:`/`passes:`/`src:`/`from:`/`guard:`/`def:`/`test:`/`subject:` lines, smart ±1 `site_context_lines`, compact argv rendering (stripping injected JUnit flags), structured read-command text (`failures`, `detail`, `status`, `plan`, `history`, `flaky`, `trust`, `cancel`, `doctor`/`gc`/`reindex`), and `failures` text-row paging aligned via `failures_row_key`.
  3. **Five additive code-quality signals in text output:**
     - **Rule/error-code badges:** Build, Lint, and TypeError diagnostics display `[code]` (such as `[TS2322]`, `[clippy::unwrap_used]`, `[F401]`, `[E0308]`) when `error_type` is present and not already at the start of the headline.
     - **Actionable `help:` and `note:` lines preserved:** `is_frame_noise` drops only Rust backtrace boilerplate (`note: run with \`RUST_BACKTRACE=`, `note: Some details are omitted`) rather than all `note:` lines.
     - **`regression` tag:** Group headers in run text and `failures` text print `regression` alongside `flaky` when a previously-passing test breaks.
     - **Lint warnings on passing runs:** Passing runs with `lint_warnings > 0` print `ok N passed, W warnings (Tms)` (or `ok, W warnings (Tms)`) instead of hiding warnings.
     - **Origin-aware `next:` guidance:** Failing runs whose invocation or groups are Build/Lint emit `next: fix the compile/lint errors above, then \`fasttest run\`` (CLI) or `run_tests` (MCP) instead of suggesting `fasttest rerun (failed tests only)`.
- **Tests:** `packages/fasttest/src/service/support_render_tests.blood` adds 6 regression tests covering rule-code badges + preserved `help:`/`note:` + build/lint `next:`, `regression` tag, passing-run `lint_warnings`, ADR-036 cause roll-up + `more causes:`, structured `failures`/`detail` text rendering, and `src:`/`from:`/`guard:`/`def:` causal chains.

## ADR-041: Remove vendored Go `trim-2` and RankHint sidecar; unify local and CI verification gates

- **Status:** Accepted (2026-12-24)
- **Context:** `trim-2/` was vendored third-party Go GBDT code (from `JuliusBrussee/caveman`) reachable only through the optional `tools/fasttest-trim/` Go sidecar (ADR-016, VAL-ECO-003). It made Go the largest language reported by GitHub Linguist for a pure Blood project, added a checksum guard to `scripts/verify.sh`, and required a second toolchain for an opt-in feature with no ranking-quality claim. Separately, `scripts/verify.sh` hardcoded a developer-local Blood path and skipped `blood pkg fetch` (which CI ran as a separate step), so a fresh local checkout could fail at `blood check` while CI passed; PRs could also be opened before local verification, causing avoidable remote CI failures.
- **Decision:**
  1. Delete `trim-2/`, `tools/fasttest-trim/`, `docs/engineering/trim-2.sha256`, `packages/fasttest/src/service/sidecar.blood`, and `packages/fasttest_core/src/distill/rank_hint.blood`. Remove `--rank-hint`, `[run] sidecar`, `sidecar_failed`, and their tests and help goldens. Supersedes the RankHint part of ADR-016 and VAL-ECO-003. Reporter plugins (`--plugin`, ADR-017) remain the only opt-in extension point.
  2. Bump `schema_version` from 2 to 3 and update all contract goldens, per AGENTS.md rule 6.
  3. Make `scripts/verify.sh` the single verification gate for local and CI: portable Blood discovery (PATH or `/home/hoang/.blood/bin/blood`), `blood pkg fetch` inside the gate, and a permanent `git ls-files '*.go'` guard so vendored Go cannot return. `.github/workflows/ci.yml` adds `permissions`, `concurrency`, and `timeout-minutes` and calls the same script with no extra checks.
  4. Add local pre-PR enforcement: `scripts/install-hooks.sh` enables `.githooks/pre-push` (runs `scripts/verify.sh`), and `scripts/create-pr.sh` refuses `main`/dirty tree, runs `scripts/verify.sh`, pushes, and only then calls `gh pr create`. `main` already requires the strict `verify` status check.
- **Tests:** `scripts/verify.sh` (no-Go guard, `blood check`, 240 Blood tests, build, help goldens, raw + Node MCP contract clients); updated `tests/contract/` goldens; `scripts/create-pr.sh` and `.githooks/pre-push` enforce the gate before push/PR.


---

## ADR-042: Evidence-preserving feedback (B5) — compression, provenance, honest paging, fail-closed selection

- **Status:** Accepted (2026-12-26)
- **Context:** After SEAPP2026, reviewers asked how validation works and whether fasttest is more than log truncation. fasttest already grouped failures by `fp_strict` and capped summaries at 4 KiB, but the cap was a blind head truncation: expected/actual values at the tail of a long message were cut first, L1 groups carried no origin/error-type/flags, ranking ignored regressions and evidence strength, stored evidence was written as `"{}"` and read back as heuristic, `raw` paging mixed original and redacted byte spaces, several read paths truncated before redacting (leaking secret prefixes), and selection/cache had silent-skip holes. This ADR defines the evidence-preserving method (B5 in the study design) without touching V1 (ADR-007), exit codes (ADR-008) or `fp1` fingerprints (ADR-006).
- **Decision:**
  1. **Grouping stays `fp_strict`** (ADR-006). Artifact context (test id, site, error type, expected/actual) remains addressable per occurrence; the presentation cluster is a hint that never merges. Over-splitting stays the safe direction.
  2. **Evidence-preserving compression** (`distill/evidence.blood`): within any byte cap, lines are selected by diagnostic priority — expected/actual/received/assert/error/diff lines first, header/blank lines never — kept in original order with `…` gap markers. A message that does not fit whole is compressed, never head-truncated. The same priority selection applies to text detail bodies, with a `+N more lines` marker when lines are dropped.
  3. **Budget levels carry provenance.** L1 now includes origin, error type and new/flaky/regression flags; L2 additionally includes the representative's minimum field evidence. `needs_raw` (omitted when false) marks a group whose stored message cannot support a diagnosis — heuristic-only evidence, empty message, fallback site without a line, bytes past the 8 KiB fingerprint cap (`message_overflow`, measured before capping and persisted in `fp_inputs_json`), or a message compressed at its shown level. Text output prints a `raw:` hint with the drill-down command for such groups.
  4. **Ranking** (ADR-006 order extended): origin, regression, new, non-flaky, stronger evidence, larger count, first-seen — implemented with `sort_by` instead of the previous O(n²) clone-heavy insertion sort.
  5. **Evidence persistence fixed:** per-field evidence is serialized on write and decoded per-field on read (legacy `"{}"` rows decode to heuristic, as before). Store reads no longer downgrade every group.
  6. **Honest paging:** `raw` pages in original byte space (`offset`/`next_offset`/`total_bytes`/`truncated` count raw bytes; `len` counts returned post-redaction bytes), reads files over 64 MiB through a ranged read with the true total, and `failures` reports the real hidden-test count and remaining groups on every page. `detail`'s 64 KiB cap covers the whole payload including message, fingerprint inputs and siblings (max 50 listed, rest `"+N"`).
  7. **Redact before you truncate.** Every read/excerpt path redacts first and caps after; excerpt lines are capped at 8 KiB before redaction so a secret is matched whole, then capped to 240 B for display. Text summaries never cut a line mid-secret.
  8. **Group refs:** `detail` accepts 12..64-hex fingerprints. Listed refs extend past 12 chars (16/24/32/full) only when two groups in one run collide on the 12-char prefix, so every listed ref resolves. Run-prefix matching retries ASCII-uppercased when the exact case matches nothing.
  9. **Fail-closed selection and cache:** unreadable graph inputs, `#[path]`/`include!(concat!(...))` includes, out-of-root path dependencies, submodule/skip-worktree tree states, and unhashable dependency trees all fall back to Full or no-cache instead of a confident subset/replay. Parser evidence derived from text scans is downgraded to `parsed` (location/frames), and exit-policy agreement no longer ignores incomplete artifacts or parsed facts.
  10. **Contract:** `schema_version` 3 → 4 with goldens updated in the same change (AGENTS.md rule 6). CLI flags, exit codes and MCP tool names are unchanged.
- **Why:** Token saving is only useful if the surviving bytes still decide the diagnosis. Head truncation optimizes bytes and deletes decisions; priority compression keeps the deciding lines. Provenance (`evidence`, `needs_raw`) lets a reader — human or LLM — know when to pay for raw bytes instead of guessing from a lossy summary, which is exactly the false-green risk validation asks about.
- **Failure modes / cost:** Compression can still drop a deciding line when many evidence lines compete for a tiny cap; the group is then marked `needs_raw` so the loss is visible, not silent. Extended refs are longer only on collision.
- **Reconsider when:** the B1–B5 comparison (raw / truncated / simple grouping / fasttest / evidence-preserving) shows a policy dominates on diagnosis accuracy under a fixed token budget; then re-tune priorities and caps from that data.
- **Tests:** distill evidence/budget/rank unit tests; read-path paging and redaction-order tests; group-ref collision/parse tests; per-adapter regression tests for the fail-closed parsing fixes; selection/cache fail-closed tests. `scripts/verify.sh` is the release gate.

---

## ADR-043: FastTest vNext — Zero-False-Pass Integrity Guards, Causal Clustering, and Self-Quantifying Contract

- **Status:** Accepted (2026-12-26)
- **Context:** Empirical baseline evaluation (`benches/vnext_eval.py`) exposed three structural gaps even after ADR-042:
  1. **False passes (3/29 = 10.34%):** exit-0 runs with fatal stderr (segfaults, panics, OOM, unhandled rejections, sanitizer aborts) passed as `verified: true` on `pytest`/`go`/`cargo`; `doctests_complete` was hardcoded `true` in `service/mod.blood`; `error_diagnostics()` omitted `ParseError`/`LintError`; Go retry overwrote earlier failures; malformed streams in Cargo/Go/Vitest/Jest/Playwright/dotnet and generic zero-diag exit-0 could misclassify; unwritable state dirs failed hard instead of degrading explicitly (`store_unavailable`, `verified: false`).
  2. **Cascading failure blind spots & tight-budget drops:** 500 cascading failures at `src/cascade.py:100..599` crowded out a unique root cause at `src/db_pool.py:9999` in JSON; 100 KB messages lost tail `expected`/`actual` tokens before compression because `cap_message` head-truncated at 8 KiB; `--summary-max-bytes 1024` dropped all groups; `python_crash_site` missed `at <path>.py:<line>` and `File "<path>.py", line <N>` forms.
  3. **Missing self-quantification & lossless pointers in JSON:** consumers could not tell compression ratio, root-cause vs. unclustered counts, truncated sections, integrity state, or raw log SHA-256 digests directly from the run envelope.
- **Decision:** Purely additive under `schema_version = 4` (no breaking changes to CLI flags, exit-code precedence ADR-008, V1 ADR-007, or `fp1` fingerprints ADR-006; `packages/fasttest_core` remains `caps: []`):
  1. **Strict Integrity State Machine (`fasttest_core.derive.IntegrityState`):** classifies every run into `pass | fail | flaky | crash | timeout | empty | malformed | unparsed | unverified`. Hardens V1 doctest completeness, skipped-all detection, unified `error_diagnostics()`, cross-runner fatal-stderr guard (`detect_fatal_stderr` / `apply_fatal_stderr_check`), Go retry flaky tracking, parser malformed-stream / UTF-16 / `UNPARSED` fallback hardening, fail-closed redaction, and read-only/unwritable store degradation (`store_unavailable`, `raw.retained: false`, `verified: false`, exit 7 or failure exit).
  2. **Byte-offset streaming parsers & bounded memory:** Cargo and generic adapters stream via byte offsets without line-splitting full 50 MB logs (`generic` 50 MB: 13.2 s → 0.72 s; `go` 50 MB: 3.3 s → 1.00 s). `cap_message` upgrades to evidence-preserving `compress_message` before the 8 KiB fingerprint cap, and `group_diagnostics` retains `.User` + tail frames within `MAX_FRAMES`.
  3. **Pure Causal Root-Cause Clustering (`fasttest_core.distill.causal`) & 3-Pass Budgeting (`budget.blood`):** groups failures by causal signature (normalized stack frame / error signature / site proximity) without modifying `fp_strict`, assigning `causal_id`, `causal_role` (`root_cause | cascading | standalone | unclustered_anomaly`), and `cluster_members`. `apply_budget` schedules primary Wave A (`RootCause`/`Standalone`) at L0 → L1 (with compact L1 fallback under tight budgets like 1024 B) ahead of `UnclusteredAnomaly` and Wave B (`Cascading`) siblings, reserving 1 byte for CLI trailing `\n` so full stdout strictly obeys `<= summary_max_bytes` UTF-8 bytes without splitting multi-byte codepoints.
  4. **Self-Quantifying Run Envelope & Lossless SHA-256 Pointers (`render.blood`):** adds `data.distill` (`raw_bytes`, `distilled_bytes`, `compression_ratio`, `raw_error_count`, `root_cause_clusters`, `unclustered_anomalies`, `truncated_sections`, `integrity_state`), `data.raw.{stdout_path,stderr_path,stdout_sha256,stderr_sha256}`, and `groups[].{causal_id,causal_role,cluster_members}` (plus compact single-line telemetry in text mode).
- **Verification:** `scripts/verify.sh` (305/305 Blood tests, release build, help goldens, 41/41 raw + 41/41 Node MCP = 82 checks) and `benches/vnext_eval.py --suite all --fail-on-gate` (0/43 = 0.00% false passes including unwritable/read-only state-dir degradation and unparsed wrap classification, 16/16 `<4 KiB`/1024 B cap/UTF-8/exp/loc with 0 secret leaks and 8/8 `distill` audit, 10/10 multi-language recall, 1.00 separated purity on 500-cascade in both JSON & Text, 3/3 lossless raw SHA-256 across disk/CLI/JSON).
