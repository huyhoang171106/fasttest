# Round 1 — Independent Architecture Review: fasttest

**Reviewer:** r1-neon
**Date:** 2026-12-09
**Scope:** architecture of a pre-implementation Rust binary that wraps test/build commands for coding agents, with CLI and MCP stdio surfaces.
**Inputs read:** `docs/research/REVIEW_BRIEF.md`; `AGENTS.md`; `docs/engineering/DECISIONS.md`; `docs/engineering/STANDARDS.md`; `docs/engineering/VERIFY.md`; `scripts/verify.sh`; `.gitignore`; `rustfmt.toml`; `docs/engineering/trim-2.sha256`; `/home/hoang/.claude/plans/temporal-splashing-wall.md`; `trim-2/trim-2.md`.
**External evidence checked directly:** nextest machine-readable output, JUnit support, environment variables, repository configuration, signal handling; MCP 2025-06-18 progress and cancellation; Vitest 5.1.2 CLI; pytest configuration. Web search returned HTTP 402, so only direct documentation fetches were used. Claims below are tagged `[verified]` when backed by those fetches and `[reasoned]` when they are my inference. No performance or token-reduction figures are asserted; nothing is published without `bench.md` (AGENTS rule 10).

**Verdict:** the product shape is right. The draft is a workable skeleton, but six contradictions or omissions block implementation as written. Keep single binary, single crate, deterministic pipeline, native affected selection, and raw-output retention. Replace the orchestration diagram, fix the `unsafe_code` conflict, give MCP a real concurrency model, make flag injection an adapter-owned plan, define verification scope explicitly, and rebuild fingerprinting around stable anchors plus witnesses. Details follow.

---

## 0. Findings that block implementation

| ID | Finding | Why it blocks | Fix |
|---|---|---|---|
| B1 | `STANDARDS.md` §2.1 sets `unsafe_code = "forbid"`, but §3 requires `setsid`, `killpg`, and signal handling. Those APIs are `unsafe` extern functions; `CommandExt::pre_exec` and `CommandExt::exec` are also `unsafe`. `forbid` cannot be overridden by a local `allow`. | The required reliability behavior is literally unimplementable under the current lint. | Use crate-level `#![deny(unsafe_code)]` plus one `process` module with scoped `#[allow(unsafe_code)]` and `// SAFETY:` comments; add `clippy::undocumented_unsafe_blocks = "deny"` and a `verify.sh` check that every `unsafe` block sits in that module. |
| B2 | `STANDARDS.md` §1.1 diagram shows an arrow from `distill` to `store`, while its table says `store` must not be imported by `distill`. The diagram also routes `cli → runner → adapters → distill`, forcing `runner` to depend on adapters even though `runner` is defined as process-only. There is no named orchestration module, yet `mcp` is told to call "the same service functions as cli". | Module ownership is ambiguous; the two surfaces will diverge. | Add `src/service.rs` as the only orchestrator. Correct the diagram: `cli, mcp → service → {runner, adapters, distill, store}`; `store → distill` for types only. |
| B3 | D8 "synchronous Rust" plus Q3's hand-written stdio loop cannot satisfy MCP cancellation and progress. A thread blocked in `child.wait()` cannot read `notifications/cancelled` or emit `notifications/progress`. `[verified]` MCP defines `progressToken` in `_meta`, monotonically increasing `notifications/progress`, and `notifications/cancelled` with `requestId`; receivers SHOULD stop work, free resources, and not respond to a cancelled request. | Long runs become uncancellable, and progress is impossible. | Keep sync business logic. Add a dedicated stdio reader thread and a run controller thread with a shared cancel token; or adopt `rmcp` (tokio) and accept async. Decide Q3 on this basis, not on taste. |
| B4 | Q1 asks whether to rewrite argv. Rewriting breaks wrappers and, for nextest, is unnecessary. `[verified]` nextest provides `--tool-config-file tool:/path` precisely for tools that want custom defaults without touching repo config; `[verified]` pytest reads `PYTEST_ADDOPTS`; `[verified]` vitest takes `--reporter=json --outputFile=<path>`. | A naive append strategy will fail on `npm test`, `make test`, and nextest JUnit configuration. | Make flag injection an adapter-owned `plan()` returning a data-only `Invocation`. Use side channels, not argv, where possible. |
| B5 | STANDARDS §3 says success requires "the run found at least 1 test". That makes a clean `tsc` build or a repo with zero tests a failure, and says nothing about partial (`--affected`) runs. | Contradicts "never report success unless verification completed" in the other direction: it reports failure when verification did complete. | Introduce an explicit `Verification { scope, complete }`. Exit 0 requires `complete && no_findings`; partial scope is reported as partial and needs `--allow-partial` to be green. |
| B6 | D4 fingerprint = sha256(kind + first user frame `file:line` + normalized message). Line numbers churn on every edit; aggressive normalization merges `expected 200, got 404` with `expected 200, got 500`; a missing frame merges all such failures into one bucket. This violates the brief's "distinct failures must never merge only because their messages look similar". | Grouping is simultaneously unstable and over-merging. | Versioned fingerprint with a stable anchor (repo-relative file + symbol, line for display only), a separate raw template, a witness set of occurrence IDs, and a `distinct_templates` guard that prevents presenting a heterogeneous group as one root cause. |

Secondary issues, not blockers but unresolved: raw-output recoverability conflicts with unbounded output and disk exhaustion (§10); retention has no pinning or GC protocol (Q4); `.fasttest/` placement has no worktree story (Q7); a plaintext API key file sits at the repo root (`openkodo.txt`) and should be rotated and removed from the tree — outside fasttest's code, but part of the environment's threat surface.

---

## 1. Overall architecture

### 1.1 Shape

Keep D1 (one crate, one binary) and D2 (deterministic, no ML on critical path). A single artifact is the right unit for an agent tool: one install, one version to report, one process to supervise. The cost — no library bindings — is acceptable.

Architectural principles I would make explicit in `DECISIONS.md`:

1. **Artifacts are the source of truth.** Raw stdout/stderr and side-channel files are written before any parsing. Every derived view can be rebuilt without rerunning the command.
2. **Fail closed.** If a guarantee cannot be met (parse, capture, scope, snippet freshness), say so in the envelope and choose a non-green exit. Never guess silently.
3. **Narrow at boundaries, pure in the middle.** Process handling, filesystem confinement, SQL, and untrusted text decoding live at the edges. `distill` is a pure function of parsed artifacts plus a bounded source reader.
4. **One orchestrator, two frontends.** CLI and MCP call identical service functions. No logic in `main.rs`, `cli`, or `mcp`.
5. **No writes to the user's project.** All generated files live in `.fasttest/runs/<run_id>/`. Not even a nextest config is written into `.config/`.

### 1.2 Corrected module graph

```
main ─► cli ─────┐
main ─► mcp ─────┤
                 ▼
              service
           ┌──────┼───────┬─────────┐
           ▼      ▼       ▼         ▼
        runner  adapters  distill   store
           │       │         ▲        ▲
           ▼       ▼         │        │
        process  Parsed ─────┘        │
                                      │
        store imports distill types only (never the reverse)
```

Arrows mean "may import". Forbidden edges: `runner → adapters`, `adapters → store`, `adapters → runner`, `distill → store`, `distill → adapters`, `cli → runner`, `mcp → cli`. This resolves B2 and gives `mcp` the concrete service layer STANDARDS alludes to.

### 1.3 Two-phase execution

