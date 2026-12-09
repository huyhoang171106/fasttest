//! Go adapter (Tier-2, VAL-ADAPT2-001; graph tier for ADR-009
//! selection): `go test -json` structured capture injected on
//! Exact matches (collision: a user `-json` is never
//! duplicated), package selection from the reverse-dependency
//! closure, rerun via `-run` over the stored (package, test)
//! ids. The test2json parser lives in fasttest-core.

use std::ffi::OsString;
use std::path::Path;

use fasttest_core::{Framework, InvocationKind, Parser, TestId};
use fasttest_exec::CommandSpec;

use crate::adapters::{
    Adapter, Detection, DetectionKind, FlagRule, ManifestSnapshot, PlanError, PlanReq, flag,
    has_flag, os, program_name, spec,
};

/// Whether user args already carry a package pattern (`./...`,
/// `.`, `example.com/pkg`) as opposed to only flags.
fn has_package_arg(args: &[OsString]) -> bool {
    args.iter().any(|a| {
        let s = a.to_string_lossy();
        s == "."
            || s.starts_with("./")
            || s.starts_with("../")
            || s.contains('/') && !s.starts_with('-')
    })
}

/// The go adapter.
#[derive(Debug, Default)]
pub struct GoAdapter;

impl Adapter for GoAdapter {
    fn framework(&self) -> Framework {
        Framework::GoTest
    }

    fn detect(&self, argv: &[OsString], _m: &ManifestSnapshot) -> Option<Detection> {
        if argv.is_empty() {
            return None;
        }
        let prog = program_name(&argv[0]);
        let a1 = argv.get(1).map(|a| a.to_string_lossy().into_owned());
        if prog == "go" && a1.as_deref() == Some("test") {
            return Some(Detection {
                kind: DetectionKind::Exact,
                framework: Framework::GoTest,
                invocation: InvocationKind::Test,
                subcommand: "test".to_owned(),
                args_from: 2,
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
        let mut argv: Vec<OsString> = vec![os("go"), os("test")];
        if !has_flag(&req.user_args, "-json") {
            argv.push(os("-json"));
        }
        argv.extend(req.user_args.iter().cloned());
        // ADR-009 graph-tier selection (package patterns) goes
        // last: flags precede packages in `go test` syntax.
        argv.extend(req.selector_args.iter().cloned());
        if req.selector_args.is_empty() && !has_package_arg(&req.user_args) {
            // Bare `go test` in a module root with no Go files
            // fails setup; the full run means `./...`.
            argv.push(os("./..."));
        }
        Ok(spec(argv, req))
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
        let mut pkgs: Vec<String> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        for id in ids {
            let pkg = id.suite.first().cloned().unwrap_or_default();
            if pkg.is_empty() || pkg.starts_with('-') || pkg.contains('\n') {
                return Err(PlanError::RejectedId(format!(
                    "go rerun needs a stored package import path, got {pkg:?}"
                )));
            }
            // Test names (incl. subtests) become a -run regex
            // alternation: only word chars and `/` are safe (T11).
            if id.name.is_empty()
                || id.name.starts_with('-')
                || !id
                    .name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '/' || c == '-')
                || id.name.contains("//")
            {
                return Err(PlanError::RejectedId(id.name.clone()));
            }
            if !pkgs.contains(&pkg) {
                pkgs.push(pkg);
            }
            let anchored = format!("^{}$", id.name);
            if !names.contains(&anchored) {
                names.push(anchored);
            }
        }
        let mut argv: Vec<OsString> = vec![os("go"), os("test"), os("-json"), os("-run")];
        argv.push(os(&names.join("|")));
        for pkg in &pkgs {
            argv.push(os(pkg));
        }
        let mut s = base.clone();
        s.argv = argv;
        s.artifacts.clear();
        Ok(s)
    }

    fn allowed_flags(&self) -> &'static [FlagRule] {
        static FLAGS: &[FlagRule] = &[
            flag("-run", true),
            flag("-count", true),
            flag("-v", false),
            flag("-timeout", true),
            flag("-tags", true),
            flag("-short", false),
            flag("-parallel", true),
            flag("-cpu", true),
            flag("-bench", true),
        ];
        FLAGS
    }

    fn output_flags(&self) -> &'static [&'static str] {
        &["-json"]
    }

