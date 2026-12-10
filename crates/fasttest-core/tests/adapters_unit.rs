//! Unit tests for adapter exit policies, shared-JUnit edge cases,
//! doctest-phase merge, and parser fuzz smoke (VAL-ADAPT1-002/008).

use std::io::Cursor;

use fasttest_core::adapters::cargo::CargoParser;
use fasttest_core::adapters::clippy::ClippyParser;
use fasttest_core::adapters::igl::IglParser;
use fasttest_core::adapters::junit::{JunitCtx, parse_junit};
use fasttest_core::adapters::nextest::NextestParser;
use fasttest_core::{
    ArtifactInput, Contradiction, DiagKind, Ecosystem, ExitAgreement, ExitInfo, ExitPolicy,
    InvocationKind, Origin, ParseCtx, ParsedFacts, Parser, Verdict, merge_doctest_results,
};

fn assess(
    policy: ExitPolicy,
    code: i32,
    inv: InvocationKind,
    facts: ParsedFacts,
) -> (Verdict, ExitAgreement) {
    policy.assess(ExitInfo::Code(code), inv, facts)
}

fn facts(failures: u32, diags: u32, run: u32) -> ParsedFacts {
    ParsedFacts {
        failures,
        error_diagnostics: diags,
        tests_run: run,
        incomplete: false,
        flaky: 0,
    }
}

#[test]
fn nextest_exit_policy_table() {
    use ExitPolicy::Nextest;
    let t = InvocationKind::Test;
    assert_eq!(assess(Nextest, 0, t, facts(0, 0, 3)).0, Verdict::Passed);
    assert_eq!(assess(Nextest, 4, t, facts(0, 0, 0)).0, Verdict::NoTests);
    assert_eq!(assess(Nextest, 100, t, facts(2, 0, 5)).0, Verdict::Failed);
    assert_eq!(assess(Nextest, 101, t, facts(0, 1, 0)).0, Verdict::Failed);
    assert_eq!(
        assess(Nextest, 102, t, facts(0, 0, 0)).0,
        Verdict::InfraError
    );
    assert_eq!(
        assess(Nextest, 105, t, facts(0, 0, 0)).0,
        Verdict::Interrupted
    );
    // Exit 0 but failures parsed: contradiction, never a pass.
    let (v, a) = assess(Nextest, 0, t, facts(1, 0, 3));
    assert_eq!(v, Verdict::Failed);
    assert!(matches!(a, ExitAgreement::Contradicts(_)));
    // Exit 100 with nothing parsed: contradiction (nonzero w/o failures).
    let (v, a) = assess(Nextest, 100, t, facts(0, 0, 0));
    assert_eq!(v, Verdict::Failed);
    assert!(matches!(a, ExitAgreement::Contradicts(_)));
}

#[test]
fn pyjs_generic_exit_policy_table() {
    use ExitPolicy::{Generic, Pytest, Tsc, Vitest};
    let t = InvocationKind::Test;
    let b = InvocationKind::Build;
    // pytest: 0/1/2/5 mapped; 3/4 are internal/usage (pytest 9).
    assert_eq!(assess(Pytest, 0, t, facts(0, 0, 3)).0, Verdict::Passed);
    assert_eq!(assess(Pytest, 1, t, facts(1, 0, 3)).0, Verdict::Failed);
    assert_eq!(assess(Pytest, 2, t, facts(0, 1, 0)).0, Verdict::Interrupted);
    assert_eq!(assess(Pytest, 5, t, facts(0, 0, 0)).0, Verdict::NoTests);
    assert_eq!(assess(Pytest, 4, t, facts(0, 0, 0)).0, Verdict::InfraError);
    assert_eq!(assess(Pytest, 3, t, facts(0, 0, 0)).0, Verdict::InfraError);
    // vitest: 1 is failure (collection included); zero-test JSON
    // is remapped to NoTests by the parser, not the policy.
    assert_eq!(assess(Vitest, 0, t, facts(0, 0, 4)).0, Verdict::Passed);
    assert_eq!(assess(Vitest, 1, t, facts(1, 0, 4)).0, Verdict::Failed);
    assert_eq!(assess(Vitest, 1, t, facts(0, 1, 0)).0, Verdict::Failed);
    // tsc: 1 (options) and 2 (diagnostics) both fail with diags.
    assert_eq!(assess(Tsc, 0, b, facts(0, 0, 0)).0, Verdict::Passed);
    assert_eq!(assess(Tsc, 2, b, facts(0, 3, 0)).0, Verdict::Failed);
    assert_eq!(assess(Tsc, 1, b, facts(0, 1, 0)).0, Verdict::Failed);
    let (v, a) = assess(Tsc, 2, b, facts(0, 0, 0));
    assert_eq!(v, Verdict::Failed);
    assert!(matches!(a, ExitAgreement::Contradicts(_)));
    // Generic: any nonzero fails; zero passes at policy level
    // (heuristic evidence + Wrap scope make derive exit 7).
    assert_eq!(assess(Generic, 0, b, facts(0, 0, 0)).0, Verdict::Passed);
    assert_eq!(assess(Generic, 9, b, facts(0, 0, 0)).0, Verdict::Failed);
}

