//! pytest adapter (Tier 1, ADR-005/021): Exact detections
//! (`pytest`, `python -m pytest`, `uv run pytest`) get argv
//! injection of `-o junit_family=xunit1`, `-rfE`, a run-dir
//! `--junitxml`, and `-o faulthandler_timeout=<wall-15s>`.
//! A second `--junitxml` would suppress the user's file, so the
//! collision rule is load-bearing: user output flags (in argv or
//! in `addopts` config) are never overridden; a user artifact is
//! reused only when it resolves inside the root (T2), otherwise
//! the run drops to the text fallback. Wrapper detections get
//! tier-2 `PYTEST_ADDOPTS` env injection, never argv rewrites.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use fasttest_core::adapters::pytest::nodeid_of;
use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::{ArtifactSpec, CommandSpec};

use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, PlanError, PlanReq, flag,
    flag_value, os, program_name, spec, validate_rerun_segment, wrapper_token_index,
};

/// Config files whose `addopts` the collision rule scans (ADR-005).
pub const ADDOPTS_FILES: [&str; 4] = ["pyproject.toml", "pytest.ini", "tox.ini", "setup.cfg"];

/// Concatenated `addopts`-bearing config text under `root`.
pub fn addopts_text(root: &Path) -> String {
    let mut out = String::new();
    for name in ADDOPTS_FILES {
        if let Ok(text) = std::fs::read_to_string(root.join(name)) {
            out.push_str(&text);
            out.push('\n');
        }
    }
    out
}

