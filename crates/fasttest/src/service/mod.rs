//! Service layer: the only API the CLI and MCP front ends call
//! (ARCHITECTURE §1). Wires adapter plan -> supervised exec ->
//! parse -> frame classify -> fp1 group/rank -> store
//! (results/groups/occurrences) -> `RunStatus::derive` -> budgeted
//! JSON envelope (ADR-015), plus the read-side queries behind
//! `failures`/`detail`/`raw`/`status`/`history`/`flaky`/`plan`/
//! `trust`/`cancel`/`gc`/`reindex`/`doctor` (see `read`).

pub mod detached;
pub mod read;
pub mod render;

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
    CancelToken, CommandSpec, ExecError, ExitKind, Grace, Progress, SweepPolicy, execute,
};
use fasttest_store::{
    Completion, NewRun, OccurrenceRecord, PreparedStateDir, RecordGroup, ResultRecord,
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
    /// `--no-doctests`: skip the verify doctest phase, waive V1.
    pub no_doctests: bool,
    /// `--idle-timeout`: cancel a run whose output stops growing.
    pub idle_timeout: Option<Duration>,
    /// `--sweep-orphans`: sweep also after clean exits.
    pub sweep_orphans: bool,
    /// `--isolate cgroup`: rejected until P8 (never silently ignored).
    pub isolate_cgroup: bool,
    /// `--plugin` requested on `run` (P5 loads plugins; P1 warns).
    pub plugin_requested: bool,
    /// Escalation grace per stage (`[run] grace` in config).
    pub grace: Duration,
    /// `--base <run>` reference, validated when given (P3 selection
    /// consumes it; P1 only checks it resolves).
    pub base_ref: Option<String>,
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
            scope: Scope::Full,
            scope_key: None,
            parent_run_id: None,
            flaky_pass: false,
            allow_empty: false,
            no_doctests: false,
            idle_timeout: None,
            sweep_orphans: false,
            isolate_cgroup: false,
            plugin_requested: false,
            grace: Duration::from_secs(2),
            base_ref: None,
            extra_warnings: Vec::new(),
            predetermined_run_id: None,
        }
    }

    /// The scope discriminator of this request.
    pub fn scope_kind(&self) -> ScopeKind {
        self.scope.kind()
    }

    /// Store scope key for this request.
    pub fn effective_scope_key(&self) -> String {
        if let Some(key) = &self.scope_key {
            return key.clone();
        }
        match &self.scope {
            Scope::Full => "full".to_owned(),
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
    /// Selection scope value (`status.scope` payload).
    pub scope: Scope,
    /// Content tree hash recorded for the run, when computed.
    pub tree_hash: Option<String>,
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
    let _ = store.recover_abandoned();
    Ok((root, store, prepared))
}

/// Content tree hash for `status` (ADR-009 shape; P3 owns the
/// cached production implementation and format). Read-only:
/// `git ls-files` when `.git` exists, else a bounded walk.
pub fn tree_hash_of(root: &Path) -> Option<String> {
    let files = git_listed_files(root).or_else(|| walked_files(root))?;
    let mut acc = String::new();
    for rel in files {
        let path = root.join(&rel);
        let meta = std::fs::symlink_metadata(&path).ok()?;
        let (mode, digest) = if meta.file_type().is_symlink() {
            let target = std::fs::read_link(&path).ok()?;
            (
                0o120000u32,
                sha256_hex(format!("link:{}", target.to_string_lossy()).as_bytes()),
            )
        } else if meta.is_file() {
            #[cfg(unix)]
            let mode = {
                use std::os::unix::fs::MetadataExt;
                meta.mode()
            };
            #[cfg(not(unix))]
            let mode = 0o100644u32;
            let bytes = std::fs::read(&path).ok()?;
            (mode, sha256_hex(&bytes))
        } else {
            continue;
        };
        acc.push_str(&rel);
        acc.push('\0');
        acc.push_str(&format!("{mode:o}"));
        acc.push('\0');
        acc.push_str(&digest);
        acc.push('\n');
    }
    Some(sha256_hex(acc.as_bytes()))
}

fn git_listed_files(root: &Path) -> Option<Vec<String>> {
    if !root.join(".git").exists() {
        return None;
    }
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args([
            "ls-files",
            "--cached",
            "--others",
            "--exclude-standard",
            "-z",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut files: Vec<String> = text
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        // Runner cache dirs churn on every execution; hashing them
        // would make `status` stale after any run. P3 owns the
        // production hash; this filter keeps P1 status usable.
        .filter(|rel| !rel.split('/').any(|seg| GIT_HASH_SKIP_DIRS.contains(&seg)))
        .collect();
    files.sort();
    Some(files)
}

const GIT_HASH_SKIP_DIRS: &[&str] = &[
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
    "node_modules",
    "target",
    ".cache",
    ".igel",
    ".fasttest",
];

const WALK_SKIP_DIRS: &[&str] = &[
    ".git",
    "target",
    "node_modules",
    ".fasttest",
    "dist",
    "build",
    "__pycache__",
    ".venv",
    "venv",
];

fn walked_files(root: &Path) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).ok()?;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if WALK_SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.push(rel.to_string_lossy().into_owned().replace('\\', "/"));
                }
            }
        }
    }
    out.sort();
    Some(out)
}

