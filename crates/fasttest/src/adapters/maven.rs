//! Maven adapter (Tier-2, VAL-ADAPT2-001): `mvn --batch-mode
//! test` with surefire JUnit XML discovered fresh by glob
//! (`**/target/surefire-reports/TEST-*.xml` + failsafe). A
//! stale report from an earlier run is rejected by the
//! supervisor's pre-spawn snapshot (T10, VAL-ADAPT2-002).
//! `./mvnw` is preferred when present. Rerun: `-Dtest=`
//! class#method selection over stored ids.

use std::ffi::OsString;
use std::path::Path;

use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::{ArtifactGlob, CommandSpec};

use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, PlanError, PlanReq, flag,
    has_any_flag, os, program_name, pytest::is_inside_root, spec,
};

const PHASES: &[&str] = &[
    "test",
    "verify",
    "install",
    "package",
    "compile",
    "test-compile",
];

fn has_phase_or_goal(args: &[OsString]) -> bool {
    args.iter().any(|a| {
        let s = a.to_string_lossy();
        PHASES.contains(&s.as_ref()) || s.contains(':') && !s.starts_with('-')
    })
}

fn binary(req: &PlanReq) -> OsString {
    let wrapper = req.root.join("mvnw");
    if wrapper.is_file() {
        OsString::from(wrapper.as_os_str())
    } else {
        os("mvn")
    }
}

/// The maven adapter.
#[derive(Debug, Default)]
pub struct MavenAdapter;

impl Adapter for MavenAdapter {
    fn framework(&self) -> Framework {
        Framework::Maven
    }

    fn detect(&self, argv: &[OsString], _m: &ManifestSnapshot) -> Option<Detection> {
        if argv.is_empty() {
            return None;
        }
        let prog = program_name(&argv[0]);
        if prog == "mvn" || prog == "mvnw" || prog == "mvn.cmd" {
            return Some(Detection {
                kind: DetectionKind::Exact,
                framework: Framework::Maven,
                invocation: InvocationKind::Test,
                subcommand: "test".to_owned(),
                args_from: 1,
                prefix: vec![argv[0].clone()],
            });
        }
        None
    }

    fn plan(
        &self,
        d: &Detection,
        req: &PlanReq,
        _run_dir: &Path,
    ) -> Result<CommandSpec, PlanError> {
        if d.kind == DetectionKind::Wrapper {
            return Err(PlanError::Message(
                "wrapper invocations are planned by the caller without injection".to_owned(),
            ));
        }
        let mut argv: Vec<OsString> = vec![binary(req)];
        if !has_any_flag(&req.user_args, &["-B", "--batch-mode"]) {
            argv.push(os("--batch-mode"));
        }
        if !has_phase_or_goal(&req.user_args) {
            argv.push(os("test"));
        }
        argv.extend(req.selector_args.iter().cloned());
        argv.extend(req.user_args.iter().cloned());
        let mut globs = vec![
            ArtifactGlob {
                pattern: "**/target/surefire-reports/TEST-*.xml".to_owned(),
            },
            ArtifactGlob {
                pattern: "**/target/failsafe-reports/TEST-*.xml".to_owned(),
            },
        ];
        // Collision rule: a user reports directory inside the
        // root is discovered too; outside root (or a Maven
        // `${...}` placeholder) falls back to text parsing.
        for arg in &req.user_args {
            let text = arg.to_string_lossy();
            for key in [
                "-Dsurefire.reportsDirectory=",
                "-Dfailsafe.reportsDirectory=",
            ] {
                if let Some(value) = text.strip_prefix(key)
                    && !value.contains("${")
                    && is_inside_root(&req.root, Path::new(value))
                {
                    let dir = if Path::new(value).is_absolute() {
                        Path::new(value)
                            .strip_prefix(&req.root)
                            .unwrap_or(Path::new(value))
                            .to_path_buf()
                    } else {
                        Path::new(value).to_path_buf()
                    };
                    globs.push(ArtifactGlob {
                        pattern: format!("{}/TEST-*.xml", dir.to_string_lossy()),
                    });
                }
            }
        }
        let mut s = spec(argv, req);
        s.artifact_globs = globs;
        Ok(s)
    }

