//! Service layer: the only API the CLI and MCP front ends call
//! (ARCHITECTURE §1). Wires adapter plan -> supervised exec ->
//! parse -> frame classify -> fp1 group/rank -> store
//! (results/groups/occurrences) -> `RunStatus::derive` -> budgeted
//! JSON envelope (ADR-015), plus the read-side queries behind
//! `failures`/`detail`/`raw`/`status`/`history`/`flaky`/`plan`/
//! `trust`/`cancel`/`gc`/`reindex`/`doctor` (see `read`).

pub mod cache;
pub mod detached;
mod excerpt;
pub mod history;
mod plugin;
pub mod profile;
pub mod read;
pub mod redact;
pub mod render;
pub mod sidecar;

pub use read::{ReadResult, RerunRequest};

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use fasttest_core::{
    AmbGroup, ArtifactInput, DeriveInput, ExitInfo, Framework, InvocationKind, ParseCtx,
    ParseResult, RunId, Scope, ScopeKind,
};
use fasttest_exec::{
    CancelToken, CommandSpec, ExecError, ExitKind, Grace, OrphanStatus, Progress, SweepPolicy,
    execute,
};
use fasttest_store::{
    Completion, NewRun, OccurrenceRecord, PreparedStateDir, RawLimit, RecordGroup, ResultRecord,
    StateDirRequest, Store, StoreError, Totals, new_run_id, prepare_state_dir,
};

use crate::adapters::nextest::NextestAdapter;
use crate::adapters::{Adapter, Detection, DetectionKind, PlanReq};
use crate::config::{Config, sha256_hex};

/// Errors surfaced to the front ends. `Coded` carries the CONTRACTS
/// §2 error code + ADR-008 exit directly; the string variants keep
/// the original slice's coarse mapping.
#[derive(Debug)]
pub enum ServiceError {
    Plan(String),
    Io(String),
    /// Coded error: CONTRACTS §2 `error.code` + exit + hint.
    Coded {
        code: String,
        exit: u8,
        message: String,
        hint: String,
    },
}

impl ServiceError {
    /// Build a coded error.
    pub fn coded(
        code: impl Into<String>,
        exit: u8,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self::Coded {
            code: code.into(),
            exit,
            message: message.into(),
            hint: hint.into(),
        }
    }

    /// Usage/config error (exit 2).
    pub fn usage(
        code: impl Into<String>,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self::coded(code, 2, message, hint)
    }

    /// CONTRACTS §2 `(error.code, exit)` for this error.
    pub fn code_and_exit(&self) -> (&str, u8) {
        match self {
            Self::Coded { code, exit, .. } => (code.as_str(), *exit),
            Self::Plan(_) => ("usage", 2),
            Self::Io(_) => ("io", 3),
        }
    }

    /// Human-readable message (the part after `error: ` in text mode).
    pub fn message(&self) -> String {
        match self {
            Self::Coded { message, .. } => message.clone(),
            other => other.to_string(),
        }
    }

    /// CONTRACTS hint for text/JSON modes ("" when none is known).
    pub fn hint(&self) -> &str {
        match self {
            Self::Coded { hint, .. } => hint.as_str(),
            Self::Plan(_) => "fasttest run --explain to see the planned command",
            _ => "",
        }
    }
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Plan(m) => write!(f, "plan error: {m}"),
            Self::Io(m) => write!(f, "io error: {m}"),
            Self::Coded { message, .. } => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for ServiceError {}

/// Store errors map by variant (CONTRACTS §2 table): bad refs are
/// usage (2), availability problems infra (3), invariant breaks
/// internal (6).
impl From<StoreError> for ServiceError {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::RunNotFound { reference } => Self::usage(
                "run_not_found",
                format!("run not found: {reference}"),
                "fasttest status --json lists verified runs; `last` selects the most recent run",
            ),
            StoreError::GroupNotFound { reference } => Self::usage(
                "group_not_found",
                format!("group not found: {reference}"),
                "fasttest failures last --json lists group refs",
            ),
            StoreError::AmbiguousRunRef { reference, matches } => Self::usage(
                "usage",
                format!("ambiguous run prefix {reference}: {matches} runs match"),
                "use a longer run prefix",
            ),
            StoreError::AmbiguousGroupRef { reference, matches } => Self::usage(
                "usage",
                format!("ambiguous group reference {reference}: {matches} groups match"),
                "use the full group ref from fasttest failures --json",
            ),
            StoreError::InvalidRunRef { reference, reason }
            | StoreError::InvalidGroupRef { reference, reason } => Self::usage(
                "usage",
                format!("invalid reference {reference}: {reason}"),
                "run refs are `last` or a unique prefix of at least 6 chars; group refs are <run>:<12hex>",
            ),
            StoreError::InvalidRunId { id } => Self::usage(
                "usage",
                format!("invalid run id {id:?}"),
                "run ids are 26-char ULIDs; prefixes of at least 6 chars also work",
            ),
            StoreError::SymlinkRefused(path) => Self::coded(
                "store_unavailable",
                3,
                format!("refusing symlinked state path: {}", path.display()),
                "point --state-dir at a non-symlinked directory",
            ),
            StoreError::NotOwned { path, .. } | StoreError::InvalidStateDir { path, .. } => {
                Self::coded(
                    "store_unavailable",
                    3,
                    format!("state path {} is not usable", path.display()),
                    "check --state-dir ownership and permissions (dirs 0700, files 0600)",
                )
            }
            StoreError::HomeNotFound => Self::coded(
                "store_unavailable",
                3,
                "cannot resolve default state dir: neither XDG_STATE_HOME nor HOME is set",
                "set --state-dir or XDG_STATE_HOME",
            ),
            StoreError::ReadOnly => Self::coded(
                "store_unavailable",
                3,
                "store is read-only (newer schema version)",
                "upgrade fasttest to open this state dir for writing",
            ),
            StoreError::Io(e) => Self::coded("io", 3, e.to_string(), ""),
            // VAL-STORE-008: a corrupt DB is not an internal bug. A
            // reader never renames/rebuilds (that is the writer's
            // job), so point the caller at `reindex`, which does.
            StoreError::Sqlite(ref se) if fasttest_store::is_corruption_error(se) => Self::coded(
                "store_unavailable",
                3,
                format!("database is corrupt: {se}"),
                "run `fasttest reindex` to rename it aside and rebuild from runs/*/meta.json",
            ),
            StoreError::Invariant { message } => Self::coded(
                "internal",
                6,
                message,
                "fasttest doctor --json reports store health",
            ),
            other => Self::coded("internal", 6, other.to_string(), "raw output is preserved"),
        }
    }
}

impl From<std::io::Error> for ServiceError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

/// One run request from a front end.
#[derive(Clone)]
pub struct RunRequest {
    pub root: PathBuf,
    pub state_dir: Option<PathBuf>,
    pub adapter: &'static dyn Adapter,
    pub detection: Detection,
    pub user_args: Vec<OsString>,
    pub timeout: Duration,
    pub max_raw_bytes: u64,
    /// `verify` semantics: nextest adds the doctest phase; exits are
    /// never zeroed by modifiers.
    pub verify: bool,
    pub allow_unverified: bool,
    /// Store `kind`: `run` | `verify` | `rerun` | `wrap`.
    pub kind: String,
    /// Selection scope (Full/Filtered/Wrap/Rerun; Affected lands P3).
    pub scope: Scope,
    /// Scope-key override (suites); derived from `scope` when `None`.
    pub scope_key: Option<String>,
    /// Parent run for reruns.
    pub parent_run_id: Option<RunId>,
    /// `--flaky pass`.
    pub flaky_pass: bool,
    /// `--allow-empty` (ADR-021).
    pub allow_empty: bool,
    /// `--no-cache` (ADR-034): skip the hermetic cache lookup and write.
    pub no_cache: bool,
    /// `--no-doctests`: skip the verify doctest phase, waive V1.
    pub no_doctests: bool,
    /// `--idle-timeout`: cancel a run whose output stops growing.
    pub idle_timeout: Option<Duration>,
    /// `--sweep-orphans`: sweep also after clean exits.
    pub sweep_orphans: bool,
    /// `--isolate cgroup`: strong isolation via systemd-run scope
    /// (Linux opt-in, ADR-025). Where unavailable the exec engine
    /// errors before spawn (infra exit 3), never runs unisolated.
    pub isolate_cgroup: bool,
    /// `--plugin` requested on `run` (P5 loads plugins; `verify`
    /// never does — the service gates on `!verify`).
    pub plugin_requested: bool,
    /// Optional custom plugin path (`--plugin=<path>` or the
    /// user-global config key); `None` uses the embedded stock
    /// reporters. Never sourced from repo `fasttest.toml` (T1b).
    pub plugin_path: Option<PathBuf>,
    /// Escalation grace per stage (`[run] grace` in config).
    pub grace: Duration,
    /// `--base <run>` reference, validated when given (P3 selection
    /// consumes it; P1 only checks it resolves).
    pub base_ref: Option<String>,
    /// `--affected`: compute the ADR-009 selection in `run()`
    /// (subset with selector args, or Full with reasons).
    pub affected: bool,
    /// `--select=coverage` (P7, ADR-024): explicit opt-in to the
    /// deferred coverage tier. Selection still runs, but always
    /// resolves to Full with `coverage_tier_deferred`; no coverage
    /// map is read. Never set by default or repo config.
    pub select_coverage: bool,
    /// `--strategy failed-first` (ADR-009 composite, P6): rerun
    /// the last failures, then the affected subset, then a full
    /// run; the final scope is full. `run()` orchestrates the
    /// phases; each phase is its own stored run.
    pub strategy_failed_first: bool,
    /// Selection-injected selector argv (set by selection in
    /// `run()`, or directly by tests).
    pub selector_args: Vec<OsString>,
    /// ADR-009 scope key stored as the run's `scope_key`
    /// (computed in `run()` when empty). The run's `env_fp` is
    /// the pure environment fingerprint (ADR-011).
    pub selection_key: String,
    /// Precomputed tree snapshot from selection (avoids hashing
    /// twice on the affected path).
    pub manifest_snapshot: Option<crate::select::TreeSnapshot>,
    /// Precomputed [`crate::select::tool_identity`] (avoids
    /// spawning the tool's version probe twice per run).
    pub tool_identity: Option<String>,
    /// `[select]` configuration for selection.
    pub select_cfg: crate::select::SelectCfg,
    /// Extra env-allowlist names for the scope key.
    pub extra_env: Vec<String>,
    /// `--rank-hint <path>` / user-global `[run] sidecar` (ADR-016,
    /// VAL-ECO-003): opt-in RankHint sidecar invoked after the
    /// deterministic rank; the hint is post-validated as a
    /// permutation/subset and falls back to deterministic with
    /// `sidecar_failed` on any violation. CLI/user-global only —
    /// never repo config, never MCP (front ends leave it `None`).
    pub sidecar: Option<PathBuf>,
    /// `[redact] extra_patterns` for sidecar-input redaction.
    pub redact_patterns: Vec<String>,
    /// Secret values recorded by the parent run (rerun paths),
    /// merged into this run's write-time redaction set. A rerun in a
    /// session that no longer holds the producing environment must
    /// still redact every derived string and record the values it
    /// inherited (T3/ADR-027, persistence invariants).
    pub inherited_secrets: Vec<String>,
    /// Extra warning codes prepended to the outcome.
    pub extra_warnings: Vec<String>,
    /// Preallocated run id (MCP detached spawning: the server must
    /// know the id before the `__supervise` process writes the
    /// running row). `None` allocates inside [`run`].
    pub predetermined_run_id: Option<fasttest_core::RunId>,
}

