//! Service layer: the only API the CLI and MCP front ends call
//! (ARCHITECTURE §1). This slice wires adapter plan -> supervised
//! exec -> parse -> frame classify -> fp1 group/rank -> store
//! (results/groups/occurrences) -> `RunStatus::derive` -> budgeted
//! JSON envelope (ADR-015). The full CLI surface lands with the
//! CLI feature; `run`/`verify` here are the exercised path.

pub mod render;

use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fasttest_core::{
    AmbGroup, ArtifactInput, DeriveInput, ExitInfo, Framework, InvocationKind, ParseCtx,
    ParseResult, Scope, ScopeKind,
};
use fasttest_exec::{CancelToken, CommandSpec, ExitKind, execute};
use fasttest_store::{
    Completion, NewRun, OccurrenceRecord, RecordGroup, ResultRecord, StateDirRequest, Store,
    Totals, new_run_id, prepare_state_dir,
};

use crate::adapters::nextest::NextestAdapter;
use crate::adapters::{Adapter, Detection, PlanReq};

/// Errors surfaced to the front ends (exit-code mapping is the
/// caller's; see CONTRACTS §1).
#[derive(Debug)]
pub enum ServiceError {
    Plan(String),
    Exec(String),
    Store(String),
    Io(String),
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Plan(m) => write!(f, "plan error: {m}"),
            Self::Exec(m) => write!(f, "exec error: {m}"),
            Self::Store(m) => write!(f, "store error: {m}"),
            Self::Io(m) => write!(f, "io error: {m}"),
        }
    }
}

impl std::error::Error for ServiceError {}

