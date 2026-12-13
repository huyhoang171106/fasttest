//! Detached-run support for the MCP surface (ADR-002/004/012,
//! CONTRACTS §3): `__supervise` re-exec spawning, the MCP
//! allowlist/trust/run-limit gates, and status reconstruction
//! from stored meta (the long-poll read path). Everything here
//! is `service`-layer: `cli`/`mcp` stay thin and never import
//! exec/store directly (verify.sh boundary gate).

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use fasttest_core::{
    AmbGroup, Diagnostic, Framework, InvocationKind, ParseResult, RunId, RunStatus, Scope,
    ScopeKind, TestOutcomeRecord, TestTotals,
};
use fasttest_store::{
    MetaStatus, RunMeta, StateDirRequest, Store, layout::now_ms, new_run_id, prepare_state_dir,
};
use serde::{Deserialize, Serialize};

use super::read::{self, RerunRequest};
use super::render::render_json;
use super::{
    RunOutcome, RunRequest, ServiceError, build_detection, detect_framework_from_root,
    explicit_state_dir, framework_of_runner, user_filtered,
};
use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, by_framework, detect_any,
};
use crate::config::Config;

/// The MCP `runner` enum (CONTRACTS §3): exactly these 15 names.
/// `generic` is deliberately absent (CLI `wrap` only, ADR-012).
pub const MCP_RUNNERS: &[&str] = &[
    "cargo",
    "nextest",
    "igl",
    "pytest",
    "vitest",
    "jest",
    "go",
    "tsc",
    "eslint",
    "ruff",
    "clippy",
    "maven",
    "gradle",
    "dotnet",
    "playwright",
];

fn coded(code: &str, exit: u8, msg: String, hint: &str) -> ServiceError {
    ServiceError::coded(code, exit, msg, hint)
}

fn not_allowed(msg: String) -> ServiceError {
    coded(
        "command_not_allowed",
        2,
        msg,
        "pass only allowlisted selection/filter/verbosity flags; see the adapter allowlist",
    )
}

// ---------------------------------------------------------------------------
// Allowlist (T1, ADR-012): every flag in MCP `args` (both `--f v`
// and `--f=v` forms, attached short values, and boolean bundles)
// must be on the adapter allowlist; hook flags are denied by name
// per runner first (so Tier-2 names with no adapter yet still
// reject `-exec`/`-D…` as `command_not_allowed`, not as a missing
// runner). Positional paths must resolve inside the root.

fn denylist_for(runner: &str) -> &'static [&'static str] {
    match runner {
        "pytest" => &[
            "-p",
            "-o",
            "-c",
            "--rootdir",
            "--junitxml",
            "--override-ini",
            "--config",
        ],
        "vitest" | "jest" => &[
            "--globalSetup",
            "--setupFiles",
            "--config",
            "--reporter",
            "--outputFile",
        ],
        "cargo" | "igl" | "clippy" => &["--config", "--message-format", "--tool-config"],
        "nextest" => &["--config-file", "--tool-config-file", "--config"],
        "go" => &["-exec", "-toolexec", "--exec", "--toolexec"],
        "maven" => &["-s", "--settings"],
        "gradle" => &["-I", "--init-script"],
        "eslint" => &["--config", "-f", "--format", "-o", "--output-file"],
        "ruff" => &["--config", "--output-format", "--output-file"],
        "playwright" => &["--config", "--reporter"],
        "dotnet" => &["--config", "--logger"],
        "tsc" => &["--outDir", "--outFile", "--declarationDir", "--pretty"],
        _ => &[],
    }
}

fn runner_name(fw: Framework) -> &'static str {
    match fw {
        Framework::Cargo => "cargo",
        Framework::Nextest => "nextest",
        Framework::Igl => "igl",
        Framework::Pytest => "pytest",
        Framework::Vitest => "vitest",
        Framework::Jest => "jest",
        Framework::GoTest => "go",
        Framework::Tsc => "tsc",
        Framework::Eslint => "eslint",
        Framework::Ruff => "ruff",
        Framework::Clippy => "clippy",
        Framework::Playwright => "playwright",
        Framework::Maven => "maven",
        Framework::Gradle => "gradle",
        Framework::Dotnet => "dotnet",
        Framework::Junit => "junit",
        Framework::Generic => "generic",
    }
}

/// Lexically normalize a joined path (no filesystem access).
fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn within(root: &Path, path: &Path) -> bool {
    path == root || path.starts_with(root)
}

/// A positional (or `--dir`-style value) must resolve inside
/// `root`: lexical normalization rejects `../` escapes, and for
/// existing paths (or the existing ancestor of a missing one)
/// canonicalization rejects symlink escapes (VAL-MCP-011).
fn check_inside_root(root: &Path, value: &str) -> Result<(), ServiceError> {
    if value.is_empty() || value == "-" {
        return Ok(());
    }
    let cand = if Path::new(value).is_absolute() {
        PathBuf::from(value)
    } else {
        root.join(value)
    };
    let normalized = normalize_lexical(&cand);
    let canon_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    // Resolve the deepest existing ancestor, then re-join the rest.
    let mut ancestor: &Path = &normalized;
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if ancestor.exists() {
            break;
        }
        match ancestor.file_name() {
            Some(name) => {
                rest.push(name.to_os_string());
                ancestor = ancestor.parent().unwrap_or(Path::new("/"));
            }
            None => break,
        }
    }
    let Ok(canon_ancestor) = std::fs::canonicalize(ancestor) else {
        return Err(not_allowed(format!(
            "path {value:?} is outside the workspace root"
        )));
    };
    let mut resolved = canon_ancestor;
    for part in rest.iter().rev() {
        resolved.push(part);
    }
    if !within(&canon_root, &resolved) {
        return Err(not_allowed(format!(
            "path {value:?} resolves outside the workspace root"
        )));
    }
    Ok(())
}

fn rule_for<'a>(rules: &'a [FlagRule], name: &str) -> Option<&'a FlagRule> {
    rules.iter().find(|r| r.name == name)
}