impl RunRequest {
    /// Defaults for a plain full `run`.
    pub fn new(adapter: &'static dyn Adapter, detection: Detection, root: PathBuf) -> Self {
        Self {
            root,
            state_dir: None,
            adapter,
            detection,
            user_args: Vec::new(),
            timeout: Duration::from_secs(30 * 60),
            max_raw_bytes: 64 * 1024 * 1024,
            verify: false,
            allow_unverified: false,
            kind: "run".to_owned(),
            scope: Scope::full_plain(),
            scope_key: None,
            parent_run_id: None,
            flaky_pass: false,
            allow_empty: false,
            no_cache: false,
            no_doctests: false,
            idle_timeout: None,
            sweep_orphans: false,
            isolate_cgroup: false,
            plugin_requested: false,
            plugin_path: None,
            grace: Duration::from_secs(2),
            base_ref: None,
            affected: false,
            select_coverage: false,
            strategy_failed_first: false,
            selector_args: Vec::new(),
            selection_key: String::new(),
            manifest_snapshot: None,
            tool_identity: None,
            select_cfg: crate::select::SelectCfg::default(),
            extra_env: Vec::new(),
            sidecar: None,
            redact_patterns: Vec::new(),
            inherited_secrets: Vec::new(),
            extra_warnings: Vec::new(),
            predetermined_run_id: None,
        }
    }

    /// The scope discriminator of this request.
    pub fn scope_kind(&self) -> ScopeKind {
        self.scope.kind()
    }

    /// ADR-031: an explicitly scoped `run` (runner args filtered the
    /// suite). verify/rerun/affected/wrap never qualify.
    pub fn scoped_pass(&self) -> bool {
        self.kind == "run" && !self.verify && self.scope_kind() == ScopeKind::Filtered
    }

    /// Store scope key for this request: explicit override, then
    /// the ADR-009 key computed in `run()` (`selection_key`),
    /// then coarse fallbacks for paths that never compute it.
    pub fn effective_scope_key(&self) -> String {
        if let Some(key) = &self.scope_key {
            return key.clone();
        }
        if !self.selection_key.is_empty() {
            return self.selection_key.clone();
        }
        match &self.scope {
            Scope::Full { .. } => "full".to_owned(),
            Scope::Affected { .. } => "affected".to_owned(),
            Scope::Wrap => "wrap".to_owned(),
            Scope::Filtered => {
                let seed: Vec<String> = self
                    .user_args
                    .iter()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                format!("filtered:{}", &sha256_hex(seed.join("\0").as_bytes())[..16])
            }
            Scope::Rerun { of } => format!("rerun:{of}"),
        }
    }
}

/// A completed run, ready to render.
#[derive(Debug, Clone)]
pub struct RunOutcome {
    pub run_id: fasttest_core::RunId,
    pub status: fasttest_core::RunStatus,
    pub result: ParseResult,
    pub groups: Vec<AmbGroup>,
    pub framework: Framework,
    pub invocation: InvocationKind,
    pub argv: Vec<String>,
    pub duration_ms: u64,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    /// Warning codes (rendered as `{code}` objects, CONTRACTS §2).
    pub warnings: Vec<String>,
    /// Runs marked `abandoned` by recovery when this run's store was
    /// opened (VAL-STORE-003). Rendered as the `ids` of the
    /// `store_recovered` warning; empty when nothing was recovered.
    pub recovered_runs: Vec<fasttest_core::RunId>,
    /// Selection scope value (`status.scope` payload).
    pub scope: Scope,
    /// Content tree hash recorded for the run, when computed.
    pub tree_hash: Option<String>,
    /// `--strategy failed-first` phase records (P6), rendered as
    /// `data.strategy.phases` when non-empty. Empty for plain runs.
    pub strategy_phases: Vec<serde_json::Value>,
    /// Output-cap detail when the supervisor's `max_raw_bytes` (or
    /// `statvfs` floor) ended the run (VAL-EXEC-008; additive,
    /// `schema_version` stays 1). `None` for runs that ended on
    /// their own.
    pub raw_limit: Option<RawLimit>,
    /// Run directory holding raw `stdout`/`stderr`, for the text-mode
    /// raw backfill of failing runs (ADR-033). Not serialized.
    pub run_dir: Option<std::path::PathBuf>,
}

/// Redact one group's free-text fields in place before it is
/// persisted: representative message/`error_type`/symbol, every
/// occurrence diagnostic, and frame function names. Fingerprints,
/// sites and test identities stay untouched (structural identity:
/// grouping, rerun and history depend on them), and read surfaces
/// redact their rendered forms regardless.
fn redact_group(group: &mut AmbGroup, secrets: &[String], patterns: &[&str]) {
    group.group = redact::group(group.group.clone(), secrets, patterns);
    for occ in &mut group.occurrences {
        *occ = redact::diagnostic(occ, secrets, patterns);
    }
}

fn exit_info(kind: &ExitKind) -> ExitInfo {
    match kind {
        ExitKind::Code(c) => ExitInfo::Code(*c),
        ExitKind::Signal(s) => ExitInfo::Signal(*s),
        ExitKind::TimedOut => ExitInfo::TimedOut,
        ExitKind::Cancelled => ExitInfo::Cancelled,
        ExitKind::OutputLimit => ExitInfo::OutputLimit,
        ExitKind::SpawnFailed => ExitInfo::Code(-1),
    }
}

fn read_file(path: &Path) -> Vec<u8> {
    let mut f = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return Vec::new(),
    };
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    buf
}

