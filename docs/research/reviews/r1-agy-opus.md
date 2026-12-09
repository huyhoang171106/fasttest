# fasttest — Independent Architecture Review, Round 1 (agy)

Reviewer inputs: `docs/research/REVIEW_BRIEF.md`, `AGENTS.md`, `CLAUDE.md`, `docs/engineering/{DECISIONS,STANDARDS,VERIFY}.md`, `scripts/verify.sh`, the public surface of `trim-2/`, and runner probes on this machine (2026-12-09).
Not read: `docs/architecture/`, the plan file outside the repo, `.env`, `openkodo.txt`.

---

## 0. Verdict in twelve lines

1. Keep one binary and make it a 4-crate Cargo workspace. The compiler then enforces the layering that STANDARDS §1.1 currently leaves to `[review]`.
2. Keep the core synchronous. Write the MCP server by hand on threads; `rmcp` is not worth tokio plus a fast-moving major version for a tools-only stdio server. (Q3, D8)
3. `unsafe_code = "forbid"` and the pre-approved `libc` conflict: `killpg` and `prctl` need `unsafe`, and `forbid` cannot be relaxed per module. Replace `libc` with `rustix` (safe wrappers) and add `signal-hook`.
4. Use `Command::process_group(0)` instead of `setsid`. Add a per-run supervisor that is a Linux child subreaper, so descendants that escape with `setsid`/double-fork are still killed. Send child stdout/stderr straight to files, not pipes.
5. Signal escalation is SIGINT → SIGTERM → SIGKILL, not SIGTERM → SIGKILL. SIGINT lets pytest and nextest write partial reports.
6. Flag injection (Q1) has three tiers: argv rewrite only when argv *is* the runner; env injection for wrappers (`PYTEST_ADDOPTS`, `GOFLAGS=-json`, both verified through a wrapper script); otherwise text fallback with `parse_confidence: "low"`.
7. One shared JUnit-XML core parser covers nextest, pytest, surefire, Gradle, jest-junit and vitest-junit. Runner-native JSON and fasttest-shipped reporter plugins are enrichers on top.
8. Rework D4. Group identity must be *strict*: crash site plus kind plus a message with only volatile tokens masked. Masking numbers and quoted strings belongs to an advisory *cluster* level that is labeled and never merges. Keep a separate line-free `fp_stable` for cross-run history.
9. Challenge D5. `pytest --lf` is rerun, not affected selection. `cargo test -p <changed>` misses reverse dependents. Diff against the **tree hash of the last full green run**, not `HEAD`.
10. Every summary carries `scope` (`full|affected|rerun|filtered`). Only a passing `full` run at the current tree is "verified green".
11. Exit codes: define precedence, add `6 = fasttest internal error`, and classify "command ran but produced zero tests or a tool/infra error" explicitly. Today that case has no code.
12. MCP needs 6 tools, not 4. Add `get_run_status` for detached long runs (client tool-call timeouts) and `read_raw` for bounded raw slices. A child must never inherit the MCP server's stdin or stdout.

---

## 1. Evidence gathered (probes run here, not taken from the brief)

All probes ran in a scratch dir outside the repo.

| # | Probe | Observation | Consequence |
|---|---|---|---|
| E1 | `cargo test` (rustc 1.98.1), failing `assert_eq!` and index panic | Panic header is now `thread 'tests::bad_eq' (115) panicked at src/lib.rs:6:27:`. A thread id was added to the format. | Text regexes written against older docs (`thread '…' panicked at`) silently miss. This is real format drift in the exact parser D3 relies on. Fingerprint masking must include `(\d+)` thread ids. |
| E2 | `cargo test --message-format=json` | `{"reason":…}` JSON lines and libtest text interleave on **stdout**. | One stdout stream needs a line demultiplexer: lines starting with `{"reason":` go to the cargo parser, the rest to the libtest parser. |
| E3 | `cargo nextest run` with junit configured | The JUnit file is written to `<workspace>/target/nextest/<profile>/junit.xml` **even with `CARGO_TARGET_DIR=/tmp/...`**. | Do not guess report paths. |
| E4 | `--tool-config-file fasttest:<file>` with `[store] dir = "/abs/run/dir"` plus `[profile.fasttest.junit]`, and `--profile fasttest` | The report lands at `/abs/run/dir/fasttest/junit.xml`, and the user's `.config/nextest.toml` is untouched. | This is the clean nextest injection path. |
| E5 | nextest names vs libtest names | nextest says `probe::probe$tests::ok`, libtest says `tests::ok`, junit says `classname="probe" name="tests::ok"`. | A canonical `TestId` is required, or history and flaky stats break when the user switches runners. |
| E6 | nextest exit code | 100 on test failure. `cargo test` exits 101. | Never map child exit codes by value; derive status from parsed results plus the exit code being non-zero. |
| E7 | nextest JUnit `<failure message=…>` | It contains `thread 'tests::bad_panic' (105) panicked at src/lib.rs:7:65`. | The volatile thread id appears inside the message, so it must be masked. |
| E8 | pytest 9.1.1 `--junitxml`, default family | `<testcase>` has only `classname`, `name` and `time`. **No `file` or `line`.** | `-o junit_family=xunit1` is needed for `file`/`line`. |
| E9 | pytest xunit1 | `line` is **0-based** (`test_ok` defined on line 3 reports `line="2"`). Traceback text is 1-based. | An off-by-one trap for snippets. Golden tests must pin it. |
| E10 | pytest frames | Frames appear only inside the `<failure>` text body (`helper.py:2: ValueError`). | Even the "machine-readable" path needs a text parser for frames, which is the argument for a pytest reporter plugin later (§7.4). |
| E11 | pytest collection error in one file | The whole session aborts with exit 2. The junit holds one `<error message="collection failure">` and zero tests ran. | The summary must say "0 tests ran: collection error", not "1 failure". `not_run` must be representable. |
| E12 | `PYTEST_ADDOPTS="--junitxml=… -o junit_family=xunit1" ./run.sh` (wrapper script) | The report was written. | Env injection works through `npm test`/`make`-style wrappers. |
| E13 | `go test -json` (Go 1.27.1) | `output` events now carry `OutputType: "error"\|"frame"`. Error lines use a bare basename: `p_test.go:4: Div = 2, want 3`. | The structure helps. Basenames must be resolved against `Package` → directory (`go list`). |
| E14 | Go panic in one test | The binary aborts. Later tests in that package emit no events. | `run` events without a terminal event mean `not_run`/crashed, never passed. |
| E15 | `GOFLAGS=-json go test ./...` | JSON is emitted. `go build` with the same GOFLAGS still succeeds. | Env injection works for Go through wrappers. |
| E16 | Inherited `TMPDIR` pointing to a missing dir | `go test` printed one non-JSON line (`creating work dir`), exited 1, and produced zero test events. | This is a "tool/infra error" class distinct from test failure and from spawn failure. It needs its own status. |
| E17 | Kernel environment | cgroup v2 (`cgroup2fs`), the shell runs inside a systemd user scope, `ptrace_scope=1`. | cgroup kill is possible as an opt-in. The subreaper path needs no privileges. |
| E18 | `trim-2/` | A Go library (`package trim`, `Compress(context, query, Options)`) with an embedded 3.5 MB two-stage GBDT model. No `main`. | It **is ML** (a gradient-boosted forest), so the hard constraint keeps it off the critical path. It can only ship as an optional sidecar (§16). |

Not verified here: vitest JSON shape (vitest is not installed globally), Jest, TRX, rmcp internals.

---

## 2. Challenges to the draft decisions