```
Phase A (capture):  service → adapter.plan() → runner.execute(Invocation) → RunArtifacts
Phase B (distill):  adapter.parse(RunArtifacts) → Parsed → distill.group() → Summary → store.commit()
```

Why two phases:

- A parse bug is fixable with `--reparse <run_id>` instead of a rerun. This matters for agents iterating on flaky or expensive suites.
- `runner` never needs to know about frameworks; `adapters` never touch processes.
- The raw tail can be included in a `parse_error` finding without re-reading a pipe.
- Store writes happen after the child is reaped, so no SQLite transaction spans a long-running process.

A single sequence, concretely:

1. `service::run(RunRequest)` resolves repo root, creates `run_id` (UUID v4) and the run directory with `create_dir` (fails on symlink or collision).
2. Selected adapter produces `Invocation` (argv, env, side-channel paths, timeout, mode).
3. `runner` spawns, streams both streams to disk, supervises timeout/signals, reaps, returns `RunArtifacts { exit, status, duration, paths }`.
4. Adapter parses side files first; falls back to raw text with `degraded = true` and a warning if a side file is missing or malformed.
5. `distill` normalizes, anchors, fingerprints, groups, ranks, and fits `Summary` into `max_bytes`, recording exact truncation counts.
6. `store` inserts the run, occurrences, frames, groups, and selection in one short transaction.
7. Renderer emits JSON or text; `main` maps `FasttestError` to an exit code.

---

## 2. Core abstractions and data models

### 2.1 Identity and status types

```rust
// src/model.rs — pure data, no I/O
pub struct RunId(String);        // UUID v4; validates on parse; used verbatim in paths and SQL
pub struct TestId(String);       // "<adapter>:<canonical id>", e.g. "pytest:tests/a.py::test_x"
pub struct Fingerprint([u8; 16]); // truncated SHA-256, 32 hex chars; never shortened further

pub enum RunStatus {
    Completed,        // child exited, outcome determined by adapter
    Timeout,          // wall-clock budget hit; partial results are valid but unverified
    Interrupted,      // SIGINT / MCP cancel; summary still written
    SpawnFailed,      // exec failed; code 3
    CaptureFailed,    // raw file write failed; code 6; no derived summary trusted
}
```

`Fingerprint` uses 16 bytes, not a truncated 8-byte prefix. Birthday collisions across a team's history are cheap to avoid and expensive to diagnose.

### 2.2 Verification and selection — the missing model

```rust
pub enum Scope { Full, Affected { reason: String }, FailedOnly { from: RunId }, Explicit { ids: Vec<TestId> } }
pub enum Confidence { High, Medium, Low }
pub struct Verification {
    pub scope: Scope,
    pub complete: bool,       // true only for Full with no ingestion gaps
    pub reasons: Vec<String>, // why a narrower scope was chosen or why full was required
}
```

This is the interface that enforces the brief's "never report success unless verification completed" and "never silently skip tests". Rule: `exit 0` requires `verification.complete && no_findings && !degraded`. A partial run with zero findings exits 0 only with `--allow-partial`, and its JSON still carries `verification.complete: false`. The agent can see that it has not proved a green tree.

### 2.3 Findings, occurrences, groups

Adapters do **not** return `Failure`. They return a neutral `Parsed`; `distill` owns the user-facing types. This answers Q2 without splitting the schema: build diagnostics and test failures share the finding machinery but occupy separate arrays in `Summary`.

```rust
pub struct Frame {
    pub file: String,        // repo-relative when possible
    pub line: u32,
    pub col: Option<u32>,
    pub symbol: Option<String>,
    pub user: bool,          // in project code, not stdlib/deps
    pub excluded_reason: Option<ExclusionReason>,
}

pub struct RawFailure {
    pub kind: FailureKind,   // Assertion, Exception, Panic, CompileError, Lint, Timeout, ...
    pub message: String,     // capped at 8 KiB, truncation marked
    pub frames: Vec<Frame>,
    pub raw_stream: Stream,  // Stdout | Stderr | SideFile
    pub raw_offset: u64,
    pub raw_len: u64,
}

pub struct Occurrence {
    pub id: u64,             // local index within run; stable in this run only
    pub test_id: TestId,
    pub test_name: String,
    pub status: TestStatus,  // Failed | Error | Skipped | Passed | Flaky | NoTests
    pub duration_ms: Option<u64>,
    pub failure: Option<RawFailure>,
    pub template: String,    // normalized, discriminators retained
    pub fingerprint: Fingerprint,
    pub anchor: Anchor,
}

pub struct Diagnostic {      // tsc, cargo build, rustc, linters
    pub code: Option<String>,   // TS2345, E0308, ...
    pub severity: Severity,
    pub message: String,
    pub spans: Vec<Frame>,
    pub fingerprint: Fingerprint,
}

pub struct HarnessError {    // collection error, missing binary, malformed side file
    pub code: String,
    pub message: String,
    pub raw: RawRef,
}

pub struct Parsed {
    pub tests: Vec<Occurrence>,
    pub diagnostics: Vec<Diagnostic>,
    pub harness_errors: Vec<HarnessError>,
    pub warnings: Vec<String>,
    pub runner_version: Option<String>,
    pub degraded: bool,
}
```

Grouping stays in `distill`:

```rust
pub struct Group {
    pub fingerprint: Fingerprint,
    pub kind: FailureKind,
    pub anchor: Anchor,
    pub count: usize,
    pub distinct_templates: usize,  // >1 => heterogeneous; never claim one root cause
    pub variants: Vec<String>,      // capped at 3, plus "+N more"
    pub affected_tests: Vec<TestId>,// capped at 10, plus a count
    pub first_occurrence: u64,
    pub snippet: Option<Snippet>,
    pub severity: Severity,
}

pub struct Truncation {
    pub groups: usize,
    pub tests: usize,
    pub diagnostics: usize,
    pub bytes: usize,
}
```

Invariants worth encoding as debug assertions and tests:

- `group.count > 0`, and `group.count == number of occurrences whose fingerprint matches`.
- Every omitted group or test increments `Truncation`; the sum of rendered plus truncated counts equals the parsed counts.
- `distinct_templates > 1` forces a `heterogeneous: true` marker in JSON.
- No `Occurrence` with `status = Failed` lacks a `RawFailure` or a `harness_error` explanation.

### 2.4 Public JSON envelope (schema version 1)

A single envelope type is used by CLI `--json` and MCP. Shape (abridged, illustrative):

```json
{
  "schema_version": 1,
  "run_id": "018f...",
  "status": "completed",
  "exit_code": 1,
  "verification": { "scope": "full", "complete": true, "reasons": [] },
  "selection": { "mode": "full", "confidence": "high", "reason": "no --affected requested" },
  "counts": { "total": 214, "passed": 210, "failed": 4, "skipped": 0, "diagnostics": 0 },
  "groups": [{
    "fingerprint": "9f2c...",
    "kind": "assertion",
    "anchor": { "file": "src/pricing.rs", "symbol": "compute_total", "line": 88 },
    "count": 3,
    "distinct_templates": 1,
    "tests": ["nextest:pricing::tests::test_total", "+2 more"],
    "message": "assertion `left == right` failed <_>",
    "snippet": { "file": "src/pricing.rs", "start_line": 84, "lines": ["..."], "stale": false },
    "raw": { "stream": "stderr", "offset": 4123, "len": 510 },
    "severity": "error"
  }],
  "diagnostics": [],
  "truncation": { "groups": 0, "tests": 0, "diagnostics": 0, "bytes": 0 },
  "raw_paths": { "stdout": ".fasttest/runs/018f.../stdout", "stderr": "...", "side_files": [...] },
  "errors": []
}
```

