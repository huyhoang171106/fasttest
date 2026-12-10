//! nextest parser: JUnit via `--tool-config-file` (added to the
//! active profile by the bin adapter) parsed with the shared JUnit
//! parser; text fallback when the report is missing (build failure,
//! kill/timeout). Exit policy 0/4/100/101/102/105 (ADR-021).
//!
//! Runner retries are a failure signal, never a clean pass: a
//! testcase carrying `<flakyFailure>`/`<flakyError>` (nextest
//! `retries > 0`, `.config/nextest.toml`) or a text `FLAKY` line
//! makes the candidate verdict `PassedWithFlaky`, which exits 1 by
//! default and only 0 under `--flaky pass` (VAL-CORE-007, ADR-008).
//!
//! Doctests are never run by nextest: when `ctx.doctest_capable`
//! says the target has doctests, the parse reports
//! `doctests_complete: false` + `doctests_not_run`, so `verify`
//! can add the `cargo test --doc` phase and merge (VAL-ADAPT1-002).

use std::io::Read;

use crate::adapters::common::parse_human_rustc_errors;
use crate::adapters::junit::{JunitCtx, parse_junit};
use crate::adapters::{
    ExitPolicy, ParseCtx, ParseResult, ParsedFacts, TestOutcomeRecord, TestTotals, min_evidence_of,
    push_warning, read_stream_bounded, split_lines_lossy,
};
use crate::model::{Ecosystem, Evidence, Framework, InvocationKind, Outcome, TestId};

const POLICY: ExitPolicy = ExitPolicy::Nextest;

/// Parse one nextest stderr summary line:
/// `PASS [   0.005s] (1/2) probe tests::passes` /
/// `FAIL [   0.005s] (1/2) probe tests::passes` /
/// `FLAKY 2/2 [   0.005s] (2/2) probe tests::passes`.
/// Returns (crate, name, status_token). `FLAKY` is nextest's final
/// per-test line when retries hid a failure (VAL-CORE-007); `TRY n
/// FAIL`/`TRY n PASS` progress lines are not final and return `None`.
pub fn parse_nextest_progress_line(line: &str) -> Option<(String, String, &'static str)> {
    let t = line.trim_start();
    let status = if t.starts_with("PASS ") {
        "PASS"
    } else if t.starts_with("FAIL ") {
        "FAIL"
    } else if t.starts_with("SKIP ") {
        "SKIP"
    } else if t.starts_with("FLAKY ") {
        "FLAKY"
    } else {
        return None;
    };
    let tokens: Vec<&str> = t.split_whitespace().collect();
    // Find the `(n/m)` counter token; crate and name follow it.
    let counter = tokens
        .iter()
        .position(|tok| tok.starts_with('(') && tok.ends_with(')') && tok.contains('/'))?;
    let krate = *tokens.get(counter + 1)?;
    let name_parts = tokens.get(counter + 2..)?;
    if name_parts.is_empty() {
        return None;
    }
    Some((krate.to_owned(), name_parts.join(" "), status))
}

/// Parse nextest's `Summary [...] N tests run: X passed, Y failed,
/// Z skipped` line into (passed, failed, skipped) counts present.
pub fn parse_nextest_summary_skipped(text: &str) -> Option<u32> {
    for line in text.lines() {
        let t = line.trim_start();
        if !t.starts_with("Summary") {
            continue;
        }
        if let Some(idx) = t.find(" skipped") {
            let num: String = t[..idx]
                .chars()
                .rev()
                .take_while(|c| c.is_ascii_digit())
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            if let Ok(n) = num.parse::<u32>() {
                return Some(n);
            }
        }
    }
    None
}

/// The nextest parser (JUnit-backed; text fallback on missing report).
#[derive(Debug, Default)]
pub struct NextestParser;

impl crate::adapters::Parser for NextestParser {
    fn framework(&self) -> Framework {
        Framework::Nextest
    }

