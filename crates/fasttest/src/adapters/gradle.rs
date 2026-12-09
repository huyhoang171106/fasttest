//! Gradle adapter (Tier-2, VAL-ADAPT2-001): `gradle
//! --console=plain test` with JUnit XML discovered fresh by
//! glob (`**/build/test-results/**/TEST-*.xml`); stale
//! reports are rejected by the supervisor snapshot (T10).
//! `./gradlew` is preferred when present. Rerun: `--tests`
//! class/method filters over stored ids (parameterized
//! display names rerun at class granularity, the finest
//! filter gradle accepts for them).

use std::ffi::OsString;
use std::path::Path;

use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::{ArtifactGlob, CommandSpec};

use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, PlanError, PlanReq, flag,
    has_flag, os, program_name, spec,
};

fn binary_in(root: &Path) -> OsString {
    let wrapper = root.join("gradlew");
    if wrapper.is_file() {
        OsString::from(wrapper.as_os_str())
    } else {
        os("gradle")
    }
}

fn valid_class(class: &str) -> bool {
    !class.is_empty()
        && !class.starts_with('-')
        && class
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '$')
}

fn valid_method(method: &str) -> bool {
    !method.is_empty()
        && !method.starts_with('-')
        && method
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

/// The gradle adapter.
#[derive(Debug, Default)]
pub struct GradleAdapter;

impl Adapter for GradleAdapter {
    fn framework(&self) -> Framework {
        Framework::Gradle
    }

    fn detect(&self, argv: &[OsString], _m: &ManifestSnapshot) -> Option<Detection> {
        if argv.is_empty() {
            return None;
        }
        let prog = program_name(&argv[0]);
        if prog == "gradle" || prog == "gradlew" {
            return Some(Detection {
                kind: DetectionKind::Exact,
                framework: Framework::Gradle,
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
        let mut argv: Vec<OsString> = vec![binary_in(&req.root)];
        if !has_flag(&req.user_args, "--console") {
            argv.push(os("--console=plain"));
        }
        let has_test_task = req.user_args.iter().any(|a| a.to_string_lossy() == "test");
        if !has_test_task {
            argv.push(os("test"));
        }
        argv.extend(req.selector_args.iter().cloned());
        argv.extend(req.user_args.iter().cloned());
        let mut s = spec(argv, req);
        s.artifact_globs = vec![ArtifactGlob {
            pattern: "**/build/test-results/**/TEST-*.xml".to_owned(),
        }];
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
        let mut filters: Vec<String> = Vec::new();
        for id in ids {
            let class = id.suite.first().cloned().unwrap_or_default();
            if !valid_class(&class) {
                return Err(PlanError::RejectedId(format!(
                    "gradle rerun needs a stored classname, got {class:?}"
                )));
            }
            // Method filter only for plain `name`/`name()` ids;
            // parameterized display names (`[2] 2, 2, 5`) and
            // signature names fall back to the whole class.
            let method = id.name.strip_suffix("()").unwrap_or(&id.name);
            let filter = if valid_method(method) {
                format!("{class}.{method}")
            } else {
                class.clone()
            };
            if !filters.contains(&filter) {
                filters.push(filter);
            }
        }
        let mut s = base.clone();
        let mut argv: Vec<OsString> = vec![binary_in(&base.cwd), os("--console=plain"), os("test")];
        for f in &filters {
            argv.push(os("--tests"));
            argv.push(os(f));
        }
        s.argv = argv;
        s.artifacts.clear();
        s.artifact_globs = vec![ArtifactGlob {
            pattern: "**/build/test-results/**/TEST-*.xml".to_owned(),
        }];
        Ok(s)
    }

    fn allowed_flags(&self) -> &'static [FlagRule] {
        static FLAGS: &[FlagRule] = &[
            flag("--tests", true),
            flag("-x", true),
            flag("--exclude-task", true),
            flag("--offline", false),
            flag("--continue", false),
            flag("--parallel", false),
            flag("--max-workers", true),
        ];
        FLAGS
    }

    fn output_flags(&self) -> &'static [&'static str] {
        &[]
    }

    fn parser(&self) -> &'static dyn Parser {
        static PARSER: fasttest_core::adapters::gradle::GradleParser =
            fasttest_core::adapters::gradle::GradleParser;
        &PARSER
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::ManifestSnapshot;

    #[test]
    fn plan_adds_plain_console_and_test_task() {
        let m = ManifestSnapshot {
            root: std::path::PathBuf::from("."),
        };
        let d = GradleAdapter
            .detect(&[os("gradle")], &m)
            .unwrap_or_else(|| panic!("detect"));
        let req = crate::adapters::test_req(&[]).0;
        let s = GradleAdapter
            .plan(&d, &req, &req.root)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let strs: Vec<String> = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(strs.iter().any(|a| a == "--console=plain"), "{strs:?}");
        assert!(strs.iter().any(|a| a == "test"), "{strs:?}");
        assert_eq!(s.artifact_globs.len(), 1);
    }
}