/// argv as lossy strings for the store record.
fn argv_strings(argv: &[OsString]) -> Vec<String> {
    argv.iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

/// Explicit state-dir override: CLI `--state-dir`, else env.
pub fn explicit_state_dir(cli_value: Option<PathBuf>) -> Option<PathBuf> {
    cli_value.or_else(|| {
        std::env::var_os("FASTTEST_STATE_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    })
}

/// Resolve + create the state layout for `root` (writer path).
/// Returns the canonical root, the store, and the prepared dir.
/// Opening the writer recovers stale runs; callers read the ids back
/// with [`recovery_warning`] (or, for run paths, from the outcome)
/// and surface the `store_recovered` warning on their envelope.
pub fn open_writer_store(
    root: &Path,
    state_dir: Option<PathBuf>,
) -> Result<(PathBuf, Store, PreparedStateDir), ServiceError> {
    let root = std::fs::canonicalize(root)
        .map_err(|e| ServiceError::Io(format!("root {}: {e}", root.display())))?;
    let request = StateDirRequest {
        explicit: explicit_state_dir(state_dir),
        xdg_state_home: std::env::var_os("XDG_STATE_HOME").map(PathBuf::from),
        home: std::env::var_os("HOME").map(PathBuf::from),
    };
    let prepared = prepare_state_dir(&root, &request, None)?;
    let store = Store::open_writer(&prepared.dir)?;
    Ok((root, store, prepared))
}

/// Push the `store_recovered` warning when this process's writer open
/// abandoned stale runs, returning the ids it recovered (VAL-STORE-003).
/// The ids ride on the warning object so a caller can tell which runs
/// were reclaimed, and no verdict/exit is invented for them.
pub fn recovery_warning(store: &Store, warnings: &mut Vec<String>) -> Vec<fasttest_core::RunId> {
    let recovered = store.last_recovery();
    if !recovered.is_empty() {
        warnings.push("store_recovered".to_owned());
    }
    recovered
}

/// Content tree hash for `status` (ADR-009 shape, owned by
/// `crate::select`): `git ls-files` hashed in Rust within the
/// 2 s box; `None` on timeout/incomplete (never a partial hash).
pub fn tree_hash_of(root: &Path) -> Option<String> {
    crate::select::tree_hash(root)
}

/// Apply ADR-009 selection to a cloned request (S2: the same
/// computation backs `run`, `--explain`, and `plan`). Computes
/// the scope key, resolves the last-verified baseline from
/// `metas`, and on a subset injects the selector argv; on Full
/// the scope carries the classifier reasons (S3) and the
/// `selection_full_fallback` warning is added. Returns the
/// outcome for plan payloads.
fn apply_selection(
    req: &mut RunRequest,
    root: &Path,
    metas: &[fasttest_store::RunMeta],
) -> crate::select::SelectionOutcome {
    use crate::select::{Selection, SelectionInput};
    let input = SelectionInput {
        root: root.to_path_buf(),
        framework: req.adapter.framework(),
        user_args: req.user_args.clone(),
        base_ref: req.base_ref.clone(),
        coverage_opt_in: req.select_coverage,
        cfg: req.select_cfg.clone(),
        extra_env: req.extra_env.clone(),
        tool: req
            .tool_identity
            .clone()
            .unwrap_or_else(|| crate::select::tool_identity(root, req.adapter.framework())),
    };
    let outcome = crate::select::compute_selection(&input, metas);
    req.selection_key = outcome.scope_key.clone();
    req.manifest_snapshot = Some(outcome.snapshot.clone());
    match &outcome.selection {
        Selection::Subset {
            tier,
            reasons,
            selected,
            selector_args,
        } => {
            req.scope = Scope::affected(tier.as_str(), reasons.clone(), selected.clone());
            req.selector_args = selector_args.iter().map(OsString::from).collect();
        }
        Selection::Full { reasons } => {
            req.scope = Scope::full_with_reasons(reasons.clone());
        }
    }
    for warning in &outcome.warnings {
        if !req.extra_warnings.contains(warning) {
            req.extra_warnings.push(warning.clone());
        }
    }
    if outcome.selection.is_full()
        && !req
            .extra_warnings
            .iter()
            .any(|w| w == "selection_full_fallback")
    {
        req.extra_warnings
            .push("selection_full_fallback".to_owned());
    }
    outcome
}

/// Execute one run, or the `--strategy failed-first` composite
/// (ADR-009 P6): rerun the last failures, then the affected
/// subset, then a full run whose scope is `full` (the envelope
/// and verdict come from that final phase). Each phase is its
/// own stored run; phase records ride on the final outcome as
/// `data.strategy.phases`. A predetermined run id (MCP detached)
/// bypasses the composite — MCP never requests the strategy.
pub fn run(req: &RunRequest) -> Result<RunOutcome, ServiceError> {
    if req.strategy_failed_first && !req.verify && req.predetermined_run_id.is_none() {
        return run_failed_first(req);
    }
    run_single(req)
}

/// The rerun phase of failed-first: rerun the exact failed ids
/// of the latest failing run for this scope key + framework.
/// `None` (skip) when no such run exists or the rerun cannot be
/// reconstructed — the later phases still run.
fn rerun_phase(req: &RunRequest) -> Option<(RunOutcome, String)> {
    let dir = read::resolve_dir(&req.root, req.state_dir.clone()).ok()?;
    let metas = read::load_metas(&dir);
    let key = req.scope_key.clone().unwrap_or_else(|| {
        crate::select::scope_key(
            req.adapter.framework(),
            &req.user_args,
            &req.extra_env,
            &crate::select::tool_identity(&req.root, req.adapter.framework()),
        )
    });
    let parent = metas
        .iter()
        .filter(|m| {
            m.scope_key == key
                && m.framework == req.adapter.framework()
                && matches!(m.status, fasttest_store::MetaStatus::Done { .. })
                && m.tests.iter().any(|r| {
                    matches!(
                        r.outcome,
                        fasttest_core::Outcome::Failed
                            | fasttest_core::Outcome::Errored
                            | fasttest_core::Outcome::Timeout
                    )
                })
        })
        .max_by_key(|m| (m.started_at, m.run_id.as_str().to_owned()))?;
    let parent_id = parent.run_id.as_str().to_owned();
    let rr = read::RerunRequest {
        root: req.root.clone(),
        state_dir: req.state_dir.clone(),
        reference: parent_id.clone(),
        timeout: req.timeout,
        max_raw_bytes: req.max_raw_bytes,
        grace: req.grace,
        allow_unverified: false,
        flaky_pass: req.flaky_pass,
        idle_timeout: req.idle_timeout,
        sweep_orphans: req.sweep_orphans,
        // The composite rerun phase is a write path too.
        redact_patterns: req.redact_patterns.clone(),
        extra_env: req.extra_env.clone(),
        predetermined_run_id: None,
    };
    read::rerun(&rr).ok().map(|o| (o, parent_id))
}

fn phase_record(phase: &str, outcome: &RunOutcome) -> serde_json::Value {
    serde_json::json!({
        "phase": phase,
        "run_id": outcome.run_id.as_str(),
        "verdict": serde_json::to_value(outcome.status.verdict()).unwrap_or(serde_json::Value::Null),
        "exit_code": outcome.status.exit_code(),
        "scope_kind": serde_json::to_value(outcome.scope.kind()).unwrap_or(serde_json::Value::Null),
    })
}

/// Risk-ordered composite: rerun -> affected -> full.
fn run_failed_first(req: &RunRequest) -> Result<RunOutcome, ServiceError> {
    let mut phases: Vec<serde_json::Value> = Vec::new();
    // A stale run can be reclaimed by any phase's writer open; the
    // phase envelopes are not the response, so the recovery detail
    // is carried forward onto the final envelope (VAL-STORE-003).
    let mut recovered: Vec<fasttest_core::RunId> = Vec::new();
    match rerun_phase(req) {
        Some((outcome, parent_id)) => {
            let mut rec = phase_record("rerun", &outcome);
            rec["parent_run_id"] = serde_json::Value::String(parent_id);
            phases.push(rec);
            recovered.extend(outcome.recovered_runs.iter().cloned());
        }
        None => {
            phases.push(serde_json::json!({
                "phase": "rerun",
                "skipped": "no_prior_failures",
            }));
        }
    }
    let mut aff = req.clone();
    aff.affected = true;
    aff.strategy_failed_first = false;
    let aff_outcome = run_single(&aff)?;
    recovered.extend(aff_outcome.recovered_runs.iter().cloned());
    let aff_is_full = aff_outcome.scope.kind() == ScopeKind::Full;
    phases.push(phase_record("affected", &aff_outcome));
    if aff_is_full {
        // The affected selection already decided Full (classifier
        // or no selector tier): that execution IS the final full
        // phase — record it as such instead of running twice.
        let mut rec = phase_record("full", &aff_outcome);
        rec["note"] = serde_json::json!("affected_selection_full");
        phases.push(rec);
        let mut fin = aff_outcome;
        fin.strategy_phases = phases;
        fin.recovered_runs = dedupe_recovered(recovered, &mut fin.warnings);
        return Ok(fin);
    }
    let mut full = req.clone();
    full.affected = false;
    full.select_coverage = false;
    full.strategy_failed_first = false;
    full.scope = if user_filtered(full.adapter.framework(), &full.user_args) {
        Scope::Filtered
    } else {
        Scope::full_plain()
    };
    let mut fin = run_single(&full)?;
    recovered.extend(fin.recovered_runs.iter().cloned());
    phases.push(phase_record("full", &fin));
    fin.strategy_phases = phases;
    fin.recovered_runs = dedupe_recovered(recovered, &mut fin.warnings);
    Ok(fin)
}

/// Collapse the recovery ids gathered across composite phases and
/// make sure the final envelope carries exactly one
/// `store_recovered` warning when any phase recovered something.
fn dedupe_recovered(
    mut ids: Vec<fasttest_core::RunId>,
    warnings: &mut Vec<String>,
) -> Vec<fasttest_core::RunId> {
    ids.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    ids.dedup();
    if !ids.is_empty() && !warnings.iter().any(|w| w == "store_recovered") {
        warnings.insert(0, "store_recovered".to_owned());
    }
    ids
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedOutcomeEvidence {
    passed: u32,
    skipped: u32,
    xfailed: u32,
    duration_ms: u64,
    argv: Vec<String>,
    tree_hash: Option<String>,
}

/// Whether a request may read or write the hermetic cache (ADR-034).
/// Only `run` qualifies: a rerun narrows the suite through its
/// adapter argv, which the key does not see, so its pass would
/// replay as the full run's.
fn cache_eligible(req: &RunRequest) -> bool {
    req.kind == "run"
        && !req.verify
        && !req.affected
        && !req.select_coverage
        && req.base_ref.is_none()
        && cache::is_input_complete(req.adapter.framework())
}

fn try_hermetic_cache_hit(req: &RunRequest, prof: &mut profile::Profiler) -> Option<RunOutcome> {
    if !cache::enabled(req.no_cache) {
        return None;
    }
    if !cache_eligible(req) {
        return None;
    }
    let framework = req.adapter.framework();
    let t_cache = Instant::now();
    let root = std::fs::canonicalize(&req.root).ok()?;
    let request = StateDirRequest {
        explicit: explicit_state_dir(req.state_dir.clone()),
        xdg_state_home: std::env::var_os("XDG_STATE_HOME").map(PathBuf::from),
        home: std::env::var_os("HOME").map(PathBuf::from),
    };
    let prepared = prepare_state_dir(&root, &request, None).ok()?;
    if !prepared.dir.join("state.db").exists() {
        return None;
    }
    prof.record_span("cache_state_dir", t_cache);
    let t_manifest = Instant::now();
    let listing = cache::start_ignored_listing(&root);
    let snapshot = crate::select::compute_manifest(&root, crate::select::TREE_HASH_BUDGET);
    if snapshot.timed_out || snapshot.incomplete {
        return None;
    }
    prof.record_span("cache_manifest", t_manifest);
    let t_key = Instant::now();
    let tool = crate::select::tool_identity_cached(&root, framework, &prepared.dir);
    let env_fp = crate::select::env_fingerprint(&tool, &req.extra_env);
    let ignored = cache::collect_ignored_inputs(&root, framework, &snapshot.entries, listing)?;
    let unit_tag = format!(
        "{:?}:{:?}:{:?}:{}:{}",
        framework,
        req.detection.invocation,
        req.detection.subcommand,
        req.allow_empty,
        req.flaky_pass
    );
    let unit_key = cache::compute_unit_key_full(
        req.scope_key.as_deref().unwrap_or("default"),
        &unit_tag,
        &env_fp,
        &req.user_args,
        &snapshot.entries,
        &ignored,
    );
    prof.record_span("cache_key", t_key);
    let t_lookup = Instant::now();
    let store = Store::open_reader(&prepared.dir).ok()?;
    let entry = store.lookup_cache_entry(&unit_key).ok()??;
    prof.record_span("cache_lookup", t_lookup);
    if entry.outcome != "pass" {
        return None;
    }
    let ev: CachedOutcomeEvidence = serde_json::from_str(&entry.evidence).ok()?;
    prof.record_span("hermetic_cache_hit", t_cache);
    let totals = fasttest_core::TestTotals {
        passed: ev.passed,
        skipped: ev.skipped,
        xfailed: ev.xfailed,
        ..Default::default()
    };
    let result = ParseResult {
        totals,
        outcomes: Vec::new(),
        diagnostics: Vec::new(),
        candidate_verdict: fasttest_core::Verdict::Passed,
        min_evidence: fasttest_core::Evidence::Structured,
        exit_agreement: fasttest_core::ExitAgreement::Agrees,
        doctests_complete: true,
        incomplete: false,
        warnings: Vec::new(),
        lint_warnings: 0,
    };
    let status = fasttest_core::RunStatus::derive(DeriveInput {
        scope_kind: req.scope_kind(),
        candidate_verdict: fasttest_core::Verdict::Passed,
        min_evidence: fasttest_core::Evidence::Structured,
        exit_agreement: fasttest_core::ExitAgreement::Agrees,
        invocation: req.detection.invocation,
        tests_run: ev.passed + ev.skipped + ev.xfailed,
        error_diagnostics: 0,
        doctests_complete: true,
        plugin_loaded: false,
        allow_unverified: false,
        flaky_pass: req.flaky_pass,
        allow_empty: req.allow_empty,
        scoped_pass: req.scoped_pass(),
    });
    Some(RunOutcome {
        run_id: entry.run_id,
        status,
        result,
        groups: Vec::new(),
        framework,
        invocation: req.detection.invocation,
        argv: ev.argv,
        duration_ms: 0,
        stdout_bytes: 0,
        stderr_bytes: 0,
        warnings: Vec::new(),
        recovered_runs: Vec::new(),
        scope: req.scope.clone(),
        tree_hash: ev.tree_hash,
        strategy_phases: Vec::new(),
        raw_limit: None,
        run_dir: None,
    })
}

/// Execute, parse, group, persist, and derive one run.
fn run_single(req: &RunRequest) -> Result<RunOutcome, ServiceError> {
    let mut prof = profile::Profiler::from_env();
    if let Some(hit) = try_hermetic_cache_hit(req, &mut prof) {
        return Ok(hit);
    }
    let t_open = Instant::now();
    let (root, store, prepared) = open_writer_store(&req.root, req.state_dir.clone())?;
    prof.record_span("open_writer_store", t_open);
    if let Some(base) = &req.base_ref {
        store.resolve_run_ref(base)?;
    }
    // Selection + scope key (ADR-009). The scope key is computed
    // for every run so a later verified full run can serve as a
    // baseline; selection itself only runs for `--affected` (or
    // an explicit `--select=coverage`, which always resolves to
    // Full per ADR-024).
    let mut owned = req.clone();
    let framework = owned.adapter.framework();
    let selecting = (owned.affected || owned.select_coverage) && !owned.verify;
    let t_manifest = Instant::now();
    let tool = if selecting {
        crate::select::tool_identity_cached(&root, framework, &prepared.dir)
    } else {
        // The version probe and the tree hash are independent;
        // overlap them. A panicked hash thread leaves the snapshot
        // unset and `execute_core` hashes.
        std::thread::scope(|s| {
            let hash =
                s.spawn(|| crate::select::compute_manifest(&root, crate::select::TREE_HASH_BUDGET));
            let tool = crate::select::tool_identity_cached(&root, framework, &prepared.dir);
            owned.manifest_snapshot = hash.join().ok();
            tool
        })
    };
    prof.record_span("manifest_and_tool", t_manifest);
    owned.tool_identity = Some(tool.clone());
    if selecting {
        let metas = read::load_metas(&prepared.dir);
        apply_selection(&mut owned, &root, &metas);
    } else {
        owned.selection_key = crate::select::scope_key(
            owned.adapter.framework(),
            &owned.user_args,
            &owned.extra_env,
            &tool,
        );
    }
    let req = &owned;
    let run_id = req.predetermined_run_id.clone().unwrap_or_else(new_run_id);
    let run_dir = prepared.dir.join("runs").join(run_id.as_str());
    std::fs::create_dir_all(run_dir.join("artifacts"))
        .map_err(|e| ServiceError::Io(e.to_string()))?;
    let plan_req = PlanReq {
        root: root.clone(),
        user_args: req.user_args.clone(),
        timeout: req.timeout,
        max_raw_bytes: req.max_raw_bytes,
        selector_args: req.selector_args.clone(),
    };
    let mut spec = req
        .adapter
        .plan(&req.detection, &plan_req, &run_dir)
        .map_err(|e| ServiceError::Plan(e.to_string()))?;
    apply_spec_overrides(&mut spec, req);
    execute_core(
        req, &store, &prepared, &root, &run_dir, &run_id, &spec, &mut prof,
    )
}

/// Apply request-level supervisor overrides to a planned spec.
fn apply_spec_overrides(spec: &mut CommandSpec, req: &RunRequest) {
    if req.sweep_orphans {
        spec.sweep = SweepPolicy::Always;
    }
    if req.isolate_cgroup {
        spec.isolate = fasttest_exec::Isolation::Cgroup;
    }
    spec.grace = Grace::new(req.grace);
}

/// Shared tail of `run`/`rerun`: begin row, execute+parse (plus the
/// verify doctest phase), group/rank, persist, derive, complete.
#[allow(clippy::too_many_arguments)]
fn execute_core(
    req: &RunRequest,
    store: &Store,
    prepared: &PreparedStateDir,
    root: &Path,
    run_dir: &Path,
    run_id: &fasttest_core::RunId,
    spec: &CommandSpec,
    prof: &mut profile::Profiler,
) -> Result<RunOutcome, ServiceError> {
    let started = Instant::now();
    // ADR-009 manifest: reuse the selection snapshot when present,
    // else hash once here. Timed-out/incomplete snapshots record
    // no manifest (the run simply cannot become a baseline).
    let snapshot = req
        .manifest_snapshot
        .clone()
        .unwrap_or_else(|| crate::select::compute_manifest(root, crate::select::TREE_HASH_BUDGET));
    let tree_hash = if snapshot.timed_out || snapshot.incomplete {
        None
    } else {
        Some(snapshot.tree_hash.clone())
    };
    // Reporter plugins (ADR-017): opt-in only; `verify` never
    // loads one, so the suite runs unmodified there. A requested
    // plugin on an unsupported framework, or one blocked by the
    // PYTHONSAFEPATH/-I/-E guards, degrades to the plain plan
    // with a `plugin_failed` warning.
    let framework = req.adapter.framework();
    let mut plugin_failed_warn = false;
    let mut plugin_files: Option<plugin::PluginFiles> = None;
    let mut effective_spec = spec.clone();
    if req.plugin_requested && !req.verify {
        let blocked = !plugin::supported(framework)
            || (framework == Framework::Pytest
                && plugin::pytest_guards_block(&req.detection.prefix, &req.user_args));
        if blocked {
            plugin_failed_warn = true;
        } else {
            let files =
                plugin::prepare(run_dir, req.plugin_path.as_deref()).map_err(ServiceError::Io)?;
            plugin::apply(&mut effective_spec, framework, &files);
            plugin_files = Some(files);
        }
    }
    // Runs this invocation's writer open marked `abandoned`
    // (VAL-STORE-003). Captured before `begin_run` so the new row's
    // meta records it: a detached/MCP reconstruction of this run
    // later re-renders the same `store_recovered` warning.
    let recovered_runs: Vec<fasttest_core::RunId> = store.last_recovery();
    let t_begin = Instant::now();
    store.begin_run_with_id(
        run_id,
        NewRun {
            scope_key: req.effective_scope_key(),
            parent_run_id: req.parent_run_id.clone(),
            kind: req.kind.clone(),
            scope: req.scope.clone(),
            framework: req.adapter.framework(),
            invocation: req.detection.invocation,
            argv: argv_strings(&effective_spec.argv),
            cwd: root.to_path_buf(),
            // ADR-011: `env_fp` is the pure environment
            // fingerprint (tool + env allowlist), NOT the scope
            // key — flaky detection keys on it. The scope key is
            // stored separately in `scope_key`.
            env_fp: crate::select::env_fingerprint(
                &req.tool_identity.clone().unwrap_or_else(|| {
                    crate::select::tool_identity_cached(root, framework, &prepared.dir)
                }),
                &req.extra_env,
            ),
            tool_versions: None,
            tree_hash: tree_hash.clone(),
            git_head: crate::select::git_head(root),
            supervisor_pid: Some(i64::from(std::process::id())),
            recovered_runs: recovered_runs
                .iter()
                .map(|id| id.as_str().to_owned())
                .collect(),
            started_at: None,
        },
    )?;
    prof.record_span("begin_run", t_begin);
    if !snapshot.timed_out && !snapshot.incomplete {
        let t_rec_man = Instant::now();
        let entries: Vec<fasttest_store::ManifestEntry> =
            snapshot.entries.values().cloned().collect();
        store.record_manifest(run_id, &entries)?;
        prof.record_span("record_manifest", t_rec_man);
    }

    let t_exec = Instant::now();
    let (mut result, mut plugin_loaded, mut raw_limit) = execute_and_parse(
        req.adapter.parser(),
        &effective_spec,
        run_dir,
        root,
        req.detection.invocation,
        req.idle_timeout,
    )?;
    prof.record_span("execute_and_parse", t_exec);

    // Plugin import/load failure (no hello, no outcomes, raw
    // streams name the plugin): retry exactly once without the
    // plugin and warn `plugin_failed` (VAL-PLUGIN-005). A missing
    // hello with parsed outcomes never reaches here — the parser
    // already fell back to JUnit/JSON (VAL-PLUGIN-001).
    if let Some(files) = &plugin_files
        && !plugin_loaded
        && result.outcomes.is_empty()
    {
        let raw = format!(
            "{}\n{}",
            plugin::raw_head_tail(&run_dir.join("stdout"), 262_144),
            plugin::raw_head_tail(&run_dir.join("stderr"), 262_144)
        );
        if plugin::failure_signature(framework, files, &raw) {
            plugin::clean_run_outputs(run_dir);
            let (r2, loaded2, limit2) = execute_and_parse(
                req.adapter.parser(),
                spec,
                run_dir,
                root,
                req.detection.invocation,
                req.idle_timeout,
            )?;
            result = r2;
            plugin_loaded = loaded2;
            raw_limit = limit2;
            plugin_failed_warn = true;
        }
    }

    // verify: nextest doctest phase (VAL-ADAPT1-002), unless waived.
    if req.verify && !req.no_doctests && req.adapter.framework() == Framework::Nextest {
        let phase_dir = run_dir.join("doctest-phase");
        std::fs::create_dir_all(&phase_dir).map_err(|e| ServiceError::Io(e.to_string()))?;
        let na = NextestAdapter;
        let dspec = na.doctest_command(root, req.timeout, req.max_raw_bytes);
        static CARGO_PARSER: fasttest_core::adapters::cargo::CargoParser =
            fasttest_core::adapters::cargo::CargoParser;
        let (dresult, _, dlimit) = execute_and_parse_inner(
            &CARGO_PARSER,
            &dspec,
            &phase_dir,
            root,
            req.detection.invocation,
            req.idle_timeout,
        )?;
        if raw_limit.is_none() {
            raw_limit = dlimit;
        }
        result = fasttest_core::merge_doctest_results(result, dresult);
    }

    // Group + rank (frames already classified by parsers with root).
    let t_group = Instant::now();
    let root_str = root.to_string_lossy().into_owned();
    let fallback_scope = format!("{:?}", req.adapter.framework()).to_lowercase();
    let mut groups = fasttest_core::group_diagnostics(
        result.diagnostics.clone(),
        Some(&root_str),
        &fallback_scope,
    );
    prof.record_span("group_diagnostics", t_group);
    // Ranking happens after history annotation below (ADR-011
    // annotations feed the rank: new/flaky ordering).

    // Persist results first; groups/occurrences are recorded
    // after completion + annotation.
    let records: Vec<ResultRecord> = result
        .outcomes
        .iter()
        .map(|o| ResultRecord {
            test: o.test.clone(),
            attempt: 0,
            outcome: o.outcome,
            duration_ms: o.duration_ms.map(|d| i64::try_from(d).unwrap_or(i64::MAX)),
        })
        .collect();
    let t_rec_res = Instant::now();
    store.record_results(run_id, &records)?;
    prof.record_span("record_results", t_rec_res);

    let doctests_complete = if req.no_doctests {
        true // explicitly waived (DeriveInput contract)
    } else {
        result.doctests_complete
    };
    // --allow-unverified is zeroed for Filtered/Wrap scopes: derive
    // honours it only for Full/Affected/Rerun, and the service keeps
    // it false there too (p0-core-derive-model note; revisit via ADR).
    let allow_eligible = matches!(
        req.scope_kind(),
        ScopeKind::Full | ScopeKind::Affected | ScopeKind::Rerun
    );
    // A Test invocation whose runner retries hid a failure must never
    // reach derive as a clean `Passed` (VAL-CORE-007, false-green stop
    // rule). Parsers already report `PassedWithFlaky` for their
    // structured retry signal; this guard also covers a parser that
    // only counted the flaky total, and it never upgrades a
    // failure/timeout/contradiction.
    let candidate_verdict = fasttest_core::candidate_with_flaky(
        result.candidate_verdict,
        &result.totals,
        req.detection.invocation,
    );
    let derive_input = DeriveInput {
        scope_kind: req.scope_kind(),
        candidate_verdict,
        min_evidence: result.min_evidence,
        exit_agreement: result.exit_agreement,
        invocation: req.detection.invocation,
        tests_run: result.tests_run(),
        error_diagnostics: result.error_diagnostics(),
        doctests_complete,
        plugin_loaded,
        allow_unverified: req.allow_unverified && !req.verify && allow_eligible,
        flaky_pass: req.flaky_pass,
        allow_empty: req.allow_empty,
        scoped_pass: req.scoped_pass(),
    };
    let totals = Totals {
        passed: i64::from(result.totals.passed),
        failed: i64::from(result.totals.failed),
        errored: i64::from(result.totals.errored),
        skipped: i64::from(result.totals.skipped),
        // Runner retries hid a failure: CONTRACTS `totals.flaky`.
        flaky: i64::from(result.totals.flaky),
        xfailed: i64::from(result.totals.xfailed),
        xpassed: i64::from(result.totals.xpassed),
        timeout: i64::from(result.totals.timeout),
        not_run: i64::from(result.totals.not_run),
        diagnostics_total: i64::try_from(result.diagnostics.len()).unwrap_or(i64::MAX),
    };
    let raw_bytes = i64::try_from(
        std::fs::metadata(run_dir.join("stdout"))
            .map(|m| m.len())
            .unwrap_or(0)
            + std::fs::metadata(run_dir.join("stderr"))
                .map(|m| m.len())
                .unwrap_or(0),
    )
    .unwrap_or(i64::MAX);
    let t_complete = Instant::now();
    let status = store.complete_run(
        run_id,
        Completion {
            derive_input,
            totals: Some(totals),
            ended_at: None,
            raw_bytes: Some(raw_bytes),
            raw_limit: raw_limit.clone(),
        },
    )?;
    prof.record_span("complete_run", t_complete);

    // History annotation (ADR-011) against the now-done run:
    // new/flaky/regression per group, then rank, then persist
    // groups + occurrences with their final ranks.
    let t_annot = Instant::now();
    history::annotate_groups(store, root, run_id, &mut groups)?;
    prof.record_span("annotate_groups", t_annot);
    fasttest_core::rank_groups(&mut groups);
    // Opt-in RankHint sidecar (ADR-016): may only reorder the
    // deterministically ranked groups. Redacted+sanitized text
    // only; any failure/violation keeps deterministic order.
    let mut sidecar_failed = false;
    if let Some(sidecar_path) = &req.sidecar
        && !groups.is_empty()
    {
        let env: Vec<(String, String)> = std::env::vars_os()
            .filter(|(name, _)| {
                !req.extra_env
                    .iter()
                    .any(|allow| allow == &name.to_string_lossy())
            })
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        let secrets = fasttest_core::secrets_from_env(&env);
        let patterns: Vec<&str> = req.redact_patterns.iter().map(String::as_str).collect();
        let items: Vec<(String, String)> = groups
            .iter()
            .map(|g| {
                let rep = &g.group.representative;
                let mut text = format!(
                    "{} {:?} {}",
                    rep.error_type.as_deref().unwrap_or_default(),
                    rep.origin,
                    rep.message
                );
                if let Some(site) = &rep.site {
                    text.push_str(&format!(" {}:{}", site.file, site.line));
                }
                for occ in &g.occurrences {
                    if let Some(test) = &occ.test {
                        text.push_str(&format!(" {}", render::test_label(test)));
                    }
                }
                (
                    g.group.fp_strict.as_str().to_owned(),
                    fasttest_core::sanitize(&fasttest_core::redact_text(
                        &text, &secrets, &patterns,
                    )),
                )
            })
            .collect();
        let input_ids: Vec<String> = items.iter().map(|(id, _)| id.clone()).collect();
        match sidecar::invoke(sidecar_path, &items, run_dir)
            .ok()
            .and_then(|hint| fasttest_core::apply_rank_hint(&groups, &input_ids, &hint))
        {
            Some(reordered) => groups = reordered,
            None => sidecar_failed = true,
        }
    }
    let mut group_records = Vec::new();
    let mut occurrence_records = Vec::new();
    // T3 self-contained redaction: the producing process still has
    // its secret values, so redact every derived string **before**
    // persisting. A later session (no such env var) then renders the
    // stored `[redacted]` text without needing the producing
    // environment (VAL-SEC-003). Raw streams stay verbatim on disk
    // (VAL-EXEC-009); `runs/<ulid>/secrets.json` (0600) lets read
    // paths redact those and any freshly-read snippet source lines.
    // Values inherited from the parent run (rerun) are part of the
    // producing set: the rerun is the session that stores this run's
    // text, so it must apply the same secrets the parent did (a
    // rerun from a scrubbed shell would otherwise persist plaintext).
    let run_secrets = redact::merge(&redact::env_secrets(&req.extra_env), &req.inherited_secrets);
    let run_patterns: Vec<&str> = req.redact_patterns.iter().map(String::as_str).collect();
    fasttest_store::write_run_secrets(
        &prepared.dir,
        run_id,
        &fasttest_store::RunSecrets {
            secrets: run_secrets.clone(),
            // Record the patterns too: a reader in a later session
            // that lacks the producing config must still redact raw
            // windows and fresh snippet source (VAL-SEC-003).
            patterns: req.redact_patterns.clone(),
        },
    )?;
    let mut snippet_cache = render::SnippetCache::new(root);
    for (idx, g) in groups.iter().enumerate() {
        let rep = &g.group.representative;
        // Fingerprint inputs are derived from the true (pre-redaction)
        // message so `reindex`/collision views stay faithful, then the
        // JSON itself is redacted: the stored record never holds a
        // plaintext secret.
        let fp_inputs = rep.site.as_ref().map(|site| {
            let out = fasttest_core::fingerprint(rep, site, Some(&root_str));
            let inputs = serde_json::to_value(&out.inputs).unwrap_or(serde_json::Value::Null);
            redact::json_value(&inputs, &run_secrets, &run_patterns)
        });
        let snippet = rep.site.as_ref().and_then(|site| {
            snippet_cache
                .snippet_for_site(root, &site.file, site.line)
                .map(|mut s| {
                    redact::snippet(&mut s, &run_secrets, &run_patterns);
                    s
                })
        });
        group_records.push(RecordGroup {
            group: g.group.clone(),
            rank: i64::try_from(idx + 1).unwrap_or(i64::MAX),
            fp_inputs: fp_inputs.unwrap_or(serde_json::Value::Null),
            snippet: snippet.and_then(|s| serde_json::to_value(&s).ok()),
        });
        for (seq, occ) in g.occurrences.iter().enumerate() {
            occurrence_records.push(OccurrenceRecord {
                fp_strict: g.group.fp_strict.as_str().to_owned(),
                seq: i64::try_from(seq).unwrap_or(i64::MAX),
                test: occ.test.clone(),
                raw_span: occ.raw_span,
                frames: occ.frames.clone(),
            });
        }
    }
    // The persisted group/occurrence diagnostics carry only redacted
    // free text (messages, error types, symbols, frame functions).
    for record in &mut group_records {
        record.group = redact::group(record.group.clone(), &run_secrets, &run_patterns);
    }
    for record in &mut occurrence_records {
        redact::frames(&mut record.frames, &run_secrets, &run_patterns);
    }
    for g in &mut groups {
        redact_group(g, &run_secrets, &run_patterns);
    }
    let t_rec_grp = Instant::now();
    if !group_records.is_empty() {
        store.record_groups(run_id, &group_records)?;
    }
    if !occurrence_records.is_empty() {
        store.record_occurrences(run_id, &occurrence_records)?;
    }
    prof.record_span("record_groups_occurrences", t_rec_grp);
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let stdout_bytes = std::fs::metadata(run_dir.join("stdout"))
        .map(|m| m.len())
        .unwrap_or(0);
    let stderr_bytes = std::fs::metadata(run_dir.join("stderr"))
        .map(|m| m.len())
        .unwrap_or(0);
    let mut warnings: Vec<String> = req.extra_warnings.clone();
    warnings.extend(result.warnings.iter().cloned());
    let recovered_runs = recovery_warning(store, &mut warnings);
    if sidecar_failed {
        // RankHint sidecar violated its contract (or failed):
        // deterministic order kept, verdict/groups untouched.
        warnings.push("sidecar_failed".to_owned());
    }
    if plugin_failed_warn {
        // Requested plugin was unsupported, guard-blocked, or
        // failed to import (retried once without it): the verdict
        // above comes from the plugin-free plan.
        warnings.push("plugin_failed".to_owned());
    }
    if prepared.state_in_repo_warning {
        warnings.push("state_in_repo".to_owned());
    }
    if status.verdict() == fasttest_core::Verdict::Passed
        && !snapshot.timed_out
        && !snapshot.incomplete
        && cache::enabled(req.no_cache)
        && cache_eligible(req)
        && let Some(ignored) = cache::collect_ignored_inputs(
            root,
            req.adapter.framework(),
            &snapshot.entries,
            cache::start_ignored_listing(root),
        )
    {
        let t_cache_w = Instant::now();
        let tool = req.tool_identity.clone().unwrap_or_else(|| {
            crate::select::tool_identity_cached(root, req.adapter.framework(), &prepared.dir)
        });
        let env_fp = crate::select::env_fingerprint(&tool, &req.extra_env);
        let unit_tag = format!(
            "{:?}:{:?}:{:?}:{}:{}",
            req.adapter.framework(),
            req.detection.invocation,
            req.detection.subcommand,
            req.allow_empty,
            req.flaky_pass
        );
        let unit_key = cache::compute_unit_key_full(
            req.scope_key.as_deref().unwrap_or("default"),
            &unit_tag,
            &env_fp,
            &req.user_args,
            &snapshot.entries,
            &ignored,
        );
        let ev = CachedOutcomeEvidence {
            passed: result.totals.passed,
            skipped: result.totals.skipped,
            xfailed: result.totals.xfailed,
            duration_ms,
            argv: argv_strings(&effective_spec.argv),
            tree_hash: tree_hash.clone(),
        };
        if let Ok(evidence) = serde_json::to_string(&ev) {
            let now_ms = i64::try_from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0),
            )
            .unwrap_or(0);
            let _ = store.insert_cache_entry(&fasttest_store::store::CacheEntry {
                key: unit_key,
                unit: "all".to_owned(),
                run_id: run_id.clone(),
                outcome: "pass".to_owned(),
                evidence,
                created_at: now_ms,
            });
        }
        prof.record_span("write_cache", t_cache_w);
    }
    Ok(RunOutcome {
        run_id: run_id.clone(),
        status,
        result,
        groups,
        framework: req.adapter.framework(),
        invocation: req.detection.invocation,
        argv: argv_strings(&effective_spec.argv),
        duration_ms,
        stdout_bytes,
        stderr_bytes,
        warnings,
        recovered_runs,
        scope: req.scope.clone(),
        tree_hash,
        strategy_phases: Vec::new(),
        raw_limit,
        run_dir: Some(run_dir.to_path_buf()),
    })
}

/// What `--explain` reports for a request (spawns nothing).
#[derive(Debug, Clone)]
pub struct Explained {
    pub framework: Framework,
    pub detection_kind: crate::adapters::DetectionKind,
    pub tier: u8,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub artifacts: Vec<(String, String)>,
    pub timeout_s: u64,
    pub idle_timeout_s: Option<u64>,
    pub max_raw_bytes: u64,
    pub scope_kind: ScopeKind,
    /// ADR-009 selection scope object (kind/tier/reasons/selected)
    /// when `--affected` was requested; `plan` and the eventual
    /// run produce the identical object (S2).
    pub selection_scope: Option<serde_json::Value>,
    /// Selector argv injected by selection (e.g. `-p` pairs).
    pub selector_args: Vec<String>,
}

/// `--explain` (ADR-005): compute the plan and spawn nothing.
pub fn explain_plan(req: &RunRequest) -> Result<Explained, ServiceError> {
    let root = std::fs::canonicalize(&req.root)
        .map_err(|e| ServiceError::Io(format!("root {}: {e}", req.root.display())))?;
    // Selection agreement (VAL-CLI-008): `--affected --explain`
    // runs the identical selection computation as the run, so
    // the explained argv carries the same selector injection.
    // `--select=coverage --explain` likewise shows the deferred
    // Full scope (ADR-024).
    let mut owned = req.clone();
    let mut selection_scope: Option<serde_json::Value> = None;
    let mut selector_args: Vec<String> = Vec::new();
    if (owned.affected || owned.select_coverage) && !owned.verify {
        let metas = read::resolve_dir(&root, req.state_dir.clone())
            .map(|dir| read::load_metas(&dir))
            .unwrap_or_default();
        let outcome = apply_selection(&mut owned, &root, &metas);
        selection_scope = Some(outcome.selection.scope_json());
        selector_args = outcome.selection.selector_args().to_vec();
    }
    let req = &owned;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let run_dir =
        std::env::temp_dir().join(format!("fasttest-explain-{}-{stamp}", std::process::id()));
    std::fs::create_dir_all(&run_dir).map_err(|e| ServiceError::Io(e.to_string()))?;
    let plan_req = PlanReq {
        root: root.clone(),
        user_args: req.user_args.clone(),
        timeout: req.timeout,
        max_raw_bytes: req.max_raw_bytes,
        selector_args: req.selector_args.clone(),
    };
    let planned = req
        .adapter
        .plan(&req.detection, &plan_req, &run_dir)
        .map_err(|e| ServiceError::Plan(e.to_string()));
    let mut planned = planned?;
    // `--explain` shows the exact plugin wiring (appended
    // PYTHONPATH, PYTEST_ADDOPTS, reporter argv) without
    // spawning anything (VAL-PLUGIN-004).
    let fw = req.adapter.framework();
    if req.plugin_requested
        && !req.verify
        && plugin::supported(fw)
        && !(fw == Framework::Pytest
            && plugin::pytest_guards_block(&req.detection.prefix, &req.user_args))
    {
        let files =
            plugin::prepare(&run_dir, req.plugin_path.as_deref()).map_err(ServiceError::Io)?;
        plugin::apply(&mut planned, fw, &files);
    }
    let _ = std::fs::remove_dir_all(&run_dir);
    Ok(Explained {
        framework: req.adapter.framework(),
        detection_kind: req.detection.kind,
        tier: req.adapter.injection_tier(&req.detection),
        argv: planned
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect(),
        env: planned
            .env
            .set
            .iter()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect(),
        artifacts: planned
            .artifacts
            .iter()
            .map(|a| (a.name.clone(), a.source.display().to_string()))
            .collect(),
        timeout_s: req.timeout.as_secs(),
        idle_timeout_s: req.idle_timeout.map(|d| d.as_secs()),
        max_raw_bytes: req.max_raw_bytes,
        scope_kind: req.scope_kind(),
        selection_scope,
        selector_args,
    })
}

/// `--explain` as text (spawns nothing).
pub fn explain(req: &RunRequest) -> Result<String, ServiceError> {
    let explained = explain_plan(req)?;
    let mut out = format!(
        "framework: {}\ndetection: {:?}\ntier: {}\nscope: {:?}\ntimeout: {}s\nmax_raw_bytes: {}\nargv:",
        serde_json::to_string(&explained.framework).unwrap_or_default(),
        explained.detection_kind,
        explained.tier,
        explained.scope_kind,
        explained.timeout_s,
        explained.max_raw_bytes,
    );
    let secrets = redact::env_secrets(&[]);
    let patterns: Vec<&str> = req.redact_patterns.iter().map(String::as_str).collect();
    for a in &explained.argv {
        out.push_str(&format!(
            " {}",
            fasttest_core::redact_text(a, &secrets, &patterns)
        ));
    }
    if let Some(idle) = explained.idle_timeout_s {
        out.push_str(&format!("\nidle_timeout: {idle}s"));
    }
    for (k, v) in &explained.env {
        out.push_str(&format!(
            "\nenv: {k}={}",
            fasttest_core::redact_text(v, &secrets, &patterns)
        ));
    }
    for (name, source) in &explained.artifacts {
        out.push_str(&format!("\nartifact: {name} <- {source}"));
    }
    if let Some(scope) = &explained.selection_scope {
        out.push_str(&format!("\nselection_scope: {scope}"));
    }
    out.push('\n');
    Ok(out)
}

/// Secrets collected from the current environment for redaction
/// surfaces (`[redact] env_allowlist` names are excluded). Read
/// surfaces merge these with the values recorded by the producing
/// run ([`redact::RunSecrets`]), so a reader in a different session
/// still redacts (T3).
pub fn collect_secrets(cfg: &Config) -> Vec<String> {
    redact::env_secrets(&cfg.redact_env_allowlist)
}

/// Execute one spec into `run_dir` and parse with `parser`.
/// Returns the parse result, whether a reporter plugin's `hello`
/// record was seen (V1 `plugin_loaded`, ADR-017), and the output-cap
/// detail when the supervisor's cap ended the run (VAL-EXEC-008).
fn execute_and_parse(
    parser: &'static dyn fasttest_core::Parser,
    spec: &CommandSpec,
    run_dir: &Path,
    root: &Path,
    invocation: InvocationKind,
    idle_timeout: Option<Duration>,
) -> Result<(ParseResult, bool, Option<RawLimit>), ServiceError> {
    execute_and_parse_inner(parser, spec, run_dir, root, invocation, idle_timeout)
}

fn map_exec_error(e: ExecError, program: &str) -> ServiceError {
    match e {
        // Name the program: "No such file or directory" alone left
        // agents guessing which of `python`/`pytest` was missing.
        ExecError::SpawnFailed(inner) => ServiceError::coded(
            "spawn_failed",
            3,
            format!("failed to spawn runner `{program}`: {inner}"),
            format!("`{program}` is not installed or not on PATH"),
        ),
        ExecError::IsolationUnavailable(why) => ServiceError::coded(
            "spawn_failed",
            3,
            format!(
                "cgroup isolation unavailable: {why}; \
                 the run was not started unisolated"
            ),
            "check `systemctl --user is-system-running`, or run with --isolate none",
        ),
        ExecError::Io(inner) => ServiceError::coded("io", 3, inner.to_string(), ""),
        other => ServiceError::coded("internal", 6, other.to_string(), "raw output is preserved"),
    }
}

fn execute_and_parse_inner(
    parser: &'static dyn fasttest_core::Parser,
    spec: &CommandSpec,
    run_dir: &Path,
    root: &Path,
    invocation: InvocationKind,
    idle_timeout: Option<Duration>,
) -> Result<(ParseResult, bool, Option<RawLimit>), ServiceError> {
    let token = CancelToken::new();
    // Idle timeout (ADR-021): the supervisor reports byte growth on
    // its poll cadence; when neither stream grows for the idle
    // window we cancel, which surfaces as exit 4 via the parser.
    let idle_state = std::sync::Arc::new(Mutex::new((0u64, Instant::now())));
    let token_for_cb = token.clone();
    let state_for_cb = idle_state.clone();
    let progress = move |p: Progress| {
        if let Some(idle) = idle_timeout {
            let total = p.stdout_bytes.saturating_add(p.stderr_bytes);
            let mut guard = state_for_cb
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if total > guard.0 {
                guard.0 = total;
                guard.1 = Instant::now();
            } else if guard.1.elapsed() >= idle {
                token_for_cb.cancel();
            }
        }
    };
    let outcome = execute(spec, run_dir, &token, &progress).map_err(|e| {
        let program = spec
            .argv
            .first()
            .map(|a| a.to_string_lossy().into_owned())
            .unwrap_or_default();
        map_exec_error(e, &program)
    })?;

    // Read artifacts the supervisor collected (stored copies).
    let mut artifacts = Vec::new();
    for art in &outcome.artifacts {
        if art.present
            && let Some(stored) = &art.stored
        {
            artifacts.push(ArtifactInput {
                name: art.name.clone(),
                bytes: read_file(stored),
            });
        }
    }

    let mut ctx = ParseCtx::new(exit_info(&outcome.exit), invocation);
    ctx.artifacts = artifacts;
    ctx.root = root.to_string_lossy().into_owned();
    if parser.framework() == Framework::Nextest {
        ctx.doctest_capable = Some(crate::adapters::nextest::target_has_doctests(root));
    }
    let plugin_loaded = fasttest_core::adapters::plugin_loaded_from_artifacts(&ctx.artifacts);
    let stdout_bytes = read_file(&outcome.stdout.path);
    let stderr_bytes = read_file(&outcome.stderr.path);
    let tail = fasttest_core::adapters::failure_tail(&stdout_bytes, &stderr_bytes, 8192);
    let mut so = std::io::Cursor::new(stdout_bytes);
    let mut se = std::io::Cursor::new(stderr_bytes);
    let mut result = parser.parse(&mut so, &mut se, &ctx);
    // VAL-CORE-005 (T9): an exit/parse contradiction always carries its
    // synthetic group, for every runner. Only cargo/junit_fw/jest/
    // eslint/ruff/go/dotnet used to call this inside their parsers, so
    // pytest/vitest/tsc/generic (and nextest) exited 1 with
    // `groups_total=0`. The shared post-parse path makes the contract
    // hold no matter which parser ran; every parser's own call is
    // idempotent with this one (dedupe on origin+error_type).
    fasttest_core::adapters::synthesize_contradictions(&mut result, &tail);
    // Orphan accounting is supervisor truth (ADR-004): surface it
    // in the envelope warnings instead of burying it in the
    // outcome struct. On platforms without pidfd/subreaper the
    // sweep is impossible and `orphans_unknown` says so (ADR-019).
    if outcome.orphans == OrphanStatus::Unknown {
        result.warnings.push("orphans_unknown".to_owned());
    } else if outcome.orphans_killed > 0 {
        result.warnings.push("orphans_killed".to_owned());
    }
    if outcome.orphans_remaining > 0 {
        result.warnings.push("orphans_remaining".to_owned());
    }
    if outcome.cgroup_capture_failed {
        // Requested cgroup isolation never captured its scope
        // path: the run proceeded without `cgroup.kill` handling
        // (backstopped by systemd teardown + subreaper sweep),
        // but that degradation is warned, never silent (M4
        // scrutiny follow-up to VAL-COVISO-006).
        result.warnings.push("cgroup_capture_failed".to_owned());
    }
    if outcome.raw_truncated && !result.warnings.iter().any(|w| w == "output_truncated") {
        // Never silent: any cut of a raw stream is reported on the
        // envelope warnings (even when Timeout/Cancelled/LowDisk was
        // the deciding exit reason) as well as persisted via
        // `raw_limit` on `meta.json`.
        result.warnings.push("output_truncated".to_owned());
    }
    let raw_limit = if outcome.limit_reason.is_some() || outcome.raw_truncated {
        Some(RawLimit {
            reason: outcome
                .limit_reason
                .unwrap_or(fasttest_exec::LimitReason::MaxRawBytes)
                .as_str()
                .to_owned(),
            cap_bytes: spec.max_raw_bytes,
            overshoot_bytes: outcome.overshoot_bytes,
            truncated: outcome.raw_truncated,
            after_exit: outcome.output_limit_after_exit,
        })
    } else {
        None
    };
    Ok((result, plugin_loaded, raw_limit))
}

// ---------------------------------------------------------------------------
// Runner-intent resolution shared by the CLI and MCP front ends
// (moved verbatim from `cli` in P2 so both surfaces build identical
// detections; the front ends stay thin).

/// Runner name → framework (`generic` is CLI-wrap only).
pub fn framework_of_runner(name: &str) -> Option<Framework> {
    match name {
        "cargo" => Some(Framework::Cargo),
        "nextest" => Some(Framework::Nextest),
        "igl" => Some(Framework::Igl),
        "pytest" => Some(Framework::Pytest),
        "vitest" => Some(Framework::Vitest),
        "jest" => Some(Framework::Jest),
        "go" => Some(Framework::GoTest),
        "tsc" => Some(Framework::Tsc),
        "eslint" => Some(Framework::Eslint),
        "ruff" => Some(Framework::Ruff),
        "clippy" => Some(Framework::Clippy),
        "maven" => Some(Framework::Maven),
        "gradle" => Some(Framework::Gradle),
        "dotnet" => Some(Framework::Dotnet),
        "playwright" => Some(Framework::Playwright),
        _ => None,
    }
}

/// Build the detection + effective user args for a runner from
/// trailing args. Accepts both the bare form (`-- -k x`) and the
/// full invocation (`-- cargo test -k x`): launcher tokens are
/// consumed.
pub fn build_detection(framework: Framework, user_args: &[OsString]) -> (Detection, Vec<OsString>) {
    let mut rest = user_args.to_vec();
    let mut prefix: Vec<OsString> = Vec::new();
    let head = rest
        .first()
        .map(|a| {
            a.to_string_lossy()
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_owned()
        })
        .unwrap_or_default();
    let second = rest
        .get(1)
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_default();
    let third = rest
        .get(2)
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_default();
    match framework {
        Framework::Pytest => {
            if head == "pytest" || head == "py.test" {
                prefix.push(rest.remove(0));
            } else if let Some(n) = crate::adapters::pytest::python_pytest_prefix_len(&rest) {
                prefix.extend(rest.drain(..n));
            } else if head == "uv" && second == "run" && third == "pytest" {
                prefix.extend(rest.drain(..3));
            }
            if prefix.is_empty() {
                prefix.push(OsString::from("pytest"));
            }
        }
        Framework::Vitest => {
            if head == "vitest" {
                prefix.push(rest.remove(0));
                if rest.first().is_some_and(|a| a.to_string_lossy() == "run") {
                    rest.remove(0);
                }
            } else if head == "npx" && second == "vitest" {
                prefix.extend(rest.drain(..2));
                if rest.first().is_some_and(|a| a.to_string_lossy() == "run") {
                    rest.remove(0);
                }
            } else {
                prefix.push(OsString::from("vitest"));
            }
        }
        Framework::Jest => {
            if head == "jest" {
                prefix.push(rest.remove(0));
            } else if head == "npx" && second == "jest" {
                prefix.extend(rest.drain(..2));
            } else {
                prefix.push(OsString::from("jest"));
            }
        }
        Framework::GoTest => {
            if head == "go" {
                prefix.push(rest.remove(0));
                if rest.first().is_some_and(|a| a.to_string_lossy() == "test") {
                    rest.remove(0);
                }
            } else {
                prefix.push(OsString::from("go"));
            }
        }
        Framework::Tsc => {
            if head == "tsc" || head == "tsc.cmd" {
                prefix.push(rest.remove(0));
            } else {
                prefix.push(OsString::from("tsc"));
            }
        }
        Framework::Eslint => {
            if head == "eslint" {
                prefix.push(rest.remove(0));
            } else if head == "npx" && second == "eslint" {
                prefix.extend(rest.drain(..2));
            } else {
                prefix.push(OsString::from("eslint"));
            }
        }
        Framework::Ruff => {
            if head == "ruff" {
                prefix.push(rest.remove(0));
                if rest.first().is_some_and(|a| a.to_string_lossy() == "check") {
                    rest.remove(0);
                }
            } else {
                prefix.push(OsString::from("ruff"));
            }
        }
        Framework::Clippy => {
            if head == "cargo" {
                prefix.push(rest.remove(0));
                if rest
                    .first()
                    .is_some_and(|a| a.to_string_lossy() == "clippy")
                {
                    prefix.push(rest.remove(0));
                }
            } else {
                prefix.push(OsString::from("cargo"));
                // subcommand token consumed below via plan argv;
                // keep detection shape (cargo, clippy).
                prefix.push(OsString::from("clippy"));
            }
        }
        Framework::Maven => {
            if head == "mvn" || head == "mvnw" || head == "mvn.cmd" {
                prefix.push(rest.remove(0));
            } else {
                prefix.push(OsString::from("mvn"));
            }
        }
        Framework::Gradle => {
            if head == "gradle" || head == "gradlew" {
                prefix.push(rest.remove(0));
            } else {
                prefix.push(OsString::from("gradle"));
            }
        }
        Framework::Dotnet => {
            if head == "dotnet" {
                prefix.push(rest.remove(0));
                if rest.first().is_some_and(|a| a.to_string_lossy() == "test") {
                    rest.remove(0);
                }
            } else {
                prefix.push(OsString::from("dotnet"));
            }
        }
        Framework::Playwright => {
            if head == "playwright" || head == "playwright.cmd" {
                prefix.push(rest.remove(0));
                if rest.first().is_some_and(|a| a.to_string_lossy() == "test") {
                    rest.remove(0);
                }
            } else if head == "npx" && second == "playwright" {
                prefix.extend(rest.drain(..2));
                if rest.first().is_some_and(|a| a.to_string_lossy() == "test") {
                    rest.remove(0);
                }
            } else {
                prefix.push(OsString::from("playwright"));
            }
        }
        Framework::Nextest => {
            if head == "cargo" {
                prefix.push(rest.remove(0));
                if rest
                    .first()
                    .is_some_and(|a| a.to_string_lossy() == "nextest")
                {
                    prefix.push(rest.remove(0));
                }
            } else if head == "nextest" || head == "cargo-nextest" {
                prefix.push(rest.remove(0));
            }
            if rest.first().is_some_and(|a| a.to_string_lossy() == "run") {
                rest.remove(0);
            }
            if prefix.is_empty() {
                prefix = vec![OsString::from("cargo"), OsString::from("nextest")];
            }
        }
        Framework::Cargo | Framework::Igl => {
            if head == "cargo" || head == "igl" {
                prefix.push(rest.remove(0));
            }
            if prefix.is_empty() {
                prefix.push(OsString::from(match framework {
                    Framework::Cargo => "cargo",
                    _ => "igl",
                }));
            }
        }
        _ => {}
    }
    let (subcommand, invocation) = match framework {
        Framework::Nextest => ("run".to_owned(), InvocationKind::Test),
        Framework::Cargo | Framework::Igl => {
            let first = rest
                .first()
                .map(|a| a.to_string_lossy().into_owned())
                .unwrap_or_else(|| "test".to_owned());
            let (sub, inv) = match first.as_str() {
                "build" => ("build", InvocationKind::Build),
                "check" => ("check", InvocationKind::Build),
                "clippy" => ("clippy", InvocationKind::Lint),
                _ => ("test", InvocationKind::Test),
            };
            if !rest.is_empty() && ["test", "build", "check", "clippy"].contains(&first.as_str()) {
                rest.remove(0);
            }
            (sub.to_owned(), inv)
        }
        Framework::Tsc => (String::new(), InvocationKind::Build),
        Framework::Eslint => ("lint".to_owned(), InvocationKind::Lint),
        Framework::Ruff => ("check".to_owned(), InvocationKind::Lint),
        Framework::Clippy => ("clippy".to_owned(), InvocationKind::Lint),
        Framework::Playwright => ("test".to_owned(), InvocationKind::Test),
        _ => (String::new(), InvocationKind::Test),
    };
    (
        Detection {
            kind: DetectionKind::Exact,
            framework,
            invocation,
            subcommand,
            args_from: prefix.len(),
            prefix,
        },
        rest,
    )
}

const FLAG_VALUE_SKIP: &[&str] = &[
    "-k",
    "-m",
    "-o",
    "-p",
    "-c",
    "--deselect",
    "--rootdir",
    "--junitxml",
    "--cov",
    "--test",
    "--bench",
    "--example",
    "-t",
    "-E",
    "--filter-expr",
    "--profile",
    "--tool-config-file",
    "--package",
    "--target",
    "--features",
    "--config",
    "--outputFile",
    "--reporter",
];

/// Whether the user explicitly filtered the run (positionals /
/// selection flags). A filtered pass is never verified (exit 7).
pub fn user_filtered(framework: Framework, args: &[OsString]) -> bool {
    let mut i = 0usize;
    while i < args.len() {
        let token = args[i].to_string_lossy().into_owned();
        if token == "--" {
            return i + 1 < args.len();
        }
        if token.starts_with('-') {
            if (token.starts_with("-k") && token.len() > 2)
                || (token.starts_with("-t") && token.len() > 2)
            {
                return true;
            }
            let name = token.split('=').next().unwrap_or(&token).to_owned();
            if matches!(
                name.as_str(),
                "-k" | "--keyword"
                    | "-t"
                    | "--testNamePattern"
                    | "-E"
                    | "--filter-expr"
                    | "--lf"
                    | "--failed-first"
                    | "--test"
                    | "--bench"
                    | "--example"
                    | "-run"
            ) {
                return true;
            }
            if FLAG_VALUE_SKIP.contains(&name.as_str()) && !token.contains('=') {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if framework == Framework::GoTest && matches!(token.as_str(), "./..." | "...") {
            i += 1;
            continue;
        }
        return matches!(
            framework,
            Framework::Pytest
                | Framework::Cargo
                | Framework::Nextest
                | Framework::Vitest
                | Framework::Jest
                | Framework::GoTest
                | Framework::Igl
                | Framework::Eslint
                | Framework::Ruff
                | Framework::Playwright
                | Framework::Dotnet
        );
    }
    false
}

/// Infer the framework directly from an explicit user command passed
/// after `--` (e.g. `npx vitest run ...`, `go test ./...`, `.venv/bin/pytest`).
/// Falls back to `None` when the leading tokens do not name a known runner,
/// allowing callers to fall back to `detect_framework_from_root`.
pub fn infer_framework_from_args(user_args: &[OsString]) -> Option<Framework> {
    let head = user_args
        .first()?
        .to_string_lossy()
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_owned();
    let second = user_args
        .get(1)
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_default();
    let third = user_args
        .get(2)
        .map(|a| a.to_string_lossy().into_owned())
        .unwrap_or_default();

    let is_js_exec = matches!(head.as_str(), "npx" | "pnpm" | "yarn" | "bunx");
    if is_js_exec {
        let tool = if (head == "pnpm" || head == "yarn") && second == "exec" {
            third.as_str()
        } else {
            second.as_str()
        };
        return match tool {
            "vitest" => Some(Framework::Vitest),
            "jest" => Some(Framework::Jest),
            "tsc" | "tsc.cmd" => Some(Framework::Tsc),
            "eslint" => Some(Framework::Eslint),
            "playwright" => Some(Framework::Playwright),
            _ => None,
        };
    }

    match head.as_str() {
        "pytest" | "py.test" => Some(Framework::Pytest),
        "uv" if second == "run" && matches!(third.as_str(), "pytest" | "py.test") => {
            Some(Framework::Pytest)
        }
        "uv" if second == "run" && third == "ruff" => Some(Framework::Ruff),
        "vitest" => Some(Framework::Vitest),
        "jest" => Some(Framework::Jest),
        "tsc" | "tsc.cmd" => Some(Framework::Tsc),
        "eslint" => Some(Framework::Eslint),
        "playwright" => Some(Framework::Playwright),
        "go" if second == "test" => Some(Framework::GoTest),
        "ruff" => Some(Framework::Ruff),
        "cargo" if second == "clippy" => Some(Framework::Clippy),
        "cargo" if second == "nextest" => Some(Framework::Nextest),
        "cargo" if second == "test" => Some(Framework::Cargo),
        "igl" if second == "test" => Some(Framework::Igl),
        "mvn" | "mvnw" => Some(Framework::Maven),
        "gradle" | "gradlew" => Some(Framework::Gradle),
        "dotnet" if second == "test" => Some(Framework::Dotnet),
        _ => {
            if crate::adapters::pytest::python_pytest_prefix_len(user_args).is_some() {
                Some(Framework::Pytest)
            } else {
                None
            }
        }
    }
}

/// Auto-detect the runner from the root manifests / config.
pub fn detect_framework_from_root(root: &Path, cfg: &Config) -> Result<Framework, ServiceError> {
    if let Some(name) = &cfg.default_runner {
        return framework_of_runner(name).ok_or_else(|| {
            ServiceError::usage(
                "runner_not_detected",
                format!("config default_runner {name:?} is not a Tier-1 runner"),
                "set [project] default_runner to cargo|nextest|igl|pytest|vitest|tsc, or pass --runner",
            )
        });
    }
    if root.join("Cargo.toml").exists() {
        return Ok(Framework::Cargo);
    }
    if root.join("go.mod").exists() {
        return Ok(Framework::GoTest);
    }
    if root.join("pyproject.toml").exists() || root.join("setup.py").exists() {
        return Ok(Framework::Pytest);
    }
    if root.join("pom.xml").exists() {
        return Ok(Framework::Maven);
    }
    if root.join("build.gradle").exists()
        || root.join("build.gradle.kts").exists()
        || root.join("settings.gradle").exists()
        || root.join("settings.gradle.kts").exists()
    {
        return Ok(Framework::Gradle);
    }
    if root.join("playwright.config.ts").exists()
        || root.join("playwright.config.js").exists()
        || root.join("playwright.config.mjs").exists()
    {
        return Ok(Framework::Playwright);
    }
    if let Ok(entries) = std::fs::read_dir(root) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.ends_with(".csproj") || name.ends_with(".sln") {
                return Ok(Framework::Dotnet);
            }
        }
    }
    let pkg = root.join("package.json");
    if pkg.is_file() {
        let text = std::fs::read_to_string(&pkg).unwrap_or_default();
        let has_vitest = text.contains("\"vitest\"");
        let has_jest = text.contains("\"jest\"");
        let has_tsc = text.contains("\"typescript\"");
        // A test runner outranks `typescript` (a typecheck dep in
        // nearly every TS repo); `scripts.test` breaks a vitest/jest
        // tie. Only a genuine tie stays ambiguous.
        let test_script = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v["scripts"]["test"].as_str().map(str::to_owned))
            .unwrap_or_default();
        return match (has_vitest, has_jest, has_tsc) {
            (true, false, _) => Ok(Framework::Vitest),
            (false, true, _) => Ok(Framework::Jest),
            (true, true, _) if test_script.contains("vitest") => Ok(Framework::Vitest),
            (true, true, _) if test_script.contains("jest") => Ok(Framework::Jest),
            (true, true, _) => Err(ServiceError::usage(
                "runner_ambiguous",
                "package.json declares both vitest and jest and scripts.test names neither",
                "pass --runner vitest|jest",
            )),
            (false, false, true) => Ok(Framework::Tsc),
            _ => Err(ServiceError::usage(
                "runner_not_detected",
                "package.json declares no known JS runner",
                "pass --runner <fw> or set [project] default_runner",
            )),
        };
    }
    Err(ServiceError::usage(
        "runner_not_detected",
        "no runner detected at this root",
        "pass --runner cargo|nextest|igl|pytest|vitest|tsc, or set [project] default_runner",
    ))
}

#[cfg(test)]
mod infer_framework_tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn infers_explicit_js_wrappers() {
        assert_eq!(
            infer_framework_from_args(&os(&["npx", "vitest", "run", "__tests__/base.js"])),
            Some(Framework::Vitest)
        );
        assert_eq!(
            infer_framework_from_args(&os(&["pnpm", "exec", "jest", "foo.test.ts"])),
            Some(Framework::Jest)
        );
        assert_eq!(
            infer_framework_from_args(&os(&["bunx", "tsc", "--noEmit"])),
            Some(Framework::Tsc)
        );
        assert_eq!(
            infer_framework_from_args(&os(&["yarn", "eslint", "."])),
            Some(Framework::Eslint)
        );
    }

    #[test]
    fn infers_python_rust_go_and_returns_none_for_flags() {
        assert_eq!(
            infer_framework_from_args(&os(&[".venv/bin/pytest", "tests/test_basic.py"])),
            Some(Framework::Pytest)
        );
        assert_eq!(
            infer_framework_from_args(&os(&["uv", "run", "pytest"])),
            Some(Framework::Pytest)
        );
        assert_eq!(
            infer_framework_from_args(&os(&["go", "test", "./..."])),
            Some(Framework::GoTest)
        );
        assert_eq!(
            infer_framework_from_args(&os(&["cargo", "test", "-p", "globset"])),
            Some(Framework::Cargo)
        );
        assert_eq!(
            infer_framework_from_args(&os(&["cargo", "nextest", "run"])),
            Some(Framework::Nextest)
        );
        assert_eq!(infer_framework_from_args(&os(&["-k", "foo"])), None);
        assert_eq!(infer_framework_from_args(&[]), None);
    }
}