`schema_version` starts at 1 and bumps on any contract change, per AGENTS rule 5. Note that the byte budget applies to the **serialized** payload, including JSON escaping of snippets — not to the in-memory struct. `serde_json::to_vec` length is the thing a golden test must assert.

---

## 3. Crate and component boundaries

### 3.1 Proposed layout

```
src/
  main.rs          clap entry, exit code mapping, anyhow only here
  cli.rs           Arg definitions and render dispatch; no logic
  mcp.rs           stdio JSON-RPC, reader thread, progress, cancel
  service.rs       THE orchestrator; run/failures/detail/rerun/reparse/gc
  model.rs         pure data types, validation, serde
  runner.rs        Invocation → RunArtifacts; timeout and supervision
  process/
    mod.rs         ProcessGuard, termination state machine (safe API)
    unix.rs        setsid, killpg, prctl, signal wait — sole unsafe island
    windows.rs     job objects (later)
  adapters/
    mod.rs         Adapter trait and registry
    pytest.rs  nextest.rs  cargo_text.rs  vitest.rs  tsc.rs  go.rs
  distill/
    mod.rs         ANSI strip, frame classify, anchor, fingerprint, group, budget
    snippet.rs     confined source reader
  selection.rs     git diff + native selection plans, confidence, reasons
  store.rs         SQLite schema, migrations, queries, GC
  redact.rs        derived-view redaction (never touches raw)
tests/
  fixtures/<framework>/<case>/...   raw.* + expected.json + fixture.toml
  e2e/...
scripts/verify.sh
```

### 3.2 Dependency matrix

| Module | May import | Must not own |
|---|---|---|
| `main` | `cli`, `mcp`, `service`, `model` | any logic |
| `cli`, `mcp` | `service`, `model` | parsing, SQL, process code |
| `service` | all | framework-specific parsing |
| `runner` | `model`, `process` | adapters, distill, store |
| `process` | `libc` only | business rules |
| `adapters/*` | `model`, `quick-xml`/`serde_json`, `regex` | process, SQL, filesystem outside run dir |
| `distill` | `model`, `regex`, `sha2` | adapter identity, SQL |
| `selection` | `model`, `std::process` (git query) | test parsing |
| `store` | `model`, `rusqlite` | adapters, distill internals |

Enforcement: `[review]` today; promote to `[script]` with an `rg -n 'use crate::'` audit in `verify.sh`, and `[type]` with private modules plus `pub(crate)` on the narrow API.

### 3.3 Traits and when to add them

STANDARDS §1.1 says "no trait until a second implementation exists". Four adapters plus a future sixth clearly justify `Adapter`. I would also justify a `Runner` trait at P4 (local and remote), a `Selector` trait at P2 (native and coverage-based), and a `Ranker` trait at P5 (optional model). Do **not** add traits now for renderer, store, or summarizer — one implementation each.

### 3.4 Solving B1 precisely

Replace `unsafe_code = "forbid"` with crate-level `#![deny(unsafe_code)]` and a module-level `#[allow(unsafe_code)]` in `process/unix.rs`. Add to `[lints.clippy]`:

```toml
undocumented_unsafe_blocks = "deny"
```

Each block gets `// SAFETY: <why preconditions hold>`. `verify.sh` adds a check that `rg -n 'unsafe' src` matches only that file and that every block has a preceding SAFETY comment. This keeps the safety argument auditable instead of pretending unsafe does not exist.

---

## 4. Execution engine

### 4.1 Data-only invocation contract

```rust
pub struct Invocation {
    pub argv: Vec<OsString>,
    pub env: BTreeMap<String, OsString>,  // overrides/additions, never a wholesale replace
    pub cwd: PathBuf,
    pub mode: RunMode,                    // Test | Build
    pub timeout: Duration,
    pub side_channels: Vec<SideChannel>,
    pub stdin: StdinPolicy,               // Null | Inherit | Closed
}

pub enum SideChannel {
    File { kind: ArtifactKind, path: PathBuf }, // Junit | VitestJson | Sarif | Trx | CompilerJson
    StdoutLines,                                // e.g. go test -json
}
```

`runner::execute(Invocation, &RunPaths) -> Result<RunArtifacts, RunnerError>` imports no adapter. This is the interface that makes B4 a non-issue and keeps STANDARDS §3's "runner must not interpret test output" true.

### 4.2 Process groups, signals, and the hard truth about trees

`[verified]` nextest's own design doc states: Unix process groups **do not form a tree**; a wrapper that creates a new group escapes `killpg`. It also documents a roughly 5 ms `SIGTSTP` spawn race and works around it by double-spawning itself with `posix_spawn` and `CommandExt::exec` rather than `fork`, blocking `SIGTSTP` in the parent and unblocking in the child. It forwards the *same* signal it received, uses a grace period before killing, pauses timers on job control, and uses Windows job objects that offer no graceful termination.

Design for fasttest:

1. Use a `ProcessGuard` with `Drop` that always terminates the group and joins reader threads, as STANDARDS §2.3 requires.
2. Create a new session/group for the child. On Linux prefer double-spawn plus `exec` (as nextest does) if the fork-safety argument can be made rigorously; otherwise accept `Command::pre_exec` calling only `setsid()`, `prctl(PR_SET_PDEATHSIG, SIGKILL)`, and signal-mask changes, with a SAFETY comment explaining that all calls are async-signal-safe and no allocation occurs.
3. Set `PR_SET_PDEATHSIG` so direct children die if fasttest is killed with `SIGKILL`. Acknowledge the residual: a grandchild that calls `setsid` escapes both group kill and PDEATHSIG; cgroup v2 is the only complete answer and is out of scope for MVP. Do not promise total tree termination.
4. Termination state machine: received signal `s` → `killpg(pid, s)` → 2 s grace → `killpg(pid, SIGKILL)` → `wait()` → join readers. For a timeout, `s = SIGTERM`. Mirroring the signal preserves user expectations (`SIGINT` from Ctrl-C should reach the child as `SIGINT`).
5. Use `Instant` for the timeout clock, never `SystemTime`, so clock jumps do not lengthen or shorten budgets.
6. `killpg` returning `ESRCH` means the group already exited; that is success, not an error. Do not discard it with `let _ =` without the comment STANDARDS §2.2 requires.

### 4.3 Streaming

Two dedicated reader threads, each copying raw bytes to `BufWriter<File>` opened with `create_new(true)`. Never route child output through a pipe that the parent must drain in the same thread. Reader threads must be joined even on timeout and panic paths; `ProcessGuard::drop` owns that.

- Line length cap of 64 KiB applies to the **distill** view only. Raw files are byte-for-byte.
- Non-UTF-8: `String::from_utf8_lossy` for parsing, with `encoding_lossy: true` in the envelope. Raw bytes remain untouched.
- Disk full (`ENOSPC`) during capture: fail closed with `CaptureFailed`, exit 6, keep whatever bytes were written, and set `raw_complete: false`. Do not silently truncate: that would break the brief's recoverability guarantee.
- `raw_offset`/`raw_len` are recorded per occurrence so `detail` can seek rather than rescan. Do not compress raw files in MVP; compression invalidates offsets.

### 4.4 Failure-mode matrix