/// Lexically normalize an absolute path (`.`/`..` resolution
/// without touching the filesystem).
pub fn normalize_abs(path: &Path) -> PathBuf {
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

/// Resolve `path` (relative paths against `root`) and report the
/// normalized absolute result.
pub fn resolve_inside_root(root: &Path, path: &Path) -> PathBuf {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    normalize_abs(&abs)
}

/// Whether `path` resolves inside `root` (T2 confinement).
/// Also checks symlink targets via `canonicalize` when the path or
/// an existing ancestor exists on disk.
pub fn is_inside_root(root: &Path, path: &Path) -> bool {
    let resolved = resolve_inside_root(root, path);
    let root_norm = normalize_abs(root);
    if !resolved.starts_with(&root_norm) {
        return false;
    }
    let Ok(canon_root) = std::fs::canonicalize(root) else {
        return true;
    };
    let mut probe = resolved.as_path();
    loop {
        if let Ok(canon) = std::fs::canonicalize(probe) {
            return canon.starts_with(&canon_root);
        }
        match probe.parent() {
            Some(parent) if parent != probe => probe = parent,
            _ => return false,
        }
    }
}

/// Whether user args set ini option `key` via `-o key=…`,
/// `--override-ini key=…`, or joined forms.
pub fn has_ini_override(args: &[OsString], key: &str) -> bool {
    let needle = format!("{key}=");
    let mut i = 0usize;
    while i < args.len() {
        let s = args[i].to_string_lossy();
        if (s == "-o" || s == "--override-ini")
            && args
                .get(i + 1)
                .is_some_and(|v| v.to_string_lossy().starts_with(&needle))
        {
            return true;
        }
        if let Some(v) = s.strip_prefix("--override-ini=")
            && v.starts_with(&needle)
        {
            return true;
        }
        if let Some(v) = s.strip_prefix("-o=")
            && v.starts_with(&needle)
        {
            return true;
        }
        if s.len() > 2 && s.starts_with("-o") && s[2..].starts_with(&needle) {
            return true;
        }
        i += 1;
    }
    false
}

/// Append the repo `root` to PYTHONPATH (existing entries keep
/// precedence; appended, never prepended — same anti-shadow rule
/// as the plugin dir, ADR-017). Why: the bare `pytest` console
/// script does not put the cwd on `sys.path` (unlike
/// `python -m pytest`), so `src.`-prefixed imports fail
/// collection under fasttest while `python -m pytest` passes
/// (P9 final-audit note; safe-direction failure before the fix:
/// collection error, never a false green). Appending the root
/// makes `src.pkg` importable (namespace package) without
/// changing the interpreter or argv.
fn append_pythonpath_root(s: &mut CommandSpec, root: &Path) {
    if s.env
        .remove
        .iter()
        .any(|k| k.to_string_lossy() == "PYTHONPATH")
    {
        return;
    }
    let existing = s
        .env
        .set
        .iter()
        .find(|(k, _)| k.to_string_lossy() == "PYTHONPATH")
        .map(|(_, v)| v.to_string_lossy().into_owned())
        .or_else(|| std::env::var("PYTHONPATH").ok())
        .unwrap_or_default();
    let root_s = root.to_string_lossy().into_owned();
    if existing.split(':').any(|p| p == root_s) {
        return;
    }
    let joined = if existing.is_empty() {
        root_s
    } else {
        format!("{existing}:{root_s}")
    };
    if let Some(slot) = s
        .env
        .set
        .iter_mut()
        .find(|(k, _)| k.to_string_lossy() == "PYTHONPATH")
    {
        slot.1 = os(&joined);
    } else {
        s.env.set.push((os("PYTHONPATH"), os(&joined)));
    }
}

/// The pytest adapter.
/// Launcher for a bare `fasttest run` (ADR-030): the project venv,
/// then a `pytest` script that starts, then `python3 -m pytest`.
/// A `pytest` script on PATH can belong to a different interpreter
/// than the one with pytest installed (`No module named '_pytest'`).
/// Probed once per process; falls back to `pytest`.
fn probe_starts(root: &Path, c: &[OsString]) -> bool {
    std::process::Command::new(&c[0])
        .args(&c[1..])
        .arg("--version")
        .current_dir(root)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Launcher for a bare `fasttest run` (ADR-030): the project venv
/// (checked per-root so MCP servers switching repos don't reuse a
/// stale `.venv`), then a cached PATH probe (`pytest`, `python3 -m pytest`,
/// `python -m pytest`).
fn default_launcher(root: &Path) -> Vec<OsString> {
    for rel in [".venv/bin/python", "venv/bin/python"] {
        let venv = root.join(rel);
        if venv.is_file() {
            let cmd = vec![venv.into_os_string(), os("-m"), os("pytest")];
            if probe_starts(root, &cmd) {
                return cmd;
            }
        }
    }
    static GLOBAL_CHOSEN: std::sync::OnceLock<Vec<OsString>> = std::sync::OnceLock::new();
    GLOBAL_CHOSEN
        .get_or_init(|| pick_launcher(root, |c| probe_starts(root, c)))
        .clone()
}

fn pick_launcher(root: &Path, starts: impl Fn(&[OsString]) -> bool) -> Vec<OsString> {
    let mut candidates: Vec<Vec<OsString>> = Vec::new();
    for rel in [".venv/bin/python", "venv/bin/python"] {
        let venv = root.join(rel);
        if venv.is_file() {
            candidates.push(vec![venv.into_os_string(), os("-m"), os("pytest")]);
        }
    }
    candidates.push(vec![os("pytest")]);
    candidates.push(vec![os("python3"), os("-m"), os("pytest")]);
    candidates.push(vec![os("python"), os("-m"), os("pytest")]);
    candidates
        .into_iter()
        .find(|c| starts(c))
        .unwrap_or_else(|| vec![os("pytest")])
}

#[derive(Debug, Default)]
pub struct PytestAdapter;

/// Length of a `python[3] [-I|-E|-s|…] -m pytest` launcher prefix
/// in `argv`, if present. Isolation flags are consumed so the
/// exact prefix (and the P5 env guards, VAL-PLUGIN-004) see them.
pub fn python_pytest_prefix_len(argv: &[OsString]) -> Option<usize> {
    let prog = program_name(argv.first()?);
    if prog != "python" && prog != "python3" {
        return None;
    }
    let is_flag = |t: &str| -> bool {
        matches!(t, "-I" | "-E" | "-s" | "-S" | "-B" | "-u" | "-x")
            || (t.starts_with('-')
                && !t.starts_with("--")
                && t.len() > 1
                && t[1..].chars().all(|c| "IEsSBu".contains(c)))
    };
    let mut i = 1;
    while i < argv.len() {
        let tok = argv[i].to_string_lossy();
        if is_flag(&tok) {
            i += 1;
            continue;
        }
        break;
    }
    if argv.get(i).is_some_and(|a| a.to_string_lossy() == "-m")
        && argv
            .get(i + 1)
            .is_some_and(|a| a.to_string_lossy() == "pytest")
    {
        Some(i + 2)
    } else {
        None
    }
}

impl PytestAdapter {
    fn exact(prefix: Vec<OsString>, args_from: usize) -> Detection {
        Detection {
            kind: DetectionKind::Exact,
            framework: Framework::Pytest,
            invocation: InvocationKind::Test,
            subcommand: String::new(),
            args_from,
            prefix,
        }
    }
}

impl Adapter for PytestAdapter {
    fn framework(&self) -> Framework {
        Framework::Pytest
    }

    fn injection_tier(&self, d: &Detection) -> u8 {
        // Wrappers: PYTEST_ADDOPTS env injection (tier 2, ADR-005).
        if d.kind == DetectionKind::Wrapper {
            2
        } else {
            1
        }
    }

    fn detect(&self, argv: &[OsString], _m: &ManifestSnapshot) -> Option<Detection> {
        if argv.is_empty() {
            return None;
        }
        let prog = program_name(&argv[0]);
        let a = |i: usize| argv.get(i).map(|v| v.to_string_lossy().into_owned());
        if prog == "pytest" || prog == "py.test" {
            return Some(Self::exact(vec![argv[0].clone()], 1));
        }
        if let Some(n) = python_pytest_prefix_len(argv) {
            return Some(Self::exact(argv[..n].to_vec(), n));
        }
        if prog == "uv" && a(1).as_deref() == Some("run") && a(2).as_deref() == Some("pytest") {
            return Some(Self::exact(argv[..3].to_vec(), 3));
        }
        if wrapper_token_index(argv, "pytest").is_some() {
            return Some(Detection {
                kind: DetectionKind::Wrapper,
                framework: Framework::Pytest,
                invocation: InvocationKind::Test,
                subcommand: String::new(),
                args_from: argv.len(),
                prefix: argv.to_vec(),
            });
        }
        None
    }

    fn plan(&self, d: &Detection, req: &PlanReq, run_dir: &Path) -> Result<CommandSpec, PlanError> {
        if d.kind == DetectionKind::Wrapper {
            return self.plan_wrapper(d, req, run_dir);
        }
        let root = &req.root;
        let addopts = addopts_text(root);
        let junit_run = run_dir.join("junit.xml");
        let xml_flag = format!("--junitxml={}", junit_run.to_string_lossy());
        let prefix = if d.prefix.is_empty() {
            default_launcher(root)
        } else {
            d.prefix.clone()
        };
        let mut argv: Vec<OsString> = prefix;
        let mut artifacts: Vec<ArtifactSpec> = Vec::new();

        // Collision (ADR-005/T2): never override a user --junitxml
        // (argv or addopts). Reuse the user artifact only inside
        // the root; outside-root artifacts are not read (tier 3).
        let user_xml = flag_value(&req.user_args, "--junitxml", "");
        let config_xml = addopts.contains("--junitxml");
        if user_xml.is_none() && !config_xml {
            argv.push(os(&xml_flag));
            artifacts.push(ArtifactSpec {
                source: junit_run.clone(),
                name: "junit.xml".to_owned(),
            });
        } else if let Some(xml) = &user_xml {
            let resolved = resolve_inside_root(root, Path::new(xml));
            if is_inside_root(root, Path::new(xml)) {
                artifacts.push(ArtifactSpec {
                    source: resolved,
                    name: "junit.xml".to_owned(),
                });
            }
        }
        if !has_ini_override(&req.user_args, "junit_family") && !addopts.contains("junit_family") {
            argv.push(os("-o"));
            argv.push(os("junit_family=xunit1"));
        }
        // `-rfExX` (ADR-021 `-rfE` ids plus XFAIL/XPASS lines):
        // the x/xpass summary lines let the parser remap JUnit
        // `<skipped>` xfail cases onto XFailed outcomes, keeping
        // JUnit-fallback counts identical to the plugin path
        // (VAL-PLUGIN-001). A user/config `-rfE`/`-rA` stands.
        let summary_flag_present = |toks: &[OsString]| {
            toks.iter().any(|a| {
                let s = a.to_string_lossy();
                s == "-rfE" || s == "-rfExX"
            })
        };
        if !summary_flag_present(&req.user_args)
            && !addopts.contains("-rfE")
            && !addopts.contains("-rA")
        {
            argv.push(os("-rfExX"));
        }
        // Inner timeout (ADR-004.9): stacks at wall-15s; the wall
        // timeout still ends the run, never faulthandler.
        if !has_ini_override(&req.user_args, "faulthandler_timeout")
            && !addopts.contains("faulthandler_timeout")
        {
            let inner = req
                .timeout
                .saturating_sub(std::time::Duration::from_secs(15));
            if !inner.is_zero() {
                argv.push(os("-o"));
                argv.push(os(&format!("faulthandler_timeout={}", inner.as_secs())));
            }
        }
        argv.extend(req.user_args.iter().cloned());
        let mut s = spec(argv, req);
        append_pythonpath_root(&mut s, root);
        s.artifacts = artifacts;
        Ok(s)
    }

    fn rerun(
        &self,
        base: &CommandSpec,
        ids: &[TestId],
        run_dir: &Path,
    ) -> Result<CommandSpec, PlanError> {
        if ids.is_empty() {
            return Err(PlanError::Message("no ids to rerun".to_owned()));
        }
        let mut nodeids: Vec<String> = Vec::new();
        for id in ids {
            // Stored ids reconstruct the -rfE node id; a bare
            // `path::id` name (file empty) is used as-is.
            let nodeid = if id.file.is_empty() && id.name.contains("::") {
                id.name.clone()
            } else {
                nodeid_of(id)
            };
            if nodeid.contains('\n') || nodeid.contains('\r') {
                return Err(PlanError::RejectedId(nodeid));
            }
            // T11: argv-array only, after `--`; a leading-dash id
            // is rejected outright.
            validate_rerun_segment(&nodeid, false)?;
            nodeids.push(nodeid);
        }
        // Preserve the launcher prefix (`python -m pytest`).
        let mut argv: Vec<OsString> = Vec::new();
        let mut seen_pytest = false;
        for a in &base.argv {
            argv.push(a.clone());
            if program_name(a) == "pytest" {
                seen_pytest = true;
                break;
            }
        }
        if !seen_pytest {
            argv = default_launcher(&base.cwd);
        }
        argv.push(os(&format!(
            "--junitxml={}",
            run_dir.join("junit.xml").to_string_lossy()
        )));
        argv.push(os("-o"));
        argv.push(os("junit_family=xunit1"));
        argv.push(os("-rfExX"));
        argv.push(os("--"));
        for n in &nodeids {
            argv.push(os(n));
        }
        let mut s = base.clone();
        s.argv = argv;
        // Rerun specs drop the planned env (fresh argv replay);
        // re-apply the PYTHONPATH root append (its cwd is the
        // root the base spec ran in).
        s.env = fasttest_exec::EnvDelta::default();
        let cwd = s.cwd.clone();
        append_pythonpath_root(&mut s, &cwd);
        s.artifacts = vec![ArtifactSpec {
            source: run_dir.join("junit.xml"),
            name: "junit.xml".to_owned(),
        }];
        Ok(s)
    }

    fn allowed_flags(&self) -> &'static [FlagRule] {
        static FLAGS: &[FlagRule] = &[
            flag("-k", true),
            flag("-m", true),
            flag("-x", false),
            flag("--maxfail", true),
            flag("-q", false),
            flag("-v", false),
            flag("--tb", true),
            flag("--durations", true),
            flag("--disable-warnings", false),
            flag("--strict-markers", false),
            flag("--setup-show", false),
        ];
        FLAGS
    }

    fn output_flags(&self) -> &'static [&'static str] {
        &["--junitxml", "-o", "--override-ini"]
    }

    fn parser(&self) -> &'static dyn Parser {
        static PARSER: fasttest_core::adapters::pytest::PytestParser =
            fasttest_core::adapters::pytest::PytestParser;
        &PARSER
    }
}