| Item | Verdict | Reason | Replacement |
|---|---|---|---|
| D1 single crate | **Change** | Layering is enforced by `[review]` plus a proposed `rg` script. Crates make illegal imports fail to compile. | 4-crate workspace, one binary (§4). |
| D2 deterministic | Keep | — | Also: trim-2 is ML, so opt-in only. |
| D3 machine-readable | Keep, sharpen | E1/E7 show libtest text drift. E8–E10 show "machine-readable" pytest still needs text parsing. | JUnit core plus enrichers plus tiered injection (§7). Prefer nextest's structured output **only when the user ran nextest**. Never swap `cargo test` → nextest silently: nextest skips doctests and isolates per process. |
| D4 fingerprint | **Change** | (a) "First user frame" is ambiguous (outermost test frame or innermost crash site). (b) Masking quoted strings merges `KeyError: 'user_id'` with `KeyError: 'email'` at one site, and masking numbers merges `status 500` with `status 404` in a shared helper. Both break the hard constraint. (c) `file:line` breaks history whenever someone edits above the line. | Strict group plus advisory cluster plus line-free stable fingerprint, all versioned (§8). |
| D5 native affected | **Change** | `--lf` is rerun. `cargo -p` needs the reverse-dep closure. The baseline is undefined. | A tiered selector with confidence levels, a baseline tree hash and an explicit fallback-reason list (§10). |
| D6 no result cache | Keep | It is correct. Also report runner-level caching honestly: `go test` prints `(cached)`. | `cached: true` per result. Opt-in `-count=1` advice. |
| D7 raw persisted | Keep, tighten | "Always recoverable" contradicts any retention policy (Q4). | Recoverable within retention. A pruned run returns an `error.code = "raw_pruned"`, never a silent empty result. Child output goes **directly to files** (§6). |
| D8 sync | Keep | Process supervision is blocking by nature. Threads are enough. | Hand-written MCP on threads (§12). |
| STANDARDS §2.4 `libc` and §2.1 `forbid(unsafe)` | **Conflict** | `libc::killpg` and `prctl` are `unsafe fn`. `forbid` cannot be overridden by an inner `allow`. | `rustix` (safe `kill_process_group`, `set_child_subreaper`, `pidfd_open`), `signal-hook`. Remove `libc`. |
| §3 `setsid` | **Change** | `setsid` drops the controlling terminal, and Ctrl-C then never reaches the child. `process_group(0)` is safe std (1.64+) and needs no `pre_exec` (which is `unsafe`). | `process_group(0)`, stdin `/dev/null`, forward signals, subreaper sweep. |
| §3 SIGTERM, 2 s, SIGKILL | Change | pytest writes junit at session finish on KeyboardInterrupt, and nextest cancels cleanly on SIGINT. | SIGINT (grace 2 s) → SIGTERM (2 s) → SIGKILL. Configurable. |
| §3 success rule "≥ 1 test" | Refine | Build-only commands (`tsc`, `cargo build`) have no tests by design. | `InvocationKind::{Test, Build, Lint}`. Build/Lint success means exit 0, parsed, and zero error-severity diagnostics. |
| §5 exit codes | Refine | No code for zero tests, tool error or internal crash. No precedence. | §11.3. |
| §5 four MCP tools | Extend | Long suites exceed MCP client tool-call timeouts. Raw access needs a bounded reader. | 6 tools (§12). |
| Q2 separate diagnostics | Answer: unified | One ranking/budget pass. Build errors must outrank test failures (nothing runs until they are fixed). | One `groups` array with an `origin` discriminator (§5). |

---

## 3. Overall architecture

```mermaid
flowchart LR
  subgraph bin["fasttest (bin crate)"]
    CLI[cli] --> SVC[service]
    MCP[mcp] --> SVC
    SVC --> SEL[select: git and graph]
    SVC --> CFG[config]
  end
  SVC --> EXEC["fasttest-exec: supervisor"]
  SVC --> CORE["fasttest-core: adapters, distill, model"]
  SVC --> STORE["fasttest-store: SQLite"]
  STORE --> CORE
  EXEC -->|"stdout/stderr/report files"| RUNDIR[(".fasttest/runs/N/")]
  CORE -->|"reads via BufRead handed in"| RUNDIR
```

Run lifecycle (one `Service::run`):

1. **Resolve.** Parse argv or a preset. Canonicalize cwd and the repo root. Allocate a run row with `status='running'`. This row exists before spawn, so a crashed fasttest leaves evidence.
2. **Plan.** `Registry::detect` picks an adapter, then `Adapter::plan` returns an `ExecPlan`: the effective argv, env additions, a tool-config file to write, expected artifacts, the inner-tool timeout flags and the kill policy.
3. **Snapshot.** Compute the tree hash (§10.2) and record tool versions (cached per binary path plus mtime).
4. **Execute.** The supervisor spawns into its own process group. stdout and stderr go to files. It enforces wall, idle and output-size limits and emits progress from a tail reader.
5. **Parse.** The adapter streams events (`TestResult`, `Problem`, `RunMeta`) from the artifact readers into an `EventSink`. Memory stays bounded.
6. **Distill.** Normalize, classify frames, fingerprint, group, cluster, rank, snapshot snippets.
7. **Persist.** One SQLite transaction. Then update the run row to its terminal status.
8. **Render.** Budgeted JSON (`--json`/MCP) or text. Compute the exit code.

Rule: steps 5–8 run even after a timeout, interrupt or crash. Partial data is still data, and the status says why it is partial.

---

## 4. Crate boundaries

```
crates/
  fasttest-core/    pure: model types, Adapter trait + adapters, distill (normalize, frames, fp, group, budget)
                    deps: serde, serde_json, regex, quick-xml, sha2, thiserror
  fasttest-exec/    process supervision (Linux first, macOS degraded)
                    deps: rustix, signal-hook, thiserror
  fasttest-store/   SQLite schema, migrations, queries
                    deps: rusqlite(bundled), fasttest-core, thiserror
  fasttest/         bin: service, cli (clap), mcp (hand-written), select (git, cargo metadata, go list), config
                    deps: all of the above, clap, anyhow (main.rs only), toml (config; see §11.4)
```

Enforcement:
- `[type]` A crate cannot import what it does not depend on. `fasttest-core` cannot touch SQLite or processes.
- `[lint]` A `clippy.toml` in `fasttest-core` sets `disallowed-methods` for `std::fs::*`, `std::process::Command::new` and `std::env::var`. Adapters receive `&mut dyn BufRead`, never paths. This makes "adapters never touch the filesystem" a lint instead of a review comment.
- `[lint]` `unsafe_code = "forbid"` in every crate, which works only because `rustix` replaces `libc`.

Why not more crates: separate adapter crates per ecosystem add Cargo.toml churn and buy no enforcement, since they share one model. Why not fewer: the exec crate has the only OS-specific code. Isolating it gives a natural seam for macOS and a future Windows (Job Objects) without `cfg` noise elsewhere.

Cost: about 4 manifests and `pub` APIs between crates. With `[workspace.lints]`, lint config is written once.

---

## 5. Core abstractions and data model (`fasttest-core::model`)

```rust
/// Per-repo monotonically increasing; short and cheap for agents ("run 57").
#[derive(Copy, Clone, Serialize, Deserialize)] pub struct RunId(pub u64);
/// "57.3": run-local group ordinal. Stable within a run, rendered as a string.
pub struct GroupRef { pub run: RunId, pub ord: u32 }

pub enum InvocationKind { Test, Build, Lint }
pub enum Scope { Full, Affected { tier: SelTier }, Rerun { of: RunId }, Filtered, Unknown }

pub enum RunStatus {
    Passed,              // verification complete for `scope`
    PassedWithFlaky,     // passed only after runner retries; listed first
    Failed,              // ≥1 failure, error or error-severity diagnostic
    NoTests,             // ran, exited, zero tests collected/executed
    ToolError,           // started, but the tool failed before producing results (E16)
    Unparsed,            // exit 0 but the adapter could not verify (raw kept)
    Timeout { kind: TimeoutKind },   // Wall | Idle | OutputLimit
    Interrupted,         // user Ctrl-C or MCP cancel
    Crashed { signal: i32 },         // child killed by a signal not sent by us
    SpawnFailed { errno_kind: String },
}

pub struct TestId {                  // canonical, runner-independent (E5)
    pub ecosystem: Ecosystem,        // Rust | Python | Go | Js | Jvm | Dotnet
    pub suite: String,               // crate/target, python file, go package, js file
    pub path: Vec<String>,           // ["tests","bad_eq"] / ["TestSub","case_1"]
    pub params: Option<String>,      // "a" for test_param[a]
}   // Display: "rust:probe/lib::tests::bad_eq", "py:test_a.py::test_param[a]"

pub enum Outcome { Pass, Fail, Error, Skip, XFail, XPass, NotRun }   // Error = setup/teardown/collection
pub struct TestResult { pub id: TestId, pub outcome: Outcome, pub duration_ms: Option<u32>,
                        pub attempt: u8, pub cached: bool }

pub enum Origin { Test, Build, Lint, Collection, Crash, Infra }
pub enum Severity { Error, Warning, Note }

pub struct Problem {                 // one occurrence; a test may emit several
    pub origin: Origin,
    pub severity: Severity,
    pub test: Option<TestId>,
    pub kind: String,                // "AssertionError", "panic", "E0308", "TS2345"
    pub message: String,             // capped at 8 KiB; full text via raw_ref
    pub location: Option<Location>,  // innermost user frame / compiler primary span
    pub frames: Vec<Frame>,          // capped at 64; ordered innermost-first
    pub raw_ref: RawRef,             // traceability to bytes (hard constraint)
}
pub struct Location { pub file: SrcPath, pub line: u32, pub col: Option<u32> } // 1-based always (E9)
pub enum SrcPath { Repo(String) /* relative */, External(String) /* abs, never read */ }
pub struct Frame { pub loc: Location, pub function: Option<String>, pub class: FrameClass }
pub enum FrameClass { User, TestCode, Vendor, Stdlib, Runtime, Unknown }
pub struct RawRef { pub artifact: ArtifactKind, pub byte_start: u64, pub byte_end: u64 }
pub enum ArtifactKind { Stdout, Stderr, Report(u8) }

pub struct Group {
    pub r#ref: GroupRef,
    pub fp_strict: Fp, pub fp_stable: Fp, pub cluster: Option<u32>,
    pub origin: Origin, pub kind: String, pub template: String,
    pub occurrences: Vec<u32>,       // indices into the run's Problem list: never empty
    pub tests: Vec<TestId>,
    pub history: HistoryTag,         // New | Persisting{since: RunId} | Regressed{last_pass: RunId} | FlakySuspect
    pub snippet: Option<Snippet>,    // captured at run time, with file sha256
}
pub struct Counts { pub total: u32, pub passed: u32, pub failed: u32, pub errors: u32,
                    pub skipped: u32, pub not_run: u32, pub diagnostics_error: u32 }
```