| Failure | Detection | Behavior | Exit |
|---|---|---|---|
| `spawn` ENOENT/EACCES/ENOEXEC | `Command::spawn` error | envelope error `spawn_failed`, no summary burned | 3 |
| `setsid` EPERM | pre_exec error surfaced via pipe | spawn_failed with reason | 3 |
| wall-clock timeout | watchdog | SIGTERM → grace → SIGKILL; parse partial; `status: timeout` | 4 |
| Ctrl-C / MCP cancel | signal thread / cancel token | forward signal, write summary, `status: interrupted` | 8 (proposed) |
| child ignores SIGTERM | grace expiry | SIGKILL | 4/8 |
| grandchild escapes group | not detectable | document residual; `PDEATHSIG` covers direct children | — |
| raw write ENOSPC | reader thread error | capture_failed, partial raw kept, `raw_complete: false` | 6 |
| reader thread panics | `JoinHandle::join` | capture_failed, no green result | 6 |
| side file missing/empty | adapter `parse` | degraded parse from raw, `parse_error` finding | 5 only if unusable |
| `killpg` ESRCH | errno | treat as already dead; continue | — |

---

## 5. Adapter architecture and priority matrix

### 5.1 The `Adapter` trait

```rust
pub trait Adapter: Send + Sync {
    fn id(&self) -> &'static str;
    fn version(&self) -> &'static str;               // recorded per run for reproducibility
    fn detect(&self, argv: &[OsString], cwd: &Path) -> Option<Confidence>;
    fn plan(&self, cmd: &[OsString], opts: &RunOptions, paths: &RunPaths)
        -> Result<Invocation, AdapterError>;
    fn parse(&self, artifacts: &RunArtifacts) -> Result<Parsed, ParseError>;
    fn selection(&self, scope: &Scope, changed: &[PathBuf], paths: &RunPaths)
        -> Result<SelectionPlan, SelectionError>;
    fn rerun(&self, ids: &[TestId], opts: &RunOptions, paths: &RunPaths)
        -> Result<Invocation, AdapterError>;
}
```

`--adapter <id>` overrides detection. Detection precedence: explicit flag → executable basename → known token in argv. Wrappers (`npm test`, `pnpm test`, `make test`, `./gradlew`) do not match a framework token; require `--adapter` or a repo-local config. Ambiguous detection is an error in strict mode and a `degraded` run in permissive mode with the reason printed. Never guess silently.

### 5.2 Flag injection without rewriting user commands — answering Q1

`[verified]` facts and resulting plans:

| Framework | Side channel | How fasttest requests it | Notes |
|---|---|---|---|
| pytest | JUnit XML in run dir | `PYTEST_ADDOPTS` env, **appending** to the existing value; `--junitxml=<path>`; `-o junit_logging=all -o junit_log_passing_tests=false` | `[verified]` `PYTEST_ADDOPTS` is a documented injection point. `[reasoned]` pytest's JUnit `<failure>` carries the traceback but captured stdout/stderr is excluded by default; `junit_logging=all` restores it. Verify against installed 9.1.1 fixtures. Nodeids are rooted at pytest `rootdir`; record `--rootdir` when known. |
| cargo-nextest | JUnit XML in run dir | generate `<run_dir>/nextest.toml` with `[profile.fasttest.junit] path = "<abs>"` and pass `--tool-config-file fasttest:<run_dir>/nextest.toml --profile fasttest`; set `NEXTEST_HIDE_PROGRESS_BAR=1`, `NEXTEST_NO_INPUT_HANDLER=1`, `CARGO_TERM_COLOR=never` | `[verified]` nextest docs provide `--tool-config-file tool:/path` explicitly for tools; CLI > env > per-test > profile config > tool config > defaults. This means fasttest customizes defaults **without writing the user's `.config/nextest.toml`**. `[verified]` JUnit is the stable mechanism; `--message-format libtest-json` is experimental and not full fidelity — do not use it as the primary source. |
| cargo test (no nextest) | none stable | text parse of libtest output; compile errors via `cargo build --message-format=json` | `[verified]` compiler JSON is stable; test event JSON is not. Mark `degraded: true` unless nextest is installed. |
| vitest | JSON report in run dir | `--reporter=json --outputFile=<path> --run --no-color --includeTaskLocation` | `[verified]` both options exist in 5.1.2; `--run` is needed in non-watch contexts; `includeTaskLocation` gives stable test IDs. JSON may omit full frames — check fixtures and degrade to raw text if so. |
| tsc | none | `tsc --noEmit --pretty false`; text parse into `Diagnostic` | Build diagnostics, not test failures. Separate array in `Summary` (Q2). |
| go (P1) | stdout JSON lines | `go test -json ./...` | `[verified]` stable per brief. |

Wrappers: when the user's command is `npm test`, the adapter plan may prepend framework flags through the package manager's `--` separator only if detection is explicit (`--adapter vitest`); otherwise report "cannot inject side channel into wrapper; running in text-only degraded mode" and still capture raw. Correctness beats clever rewriting.

### 5.3 Priority matrix

Ranking uses value × reliability of machine output × selection support ÷ effort.

| Rank | Adapter | Value | Machine output | Selection | Effort | Phase | Reason |
|---:|---|---|---|---|---|---|---|
| 1 | pytest | Very high | JUnit stable | `--lf`, testmon optional | Medium | P0 | Dominant agent workload; rich nodeids and tracebacks. |
| 2 | nextest | High for Rust | JUnit stable; tool config | `-E` filterset, `-p` via cargo | Low | P0 | fasttest's own build dogfoods it; avoids libtest instability. |
| 3 | vitest | High | JSON + outputFile | `related`, `--changed`, `--lastFailed` | Medium | P1 | Native affected selection is real but limited (below). |
| 4 | go test | Medium | JSON lines stable | `-run`, package paths | Low | P1 | Cheap parser, strong structured model. |
| 5 | tsc | Medium | Text only | N/A | Low | P1 | Build diagnostics, not tests; separate schema path. |
| 6 | jest | Medium | `--json` | `--findRelatedTests --onlyChanged` | Medium | P2 | Similar to vitest; reuse parser concepts. |
| 7 | Maven/surefire | Medium | surefire XML | `-Dtest=` | Medium | P2 | Resolves Q5: in scope at P2, not MVP. |
| 8 | .NET/TRX | Lower | TRX XML | `--filter` | Medium | P3 | Wait for measured demand. |
| 9 | linters (clippy/ruff/eslint) | Medium | SARIF/JSON | N/A | Medium | P3 | Reuse `Diagnostic` path, not `Group`. |
| 10 | trim-2 detail selection | Speculative | n/a | n/a | High | P5 | See roadmap; never on critical path. |

I challenge D3's implied scope: tsc in P0 is a poor use of phase budget because it has no machine-readable format and contributes no test failures. Move it to P1 and make build diagnostics a first-class type from the start.

### 5.4 Adapter failure modes

- Side file absent (runner crashed before flush): ingest from raw, `degraded = true`, `harness_error: missing_side_file`.
- Side file malformed XML/JSON: keep raw tail in a `parse_error` finding; exit reflects test outcome, not 5, unless no result can be determined (STANDARDS §1.2 already says this; keep it).
- Multiple testsuites with duplicate test IDs: namespace by suite; never deduplicate by name alone.
- Reporter version drift: record detected runner version in `Parsed`; if a fixture's expected version differs, emit a warning and use the tolerant parser path.
- Zero tests with success exit: `status: Passed`, `verification.complete = false` unless `--mode build` or the adapter declares `passWithNoTests` allowed; never silently green.

---

## 6. Diagnostic pipeline and fingerprinting

### 6.1 Pipeline