#[test]
fn cargo_and_igl_exit_policy_table() {
    let t = InvocationKind::Test;
    let b = InvocationKind::Build;
    assert_eq!(
        assess(ExitPolicy::Cargo, 101, t, facts(1, 0, 3)).0,
        Verdict::Failed
    );
    assert_eq!(
        assess(ExitPolicy::Cargo, 101, b, facts(0, 1, 0)).0,
        Verdict::Failed
    );
    assert_eq!(
        assess(ExitPolicy::Cargo, 0, t, facts(0, 0, 0)).0,
        Verdict::NoTests
    );
    // igl: test failure 101, compile failure 1 (both captured live).
    assert_eq!(
        assess(ExitPolicy::Igl, 101, t, facts(1, 0, 3)).0,
        Verdict::Failed
    );
    assert_eq!(
        assess(ExitPolicy::Igl, 1, b, facts(0, 1, 0)).0,
        Verdict::Failed
    );
    assert_eq!(
        assess(ExitPolicy::Igl, 0, t, facts(0, 0, 2)).0,
        Verdict::Passed
    );
}

#[test]
fn supervisor_outcomes_override_codes() {
    let f = facts(0, 0, 0);
    assert_eq!(
        ExitPolicy::Cargo
            .assess(ExitInfo::TimedOut, InvocationKind::Test, f)
            .0,
        Verdict::Timeout
    );
    assert_eq!(
        ExitPolicy::Cargo
            .assess(ExitInfo::Cancelled, InvocationKind::Test, f)
            .0,
        Verdict::Interrupted
    );
    let (v, a) = ExitPolicy::Cargo.assess(ExitInfo::Signal(9), InvocationKind::Test, f);
    assert_eq!(v, Verdict::Failed);
    assert!(matches!(
        a,
        ExitAgreement::Contradicts(fasttest_core::Contradiction::KilledByUnsentSignal {
            signal: 9
        })
    ));
    // Truncated parse + exit 0 must never pass.
    let mut f2 = facts(0, 0, 3);
    f2.incomplete = true;
    assert_eq!(
        ExitPolicy::Cargo
            .assess(ExitInfo::Code(0), InvocationKind::Test, f2)
            .0,
        Verdict::Unparsed
    );
}

#[test]
fn junit_parametrized_nameless_and_truncated() {
    let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites tests="4">
  <testsuite name="tests.test_x">
    <testcase name="test_one[case-1]" classname="tests.test_x"/>
    <testcase name="test_one[case-2]" classname="tests.test_x"/>
    <testcase classname="tests.test_x"/>
    <testcase name="test_two" classname="tests.test_x"><failure message="boom &apos;x&apos;" type="AssertionError">expected 1 got 2</failure></testcase>
    <testcase name="test_three" classname="tests.test_x"><skipped/></testcase>
  </testsuite>
</testsuites>"#;
    let res = parse_junit(xml, &JunitCtx::new(Ecosystem::Python));
    assert!(!res.incomplete);
    assert_eq!(res.nameless_ignored, 1);
    assert_eq!(res.records.len(), 4);
    // Parametrized ids stay distinct via params.
    assert_eq!(res.records[0].test.name, "test_one");
    assert_eq!(res.records[0].test.params, "case-1");
    assert_eq!(res.records[1].test.params, "case-2");
    assert_ne!(res.records[0].test, res.records[1].test);
    assert_eq!(res.diagnostics.len(), 1);
    assert_eq!(res.diagnostics[0].message, "expected 1 got 2");

    // Truncated mid-case: prefix cases retained + parse_error diag.
    let cut = &xml[..xml.len() - 60];
    let res2 = parse_junit(cut, &JunitCtx::new(Ecosystem::Python));
    assert!(res2.incomplete);
    assert!(!res2.records.is_empty());
    assert!(
        res2.diagnostics
            .iter()
            .any(|d| d.error_type.as_deref() == Some("junit_parse_error")),
        "parse_error diagnostic present"
    );
    assert!(
        res2.diagnostics
            .last()
            .is_some_and(|d| d.message.contains("byte "))
    );
}