    fn exit_policy(&self) -> ExitPolicy {
        POLICY
    }

    fn parse(&self, stdout: &mut dyn Read, stderr: &mut dyn Read, ctx: &ParseCtx) -> ParseResult {
        let (_out, out_over) = read_stream_bounded(stdout);
        let (err_bytes, err_over) = read_stream_bounded(stderr);
        let err_lines = split_lines_lossy(&err_bytes);
        let err_text: String = err_lines.iter().map(|(l, _, _)| format!("{l}\n")).collect();

        let mut warnings: Vec<String> = Vec::new();
        let mut incomplete = out_over || err_over;
        let mut outcomes: Vec<TestOutcomeRecord> = Vec::new();
        let mut diagnostics = Vec::new();
        let mut source = Evidence::Structured;
        let mut extra_skipped = 0u32;
        // Retried-then-passed testcases (VAL-CORE-007). Populated from
        // the JUnit `<flakyFailure>`/`<flakyError>` elements, or from
        // the text fallback's `FLAKY` lines when no report survives.
        let mut flaky = 0u32;

        let junit = ctx.artifacts.iter().find(|a| a.name.ends_with(".xml"));
        if let Some(art) = junit {
            let mut jctx = JunitCtx::new(Ecosystem::Rust);
            // SAFETY of lifetime: root is borrowed only for the call.
            jctx.root = &ctx.root;
            let res = parse_junit(&art.bytes, &jctx);
            outcomes = res.records;
            diagnostics = res.diagnostics;
            flaky = res.flaky;
            incomplete = incomplete || res.incomplete;
            if res.incomplete {
                push_warning(&mut warnings, "parse_error");
            }
            if res.nameless_ignored > 0 {
                push_warning(&mut warnings, "nameless_testcase_ignored");
            }
        } else {
            // Text fallback: no report (build failure, kill, timeout).
            source = Evidence::Parsed;
            push_warning(&mut warnings, "junit_missing_text_fallback");
            diagnostics.extend(parse_human_rustc_errors(&err_text, &ctx.root));
            for (line, _, _) in &err_lines {
                if let Some((krate, name, status)) = parse_nextest_progress_line(line) {
                    let outcome = match status {
                        // `FLAKY` is a retried-then-passed test: it
                        // counts as a pass in the outcomes and as a
                        // flaky signal for the exit policy.
                        "PASS" | "FLAKY" => Outcome::Passed,
                        "FAIL" => Outcome::Failed,
                        _ => Outcome::Skipped,
                    };
                    if status == "FLAKY" {
                        flaky += 1;
                    }
                    outcomes.push(TestOutcomeRecord {
                        test: TestId {
                            ecosystem: Ecosystem::Rust,
                            file: String::new(),
                            suite: vec![krate],
                            name,
                            params: String::new(),
                        },
                        outcome,
                        duration_ms: None,
                    });
                }
            }
            if let Some(skipped) = parse_nextest_summary_skipped(&err_text) {
                let have = outcomes
                    .iter()
                    .filter(|o| o.outcome == Outcome::Skipped)
                    .count() as u32;
                extra_skipped = skipped.saturating_sub(have);
            }
        }

        let mut totals = TestTotals {
            flaky,
            ..TestTotals::from_outcomes(&outcomes)
        };
        totals.skipped += extra_skipped;

        // Doctest gap: nextest never runs doctests.
        let mut doctests_complete = true;
        if ctx.invocation == InvocationKind::Test {
            let capable = ctx.doctest_capable.unwrap_or(false);
            doctests_complete = !capable;
            if !doctests_complete {
                push_warning(&mut warnings, "doctests_not_run");
            }
        }

        let facts = ParsedFacts {
            failures: totals.failures(),
            error_diagnostics: diagnostics
                .iter()
                .filter(|d| {
                    matches!(
                        d.origin,
                        crate::model::Origin::Build
                            | crate::model::Origin::Lint
                            | crate::model::Origin::Collection
                    )
                })
                .count() as u32,
            tests_run: totals.executed(),
            incomplete,
            flaky: totals.flaky,
        };
        let (candidate, agreement) = POLICY.assess(ctx.exit, ctx.invocation, facts);
        let min_evidence = min_evidence_of(&diagnostics, source);

        ParseResult {
            diagnostics,
            outcomes,
            totals,
            candidate_verdict: candidate,
            exit_agreement: agreement,
            min_evidence,
            doctests_complete,
            incomplete,
            warnings,
            lint_warnings: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::Parser;
    use std::io::Cursor;

    #[test]
    fn progress_lines() {
        let (k, n, s) =
            parse_nextest_progress_line("        PASS [   0.005s] (1/2) probe tests::passes")
                .unwrap_or_else(|| panic!("no parse"));
        assert_eq!(
            (k.as_str(), n.as_str(), s),
            ("probe", "tests::passes", "PASS")
        );
        assert!(parse_nextest_progress_line("    Starting 2 tests").is_none());
        let skipped = parse_nextest_summary_skipped(
            "     Summary [   0.005s] 2 tests run: 2 passed, 1 skipped\n",
        );
        assert_eq!(skipped, Some(1));
    }

    /// VAL-CORE-007: nextest's final per-test `FLAKY` line is a retried
    /// pass, and the intermediate `TRY n FAIL`/`TRY n PASS` progress
    /// lines are not final outcomes.
    #[test]
    fn flaky_line_is_final_and_try_lines_ignored() {
        let (k, n, s) = parse_nextest_progress_line(
            "   FLAKY 2/2 [   0.005s] (2/2) flakyprobe tests::flakes_then_passes",
        )
        .unwrap_or_else(|| panic!("no parse"));
        assert_eq!(
            (k.as_str(), n.as_str(), s),
            ("flakyprobe", "tests::flakes_then_passes", "FLAKY")
        );
        assert!(
            parse_nextest_progress_line(
                "  TRY 1 FAIL [   0.005s] (───) flakyprobe tests::flakes_then_passes"
            )
            .is_none(),
            "TRY lines are not final"
        );
        assert!(
            parse_nextest_progress_line(
                "  TRY 2 PASS [   0.005s] (2/2) flakyprobe tests::flakes_then_passes"
            )
            .is_none()
        );
    }

    /// VAL-CORE-007 text fallback: with no JUnit artifact, the `FLAKY`
    /// line still maps the run to `PassedWithFlaky` (a clean exit with
    /// hidden retries is never `Passed`).
    #[test]
    fn text_fallback_flaky_line_is_not_a_clean_pass() {
        let stderr = b"        PASS [   0.004s] (1/2) probe tests::plain\n\
  TRY 1 FAIL [   0.005s] (---) probe tests::flaky\n\
  TRY 2 PASS [   0.005s] (2/2) probe tests::flaky\n\
     Summary [   0.012s] 2 tests run: 2 passed (1 flaky), 0 skipped\n\
   FLAKY 2/2 [   0.005s] (2/2) probe tests::flaky\n";
        let ctx = ParseCtx::new(crate::adapters::ExitInfo::Code(0), InvocationKind::Test);
        let mut so = Cursor::new(Vec::new());
        let mut se = Cursor::new(stderr.to_vec());
        let r = NextestParser.parse(&mut so, &mut se, &ctx);
        assert_eq!(r.totals.flaky, 1, "one flaky testcase: {:?}", r.totals);
        assert_eq!(r.totals.passed, 2, "the retried test counts as passed");
        assert_eq!(
            r.candidate_verdict,
            crate::model::Verdict::PassedWithFlaky,
            "text fallback must not report a clean Passed"
        );
        assert!(
            r.warnings
                .iter()
                .any(|w| w == "junit_missing_text_fallback")
        );
    }
}