```
raw bytes ─► decode(lossy, offset map) ─► strip ANSI/OSC (mapping retained)
         ─► split lines (64 KiB cap, marked) ─► adapter.parse(side file | text)
         ─► classify frames (project vs external) ─► choose anchor
         ─► normalize message (versioned) ─► fingerprint ─► group
         ─► rank (deterministic) ─► budget (4096 B) ─► snippets (confined) ─► render
```

Types:

```rust
pub struct Stripped { pub text: String, pub map: Vec<(usize, usize)> } // stripped→raw byte offsets
pub enum Anchor {
    Frame { file: String, symbol: Option<String> },  // line deliberately excluded
    Scope { name: String },                          // crate/package/file with no frame
}
pub struct Normalized { pub template: String, pub discriminators: Vec<String>, pub version: u32 }
```

`strip_ansi` must handle CSI, OSC 8 hyperlinks, and stray C0 controls; mapped offsets let `RawRef` still point into the original stream. A line over 64 KiB is truncated in the derived view with `line_truncated: true`, never in the raw file.

Frame classification uses the detected repo root (from `git rev-parse --show-toplevel`, falling back to cwd) plus known external prefixes: `node_modules/`, `site-packages/`, `.venv/`, `/rustc/`, `library/std/src/`, `target/`, `.gradle/`. The first *user* frame should prefer a frame in code under test over the test file itself; if all frames are test code, use the test file frame. A frame with no symbol and a churn-prone line number is a last resort, not the default.

### 6.2 Fingerprint — replacing D4

```rust
fingerprint = sha256(
    adapter_id
  || normalize_version                 // u32 little-endian
  || kind                               // FailureKind as stable u8
  || anchor                             // file + symbol, or scope name
  || template                           // normalized message
)
```

Rules and reasons:

1. **Anchor excludes line numbers.** `[reasoned]` A one-line helper edit moves every frame; including `file:line` makes fingerprints churn across runs and destroys regression history. `file + symbol` survives refactors that preserve function names. Line stays in the display snippet and in `AnchorDisplay`, not in the hash.
2. **Anchor is never empty.** For compiler diagnostics, native crashes, or output with no parseable frame, use `Anchor::Scope { name }` derived from crate, package, or file. Without this, all frameless failures collapse into one group — exactly the over-merge the brief forbids.
3. **Template retains discriminators.** Normalize numbers, hex, paths, and quoted strings to `<_>` for grouping, but also collect the replaced literals as `discriminators` and store `distinct_templates` on the group. `expected 200, got 404` and `expected 200, got 500` share a coarse signature but are reported as two variants with `heterogeneous: true`, not as "one root cause".
4. **No fuzzy merging in MVP.** Do not use edit distance, token similarity, or embeddings to merge across anchors. Even within an anchor, exact normalized template only. This is the cheapest way to honor "distinct failures must never merge only because their messages look similar".
5. **Version the normalizer.** Store `normalize_version` and `fingerprint_version` in `runs` and in each group. Changing either is a public-contract change: bump `schema_version`, refresh fixtures, add a DECISIONS entry.
6. **Use the full 16-byte digest** for group IDs. Short hex prefixes collision-risk across a large history.

`detail` then returns every occurrence's original message and raw offset, so a group is always traceable to its witnesses.

### 6.3 Ranking and budget

Sort deterministically by `(severity desc, count desc, fingerprint asc)`. Never iterate a `HashMap` for output order. Budget algorithm:

1. Reserve the envelope's fixed fields.
2. Emit the top group with snippet and one test ID.
3. For each subsequent group, emit a compact form; if it does not fit, increment `Truncation.groups` and stop adding groups.
4. Truncate `affected_tests` to 10 with `+N more`, counting omitted tests in `Truncation.tests`.
5. Assert `serde_json::to_vec(&summary).len() <= max_bytes`; if even the minimal envelope exceeds the budget, emit an explicit `budget_exceeded` error rather than silently dropping the top failure.

Snippets are read through `distill/snippet.rs`: confine to repo root via `canonicalize`, reject symlinks leaving the root, cap file size at 256 KiB, read ±5 lines around the anchor line, cache by `(path, mtime, size)`, and set `stale: true` when the file changed after the run's start. A stale snippet must be labeled; showing current source for an old failure without a marker misleads the agent.

### 6.4 Failure modes

| Failure | Effect | Mitigation |
|---|---|---|
| ANSI stripping corrupts offsets | raw refs point to wrong bytes | keep mapping; test with OSC 8 and nested CSI fixtures |
| non-UTF-8 bytes | replacement chars in message | `encoding_lossy` flag; raw untouched |
| line > 64 KiB | memory spike | line cap with marker; bytes stay in raw |
| no user frame | all errors merge | `Anchor::Scope` fallback |
| line-number churn | unstable fingerprints | symbol-based anchor |
| over-normalization | distinct failures merge | discriminators + `distinct_templates` guard |
| file changed after run | wrong snippet | `stale` marker via mtime/size |
| symlink outside repo | arbitrary file read | canonicalize + root check |

---

## 7. SQLite storage model

### 7.1 Schema

```sql
PRAGMA journal_mode=WAL;
PRAGMA foreign_keys=ON;
PRAGMA busy_timeout=5000;

CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL); -- schema_version, tool_version

CREATE TABLE runs (
  run_id TEXT PRIMARY KEY,
  started_at INTEGER NOT NULL, finished_at INTEGER NOT NULL,
  status TEXT NOT NULL, exit_code INTEGER NOT NULL,
  command TEXT NOT NULL, cwd TEXT NOT NULL, repo_root TEXT NOT NULL,
  adapter_id TEXT, adapter_version TEXT,
  schema_version INTEGER NOT NULL, fingerprint_version INTEGER NOT NULL,
  normalize_version INTEGER NOT NULL,
  verification_scope TEXT NOT NULL, verification_complete INTEGER NOT NULL,
  degraded INTEGER NOT NULL, summary_bytes INTEGER NOT NULL,
  stdout_path TEXT, stderr_path TEXT, side_files TEXT, raw_complete INTEGER NOT NULL,
  selection_json TEXT, truncation_json TEXT, errors_json TEXT
);

CREATE TABLE occurrences (
  id INTEGER PRIMARY KEY,
  run_id TEXT NOT NULL REFERENCES runs(run_id) ON DELETE CASCADE,
  test_id TEXT NOT NULL, test_name TEXT NOT NULL,
  status TEXT NOT NULL, duration_ms INTEGER,
  kind TEXT, message TEXT, template TEXT,
  fingerprint BLOB NOT NULL, anchor_json TEXT NOT NULL,
  raw_stream TEXT, raw_offset INTEGER, raw_len INTEGER, normalized INTEGER NOT NULL
);

CREATE TABLE frames (
  occurrence_id INTEGER NOT NULL REFERENCES occurrences(id) ON DELETE CASCADE,
  idx INTEGER NOT NULL, file TEXT, line INTEGER, col INTEGER,
  symbol TEXT, user INTEGER NOT NULL, excluded_reason TEXT,
  PRIMARY KEY (occurrence_id, idx)
);

CREATE TABLE groups (
  run_id TEXT NOT NULL REFERENCES runs(run_id) ON DELETE CASCADE,
  fingerprint BLOB NOT NULL, occurrence_count INTEGER NOT NULL,
  distinct_templates INTEGER NOT NULL, first_template TEXT,
  first_test_id TEXT, severity TEXT, rank INTEGER NOT NULL,
  PRIMARY KEY (run_id, fingerprint)
);

CREATE TABLE history (
  fingerprint BLOB PRIMARY KEY, first_seen_run TEXT, last_seen_run TEXT,
  total_occurrences INTEGER NOT NULL, last_status TEXT
); -- basis for regression/flaky detection, not used in MVP summary

CREATE INDEX idx_occ_run_fp ON occurrences(run_id, fingerprint);
CREATE INDEX idx_occ_test_run ON occurrences(test_id, run_id);
CREATE INDEX idx_groups_fp ON groups(fingerprint);
CREATE INDEX idx_runs_started ON runs(started_at DESC);
```