impl PytestAdapter {
    /// Tier 2 (wrappers): argv untouched, injections ride in
    /// `PYTEST_ADDOPTS` (appended to any existing value).
    fn plan_wrapper(
        &self,
        d: &Detection,
        req: &PlanReq,
        run_dir: &Path,
    ) -> Result<CommandSpec, PlanError> {
        let argv: Vec<OsString> = if !d.prefix.is_empty() {
            d.prefix.clone()
        } else {
            req.user_args.clone()
        };
        if argv.is_empty() {
            return Err(PlanError::Message("wrapper argv is empty".to_owned()));
        }
        let existing = std::env::var("PYTEST_ADDOPTS").unwrap_or_default();
        let addopts = addopts_text(&req.root);
        let junit_run = run_dir.join("junit.xml");
        let mut parts: Vec<String> = Vec::new();
        let mut artifacts = Vec::new();
        if !existing.contains("--junitxml") && !addopts.contains("--junitxml") {
            parts.push(format!("--junitxml={}", junit_run.to_string_lossy()));
            artifacts.push(ArtifactSpec {
                source: junit_run,
                name: "junit.xml".to_owned(),
            });
        }
        if !existing.contains("junit_family") && !addopts.contains("junit_family") {
            parts.push("-o junit_family=xunit1".to_owned());
        }
        if !existing.contains("-rfE") && !addopts.contains("-rfE") && !addopts.contains("-rA") {
            parts.push("-rfExX".to_owned());
        }
        let joined = format!("{} {}", existing, parts.join(" "))
            .trim()
            .to_owned();
        let mut s = spec(argv, req);
        s.env.set.push((os("PYTEST_ADDOPTS"), os(&joined)));
        append_pythonpath_root(&mut s, &req.root.clone());
        s.artifacts = artifacts;
        Ok(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::{detection_tier_for_test, test_req};

    #[test]
    fn detect_exact_forms() {
        let m = ManifestSnapshot {
            root: PathBuf::from("/tmp"),
        };
        let argv = |p: &[&str]| p.iter().map(OsString::from).collect::<Vec<_>>();
        let d = PytestAdapter
            .detect(&argv(&["pytest", "tests/"]), &m)
            .unwrap_or_else(|| panic!("pytest"));
        assert_eq!(d.kind, DetectionKind::Exact);
        assert_eq!(d.args_from, 1);
        let d = PytestAdapter
            .detect(&argv(&["python3", "-m", "pytest", "-q"]), &m)
            .unwrap_or_else(|| panic!("python -m pytest"));
        assert_eq!(d.args_from, 3);
        assert_eq!(d.prefix.len(), 3);
        let d = PytestAdapter
            .detect(&argv(&["uv", "run", "pytest"]), &m)
            .unwrap_or_else(|| panic!("uv run pytest"));
        assert_eq!(d.kind, DetectionKind::Exact);
        let d = PytestAdapter
            .detect(&argv(&["bash", "-c", "pytest -q"]), &m)
            .unwrap_or_else(|| panic!("wrapper"));
        assert_eq!(d.kind, DetectionKind::Wrapper);
        assert_eq!(detection_tier_for_test(&PytestAdapter, &d), 2);
        assert!(PytestAdapter.detect(&argv(&["ls"]), &m).is_none());
    }

    #[test]
    fn plan_injects_and_collision_rules() {
        let (r, dir) = test_req(&["tests/test_x.py"]);
        let det = PytestAdapter::exact(vec![os("pytest")], 1);
        let s = PytestAdapter
            .plan(&det, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let joined = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(joined.contains("--junitxml="), "{joined}");
        assert!(joined.contains("junit_family=xunit1"), "{joined}");
        assert!(joined.contains("-rfE"), "{joined}");
        assert_eq!(s.artifacts.len(), 1);
        // User --junitxml inside root: reused, never overridden.
        let (r, _) = test_req(&["--junitxml=reports/mine.xml", "tests/"]);
        let s = PytestAdapter
            .plan(&det, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let joined = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            !joined.contains("junit.xml"),
            "fasttest must not inject its own: {joined}"
        );
        assert_eq!(s.artifacts.len(), 1);
        assert_eq!(s.artifacts[0].source, dir.join("reports/mine.xml"));
        // Outside-root user artifact: not collected (tier 3).
        let (r, _) = test_req(&["--junitxml=../escape.xml"]);
        let s = PytestAdapter
            .plan(&det, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        assert!(
            s.artifacts.is_empty(),
            "outside-root artifact must be dropped"
        );
        // addopts collision: pytest.ini with --junitxml suppresses.
        let root2 = dir.join("addopts-root");
        let _ = std::fs::create_dir_all(&root2);
        let _ = std::fs::write(
            root2.join("pytest.ini"),
            "[pytest]\naddopts = --junitxml=conf.xml\n",
        );
        let (mut r2, _) = test_req(&[]);
        r2.root = root2.clone();
        let s = PytestAdapter
            .plan(&det, &r2, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        assert!(
            s.artifacts.is_empty(),
            "addopts --junitxml must suppress injection"
        );
    }

    #[test]
    fn plan_appends_root_to_pythonpath() {
        // P9 final-audit fix: bare `pytest` does not put the cwd
        // on sys.path, so `src.`-prefixed imports failed
        // collection (while `python -m pytest` passed). The root
        // is APPENDED (never prepended) to PYTHONPATH.
        let (r, dir) = test_req(&["tests/test_x.py"]);
        let det = PytestAdapter::exact(vec![os("pytest")], 1);
        let s = PytestAdapter
            .plan(&det, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let pp = s
            .env
            .set
            .iter()
            .find(|(k, _)| k.to_string_lossy() == "PYTHONPATH")
            .map(|(_, v)| v.to_string_lossy().into_owned())
            .unwrap_or_else(|| panic!("PYTHONPATH must be set by plan"));
        assert_eq!(
            pp.rsplit(':').next(),
            Some(r.root.to_string_lossy().as_ref() as &str),
            "root must be appended last: {pp}"
        );
        // Rerun keeps the append even though it resets the env.
        let base = PytestAdapter
            .plan(&det, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let id = TestId {
            ecosystem: fasttest_core::Ecosystem::Python,
            file: "tests/test_x.py".to_owned(),
            suite: Vec::new(),
            name: "test_y".to_owned(),
            params: String::new(),
        };
        let s = PytestAdapter
            .rerun(&base, &[id], &dir)
            .unwrap_or_else(|e| panic!("rerun: {e}"));
        let pp = s
            .env
            .set
            .iter()
            .find(|(k, _)| k.to_string_lossy() == "PYTHONPATH")
            .map(|(_, v)| v.to_string_lossy().into_owned())
            .unwrap_or_else(|| panic!("rerun PYTHONPATH must be re-applied"));
        assert_eq!(
            pp.rsplit(':').next(),
            Some(r.root.to_string_lossy().as_ref() as &str),
            "{pp}"
        );
    }

    #[test]
    fn wrapper_plan_is_env_only_tier2() {
        let (r, dir) = test_req(&[]);
        let original: Vec<OsString> = ["make", "test"].iter().map(OsString::from).collect();
        let det = Detection {
            kind: DetectionKind::Wrapper,
            framework: Framework::Pytest,
            invocation: InvocationKind::Test,
            subcommand: String::new(),
            args_from: original.len(),
            prefix: original.clone(),
        };
        let s = PytestAdapter
            .plan(&det, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        assert_eq!(s.argv, original, "wrapper argv must be untouched");
        let envv: Vec<String> = s
            .env
            .set
            .iter()
            .map(|(k, v)| format!("{}={}", k.to_string_lossy(), v.to_string_lossy()))
            .collect();
        assert!(
            envv.iter()
                .any(|e| e.contains("PYTEST_ADDOPTS=") && e.contains("junit_family=xunit1")),
            "{envv:?}"
        );
    }

    #[test]
    fn rerun_nodeids_and_hostile_ids() {
        let (r, dir) = test_req(&[]);
        let det = PytestAdapter::exact(vec![os("python3"), os("-m"), os("pytest")], 3);
        let base = PytestAdapter
            .plan(&det, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let id = |file: &str, suite: &[&str], name: &str, params: &str| TestId {
            ecosystem: fasttest_core::Ecosystem::Python,
            file: file.to_owned(),
            suite: suite.iter().map(|s| (*s).to_owned()).collect(),
            name: name.to_owned(),
            params: params.to_owned(),
        };
        let s = PytestAdapter
            .rerun(
                &base,
                &[id("tests/test_x.py", &["TestGroup"], "test_y", "1-2")],
                &dir,
            )
            .unwrap_or_else(|e| panic!("rerun: {e}"));
        let strs: Vec<String> = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(strs[0], "python3");
        let dd = strs
            .iter()
            .position(|a| a == "--")
            .unwrap_or_else(|| panic!("-- present"));
        assert_eq!(strs[dd + 1], "tests/test_x.py::TestGroup::test_y[1-2]");
        // Hostile ids: leading dash rejected; shell metachars stay
        // one argv element after --.
        assert!(
            PytestAdapter
                .rerun(&base, &[id("--config=/tmp/evil", &[], "x", "")], &dir)
                .is_err()
        );
        // A dash-led *name* is harmless inside a nodeid after --.
        assert!(
            PytestAdapter
                .rerun(&base, &[id("tests/test_x.py", &[], "-x", "")], &dir)
                .is_ok()
        );
        let s = PytestAdapter
            .rerun(&base, &[id("tests/test_x.py", &[], "a;rm", "")], &dir)
            .unwrap_or_else(|e| panic!("rerun: {e}"));
        assert!(
            s.argv
                .iter()
                .any(|a| a.to_string_lossy() == "tests/test_x.py::a;rm")
        );
        assert!(PytestAdapter.rerun(&base, &[], &dir).is_err());
    }

    #[test]
    fn launcher_skips_a_broken_pytest_script() {
        let root = Path::new("/nonexistent-root");
        let names = |c: &[OsString]| -> Vec<String> {
            c.iter().map(|a| a.to_string_lossy().into_owned()).collect()
        };
        // `pytest` on PATH starts: use it.
        assert_eq!(names(&pick_launcher(root, |_| true)), ["pytest"]);
        // Broken `pytest` script, working `python3 -m pytest`.
        let got = pick_launcher(root, |c| c.len() == 3);
        assert_eq!(names(&got), ["python3", "-m", "pytest"]);
        // Broken `pytest` and `python3`, working `python -m pytest`.
        let got = pick_launcher(root, |c| c.first().is_some_and(|p| p == "python"));
        assert_eq!(names(&got), ["python", "-m", "pytest"]);
        // Nothing starts: keep `pytest` so the error names it.
        assert_eq!(names(&pick_launcher(root, |_| false)), ["pytest"]);
    }
}