/// Validate MCP `args` for `runner_name` against its denylist and,
/// when an adapter exists, its allowlist. `adapter` may be `None`
/// for Tier-2 runner names (denylist still applies, T1).
pub fn validate_mcp_args(
    runner: &str,
    adapter: Option<&dyn Adapter>,
    args: &[String],
    root: &Path,
) -> Result<(), ServiceError> {
    let denied = denylist_for(runner);
    let deny = |flag: &str| -> ServiceError {
        not_allowed(format!(
            "flag {flag} is not allowed over MCP for runner {runner}"
        ))
    };
    let mut i = 0usize;
    while i < args.len() {
        let tok = &args[i];
        if tok == "--" {
            for pos in &args[i + 1..] {
                check_inside_root(root, pos)?;
            }
            return Ok(());
        }
        if !tok.starts_with('-') || tok == "-" {
            check_inside_root(root, tok)?;
            i += 1;
            continue;
        }
        // Flag token: `--name`, `--name=v`, `-f`, `-f=v`, `-fv`,
        // a boolean bundle `-vq`, or a multi-char single-dash
        // flag (`-run`, `-timeout`, ...; go style).
        let (name_part, inline) = match tok.split_once('=') {
            Some((n, v)) => (n.to_owned(), Some(v.to_owned())),
            None => (tok.clone(), None),
        };
        let is_long = name_part.starts_with("--");
        // Two-char prefix, only for the denylist check on
        // attached/bundled short forms (`-pfoo` still hits the
        // `-p` denylist entry). Char-based: never panics on a
        // non-ASCII flag body.
        let short_prefix: String = if !is_long && name_part.chars().count() > 2 {
            name_part.chars().take(2).collect()
        } else {
            name_part.clone()
        };
        if denied.contains(&name_part.as_str()) {
            return Err(deny(&name_part));
        }
        if denied.contains(&short_prefix.as_str()) {
            return Err(deny(&short_prefix));
        }
        if runner == "maven" && tok.starts_with("-D") {
            return Err(deny("-D"));
        }
        let Some(adapter) = adapter else {
            // Tier-2 runner with no adapter yet (P4): the denylist
            // above already ran; anything else is accepted here
            // and rejected by the caller as runner_not_detected.
            i += 1;
            continue;
        };
        let rules = adapter.allowed_flags();
        // Full-token match first: long flags, two-char shorts,
        // and multi-char single-dash flags (go `-run`,
        // `-timeout`, `-tags`, ...) in space and `=` forms.
        // Truncating these to two chars denied `-run TestAdd`
        // as `-r` (VAL-MCP-010); only tokens that match no rule
        // in full fall through to the attached-short assumption.
        if let Some(rule) = rule_for(rules, &name_part) {
            if rule.takes_value {
                let value = if let Some(ref v) = inline {
                    v.as_str()
                } else {
                    let Some(v) = args.get(i + 1) else {
                        return Err(ServiceError::usage(
                            "usage",
                            format!("flag {name_part} needs a value"),
                            "pass a value after the flag, or --flag=value",
                        ));
                    };
                    v.as_str()
                };
                if name_part == "--dir"
                    || (runner == "tsc" && (name_part == "-p" || name_part == "--project"))
                {
                    check_inside_root(root, value)?;
                }
                i += if inline.is_none() { 2 } else { 1 };
            } else {
                i += 1;
            }
            continue;
        }
        if is_long || name_part.len() == 2 || inline.is_some() {
            return Err(deny(&name_part));
        }
        // Short token, len > 2, no '=': attached value for a
        // takes-value flag (`-kexpr`), else a boolean bundle.
        let first = &short_prefix;
        if let Some(rule) = rule_for(rules, first) {
            if rule.takes_value {
                i += 1;
                continue;
            }
            // Boolean start of a bundle: every char must be a
            // known boolean short flag.
            let mut ok = true;
            for ch in name_part[1..].chars() {
                let single = format!("-{ch}");
                match rule_for(rules, &single) {
                    Some(r) if !r.takes_value => {}
                    _ => {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                i += 1;
                continue;
            }
            return Err(deny(first));
        }
        return Err(deny(first));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Supervised spec: the JSON the spawner hands to `__supervise`.

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SuperviseSpec {
    version: u32,
    run_id: String,
    kind: String,
    root: String,
    state_dir: Option<String>,
    framework: String,
    detection_kind: String,
    invocation: String,
    subcommand: String,
    args_from: usize,
    prefix: Vec<String>,
    user_args: Vec<String>,
    timeout_s: u64,
    max_raw_bytes: u64,
    verify: bool,
    scope_kind: String,
    scope_key: Option<String>,
    grace_s: u64,
    flaky_pass: bool,
    sweep_orphans: bool,
    reference: Option<String>,
    /// ADR-009 selection inputs (recomputed in the supervisor
    /// process by `service::run`, identical to the spawner's
    /// plan). Defaulted for spec back-compat.
    #[serde(default)]
    affected: bool,
    /// `--select=coverage` opt-in (P7 deferred tier, ADR-024).
    #[serde(default)]
    select_coverage: bool,
    #[serde(default)]
    base_ref: Option<String>,
    #[serde(default)]
    always_full_globs: Vec<String>,
    #[serde(default = "default_changed_ratio")]
    max_changed_ratio: f64,
    /// `[redact] env_allowlist` names: forwarded so the supervisor
    /// computes the same `env_fp`/scope key and excludes the same
    /// names from its collected secrets (ADR-027).
    #[serde(default)]
    extra_env: Vec<String>,
    /// `[redact] extra_patterns` (`FASTTEST_REDACT_EXTRA_PATTERNS`):
    /// the supervisor is the write path, so without this field an
    /// MCP-produced run stores pattern matches in plaintext while an
    /// identical CLI run stores none (Persistence invariants).
    #[serde(default)]
    redact_patterns: Vec<String>,
}

fn default_changed_ratio() -> f64 {
    0.30
}

fn invocation_name(inv: InvocationKind) -> &'static str {
    match inv {
        InvocationKind::Test => "test",
        InvocationKind::Build => "build",
        InvocationKind::Lint => "lint",
    }
}

fn invocation_from_name(name: &str) -> InvocationKind {
    match name {
        "build" => InvocationKind::Build,
        "lint" => InvocationKind::Lint,
        _ => InvocationKind::Test,
    }
}

fn scope_from_kind(kind: &str) -> Scope {
    match kind {
        "filtered" => Scope::Filtered,
        "wrap" => Scope::Wrap,
        "rerun" => Scope::full_plain(),
        "affected" => Scope::Affected {
            reasons: Vec::new(),
            tier: None,
            selected: Vec::new(),
        },
        _ => Scope::full_plain(),
    }
}

/// A spawned detached run: its preallocated id and supervisor pid.
#[derive(Debug, Clone)]
pub struct SpawnedRun {
    pub run_id: RunId,
    pub supervisor_pid: u32,
}

fn prepare_dir(root: &Path, state_dir: Option<PathBuf>) -> Result<PathBuf, ServiceError> {
    let canonical = std::fs::canonicalize(root)
        .map_err(|e| ServiceError::Io(format!("root {}: {e}", root.display())))?;
    let request = StateDirRequest {
        explicit: explicit_state_dir(state_dir),
        xdg_state_home: std::env::var_os("XDG_STATE_HOME").map(PathBuf::from),
        home: std::env::var_os("HOME").map(PathBuf::from),
    };
    let prepared = prepare_state_dir(&canonical, &request, None)?;
    Ok(prepared.dir)
}

fn write_spec(dir: &Path, spec: &SuperviseSpec) -> Result<PathBuf, ServiceError> {
    let spec_dir = dir.join("supervise");
    std::fs::create_dir_all(&spec_dir).map_err(|e| ServiceError::Io(e.to_string()))?;
    let path = spec_dir.join(format!("{}.json", spec.run_id));
    let bytes = serde_json::to_vec_pretty(spec).map_err(|e| ServiceError::Io(e.to_string()))?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts
        .open(&path)
        .map_err(|e| ServiceError::Io(e.to_string()))?;
    use std::io::Write as _;
    f.write_all(&bytes)
        .map_err(|e| ServiceError::Io(e.to_string()))?;
    Ok(path)
}

/// Spawn `fasttest __supervise <spec>` detached: own process group,
/// null stdio, never waited on by the spawner (a reaper thread
/// collects it), so MCP-server shutdown cannot kill the run
/// (CONTRACTS §3, VAL-MCP-006).
fn spawn_supervisor(spec_path: &Path) -> Result<u32, ServiceError> {
    let exe = std::env::current_exe().map_err(|e| ServiceError::Io(e.to_string()))?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("__supervise")
        .arg(spec_path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| coded("spawn_failed", 3, format!("spawning supervisor: {e}"), ""))?;
    let pid = child.id();
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(pid)
}

fn finish_spawn(
    root: &Path,
    state_dir: Option<PathBuf>,
    spec: SuperviseSpec,
) -> Result<SpawnedRun, ServiceError> {
    let run_id = RunId::new(spec.run_id.clone());
    let dir = prepare_dir(root, state_dir)?;
    std::fs::create_dir_all(dir.join("runs").join(run_id.as_str()).join("artifacts"))
        .map_err(|e| ServiceError::Io(e.to_string()))?;
    let spec_path = write_spec(&dir, &spec)?;
    let supervisor_pid = spawn_supervisor(&spec_path)?;
    Ok(SpawnedRun {
        run_id,
        supervisor_pid,
    })
}

/// Spawn a detached run for a prepared [`RunRequest`].
pub fn spawn_run(req: &RunRequest) -> Result<SpawnedRun, ServiceError> {
    let run_id = req.predetermined_run_id.clone().unwrap_or_else(new_run_id);
    let spec = SuperviseSpec {
        version: 1,
        run_id: run_id.as_str().to_owned(),
        kind: req.kind.clone(),
        root: req.root.to_string_lossy().into_owned(),
        state_dir: req
            .state_dir
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        framework: runner_name(req.adapter.framework()).to_owned(),
        detection_kind: match req.detection.kind {
            DetectionKind::Exact => "exact".to_owned(),
            DetectionKind::Wrapper => "wrapper".to_owned(),
        },
        invocation: invocation_name(req.detection.invocation).to_owned(),
        subcommand: req.detection.subcommand.clone(),
        args_from: req.detection.args_from,
        prefix: req
            .detection
            .prefix
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect(),
        user_args: req
            .user_args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect(),
        timeout_s: req.timeout.as_secs(),
        max_raw_bytes: req.max_raw_bytes,
        verify: req.verify,
        scope_kind: match req.scope_kind() {
            ScopeKind::Filtered => "filtered",
            ScopeKind::Wrap => "wrap",
            ScopeKind::Affected => "affected",
            _ => "full",
        }
        .to_owned(),
        scope_key: req.scope_key.clone(),
        grace_s: req.grace.as_secs(),
        flaky_pass: req.flaky_pass,
        sweep_orphans: req.sweep_orphans,
        reference: None,
        affected: req.affected,
        select_coverage: req.select_coverage,
        base_ref: req.base_ref.clone(),
        always_full_globs: req.select_cfg.always_full_globs.clone(),
        max_changed_ratio: req.select_cfg.max_changed_ratio,
        extra_env: req.extra_env.clone(),
        redact_patterns: req.redact_patterns.clone(),
    };
    finish_spawn(&req.root, req.state_dir.clone(), spec)
}

/// Spawn a detached rerun of `reference`'s failed tests.
#[allow(clippy::too_many_arguments)]
pub fn spawn_rerun(
    root: &Path,
    state_dir: Option<PathBuf>,
    reference: &str,
    timeout: Duration,
    max_raw_bytes: u64,
    grace: Duration,
    flaky_pass: bool,
    sweep_orphans: bool,
    redact_patterns: Vec<String>,
    extra_env: Vec<String>,
) -> Result<SpawnedRun, ServiceError> {
    let run_id = new_run_id();
    let spec = SuperviseSpec {
        version: 1,
        run_id: run_id.as_str().to_owned(),
        kind: "rerun".to_owned(),
        root: root.to_string_lossy().into_owned(),
        state_dir: state_dir.as_ref().map(|p| p.to_string_lossy().into_owned()),
        framework: String::new(),
        detection_kind: "exact".to_owned(),
        invocation: "test".to_owned(),
        subcommand: String::new(),
        args_from: 0,
        prefix: Vec::new(),
        user_args: Vec::new(),
        timeout_s: timeout.as_secs(),
        max_raw_bytes,
        verify: false,
        scope_kind: "rerun".to_owned(),
        scope_key: None,
        grace_s: grace.as_secs(),
        flaky_pass,
        sweep_orphans,
        reference: Some(reference.to_owned()),
        affected: false,
        select_coverage: false,
        base_ref: None,
        always_full_globs: Vec::new(),
        max_changed_ratio: 0.30,
        extra_env,
        redact_patterns,
    };
    finish_spawn(root, state_dir, spec)
}

/// `fasttest __supervise <spec.json>` entry (ADR-004 item 1):
/// prepare this process as the detached supervisor and run the
/// spec to completion. Returns the run's exit code.
pub fn supervise_main(spec_path: &Path) -> i32 {
    // First: a cancel during preparation must not kill us unrecorded.
    if let Err(e) = fasttest_exec::arm_early_cancel() {
        eprintln!("__supervise: arming signals: {e}");
        return 6;
    }
    let bytes = match std::fs::read(spec_path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("__supervise: reading spec: {e}");
            return 6;
        }
    };
    let spec: SuperviseSpec = match serde_json::from_slice(&bytes) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("__supervise: bad spec: {e}");
            return 6;
        }
    };
    let _ = std::fs::remove_file(spec_path);
    if spec.version != 1 {
        eprintln!("__supervise: unsupported spec version {}", spec.version);
        return 6;
    }
    if let Err(e) = fasttest_exec::prepare_supervisor_session() {
        eprintln!("__supervise: preparing supervisor: {e}");
        return 6;
    }
    let root = PathBuf::from(&spec.root);
    let state_dir = spec.state_dir.as_ref().map(PathBuf::from);
    let run_id = RunId::new(spec.run_id.clone());
    let outcome = if spec.kind == "rerun" {
        let reference = spec.reference.clone().unwrap_or_else(|| "last".to_owned());
        let req = RerunRequest {
            root,
            state_dir,
            reference,
            timeout: Duration::from_secs(spec.timeout_s),
            max_raw_bytes: spec.max_raw_bytes,
            grace: Duration::from_secs(spec.grace_s),
            allow_unverified: false,
            flaky_pass: spec.flaky_pass,
            idle_timeout: None,
            sweep_orphans: spec.sweep_orphans,
            redact_patterns: spec.redact_patterns.clone(),
            extra_env: spec.extra_env.clone(),
            predetermined_run_id: Some(run_id),
        };
        read::rerun(&req)
    } else {
        let Some(framework) = framework_of_runner(&spec.framework) else {
            eprintln!("__supervise: unknown framework {:?}", spec.framework);
            return 6;
        };
        let Some(adapter) = by_framework(framework) else {
            eprintln!("__supervise: no adapter for {:?}", spec.framework);
            return 6;
        };
        let detection = Detection {
            kind: if spec.detection_kind == "wrapper" {
                DetectionKind::Wrapper
            } else {
                DetectionKind::Exact
            },
            framework,
            invocation: invocation_from_name(&spec.invocation),
            subcommand: spec.subcommand.clone(),
            args_from: spec.args_from,
            prefix: spec.prefix.iter().map(OsString::from).collect(),
        };
        let mut req = RunRequest::new(adapter, detection, root);
        req.state_dir = state_dir;
        req.user_args = spec.user_args.iter().map(OsString::from).collect();
        req.timeout = Duration::from_secs(spec.timeout_s);
        req.max_raw_bytes = spec.max_raw_bytes;
        req.verify = spec.verify;
        req.kind = spec.kind.clone();
        req.scope = scope_from_kind(&spec.scope_kind);
        req.scope_key = spec.scope_key.clone();
        req.flaky_pass = spec.flaky_pass;
        req.sweep_orphans = spec.sweep_orphans;
        req.affected = spec.affected;
        req.select_coverage = spec.select_coverage;
        req.base_ref = spec.base_ref.clone();
        req.select_cfg = crate::select::SelectCfg {
            always_full_globs: spec.always_full_globs.clone(),
            max_changed_ratio: spec.max_changed_ratio,
        };
        req.extra_env = spec.extra_env.clone();
        // The write-time redaction inputs must survive the
        // spawner->supervisor hand-off, exactly as in the spawner's
        // own request (Persistence invariants, ADR-027).
        req.redact_patterns = spec.redact_patterns.clone();
        req.grace = Duration::from_secs(spec.grace_s);
        req.predetermined_run_id = Some(run_id);
        super::run(&req)
    };
    match outcome {
        Ok(outcome) => i32::from(outcome.status.exit_code()),
        Err(e) => {
            let (_code, exit) = e.code_and_exit();
            eprintln!("__supervise: {e}");
            i32::from(exit)
        }
    }
}

