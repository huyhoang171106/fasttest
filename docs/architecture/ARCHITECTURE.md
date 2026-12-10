# fasttest Architecture

Status: design; no code exists. This document states **what** the system is.
- **Why:** `docs/decisions/ADR.md`.
- **Wire formats:** `CONTRACTS.md`.

Rules cite their ADR.

## 1. System and boundaries (ADR-001)

```
 agent (MCP client)                    human / CI
      │ JSON-RPC stdio                     │ argv
      ▼                                    ▼
 [bin] mcp (threads, ADR-002)        [bin] cli (clap)
      └─────────────┬──────────────────────┘
                    ▼   only API front ends call
              [bin] service ── run · plan · status · failures · detail · raw · rerun · history · gc · doctor
        ┌───────────┼─────────────┬──────────────┐
        ▼           ▼             ▼              ▼
  [bin] select  fasttest-exec  fasttest-store  [bin] config
  (git, graphs) (supervisor,   (SQLite WAL,    (fasttest.toml,
                 raw files)     migrations)     root discovery)
        └───────────┴──────┬──────┘
                           ▼
                    fasttest-core  (pure: model, parsers, normalize, fingerprint,
                                    group, rank, redact, budget, RunStatus::derive)
```

| Crate | Owns | I/O | Deps |
|---|---|---|---|
| `fasttest-core` | domain types; adapter parsers (take `&mut dyn Read`); fingerprint, group, rank, redact, budget; V1 | none | serde, serde_json, quick-xml, regex, sha2, thiserror |
| `fasttest-exec` | spawn, supervisor, signals, pidfd, subreaper, statvfs free-space guard, raw files, tail reader | OS | core, rustix, signal-hook |
| `fasttest-store` | SQLite schema, migrations, queries, retention and GC, leases | fs | core, rusqlite (bundled) |
| `fasttest` (bin) | `service`, `select`, `config`, `cli`, `mcp`, adapter `detect`/`plan` | all | above + clap, toml, ulid |

Boundary enforcement:
- **Cargo.** `core` cannot import `exec` or `store`.
- **`scripts/verify.sh`.** An `rg` gate checks that `cli` and `mcp` import only `service`.

Trust boundaries:
- **MCP client.** Untrusted; it may be prompt-injected. See ADR-012 and `engineering/SECURITY.md`.
- **Repo contents.** Untrusted input to parsers. Parsers are fuzzed and never panic.
- **Child processes.** Untrusted for liveness: they may hang, fork-bomb, flood output, or escape the process group.

## 2. Domain model (`fasttest-core`)

```rust
pub struct RunId(String);                    // ULID (ADR-010)
pub enum Scope { Full, Affected{ reasons: Vec<Reason> }, Rerun{ of: RunId }, Filtered, Wrap }
pub enum InvocationKind { Test, Build, Lint }                                   // ADR-013
pub enum Framework { Cargo, Nextest, Igl, Pytest, Vitest, Jest, GoTest, Tsc, Maven, Gradle, Dotnet, Junit, Generic }

pub enum Ecosystem { Rust, Python, Js, Go, Ts, Jvm, Dotnet, Other }
pub struct TestId { ecosystem: Ecosystem, file: RelPathOrEmpty, suite: Vec<String>, name: String, params: String /* "" if none */ }
// Canonicalization maps nextest "crate::mod::test", libtest "mod::test", igl events and JUnit "classname.name" to one id (O E5).
// Keyed by ecosystem, not framework, so switching cargo → nextest → igl keeps history (A2 L-B5).

pub enum Outcome { Passed, Failed, Errored, Skipped, XFailed, XPassed, Timeout, NotRun }
pub enum Origin { Build, Lint, Test, Collection, Crash, Harness }              // ADR-013
pub enum Evidence { Heuristic, Parsed, Structured }                             // Ord: Heuristic < Parsed < Structured
pub struct FieldEvidence { outcome: Evidence, message: Evidence, frames: Evidence, location: Evidence } // ADR-007

pub struct Diagnostic {
    origin: Origin, kind: DiagKind, test: Option<TestId>, error_type: Option<String>,
    message: String /* ≤8 KiB, overflow counted */, site: Option<Site>, frames: Vec<Frame> /* ≤64 */,
    raw_span: Option<RawSpan>, evidence: FieldEvidence,
}
pub struct Group { fp_strict: Fp, fp_stable: Fp, cluster: ClusterKey, cluster_size: u32, representative: Diagnostic, count: u32 }
// All occurrences are stored; `detail` paginates them.

pub enum ExitAgreement { Agrees, Contradicts(Contradiction), Unknown }         // adapter computes (ADR-007)
pub enum Verdict { Passed, PassedWithFlaky, Failed, NoTests, Timeout, Interrupted, OutputLimit, InfraError, Unparsed, Internal }
pub struct RunStatus { verdict: Verdict, scope: Scope, verified: bool, exit_code: u8 }   // terminal runs only
pub enum RunPhase { Running, Done(RunStatus), Abandoned }                         // running runs have no Verdict
impl RunStatus { pub fn derive(i: DeriveInput) -> RunStatus /* sole constructor: V1 + ADR-008 table */ }
```