    fn rerun(
        &self,
        base: &CommandSpec,
        ids: &[TestId],
        _run_dir: &Path,
    ) -> Result<CommandSpec, PlanError> {
        if ids.is_empty() {
            return Err(PlanError::Message("no ids to rerun".to_owned()));
        }
        let mut selectors: Vec<String> = Vec::new();
        for id in ids {
            let class = id.suite.first().cloned().unwrap_or_default();
            if class.is_empty()
                || class.starts_with('-')
                || !class
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '$')
            {
                return Err(PlanError::RejectedId(format!(
                    "maven rerun needs a stored classname, got {class:?}"
                )));
            }
            let method = id.name.split(['(', '[']).next().unwrap_or("").trim();
            if method.is_empty()
                || method.starts_with('-')
                || !method
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
            {
                return Err(PlanError::RejectedId(id.name.clone()));
            }
            let sel = format!("{class}#{method}");
            if !selectors.contains(&sel) {
                selectors.push(sel);
            }
        }
        let req_like_root = base.cwd.clone();
        let fake_req = PlanReq {
            root: req_like_root,
            user_args: Vec::new(),
            timeout: base.wall,
            max_raw_bytes: base.max_raw_bytes,
            selector_args: Vec::new(),
        };
        let mut s = base.clone();
        let mut argv: Vec<OsString> = vec![binary(&fake_req), os("--batch-mode"), os("test")];
        argv.push(os(&format!("-Dtest={}", selectors.join(","))));
        s.argv = argv;
        s.artifacts.clear();
        s.artifact_globs = vec![ArtifactGlob {
            pattern: "**/target/surefire-reports/TEST-*.xml".to_owned(),
        }];
        Ok(s)
    }

    fn allowed_flags(&self) -> &'static [FlagRule] {
        static FLAGS: &[FlagRule] = &[
            flag("-pl", true),
            flag("--projects", true),
            flag("-am", false),
            flag("-o", false),
            flag("-T", true),
            flag("--offline", false),
        ];
        FLAGS
    }

    fn output_flags(&self) -> &'static [&'static str] {
        &["-Dsurefire.reportsDirectory", "-Dsurefire.includes"]
    }

    fn parser(&self) -> &'static dyn Parser {
        static PARSER: fasttest_core::adapters::maven::MavenParser =
            fasttest_core::adapters::maven::MavenParser;
        &PARSER
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::ManifestSnapshot;
    use fasttest_core::Ecosystem;

    #[test]
    fn plan_appends_test_phase_and_batch() {
        let m = ManifestSnapshot {
            root: std::path::PathBuf::from("."),
        };
        let d = MavenAdapter
            .detect(&[os("mvn")], &m)
            .unwrap_or_else(|| panic!("detect"));
        let req = crate::adapters::test_req(&[]).0;
        let s = MavenAdapter
            .plan(&d, &req, &req.root)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let strs: Vec<String> = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(strs.iter().any(|a| a == "--batch-mode"), "{strs:?}");
        assert!(strs.iter().any(|a| a == "test"), "{strs:?}");
        assert_eq!(s.artifact_globs.len(), 2);
    }

    #[test]
    fn rerun_rejects_hostile_classname() {
        let base = CommandSpec::new(vec![os("mvn")], std::path::PathBuf::from("."));
        let bad = TestId {
            ecosystem: Ecosystem::Jvm,
            file: String::new(),
            suite: vec!["-Dtest=evil".to_owned()],
            name: "x".to_owned(),
            params: String::new(),
        };
        assert!(MavenAdapter.rerun(&base, &[bad], &base.cwd).is_err());
    }
}