/// Regression (scrutiny round 1, VAL-ADAPT1-008): EOF with unclosed
/// `testsuites`/`testsuite`/`testcase` must set `incomplete`, emit a
/// `parse_error` diagnostic, and never count a still-open testcase
/// as Passed (or by any outcome). Declared counts in a well-closed
/// document must also be cross-checked against parsed records.
#[test]
fn junit_truncated_mid_testcase_never_passed() {
    // Truncated mid-testcase: open case dropped, completed prefix kept.
    let xml = br#"<testsuites tests="2"><testsuite name="s" tests="2"><testcase name="done" classname="s"/><testcase name="open_case" classname="s">"#;
    let res = parse_junit(xml, &JunitCtx::new(Ecosystem::Rust));
    assert!(res.incomplete, "unclosed roots at EOF must be incomplete");
    assert_eq!(res.records.len(), 1, "only the completed case is kept");
    assert_eq!(res.records[0].test.name, "done");
    assert!(
        !res.records.iter().any(|r| r.test.name == "open_case"),
        "still-open testcase must not be counted (never Passed)"
    );
    assert!(
        res.diagnostics
            .iter()
            .any(|d| d.error_type.as_deref() == Some("junit_parse_error")
                && d.kind == fasttest_core::DiagKind::ParseError),
        "parse_error diagnostic present: {:?}",
        res.diagnostics
    );

    // Truncated inside a failure child: open case dropped entirely,
    // not counted as Passed or Failed.
    let xml = br#"<testsuites><testsuite name="s"><testcase name="done" classname="s"/><testcase name="open_fail" classname="s"><failure message="boom">trace"#;
    let res = parse_junit(xml, &JunitCtx::new(Ecosystem::Rust));
    assert!(res.incomplete);
    assert_eq!(res.records.len(), 1);
    assert!(!res.records.iter().any(|r| r.test.name == "open_fail"));

    // Truncated after a completed case but before suites close:
    // prefix case retained, still incomplete + parse_error.
    let xml = br#"<testsuites tests="2"><testsuite name="s" tests="2"><testcase name="done" classname="s"/>"#;
    let res = parse_junit(xml, &JunitCtx::new(Ecosystem::Rust));
    assert!(res.incomplete, "unclosed testsuites/testsuite at EOF");
    assert_eq!(res.records.len(), 1);
    assert_eq!(res.records[0].test.name, "done");
    assert!(
        res.diagnostics
            .iter()
            .any(|d| d.error_type.as_deref() == Some("junit_parse_error"))
    );

    // Well-closed but declared counts disagree with parsed records:
    // incomplete + parse_error (declared total and failure count).
    let xml = br#"<testsuites tests="3" failures="1"><testsuite name="s" tests="3" failures="1"><testcase name="a" classname="s"/></testsuite></testsuites>"#;
    let res = parse_junit(xml, &JunitCtx::new(Ecosystem::Rust));
    assert!(res.incomplete, "declared/parsed count mismatch");
    assert_eq!(res.records.len(), 1);
    assert!(
        res.diagnostics
            .iter()
            .any(|d| d.error_type.as_deref() == Some("junit_parse_error")
                && d.kind == fasttest_core::DiagKind::ParseError),
        "count mismatch yields parse_error diagnostic"
    );

    // Well-closed with matching declared counts stays complete.
    let xml = br#"<testsuites tests="1" failures="0"><testsuite name="s" tests="1" failures="0"><testcase name="a" classname="s"/></testsuite></testsuites>"#;
    let res = parse_junit(xml, &JunitCtx::new(Ecosystem::Rust));
    assert!(!res.incomplete);
    assert_eq!(res.records.len(), 1);

    // Through the nextest Parser entry point (exit 0): the open case
    // is not counted and the verdict is never Passed.
    let mut ctx = ParseCtx::new(ExitInfo::Code(0), InvocationKind::Test);
    ctx.artifacts = vec![ArtifactInput {
        name: "junit.xml".to_owned(),
        bytes: br#"<testsuites tests="2"><testsuite name="s" tests="2"><testcase name="done" classname="s"/><testcase name="open_case" classname="s">"#.to_vec(),
    }];
    let mut so = Cursor::new(Vec::new());
    let mut se = Cursor::new(Vec::new());
    let r = NextestParser.parse(&mut so, &mut se, &ctx);
    assert!(r.incomplete);
    assert_eq!(r.totals.passed, 1);
    assert_ne!(r.candidate_verdict, Verdict::Passed);
    assert!(r.warnings.iter().any(|w| w == "parse_error"));
}

#[test]
fn junit_suite_level_error_is_collection() {
    let xml = br#"<testsuites><testsuite name="s"><error message="import boom" type="ImportError">trace</error></testsuite></testsuites>"#;
    let res = parse_junit(xml, &JunitCtx::new(Ecosystem::Python));
    assert_eq!(res.diagnostics.len(), 1);
    assert_eq!(res.diagnostics[0].origin, fasttest_core::Origin::Collection);
}