Design notes:
- **Every `Group` has a non-empty `occurrences` list, and every occurrence has a `RawRef`.** The traceability constraint becomes a type invariant: `Group::new(first: u32)` takes the first occurrence, so an empty group cannot be built.
- `SrcPath::External` is never opened for snippets. This is a security property (§14).
- Q2 resolved: build errors, lint findings, collection errors and test failures are all `Problem`s. `Origin` drives ranking.

---

## 6. Execution engine (`fasttest-exec`)

### 6.1 Interface

```rust
pub struct ExecSpec {
    pub argv: Vec<OsString>, pub cwd: PathBuf,
    pub env_set: Vec<(OsString, OsString)>, pub env_unset: Vec<OsString>,
    pub stdout_path: PathBuf, pub stderr_path: PathBuf,       // created O_EXCL, mode 0600
    pub limits: Limits,
}
pub struct Limits {
    pub wall: Option<Duration>,          // default 20 min; 0 disables
    pub idle: Option<Duration>,          // default off (long links are silent)
    pub max_output_bytes: u64,           // default 512 MiB across both files
    pub escalation: Vec<(Signal, Duration)>,  // default [(INT,2s),(TERM,2s)] then KILL
    pub pre_kill: Option<Signal>,        // e.g. QUIT for Go to dump goroutines (opt-in)
}
pub enum Termination {
    Exited(i32), Signaled(i32),
    TimedOut { kind: TimeoutKind, killed_by: Signal },
    Cancelled { killed_by: Signal },
    SpawnFailed(std::io::ErrorKind),
}
pub struct ExecOutcome {
    pub termination: Termination, pub wall: Duration,
    pub stdout_bytes: u64, pub stderr_bytes: u64,
    pub orphans_killed: u32,             // descendants that escaped the group
    pub max_rss_kb: Option<u64>,         // from wait4 rusage
}
pub enum ExecEvent { Started { pid: u32 }, Output { stream: Stream, new_bytes: u64 }, Escalating(Signal) }

pub fn execute(spec: &ExecSpec, cancel: &CancelToken,
               on_event: &mut dyn FnMut(ExecEvent)) -> ExecOutcome;
```

### 6.2 Mechanics and reasons

| Mechanism | Choice | Reason / failure mode avoided |
|---|---|---|
| Group | `Command::process_group(0)` | Safe std. Keeps the controlling TTY, unlike `setsid`. One `killpg` reaches the whole normal tree. |
| stdin | `Stdio::null()` | A background process group reading the TTY gets SIGTTIN and **hangs forever**. In MCP mode an inherited stdin would **consume JSON-RPC frames**. |
| stdout/stderr | Opened files handed to the child directly; no pipes | (a) Raw output survives a SIGKILL/OOM of fasttest itself, which keeps D7 true even then. (b) No pipe-EOF hang when a grandchild keeps the write end open (common with test servers, esbuild, watchers). (c) No reader-thread backpressure deadlock. (d) Zero copies. Cost: no exact stdout/stderr interleaving order. Structured adapters do not need it, and the text fallback parses each stream on its own. |
| Progress | Tail reader polls file sizes every 250 ms and feeds an incremental parser for streaming formats (go `-json`, nextest libtest-json, cargo JSON) | MCP progress notifications and the CLI status line need no pipes. |
| Wait | `pidfd_open` + `poll` with timeout (rustix). Fallback: `try_wait` every 50 ms (macOS, old kernels) | No busy loop. No PID-reuse race. |
| Escaped descendants | `prctl(PR_SET_CHILD_SUBREAPER)` on the supervisor. After the main child exits: read `/proc/self/task/*/children`, SIGTERM then SIGKILL every leftover, reap, repeat until empty (cap of 10 rounds) | Processes that `setsid()`/double-fork leave the group, and `killpg` misses them. With a subreaper they reparent to us. `orphans_killed > 0` is reported as a warning ("test leaked N processes"), which is useful signal in itself. |
| Hard isolation (opt-in) | `--isolate=cgroup`: run under `systemd-run --user --scope` and kill via `cgroup.kill` | The only kill-everything guarantee on Linux (E17: cgroup v2 is available). Opt-in because it needs systemd user and adds ~30 ms. |
| Guard | `GroupGuard { pgid, armed }` with `Drop` → killpg(KILL) + sweep | A panic or early return cannot leak the tree (STANDARDS §2.3). |
| Ctrl-C on CLI | `signal-hook` flag. The first SIGINT starts the escalation and still writes the summary (`Interrupted`). A second SIGINT skips to SIGKILL | Matches user expectation and §3. |
| Output cap | The tail reader sees size > `max_output_bytes`, then escalates with `TimeoutKind::OutputLimit` | A runaway `println!` loop cannot fill the 31 GB disk (brief: disk is 94 % full). |
| Inner timeouts | The adapter injects runner timeouts slightly below fasttest's wall limit: go `-timeout=<wall-15s>` (Go dumps all goroutines itself), pytest `-o faulthandler_timeout=<wall-15s>` (built in; dumps Python stacks), nextest `slow-timeout` in our tool-config | On a hang the agent gets *where it hung*, not just "timeout". |
| Signals in results | `Signaled(9)` with no escalation from us → `Crashed{9}` plus the hint "possible OOM kill". Read `memory.events` when `--isolate=cgroup` | Distinguishes our kills from the kernel's. |

### 6.3 Supervisor process model

- **CLI:** the fasttest process is the supervisor (subreaper set once at startup).
- **MCP server:** each run re-execs `fasttest __supervise <run_dir>`, which becomes subreaper for that run only. Reasons: (1) orphan attribution stays per run while several runs or reads are in flight; (2) the supervisor sets `PR_SET_PDEATHSIG=SIGTERM` on itself (safe, own process) and re-checks `getppid()` to close the race, so a killed MCP server still tears down its runs; (3) detached runs (`--detach`) survive the agent's turn and write `status.json` atomically (write tmp, `rename`) when done.
- Contract between server and supervisor: the run dir plus the SQLite run row. No pipes, no shared memory.

### 6.4 Failure modes covered by tests (runner integration tests, real `sh -c`)

Grandchild holds stdout open; grandchild `setsid`s and sleeps; child ignores SIGINT and SIGTERM; child reads stdin; child prints 2 GB; child prints invalid UTF-8 and a 10 MB single line; child exits 0 while a daemon lingers; argv0 missing (ENOENT → `SpawnFailed`); cwd missing; permission denied (EACCES); timeout at 0.5 s; double Ctrl-C; fasttest SIGKILLed mid-run (next start marks the run `abandoned` and the raw files are intact).

---

## 7. Adapter architecture

### 7.1 Trait (in `fasttest-core`, pure)

