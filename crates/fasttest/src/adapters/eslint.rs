//! ESLint adapter (Tier-2, VAL-ADAPT2-001): `-f json`
//! structured capture on stdout (live-verified on eslint
//! 9.39.5). Collision: a user `-f`/`--format` or
//! `-o`/`--output-file` wins; an inside-root user output file
//! is collected as an artifact and read by the parser,
//! outside-root is not read (tier 3, empty stdout).

use std::ffi::OsString;
use std::path::Path;

use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::{ArtifactSpec, CommandSpec};

use crate::adapters::pytest::{is_inside_root, resolve_inside_root};
use crate::adapters::tsc::find_bin;
use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, PlanError, PlanReq, flag,
    flag_value, has_flag, os, program_name, spec, validate_rerun_segment,
};

/// The eslint adapter.
#[derive(Debug, Default)]
pub struct EslintAdapter;

impl Adapter for EslintAdapter {
    fn framework(&self) -> Framework {
        Framework::Eslint
    }

    fn detect(&self, argv: &[OsString], _m: &ManifestSnapshot) -> Option<Detection> {
        if argv.is_empty() {
            return None;
        }
        let prog = program_name(&argv[0]);
        let a1 = argv.get(1).map(|a| a.to_string_lossy().into_owned());
        if prog == "eslint" {
            return Some(Detection {
                kind: DetectionKind::Exact,
                framework: Framework::Eslint,
                invocation: InvocationKind::Lint,
                subcommand: "lint".to_owned(),
                args_from: 1,
                prefix: vec![argv[0].clone()],
            });
        }
        if prog == "npx" && a1.as_deref() == Some("eslint") {
            return Some(Detection {
                kind: DetectionKind::Exact,
                framework: Framework::Eslint,
                invocation: InvocationKind::Lint,
                subcommand: "lint".to_owned(),
                args_from: 2,
                prefix: vec![argv[0].clone(), argv[1].clone()],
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
        let binary = find_bin(&req.root, "eslint");
        let mut argv: Vec<OsString> = vec![OsString::from(binary.as_os_str())];
        if !has_flag(&req.user_args, "-f") && !has_flag(&req.user_args, "--format") {
            argv.push(os("-f"));
            argv.push(os("json"));
        }
        let mut artifacts: Vec<ArtifactSpec> = Vec::new();
        if let Some(out) = flag_value(&req.user_args, "--output-file", "-o")
            && is_inside_root(&req.root, Path::new(&out))
        {
            artifacts.push(ArtifactSpec {
                source: resolve_inside_root(&req.root, Path::new(&out)),
                name: "eslint.json".to_owned(),
            });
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
        _run_dir: &Path,
    ) -> Result<CommandSpec, PlanError> {
        if ids.is_empty() {
            return Err(PlanError::Message("no ids to rerun".to_owned()));
        }
        let mut files: Vec<String> = Vec::new();
        for id in ids {
            // Diagnostic sites carry the file; fall back to the
            // stored test file.
            let file = &id.file;
            if file.is_empty() {
                return Err(PlanError::RejectedId(
                    "eslint rerun needs the linted file from the stored diagnostic".to_owned(),
                ));
            }
            validate_rerun_segment(file, false)?;
            if file.contains('\n') {
                return Err(PlanError::RejectedId(file.clone()));
            }
            if !files.contains(file) {
                files.push(file.clone());
            }
        }
        let binary = find_bin(&base.cwd, "eslint");
        let mut argv: Vec<OsString> =
            vec![OsString::from(binary.as_os_str()), os("-f"), os("json")];
        argv.push(os("--"));
        for f in &files {
            argv.push(os(f));
        }
        let mut s = base.clone();
        s.argv = argv;
        s.artifacts.clear();
        Ok(s)
    }

    fn allowed_flags(&self) -> &'static [FlagRule] {
        static FLAGS: &[FlagRule] = &[
            flag("--quiet", false),
            flag("--max-warnings", true),
            flag("--report-unused-disable-directives", true),
            flag("--no-error-on-unmatched-pattern", false),
        ];
        FLAGS
    }

    fn output_flags(&self) -> &'static [&'static str] {
        &["-f", "--format", "-o", "--output-file"]
    }

    fn parser(&self) -> &'static dyn Parser {
        static PARSER: fasttest_core::adapters::eslint::EslintParser =
            fasttest_core::adapters::eslint::EslintParser;
        &PARSER
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::ManifestSnapshot;

    #[test]
    fn plan_injects_json_and_respects_user_format() {
        let m = ManifestSnapshot {
            root: std::path::PathBuf::from("."),
        };
        let d = EslintAdapter
            .detect(&[os("eslint")], &m)
            .unwrap_or_else(|| panic!("detect"));
        let mut req = crate::adapters::test_req(&[]).0;
        let s = EslintAdapter
            .plan(&d, &req, &req.root)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let strs: Vec<String> = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(strs[1..3], ["-f", "json"], "{strs:?}");
        req.user_args = vec![os("--format"), os("stylish")];
        let s2 = EslintAdapter
            .plan(&d, &req, &req.root)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let strs2: Vec<String> = s2
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!strs2.contains(&"json".to_owned()), "{strs2:?}");
    }
}