/// Execute, parse, group, persist, and derive one run.
pub fn run(req: &RunRequest) -> Result<RunOutcome, ServiceError> {
    if req.isolate_cgroup {
        return Err(ServiceError::usage(
            "usage",
            "--isolate cgroup is not available yet (isolation lands in P8)",
            "run without --isolate, or with --isolate none",
        ));
    }
    let (root, store, prepared) = open_writer_store(&req.root, req.state_dir.clone())?;
    if let Some(base) = &req.base_ref {
        // P1: validate only (selection consumes the ref in P3).
        store.resolve_run_ref(base)?;
    }
    let run_id = req.predetermined_run_id.clone().unwrap_or_else(new_run_id);
    let run_dir = prepared.dir.join("runs").join(run_id.as_str());
    std::fs::create_dir_all(run_dir.join("artifacts"))
        .map_err(|e| ServiceError::Io(e.to_string()))?;
    let plan_req = PlanReq {
        root: root.clone(),
        user_args: req.user_args.clone(),
        timeout: req.timeout,
        max_raw_bytes: req.max_raw_bytes,
    };
    let mut spec = req
        .adapter
        .plan(&req.detection, &plan_req, &run_dir)
        .map_err(|e| ServiceError::Plan(e.to_string()))?;
    apply_spec_overrides(&mut spec, req);
    execute_core(req, &store, &prepared, &root, &run_dir, &run_id, &spec)
}

/// Apply request-level supervisor overrides to a planned spec.
fn apply_spec_overrides(spec: &mut CommandSpec, req: &RunRequest) {
    if req.sweep_orphans {
        spec.sweep = SweepPolicy::Always;
    }
    spec.grace = Grace::new(req.grace);
}

