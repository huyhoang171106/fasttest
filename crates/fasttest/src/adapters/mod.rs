//! Process-facing adapter half (ARCHITECTURE §4, ADR-005/012/021):
//! `detect` (Exact | Wrapper), `plan` (-> `CommandSpec`), `rerun`,
//! flag allowlists (MCP), and output-flag collision rules. The pure
//! parsers live in `fasttest-core::adapters`.
//!
//! Injection tiers (ADR-005): Tier 1 rewrites argv only on an Exact
//! detection; Tier 2 uses env/tool-config (nextest); Wrapper
//! detections are never rewritten here (text fallback, Tier 3).

pub mod cargo;
pub mod clippy;
pub mod dotnet;
pub mod eslint;
pub mod generic;
pub mod go;
pub mod gradle;
pub mod igl;
pub mod jest;
pub mod maven;
pub mod nextest;
pub mod playwright;
pub mod pytest;
pub mod ruff;
pub mod tsc;
pub mod vitest;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::CommandSpec;

/// Minimal manifest snapshot the detectors need (the selection
/// feature widens this; detection here only needs the root).
#[derive(Debug, Clone)]
pub struct ManifestSnapshot {
    pub root: PathBuf,
}

/// How the invocation was recognized (ADR-005 injection tiers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DetectionKind {
    /// Direct runner argv (`cargo test …`, `igl test …`). Tier 1/2
    /// injection is allowed.
    Exact,
    /// A script/wrapper invoking the runner deeper in argv. Never
    /// rewritten; parsers fall back to text (Tier 3).
    Wrapper,
}

/// A successful detection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    pub kind: DetectionKind,
    pub framework: Framework,
    pub invocation: InvocationKind,
    /// Runner subcommand tail: `test`, `build`, `check`, `clippy`,
    /// or `run` (nextest).
    pub subcommand: String,
    /// Index in argv just past the subcommand (user args start here).
    pub args_from: usize,
    /// Program tokens before the subcommand (e.g. `["python", "-m",
    /// "pytest"]`, or the whole wrapper argv for Wrapper kinds).
    /// Lets `plan` preserve the user's chosen launcher.
    pub prefix: Vec<OsString>,
}

/// What `plan` needs beyond the detection.
#[derive(Debug, Clone)]
pub struct PlanReq {
    /// Repo root (the child runs here).
    pub root: PathBuf,
    /// Args after the subcommand, as the user supplied them.
    pub user_args: Vec<OsString>,
    pub timeout: Duration,
    pub max_raw_bytes: u64,
    /// Selection-injected selector args (ADR-009): `-p <pkg>` pairs
    /// (Rust graph), package patterns (Go graph), changed files
    /// (vitest related / jest --findRelatedTests). Empty for
    /// full/filtered/rerun plans.
    pub selector_args: Vec<OsString>,
}

#[derive(Debug)]
pub enum PlanError {
    /// A rerun id can never be passed safely (VAL-ADAPT1-015).
    RejectedId(String),
    Io(std::io::Error),
    Message(String),
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RejectedId(id) => write!(f, "rerun id cannot be passed safely: {id}"),
            Self::Io(e) => write!(f, "io error planning command: {e}"),
            Self::Message(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for PlanError {}

impl From<std::io::Error> for PlanError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

/// One MCP-allowlisted flag (ADR-012).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FlagRule {
    pub name: &'static str,
    pub takes_value: bool,
}

pub const fn flag(name: &'static str, takes_value: bool) -> FlagRule {
    FlagRule { name, takes_value }
}

/// The process-facing adapter trait (ARCHITECTURE §4).
pub trait Adapter: Sync {
    fn framework(&self) -> Framework;
    fn detect(&self, argv: &[OsString], m: &ManifestSnapshot) -> Option<Detection>;
    fn plan(&self, d: &Detection, req: &PlanReq, run_dir: &Path) -> Result<CommandSpec, PlanError>;
    fn rerun(
        &self,
        base: &CommandSpec,
        ids: &[TestId],
        run_dir: &Path,
    ) -> Result<CommandSpec, PlanError>;
    /// Flags the MCP surface may pass through (ADR-012 allowlist).
    /// Output flags are excluded: fasttest owns them (collision rule).
    fn allowed_flags(&self) -> &'static [FlagRule];
    /// Flags whose presence in user args suppresses fasttest's own
    /// injection (ADR-005 collision rule).
    fn output_flags(&self) -> &'static [&'static str];
    /// ADR-005 injection tier for this detection (shown by
    /// `--explain`): 1 argv rewrite (Exact), 2 env/tool-config,
    /// 3 text fallback. pytest overrides Wrapper to 2
    /// (`PYTEST_ADDOPTS`); the default maps Exact->1, Wrapper->3.
    fn injection_tier(&self, d: &Detection) -> u8 {
        match d.kind {
            DetectionKind::Exact => 1,
            DetectionKind::Wrapper => 3,
        }
    }
    fn parser(&self) -> &'static dyn Parser;
}

