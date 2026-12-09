//! Playwright adapter (Tier-2, VAL-ADAPT2-001): the junit
//! reporter with output redirected into the run dir via
//! `PLAYWRIGHT_JUNIT_OUTPUT_NAME` (live-verified on
//! @playwright/test 1.57.0: without it the report lands in the
//! repo). Collision: a user `--reporter` wins; the JUnit file
//! is then only found by `test-results/*.xml` discovery
//! (freshness-checked, T10), else list-reporter text serves.

use std::ffi::OsString;
use std::path::Path;

use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::{ArtifactGlob, ArtifactSpec, CommandSpec};

use crate::adapters::tsc::find_bin;
use crate::adapters::vitest::regex_escape;
use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, PlanError, PlanReq, flag,
    has_flag, os, program_name, spec, validate_rerun_segment,
};

/// The playwright adapter.
#[derive(Debug, Default)]
pub struct PlaywrightAdapter;

impl Adapter for PlaywrightAdapter {
    fn framework(&self) -> Framework {
        Framework::Playwright
    }

    fn detect(&self, argv: &[OsString], _m: &ManifestSnapshot) -> Option<Detection> {
        if argv.is_empty() {
            return None;
        }
        let prog = program_name(&argv[0]);
        let a1 = argv.get(1).map(|a| a.to_string_lossy().into_owned());
        if prog == "playwright" || prog == "playwright.cmd" {
            let args_from = if a1.as_deref() == Some("test") { 2 } else { 1 };
            return Some(Detection {
                kind: DetectionKind::Exact,
                framework: Framework::Playwright,
                invocation: InvocationKind::Test,
                subcommand: "test".to_owned(),
                args_from,
                prefix: vec![argv[0].clone()],
            });
        }
        if prog == "npx" && a1.as_deref() == Some("playwright") {
            let args_from = if argv.get(2).is_some_and(|a| a.to_string_lossy() == "test") {
                3
            } else {
                2
            };
            return Some(Detection {
                kind: DetectionKind::Exact,
                framework: Framework::Playwright,
                invocation: InvocationKind::Test,
                subcommand: "test".to_owned(),
                args_from,
                prefix: vec![argv[0].clone(), argv[1].clone()],
            });
        }
        None
    }

    fn plan(&self, d: &Detection, req: &PlanReq, run_dir: &Path) -> Result<CommandSpec, PlanError> {
        if d.kind == DetectionKind::Wrapper {
            return Err(PlanError::Message(
                "wrapper invocations are planned by the caller without injection".to_owned(),
            ));
        }
        let binary = find_bin(&req.root, "playwright");
        let mut argv: Vec<OsString> = vec![OsString::from(binary.as_os_str()), os("test")];
        let user_reporter = has_flag(&req.user_args, "--reporter");
        if !user_reporter {
            argv.push(os("--reporter=junit"));
        }
        argv.extend(req.selector_args.iter().cloned());
        argv.extend(req.user_args.iter().cloned());
        let junit = run_dir.join("playwright.xml");
        let mut s = spec(argv, req);
        s.env.set.push((
            os("PLAYWRIGHT_JUNIT_OUTPUT_NAME"),
            OsString::from(junit.as_os_str()),
        ));
        if !user_reporter {
            s.artifacts = vec![ArtifactSpec {
                source: junit,
                name: "playwright.xml".to_owned(),
            }];
        }
        s.artifact_globs = vec![
            ArtifactGlob {
                pattern: "test-results/*.xml".to_owned(),
            },
            ArtifactGlob {
                pattern: "test-results.xml".to_owned(),
            },
        ];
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
        let mut files: Vec<String> = Vec::new();
        let mut titles: Vec<String> = Vec::new();
        for id in ids {
            // JUnit identity: suite[0] is the spec file
            // (playwright classname), name is the full
            // `describe › title` display name.
            let file = if !id.file.is_empty() {
                id.file.clone()
            } else {
                id.suite.first().cloned().unwrap_or_default()
            };
            if file.is_empty() {
                return Err(PlanError::RejectedId(
                    "playwright rerun needs the spec file from the stored id".to_owned(),
                ));
            }
            validate_rerun_segment(&file, false)?;
            if file.contains('\n') || id.name.contains('\n') || id.name.contains('\r') {
                return Err(PlanError::RejectedId(file.clone()));
            }
            validate_rerun_segment(&id.name, false)?;
            if !files.contains(&file) {
                files.push(file);
            }
            titles.push(regex_escape(&id.name));
        }
        let binary = find_bin(&base.cwd, "playwright");
        let junit = run_dir.join("playwright.xml");
        let mut argv: Vec<OsString> = vec![
            OsString::from(binary.as_os_str()),
            os("test"),
            os("--reporter=junit"),
            os("--grep"),
            os(&titles.join("|")),
        ];
        for f in &files {
            argv.push(os(f));
        }
        let mut s = base.clone();
        s.argv = argv;
        s.env.set = vec![(
            os("PLAYWRIGHT_JUNIT_OUTPUT_NAME"),
            OsString::from(junit.as_os_str()),
        )];
        s.artifacts = vec![ArtifactSpec {
            source: junit,
            name: "playwright.xml".to_owned(),
        }];
        s.artifact_globs = vec![
            ArtifactGlob {
                pattern: "test-results/*.xml".to_owned(),
            },
            ArtifactGlob {
                pattern: "test-results.xml".to_owned(),
            },
        ];
        Ok(s)
    }

    fn allowed_flags(&self) -> &'static [FlagRule] {
        static FLAGS: &[FlagRule] = &[
            flag("--grep", true),
            flag("-g", true),
            flag("--project", true),
            flag("--workers", true),
            flag("--retries", true),
            flag("--timeout", true),
            flag("--headed", false),
        ];
        FLAGS
    }

    fn output_flags(&self) -> &'static [&'static str] {
        &["--reporter"]
    }

    fn parser(&self) -> &'static dyn Parser {
        static PARSER: fasttest_core::adapters::playwright::PlaywrightParser =
            fasttest_core::adapters::playwright::PlaywrightParser;
        &PARSER
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::ManifestSnapshot;

    #[test]
    fn plan_injects_junit_reporter_and_env() {
        let m = ManifestSnapshot {
            root: std::path::PathBuf::from("."),
        };
        let d = PlaywrightAdapter
            .detect(&[os("playwright"), os("test")], &m)
            .unwrap_or_else(|| panic!("detect"));
        let req = crate::adapters::test_req(&[]).0;
        let s = PlaywrightAdapter
            .plan(&d, &req, &req.root)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let strs: Vec<String> = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(strs.iter().any(|a| a == "--reporter=junit"), "{strs:?}");
        assert!(
            s.env
                .set
                .iter()
                .any(|(k, _)| k.to_string_lossy() == "PLAYWRIGHT_JUNIT_OUTPUT_NAME"),
            "{:?}",
            s.env.set
        );
        assert_eq!(s.artifacts.len(), 1);
    }
}