`derive` is a pure truth table. It is property-tested exhaustively over the input enums.

Canonical `DeriveInput` (R4-P2; P0 task-4 deliverable — the implementation
must match this field list, one field per ADR-007 V1 condition plus the
ADR-008 modifiers):

```rust
pub struct DeriveInput {
    scope_kind: ScopeKind,          // Full | Affected | Rerun | Filtered | Wrap
    candidate_verdict: Verdict,     // adapter-computed verdict before V1/exit mapping
    min_evidence: Evidence,         // minimum over outcome-bearing FieldEvidence fields
                                    // (Heuristic < Parsed < Structured)
    exit_agreement: ExitAgreement,  // Agrees | Contradicts(_) | Unknown
    invocation: InvocationKind,     // Test | Build | Lint
    tests_run: u32,                 // Test invocations only
    error_diagnostics: u32,         // error-severity diagnostics (Build/Lint)
    doctests_complete: bool,        // coverage complete, or explicitly waived (--no-doctests)
    plugin_loaded: bool,            // any reporter plugin was loaded (ADR-017)
    allow_unverified: bool,         // ADR-008 modifier; run/rerun only, never verify/status
    flaky_pass: bool,               // --flaky pass; PassedWithFlaky exits 0, verified stays false
}
```

The canonical mapping `derive` must implement (proptest asserts exactly
this table, with ADR-008 precedence `2>6>3>4>1>5>7>0`):

- `verified` iff **every** V1 conjunct holds (ADR-007): scope `Full`,
  candidate verdict `Passed`, `min_evidence >= Parsed`,
  `exit_agreement == Agrees`, `tests_run > 0` for Test, zero error
  diagnostics for Build/Lint, doctest coverage complete, no plugin loaded.
- Any `Contradicts` agreement, `Failed` verdict or failed Build/Lint
  diagnostics => exit 1, never verified.
- `PassedWithFlaky` => exit 1 by default, 0 with `flaky_pass`; `verified`
  is `false` either way (R4-G4).
- `Timeout`/`Interrupted`/`OutputLimit` => 4; `InfraError` => 3;
  `Unparsed`/`NoTests` => 5; `Internal` => 6.
- A passing run that is not verified (subset scope or heuristic evidence)
  => exit 7, turned to 0 only by `allow_unverified` on run/rerun scopes;
  the JSON still reports `verified: false`.

Resolved rows (P0 task 4, implemented in `crates/fasttest-core/src/derive.rs`;
the rows above leave these collisions implicit):

- Precedence resolves every collision: `Internal` (6) > `InfraError` (3) >
  timeout family (4) > contradiction / failed Build-Lint diagnostics /
  `Failed` (1) > unverifiable (5) > unverified pass (7) > verified (0).
- `Contradicts(_)` with a `Passed`/`PassedWithFlaky` candidate yields
  verdict `Failed`, and failed Build/Lint diagnostics with such a
  candidate likewise yield `Failed`; neither user modifier
  (`flaky_pass`/`allow_unverified`) can turn a contradiction into exit 0.
- `ExitAgreement::Unknown` with a `Passed` candidate is unverifiable
  => exit 5 (outranks 7). For `PassedWithFlaky` the default exit 1
  outranks 5; `--flaky pass` still cannot zero an unknown agreement.
- `Passed` with `tests_run == 0` (Test) => exit 5, not 7.
- `allow_unverified` zeroes exit 7 only for `Full`/`Affected`/`Rerun`
  scopes — never `Filtered` or `Wrap` — and never touches exits 1/5;
  `verified` stays `false`.

## 3. Execution (`fasttest-exec`, ADR-003/004)