/// VAL-CORE-007 regression (false-green stop rule): the shared JUnit
/// parser used to ignore `<flakyFailure>`/`<flakyError>`, so a nextest
/// run with `retries = 1` that hid a failure reported a verified
/// `Passed`. The retry element is now a retried-then-passed signal
/// (`JunitOutcome::flaky`), counted as a `Passed` record but never as
/// a failure diagnostic, so the exit policy yields `PassedWithFlaky`.
#[test]
fn junit_flaky_failure_is_retried_then_passed() {
    // Shape captured from nextest 0.9.152 with `.config/nextest.toml`
    // `retries = 1` (tests/fixtures/nextest/flaky/artifacts/junit.xml),
    // trimmed to the elements that matter here.
    let xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<testsuites name="nextest-run" tests="2" skipped="0" failures="0" errors="0">
  <testsuite name="probe" tests="2" skipped="0" errors="0" failures="0">
    <testcase name="tests::plain_pass" classname="probe"/>
    <testcase name="tests::flaky" classname="probe">
      <flakyFailure message="panicked" type="test failure with exit code 101">boom
        <system-out>attempt 1 output</system-out>
        <system-err>attempt 1 stderr</system-err>
      </flakyFailure>
    </testcase>
  </testsuite>
</testsuites>"#;
    let res = parse_junit(xml, &JunitCtx::new(Ecosystem::Rust));
    assert!(!res.incomplete, "a well-formed retry document is complete");
    assert_eq!(res.flaky, 1, "the flaky testcase is counted");
    assert_eq!(res.records.len(), 2);
    assert!(
        res.records
            .iter()
            .all(|r| r.outcome == fasttest_core::Outcome::Passed),
        "a retried-then-passed case is a pass outcome: {:?}",
        res.records
    );
    assert!(
        res.diagnostics.is_empty(),
        "a hidden failure is not a failure diagnostic: {:?}",
        res.diagnostics
    );

    // `<flakyError>` (an errored earlier attempt) is the same signal.
    let xml = br#"<testsuites tests="1"><testsuite name="p" tests="1"><testcase name="tests::flaky_err" classname="p"><flakyError message="killed" type="test error with exit code 101">trace</flakyError></testcase></testsuite></testsuites>"#;
    let res = parse_junit(xml, &JunitCtx::new(Ecosystem::Rust));
    assert_eq!(res.flaky, 1);
    assert!(res.diagnostics.is_empty());

    // Self-closing retry element still marks the case flaky.
    let xml = br#"<testsuites tests="1"><testsuite name="p" tests="1"><testcase name="t" classname="p"><flakyFailure/></testcase></testsuite></testsuites>"#;
    let res = parse_junit(xml, &JunitCtx::new(Ecosystem::Rust));
    assert_eq!(res.flaky, 1);

    // `<rerunFailure>` follows a real `<failure>` (still failing): it
    // is not a hidden failure and must not be counted flaky.
    let xml = br#"<testsuites tests="1" failures="1"><testsuite name="p" tests="1" failures="1"><testcase name="t" classname="p"><failure message="boom">boom</failure><rerunFailure message="boom">boom</rerunFailure></testcase></testsuite></testsuites>"#;
    let res = parse_junit(xml, &JunitCtx::new(Ecosystem::Rust));
    assert_eq!(res.flaky, 0, "a failing test is not flaky");
    assert_eq!(res.records[0].outcome, fasttest_core::Outcome::Failed);

    // Through the nextest Parser entry point (exit 0): the candidate
    // verdict is `PassedWithFlaky` and the totals carry `flaky: 1`.
    let mut ctx = ParseCtx::new(ExitInfo::Code(0), InvocationKind::Test);
    ctx.artifacts = vec![ArtifactInput {
        name: "junit.xml".to_owned(),
        bytes: br#"<testsuites name="nextest-run" tests="2" skipped="0" failures="0" errors="0"><testsuite name="probe" tests="2" skipped="0" errors="0" failures="0"><testcase name="tests::plain_pass" classname="probe"/><testcase name="tests::flaky" classname="probe"><flakyFailure message="panicked" type="test failure with exit code 101">boom</flakyFailure></testcase></testsuite></testsuites>"#.to_vec(),
    }];
    let mut so = Cursor::new(Vec::new());
    let mut se = Cursor::new(Vec::new());
    let r = NextestParser.parse(&mut so, &mut se, &ctx);
    assert_eq!(r.totals.flaky, 1, "one retried-then-passed testcase");
    assert_eq!(r.totals.passed, 2);
    assert_eq!(r.candidate_verdict, Verdict::PassedWithFlaky);
    assert_eq!(r.exit_agreement, ExitAgreement::Agrees);
}

/// VAL-CORE-007: a clean exit with a retry-hidden failure never maps
/// to `Passed`, and the flaky row is reachable through `assess`.
#[test]
fn flaky_facts_assess_to_passed_with_flaky() {
    use fasttest_core::ParsedFacts;
    let t = InvocationKind::Test;
    let flaky = ParsedFacts {
        flaky: 1,
        tests_run: 3,
        ..ParsedFacts::default()
    };
    let (v, a) = assess(ExitPolicy::Nextest, 0, t, flaky);
    assert_eq!(v, Verdict::PassedWithFlaky);
    assert_eq!(a, ExitAgreement::Agrees);
    // Non-test invocations (build/lint) are unaffected.
    assert_eq!(
        assess(ExitPolicy::Nextest, 0, InvocationKind::Build, flaky).0,
        Verdict::Passed
    );
    // A real failure still wins over flakiness.
    let both = ParsedFacts {
        flaky: 1,
        failures: 1,
        tests_run: 3,
        ..ParsedFacts::default()
    };
    assert_eq!(assess(ExitPolicy::Nextest, 0, t, both).0, Verdict::Failed);
    // A timeout still wins over flakiness.
    assert_eq!(
        ExitPolicy::Nextest.assess(ExitInfo::TimedOut, t, flaky).0,
        Verdict::Timeout
    );
}

