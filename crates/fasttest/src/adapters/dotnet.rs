//! dotnet adapter (Tier-2, VAL-ADAPT2-001): `dotnet test
//! --logger trx;LogFileName=<run_dir>/results.trx` fixed-path
//! capture (freshness-checked by the supervisor snapshot)
//! plus `**/TestResults/*.trx` glob discovery for a user's
//! own `--logger` (collision rule; parsers dedupe identical
//! TRX bytes). Rerun: `--filter FullyQualifiedName~...`.

use std::ffi::OsString;
use std::path::Path;

use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::{ArtifactGlob, ArtifactSpec, CommandSpec};

use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, PlanError, PlanReq, flag,
    has_flag, os, program_name, spec,
};

const TRX_GLOB: &str = "**/TestResults/*.trx";

/// The dotnet adapter.
#[derive(Debug, Default)]
pub struct DotnetAdapter;

impl Adapter for DotnetAdapter {
    fn framework(&self) -> Framework {
        Framework::Dotnet
    }

    fn detect(&self, argv: &[OsString], _m: &ManifestSnapshot) -> Option<Detection> {
        if argv.is_empty() {
            return None;
        }
        let prog = program_name(&argv[0]);
        let a1 = argv.get(1).map(|a| a.to_string_lossy().into_owned());
        if prog == "dotnet" && a1.as_deref() == Some("test") {
            return Some(Detection {
                kind: DetectionKind::Exact,
                framework: Framework::Dotnet,
                invocation: InvocationKind::Test,
                subcommand: "test".to_owned(),
                args_from: 2,
                prefix: vec![argv[0].clone()],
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
        let mut argv: Vec<OsString> = vec![os("dotnet"), os("test")];
        let mut artifacts: Vec<ArtifactSpec> = Vec::new();
        if !has_flag(&req.user_args, "--logger") {
            let trx = run_dir.join("results.trx");
            argv.push(os("--logger"));
            argv.push(os(&format!("trx;LogFileName={}", trx.to_string_lossy())));
            artifacts.push(ArtifactSpec {
                source: trx,
                name: "results.trx".to_owned(),
            });
        }
        argv.extend(req.selector_args.iter().cloned());
        argv.extend(req.user_args.iter().cloned());
        let mut s = spec(argv, req);
        s.artifacts = artifacts;
        s.artifact_globs = vec![ArtifactGlob {
            pattern: TRX_GLOB.to_owned(),
        }];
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
        let mut exprs: Vec<String> = Vec::new();
        for id in ids {
            let class = id.suite.first().cloned().unwrap_or_default();
            let ok = |part: &str, allow_empty: bool| -> Result<(), PlanError> {
                if part.is_empty() && !allow_empty {
                    return Err(PlanError::RejectedId(part.to_owned()));
                }
                if part.starts_with('-')
                    || part.contains('|')
                    || part.contains('\n')
                    || part.contains('=')
                    || part.contains('~')
                {
                    return Err(PlanError::RejectedId(part.to_owned()));
                }
                Ok(())
            };
            ok(&class, true)?;
            ok(&id.name, false)?;
            // `~` (contains) matches every parameter variant;
            // exact `=` would need the raw TRX display params.
            let fqn = if class.is_empty() {
                id.name.clone()
            } else {
                format!("{class}.{}", id.name)
            };
            let expr = format!("FullyQualifiedName~{fqn}");
            if !exprs.contains(&expr) {
                exprs.push(expr);
            }
        }
        let trx = run_dir.join("results.trx");
        let argv: Vec<OsString> = vec![
            os("dotnet"),
            os("test"),
            os("--logger"),
            os(&format!("trx;LogFileName={}", trx.to_string_lossy())),
            os("--filter"),
            os(&exprs.join("|")),
        ];
        let mut s = base.clone();
        s.argv = argv;
        s.artifacts = vec![ArtifactSpec {
            source: trx,
            name: "results.trx".to_owned(),
        }];
        s.artifact_globs = vec![ArtifactGlob {
            pattern: TRX_GLOB.to_owned(),
        }];
        Ok(s)
    }

    fn allowed_flags(&self) -> &'static [FlagRule] {
        static FLAGS: &[FlagRule] = &[
            flag("--filter", true),
            flag("-c", true),
            flag("--configuration", true),
            flag("--no-build", false),
            flag("-v", true),
            flag("--verbosity", true),
            flag("-f", true),
            flag("--framework", true),
        ];
        FLAGS
    }

    fn output_flags(&self) -> &'static [&'static str] {
        &["--logger"]
    }

    fn parser(&self) -> &'static dyn Parser {
        static PARSER: fasttest_core::adapters::dotnet::DotnetParser =
            fasttest_core::adapters::dotnet::DotnetParser;
        &PARSER
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::ManifestSnapshot;

    #[test]
    fn plan_injects_trx_logger_unless_user_has_one() {
        let m = ManifestSnapshot {
            root: std::path::PathBuf::from("."),
        };
        let d = DotnetAdapter
            .detect(&[os("dotnet"), os("test")], &m)
            .unwrap_or_else(|| panic!("detect"));
        let mut req = crate::adapters::test_req(&[]).0;
        let run_dir = req.root.clone();
        let s = DotnetAdapter
            .plan(&d, &req, &run_dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let strs: Vec<String> = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        // Two argv tokens: MSBuild rejects the single-token
        // `--logger trx;...` form (MSB1001 unknown switch).
        assert!(
            strs.iter()
                .any(|a| a.starts_with("trx;LogFileName=") && strs.iter().any(|b| b == "--logger")),
            "{strs:?}"
        );
        assert_eq!(s.artifacts.len(), 1);
        req.user_args = vec![os("--logger"), os("console")];
        let s2 = DotnetAdapter
            .plan(&d, &req, &run_dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        assert!(s2.artifacts.is_empty(), "user logger wins (collision)");
        assert_eq!(s2.artifact_globs.len(), 1, "discovery still active");
    }
}