```rust
pub struct CommandSpec { argv: Vec<OsString>, cwd: AbsPath, env: EnvDelta, artifacts: Vec<ArtifactSpec>,
                         wall: Duration, grace: Grace, max_raw_bytes: u64 /* stdout+stderr */, isolate: Isolation,
                         sweep: SweepPolicy /* OnAbnormal | Always */, merge_streams: bool }
pub struct ExecOutcome { exit: ExitKind /* Code|Signal|TimedOut|Cancelled|OutputLimit|SpawnFailed */,
                         duration: Duration, stdout: RawFile, stderr: RawFile, artifacts: Vec<FoundArtifact>,
                         orphans_killed: u32, orphans_remaining: u32, orphans: OrphanStatus /* Swept|Counted|Unknown */ }
pub fn execute(spec: &CommandSpec, run: &RunDir, cancel: &CancelToken, progress: &dyn Fn(Progress)) -> Result<ExecOutcome, ExecError>;
```

Lifecycle:
1. The service inserts a `running` row.
2. Spawn, under the supervisor.
3. The child gets `process_group(0)` and `stdin=/dev/null`. stdout and stderr go to files opened `O_APPEND` with mode 0600.
4. Wait with `poll` over the pidfd, the signal self-pipe and the cancel eventfd; fall back to `try_wait`. Each wakeup also checks the combined output size against `max_raw_bytes` and free disk.
5. On deadline, cancel, or output limit, escalate SIGINT, then SIGTERM, then SIGKILL to the group. Re-check before each signal.
6. Orphan handling: sweep after timeout/cancel/limit/abnormal exit; after a clean exit only count (ADR-004 item 6).
7. Collect artifacts.
8. Return the outcome.

A drop guard runs step 5 on panic. The tail reader reports **approximate progress only**. The authoritative parse runs once, after the child exits.

## 4. Adapters

```rust
// fasttest-core: pure half
pub trait Parser: Sync {
    fn parse(&self, input: ParseInput<'_>) -> ParseResult;                   // pure, never panics, partial OK
    fn exit_policy(&self) -> ExitPolicy;                                     // cargo 101, nextest 0/4/100/101/102/105, pytest 1/2/5…
}
// fasttest bin: process-facing half (A2 L-B5); static registry, no dynamic loading
pub trait Adapter: Sync {
    fn framework(&self) -> Framework;
    fn detect(&self, argv: &[OsString], m: &ManifestSnapshot) -> Option<Detection>;  // Exact | Wrapper (ADR-005)
    fn plan(&self, d: &Detection, req: &PlanReq, run: &RunDir) -> Result<CommandSpec, PlanError>;
    fn rerun(&self, base: &CommandSpec, ids: &[TestId], run: &RunDir) -> Result<CommandSpec, PlanError>;
    fn allowed_flags(&self) -> &'static [FlagRule];                          // MCP allowlist (ADR-012)
    fn output_flags(&self) -> &'static [&'static str];                       // collision rule (ADR-005)
    fn parser(&self) -> &'static dyn Parser;
}
```

A shared `junit` parser serves nextest, pytest, Maven, Gradle, playwright, mocha, and any JUnit reporter.

| Adapter | Structured source (facts: `research/RESEARCH.md`) | Text fallback | Phase |
|---|---|---|---|
| cargo build/check/clippy | `--message-format=json` (stdout) | rustc human | P1 |
| cargo test (libtest) | merged stream: compiler JSON + libtest text; panic header `thread 'x' (N) panicked at f:l:c`; duplicate names → location `heuristic` | same | P1 |
| igl test/check/build/clippy | `--message-format=json` incl. `test-suite-finished` (unit + doctests) | rustc human | P1 |
| nextest | JUnit via `--tool-config-file fasttest:<f>` on the active profile; doctests via `cargo test --doc` phase in `verify` | libtest-like | P1 |
| pytest | JUnit with `-o junit_family=xunit1` (0-based line); `-rfE` ids; traceback text for frames | `-rA` summary | P1 |
| vitest | `--reporter=default --reporter=json --outputFile`; `--run` | default | P1 |
| tsc | `--pretty false` line grammar; binary from `node_modules/.bin` searched upward to the root, then `PATH`; never `npx` | — | P1 |
| Generic (`wrap`) | ANSI strip + `file:line` heuristics | — | P1, always unverified |
| go test | `-json` (test2json) | `--- FAIL` | P2 |
| jest | `--json --outputFile` | default | P2 |
| eslint, ruff, clippy | JSON formats | — | P4 |
| Maven, Gradle, dotnet TRX, playwright | JUnit/TRX discovered by mtime ≥ start | — | P4 |

Frame origins:

| Origin | Matched by |
|---|---|
| Dependency | path contains `node_modules`, `site-packages`, `.cargo/registry`, `go/pkg/mod`, `/rustc/`, `<frozen` or `/usr/lib` |
| Runtime | `node:` |
| User | under the root and not in a configured vendored directory |
| Unknown | anything else |

## 5. Distillation pipeline (`fasttest-core`)