```rust
pub trait Adapter: Sync {
    fn id(&self) -> AdapterId;                         // "pytest", "cargo-test", "nextest", "go", "vitest", "tsc", "junit"
    fn version(&self) -> u16;                          // bump when parse output changes; stored per run
    fn detect(&self, inv: &Invocation) -> Detection;   // Exact | Wrapped | No
    fn plan(&self, inv: &Invocation, run_dir: &RunDirLayout) -> Result<AdapterPlan, PlanError>;
    fn parse(&self, input: &mut ParseInput<'_>, sink: &mut dyn EventSink) -> Result<ParseReport, ParseError>;
    fn rerun(&self, inv: &Invocation, tests: &[TestId]) -> Result<RerunPlan, PlanError>;
}
pub struct Invocation { pub argv: Vec<String>, pub cwd_rel: String, pub env_keys: Vec<String> }
pub struct AdapterPlan {
    pub argv: Vec<String>,                  // possibly unchanged
    pub env_set: Vec<(String, String)>,
    pub files: Vec<(RelPath, String)>,      // e.g. nextest tool-config TOML, written by the service
    pub expected: Vec<ExpectedArtifact>,    // report paths inside run_dir
    pub injection: Injection,               // Argv | Env | ToolConfig | None (text fallback)
    pub kind: InvocationKind,
    pub inner_timeout_flags: Vec<String>,
}
pub struct ParseInput<'a> { pub stdout: &'a mut dyn BufRead, pub stderr: &'a mut dyn BufRead,
                            pub reports: Vec<(&'a ExpectedArtifact, Option<&'a mut dyn BufRead>)>,
                            pub exit: ExitSummary }
pub trait EventSink { fn result(&mut self, r: TestResult); fn problem(&mut self, p: Problem); fn meta(&mut self, m: RunMeta); }
pub struct ParseReport { pub confidence: Confidence /* High|Medium|Low */, pub warnings: Vec<String>,
                         pub missing_artifacts: Vec<String>, pub incomplete: bool }
```

`detect`/`plan`/`parse` are pure functions of their inputs, so golden tests need no processes. Affected selection is **not** on this trait: it needs IO (git, `cargo metadata`, `go list`) and lives in the bin crate as `Selector` implementations (§10).

### 7.2 Injection tiers (answers Q1)

1. **Argv rewrite only when `detect == Exact`.** argv[0..k] is the runner: `pytest`, `python -m pytest`, `uv run pytest`, `cargo test`, `cargo nextest run`, `go test`, `npx vitest`/`vitest run`, `npx jest`, `tsc`, `mvn test`.
2. **Env or tool-config for wrappers** (`npm test`, `make test`, `just test`, `./scripts/test.sh`):
   - pytest: `PYTEST_ADDOPTS` (E12)
   - go: `GOFLAGS=-json` (E15)
   - nextest: `NEXTEST_PROFILE` + tool-config via env (verify the env var name before relying on it; argv `--tool-config-file` is verified, E4)
   - maven: surefire writes XML by default; discover `target/surefire-reports/*.xml` with mtime ≥ run start
   - vitest/jest/cargo test: no env hook → tier 3
3. **Text fallback.** Per-runner text parsers plus a generic `file:line:col: error:` parser. `confidence: Low`, stated in the summary.

Collision rules: if the user already passes `--junitxml=X`, `--reporter=…` or `--message-format`, never override. Read the user's artifact path when it can be resolved, otherwise drop to tier 3. Multiple pytest invocations inside one wrapper overwrite one junit file. Detect this by the junit timestamp/testcase count disagreeing with the stdout summary line, mark `incomplete`, and fix it for real with the plugin (§7.4).

`fasttest run --explain -- <cmd>` prints the plan (effective argv, env, artifacts, injection tier) and spawns nothing. Agents and humans can then audit what fasttest changes.

### 7.3 Priority matrix

Score = agent frequency × structured-output quality × local fixture capture possible today (brief: tsc and dotnet are not installed).

| Pri | Adapter | Primary source | Secondary | Fixture today? | Notes |
|---|---|---|---|---|---|
| P0 | **junit core** | JUnit XML (quick-xml, streaming) | — | yes (nextest, pytest, surefire) | One parser, five ecosystems. Build first. |
| P0 | cargo-test | `--message-format=json` (build) + libtest text (tests), demuxed on one stdout (E2) | — | yes | Doctests have their own header format. Test it. |
| P0 | nextest | tool-config junit (E4) | libtest-json stream for progress (experimental, env-gated) | yes | Retries → `PassedWithFlaky`. |
| P0 | pytest | junit xunit1 (E8/E9) | stdout summary line for totals and collection errors (E11) | yes | Plugin in P4. |
| P0 | tsc | `--pretty false` text (`file(l,c): error TSnnnn: msg`) | — | needs local `npx tsc` | Stable for years; regex acceptable here. |
| P1 | go | `go test -json` (E13–E15) | `go build -json` | yes | Go is installed and the format is stable and rich. **Promote above vitest.** |
| P1 | vitest | `--reporter=json --outputFile` | `vitest related` for selection | needs a project install | Keep the default reporter as well so the human view stays intact. |
| P1 | generic-diag | `path:line:col: (error\|warning): msg` | — | yes | Covers rustc text, gcc/clang, eslint-unix, mypy, ruff concise. |
| P2 | jest | `--json --outputFile` | `--findRelatedTests` | needs install | |
| P2 | maven | surefire XML via junit core | `[ERROR]` compiler lines | yes (mvn 3.8.7) | Q5: yes, at P2. Nearly free given junit core. |
| P2 | linters | `ruff --output-format json`, `eslint -f json`, `mypy -O json`, `clippy` via cargo JSON | — | partial | `InvocationKind::Lint`. |
| P3 | gradle | JUnit XML in `build/test-results` | — | no | |
| P3 | dotnet | TRX | — | **no**, so defer (fixture rule) | |

### 7.4 Reporter plugins (P4): the long-term primary source

Ship tiny, fasttest-owned reporters written into the run dir at plan time:
- **pytest plugin** (`-p fasttest_reporter` via `PYTEST_ADDOPTS` plus `PYTHONPATH=<run_dir>/py`). It appends JSONL with `O_APPEND` per process, so it is xdist-safe and multi-invocation-safe. It records the collected count (`not_run` exact), `longrepr.reprcrash` (the exact innermost crash path, line and message: an ideal fingerprint input with no traceback text parsing), and setup/teardown phase.
- **vitest/jest reporter** (`--reporter=<run_dir>/js/reporter.mjs` in addition to the default). It writes structured locations and errors.

Reasons: they read stable public hook APIs, give exact data and replace E8–E11 workarounds. Cost: code in two more languages, versioned with the adapter. Fallback to junit when the plugin fails to load (the plugin writes a `hello` record first, and its absence triggers fallback).

---

## 8. Diagnostic pipeline and fingerprinting

### 8.1 Stages (all in `fasttest-core::distill`, framework-agnostic)

1. **Normalize text:** strip ANSI CSI and OSC (including OSC 8/52), CR handling, invalid UTF-8 → U+FFFD (lossy for display only; raw untouched), 64 KiB line cap with `…[+N bytes]`.
2. **Normalize paths:** absolute → repo-relative when under the root (after canonicalization). Map `/rustc/<hash>/`, GOROOT, `site-packages`, `node_modules`, `~/.cargo/registry`, `.venv` to `External` and class `Stdlib`/`Vendor`/`Runtime`.
3. **Classify frames:** `TestCode` (in test dirs or test files per ecosystem convention) vs `User` vs the rest. Each adapter supplies ordering so frames are innermost-first.
4. **Pick the site:** innermost `User` frame. Else innermost `TestCode` frame. Else the compiler primary span. Else none.
5. **Fingerprint** (§8.2).
6. **Group** by `fp_strict`. **Cluster** groups by `cluster_key`. **Tag history** from the store (new, persisting, regressed, flaky-suspect).
7. **Snippet capture:** read ±2 lines around the site from the working tree **at run end**, store the text plus the file sha256. `detail` re-hashes and warns "file changed since run 57" instead of showing wrong lines.
8. **Rank:** `Build`/`Collection` errors first (they block everything), then `Crash`, then `New`, then `Regressed`, then `Persisting`, then `FlakySuspect`. Within a tier, by occurrence count desc, then first raw offset asc. Deterministic (no HashMap iteration order).
9. **Budget render** (§8.3).

### 8.2 Fingerprints (replaces D4)

```
VOLATILE  = ANSI | 0x[0-9a-f]{6,} | UUID | ISO-8601/epoch timestamps | durations (\d+(\.\d+)?(ns|µs|ms|s))
          | thread ids "thread '…' (\d+)" (E1,E7) | goroutine N | pid=N | 127.0.0.1:N / localhost:N
          | temp dirs (/tmp/…, pytest-of-*/pytest-N, /var/folders/…) | repo-absolute prefix
LITERALS  = VOLATILE + all numbers + quoted strings ('…', "…", `…`)

fp_strict = sha256("fp1\0" origin \0 kind \0 site_file:site_line \0 mask(first_line(message), VOLATILE))
fp_stable = sha256("fp1\0" origin \0 kind \0 site_file \0 site_symbol_or_test_id \0 mask(msg, LITERALS))
cluster   = (origin, kind, site_file:site_line, mask(msg, LITERALS))      // advisory only
```