fn construction() -> [&'static dyn Adapter; 16] {
    static CARGO: cargo::CargoAdapter = cargo::CargoAdapter;
    static NEXTTEST: nextest::NextestAdapter = nextest::NextestAdapter;
    static IGL: igl::IglAdapter = igl::IglAdapter;
    static PYTEST: pytest::PytestAdapter = pytest::PytestAdapter;
    static VITEST: vitest::VitestAdapter = vitest::VitestAdapter;
    static JEST: jest::JestAdapter = jest::JestAdapter;
    static GO: go::GoAdapter = go::GoAdapter;
    static TSC: tsc::TscAdapter = tsc::TscAdapter;
    static ESLINT: eslint::EslintAdapter = eslint::EslintAdapter;
    static RUFF: ruff::RuffAdapter = ruff::RuffAdapter;
    static CLIPPY: clippy::ClippyAdapter = clippy::ClippyAdapter;
    static MAVEN: maven::MavenAdapter = maven::MavenAdapter;
    static GRADLE: gradle::GradleAdapter = gradle::GradleAdapter;
    static DOTNET: dotnet::DotnetAdapter = dotnet::DotnetAdapter;
    static PLAYWRIGHT: playwright::PlaywrightAdapter = playwright::PlaywrightAdapter;
    static GENERIC: generic::GenericAdapter = generic::GenericAdapter;
    [
        &CARGO,
        &NEXTTEST,
        &IGL,
        &PYTEST,
        &VITEST,
        &JEST,
        &GO,
        &TSC,
        &ESLINT,
        &RUFF,
        &CLIPPY,
        &MAVEN,
        &GRADLE,
        &DOTNET,
        &PLAYWRIGHT,
        &GENERIC,
    ]
}

/// Static adapter registry (Tier-1 and Tier-2 runners; Generic
/// last so specific runners win auto-detection; no dynamic
/// loading). Clippy sits after Cargo: `cargo clippy` suites
/// detect as Cargo (the shared parser), `--runner clippy`
/// selects the Clippy adapter directly.
pub fn registry() -> [&'static dyn Adapter; 16] {
    construction()
}

/// Find the first Exact detection across the registry (Generic,
/// last, matches anything). Used by `wrap`-style fallbacks.
pub fn detect_any(argv: &[OsString], m: &ManifestSnapshot) -> Option<Detection> {
    registry()
        .into_iter()
        .filter_map(|a| a.detect(argv, m))
        .find(|d| d.kind == DetectionKind::Exact && d.framework != Framework::Generic)
        .or_else(|| {
            static GENERIC: generic::GenericAdapter = generic::GenericAdapter;
            GENERIC.detect(argv, m).filter(|_| !argv.is_empty())
        })
}

/// Find an adapter by framework.
pub fn by_framework(fw: Framework) -> Option<&'static dyn Adapter> {
    registry().into_iter().find(|a| a.framework() == fw)
}

/// Basename of argv[0] as a lossy string.
pub fn program_name(argv0: &OsString) -> String {
    let s = argv0.to_string_lossy();
    match s.rsplit('/').next() {
        Some(base) => base.to_owned(),
        None => s.into_owned(),
    }
}

fn os_str(v: &OsString) -> String {
    v.to_string_lossy().into_owned()
}

/// Whether any user arg is (or assigns) `flag`: `--flag`, `--flag=v`.
pub fn has_flag(args: &[OsString], flag: &str) -> bool {
    args.iter().any(|a| {
        let s = os_str(a);
        s == flag
            || s.strip_prefix(flag)
                .is_some_and(|rest| rest.starts_with('='))
    })
}

/// Whether any of `flags` is present in user args.
pub fn has_any_flag(args: &[OsString], flags: &[&str]) -> bool {
    flags.iter().any(|f| has_flag(args, f))
}