#[test]
fn merge_doctest_phase() {
    // Primary (nextest-style) passed but doctests gap; doctest phase passes.
    let mut so = Cursor::new(Vec::new());
    let mut se = Cursor::new(Vec::new());
    let primary_parser = NextestParser;
    let mut ctx = ParseCtx::new(ExitInfo::Code(0), InvocationKind::Test);
    ctx.doctest_capable = Some(true);
    ctx.artifacts = vec![ArtifactInput {
        name: "junit.xml".to_owned(),
        bytes: br#"<testsuites><testsuite name="probe"><testcase name="tests::a" classname="probe"/></testsuite></testsuites>"#.to_vec(),
    }];
    let primary = primary_parser.parse(&mut so, &mut se, &ctx);
    assert!(!primary.doctests_complete);
    assert!(primary.warnings.iter().any(|w| w == "doctests_not_run"));

    // Doctest phase via cargo parser on a doctest-only capture.
    let doctest_out = br#"
running 1 test
test src/lib.rs - documented (line 5) ... ok

test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s
"#
    .to_vec();
    let cargo = CargoParser;
    let dctx = ParseCtx::new(ExitInfo::Code(0), InvocationKind::Test);
    let mut so2 = Cursor::new(doctest_out);
    let mut se2 = Cursor::new(Vec::new());
    let doctest = cargo.parse(&mut so2, &mut se2, &dctx);
    assert_eq!(doctest.totals.passed, 1);

    let merged = merge_doctest_results(primary, doctest);
    assert!(merged.doctests_complete);
    assert_eq!(merged.candidate_verdict, Verdict::Passed);
    assert_eq!(merged.totals.passed, 2);
    assert!(!merged.warnings.iter().any(|w| w == "doctests_not_run"));
}

#[test]
fn merge_doctest_failure_fails_overall() {
    let mut base = fasttest_core::ParseResult {
        diagnostics: Vec::new(),
        outcomes: Vec::new(),
        totals: fasttest_core::TestTotals {
            passed: 2,
            ..Default::default()
        },
        candidate_verdict: Verdict::Passed,
        exit_agreement: ExitAgreement::Agrees,
        min_evidence: fasttest_core::Evidence::Structured,
        doctests_complete: false,
        incomplete: false,
        warnings: vec!["doctests_not_run".to_owned()],
        lint_warnings: 0,
    };
    let doctest = fasttest_core::ParseResult {
        totals: fasttest_core::TestTotals {
            failed: 1,
            ..Default::default()
        },
        candidate_verdict: Verdict::Failed,
        ..base.clone()
    };
    base.outcomes.clear();
    let merged = merge_doctest_results(base, doctest);
    assert_eq!(merged.candidate_verdict, Verdict::Failed);
    assert_eq!(merged.totals.failed, 1);
}

/// VAL-CORE-007: the `verify` doctest phase merge must not launder a
/// retry-hidden failure back into a clean `Passed`. `merge_doctest_results`
/// used to overwrite any non-Failed candidate with `Passed`.
#[test]
fn merge_doctest_preserves_passed_with_flaky() {
    let mut base = fasttest_core::ParseResult {
        diagnostics: Vec::new(),
        outcomes: Vec::new(),
        totals: fasttest_core::TestTotals {
            passed: 2,
            flaky: 1,
            ..Default::default()
        },
        candidate_verdict: Verdict::PassedWithFlaky,
        exit_agreement: ExitAgreement::Agrees,
        min_evidence: fasttest_core::Evidence::Structured,
        doctests_complete: false,
        incomplete: false,
        warnings: vec!["doctests_not_run".to_owned()],
        lint_warnings: 0,
    };
    let doctest = fasttest_core::ParseResult {
        totals: fasttest_core::TestTotals {
            passed: 1,
            ..Default::default()
        },
        candidate_verdict: Verdict::Passed,
        ..base.clone()
    };
    base.outcomes.clear();
    let merged = merge_doctest_results(base, doctest);
    assert_eq!(
        merged.candidate_verdict,
        Verdict::PassedWithFlaky,
        "the doctest phase must not rescue a retry-hidden failure"
    );
    assert_eq!(merged.totals.flaky, 1);
    assert!(merged.doctests_complete);

    // Flakiness reported only on the doctest side also survives.
    let mut base2 = merged.clone();
    base2.candidate_verdict = Verdict::Passed;
    base2.totals.flaky = 0;
    let doctest2 = fasttest_core::ParseResult {
        totals: fasttest_core::TestTotals {
            passed: 1,
            flaky: 1,
            ..Default::default()
        },
        candidate_verdict: Verdict::PassedWithFlaky,
        ..base2.clone()
    };
    let merged2 = merge_doctest_results(base2, doctest2);
    assert_eq!(merged2.candidate_verdict, Verdict::PassedWithFlaky);
    assert_eq!(merged2.totals.flaky, 1);
}

