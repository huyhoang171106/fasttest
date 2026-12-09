//! Go adapter (graph tier for ADR-009 selection; full Tier-2
//! goldens land in P4): `go test -json` structured capture, package
//! selection from the reverse-dependency closure, rerun via
//! `-run` over the stored (package, test) ids.
//!
//! The parser lives here (bin side) implementing the core `Parser`
//! trait from the `-json` event stream: per-test final actions are
//! outcomes, package-level failures with no test events are build
//! diagnostics. Never panics on malformed lines.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::Read;
use std::path::Path;

use fasttest_core::adapters::common::structured_evidence;
use fasttest_core::adapters::{
    ExitPolicy, ParseCtx, ParseResult, ParsedFacts, TestOutcomeRecord, TestTotals, cap_message,
    min_evidence_of, read_stream_bounded, split_lines_lossy,
};
use fasttest_core::{
    DiagKind, Diagnostic, Ecosystem, Evidence, Framework, InvocationKind, Origin, Outcome, Parser,
    TestId,
};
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

/// `go test -json` event-stream parser (pure, panic-free).
#[derive(Debug, Default)]
pub struct GoParser;

fn go_test_id(pkg: &str, test: &str) -> TestId {
    TestId {
        ecosystem: Ecosystem::Go,
        file: String::new(),
        suite: vec![pkg.to_owned()],
        name: test.to_owned(),
        params: String::new(),
    }
}

impl Parser for GoParser {
    fn framework(&self) -> Framework {
        Framework::GoTest
    }

    fn exit_policy(&self) -> ExitPolicy {
        // `go test` exits 0/1 like the JUnit runners.
        ExitPolicy::Junit
    }