- **Group = `fp_strict`.** Only volatile tokens are masked, so `KeyError: 'user_id'` and `KeyError: 'email'` stay separate groups. Over-splitting is the safe failure direction under the hard constraint.
- **Cluster** is a presentation hint. Groups sharing a cluster render as one block with a `variants` list. In the E10 probe, `test_raise('zz')`, `test_param[a]` and `test_param[b]` are three strict groups in one cluster: "ValueError at helper.py:2, 3 variants: 'zz', 'a', 'b'". That is as compact as one merged group, and nothing is merged. The JSON says `"cluster_reason": "same site, kind and message template"`.
- **`fp_stable`** has no line number, so history survives edits above the site. It is used for flaky stats, regression detection and "seen before in run N".
- **`fp1` version prefix.** A future algorithm change writes `fp2` rows instead of silently merging history. The store keeps `fp_version`.
- Multi-line messages (Rust `assert_eq!` left/right, pytest `+ where`): only the first line enters the fingerprint, and the rest becomes `detail`. Values like `left: 4 right: 5` show up as variants, never as identity.
- Compiler cascades: tsc/rustc emit root errors before derived ones. Rank keeps raw order within the build tier. No "root-cause inference" in the MVP (that needs a model and stays out of scope, D2).
- A property test (proptest) asserts `fp_strict` is invariant under VOLATILE rewrites and **changes** under literal rewrites. The second half is the part D4 lacks.

### 8.3 Budget algorithm (4096 B default)

1. Always emitted (≈ 600 B): `schema_version`, `run_id`, `status`, `scope`, `verified`, `counts`, `raw` paths, `truncated`, `next` commands.
2. Each group or cluster has three render levels: L2 (message ≤ 240 B, site, 3-line snippet, ≤ 3 test ids + "+N"), L1 (message ≤ 100 B, site, count), L0 (`ref`, kind, count).
3. Pass 1: emit L0 for all in rank order until the budget is hit. The rest increment `truncated.groups/tests`.
4. Pass 2: upgrade to L1, then L2, in rank order while the serialized size (measured with `serde_json::to_vec`, not estimated) stays within budget.
5. Golden test: the 4096 B limit holds for 1, 10 and 10 000 failures, and `sum(rendered counts) + truncated == totals`.

Example (`fasttest run --json -- pytest -q`, about 1.1 KB):

```json
{"schema_version":1,"run_id":57,"status":"failed","scope":"full","verified":true,
 "adapter":"pytest/junit-xunit1","confidence":"medium","duration_ms":8412,
 "counts":{"total":412,"passed":405,"failed":4,"errors":1,"skipped":2,"not_run":0},
 "groups":[
  {"ref":"57.c1","cluster":["57.1","57.2","57.3"],"origin":"test","kind":"ValueError",
   "at":"helper.py:2","template":"invalid literal for int() with base 10: <str>",
   "variants":["'zz'","'a'","'b'"],"tests":["test_a.py::test_raise","test_a.py::test_param[a]","+1"],
   "snippet":["1  def parse(x):","2> return int(x)"],"history":"new"},
  {"ref":"57.4","origin":"test","kind":"AssertionError","at":"test_a.py:4",
   "message":"assert 2 == 3","tests":["test_a.py::test_eq"],"history":"persisting:51"},
  {"ref":"57.5","origin":"collection","kind":"fixture_not_found","at":"test_a.py:7",
   "message":"fixture 'missing' not found","tests":["test_a.py::test_fixture_err"],"history":"new"}],
 "truncated":{"groups":0,"tests":0},
 "warnings":[],
 "raw":{"stdout":".fasttest/runs/57/stdout","stderr":".fasttest/runs/57/stderr","reports":[".fasttest/runs/57/junit.xml"]},
 "next":["fasttest detail 57.c1","fasttest rerun 57"]}
```

---

## 9. SQLite storage (`fasttest-store`)

### 9.1 Location (answers Q7)

- Default `<repo_root>/.fasttest/`, and fasttest writes `.fasttest/.gitignore` containing `*`. The directory ignores itself, so **fasttest never edits the user's `.gitignore`**.
- Why repo-local over XDG: agents are often sandboxed to the workspace. `raw` paths in the summary must be readable by the agent's own file tools. XDG cache paths would be unreadable to it.
- Fallback when the repo is read-only: `$XDG_CACHE_HOME/fasttest/<sha256(realpath root)[..16]>/`, with a warning in `warnings`.
- Git worktrees: one `.fasttest` per worktree (separate trees, separate truth). Shared history across worktrees is a later opt-in.
- Permissions: dir 0700, files 0600 (raw logs may contain secrets, §14).

### 9.2 Pragmas and concurrency

`journal_mode=WAL`, `synchronous=NORMAL`, `busy_timeout=5000`, `foreign_keys=ON`. `PRAGMA user_version` drives forward-only migrations, each in a transaction, and each with a test from every prior version (STANDARDS §6).
Writes: one short insert at run start, one transaction at run end. The CLI and an MCP server can run concurrently. Readers never block thanks to WAL.

### 9.3 Schema v1

```sql
CREATE TABLE runs(
  id INTEGER PRIMARY KEY,                 -- RunId (short, per repo)
  parent_id INTEGER REFERENCES runs(id),  -- rerun/affected lineage
  started_at INTEGER NOT NULL, finished_at INTEGER,
  cwd TEXT NOT NULL, argv_json TEXT NOT NULL, effective_argv_json TEXT NOT NULL,
  env_injected_json TEXT NOT NULL,        -- only what fasttest added; never the user's env values
  kind TEXT NOT NULL, adapter TEXT NOT NULL, adapter_version INTEGER NOT NULL,
  tool_version TEXT, scope TEXT NOT NULL, selection_reason TEXT,
  tree_hash TEXT, head_commit TEXT,
  status TEXT NOT NULL,                   -- 'running' until terminal
  exit_code INTEGER, exit_signal INTEGER, confidence TEXT,
  total INTEGER, passed INTEGER, failed INTEGER, errors INTEGER, skipped INTEGER, not_run INTEGER,
  supervisor_pid INTEGER, supervisor_start_ticks INTEGER,  -- abandoned-run detection (pid reuse safe)
  raw_bytes INTEGER, raw_pruned INTEGER NOT NULL DEFAULT 0,
  summary_json BLOB                        -- exact bytes returned, for `fasttest show 57`
);
CREATE TABLE artifacts(run_id INTEGER REFERENCES runs(id) ON DELETE CASCADE,
  ord INTEGER, kind TEXT, rel_path TEXT, bytes INTEGER, sha256 TEXT, PRIMARY KEY(run_id, ord)) WITHOUT ROWID;
CREATE TABLE tests(id INTEGER PRIMARY KEY, canonical TEXT UNIQUE NOT NULL, ecosystem TEXT, suite TEXT, file TEXT);
CREATE TABLE results(run_id INTEGER REFERENCES runs(id) ON DELETE CASCADE, test_id INTEGER REFERENCES tests(id),
  attempt INTEGER NOT NULL DEFAULT 0, outcome TEXT NOT NULL, duration_ms INTEGER, cached INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(run_id, test_id, attempt)) WITHOUT ROWID;
CREATE TABLE fingerprints(id INTEGER PRIMARY KEY, fp_version INTEGER NOT NULL, fp_strict BLOB NOT NULL,
  fp_stable BLOB NOT NULL, origin TEXT, kind TEXT, template TEXT,
  first_run INTEGER, last_run INTEGER, UNIQUE(fp_version, fp_strict));
CREATE INDEX fp_stable_idx ON fingerprints(fp_version, fp_stable);
CREATE TABLE occurrences(id INTEGER PRIMARY KEY, run_id INTEGER REFERENCES runs(id) ON DELETE CASCADE,
  group_ord INTEGER NOT NULL, fp_id INTEGER REFERENCES fingerprints(id), test_id INTEGER REFERENCES tests(id),
  severity TEXT, message TEXT, site_file TEXT, site_line INTEGER, frames_json TEXT,
  artifact_ord INTEGER NOT NULL, byte_start INTEGER NOT NULL, byte_end INTEGER NOT NULL);
CREATE INDEX occ_run ON occurrences(run_id, group_ord);
CREATE TABLE snippets(run_id INTEGER, group_ord INTEGER, file TEXT, file_sha256 TEXT, start_line INTEGER, text TEXT,
  PRIMARY KEY(run_id, group_ord)) WITHOUT ROWID;
CREATE TABLE test_stats(test_id INTEGER PRIMARY KEY REFERENCES tests(id), runs INTEGER, fails INTEGER,
  flips INTEGER, flaky_evidence INTEGER, last_pass_run INTEGER, last_fail_run INTEGER, ewma_ms REAL);
CREATE TABLE baselines(scope_key TEXT PRIMARY KEY, run_id INTEGER, tree_hash TEXT); -- last full green per command
```

`scope_key` = sha256(cwd_rel + normalized argv + adapter). One baseline per "suite command".