// ---------------------------------------------------------------------------
// MCP request preparation: validation + RunRequest construction.

/// Validated-at-the-border MCP `run_tests` inputs (types checked
/// by the front end; ranges/cardinality/trust/allowlist here).
#[derive(Debug, Clone, Default)]
pub struct McpRunParams {
    pub suite: Option<String>,
    pub runner: Option<String>,
    pub affected: bool,
    pub verify: bool,
    pub base: Option<String>,
    pub args: Vec<String>,
    pub timeout_s: Option<u64>,
    pub max_bytes: Option<usize>,
}

/// Resolve a `--base`-style run reference (must already exist).
pub fn validate_base_ref(
    root: &Path,
    state_dir: Option<PathBuf>,
    reference: &str,
) -> Result<(), ServiceError> {
    let dir = read::resolve_dir(root, state_dir)?;
    if !dir.join("state.db").is_file() {
        return Err(ServiceError::usage(
            "run_not_found",
            format!("base run {reference:?} not found: no runs recorded yet"),
            "run a suite first, then pass its run id as base",
        ));
    }
    let store = Store::open_reader(&dir)?;
    store.resolve_run_ref(reference)?;
    Ok(())
}

fn suite_argv0_rejected(argv: &[String]) -> bool {
    let Some(argv0) = argv.first() else {
        return true;
    };
    let prog = argv0.rsplit('/').next().unwrap_or(argv0.as_str());
    if matches!(
        prog,
        "sh" | "bash"
            | "dash"
            | "zsh"
            | "fish"
            | "npx"
            | "uv"
            | "npm"
            | "pnpm"
            | "yarn"
            | "deno"
            | "bunx"
    ) {
        return true;
    }
    // Wrapper package-runner forms: `go run …`, `uv run …`,
    // `npm exec …` are never registered runners (ADR-012).
    let second = argv.get(1).map(String::as_str).unwrap_or("");
    (prog == "go" && second == "run")
        || (prog == "uv" && second == "run")
        || (prog == "npm" && second == "exec")
}