`groups` is a materialized view of `occurrences` for fast `get_failures` and history joins. Keeping it derived-by-recompute (delete and reinsert inside the same transaction) avoids inconsistency; it is never hand-edited.

### 7.2 Transactions, migrations, concurrency

- `PRAGMA user_version` names the schema version. Migrations are numbered SQL files applied in one transaction; forward-only, additive where possible; every previous version has a round-trip test (STANDARDS §6).
- One transaction per run commit: insert run, occurrences, frames, groups, update history. Never hold a transaction while a child process runs.
- WAL plus `busy_timeout = 5000` and a bounded retry with jitter on `SQLITE_BUSY`. Readers (`failures`, `detail`) never block the writer.
- Parameterized queries only. `run_id` and `group_id` are validated as UUID/hex before they reach SQL or a filesystem path.
- Store imports `model` types but never `distill` internals; mapping from `Summary` to rows happens in `store`.

### 7.3 Q4 retention and Q7 placement

**Retention:** keep the last 50 runs or 500 MB, whichever binds first, plus runs explicitly pinned by the user or referenced by an active `history` regression. GC runs after the summary is emitted, in a separate transaction, and only for runs with no in-flight reader (tracked by a lock file in the run dir). Delete DB rows and raw files together; a crash between the two leaves an orphan directory, which the next GC pass removes. Report reclaimed bytes in `store gc`. Do not auto-edit `.gitignore`; ship a documented snippet and check that `.fasttest/` is ignored.

**Placement:** default to the git worktree root via `git rev-parse --show-toplevel`, with `FASTTEST_HOME` as an explicit override. Reject XDG as the default: run artifacts reference repo-relative paths, and worktrees need isolated state. If XDG is later supported, store `repo_root` and a hash of it in `runs` and partition by that hash. This resolves Q7 without surprising side effects.

### 7.4 Failure modes

| Failure | Behavior |
|---|---|
| SQLITE_BUSY under concurrent agents | retry with jitter, then error; never drop results |
| migration from older version fails | refuse to start, print version and remediation; never destructive auto-upgrade |
| raw file missing at `detail` time | return `raw_missing` error, still show stored message |
| DB corrupt | `doctor` reports; `run` proceeds without history but marks `history_unavailable` |
| retention deletes referenced run | prevented by pinned set and in-flight lock |

---

## 8. Incremental and affected-test strategy

### 8.1 Challenge to D5

"Delegate to native tools" is the right default; D5 is underspecified in three ways: it conflates *affected-by-change* with *last-failed*, it does not define what happens when a native tool is absent, and it does not say whether a partial run may be green. Fix with a `Selection` contract:

```rust
pub struct SelectionPlan {
    pub mode: Scope,             // Full | Affected | FailedOnly | Explicit
    pub confidence: Confidence,  // High | Medium | Low
    pub reason: String,          // always human-readable, stored in runs.selection_json
    pub command: Option<Invocation>,
    pub warnings: Vec<String>,
}
```

Rules, all fail-closed:

1. Never narrow silently. Every non-full selection writes `reason` into the envelope and DB.
2. Low confidence, missing tool, missing git, untracked-only changes, or config/lockfile/CI changes ⇒ **full suite** with reason.
3. A partial run with zero findings is `verification.complete = false`; exit 0 only with `--allow-partial`. This is the operational meaning of "correctness beats test reduction".
4. Poison state: if the previous run had timeout, interrupt, parse error, or any `harness_error`, the next affected run must include those tests or become full. Store poisoned fingerprints in `history`.
5. `--explain` (CLI) and `explain_selection` (MCP) print the plan without running it.

### 8.2 Native capabilities — `[verified]` where noted

| Tool | Selection | Limitation |
|---|---|---|
| vitest | `vitest related --run <files>`; `vitest run --changed [since]`; `--lastFailed` | `[verified]` `related` handles **static** imports only, not dynamic ones; files must be relative to root; `related` cannot be combined with `--changed` or `--since-last-run`. |
| nextest/cargo | `-E 'test(...)'`, `cargo test -p <crate>` | Requires mapping changed files to crates; use `cargo metadata` JSON, not a hand-built graph. |
| pytest | `--lf`, `--last-failed` | Last-failed, not affected-by-change. `pytest-testmon` only if installed; otherwise full. |
| go | `-run` regex, package paths | Coarse within a package. |
| jest | `--findRelatedTests --onlyChanged` | Similar static-graph caveats. |

Changed-file classification: source and test files may narrow; `package.json`, lockfiles, `Cargo.toml`, build scripts, config, CI files, fixtures, and schema/migration files force full. Renames should be treated as both old and new paths until resolved.

### 8.3 Prioritization and future selectors

Native first: vitest's `[verified]` `--cache` runs failed and longer files first. Local prioritization can order test IDs by past failure count and recency from `history`, behind `--prioritize`, and must never change pass/fail semantics or hide a failure. A coverage-based selector (`pytest-testmon`-style) belongs behind a `Selector` trait with a single rule: uncovered or unmapped files ⇒ full suite. This is where a custom graph, if ever built, lives — not in `runner` or `adapters`.

### 8.4 Failure modes

Missing git binary or detached HEAD; no upstream for `--changed`; untracked files; dynamic imports; generated code; monorepo boundaries; renamed files; stale last-failed cache. Each maps to a `reason` string and, where confidence is not High, a full-suite fallback.

---

## 9. CLI and MCP contracts

### 9.1 CLI

Keep the five commands in STANDARDS §5 and add four narrow ones:

```
fasttest run      [--adapter ID] [--affected [SINCE]] [--failed] [--mode test|build]
                  [--timeout DUR] [--max-bytes N] [--allow-partial] [--json] -- <cmd...>
fasttest failures [RUN_ID] [--json] [--max-bytes N]
fasttest detail   <GROUP_ID> [--run RUN_ID] [--json] [--max-bytes N]
fasttest rerun    [RUN_ID] [--json]
fasttest explain  [--affected [SINCE]]        # selection plan, no execution
fasttest reparse  <RUN_ID> [--json]           # new adapter version, no rerun
fasttest store gc [--dry-run]
fasttest doctor                               # tool versions, db status, unsafe island check
fasttest mcp
```

`--max-bytes` belongs on every read command so agents control their own context budget. `--json` is the machine surface; text mode is for humans and must contain no ANSI by default.

### 9.2 Exit codes — challenge to the 0–5 table

Current 0–5 collapses too much. Proposed, with `schema_version` bump and DECISIONS entry:

| Code | Meaning |
|---:|---|
| 0 | complete full verification, no findings |
| 1 | test or build findings |
| 2 | fasttest usage error |
| 3 | wrapped command could not start |
| 4 | timeout (partial results) |
| 5 | output could not be parsed well enough to decide |
| 6 | capture/storage failure (raw incomplete) |
| 7 | internal fasttest error |
| 8 | interrupted (signal or MCP cancel) |

Separating 4/6/8 matters because an agent's recovery differs: retry with longer timeout, reduce output/space, or resume after user action respectively. If the team refuses a wider table, the minimum fix is to keep 0–5 and put `status` in JSON — but then shell-only callers cannot distinguish timeout from interrupt, which is a real devex cost.