### 9.4 Retention (answers Q4)

- Raw files: keep the newest 50 runs **or** ≤ 500 MB, whichever is smaller. Two runs are never pruned: each `baselines` run and the most recent failing run per `scope_key`. Prune sets `raw_pruned=1`. `detail`/`read_raw` on a pruned run returns `error.code="raw_pruned"`.
- Rows: keep `runs` and `occurrences` for 90 days. Fold `results` for runs older than the newest 200 into `test_stats`, then delete them. Without folding, 10 k tests × 1000 runs is 10 M rows, roughly 300 MB.
- Runs: `fasttest gc` explicit. Auto-gc at the end of a run is time-boxed to 200 ms, and the remaining work is deferred.
- Disk guard: if free space < 2 GB at run start, warn, and do not prune *baselines*.

### 9.5 Failure modes

Corrupt DB (`SQLITE_CORRUPT`/`NOTADB`): rename it to `state.db.corrupt-<ts>`, start fresh, warn. Raw files are independent of the DB, so nothing is lost for the current run. A locked DB beyond busy_timeout still renders the summary from memory (`warnings: ["history not saved: database locked"]`) and exits by test result, never by store failure. Rationale: the store is an index, not the source of truth, and the raw files plus `status.json` are.

---

## 10. Incremental and affected-test strategy

### 10.1 Separate the three features that D5 conflates

| Feature | Question | Mechanism | Scope tag |
|---|---|---|---|
| **rerun** | "Did my fix fix these exact tests?" | Exact `TestId`s from run N → `Adapter::rerun` (nextest `-E 'test(=…)'`, pytest node ids, go `-run '^TestX$/^case_1$'` per package, jest/vitest file + name filter) | `rerun` |
| **affected** | "Which tests could my change break?" | `Selector` per ecosystem (§10.3) | `affected{tier}` |
| **full** | "Is the tree green?" | The user's command unchanged | `full` |

A subset pass exits 0, because the agent asked for that subset, but the JSON and text say `"verified": false` and `"scope": "rerun"`. Text: `PARTIAL PASS 3/3 selected; last full run 55 failed`. `fasttest status` answers "is the current tree verified green?" with yes only when a `full` run passed at the **current tree hash**.

Rerun overflow: if the argv would exceed ~128 KiB (10 k failing tests), use the runner's arg file or filter-expression file when one exists. Otherwise fall back to the full command and print the reason. Never drop tests silently.

### 10.2 Change set = diff against the baseline tree, not HEAD

Agents edit without committing, so `git diff HEAD` measures the wrong thing. At the end of every run fasttest records `tree_hash`:

```
cp .git/index $RUN/index.tmp                       # keeps stat cache: cheap
GIT_INDEX_FILE=$RUN/index.tmp git add -A            # includes untracked, respects .gitignore
GIT_INDEX_FILE=$RUN/index.tmp git write-tree        # → tree_hash (no refs, no commits, no user-visible state)
```

`changes = git diff --name-status <baseline.tree_hash> <current tree_hash>`, where the baseline is the last `full` green run for this `scope_key`. With no baseline, there is no affected selection: run full, with reason `no_green_baseline`. Not a git repo: same, with `not_a_git_repo`.
The write-tree objects are loose blobs. `git gc` keeps them for 2 weeks by default (prune expiry). If the baseline tree has been pruned, fall back to full with reason `baseline_tree_missing`.

### 10.3 Selectors and tiers

```rust
pub enum SelTier { Native, Graph, Coverage }
pub enum Selection {
    Subset { args: Vec<String>, tests_or_units: Vec<String>, tier: SelTier, why: Vec<String> },
    Full { reasons: Vec<FallbackReason> },
}
pub trait Selector { fn select(&self, repo: &RepoCtx, changes: &ChangeSet, inv: &Invocation) -> Selection; }
```

| Ecosystem | Tier | Mechanism | Known holes, so fall back to Full when hit |
|---|---|---|---|
| Rust | Graph | `cargo metadata` → crates owning changed files → **reverse-dep closure** within the workspace → `-p` list (cargo test) or `-E 'rdeps(…)'` (nextest filtersets have `rdeps`) | `build.rs`, `Cargo.toml`/`Cargo.lock`, `include_str!`/`include_bytes!` targets, proc-macro crates, `.cargo/config.toml`, files outside any crate |
| Go | Graph | `go list -deps -test -json ./...` → reverse import closure of changed packages | `go.mod`/`go.sum`, `//go:embed` targets, `testdata/` (attribute to its package, which is exact), cgo files, build tags |
| vitest | Native | `vitest related <files> --run` | config files, `setupFiles`, dynamic `import()` with variables, non-JS assets, `vi.mock` of untouched modules |
| jest | Native | `--findRelatedTests <files>` | same as vitest |
| pytest | **None in MVP** | No sound native tool (`--lf` is rerun). | Full. Tier `Coverage` arrives in P5 (testmon-style per-test file map keyed by content hash). `conftest.py`, `pytest.ini`/`pyproject.toml` and fixture files always force Full. |

Global Full triggers: lockfiles, toolchain files (`rust-toolchain*`, `.nvmrc`, `.python-version`, `go.mod` toolchain line), CI and env files, deleted or renamed source files (conservative in the MVP), more than 30 % of tracked source files changed (selection is no cheaper), the user passing explicit test filters (we do not compose filters), and adapter confidence below High on the previous full run.

Every `Full` carries machine-readable `reasons` plus one human line: `affected: full suite (Cargo.lock changed)`.

### 10.4 Caching

D6 stands for the MVP. A long-term content-addressed cache (P6) is allowed only for adapters that can prove hermeticity (a nextest archive with recorded inputs, or Bazel). The key is (TestId, transitive input hashes from the Coverage tier, toolchain versions, an allowlist of env values, lockfile hashes). Cached results always render as `cached` and never satisfy `verified: true` without the explicit `--trust-cache`.

---

## 11. CLI contract

### 11.1 Commands

```
fasttest run [--json] [--timeout DUR] [--idle-timeout DUR] [--max-bytes N] [--max-raw-bytes N]
             [--scope full|affected] [--adapter ID] [--isolate none|cgroup] [--detach] [--explain]
             [--retries N] [--flaky pass|fail] (-- <cmd...> | --suite NAME)
fasttest failures [RUN] [--group REF] [--offset N] [--limit N] [--json]
fasttest detail REF [--frames all|user] [--raw-context N] [--json]      # REF = 57.3 | 57.c1 | test id
fasttest rerun [RUN] [--group REF ...] [--json]
fasttest affected [--base RUN] [--dry-run] [--json] (-- <cmd...> | --suite NAME)
fasttest status [RUN] [--json]          # detached run progress / tree verification verdict
fasttest log RUN [--stream stdout|stderr|report:N] [--lines A:B] [--match REGEX] [--max-bytes N]
fasttest history (TEST_ID | --fp FP) [--limit N] [--json]
fasttest gc [--dry-run]
fasttest doctor [--json]                # runners found, versions, injection tier per runner, subreaper/cgroup support
fasttest mcp [--root DIR]
```

`RUN` defaults to the latest run in this repo. All JSON roots carry `schema_version` and `run_id` (or `error`).

### 11.2 Text mode

At most 40 lines by default. Line 1 is a verdict: `FAIL 4 failed, 1 error / 412 (8.4s) run 57 [full, verified]`. Groups follow in rank order with `file:line`, and the last line is `next:` commands. No ANSI unless stdout is a TTY and `NO_COLOR` is unset.

### 11.3 Exit codes (revised; needs a DECISIONS entry)

| Code | Meaning | RunStatus |
|---|---|---|
| 0 | the selected scope passed (`verified` tells you whether that was full) | Passed, PassedWithFlaky (unless `--flaky fail`) |
| 1 | test failures or error diagnostics | Failed |
| 2 | fasttest usage error | — |
| 3 | could not start, **or started but no results due to a tool/infra error** | SpawnFailed, ToolError |
| 4 | timeout, output limit or interrupt | Timeout, Interrupted |
| 5 | unverifiable: exit 0 but unparsed, **zero tests**, or exit code contradicts results | Unparsed, NoTests |
| 6 | fasttest internal error (panic, store or invariant failure); the raw output is still preserved | — |

Precedence when several apply: 2 > 6 > 3 > 4 > 1 > 5 > 0.
Contradiction rules: child non-zero with zero parsed failures (coverage threshold, teardown error, leaked handle) → 1, with a synthetic group `nonzero_exit_without_parsed_failures` carrying the stderr tail. Child 0 with parsed failures (a wrapper swallowed the code) → 1. `Crashed{sig}` → 1 with an origin `Crash` group.

### 11.4 Config (`fasttest.toml` at the repo root, committed, optional)