/// Regression (P4 follow-up): the shared cargo parser never called
/// `synthesize_contradictions`, so a nonzero exit with no parsed
/// failures (malformed clippy/cargo output) reported a Contradicts
/// agreement with zero diagnostics, unlike the Tier-2 parsers.
/// Both the cargo Test path and the clippy Lint path (delegating to
/// the cargo parser) must emit the harness parse_error diagnostic
/// carrying the stderr tail.
#[test]
fn cargo_clippy_nonzero_without_failures_synthesizes_contradiction() {
    let stderr: &[u8] = b"fatal: something exploded\ntail-marker-line\n";
    // Cargo Test path: empty stdout, unparseable stderr, exit 101.
    let ctx = ParseCtx::new(ExitInfo::Code(101), InvocationKind::Test);
    let mut so = Cursor::new(Vec::new());
    let mut se = Cursor::new(stderr.to_vec());
    let res = CargoParser.parse(&mut so, &mut se, &ctx);
    assert_eq!(res.candidate_verdict, Verdict::Failed);
    assert!(matches!(
        res.exit_agreement,
        ExitAgreement::Contradicts(Contradiction::NonZeroExitWithoutParsedFailures)
    ));
    assert_eq!(res.totals.recorded(), 0);
    let synth = match res
        .diagnostics
        .iter()
        .find(|d| d.error_type.as_deref() == Some("nonzero_exit_without_parsed_failures"))
    {
        Some(d) => d,
        None => panic!("cargo nonzero-without-failures must synthesize a harness diagnostic"),
    };
    assert_eq!(synth.origin, Origin::Harness);
    assert_eq!(synth.kind, DiagKind::ParseError);
    assert!(
        synth.message.contains("tail-marker-line"),
        "synth diagnostic must carry the stderr tail: {}",
        synth.message
    );

    // Clippy Lint path (delegates to the cargo parser): truncated
    // JSON on stdout, exit 101.
    let ctx = ParseCtx::new(ExitInfo::Code(101), InvocationKind::Lint);
    let mut so = Cursor::new(b"{\"reason\":\"compiler-message\",\"message\":{".to_vec());
    let mut se = Cursor::new(stderr.to_vec());
    let res = ClippyParser.parse(&mut so, &mut se, &ctx);
    assert_eq!(res.candidate_verdict, Verdict::Failed);
    assert!(matches!(
        res.exit_agreement,
        ExitAgreement::Contradicts(Contradiction::NonZeroExitWithoutParsedFailures)
    ));
    let synth = match res
        .diagnostics
        .iter()
        .find(|d| d.error_type.as_deref() == Some("nonzero_exit_without_parsed_failures"))
    {
        Some(d) => d,
        None => panic!("clippy nonzero-without-failures must synthesize a harness diagnostic"),
    };
    assert_eq!(synth.origin, Origin::Harness);
    assert_eq!(synth.kind, DiagKind::ParseError);
    assert!(synth.message.contains("tail-marker-line"));

    // Signal path through the same synthesis: killed by a signal
    // fasttest did not send gets a crash diagnostic.
    let ctx = ParseCtx::new(ExitInfo::Signal(9), InvocationKind::Test);
    let mut so = Cursor::new(Vec::new());
    let mut se = Cursor::new(stderr.to_vec());
    let res = CargoParser.parse(&mut so, &mut se, &ctx);
    assert!(matches!(
        res.exit_agreement,
        ExitAgreement::Contradicts(Contradiction::KilledByUnsentSignal { signal: 9 })
    ));
    let crash = match res
        .diagnostics
        .iter()
        .find(|d| d.error_type.as_deref() == Some("crash"))
    {
        Some(d) => d,
        None => panic!("signal kill must synthesize a crash diagnostic"),
    };
    assert_eq!(crash.origin, Origin::Crash);
    assert_eq!(crash.kind, DiagKind::Crash);
}

