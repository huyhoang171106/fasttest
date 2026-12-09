//! Ruff adapter (Tier-2, VAL-ADAPT2-001): `--output-format=json`
//! structured capture on stdout (live-verified on ruff 0.14.0;
//! `-f` is not an alias there, so the long form is injected).
//! Collision: a user `--output-format` wins; an inside-root
//! `--output-file` is collected and read by the parser.

use std::ffi::OsString;
use std::path::Path;

use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::{ArtifactSpec, CommandSpec};

use crate::adapters::pytest::{is_inside_root, resolve_inside_root};
use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, PlanError, PlanReq, flag,
    flag_value, has_flag, os, program_name, spec, validate_rerun_segment,
};

/// The ruff adapter.
#[derive(Debug, Default)]
pub struct RuffAdapter;

impl Adapter for RuffAdapter {
    fn framework(&self) -> Framework {
        Framework::Ruff
    }

    fn detect(&self, argv: &[OsString], _m: &ManifestSnapshot) -> Option<Detection> {
        if argv.is_empty() {
            return None;
        }
        let prog = program_name(&argv[0]);
        let a1 = argv.get(1).map(|a| a.to_string_lossy().into_owned());
        if prog == "ruff" {
            // Bare `ruff` is `ruff check`; only `check` is lint.
            if a1.is_some() && a1.as_deref() != Some("check") {
                return None;
            }
            let args_from = if a1.as_deref() == Some("check") { 2 } else { 1 };
            return Some(Detection {
                kind: DetectionKind::Exact,
                framework: Framework::Ruff,
                invocation: InvocationKind::Lint,
                subcommand: "check".to_owned(),
                args_from,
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
        let mut argv: Vec<OsString> = vec![os("ruff"), os("check")];
        if !has_flag(&req.user_args, "--output-format") {
            argv.push(os("--output-format=json"));
        }
        let mut artifacts: Vec<ArtifactSpec> = Vec::new();
        if let Some(out) = flag_value(&req.user_args, "--output-file", "")
            && is_inside_root(&req.root, Path::new(&out))
        {
            artifacts.push(ArtifactSpec {
                source: resolve_inside_root(&req.root, Path::new(&out)),
                name: "ruff.json".to_owned(),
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
            let file = &id.file;
            if file.is_empty() {
                return Err(PlanError::RejectedId(
                    "ruff rerun needs the linted file from the stored diagnostic".to_owned(),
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
        let mut argv: Vec<OsString> = vec![os("ruff"), os("check"), os("--output-format=json")];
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
            flag("-q", false),
            flag("--select", true),
            flag("--ignore", true),
            flag("--extend-select", true),
            flag("--no-cache", false),
        ];
        FLAGS
    }

    fn output_flags(&self) -> &'static [&'static str] {
        &["--output-format", "--output-file"]
    }

    fn parser(&self) -> &'static dyn Parser {
        static PARSER: fasttest_core::adapters::ruff::RuffParser =
            fasttest_core::adapters::ruff::RuffParser;
        &PARSER
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::ManifestSnapshot;

    #[test]
    fn plan_injects_long_output_format() {
        let m = ManifestSnapshot {
            root: std::path::PathBuf::from("."),
        };
        let d = RuffAdapter
            .detect(&[os("ruff"), os("check")], &m)
            .unwrap_or_else(|| panic!("detect"));
        let req = crate::adapters::test_req(&[]).0;
        let s = RuffAdapter
            .plan(&d, &req, &req.root)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let strs: Vec<String> = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(strs, ["ruff", "check", "--output-format=json"], "{strs:?}");
    }
}