/// Shared tail of `run`/`rerun`: begin row, execute+parse (plus the
/// verify doctest phase), group/rank, persist, derive, complete.
fn execute_core(
    req: &RunRequest,
    store: &Store,
    prepared: &PreparedStateDir,
    root: &Path,
    run_dir: &Path,
    run_id: &fasttest_core::RunId,
    spec: &CommandSpec,
) -> Result<RunOutcome, ServiceError> {
    let started = Instant::now();
    let tree_hash = tree_hash_of(root);
    store.begin_run_with_id(
        run_id,
        NewRun {
            scope_key: req.effective_scope_key(),
            parent_run_id: req.parent_run_id.clone(),
            kind: req.kind.clone(),
            scope: req.scope.clone(),
            framework: req.adapter.framework(),
            invocation: req.detection.invocation,
            argv: argv_strings(&spec.argv),
            cwd: root.to_path_buf(),
            env_fp: String::new(),
            tool_versions: None,
            tree_hash: tree_hash.clone(),
            git_head: None,
            supervisor_pid: Some(i64::from(std::process::id())),
            started_at: None,
        },
    )?;

    let mut result = execute_and_parse(
        req.adapter.parser(),
        spec,
        run_dir,
        root,
        req.detection.invocation,
        req.idle_timeout,
    )?;

    // verify: nextest doctest phase (VAL-ADAPT1-002), unless waived.
    if req.verify && !req.no_doctests && req.adapter.framework() == Framework::Nextest {
        let phase_dir = run_dir.join("doctest-phase");
        std::fs::create_dir_all(&phase_dir).map_err(|e| ServiceError::Io(e.to_string()))?;
        let na = NextestAdapter;
        let dspec = na.doctest_command(root, req.timeout, req.max_raw_bytes);
        static CARGO_PARSER: fasttest_core::adapters::cargo::CargoParser =
            fasttest_core::adapters::cargo::CargoParser;
        let dresult = execute_and_parse_inner(
            &CARGO_PARSER,
            &dspec,
            &phase_dir,
            root,
            req.detection.invocation,
            req.idle_timeout,
        )?;
        result = fasttest_core::merge_doctest_results(result, dresult);
    }

    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    // Group + rank (frames already classified by parsers with root).
    let root_str = root.to_string_lossy().into_owned();
    let fallback_scope = format!("{:?}", req.adapter.framework()).to_lowercase();
    let mut groups = fasttest_core::group_diagnostics(
        result.diagnostics.clone(),
        Some(&root_str),
        &fallback_scope,
    );
    fasttest_core::rank_groups(&mut groups);

    // Persist results/groups/occurrences.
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
    store.record_results(run_id, &records)?;
    let mut group_records = Vec::new();
    let mut occurrence_records = Vec::new();
    for (idx, g) in groups.iter().enumerate() {
        let rep = &g.group.representative;
        let fp_inputs = rep.site.as_ref().map(|site| {
            let out = fasttest_core::fingerprint(rep, site, Some(&root_str));
            serde_json::to_value(&out.inputs).unwrap_or(serde_json::Value::Null)
        });
        let snippet = rep.site.as_ref().and_then(|site| {
            render::snippet_for_site(root, &site.file, site.line)
                .and_then(|s| serde_json::to_value(&s).ok())
        });
        group_records.push(RecordGroup {
            group: g.group.clone(),
            rank: i64::try_from(idx + 1).unwrap_or(i64::MAX),
            fp_inputs: fp_inputs.unwrap_or(serde_json::Value::Null),
            snippet,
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
    store.record_groups(run_id, &group_records)?;
    store.record_occurrences(run_id, &occurrence_records)?;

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
    let derive_input = DeriveInput {
        scope_kind: req.scope_kind(),
        candidate_verdict: result.candidate_verdict,
        min_evidence: result.min_evidence,
        exit_agreement: result.exit_agreement,
        invocation: req.detection.invocation,
        tests_run: result.tests_run(),
        error_diagnostics: result.error_diagnostics(),
        doctests_complete,
        plugin_loaded: false,
        allow_unverified: req.allow_unverified && !req.verify && allow_eligible,
        flaky_pass: req.flaky_pass,
        allow_empty: req.allow_empty,
    };
    let totals = Totals {
        passed: i64::from(result.totals.passed),
        failed: i64::from(result.totals.failed),
        errored: i64::from(result.totals.errored),
        skipped: i64::from(result.totals.skipped),
        flaky: 0,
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
    let status = store.complete_run(
        run_id,
        Completion {
            derive_input,
            totals: Some(totals),
            ended_at: None,
            raw_bytes: Some(raw_bytes),
        },
    )?;

    let stdout_bytes = std::fs::metadata(run_dir.join("stdout"))
        .map(|m| m.len())
        .unwrap_or(0);
    let stderr_bytes = std::fs::metadata(run_dir.join("stderr"))
        .map(|m| m.len())
        .unwrap_or(0);
    let mut warnings: Vec<String> = req.extra_warnings.clone();
    warnings.extend(result.warnings.iter().cloned());
    if req.plugin_requested && !req.verify {
        // P1 loads no plugins (P5); the run is honest about it and
        // never verifies on the plugin's behalf (nothing was loaded).
        warnings.push("plugin_failed".to_owned());
    }
    if prepared.state_in_repo_warning {
        warnings.push("state_in_repo".to_owned());
    }
    Ok(RunOutcome {
        run_id: run_id.clone(),
        status,
        result,
        groups,
        framework: req.adapter.framework(),
        invocation: req.detection.invocation,
        argv: argv_strings(&spec.argv),
        duration_ms,
        stdout_bytes,
        stderr_bytes,
        warnings,
        scope: req.scope.clone(),
        tree_hash,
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
}

/// `--explain` (ADR-005): compute the plan and spawn nothing.
pub fn explain_plan(req: &RunRequest) -> Result<Explained, ServiceError> {
    let root = std::fs::canonicalize(&req.root)
        .map_err(|e| ServiceError::Io(format!("root {}: {e}", req.root.display())))?;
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
    };
    let planned = req
        .adapter
        .plan(&req.detection, &plan_req, &run_dir)
        .map_err(|e| ServiceError::Plan(e.to_string()));
    let _ = std::fs::remove_dir_all(&run_dir);
    let planned = planned?;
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
    for a in &explained.argv {
        out.push_str(&format!(" {a}"));
    }
    if let Some(idle) = explained.idle_timeout_s {
        out.push_str(&format!("\nidle_timeout: {idle}s"));
    }
    for (k, v) in &explained.env {
        out.push_str(&format!("\nenv: {k}={v}"));
    }
    for (name, source) in &explained.artifacts {
        out.push_str(&format!("\nartifact: {name} <- {source}"));
    }
    out.push('\n');
    Ok(out)
}

/// Secrets collected from the environment for redaction surfaces
/// (config `[redact] env_allowlist` names are excluded).
pub fn collect_secrets(cfg: &Config) -> Vec<String> {
    let env: Vec<(String, String)> = std::env::vars_os()
        .filter(|(name, _)| {
            !cfg.redact_env_allowlist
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
    fasttest_core::secrets_from_env(&env)
}

/// Execute one spec into `run_dir` and parse with `parser`.
fn execute_and_parse(
    parser: &'static dyn fasttest_core::Parser,
    spec: &CommandSpec,
    run_dir: &Path,
    root: &Path,
    invocation: InvocationKind,
    idle_timeout: Option<Duration>,
) -> Result<ParseResult, ServiceError> {
    execute_and_parse_inner(parser, spec, run_dir, root, invocation, idle_timeout)
}

fn map_exec_error(e: ExecError) -> ServiceError {
    match e {
        ExecError::SpawnFailed(inner) => ServiceError::coded(
            "spawn_failed",
            3,
            format!("failed to spawn runner: {inner}"),
            "check the runner is installed and on PATH",
        ),
        ExecError::IsolationUnsupported => ServiceError::usage(
            "usage",
            "--isolate cgroup is not available yet (isolation lands in P8)",
            "run without --isolate, or with --isolate none",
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
) -> Result<ParseResult, ServiceError> {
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
    let outcome = execute(spec, run_dir, &token, &progress).map_err(map_exec_error)?;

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
    let mut so = std::io::Cursor::new(read_file(&outcome.stdout.path));
    let mut se = std::io::Cursor::new(read_file(&outcome.stderr.path));
    Ok(parser.parse(&mut so, &mut se, &ctx))
}

// ---------------------------------------------------------------------------
// Runner-intent resolution shared by the CLI and MCP front ends
// (moved verbatim from `cli` in P2 so both surfaces build identical
// detections; the front ends stay thin).

/// Tier-1 runner name → framework (`generic` is CLI-wrap only).
pub fn framework_of_runner(name: &str) -> Option<Framework> {
    match name {
        "cargo" => Some(Framework::Cargo),
        "nextest" => Some(Framework::Nextest),
        "igl" => Some(Framework::Igl),
        "pytest" => Some(Framework::Pytest),
        "vitest" => Some(Framework::Vitest),
        "tsc" => Some(Framework::Tsc),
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
            } else if ((head == "python" || head == "python3")
                && second == "-m"
                && third == "pytest")
                || (head == "uv" && second == "run" && third == "pytest")
            {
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
            } else {
                prefix.push(OsString::from("vitest"));
            }
        }
        Framework::Tsc => {
            if head == "tsc" || head == "tsc.cmd" {
                prefix.push(rest.remove(0));
            } else {
                prefix.push(OsString::from("tsc"));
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
        return matches!(
            framework,
            Framework::Pytest
                | Framework::Cargo
                | Framework::Nextest
                | Framework::Vitest
                | Framework::Igl
        );
    }
    false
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
    if root.join("pyproject.toml").exists() || root.join("setup.py").exists() {
        return Ok(Framework::Pytest);
    }
    let pkg = root.join("package.json");
    if pkg.is_file() {
        let text = std::fs::read_to_string(&pkg).unwrap_or_default();
        let has_vitest = text.contains("\"vitest\"");
        let has_tsc = text.contains("\"typescript\"");
        return match (has_vitest, has_tsc) {
            (true, false) => Ok(Framework::Vitest),
            (false, true) => Ok(Framework::Tsc),
            (true, true) => Err(ServiceError::usage(
                "runner_ambiguous",
                "package.json declares both vitest and typescript",
                "pass --runner vitest|tsc",
            )),
            _ => Err(ServiceError::usage(
                "runner_not_detected",
                "package.json declares neither vitest nor typescript",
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