/// Unit coverage for the shared contradiction synthesizer the service
/// now runs for every parser (the end-to-end regression is
/// `cli_contract::defects::contradiction_group_for_every_runner`):
/// the runners that never called it themselves (pytest, vitest, tsc,
/// nextest, generic) must get the same synthetic group cargo and the
/// junit-family parsers always produced.
#[test]
fn every_runner_synthesizes_contradiction_groups() {
    use fasttest_core::adapters::generic::GenericParser;
    use fasttest_core::adapters::pytest::PytestParser;
    use fasttest_core::adapters::tsc::TscParser;
    use fasttest_core::adapters::vitest::VitestParser;

    // pytest: a crash before pytest can write a report (os._exit).
    let mut r = PytestParser.parse(
        &mut Cursor::new(Vec::new()),
        &mut Cursor::new(b"fatal thing exploded\n".to_vec()),
        &ParseCtx::new(ExitInfo::Code(1), InvocationKind::Test),
    );
    assert!(matches!(
        r.exit_agreement,
        ExitAgreement::Contradicts(Contradiction::NonZeroExitWithoutParsedFailures)
    ));
    fasttest_core::adapters::synthesize_contradictions(&mut r, "fatal thing exploded\n");
    let synth = must_diag(&r, "nonzero_exit_without_parsed_failures");
    assert_eq!(synth.origin, Origin::Harness);
    assert!(synth.message.contains("fatal thing exploded"));

    // vitest: exit 1 with a truncated JSON report and no parsed case.
    let mut r = VitestParser.parse(
        &mut Cursor::new(b"{not json".to_vec()),
        &mut Cursor::new(Vec::new()),
        &ParseCtx::new(ExitInfo::Code(1), InvocationKind::Test),
    );
    fasttest_core::adapters::synthesize_contradictions(&mut r, "");
    let synth = must_diag(&r, "nonzero_exit_without_parsed_failures");
    assert_eq!(synth.kind, DiagKind::ParseError);

    // tsc: exit 2 with nothing parseable.
    let mut r = TscParser.parse(
        &mut Cursor::new(b"<html>proxy error</html>\n".to_vec()),
        &mut Cursor::new(Vec::new()),
        &ParseCtx::new(ExitInfo::Code(2), InvocationKind::Build),
    );
    fasttest_core::adapters::synthesize_contradictions(&mut r, "");
    must_diag(&r, "nonzero_exit_without_parsed_failures");

    // generic/wrap: nonzero exit with no diagnostic line.
    let mut r = GenericParser.parse(
        &mut Cursor::new(Vec::new()),
        &mut Cursor::new(b"boom\n".to_vec()),
        &ParseCtx::new(ExitInfo::Code(3), InvocationKind::Build),
    );
    fasttest_core::adapters::synthesize_contradictions(&mut r, "boom\n");
    let synth = must_diag(&r, "nonzero_exit_without_parsed_failures");
    assert!(synth.message.contains("boom"));

    // nextest: an unsent-signal kill still yields the crash group.
    let mut r = NextestParser.parse(
        &mut Cursor::new(Vec::new()),
        &mut Cursor::new(b"killed\n".to_vec()),
        &ParseCtx::new(ExitInfo::Signal(11), InvocationKind::Test),
    );
    fasttest_core::adapters::synthesize_contradictions(&mut r, "killed\n");
    let crash = must_diag(&r, "crash");
    assert_eq!(crash.origin, Origin::Crash);
    assert!(crash.message.contains("possible OOM"));

    // Idempotent: a second pass adds nothing (the parsers that call
    // it themselves and the shared path cannot double-count).
    let before = r.diagnostics.len();
    fasttest_core::adapters::synthesize_contradictions(&mut r, "killed\n");
    assert_eq!(r.diagnostics.len(), before);
}

/// Generic/wrap already parses its own failure lines: a nonzero exit
/// with a parsed failure needs no synthetic group (it would
/// double-count the same failure in `groups_total`).
#[test]
fn synthesized_group_not_duplicated_when_parse_found_failures() {
    use fasttest_core::adapters::generic::GenericParser;
    let mut r = GenericParser.parse(
        &mut Cursor::new(Vec::new()),
        &mut Cursor::new(b"real.py:2: error: bad\n".to_vec()),
        &ParseCtx::new(ExitInfo::Code(1), InvocationKind::Build),
    );
    assert_eq!(r.diagnostics.len(), 1, "the parsed line is the failure");
    fasttest_core::adapters::synthesize_contradictions(&mut r, "real.py:2: error: bad\n");
    assert_eq!(
        r.diagnostics.len(),
        1,
        "no synthetic group when a failure was already parsed"
    );
}

fn must_diag<'a>(
    r: &'a fasttest_core::ParseResult,
    error_type: &str,
) -> &'a fasttest_core::Diagnostic {
    match r
        .diagnostics
        .iter()
        .find(|d| d.error_type.as_deref() == Some(error_type))
    {
        Some(d) => d,
        None => panic!(
            "missing synthetic {error_type:?} diagnostic; got {:?}",
            r.diagnostics
                .iter()
                .map(|d| d.error_type.clone())
                .collect::<Vec<_>>()
        ),
    }
}

