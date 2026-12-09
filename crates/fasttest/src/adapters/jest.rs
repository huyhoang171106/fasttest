//! Jest adapter (native tier for ADR-009 selection; full Tier-2
//! goldens land in P4): `--json --outputFile=<run_dir>/jest.json`
//! structured capture (same report shape the vitest parser reads —
//! `testResults[].assertionResults[]`, verified live against jest
//! 29), and `--findRelatedTests <files>` for affected runs.

use std::ffi::OsString;
use std::path::Path;

use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::{ArtifactSpec, CommandSpec};

use crate::adapters::pytest::{is_inside_root, resolve_inside_root};
use crate::adapters::tsc::find_bin;
use crate::adapters::vitest::regex_escape;
use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, PlanError, PlanReq, flag,
    flag_value, has_flag, os, program_name, spec, validate_rerun_segment,
};

/// The jest adapter.
#[derive(Debug, Default)]
pub struct JestAdapter;

impl Adapter for JestAdapter {
    fn framework(&self) -> Framework {
        Framework::Jest
    }

    fn detect(&self, argv: &[OsString], _m: &ManifestSnapshot) -> Option<Detection> {
        if argv.is_empty() {
            return None;
        }
        let prog = program_name(&argv[0]);
        let a1 = argv.get(1).map(|a| a.to_string_lossy().into_owned());
        if prog == "jest" {
            return Some(Detection {
                kind: DetectionKind::Exact,
                framework: Framework::Jest,
                invocation: InvocationKind::Test,
                subcommand: "test".to_owned(),
                args_from: 1,
                prefix: vec![argv[0].clone()],
            });
        }
        if prog == "npx" && a1.as_deref() == Some("jest") {
            return Some(Detection {
                kind: DetectionKind::Exact,
                framework: Framework::Jest,
                invocation: InvocationKind::Test,
                subcommand: "test".to_owned(),
                args_from: 2,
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
        let json_run = run_dir.join("jest.json");
        let binary = find_bin(&req.root, "jest");
        let mut argv: Vec<OsString> = vec![OsString::from(binary.as_os_str())];
        let mut artifacts: Vec<ArtifactSpec> = Vec::new();

        // Collision: a user --outputFile/--json wins; reuse the
        // artifact only when it resolves inside the root (T2).
        let user_output = flag_value(&req.user_args, "--outputFile", "");
        if user_output.is_none() {
            if !has_flag(&req.user_args, "--json") {
                argv.push(os("--json"));
            }
            argv.push(os(&format!("--outputFile={}", json_run.to_string_lossy())));
            artifacts.push(ArtifactSpec {
                source: json_run.clone(),
                name: "jest.json".to_owned(),
            });
        } else if let Some(out) = &user_output
            && is_inside_root(&req.root, Path::new(out))
        {
            artifacts.push(ArtifactSpec {
                source: resolve_inside_root(&req.root, Path::new(out)),
                name: "jest.json".to_owned(),
            });
        }
        // ADR-009 native tier: changed files -> dependent tests.
        if !req.selector_args.is_empty() {
            argv.push(os("--findRelatedTests"));
            argv.extend(req.selector_args.iter().cloned());
        }
        argv.extend(req.user_args.iter().cloned());
        let mut s = spec(argv, req);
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
        let mut files: Vec<String> = Vec::new();
        let mut patterns: Vec<String> = Vec::new();
        for id in ids {
            if id.file.is_empty() {
                return Err(PlanError::RejectedId(
                    "jest rerun needs the test file from the stored id".to_owned(),
                ));
            }
            validate_rerun_segment(&id.file, false)?;
            if id.file.contains('\n') {
                return Err(PlanError::RejectedId(id.file.clone()));
            }
            let mut full = id.suite.join(" > ");
            if !full.is_empty() {
                full.push_str(" > ");
            }
            full.push_str(&id.name);
            if full.contains('\n') || full.contains('\r') {
                return Err(PlanError::RejectedId(full));
            }
            validate_rerun_segment(&full, false)?;
            if !files.contains(&id.file) {
                files.push(id.file.clone());
            }
            patterns.push(regex_escape(&full));
        }
        let binary = find_bin(&base.cwd, "jest");
        let mut argv: Vec<OsString> = vec![
            OsString::from(binary.as_os_str()),
            os("--json"),
            os(&format!(
                "--outputFile={}",
                run_dir.join("jest.json").to_string_lossy()
            )),
        ];
        if !patterns.is_empty() {
            argv.push(os("-t"));
            argv.push(os(&patterns.join("|")));
        }
        argv.push(os("--"));
        for f in &files {
            argv.push(os(f));
        }
        let mut s = base.clone();
        s.argv = argv;
        s.artifacts = vec![ArtifactSpec {
            source: run_dir.join("jest.json"),
            name: "jest.json".to_owned(),
        }];
        Ok(s)
    }

    fn allowed_flags(&self) -> &'static [FlagRule] {
        static FLAGS: &[FlagRule] = &[
            flag("-t", true),
            flag("--testNamePattern", true),
            flag("--testTimeout", true),
            flag("--runInBand", false),
            flag("--maxWorkers", true),
            flag("-u", false),
            flag("--update", false),
            flag("--ci", false),
        ];
        FLAGS
    }

    fn output_flags(&self) -> &'static [&'static str] {
        &["--json", "--outputFile", "--reporters"]
    }

    fn parser(&self) -> &'static dyn Parser {
        // Jest's JSON report shares the vitest report shape
        // (testResults/assertionResults/numTotalTests — verified
        // live); the vitest parser reads both. P4 splits this.
        static PARSER: fasttest_core::adapters::vitest::VitestParser =
            fasttest_core::adapters::vitest::VitestParser;
        &PARSER
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::ManifestSnapshot;

    #[test]
    fn detect_plan_and_related_selection() {
        let m = ManifestSnapshot {
            root: std::path::PathBuf::from("."),
        };
        let d = JestAdapter
            .detect(&[os("jest")], &m)
            .unwrap_or_else(|| panic!("detect"));
        let mut req = crate::adapters::test_req(&[]).0;
        let run_dir = req.root.clone();
        req.selector_args = vec![os("src/math.cjs")];
        let s = JestAdapter
            .plan(&d, &req, &run_dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let strs: Vec<String> = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(strs.iter().any(|a| a == "--json"), "{strs:?}");
        assert!(
            strs.iter().any(|a| a.starts_with("--outputFile=")),
            "{strs:?}"
        );
        let rel = strs
            .iter()
            .position(|a| a == "--findRelatedTests")
            .unwrap_or_else(|| panic!("missing --findRelatedTests: {strs:?}"));
        assert_eq!(strs[rel + 1], "src/math.cjs");
    }
}