/// Build the [`RunRequest`] for an MCP `run_tests` call, applying
/// every CONTRACTS §3 gate before anything spawns: exactly one of
/// suite/runner, verify exclusions, runner enum, trust (T1b),
/// allowlist + inside-root positionals (T1), and `--base`
/// resolution. Detached spawning is the caller's next step.
pub fn prepare_mcp_run(
    root: &Path,
    state_dir: Option<PathBuf>,
    cfg: &Config,
    params: &McpRunParams,
) -> Result<RunRequest, ServiceError> {
    if params.suite.is_some() && params.runner.is_some() {
        return Err(ServiceError::usage(
            "usage",
            "run_tests accepts exactly one of suite or runner, not both",
            "pass only suite, only runner, or neither for auto-detect",
        ));
    }
    if params.verify && (params.affected || !params.args.is_empty()) {
        return Err(ServiceError::usage(
            "usage",
            "verify cannot be combined with affected or args",
            "drop affected/args, or run without verify",
        ));
    }
    if params.args.len() > 64 {
        return Err(ServiceError::usage(
            "usage",
            format!("args has {} entries; the cap is 64", params.args.len()),
            "pass at most 64 runner args",
        ));
    }
    if let Some(t) = params.timeout_s
        && !(1..=86400).contains(&t)
    {
        return Err(ServiceError::usage(
            "usage",
            format!("timeout_s {t} is outside 1..=86400"),
            "pass timeout_s within 1..=86400 seconds",
        ));
    }
    if let Some(m) = params.max_bytes
        && !(1024..=65536).contains(&m)
    {
        return Err(ServiceError::usage(
            "usage",
            format!("max_bytes {m} is outside 1024..=65536"),
            "pass max_bytes within 1024..=65536",
        ));
    }
    if let Some(base) = &params.base {
        validate_base_ref(root, state_dir.clone(), base)?;
    }
    if let Some(runner) = &params.runner
        && !MCP_RUNNERS.contains(&runner.as_str())
    {
        return Err(ServiceError::usage(
            "usage",
            format!("runner {runner:?} is not in the MCP runner enum (generic is CLI-only)"),
            "pass one of the contracted MCP runner names",
        ));
    }

    let extra_warnings: Vec<String> = Vec::new();
    let (adapter, detection, user_args, scope, scope_key) = if let Some(suite) = &params.suite {
        let Some(argv) = cfg.suites.get(suite) else {
            return Err(ServiceError::usage(
                "suite_not_found",
                format!("suite {suite:?} is not defined in fasttest.toml"),
                "define [suites.<name>] argv in fasttest.toml, or pass runner",
            ));
        };
        // T1b: repo suites need `fasttest trust` (recorded sha256);
        // user-global suites are trusted by definition.
        if cfg.repo_suites.iter().any(|n| n == suite) && !read::is_trusted(root, state_dir.clone())
        {
            return Err(coded(
                "config_untrusted",
                2,
                format!("suite {suite:?} comes from the repo fasttest.toml, which is not trusted"),
                "a human must run `fasttest trust` for this repository first",
            ));
        }
        if suite_argv0_rejected(argv) {
            return Err(not_allowed(format!(
                "suite {suite:?} argv[0] is a shell or package runner, never allowed over MCP"
            )));
        }
        let argv_os: Vec<OsString> = argv.iter().map(OsString::from).collect();
        let snapshot = ManifestSnapshot {
            root: root.to_path_buf(),
        };
        let Some(detection) = detect_any(&argv_os, &snapshot) else {
            return Err(not_allowed(format!(
                "suite {suite:?} does not invoke a registered runner"
            )));
        };
        if detection.framework == Framework::Generic {
            return Err(not_allowed(format!(
                "suite {suite:?} argv[0] is not a registered runner"
            )));
        }
        let Some(adapter) = by_framework(detection.framework) else {
            return Err(not_allowed(format!(
                "suite {suite:?} uses an unregistered runner"
            )));
        };
        // MCP args ride after the suite argv and face the same
        // allowlist as runner args.
        validate_mcp_args(
            runner_name(detection.framework),
            Some(adapter),
            &params.args,
            root,
        )?;
        let mut merged: Vec<OsString> = argv_os
            .iter()
            .skip(detection.args_from.min(argv_os.len()))
            .cloned()
            .collect();
        merged.extend(params.args.iter().map(OsString::from));
        (
            adapter,
            detection,
            merged,
            Scope::full_plain(),
            Some(format!("suite:{suite}")),
        )
    } else {
        let framework = match &params.runner {
            Some(name) => match framework_of_runner(name) {
                Some(fw) => fw,
                None => {
                    // Tier-2 enum name (P4 adapter): hook flags are
                    // still `command_not_allowed` (T1 matrix), the
                    // rest is an honest not-yet-available usage error.
                    validate_mcp_args(name, None, &params.args, root)?;
                    return Err(ServiceError::usage(
                        "runner_not_detected",
                        format!("runner {name:?} is not available in this build yet"),
                        "Tier-2 runners land in P4; pass a Tier-1 runner",
                    ));
                }
            },
            None => {
                let args_os: Vec<OsString> = params.args.iter().map(OsString::from).collect();
                match super::infer_framework_from_args(&args_os) {
                    Some(fw) => fw,
                    None => detect_framework_from_root(root, cfg)?,
                }
            }
        };
        let Some(adapter) = by_framework(framework) else {
            return Err(ServiceError::usage(
                "runner_not_detected",
                format!("runner {framework:?} is not registered"),
                "pass a Tier-1 runner",
            ));
        };
        let args_os: Vec<OsString> = params.args.iter().map(OsString::from).collect();
        let (detection, effective) = build_detection(framework, &args_os);
        let stripped_count = args_os.len().saturating_sub(effective.len());
        if stripped_count > 0 {
            let stripped = &args_os[..stripped_count];
            let has_path_or_exec = framework == Framework::Pytest
                || stripped.iter().any(|tok| {
                    let s = tok.to_string_lossy();
                    s.contains('/') || s.contains('\\') || s == "uv" || s.starts_with("python")
                });
            if has_path_or_exec {
                return Err(ServiceError::usage(
                    "command_not_allowed",
                    format!(
                        "runner prefix {:?} is not allowed in MCP args",
                        stripped[0].to_string_lossy()
                    ),
                    "pass runner flags only; the runner binary is selected by the `runner` field",
                ));
            }
        }
        let effective_strings: Vec<String> = effective
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        validate_mcp_args(
            runner_name(framework),
            Some(adapter),
            &effective_strings,
            root,
        )?;
        let scope = if params.affected {
            // ADR-009 selection runs inside service::run (shared
            // with CLI plan/run and MCP plan_tests); placeholder.
            Scope::Affected {
                reasons: Vec::new(),
                tier: None,
                selected: Vec::new(),
            }
        } else if user_filtered(framework, &effective) {
            Scope::Filtered
        } else {
            Scope::full_plain()
        };
        (adapter, detection, effective, scope, None)
    };

    let mut req = RunRequest::new(adapter, detection, root.to_path_buf());
    req.state_dir = state_dir;
    req.user_args = user_args;
    req.timeout = params
        .timeout_s
        .map(Duration::from_secs)
        .unwrap_or(cfg.timeout);
    req.max_raw_bytes = cfg.max_raw_bytes;
    req.verify = params.verify;
    req.kind = if params.verify { "verify" } else { "run" }.to_owned();
    req.scope = scope;
    req.scope_key = scope_key;
    req.flaky_pass = cfg.flaky_pass;
    req.grace = cfg.grace;
    req.sweep_orphans = cfg.sweep_orphans;
    req.base_ref = params.base.clone();
    req.affected = params.affected;
    req.select_cfg = crate::select::SelectCfg {
        always_full_globs: cfg.always_full_globs.clone(),
        max_changed_ratio: cfg.max_changed_ratio,
    };
    req.extra_env = cfg.redact_env_allowlist.clone();
    // Same write-time redaction inputs as the CLI path (ADR-027):
    // without this an MCP-produced run would not apply the
    // configured `redact_extra_patterns` to its stored text.
    req.redact_patterns = cfg.redact_extra_patterns.clone();
    req.extra_warnings = extra_warnings;
    req.predetermined_run_id = Some(new_run_id());
    Ok(req)
}