### 9.3 Service contract shared by both surfaces

```rust
pub fn run(req: RunRequest) -> Result<RunResult, FasttestError>;
pub fn failures(run_id: Option<RunId>, max_bytes: usize) -> Result<SummaryView, FasttestError>;
pub fn detail(run_id: RunId, group_id: Fingerprint, max_bytes: usize)
    -> Result<GroupDetail, FasttestError>;
pub fn rerun(req: RerunRequest) -> Result<RunResult, FasttestError>;
pub fn explain(req: SelectionRequest) -> Result<SelectionPlan, FasttestError>;
pub fn reparse(run_id: RunId) -> Result<RunResult, FasttestError>;
```

`cli.rs` and `mcp.rs` are thin adapters over these. The existing contract test (identical JSON from CLI and MCP for the same fixture) stays and should be extended to `detail` and error paths.

### 9.4 MCP specifics

Tools: `run_tests`, `get_failures`, `get_test_detail`, `rerun_failed`, plus `explain_selection`. Keep the four core names (D1/prior art alignment), but add arguments the CLI has:

- `run_tests`: `command`, `adapter?`, `scope?`, `timeout_ms?`, `max_bytes?`, `allow_partial?`.
- `get_failures`: `run_id?`, `max_bytes?`.
- `get_test_detail`: `run_id`, `group_id`, `max_bytes?`.
- `rerun_failed`: `run_id` **required** — challenge the 1:1 mapping here; CLI `rerun` can default to last run, but an MCP tool with implicit state is ambiguous across sessions.
- `explain_selection`: same inputs as `run_tests` scope; no execution.

Response shape: a text content block containing the exact JSON string the CLI emits, plus `structuredContent` with the parsed object when the client supports it. Resource templates `fasttest://runs/{run_id}/raw/{stream}` and `fasttest://runs/{run_id}/groups/{fingerprint}` give progressive disclosure without bloating tool results.

Transport rules: stdout carries JSON-RPC only; every log goes to stderr; no ANSI. `[verified]` Both parties may send progress; `progressToken` lives in `_meta` and progress values must increase. Forward the client's token into `run_tests` and emit `notifications/progress` at bounded intervals (e.g. at each side-file write and at 1 s ticks), stopping after completion. `[verified]` `notifications/cancelled` carries `requestId` and a reason; on receipt, trigger the run controller's cancel token, kill the process group, write the summary with `status: interrupted`, and **do not send a response** for the cancelled request. Handle the race where work completed before cancellation arrived.

Concurrency: allow one active run per session by default; queue or reject the second with a clear error. Cap concurrent tool calls to avoid stdin contention.

### 9.5 Contract-change discipline

Any change to commands, flags, exit codes, JSON fields, MCP tool names, or tool schemas requires, in the same change: `schema_version` bump, golden fixture updates, and a DECISIONS entry (AGENTS rule 5). `verify.sh` should check that a diff touching `schema_version` also touches `DECISIONS.md` and `tests/fixtures/`.

---

## 10. Reliability and security model

### 10.1 Assets and trust boundaries

Assets: raw logs (may contain tokens, PII, customer data), SQLite history, source files, the child process tree, and the agent's context window. Trust boundaries: untrusted child output → `distill`; untrusted file paths from frames → snippet reader; user-supplied argv/env → `runner`; MCP stdin → service; repo-local config → adapter selection; dependency crates → build.

### 10.2 Threat model

| Threat | Boundary | Mitigation | Failure mode if ignored |
|---|---|---|---|
| Prompt injection through output (fake "tool result", "ignore previous instructions", OSC 8 links) | child → agent | Strip ANSI/OSC, escape C0 controls, JSON-encode, mark summaries as untrusted data, never interpret output as commands | Agent executes attacker-controlled instructions embedded in a test log |
| Secret leakage into summaries or MCP responses | raw → derived view | Redact known secret patterns in the **derived** view only; set `redacted: true`; 0600 files, 0700 dirs; no network | Credentials copied into model context or shared transcripts |
| Path traversal / symlink via frame paths | frames → snippet reader | Reject absolute paths outside root, `..`, and symlinks leaving root; canonicalize | Arbitrary local file read |
| TOCTOU: source changed after run | disk → snippet | mtime/size or hash check, `stale: true` | Agent edits against wrong line |
| Command injection through `-- <cmd>` | user → runner | `Command` with argv array; never `sh -c`; fixed env keys, append not overwrite `PYTEST_ADDOPTS` | Arbitrary command execution beyond requested command |
| Resource exhaustion (huge output, fork bomb) | child → host | Reader threads with bounded line/message caps, wall-clock timeout, disk-space precheck, fail closed with `raw_complete: false` | Disk fill, OOM, host disruption |
| Raw-output loss | runner → store | Write raw before parse; capture failure is a hard error, not a warning | Violates recoverability guarantee |
| SQLite injection / path injection via IDs | caller → store/path | Parameterized SQL; validate UUID/hex newtypes | DB corruption or file escape |
| Concurrent agents writing the same DB | processes → store | WAL, busy timeout, short transactions, bounded retry | Lost history, SQLITE_BUSY errors |
| Supply chain | crates.io → binary | Pre-approved list, lockfile, `cargo deny` when available, trim-2 SHA guard already in `verify.sh` | Malicious dependency |
| MCP as an unauthenticated local RPC | stdin → service | Document as local-only; never add a network transport in MVP; validate all request shapes | Local privilege escalation if exposed |
| Orphaned descendants | child tree → host | Process group + `PR_SET_PDEATHSIG`; document cgroup residual | Hung servers after timeout |
| Unsafe code mistakes | `process/unix.rs` | Scope to one module, `// SAFETY:` comments, `undocumented_unsafe_blocks = "deny"`, script guard | UB in a tool trusted with arbitrary commands |

Environment note: `openkodo.txt` at repo root contains a plaintext API key. Rotate it and remove it from the tree; add a secret scan to `verify.sh`. This is outside fasttest's code but squarely inside the environment's threat surface.

### 10.3 Reliability invariants with enforcement

| Invariant | Mechanism |
|---|---|
| No success without verification | `[type]` `Verification`; `[test]` exit-code matrix |
| Raw output written before parsing | `[test]` integration test asserting files exist before adapter runs |
| No diagnostic silently dropped | `[test]` truncation accounting sums to parsed counts |
| Process tree killed on timeout/panic | `[type]` `ProcessGuard` with `Drop`; `[test]` `sh -c` child-tree test |
| Ctrl-C still writes summary | `[test]` signal integration test |
| Memory bounded | `[test]` 200 MB synthetic log test; 64 KiB line cap |
| Unsafe confined and documented | `[lint]` + `[script]` as in §3.4 |
| Trim-2 untouched | `[script]` existing hash diff in `verify.sh` |
| Every behavior change has a test | `[review]` + `VERIFY.md` item 2 |

Note that `scripts/verify.sh` currently exits non-zero because `Cargo.toml` does not exist yet; that is expected pre-P0 and must be reported honestly, not hidden behind a skip.

---

## 11. Performance targets

These are **targets and measurement methods**, not measured claims. No speedup or token-reduction numbers are published here (AGENTS rule 10).