```
ExecOutcome ─► adapter.parse ─► Diagnostic* ─► classify frames ─► site ─► fingerprint(fp1) ─► group(fp_strict)
            ─► annotate flaky/regression (service, from store) ─► rank ─► redact ─► budget ─► Summary
                                   └─► store: every group, every occurrence, fingerprint inputs
```

- **Fingerprint and cluster:** ADR-006.
- **Rank**, in order:
  1. Origin: Build > Collection > Harness > Crash > Test > Lint.
  2. New before recurring.
  3. Non-flaky before flaky.
  4. Count, descending.
  5. Ties keep first-seen order.
- **Redact**, on every derived surface (summary, failures, detail incl. `fingerprint_inputs`, history, MCP `read_raw`). Core is pure: `service` collects secret values once and passes them in.
  - values (≥8 chars) of env vars whose names match `(?i)token|secret|key|passw|auth|cred|session|cookie`
  - shapes: `ghp_`, `github_pat_`, `sk-`, `AKIA`, `xox[abpr]-`, JWT, PEM, `Bearer …`
  - extra config patterns
- **Budget:** ADR-015.
- **Snippets:** ADR-014.

## 6. Selection (`[bin] select`, ADR-009)

```rust
pub struct ChangeSet { baseline: Option<Manifest> /* last verified run, from store */, current: TreeHash, changes: Vec<Change>, timed_out: bool }
pub enum Selection { Full{ reasons: Vec<Reason> }, Subset{ selector: Selector, tier: Tier /* Native|Graph|Coverage */, reasons: Vec<Reason> } }
pub fn select(cs: &ChangeSet, adapter: &dyn Adapter, cfg: &SelectCfg) -> Selection;   // classifier first; doubt → Full
```

Invariants:
- **S1.** A subset never yields `verified`.
- **S2.** `fasttest plan` returns the same `Selection` as the run would. It spawns nothing.
- **S3.** Every `Full` carries at least one reason.

## 7. Storage (`fasttest-store`, ADR-010/011)

Location (ADR-010): `${XDG_STATE_HOME:-~/.local/state}/fasttest/workspaces/<sha256(realpath root)[..16]>/`, or `--state-dir`, or a user-created `<root>/.fasttest/`.
```
<state_dir>/
  workspace.json (root_path, git_common_dir)
  .gitignore     ("*", in-repo opt-in only)
  state.db       (WAL)
  gc.lock
  .trash/
  runs/<ulid>/
    meta.json
    secrets.json        (producing run's secrets + redact patterns, 0600, ADR-027)
    stdout
    stderr
    artifacts/
    events.jsonl
```

- **Schema.** See `CONTRACTS.md` §6.
- **Migrations.** `user_version` plus embedded SQL. Forward only, one transaction each. A DB newer than the binary opens read-only.
- **Corruption.** Rename the DB to `state.db.corrupt-<ts>`. `fasttest reindex` rebuilds it from `runs/*/meta.json`. Raw files are the source of truth.
- **Scope.** SQLite is sufficient on a single host. For multiple hosts, P9 exports JSONL. Never use NFS-shared SQLite.

## 8. History intelligence (`service::history`)
- **Flaky.** A test is flaky in either case:
  - its outcomes disagree at the same `tree_hash` and `env_fingerprint`
  - a rerun passes on an unchanged tree

  The score is an EWMA over 50 eligible runs, shown as `flaky:{flips, window}`.
- **Regression.** `(fp_stable, test_id)` fails now, and the test passed in the last **verified** run on an ancestor tree.
- **Dirty trees.** Valid input, because tree hashes are content-addressed.

## 9. Front ends

Progressive disclosure, one level at a time:
1. `run`: a summary of at most 4 KiB.
2. `failures`: L2 groups, paged.
3. `detail`: one group, with occurrences paginated at 64 KiB per page.
4. `raw`: a redacted byte range, at most 64 KiB.

Every response carries:
- `schema_version`
- `run_id`
- `status{phase, verdict, scope, verified, exit_code}` (`verdict` only when `phase = done`)
- `next[]`

Error responses carry the same envelope fields with `run_id: null`,
`status: null` and `next: []` when not applicable (R4-C9/G8; see
CONTRACTS §2).

MCP `structuredContent` is byte-identical to the CLI `--json` output, and a parity test enforces it.

## 10. Optional intelligence (ADR-016)
`LineSelector` and `RankHint` are opt-in external processes that receive redacted input.
- They may reorder or select.
- They may never drop, merge, or relabel groups, or change the verdict.

`trim-2` is reachable only through a separately built Go sidecar, `tools/fasttest-trim/`.