/// Fuzz smoke: parsers never panic on arbitrary bytes (VAL-ADAPT1-008
/// release-gate style, deterministic pseudo-random inputs).
#[test]
fn parsers_never_panic_on_garbage() {
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let parsers: [&dyn Parser; 3] = [&CargoParser, &NextestParser, &IglParser];
    for i in 0..300u64 {
        let len = (next() % 4096) as usize;
        let mut buf = vec![0u8; len];
        for b in &mut buf {
            *b = (next() % 256) as u8;
        }
        // Bias some iterations toward structured prefixes.
        if i % 3 == 0 && len > 16 {
            let pfx = b"{\"reason\":\"test";
            buf[..pfx.len()].copy_from_slice(pfx);
        }
        if i % 5 == 0 && len > 18 {
            let pfx = b"<testsuites><test";
            buf[..pfx.len()].copy_from_slice(pfx);
        }
        for p in &parsers {
            let mut ctx = ParseCtx::new(ExitInfo::Code(101), InvocationKind::Test);
            ctx.artifacts = vec![ArtifactInput {
                name: "junit.xml".to_owned(),
                bytes: buf.clone(),
            }];
            let mut so = Cursor::new(buf.clone());
            let mut se = Cursor::new(buf.clone());
            let r = p.parse(&mut so, &mut se, &ctx);
            assert!(r.totals.recorded() as usize <= r.outcomes.len() + (r.totals.skipped as usize));
        }
        let res = parse_junit(&buf, &JunitCtx::new(Ecosystem::Rust));
        assert!(res.records.len() <= 250_000);
    }
}

/// pytest >= 9 subtests count in the JUnit `tests`/`failures` totals
/// with no `<testcase>` of their own. A clean pass with subtests was
/// reported `unparsed` (exit 5). The terminal summary's test-level
/// total must re-verify the document; a real loss must still fail.
#[test]
fn pytest_subtests_do_not_trip_the_junit_count_check() {
    use fasttest_core::adapters::pytest::PytestParser;
    let xml = br#"<?xml version="1.0" encoding="utf-8"?><testsuites name="pytest tests"><testsuite name="pytest" errors="0" failures="2" skipped="0" tests="5"><testcase classname="test_s" name="test_a" file="test_s.py" line="0"><failure message="assert 1 != 1">    def test_a(subtests):
&gt;               assert i != 1
E               assert 1 != 1

test_s.py:4: AssertionError</failure><failure message="contains 1 failed subtest">contains 1 failed subtest</failure></testcase><testcase classname="test_s" name="test_b" file="test_s.py" line="4" /></testsuite></testsuites>"#;
    let parse = |stdout: &str| {
        let mut ctx = ParseCtx::new(ExitInfo::Code(1), InvocationKind::Test);
        ctx.artifacts.push(ArtifactInput {
            name: "junit.xml".to_owned(),
            bytes: xml.to_vec(),
        });
        PytestParser.parse(
            &mut Cursor::new(stdout.as_bytes().to_vec()),
            &mut Cursor::new(Vec::new()),
            &ctx,
        )
    };
    let ok = parse(
        "SUBFAILED(i=1) test_s.py::test_a - assert 1 != 1\nFAILED test_s.py::test_a - contains 1 failed subtest\n===== 2 failed, 1 passed, 2 subtests passed in 0.01s =====\n",
    );
    assert!(!ok.incomplete, "subtest-inflated totals re-verified");
    assert!(ok.warnings.iter().all(|w| w != "parse_error"));
    let fail = ok
        .diagnostics
        .iter()
        .find(|d| d.kind == DiagKind::TestFailure)
        .unwrap_or_else(|| panic!("failure diag"));
    let site = fail.site.as_ref().unwrap_or_else(|| panic!("site"));
    assert_eq!((site.file.as_str(), site.line), ("test_s.py", 4));
    assert!(fail.message.contains("assert 1 != 1"), "{}", fail.message);

    // Terminal total disagrees (a testcase really was lost): stays
    // incomplete, never trusted whole.
    let lost = parse("===== 3 failed, 1 passed in 0.01s =====\n");
    assert!(lost.incomplete);
}

/// The pytest failure site is the crash frame (`helper.py:2`), not
/// the testcase's `def` line the JUnit `line` attribute names.
#[test]
fn pytest_site_is_the_crash_frame() {
    let xml = br#"<testsuite tests="1" failures="1"><testcase classname="test_e" name="test_raise" file="test_e.py" line="1"><failure message="TypeError">def test_raise():
&gt;       add(None, 1)

test_e.py:3:
_ _ _ _

    def add(a, b):
&gt;       return a - b
E       TypeError: unsupported operand type(s)

helper.py:2: TypeError</failure></testcase></testsuite>"#;
    let mut ctx = JunitCtx::new(Ecosystem::Python);
    ctx.line_zero_based = true;
    let res = parse_junit(xml, &ctx);
    let site = res.diagnostics[0]
        .site
        .as_ref()
        .unwrap_or_else(|| panic!("site"));
    assert_eq!((site.file.as_str(), site.line), ("helper.py", 2));
}
