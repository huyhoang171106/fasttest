//! Generic/wrap adapter (VAL-ADAPT1-007): the fallback for any
//! ad-hoc argv. CLI-only (`fasttest wrap`); MCP must never expose
//! it (CONTRACTS §3 runner enum excludes `generic`). Planning is
//! a pass-through — no injection tier rewrites a wrap argv — and
//! the parser's heuristic evidence plus Wrap scope guarantee a
//! passing wrap exits 7, never 0/verified.

use std::ffi::OsString;
use std::path::Path;

use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::CommandSpec;

use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, PlanError, PlanReq, spec,
};

/// The generic (wrap) adapter: detects everything, last in the
/// registry so specific runners win auto-detection.
#[derive(Debug, Default)]
pub struct GenericAdapter;

impl Adapter for GenericAdapter {
    fn framework(&self) -> Framework {
        Framework::Generic
    }

    fn detect(&self, argv: &[OsString], _m: &ManifestSnapshot) -> Option<Detection> {
        if argv.is_empty() {
            return None;
        }
        Some(Detection {
            kind: DetectionKind::Exact,
            framework: Framework::Generic,
            invocation: InvocationKind::Build,
            subcommand: "wrap".to_owned(),
            args_from: 1,
            prefix: vec![argv[0].clone()],
        })
    }

    fn plan(
        &self,
        _d: &Detection,
        req: &PlanReq,
        _run_dir: &Path,
    ) -> Result<CommandSpec, PlanError> {
        if req.user_args.is_empty() {
            return Err(PlanError::Message("wrap needs a command argv".to_owned()));
        }
        // Pass-through: wrap argv is never rewritten (tier 3).
        Ok(spec(req.user_args.clone(), req))
    }

    fn rerun(
        &self,
        _base: &CommandSpec,
        _ids: &[TestId],
        _run_dir: &Path,
    ) -> Result<CommandSpec, PlanError> {
        Err(PlanError::Message(
            "wrap runs have no addressable test ids to rerun".to_owned(),
        ))
    }

    fn allowed_flags(&self) -> &'static [FlagRule] {
        // MCP exclusion is structural (runner enum), and the
        // allowlist is empty even if a caller asks.
        &[]
    }

    fn output_flags(&self) -> &'static [&'static str] {
        &[]
    }

    fn parser(&self) -> &'static dyn Parser {
        static PARSER: fasttest_core::adapters::generic::GenericParser =
            fasttest_core::adapters::generic::GenericParser;
        &PARSER
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_req;

    #[test]
    fn wrap_detects_anything_and_passes_through() {
        let m = ManifestSnapshot {
            root: std::path::PathBuf::from("/tmp"),
        };
        let argv: Vec<OsString> = ["sh", "-c", "echo hi"].iter().map(OsString::from).collect();
        let d = GenericAdapter
            .detect(&argv, &m)
            .unwrap_or_else(|| panic!("detect"));
        assert_eq!(d.framework, Framework::Generic);
        assert_eq!(d.invocation, InvocationKind::Build);
        let (mut r, dir) = test_req(&[]);
        r.user_args = argv.clone();
        let s = GenericAdapter
            .plan(&d, &r, &dir)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        assert_eq!(s.argv, argv, "wrap argv untouched");
        assert!(GenericAdapter.allowed_flags().is_empty());
        assert!(GenericAdapter.rerun(&s, &[], &dir).is_err());
    }
}