| Metric | Target | Method |
|---|---|---|
| Summary size | ≤ 4096 bytes serialized JSON by default | golden test on serialized bytes, worst-case fixture with 50 failures |
| Distill overhead | < 50 ms p50 for a 10 MB raw log | `bench.md` entry: repo, commit, runner version, command, raw bytes, summary bytes, wall time |
| Parse throughput | ≥ 50 MB/s single-thread line parse | synthetic log benchmark, median of 5 |
| Capture overhead vs bare runner | < 200 ms wall and < 5% CPU | paired runs, same machine, medians |
| Memory | < 64 MB RSS for a 200 MB raw log | `/usr/bin/time -v`, streaming path only |
| DB write per run | < 10 ms | instrument commit transaction |
| `get_failures` latency | < 100 ms to first byte | local MCP timing test |
| Disk per run | ~ raw size + small side files | retention simulation over 50 runs |

`bench.md` entry format: date, machine, toolchain versions, repo + commit, exact command, raw bytes, summary bytes, bare wall time, wrapped wall time, RSS, 5 runs with median, and whether `--affected` was used. Record failures to reproduce, not just wins. Do not extrapolate rpytest's 1.9x or trim-2's local token figures into fasttest claims.

Trade-off to decide: 4096 bytes may be tight when showing snippets for 5–10 groups. The design keeps the top group rich and all others compact; `failures` and `detail` carry the rest. If measurement shows the top-group snippet alone eats the budget, lower the default group count rather than the snippet, since file:line plus source is the product's differentiating value.

---

## 12. Long-term roadmap

**P0 — trustworthy core.** Runner with process-group kill and streaming raw capture; pytest + nextest adapters; distill with versioned fingerprints and witness sets; SQLite schema and migrations; JSON envelope with `verification` and `selection`; exit codes 0–8; CLI `run/failures/detail/rerun`; fixture tests and `bench.md` scaffolding. Exit criterion: `verify.sh` green and one real repo run pasted with command and exit code.

**P1 — breadth and surfaces.** vitest, go, tsc adapters; service layer with CLI/MCP parity; progress and cancellation in MCP; `explain`, `reparse`, `doctor`; retention GC. Exit criterion: MCP contract test passes for summary, detail, and error paths.

**P2 — incremental intelligence.** `Selection` contract with confidence and reasons; git diff plus native selection; coverage selector behind `Selector`; regression/flaky detection from `history`; prioritization flags. Exit criterion: a test proving that a low-confidence selection falls back to full and prints why.

**P3 — team and scale.** Maven/Jest/.NET/linters; opt-in team observability with no network on the critical path; remote execution behind `Runner`. Exit criterion: threat-model review of any new transport.

**P4 — caching, carefully.** Content-addressed cache keyed by command, env subset, file digests, adapter versions, and tool versions. Rule: cache accelerates *ordering* and *artifact reuse* only; a cached green never satisfies `verification.complete` without an explicit opt-in and a recorded reason. Stale-green bugs are the failure mode D6 rightly fears.

**P5 — optional model ranking.** `Ranker` trait, opt-in flag, never in `run`. trim-2 integration would be a P5 `detail` line selector with its documented fail-closed behavior (blank/vague queries, size bounds, elision-marker detection) and no modification to `trim-2/`. Given trim-2 is a 3.5 MB embedded Go model with a Viterbi selector, integration cost is material; justify with `bench.md` before starting.

**P6 — platforms.** Windows job objects and macOS quirks behind `process/windows.rs`; Q6 resolved by demand. Windows job objects have no graceful termination, so parity is impossible — document the difference.

**Explicit non-goals:** no daemon, no network by default, no embeddings on the critical path, no ML-based merging of failures, no edits to `trim-2/`, no writes into the user's project config.

---

## 13. Decision register — verdicts on D1–D9 and Q1–Q7

| ID | Draft | Verdict | Reason |
|---|---|---|---|
| D1 | Rust, one crate, one binary | **Keep** | Right unit for an agent tool; no bindings needed. |
| D2 | Deterministic, no ML on critical path | **Keep** | Latency, reproducibility, cost. |
| D3 | Prefer machine-readable output | **Keep, narrow** | Right for pytest/nextest/vitest; wrong for tsc in P0 (no structured format) and for text-only cargo test (mark degraded). |
| D4 | Fingerprint = kind + first user frame `file:line` + normalized message | **Challenge** | Line churn + over-merge + empty-anchor collapse. Replace with versioned anchor(template, symbol-based anchor) plus witnesses and `distinct_templates`. |
| D5 | Delegate affected selection, full fallback | **Keep, specify** | Add `Selection` contract, confidence, reason, poison rule, partial-green rule. |
| D6 | No cross-run result caching in MVP | **Keep** | Stale greens are the main risk; keep caching out until P4. |
| D7 | Raw output in `.fasttest/runs/` | **Keep, harden** | Add 0700/0600 permissions, offsets, retention with pinning, `raw_complete` flag. |
| D8 | Synchronous Rust in MVP | **Amend** | Sync is fine for business logic; MCP needs a reader thread plus cancel token, or async via `rmcp`. |
| D9 | trim-2 vendored, read-only, out of MVP | **Keep** | Hash guard already enforces it; P5 only. |

| Question | Proposed answer |
|---|---|
| Q1 flag injection | Adapter-owned `Invocation`. pytest via `PYTEST_ADDOPTS`; nextest via `--tool-config-file fasttest:<run_dir>/...`; vitest via `--reporter=json --outputFile`. Never rewrite wrappers blindly; degrade with a printed reason. |
| Q2 tsc/cargo build errors | Separate `diagnostics` array in `Summary`, sharing `Frame`/`Fingerprint` machinery but not `Group`. `mode: build` makes zero tests legitimate. |
| Q3 MCP implementation | Decide on concurrency requirements, not runtime preference. Hand-written stdio loop acceptable only with a reader thread + cancel token. `rmcp` acceptable if tokio is accepted; then D8 becomes "sync business logic on async surface". |
| Q4 retention | 50 runs / 500 MB, plus pinned and regression-referenced runs; GC after emit with in-flight lock; report reclaimed bytes. |
| Q5 Maven | P2, not MVP. |
| Q6 Windows | Linux/macOS in MVP; Windows at P6 with explicit semantics gap (job objects, no graceful stop). |
| Q7 `.fasttest/` location | Git worktree root, `FASTTEST_HOME` override, no auto-`.gitignore` edit, XDG only with repo partitioning. |

---

## 14. Questions for the human owner

1. Is a partial (`--affected`) run with zero findings allowed to exit 0 at all, even with an explicit `verification.complete: false` marker? My recommendation: yes with `--allow-partial`, never by default.
2. Are the wider exit codes (6/7/8) acceptable as a contract break before v1, or must 0–5 remain frozen?
3. Is `rmcp`'s tokio dependency acceptable, or is the hand-written stdio server a hard constraint? This decides Q3.
4. Should `tsc` remain in P0 given it has no machine-readable format, or move to P1 as a build diagnostic only?
5. Does the team accept the security cleanup of `openkodo.txt` and a secret scan in `verify.sh`?

---

## 15. Evidence and confidence

- `[verified]` claims come from direct reads of the cited official docs on 2026-12-09: nextest machine-readable overview, JUnit support (including `--tool-config-file` precedence and JUnit config keys), environment variables, repository configuration, and signal handling; MCP 2025-06-18 progress and cancellation; Vitest 5.1.2 CLI; pytest configuration. Web search was unavailable (HTTP 402), so no vendor claims beyond those pages were used.
- `[reasoned]` claims are architectural inferences from the brief, the repo docs, and general systems knowledge. They should be validated by fixtures and `bench.md` before becoming settled decisions.
- No file in the repository was modified during this review. This document is the sole output.