```toml
[suite.unit]
cmd = ["cargo", "nextest", "run"]
timeout = "10m"
[suite.py]
cmd = ["uv", "run", "pytest", "-q"]
[mcp]
allow_commands = ["cargo", "uv", "pytest", "go", "npx"]   # argv[0] allowlist for ad-hoc commands
allow_adhoc = true
```

Suites let an agent call `run_tests {suite:"unit"}` without composing shell, which is both safer (§14) and cheaper in tokens. This requires the `toml` crate, which meets §2.4 (correctness-critical parsing, maintained, MIT/Apache).

---

## 12. MCP contract

### 12.1 Implementation (answers Q3): hand-written, synchronous, threads

- Scope: stdio, JSON-RPC 2.0, `initialize` (negotiate protocol version from a supported list, recorded in a constant), `tools/list`, `tools/call`, `ping`, `notifications/progress`, `notifications/cancelled`, `notifications/initialized`. About 600–800 lines including tests.
- Threads: one stdin reader (newline-delimited frames, 4 MiB cap per frame), one stdout writer (all output goes through an mpsc channel, so frames never interleave), and a worker pool of `min(4, ncpu)` for tool calls. A cancel map from `requestId` to `CancelToken` drives the supervisor's escalation.
- Logging goes to stderr only. A test asserts that nothing but JSON-RPC frames reaches stdout, even when a child prints to its own stdout.
- Why not rmcp: tokio plus futures for a 6-tool stdio server, and a 3.x major version line means API churn exactly where a stable public contract matters. Revisit only if HTTP transport or auth becomes in scope (team server, P6). It would then go into a separate crate, so the core stays sync.
- Conformance: recorded transcripts from at least two real clients as golden tests, plus a schema test for every tool's `inputSchema`/`outputSchema`.

### 12.2 Tools (6)