    fn parser(&self) -> &'static dyn Parser {
        static PARSER: GoParser = GoParser;
        &PARSER
    }
}

/// The parser now lives in fasttest-core (pure half, P4); this
/// alias keeps the bin-side name for tests/callers.
pub use fasttest_core::adapters::go::GoParser;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::{ManifestSnapshot, os};
    use fasttest_core::{Ecosystem, Evidence, ParseCtx};
    use std::io::Cursor;

    #[test]
    fn detect_and_plan_inject_json_and_selector_packages() {
        let m = ManifestSnapshot {
            root: std::path::PathBuf::from("."),
        };
        let d = GoAdapter
            .detect(&[os("go"), os("test")], &m)
            .unwrap_or_else(|| panic!("detect"));
        let mut req = crate::adapters::test_req(&[]).0;
        req.selector_args = vec![os("./a"), os("./b")];
        let s = GoAdapter
            .plan(&d, &req, &req.root)
            .unwrap_or_else(|e| panic!("plan: {e}"));
        let argv: Vec<String> = s
            .argv
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(argv, vec!["go", "test", "-json", "./a", "./b"]);
    }

    #[test]
    fn parse_pass_fail_and_build_failure() {
        let parser = GoParser;
        let stdout = concat!(
            "{\"Action\":\"run\",\"Package\":\"ex/a\",\"Test\":\"TestA\"}\n",
            "{\"Action\":\"pass\",\"Package\":\"ex/a\",\"Test\":\"TestA\",\"Elapsed\":0.01}\n",
            "{\"Action\":\"run\",\"Package\":\"ex/b\",\"Test\":\"TestB\"}\n",
            "{\"Action\":\"output\",\"Package\":\"ex/b\",\"Test\":\"TestB\",\"Output\":\"=== RUN TestB\\n\"}\n",
            "{\"Action\":\"output\",\"Package\":\"ex/b\",\"Test\":\"TestB\",\"Output\":\"    b_test.go:9: boom\\n\"}\n",
            "{\"Action\":\"output\",\"Package\":\"ex/b\",\"Test\":\"TestB\",\"Output\":\"--- FAIL: TestB (0.00s)\\n\"}\n",
            "{\"Action\":\"fail\",\"Package\":\"ex/b\",\"Test\":\"TestB\",\"Elapsed\":0.01}\n",
            "{\"Action\":\"output\",\"Package\":\"ex/b\",\"Output\":\"FAIL\\n\"}\n",
            "{\"Action\":\"fail\",\"Package\":\"ex/b\",\"Elapsed\":0.02}\n",
            "{\"Action\":\"output\",\"Package\":\"ex/c\",\"Output\":\"# ex/c\\n./c.go:3: syntax error\\n\"}\n",
            "{\"Action\":\"fail\",\"Package\":\"ex/c\",\"Elapsed\":0.01}\n",
        );
        let mut so = Cursor::new(stdout.as_bytes());
        let mut se = Cursor::new(&[][..]);
        let ctx = ParseCtx::new(fasttest_core::ExitInfo::code(1), InvocationKind::Test);
        let result = parser.parse(&mut so, &mut se, &ctx);
        assert_eq!(result.totals.passed, 1);
        assert_eq!(result.totals.failed, 1);
        assert_eq!(result.error_diagnostics(), 1, "build diagnostic for ex/c");
        assert_eq!(result.min_evidence, Evidence::Structured);
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.message.contains("boom"))
        );
    }

    #[test]
    fn rerun_rejects_dash_test_names() {
        let mut base_req = crate::adapters::test_req(&[]).0;
        base_req.root = std::path::PathBuf::from(".");
        let base = CommandSpec::new(vec![os("go"), os("test")], std::path::PathBuf::from("."));
        let bad = TestId {
            ecosystem: Ecosystem::Go,
            file: String::new(),
            suite: vec!["ex/a".to_owned()],
            name: "-exec".to_owned(),
            params: String::new(),
        };
        assert!(GoAdapter.rerun(&base, &[bad], &base_req.root).is_err());
    }
}