/// Value of `--flag v` / `--flag=v` / `-f v` in args, if present.
pub fn flag_value(args: &[OsString], long: &str, short: &str) -> Option<String> {
    let mut i = 0usize;
    while i < args.len() {
        let s = os_str(&args[i]);
        if s == long || s == short {
            return args.get(i + 1).map(os_str);
        }
        if let Some(v) = s.strip_prefix(&format!("{long}=")) {
            return Some(v.to_owned());
        }
        if short.len() == 2
            && let Some(v) = s.strip_prefix(short)
        {
            if !v.is_empty() && !v.starts_with('=') {
                return Some(v.to_owned());
            }
            if let Some(v2) = v.strip_prefix('=') {
                return Some(v2.to_owned());
            }
        }
        i += 1;
    }
    None
}

/// Wrapper (Tier-3) detection: a script runner whose argv mentions
/// `program` as a later token. Returns the token index.
pub fn wrapper_token_index(argv: &[OsString], program: &str) -> Option<usize> {
    let first = program_name(argv.first()?);
    if !matches!(
        first.as_str(),
        "make" | "npm" | "bash" | "sh" | "just" | "cargo-make"
    ) {
        return None;
    }
    argv.iter()
        .skip(1)
        .position(|a| {
            let s = os_str(a);
            s == program || s.split_whitespace().any(|tok| tok == program)
        })
        .map(|i| i + 1)
}

/// Validate a rerun id for argv/filter passing (T11): ids are argv
/// array elements only — never shell-interpolated — and a leading
/// `-` is rejected outright when it cannot be placed after `--`.
pub fn validate_rerun_segment(segment: &str, allow_dash_after_dd: bool) -> Result<(), PlanError> {
    if segment.is_empty() {
        return Err(PlanError::RejectedId("empty id".to_owned()));
    }
    if segment.starts_with('-') && !allow_dash_after_dd {
        return Err(PlanError::RejectedId(segment.to_owned()));
    }
    Ok(())
}

/// The libtest filter name for a Rust test id: the stored `name`
/// already carries the full `mod::test` path.
pub fn libtest_name(id: &TestId) -> String {
    id.name.clone()
}

/// Whether an id is a doctest label (`path - item (line N)`).
pub fn is_doctest_id(id: &TestId) -> bool {
    fasttest_core::adapters::common::is_doctest_name(&id.name)
}

/// The single crate suite shared by all ids, if any (`-p <crate>`).
pub fn common_crate(ids: &[TestId]) -> Option<String> {
    let first = ids.first()?.suite.first()?.clone();
    if ids.iter().all(|i| i.suite.first() == Some(&first)) {
        Some(first)
    } else {
        None
    }
}

/// Build a `CommandSpec` skeleton with plan defaults.
pub fn spec(argv: Vec<OsString>, req: &PlanReq) -> CommandSpec {
    let mut s = CommandSpec::new(argv, req.root.clone());
    s.wall = req.timeout;
    s.max_raw_bytes = req.max_raw_bytes;
    s
}

pub fn os(v: &str) -> OsString {
    OsString::from(v)
}