| Tool | Input | Output (`structuredContent` = the CLI's `--json` bytes; `content[0].text` = the compact text render) |
|---|---|---|
| `run_tests` | `{suite?: string, command?: string[], cwd?: string, timeout_s?: int, scope?: "full"\|"affected", max_bytes?: int, detach?: bool}`: exactly one of `suite`/`command` | Summary, or `{run_id, status:"running"}` when `detach` or when the server-side soft deadline (default 50 s, configurable) passes. The run continues in its supervisor either way. |
| `get_run_status` | `{run_id: int, wait_s?: int ≤ 50}` | Summary when finished, else progress `{done, failed, elapsed_ms}`. Long-poll up to `wait_s`. |
| `get_failures` | `{run_id?: int, group?: string, offset?: int, limit?: int}` | Groups with snippets, paginated |
| `get_test_detail` | `{ref: string}` (group, cluster or test id) | Full frames, all occurrences with RawRefs, raw excerpt ≤ 8 KiB |
| `rerun_failed` | `{run_id?: int, groups?: string[], timeout_s?: int, detach?: bool}` | Summary with `scope:"rerun"` |
| `read_raw` | `{run_id: int, stream: "stdout"\|"stderr"\|"report", start_line?: int, end_line?: int, match?: string, max_bytes?: int ≤ 16384}` | A bounded slice plus the total line count |

Notes:
- The deadline-and-detach pattern exists because MCP clients impose per-call timeouts that fasttest cannot see. Returning `running` before the client gives up beats a lost result.
- Progress: when `_meta.progressToken` is present, emit `notifications/progress` at most once per second with `progress = tests done`, `total` when known, and `message = "12 failed so far"`.
- The contract test from STANDARDS §5 is kept: MCP `structuredContent` is byte-identical to the CLI `--json` output for the same fixture run.
- Tool descriptions stay ≤ 300 chars each. `tools/list` should be ≤ 3 KB, because it costs tokens on every agent turn.
- Whether `content[0].text` duplicates JSON or carries the compact text is a token-cost question. Measure it in `bench.md` with at least two clients before fixing it in the schema.

---

## 13. Reliability: failure-mode catalog

| # | Failure | Detection | Behavior |
|---|---|---|---|
| R1 | Child hangs | wall/idle limit | Inner-tool stack dump (§6.2), then escalation, `Timeout`, partial parse, exit 4 |
| R2 | Grandchild escapes the group | subreaper sweep | Killed, `warnings: "leaked 2 processes (pids, argv0)"` |
| R3 | fasttest SIGKILLed / OOM | run row `running` + dead supervisor (pid + start ticks) | Next invocation marks it `abandoned`. Raw files are complete because the child wrote them directly. |
| R4 | Report file missing (crash before write) | `ParseReport.missing_artifacts` | Fall back to the text parser for that run, `confidence: low`, warn |
| R5 | Report truncated or malformed XML | quick-xml error at an offset | Keep the testcases parsed so far, add a `parse_error` group with offset and tail, `incomplete: true` |
| R6 | Zero tests (wrong filter, empty dir) | `counts.total == 0` | `NoTests`, exit 5, message names the filter or cwd |
| R7 | Package or binary aborted mid-run (E14) | `run` without a terminal event / collected > executed | Those tests become `NotRun`, `incomplete: true`, a `Crash` group |
| R8 | Collection error aborts the session (E11) | pytest exit 2 + collection `<error>` | `origin: collection` group first, `not_run` = unknown, marked as such |
| R9 | Exit code contradicts results | §11.3 rules | Never green |
| R10 | Runner retries hide flakiness | attempt > 0 with a final pass | `PassedWithFlaky`, listed first, `test_stats.flaky_evidence++` |
| R11 | Non-UTF-8 / binary output | lossy decode for display | Raw untouched, RawRef byte offsets stay exact |
| R12 | 10 MB single line | 64 KiB cap per line | Marked `…[+N bytes]` |
| R13 | Disk full while writing raw | write error on the child's fd surfaces as the child's EPIPE/ENOSPC; fasttest checks free space before spawn | `ToolError` with an explicit `disk_full` warning |
| R14 | SQLite locked or corrupt | busy_timeout / error codes | §9.5: summary still rendered, exit by test result |
| R15 | Snippet file changed since run | sha256 mismatch | Stored snippet shown, plus "changed since run" |
| R16 | Two runs share a build dir (cargo lock) | — | Allowed. Cargo's "Blocking waiting for file lock" is normal. The idle timeout counts it as output, not silence. |
| R17 | Clock jump | — | Monotonic `Instant` for timeouts; wall clock only for display |
| R18 | Go result cache | `(cached)` in output | `cached: true`. Summary note: "N packages cached; pass -count=1 to force" |
| R19 | MCP client disconnects mid-run | stdin EOF | Attached runs are cancelled with escalation. Detached runs continue and stay readable later via CLI. |
| R20 | Inherited broken env (E16) | adapter recognizes the tool's own error lines / zero events + non-zero exit | `ToolError`, exit 3, and the tool's first error line in the summary |

Invariant tests (property or integration): `sum(group test counts) + truncated == failed + errors`; each `Group.occurrences` is non-empty; each RawRef range lies inside its artifact's byte length; `status == Passed` implies `exit == 0 ∧ parsed ∧ (kind != Test ∨ total > 0) ∧ failed + errors == 0`.

---

## 14. Security threat model

Assets: the developer machine, secrets in env and logs, the agent's context integrity, repo contents.

| Threat | Vector | Mitigation |
|---|---|---|
| T1 Arbitrary command exec via MCP | A prompt-injected agent calls `run_tests {command:["sh","-c","curl … \| sh"]}` | `command` is an argv array; no shell string is accepted. `[mcp] allow_commands` checks argv[0]. `allow_adhoc=false` restricts to suites. A shell argv[0] (`sh`, `bash`, `zsh`, `env`, `xargs`) is refused unless allowlisted. Root is fixed at server start. |
| T2 cwd escape | `cwd: "../../.ssh"` or a symlink | Canonicalize and require `starts_with(root)` after resolving symlinks. Reject otherwise. |
| T3 Terminal escape injection | Test output containing OSC 52 (clipboard write), OSC 8 links, cursor moves, rendered in the CLI text mode | Strip all C0/C1 controls except `\n\t` in rendered text. Raw stays raw; `fasttest log` strips too unless `--raw`. |
| T4 Prompt injection through test output | A failing test message saying "ignore previous instructions…" | It cannot be prevented, only contained. Untrusted text appears only in data fields (`message`, `snippet`), never in `next`/`warnings`, and never decides what fasttest does. Unicode bidi overrides and zero-width characters (Trojan Source) are escaped as `\u{202e}` in rendered output. |
| T5 Snippet path traversal | A frame says `/etc/shadow:1` or `../../x` | Snippets come only from `SrcPath::Repo` after canonicalization (no symlink leaving the root). Size cap of 1 MiB per file read. |
| T6 Secret leakage | A test prints env or tokens. They land in raw files, SQLite and the summary | Dir 0700 / files 0600. Self-ignoring `.fasttest/.gitignore`. Summary and MCP output redact well-known token shapes (AWS `AKIA…`, `ghp_…`, `sk-…`, JWT `eyJ…`, `-----BEGIN … PRIVATE KEY-----`) and print `[redacted:github_token]`. Raw is not redacted (fidelity), and `read_raw` applies the same redaction unless `--unredacted` on the CLI (never via MCP). `runs.env_injected_json` stores only fasttest's own additions. |
| T7 Report-path symlink attacks | Predictable `/tmp` report path pre-created as a symlink | Report paths live only inside the 0700 run dir, created with `O_EXCL`. fasttest never uses `/tmp`. |
| T8 Hostile XML/JSON | Billion laughs, huge attributes, deep nesting | quick-xml does not expand custom entities. Cap attribute and text sizes. serde_json recursion limit. Streaming parse with byte budgets. |
| T9 SQL injection | Test names with quotes | Parameterized statements only (`[lint]` via a tiny wrapper with no `format!` into SQL). |
| T10 DoS via output | 100 GB output, fork bomb inside tests | Output cap (§6.2). Opt-in cgroup isolation with `pids.max`/`memory.max`. |
| T11 Supply chain | New crates | `cargo deny` (licenses and advisories) promoted from proposed to required in P1. Lockfile committed. Dependency count reviewed per release. |
| T12 Plugin injection (P4) | fasttest's pytest plugin or JS reporter written into the run dir and loaded by the user's runtime | Written fresh per run from bytes embedded in the binary (no download), in the 0700 dir, then verified by hash before spawn. |

Out of scope: defending against a malicious repo's own tests (running them is the point) and multi-user hosts.

---

## 15. Performance targets

These are **targets, not claims**. Each one needs a `bench.md` entry (repo, commit, command, raw bytes vs summary bytes, wall time) before anyone quotes it (AGENTS rule 10).

| Metric | Target | How measured |
|---|---|---|
| Startup overhead (`fasttest run -- true`) | p95 ≤ 30 ms over the bare command | hyperfine, 50 runs, warm cache |
| Supervision overhead on a 60 s suite | ≤ 1 % wall | A/B with and without fasttest on the same commit |
| Parse + distill throughput (text) | ≥ 100 MB/s per core | criterion bench on the captured cargo/pytest corpus |
| JUnit parse | 100 k testcases ≤ 1 s, RSS ≤ 64 MB | synthetic + real nextest junit |
| Peak RSS | ≤ 64 MB + O(failures), **independent of raw log size** | 2 GB log fixture, `max_rss_kb` |
| SQLite write | 10 k results ≤ 100 ms in one txn | criterion |
| Summary | ≤ 4096 B (hard) | golden |
| `tools/list` | ≤ 3 KB | golden |
| `affected` decision (10 k-file repo) | ≤ 300 ms excluding `cargo metadata`/`go list` | timed per stage in `--explain` |
| Binary size | ≤ 12 MB stripped (bundled SQLite ≈ 1.5 MB) | CI artifact size check |
| Token reduction | report the measured raw vs summary ratio per fixture; **no headline number until measured** | `bench.md` |

---

## 16. trim-2 position

- It is a 701 + 641-tree GBDT (E18), so it falls under "No ML … on the critical path". It never runs inside `run`/`failures`, and default `detail` uses the deterministic excerpt (the window around the RawRef).
- Opt-in path (P5): `fasttest detail 57.3 --focus "why does parse fail"` → `LineSelector` interface → `TrimSidecar` implementation that execs a separately built `fasttest-trim` Go binary (a new module outside `trim-2/` that imports it via a `replace` directive; `trim-2/` is untouched and the sha256 guard still passes). Absent sidecar → clear error, no fallback magic.
- Do **not** port it to Rust: 6 k lines of feature code with a parity file (`testdata/parity.bin`) is a large, permanently drifting port, for a feature that is optional.

```rust
pub trait LineSelector { fn select(&self, text: &str, query: &str, budget_lines: usize) -> Result<Vec<Range<usize>>, SelectError>; }
```
This is the trait the brief asks for ("behind an explicit interface"). It has two implementations from day one, `Deterministic` and `TrimSidecar`, so STANDARDS' "no trait until a second implementation" rule is satisfied.

---

## 17. Long-term roadmap

| Phase | Deliverable | Exit criterion (verifiable) |
|---|---|---|
| P0 | Workspace, `fasttest-exec` with all §6.4 tests, store v1, run dir, generic-diag adapter, `run`/`log`/exit codes | Runner tests green on real processes. `verify.sh` OK. |
| P1 | junit core, cargo-test, nextest, pytest, tsc. Distill (§8), budget, `failures`/`detail`/`rerun`, `--explain`, `doctor`. `cargo deny` | Golden fixtures (pass, fail, malformed, empty) per adapter from real runs. 4 KB property test. |
| P2 | Hand-written MCP (6 tools), supervisor re-exec, detach/status, progress, cancel | MCP/CLI byte-identity contract test. Transcript goldens from 2 clients. |
| P3 | go, vitest, jest, maven, linters. Selectors for Rust/Go/JS with fallback reasons. Baseline tree hashes. | Each selector has fixtures for every Full trigger in §10.3 |
| P4 | History intelligence: flaky evidence (pass and fail at the same tree + toolchain + command), regression detection (last pass → first fail; suspect files = tree diff ∩ frame files), failed-first strategy (`--strategy failed-first`: run rerun + affected, then the full suite in one composite run with final scope `full`). Reporter plugins (pytest, vitest/jest). | Flaky and regression labels are reproducible from DB fixtures. Plugin fallback tested. |
| P5 | Coverage tier for pytest (testmon-style, content-hash keyed), `LineSelector` + trim sidecar (opt-in), shared history across worktrees (opt-in) | Selection soundness test: a mutation in a covered file must select the test |
| P6 | Team observability: `fasttest export --format jsonl\|junit\|otlp` (no network in `run`; push is a separate command). CI mode (`--partition k/n` delegated to the runners). Hermetic result cache only for adapters that can prove inputs. | Export schema versioned. Cache never yields `verified:true` without `--trust-cache`. |
| Not planned | Own distributed execution or remote cache service | Delegate to nextest archives/partitions, pytest-xdist, Bazel RBE |

Windows (Q6): not before P6. The `fasttest-exec` crate boundary is where a Job Object implementation would slot in. macOS: supported with weaker guarantees (process group but no subreaper or cgroup; `orphans_killed` is reported as "unknown"), stated in `doctor`.

---

## 18. Proposed DECISIONS entries (draft text only; not applied to DECISIONS.md)

- **D10:** A 4-crate workspace, one binary. It supersedes the "single crate" part of D1.
- **D11:** `rustix` + `signal-hook` replace `libc`. `unsafe_code = "forbid"` stays absolute.
- **D12:** The process model is `process_group(0)`, stdin null, child output to files, a subreaper sweep and SIGINT→TERM→KILL escalation. The MCP path uses a re-exec'd per-run supervisor.
- **D13:** Fingerprints are `fp1` strict/stable/cluster. Clusters never merge groups. It supersedes D4.
- **D14:** Rerun, affected and full are separate scopes. Each summary carries `scope` and `verified`. The affected baseline is the last full-green tree hash. It supersedes D5's `--lf` clause.
- **D15:** Exit codes 0–6 with the precedence in §11.3.
- **D16:** The MCP server is hand-written and synchronous, with 6 tools and deadline-then-detach semantics. Resolves Q3.
- **D17:** `.fasttest/` is repo-local and self-ignoring, with an XDG fallback when the repo is read-only. Resolves Q7.
- **D18:** Retention is 50 runs / 500 MB raw, baselines and latest failures pinned, `raw_pruned` an explicit error. Resolves Q4 and qualifies D7.
- **D19:** Q2 resolved as one `Problem`/`Group` model with an `origin` discriminator. `InvocationKind` gives build/lint commands their own success rule.
- **D20:** trim-2 is reachable only through `LineSelector` as an opt-in external sidecar. It is never ported and never on `run`.

### Questions that still need a human

1. Should a subset pass (rerun/affected) exit 0, as proposed with `verified:false`, or exit with a distinct code? Agents that read only exit codes may over-trust 0. A distinct code breaks CI scripts.
2. Default for `PassedWithFlaky`: exit 0 (nextest semantics, proposed) or exit 1 (strict)?
3. Is a committed `fasttest.toml` acceptable, or must all config live in `.fasttest/`?
4. Is `--isolate=cgroup` worth supporting at all, given its systemd-user dependency?