    fn parse(&self, stdout: &mut dyn Read, stderr: &mut dyn Read, ctx: &ParseCtx) -> ParseResult {
        let (out_bytes, out_over) = read_stream_bounded(stdout);
        let (_err_bytes, err_over) = read_stream_bounded(stderr);
        let mut incomplete = out_over || err_over;
        let mut saw_event = false;
        let mut outcomes: BTreeMap<(String, String), (Outcome, Option<u64>)> = BTreeMap::new();
        let mut outputs: BTreeMap<(String, String), String> = BTreeMap::new();
        let mut pkg_outputs: BTreeMap<String, String> = BTreeMap::new();
        let mut pkg_failed: BTreeSet<String> = BTreeSet::new();
        let mut pkg_seen_test: BTreeSet<String> = BTreeSet::new();

        for (line, _, _) in split_lines_lossy(&out_bytes) {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if !line.starts_with('{') {
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                incomplete = true;
                continue;
            };
            saw_event = true;
            let pkg = value
                .get("Package")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
            let test = value
                .get("Test")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
            let action = value.get("Action").and_then(|v| v.as_str()).unwrap_or("");
            if action == "build-output" {
                // Compiler output arrives under ImportPath, not
                // Package (see go test -json build failures).
                let ipkg = value
                    .get("ImportPath")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                let text = value.get("Output").and_then(|v| v.as_str()).unwrap_or("");
                let entry = pkg_outputs.entry(ipkg).or_default();
                entry.push_str(text);
                if entry.len() > 64 * 1024 {
                    entry.drain(..entry.len() - 64 * 1024);
                }
            }
            if action == "output" {
                let text = value.get("Output").and_then(|v| v.as_str()).unwrap_or("");
                if test.is_empty() {
                    let entry = pkg_outputs.entry(pkg.clone()).or_default();
                    entry.push_str(text);
                    if entry.len() > 64 * 1024 {
                        entry.drain(..entry.len() - 64 * 1024);
                    }
                } else {
                    let entry = outputs.entry((pkg.clone(), test.clone())).or_default();
                    entry.push_str(text);
                    if entry.len() > 64 * 1024 {
                        entry.drain(..entry.len() - 64 * 1024);
                    }
                }
            }
            if !test.is_empty() {
                pkg_seen_test.insert(pkg.clone());
                let outcome = match action {
                    "pass" => Some(Outcome::Passed),
                    "fail" => Some(Outcome::Failed),
                    "skip" => Some(Outcome::Skipped),
                    _ => None,
                };
                if let Some(outcome) = outcome {
                    let duration_ms = value
                        .get("Elapsed")
                        .and_then(|v| v.as_f64())
                        .map(|s| (s * 1000.0) as u64);
                    outcomes.insert((pkg.clone(), test.clone()), (outcome, duration_ms));
                }
            } else if action == "fail" {
                pkg_failed.insert(pkg.clone());
            } else if action == "build-fail" {
                let ipkg = value
                    .get("ImportPath")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                if !ipkg.is_empty() {
                    // Register under both the import path and any
                    // already-seen package spelling is unnecessary:
                    // the following fail event carries Package.
                    pkg_failed.insert(ipkg);
                }
            }
        }

        // Drop parent outcomes shadowed by subtests (go reports a
        // final pass/fail for the parent after its subtests).
        let keys: Vec<(String, String)> = outcomes.keys().cloned().collect();
        let mut records: Vec<TestOutcomeRecord> = Vec::new();
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        for (pkg, test) in &keys {
            let shadowed = keys.iter().any(|(p, t)| {
                p == pkg
                    && t.len() > test.len()
                    && t.starts_with(test.as_str())
                    && t.as_bytes().get(test.len()) == Some(&b'/')
            });
            if shadowed {
                continue;
            }
            let (outcome, duration_ms) = outcomes[&(pkg.clone(), test.clone())];
            records.push(TestOutcomeRecord {
                test: go_test_id(pkg, test),
                outcome,
                duration_ms,
            });
            if outcome == Outcome::Failed {
                let raw = outputs
                    .get(&(pkg.clone(), test.clone()))
                    .cloned()
                    .unwrap_or_default();
                let message = raw
                    .lines()
                    .filter(|l| {
                        !l.starts_with("=== RUN")
                            && !l.starts_with("--- FAIL")
                            && !l.starts_with("=== PAUSE")
                            && !l.starts_with("=== CONT")
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                diagnostics.push(Diagnostic {
                    origin: Origin::Test,
                    kind: DiagKind::TestFailure,
                    test: Some(go_test_id(pkg, test)),
                    error_type: Some(test.clone()),
                    message: cap_message(if message.trim().is_empty() {
                        format!("{test} failed")
                    } else {
                        message
                    }),
                    site: None,
                    frames: Vec::new(),
                    raw_span: None,
                    evidence: structured_evidence(),
                });
            }
        }
        // Package failures with no test events: build/setup error.
        for pkg in &pkg_failed {
            if pkg_seen_test.contains(pkg) {
                continue;
            }
            let raw = pkg_outputs.get(pkg).cloned().unwrap_or_default();
            let tail: Vec<&str> = raw
                .lines()
                .rev()
                .take(40)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            diagnostics.push(Diagnostic {
                origin: Origin::Build,
                kind: DiagKind::CompileError,
                test: None,
                error_type: Some(pkg.clone()),
                message: cap_message(if tail.is_empty() {
                    format!("package {pkg} failed before any test ran")
                } else {
                    tail.join("\n")
                }),
                site: None,
                frames: Vec::new(),
                raw_span: None,
                evidence: structured_evidence(),
            });
        }

        let totals = TestTotals::from_outcomes(&records);
        let error_diagnostics = diagnostics
            .iter()
            .filter(|d| matches!(d.origin, Origin::Build | Origin::Lint | Origin::Collection))
            .count() as u32;
        let facts = ParsedFacts {
            failures: totals.failures(),
            error_diagnostics,
            tests_run: totals.executed(),
            incomplete,
        };
        let (candidate, agreement) = ExitPolicy::Junit.assess(ctx.exit, ctx.invocation, facts);
        let fallback = if saw_event {
            Evidence::Structured
        } else {
            Evidence::Heuristic
        };
        let min_evidence = min_evidence_of(&diagnostics, fallback);
        ParseResult {
            diagnostics,
            outcomes: records,
            totals,
            candidate_verdict: candidate,
            exit_agreement: agreement,
            min_evidence,
            doctests_complete: true,
            incomplete,
            warnings: Vec::new(),
            lint_warnings: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::{ManifestSnapshot, os};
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