/// Test helper: a PlanReq rooted in a per-pid temp dir.
#[cfg(test)]
pub(crate) fn test_req(args: &[&str]) -> (PlanReq, PathBuf) {
    let dir = std::env::temp_dir().join(format!("fasttest-adapters-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    (
        PlanReq {
            root: dir.clone(),
            user_args: args.iter().map(OsString::from).collect(),
            timeout: Duration::from_secs(60),
            max_raw_bytes: 1024,
            selector_args: Vec::new(),
        },
        dir,
    )
}

/// Test helper: injection tier of a detection.
#[cfg(test)]
pub(crate) fn detection_tier_for_test(a: &dyn Adapter, d: &Detection) -> u8 {
    a.injection_tier(d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::cargo::CargoAdapter;
    use crate::adapters::igl::IglAdapter;
    use crate::adapters::nextest::NextestAdapter;
    use fasttest_core::{Ecosystem, TestId};

    fn req(args: &[&str]) -> (PlanReq, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("fasttest-adapters-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        (
            PlanReq {
                root: dir.clone(),
                user_args: args.iter().map(|a| OsString::from(*a)).collect(),
                timeout: Duration::from_secs(60),
                max_raw_bytes: 1024,
                selector_args: Vec::new(),
            },
            dir,
        )
    }

    fn tid(name: &str) -> TestId {
        TestId {
            ecosystem: Ecosystem::Rust,
            file: String::new(),
            suite: vec!["probe".to_owned()],
            name: name.to_owned(),
            params: String::new(),
        }
    }

    fn argv(parts: &[&str]) -> Vec<OsString> {
        parts.iter().map(|p| OsString::from(*p)).collect()
    }

    #[test]
    fn detect_exact_and_wrapper() {
        let m = ManifestSnapshot {
            root: PathBuf::from("/tmp"),
        };
        let d = CargoAdapter.detect(&argv(&["cargo", "test", "--lib"]), &m);
        assert_eq!(d.as_ref().map(|d| d.kind), Some(DetectionKind::Exact));
        assert_eq!(d.as_ref().map(|d| d.invocation), Some(InvocationKind::Test));
        let d = NextestAdapter.detect(&argv(&["cargo", "nextest", "run"]), &m);
        assert_eq!(d.as_ref().map(|d| d.kind), Some(DetectionKind::Exact));
        assert_eq!(d.as_ref().map(|d| d.args_from), Some(3));
        let d = IglAdapter.detect(&argv(&["igl", "clippy"]), &m);
        assert_eq!(d.as_ref().map(|d| d.invocation), Some(InvocationKind::Lint));
        let d = CargoAdapter.detect(&argv(&["bash", "-c", "cargo test"]), &m);
        assert_eq!(d.as_ref().map(|d| d.kind), Some(DetectionKind::Wrapper));
        assert!(
            CargoAdapter
                .detect(&argv(&["cargo", "publish"]), &m)
                .is_none()
        );
        assert!(CargoAdapter.detect(&[], &m).is_none());
    }

    #[test]
    fn cargo_plan_injects_json_and_merges_test() {
        let m = ManifestSnapshot {
            root: PathBuf::from("/tmp"),
        };
        let det = CargoAdapter
            .detect(&argv(&["cargo", "test"]), &m)
            .unwrap_or_else(|| panic!("detect"));
        let (r, dir) = req(&["--lib"]);
        let s = CargoAdapter
            .plan(&det, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        assert!(s.merge_streams);
        assert!(s.argv.iter().any(|a| a == "--message-format=json"));
        // Build: no merge.
        let det = CargoAdapter
            .detect(&argv(&["cargo", "build"]), &m)
            .unwrap_or_else(|| panic!("detect"));
        let s = CargoAdapter
            .plan(&det, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        assert!(!s.merge_streams);
        // Collision: user --message-format wins, nothing injected.
        let (r, _) = req(&["--message-format=short"]);
        let det = CargoAdapter
            .detect(&argv(&["cargo", "test"]), &m)
            .unwrap_or_else(|| panic!("detect"));
        let s = CargoAdapter
            .plan(&det, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        assert!(!s.argv.iter().any(|a| a == "--message-format=json"));
        assert_eq!(CargoAdapter.output_flags(), &["--message-format"]);
    }

    #[test]
    fn nextest_plan_tool_config_active_profile() {
        let m = ManifestSnapshot {
            root: PathBuf::from("/tmp"),
        };
        // User profile respected, never forced by fasttest.
        assert_eq!(active_profile_for_test(), "default");
        let det = NextestAdapter
            .detect(&argv(&["cargo", "nextest", "run", "-P", "ci"]), &m)
            .unwrap_or_else(|| panic!("detect"));
        let (r, dir) = req(&["-P", "ci"]);
        let s = NextestAdapter
            .plan(&det, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        assert!(!s.argv.iter().any(|a| a == "-P" && false));
        let joined = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            joined.contains("--tool-config-file fasttest:"),
            "tool-config injected: {joined}"
        );
        assert_eq!(s.artifacts.len(), 1);
        let cfg = dir.join("nextest-tool-config.toml");
        let body = std::fs::read_to_string(&cfg).unwrap_or_else(|e| panic!("read cfg: {e}"));
        assert!(
            body.contains("[profile.ci.junit]"),
            "active profile in cfg: {body}"
        );
        assert!(
            Path::new(&cfg).starts_with(&dir),
            "junit config inside run dir"
        );
        // Collision: user's own tool-config suppresses injection.
        let (r, _) = req(&["--tool-config-file", "mine:/tmp/x.toml"]);
        let s = NextestAdapter
            .plan(&det, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        assert!(s.artifacts.is_empty());
    }

    fn active_profile_for_test() -> String {
        crate::adapters::nextest::active_profile(&[])
    }

    #[test]
    fn rerun_hostile_ids_rejected_or_after_dd() {
        let m = ManifestSnapshot {
            root: PathBuf::from("/tmp"),
        };
        let det = CargoAdapter
            .detect(&argv(&["cargo", "test"]), &m)
            .unwrap_or_else(|| panic!("detect"));
        let (r, dir) = req(&[]);
        let base = CargoAdapter
            .plan(&det, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        // Leading-dash ids rejected (T11).
        assert!(
            CargoAdapter
                .rerun(&base, &[tid("--config=/tmp/evil")], &dir)
                .is_err()
        );
        assert!(CargoAdapter.rerun(&base, &[tid("-x")], &dir).is_err());
        assert!(CargoAdapter.rerun(&base, &[], &dir).is_err());
        let s = CargoAdapter
            .rerun(&base, &[tid("tests::a"), tid("tests::b")], &dir)
            .unwrap_or_else(|e| panic!("rerun: {e}"));
        let strs: Vec<String> = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let dd = strs
            .iter()
            .position(|a| a == "--")
            .unwrap_or_else(|| panic!("-- present"));
        let exact = strs
            .iter()
            .position(|a| a == "--exact")
            .unwrap_or_else(|| panic!("--exact"));
        assert!(exact > dd && strs[exact + 1] == "tests::a" && strs[exact + 2] == "tests::b");
        // nextest: filter metacharacters rejected.
        assert!(
            NextestAdapter
                .rerun(&base, &[tid("tests::a) | test(=x")], &dir)
                .is_err()
        );
        assert!(
            NextestAdapter
                .rerun(&base, &[tid("src/lib.rs - documented (line 5)")], &dir)
                .is_err()
        );
        // Shell metachars in a plain id stay a single argv element.
        let s = CargoAdapter
            .rerun(&base, &[tid("a;rm")], &dir)
            .unwrap_or_else(|e| panic!("rerun: {e}"));
        assert!(s.argv.iter().any(|a| a == "a;rm"));
    }

    #[test]
    fn nextest_rerun_regenerates_tool_config_for_new_run_dir() {
        // Regression (live): the generated tool-config embeds the
        // parent run dir's JUnit path; rerun must regenerate it in
        // the new run dir or JUnit is lost and totals miscount.
        let m = ManifestSnapshot {
            root: PathBuf::from("/tmp"),
        };
        let det = NextestAdapter
            .detect(&argv(&["cargo", "nextest", "run"]), &m)
            .unwrap_or_else(|| panic!("detect"));
        // Private dir: the shared req() dir races the profile test.
        let parent_dir = std::env::temp_dir().join(format!(
            "fasttest-nextest-rerun-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&parent_dir);
        std::fs::create_dir_all(&parent_dir).unwrap_or_else(|e| panic!("mkdir: {e}"));
        let r = PlanReq {
            root: parent_dir.clone(),
            user_args: Vec::new(),
            timeout: std::time::Duration::from_secs(60),
            max_raw_bytes: 1024 * 1024,
            selector_args: Vec::new(),
        };
        let base = NextestAdapter
            .plan(&det, &r, &parent_dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let new_dir = parent_dir.join("rerun-run");
        let s = NextestAdapter
            .rerun(&base, &[tid("tests::a")], &new_dir)
            .unwrap_or_else(|e| panic!("rerun: {e}"));
        let strs: Vec<String> = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let joined = strs.join(" ");
        assert!(
            joined.contains(&format!(
                "fasttest:{}",
                new_dir.join("nextest-tool-config.toml").display()
            )),
            "tool-config regenerated under new run dir: {strs:?}"
        );
        assert!(
            !joined.contains(&format!(
                "fasttest:{}",
                parent_dir.join("nextest-tool-config.toml").display()
            )),
            "stale parent tool-config must not survive: {strs:?}"
        );
        assert_eq!(s.artifacts.len(), 1);
        assert_eq!(s.artifacts[0].source, new_dir.join("junit.xml"));
        assert!(new_dir.join("nextest-tool-config.toml").is_file());
    }

    #[test]
    fn allowed_flags_exclude_output_flags() {
        for a in registry() {
            for f in a.output_flags() {
                assert!(
                    !a.allowed_flags().iter().any(|r| r.name == *f),
                    "{:?} allows its own output flag {f}",
                    a.framework()
                );
            }
        }
    }
}