// ---------------------------------------------------------------------------
// Run-limit + status reads.

/// Whether `pid` currently exists (Linux `/proc` probe; other
/// platforms assume alive — the wait then simply times out).
pub fn pid_alive(pid: i64) -> bool {
    if pid <= 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let Some(close) = stat.rfind(')') else {
            return false;
        };
        let mut it = stat[close + 2..].split_whitespace();
        matches!(it.next(), Some("R" | "S" | "D" | "T" | "I"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        true
    }
}

/// Active (running, supervisor-alive) runs in this workspace.
pub fn active_runs(root: &Path, state_dir: Option<PathBuf>) -> Vec<(RunId, i64)> {
    let Ok(dir) = read::resolve_dir(root, state_dir) else {
        return Vec::new();
    };
    read::load_metas(&dir)
        .iter()
        .filter(|m| matches!(m.status, MetaStatus::Running))
        .filter(|m| m.supervisor_pid.is_none_or(pid_alive))
        .map(|m| (m.run_id.clone(), m.supervisor_pid.unwrap_or(0)))
        .collect()
}

/// Whether a run this server spawned is still genuinely active,
/// judged from the store meta + supervisor liveness alone (never
/// from whether anyone polled its status). A run whose meta is
/// terminal (`Done`/`Abandoned`), or whose running meta's
/// supervisor is dead, is finished — even if nobody ever called
/// `get_run_status` for it (VAL-MCP-013). A missing meta with a
/// live supervisor is the just-spawned race and still counts as
/// active; a missing meta with a dead supervisor does not.
pub fn run_still_active(
    root: &Path,
    state_dir: Option<PathBuf>,
    run_id: &str,
    supervisor_pid: u32,
) -> bool {
    let Ok(dir) = read::resolve_dir(root, state_dir) else {
        // No store to consult: fall back to supervisor liveness.
        return supervisor_pid == 0 || pid_alive(i64::from(supervisor_pid));
    };
    let metas = read::load_metas(&dir);
    match metas.iter().find(|m| m.run_id.as_str() == run_id) {
        Some(meta) => match &meta.status {
            MetaStatus::Running => meta.supervisor_pid.is_none_or(pid_alive),
            // A done-but-finalizing run (groups not yet recorded)
            // is still active for run-limit purposes.
            MetaStatus::Done { .. } => done_still_finalizing(meta),
            MetaStatus::Abandoned => false,
        },
        None => supervisor_pid == 0 || pid_alive(i64::from(supervisor_pid)),
    }
}

/// Signal a supervisor process (SIGTERM wakes its signal self-pipe
/// and starts the SIGINT→SIGTERM→SIGKILL group escalation).
pub fn signal_supervisor(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    wait_until_catches_sigterm(pid, Duration::from_secs(10));
    std::process::Command::new("kill")
        .args(["-TERM", &pid.to_string()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// A just-spawned supervisor dies by SIGTERM's default action until
/// it arms its handler. Wait (bounded) until `/proc/<pid>/status`
/// lists SIGTERM in `SigCgt`, or the process is gone (ADR-032).
fn wait_until_catches_sigterm(pid: u32, bound: Duration) {
    const SIGTERM_BIT: u64 = 1 << (15 - 1);
    let path = format!("/proc/{pid}/status");
    let deadline = Instant::now() + bound;
    while Instant::now() < deadline {
        let Ok(status) = std::fs::read_to_string(&path) else {
            return;
        };
        let caught = status
            .lines()
            .find_map(|l| l.strip_prefix("SigCgt:"))
            .and_then(|v| u64::from_str_radix(v.trim(), 16).ok());
        match caught {
            Some(mask) if mask & SIGTERM_BIT == 0 => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => return,
        }
    }
}

/// Snapshot of a still-running run (CONTRACTS §2 running shape).
#[derive(Debug, Clone)]
pub struct RunningSnapshot {
    pub run_id: RunId,
    pub kind: String,
    pub scope: Scope,
    pub stdout_bytes: u64,
    pub stderr_bytes: u64,
    pub elapsed_ms: u64,
}

/// Terminal/running view of one run for `get_run_status`.
#[derive(Debug, Clone)]
pub enum RunStatusView {
    Running(RunningSnapshot),
    Done {
        envelope: String,
        kind: String,
        outcome: Box<RunOutcome>,
    },
    Abandoned {
        run_id: RunId,
        kind: String,
        scope: Scope,
        stdout_bytes: u64,
        stderr_bytes: u64,
        elapsed_ms: u64,
    },
}

fn file_len(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Rebuild a [`RunOutcome`] from stored meta so the terminal
/// envelope renders through the exact code path a foreground CLI
/// run uses (`render_json`), keeping structuredContent identical.
fn outcome_from_meta(
    dir: &Path,
    meta: &RunMeta,
    metas: &[RunMeta],
    derive_input: &fasttest_core::DeriveInput,
) -> RunOutcome {
    let totals = meta.totals.unwrap_or_default();
    let clamp = |v: i64| u32::try_from(v).unwrap_or(u32::MAX);
    let mut sorted_groups: Vec<&fasttest_store::MetaGroup> = meta.groups.iter().collect();
    sorted_groups.sort_by_key(|g| g.rank);
    let mut groups: Vec<AmbGroup> = Vec::new();
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    for (idx, mg) in sorted_groups.iter().enumerate() {
        let rep = mg.group.representative.clone();
        for _ in 0..mg.group.count {
            diagnostics.push(rep.clone());
        }
        let occurrences: Vec<Diagnostic> = meta
            .occurrences
            .iter()
            .filter(|o| o.fp_strict == mg.group.fp_strict.as_str())
            .map(|o| {
                let mut d = rep.clone();
                d.test = o.test.clone();
                d.raw_span = o.raw_span;
                d.frames = o.frames.clone();
                d
            })
            .collect();
        groups.push(AmbGroup {
            is_new: !read::seen_before(metas, meta, mg.group.fp_stable.as_str()),
            is_flaky: false,
            is_regression: false,
            first_seen: idx,
            group: mg.group.clone(),
            occurrences,
        });
    }
    // ADR-011 annotations via the store when readable (the
    // foreground path annotates in execute_core; detached
    // reconstruction must render the same group flags so CLI and
    // MCP envelopes stay byte-identical).
    if let Ok(store) = fasttest_store::Store::open_reader(dir) {
        let _ = super::history::annotate_groups(
            &store,
            Path::new(&meta.cwd),
            &meta.run_id,
            &mut groups,
        );
    }
    // diagnostics_total comes from the stored totals (the exact
    // pre-grouping count the foreground run rendered).
    let want = usize::try_from(totals.diagnostics_total).unwrap_or(0);
    if diagnostics.len() > want {
        diagnostics.truncate(want);
    } else if diagnostics.len() < want
        && let Some(first) = diagnostics.first().cloned()
    {
        while diagnostics.len() < want {
            diagnostics.push(first.clone());
        }
    }
    let run_dir = dir.join("runs").join(meta.run_id.as_str());
    let duration_ms =
        u64::try_from(meta.ended_at.unwrap_or(meta.started_at) - meta.started_at).unwrap_or(0);
    RunOutcome {
        run_id: meta.run_id.clone(),
        status: RunStatus::derive(derive_input.clone()),
        result: ParseResult {
            diagnostics,
            outcomes: meta
                .tests
                .iter()
                .map(|r| TestOutcomeRecord {
                    test: r.test.clone(),
                    outcome: r.outcome,
                    duration_ms: r.duration_ms.and_then(|d| u64::try_from(d).ok()),
                })
                .collect(),
            totals: TestTotals {
                passed: clamp(totals.passed),
                failed: clamp(totals.failed),
                errored: clamp(totals.errored),
                skipped: clamp(totals.skipped),
                flaky: clamp(totals.flaky),
                xfailed: clamp(totals.xfailed),
                xpassed: clamp(totals.xpassed),
                timeout: clamp(totals.timeout),
                not_run: clamp(totals.not_run),
            },
            candidate_verdict: derive_input.candidate_verdict,
            exit_agreement: derive_input.exit_agreement,
            min_evidence: derive_input.min_evidence,
            doctests_complete: derive_input.doctests_complete,
            incomplete: false,
            warnings: Vec::new(),
            lint_warnings: 0,
        },
        groups,
        framework: meta.framework,
        invocation: meta.invocation,
        argv: meta.argv.clone(),
        duration_ms,
        stdout_bytes: file_len(&run_dir.join("stdout")),
        stderr_bytes: file_len(&run_dir.join("stderr")),
        // The producing writer recorded its recovery on the meta, so
        // a terminal envelope reconstructed in another process (MCP
        // after a restart) carries the identical `store_recovered`
        // warning instead of dropping it (VAL-STORE-003).
        warnings: {
            let mut w = Vec::new();
            if !meta.recovered_runs.is_empty() {
                w.push("store_recovered".to_owned());
            }
            if meta.raw_limit.as_ref().is_some_and(|l| l.truncated) {
                w.push("output_truncated".to_owned());
            }
            w
        },
        recovered_runs: meta
            .recovered_runs
            .iter()
            .map(|id| fasttest_core::RunId::new(id.clone()))
            .collect(),
        scope: meta.scope.clone(),
        tree_hash: meta.tree_hash.clone(),
        strategy_phases: Vec::new(),
        raw_limit: meta.raw_limit.clone(),
        run_dir: Some(run_dir.clone()),
    }
}

/// Running envelope (CONTRACTS §2 MCP running shape).
pub fn running_envelope(command: &str, snap: &RunningSnapshot) -> String {
    serde_json::json!({
        "schema_version": fasttest_core::SCHEMA_VERSION,
        "command": command,
        "run_id": snap.run_id.as_str(),
        "status": {
            "phase": "running",
            "scope": snap.scope,
            "verified": false,
            "exit_code": 0,
        },
        "data": {
            "run_id": snap.run_id.as_str(),
            "done": serde_json::Value::Null,
            "failed": serde_json::Value::Null,
            "stdout_bytes": snap.stdout_bytes,
            "stderr_bytes": snap.stderr_bytes,
            "elapsed_ms": snap.elapsed_ms,
            "approximate": true,
        },
        "warnings": [],
        "next": [],
    })
    .to_string()
}

/// Abandoned envelope (no verdict was ever derived).
pub fn abandoned_envelope(command: &str, view: &RunStatusView) -> String {
    let RunStatusView::Abandoned {
        run_id,
        scope,
        stdout_bytes,
        stderr_bytes,
        elapsed_ms,
        ..
    } = view
    else {
        return String::new();
    };
    serde_json::json!({
        "schema_version": fasttest_core::SCHEMA_VERSION,
        "command": command,
        "run_id": run_id.as_str(),
        "status": {
            "phase": "abandoned",
            "scope": scope,
            "verified": false,
            "exit_code": 3,
        },
        "data": {
            "run_id": run_id.as_str(),
            "done": serde_json::Value::Null,
            "failed": serde_json::Value::Null,
            "stdout_bytes": stdout_bytes,
            "stderr_bytes": stderr_bytes,
            "elapsed_ms": elapsed_ms,
            "approximate": true,
        },
        "warnings": [],
        "next": [],
    })
    .to_string()
}

/// True when a `done` meta is still being finalized by its
/// (live) supervisor. `complete_run` flips the DB/meta status to
/// `done` and stamps totals BEFORE groups/occurrences are
/// recorded — history annotation needs the done run's
/// observations — so between those writes a reader can observe
/// `done` with the failure totals already present but
/// `groups=[]`. Rendering that as terminal was the M4 scrutiny
/// parity flake (MCP `groups=[]`/`diagnostics_total=0` vs CLI
/// `groups=[1]`/`diagnostics_total=1`, totals identical): the
/// 150 ms status poll landing in the finalize window, widened
/// under parallel load. While the supervisor lives and the
/// recorded groups/occurrences do not yet account for every
/// diagnostic the totals promise, the run is still finalizing
/// and snapshots must read as running. A dead supervisor (crash
/// mid-finalize) renders the stored done record as-is rather
/// than spinning forever, and a passing run (`want == 0`) has
/// nothing to finalize.
fn done_still_finalizing(meta: &RunMeta) -> bool {
    let Some(totals) = meta.totals else {
        return false;
    };
    let want = usize::try_from(totals.diagnostics_total).unwrap_or(0);
    if want == 0 {
        return false;
    }
    let grouped: usize = meta
        .groups
        .iter()
        .map(|g| usize::try_from(g.group.count).unwrap_or(usize::MAX))
        .sum();
    if grouped == want && meta.occurrences.len() == want {
        return false;
    }
    meta.supervisor_pid.is_some_and(pid_alive)
}

/// True once `db` has a complete SQLite header in WAL mode (file
/// format read/write versions, header bytes 18 and 19, are 2).
fn wal_initialized(db: &Path) -> bool {
    use std::io::Read;
    let mut hdr = [0u8; 100];
    std::fs::File::open(db)
        .and_then(|mut f| f.read_exact(&mut hdr))
        .is_ok()
        && hdr.starts_with(b"SQLite format 3\0")
        && hdr[18] == 2
        && hdr[19] == 2
}

/// One status snapshot for `reference` (full id or unique prefix
/// or `last`): running (with byte counts; `done`/`failed` stay
/// null — the authoritative parse has not run), the terminal
/// rendered envelope, or abandoned when the supervisor is gone.
pub fn run_status_snapshot(
    root: &Path,
    state_dir: Option<PathBuf>,
    reference: &str,
    cfg: &Config,
    secrets: &[String],
    summary_max: usize,
) -> Result<RunStatusView, ServiceError> {
    let dir = read::resolve_dir(root, state_dir)?;
    // A just-spawned supervisor creates state.db and then switches it
    // to WAL. A read-only connection opened in that window takes a
    // SHARED lock on the rollback-mode file while the writer waits
    // for EXCLUSIVE: both sides sit out busy_timeout and fail with
    // "database is locked". Until the header says WAL, the poll is
    // the retryable "not found yet" and opens no connection.
    if !wal_initialized(&dir.join("state.db")) {
        return Err(ServiceError::usage(
            "run_not_found",
            format!("run not found: {reference}"),
            "no runs recorded for this workspace yet",
        ));
    }
    let store = Store::open_reader(&dir)?;
    let run_id = match store.resolve_run_ref(reference) {
        Ok(id) => id,
        Err(e) => {
            let err = ServiceError::from(e);
            // A just-spawned supervisor may have created the DB
            // file but not committed migration 0001 yet; that
            // transient reads as "no such table" and must surface
            // as the retryable run_not_found, not internal.
            if err.message().contains("no such table") {
                return Err(ServiceError::usage(
                    "run_not_found",
                    format!("run not found: {reference}"),
                    "fasttest status --json lists verified runs; `last` selects the most recent run",
                ));
            }
            return Err(err);
        }
    };
    let meta = store.meta(&run_id)?.ok_or_else(|| {
        ServiceError::usage(
            "run_not_found",
            format!("run not found: {reference}"),
            "fasttest status --json lists verified runs; `last` selects the most recent run",
        )
    })?;
    let run_dir = dir.join("runs").join(run_id.as_str());
    let elapsed_ms = u64::try_from(now_ms() - meta.started_at).unwrap_or(0);
    match &meta.status {
        MetaStatus::Running => {
            let alive = meta.supervisor_pid.is_none_or(pid_alive);
            if alive {
                Ok(RunStatusView::Running(RunningSnapshot {
                    run_id: run_id.clone(),
                    kind: meta.kind.clone(),
                    scope: meta.scope.clone(),
                    stdout_bytes: file_len(&run_dir.join("stdout")),
                    stderr_bytes: file_len(&run_dir.join("stderr")),
                    elapsed_ms,
                }))
            } else {
                Ok(RunStatusView::Abandoned {
                    run_id: run_id.clone(),
                    kind: meta.kind.clone(),
                    scope: meta.scope.clone(),
                    stdout_bytes: file_len(&run_dir.join("stdout")),
                    stderr_bytes: file_len(&run_dir.join("stderr")),
                    elapsed_ms,
                })
            }
        }
        MetaStatus::Abandoned => Ok(RunStatusView::Abandoned {
            run_id: run_id.clone(),
            kind: meta.kind.clone(),
            scope: meta.scope.clone(),
            stdout_bytes: file_len(&run_dir.join("stdout")),
            stderr_bytes: file_len(&run_dir.join("stderr")),
            elapsed_ms,
        }),
        MetaStatus::Done { derive_input, .. } => {
            // Half-finalized window (see `done_still_finalizing`):
            // totals are stamped but groups/occurrences have not
            // landed yet — report running so long-polls keep
            // waiting instead of rendering a group-less terminal
            // envelope.
            if done_still_finalizing(&meta) {
                return Ok(RunStatusView::Running(RunningSnapshot {
                    run_id: run_id.clone(),
                    kind: meta.kind.clone(),
                    scope: meta.scope.clone(),
                    stdout_bytes: file_len(&run_dir.join("stdout")),
                    stderr_bytes: file_len(&run_dir.join("stderr")),
                    elapsed_ms,
                }));
            }
            let metas = read::load_metas(&dir);
            let outcome = outcome_from_meta(&dir, &meta, &metas, derive_input);
            // Self-contained redaction (T3/VAL-SEC-003): a later MCP
            // session carries neither the producing run's secrets nor
            // its configured patterns.
            let patterns_owned = read::patterns_for_run(&dir, &run_id, cfg);
            let patterns: Vec<&str> = patterns_owned.iter().map(String::as_str).collect();
            let secrets = &read::secrets_for_run(&dir, &run_id, secrets);
            let envelope = render_json(
                &outcome,
                root,
                summary_max.max(1024),
                &meta.kind,
                secrets,
                &patterns,
            );
            Ok(RunStatusView::Done {
                envelope,
                kind: meta.kind.clone(),
                outcome: Box::new(outcome),
            })
        }
    }
}

/// Synthetic running snapshot for a just-spawned run whose row the
/// supervisor has not written yet (detach fast-path).
pub fn synthetic_running(run_id: RunId, kind: &str) -> RunningSnapshot {
    RunningSnapshot {
        run_id,
        kind: kind.to_owned(),
        scope: Scope::full_plain(),
        stdout_bytes: 0,
        stderr_bytes: 0,
        elapsed_ms: 0,
    }
}

/// Validate a rerun target before spawning: the run must exist
/// and contain failed/errored/timed-out tests (mirrors the
/// `read::rerun` preconditions so MCP rejects synchronously).
pub fn validate_rerun_target(
    root: &Path,
    state_dir: Option<PathBuf>,
    reference: &str,
) -> Result<RunId, ServiceError> {
    let dir = read::resolve_dir(root, state_dir)?;
    if !dir.join("state.db").is_file() {
        return Err(ServiceError::usage(
            "run_not_found",
            format!("run not found: {reference}"),
            "no runs recorded for this workspace yet",
        ));
    }
    let store = Store::open_reader(&dir)?;
    let run_id = store.resolve_run_ref(reference)?;
    let meta = store.meta(&run_id)?.ok_or_else(|| {
        ServiceError::coded(
            "internal",
            6,
            format!("meta.json missing for run {run_id}"),
            "fasttest doctor --json reports store health",
        )
    })?;
    let has_failed = meta.tests.iter().any(|r| {
        matches!(
            r.outcome,
            fasttest_core::Outcome::Failed
                | fasttest_core::Outcome::Errored
                | fasttest_core::Outcome::Timeout
        )
    });
    if !has_failed {
        return Err(ServiceError::usage(
            "usage",
            format!("run {run_id} has no failed tests to rerun"),
            "fasttest failures last --json shows the last run's failures",
        ));
    }
    Ok(run_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter_for(fw: Framework) -> &'static dyn Adapter {
        by_framework(fw).unwrap_or_else(|| panic!("adapter for {fw:?} registered"))
    }

    fn code_of(runner: &str, adapter: Option<&dyn Adapter>, args: &[&str]) -> String {
        let owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        match validate_mcp_args(
            runner,
            adapter,
            &owned,
            &PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        ) {
            Ok(()) => "ok".to_owned(),
            Err(e) => e.code_and_exit().0.to_owned(),
        }
    }

    /// VAL-MCP-010 scrutiny regression: Go's multi-char single-dash
    /// allowed flags were truncated to two chars, so the space
    /// form (`-run TestAdd`) was falsely rejected while `-run=X`
    /// passed. Every Go flag must be accepted in space form.
    #[test]
    fn go_multichar_single_dash_space_forms_accepted() {
        let go = adapter_for(Framework::GoTest);
        for args in [
            &["-run", "TestAdd"][..],
            &["-count", "1"][..],
            &["-timeout", "30s"][..],
            &["-tags", "foo"][..],
            &["-parallel", "2"][..],
            &["-cpu", "2"][..],
            &["-bench", "."][..],
            &["-run", "TestAdd", "-count", "1"][..],
            &["-short"][..],
            &["-short", "."][..],
            &["-v"][..],
        ] {
            assert_eq!(
                code_of("go", Some(go), args),
                "ok",
                "go space form {args:?} must be accepted"
            );
        }
        // Equals forms keep working.
        assert_eq!(code_of("go", Some(go), &["-run=TestAdd"]), "ok");
        assert_eq!(code_of("go", Some(go), &["-short=true"]), "ok");
    }

    /// `-exec`/`-toolexec` stay rejected in both forms, unknown
    /// multi-char single-dash flags stay rejected, and a missing
    /// flag value is a usage error (not silently accepted).
    #[test]
    fn go_exec_and_unknown_single_dash_rejected() {
        let go = adapter_for(Framework::GoTest);
        for args in [
            &["-exec", "/bin/evil"][..],
            &["-exec=/bin/evil"][..],
            &["-toolexec", "/bin/evil"][..],
            &["-toolexec=/bin/evil"][..],
            &["-runx", "TestAdd"][..],
            &["-bogus", "x"][..],
        ] {
            assert_eq!(
                code_of("go", Some(go), args),
                "command_not_allowed",
                "go {args:?} must be rejected"
            );
        }
        assert_eq!(code_of("go", Some(go), &["-run"]), "usage");
    }

    /// The full-token match must not break the pre-existing short
    /// forms for other runners: attached values (`-kexpr`),
    /// boolean bundles (`-vq`), and space values (`-k expr`).
    #[test]
    fn short_attached_bundle_and_space_forms_still_work() {
        let pytest = adapter_for(Framework::Pytest);
        assert_eq!(code_of("pytest", Some(pytest), &["-k", "test_add"]), "ok");
        assert_eq!(code_of("pytest", Some(pytest), &["-ktest_add"]), "ok");
        assert_eq!(code_of("pytest", Some(pytest), &["-vq"]), "ok");
        assert_eq!(
            code_of("pytest", Some(pytest), &["-p", "evil"]),
            "command_not_allowed"
        );
        assert_eq!(
            code_of("pytest", Some(pytest), &["-pevil"]),
            "command_not_allowed"
        );
    }

    /// Regression (M4 scrutiny parity flake): `complete_run`
    /// flips meta/DB to `done` BEFORE groups/occurrences are
    /// recorded (annotation needs the done run). A status reader
    /// in that window used to render a terminal envelope with
    /// `groups=[]`/`diagnostics_total=0` while totals already
    /// showed the failure — the exact flake signature. While the
    /// supervisor is still alive and finalizing, the snapshot
    /// must read as running; once the supervisor is gone the
    /// stored (possibly group-less) done record renders as-is.
    #[test]
    fn done_meta_still_finalizing_reads_as_running() {
        use fasttest_core::{DeriveInput, Evidence, ExitAgreement, Verdict};
        use fasttest_store::{Completion, NewRun, Totals};

        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "fasttest-detached-fin-{}-{stamp}",
            std::process::id()
        ));
        let root = base.join("proj");
        let state = base.join("state");
        std::fs::create_dir_all(&root).unwrap_or_else(|e| panic!("mkdir {}: {e}", root.display()));
        let root = std::fs::canonicalize(&root)
            .unwrap_or_else(|e| panic!("canonicalize {}: {e}", root.display()));
        let prepared = prepare_state_dir(
            &root,
            &StateDirRequest {
                explicit: Some(state),
                xdg_state_home: None,
                home: None,
            },
            None,
        )
        .unwrap_or_else(|e| panic!("prepare state dir: {e}"));
        let store =
            Store::open_writer(&prepared.dir).unwrap_or_else(|e| panic!("open writer store: {e}"));
        let make_done = |supervisor_pid: i64| -> RunId {
            let run_id = new_run_id();
            store
                .begin_run_with_id(
                    &run_id,
                    NewRun {
                        scope_key: "test".to_owned(),
                        parent_run_id: None,
                        kind: "run".to_owned(),
                        scope: Scope::full_plain(),
                        framework: Framework::Pytest,
                        invocation: InvocationKind::Test,
                        argv: vec!["pytest".to_owned()],
                        cwd: root.clone(),
                        env_fp: "test".to_owned(),
                        tool_versions: None,
                        tree_hash: None,
                        git_head: None,
                        supervisor_pid: Some(supervisor_pid),
                        recovered_runs: Vec::new(),
                        started_at: None,
                    },
                )
                .unwrap_or_else(|e| panic!("begin run: {e}"));
            store
                .complete_run(
                    &run_id,
                    Completion {
                        derive_input: DeriveInput {
                            scope_kind: ScopeKind::Full,
                            candidate_verdict: Verdict::Failed,
                            min_evidence: Evidence::Parsed,
                            exit_agreement: ExitAgreement::Agrees,
                            invocation: InvocationKind::Test,
                            tests_run: 2,
                            error_diagnostics: 0,
                            doctests_complete: true,
                            plugin_loaded: false,
                            allow_unverified: false,
                            flaky_pass: false,
                            allow_empty: false,
                            scoped_pass: false,
                        },
                        totals: Some(Totals {
                            failed: 1,
                            diagnostics_total: 1,
                            ..Default::default()
                        }),
                        ended_at: None,
                        raw_bytes: Some(0),
                        raw_limit: None,
                    },
                )
                .unwrap_or_else(|e| panic!("complete run: {e}"));
            // Deliberately no record_groups/record_occurrences:
            // this is exactly the half-finalized meta a reader
            // can observe between complete_run and those writes.
            run_id
        };

        // Supervisor (this test process) still alive: finalizing.
        let live_id = make_done(i64::from(std::process::id()));
        let view = run_status_snapshot(
            &root,
            Some(prepared.dir.clone()),
            live_id.as_str(),
            &Config::default(),
            &[],
            4096,
        )
        .unwrap_or_else(|e| panic!("snapshot live: {e}"));
        assert!(
            matches!(view, RunStatusView::Running(_)),
            "half-finalized done meta with live supervisor must read running, got {view:?}"
        );

        // Supervisor long gone (crashed mid-finalize): the stored
        // done record renders terminally instead of spinning.
        let dead_id = make_done(4_294_967_295);
        let view = run_status_snapshot(
            &root,
            Some(prepared.dir.clone()),
            dead_id.as_str(),
            &Config::default(),
            &[],
            4096,
        )
        .unwrap_or_else(|e| panic!("snapshot dead: {e}"));
        assert!(
            matches!(view, RunStatusView::Done { .. }),
            "done meta with dead supervisor must render done, got {view:?}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}