impl From<fasttest_store::StoreError> for ServiceError {
    fn from(e: fasttest_store::StoreError) -> Self {
        Self::Store(e.to_string())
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
    pub warnings: Vec<String>,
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

/// Execute, parse, group, persist, and derive one run.
pub fn run(req: &RunRequest) -> Result<RunOutcome, ServiceError> {
    let root = std::fs::canonicalize(&req.root)
        .map_err(|e| ServiceError::Io(format!("root {}: {e}", req.root.display())))?;
    let explicit = req
        .state_dir
        .clone()
        .or_else(|| std::env::var_os("FASTTEST_STATE_DIR").map(PathBuf::from));
    let prepared = prepare_state_dir(
        &root,
        &StateDirRequest {
            explicit,
            xdg_state_home: None,
            home: None,
        },
        None,
    )?;
    let store = Store::open_writer(&prepared.dir)?;
    let _ = store.recover_abandoned();

    let run_id = new_run_id();
    let run_dir = prepared.dir.join("runs").join(run_id.as_str());
    std::fs::create_dir_all(run_dir.join("artifacts"))
        .map_err(|e| ServiceError::Io(e.to_string()))?;

    let plan_req = PlanReq {
        root: root.clone(),
        user_args: req.user_args.clone(),
        timeout: req.timeout,
        max_raw_bytes: req.max_raw_bytes,
    };
    let spec = req
        .adapter
        .plan(&req.detection, &plan_req, &run_dir)
        .map_err(|e| ServiceError::Plan(e.to_string()))?;

    // Wrap scope for the generic adapter (VAL-ADAPT1-007):
    // heuristic evidence + Wrap scope can never verify.
    let is_wrap = req.adapter.framework() == Framework::Generic;
    let (scope_value, scope_key, scope_kind) = if is_wrap {
        (Scope::Wrap, "wrap".to_owned(), ScopeKind::Wrap)
    } else {
        (Scope::Full, "full".to_owned(), ScopeKind::Full)
    };

    let started = Instant::now();
    store.begin_run_with_id(
        &run_id,
        NewRun {
            scope_key,
            parent_run_id: None,
            kind: if req.verify { "verify" } else { "run" }.to_owned(),
            scope: scope_value,
            framework: req.adapter.framework(),
            invocation: req.detection.invocation,
            argv: argv_strings(&spec.argv),
            cwd: root.clone(),
            env_fp: String::new(),
            tool_versions: None,
            tree_hash: None,
            git_head: None,
            supervisor_pid: Some(i64::from(std::process::id())),
            started_at: None,
        },
    )?;

    let mut result = execute_and_parse(
        req.adapter.parser(),
        &spec,
        &run_dir,
        &root,
        req.detection.invocation,
    )?;

    // verify: nextest doctest phase (VAL-ADAPT1-002).
    if req.verify && req.adapter.framework() == Framework::Nextest {
        let phase_dir = run_dir.join("doctest-phase");
        std::fs::create_dir_all(&phase_dir).map_err(|e| ServiceError::Io(e.to_string()))?;
        let na = NextestAdapter;
        let dspec = na.doctest_command(&root, req.timeout, req.max_raw_bytes);
        static CARGO_PARSER: fasttest_core::adapters::cargo::CargoParser =
            fasttest_core::adapters::cargo::CargoParser;
        let dresult = execute_and_parse_inner(
            &CARGO_PARSER,
            &dspec,
            &phase_dir,
            &root,
            req.detection.invocation,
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
    store.record_results(&run_id, &records)?;
    let mut group_records = Vec::new();
    let mut occurrence_records = Vec::new();
    for (idx, g) in groups.iter().enumerate() {
        let rep = &g.group.representative;
        let fp_inputs = rep.site.as_ref().map(|site| {
            let out = fasttest_core::fingerprint(rep, site, Some(&root_str));
            serde_json::to_value(&out.inputs).unwrap_or(serde_json::Value::Null)
        });
        group_records.push(RecordGroup {
            group: g.group.clone(),
            rank: i64::try_from(idx + 1).unwrap_or(i64::MAX),
            fp_inputs: fp_inputs.unwrap_or(serde_json::Value::Null),
            snippet: None,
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
    store.record_groups(&run_id, &group_records)?;
    store.record_occurrences(&run_id, &occurrence_records)?;

    let derive_input = DeriveInput {
        scope_kind,
        candidate_verdict: result.candidate_verdict,
        min_evidence: result.min_evidence,
        exit_agreement: result.exit_agreement,
        invocation: req.detection.invocation,
        tests_run: result.tests_run(),
        error_diagnostics: result.error_diagnostics(),
        doctests_complete: result.doctests_complete,
        plugin_loaded: false,
        allow_unverified: req.allow_unverified && !req.verify,
        flaky_pass: false,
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
        &run_id,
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
    let mut warnings = result.warnings.clone();
    if prepared.state_in_repo_warning {
        warnings.push("state_in_repo".to_owned());
    }
    Ok(RunOutcome {
        run_id,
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
    })
}

/// `--explain` (ADR-005): print the plan (tier, argv, env,
/// artifacts) and spawn nothing.
pub fn explain(req: &RunRequest) -> Result<String, ServiceError> {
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
    let tier = req.adapter.injection_tier(&req.detection);
    let mut out = format!(
        "framework: {}\ndetection: {:?}\ntier: {tier}\nargv:",
        serde_json::to_string(&req.adapter.framework()).unwrap_or_default(),
        req.detection.kind,
    );
    for a in &planned.argv {
        out.push_str(&format!(" {}", a.to_string_lossy()));
    }
    for (k, v) in &planned.env.set {
        out.push_str(&format!(
            "\nenv: {}={}",
            k.to_string_lossy(),
            v.to_string_lossy()
        ));
    }
    for art in &planned.artifacts {
        out.push_str(&format!(
            "\nartifact: {} <- {}",
            art.name,
            art.source.display()
        ));
    }
    out.push('\n');
    Ok(out)
}

/// Execute one spec into `run_dir` and parse with `parser`.
fn execute_and_parse(
    parser: &'static dyn fasttest_core::Parser,
    spec: &CommandSpec,
    run_dir: &Path,
    root: &Path,
    invocation: InvocationKind,
) -> Result<ParseResult, ServiceError> {
    execute_and_parse_inner(parser, spec, run_dir, root, invocation)
}

fn execute_and_parse_inner(
    parser: &'static dyn fasttest_core::Parser,
    spec: &CommandSpec,
    run_dir: &Path,
    root: &Path,
    invocation: InvocationKind,
) -> Result<ParseResult, ServiceError> {
    let token = CancelToken::new();
    let outcome =
        execute(spec, run_dir, &token, &|_| {}).map_err(|e| ServiceError::Exec(e.to_string()))?;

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
