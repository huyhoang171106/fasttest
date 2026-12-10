//! Jest parser (VAL-ADAPT2-001): `--json --outputFile` report.
//! Live-verified on jest 29.7.0: the JSON shape is the same
//! Jest-like report vitest emits (`testResults[].assertionResults[]`
//! with `ancestorTitles`/`fullName`/`status`/`failureMessages`,
//! `numTotalTests`, suite-level failures as empty
//! `assertionResults` with `status: failed`), so the structured
//! half delegates to the shared vitest report reader. Differences
//! handled here:
//! - Zero tests: exit 1 with `numTotalTests: 0`, `success: true`
//!   -> `NoTests` (same override as vitest).
//! - No JSON artifact (timeout kill before the report flush, or
//!   a user `--reporters` collision): jest's default-reporter
//!   text on stderr (`FAIL <file>` headers + `● suite › title`
//!   lines) supplies failed ids at `parsed` evidence.

use std::io::Read;

use crate::adapters::common::parsed_evidence;
use crate::adapters::{
    ExitInfo, ExitPolicy, ParseCtx, ParseResult, ParsedFacts, TestOutcomeRecord, TestTotals,
    cap_message, min_evidence_of, push_warning, read_stream_bounded, split_lines_lossy,
    stderr_tail, synthesize_contradictions,
};
use crate::model::{
    DiagKind, Diagnostic, Ecosystem, Evidence, ExitAgreement, Framework, Origin, Outcome, TestId,
    Verdict,
};

/// The jest parser.
#[derive(Debug, Default)]
pub struct JestParser;

impl crate::adapters::Parser for JestParser {
    fn framework(&self) -> Framework {
        Framework::Jest
    }

    fn exit_policy(&self) -> ExitPolicy {
        ExitPolicy::Vitest
    }

    fn parse(&self, stdout: &mut dyn Read, stderr: &mut dyn Read, ctx: &ParseCtx) -> ParseResult {
        let (out_bytes, out_over) = read_stream_bounded(stdout);
        let (err_bytes, err_over) = read_stream_bounded(stderr);
        let out_lines = split_lines_lossy(&out_bytes);
        let err_lines = split_lines_lossy(&err_bytes);

        let mut warnings: Vec<String> = Vec::new();
        let mut incomplete = out_over || err_over;
        let mut outcomes: Vec<TestOutcomeRecord> = Vec::new();
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        let mut source = Evidence::Structured;
        let mut zero_tests = false;

        // P5 reporter plugin (ADR-017): JSONL with a `hello` record
        // supplies streaming per-test events + exact ids; without
        // hello we fall back to the JSON/default-reporter path.
        let plugin_records = crate::adapters::plugin_artifact(&ctx.artifacts)
            .and_then(|a| crate::adapters::plugin_jsonl_records(&a.bytes));
        let json_art = ctx
            .artifacts
            .iter()
            .find(|a| a.name.ends_with(".json") && !a.bytes.is_empty());
        let mut parsed_json = false;
        if let Some(records) = &plugin_records {
            parsed_json = true;
            crate::adapters::vitest::parse_plugin_events(
                records,
                &ctx.root,
                &mut outcomes,
                &mut diagnostics,
            );
            zero_tests =
                outcomes.is_empty() && !diagnostics.iter().any(|d| d.origin == Origin::Collection);
        } else if let Some(art) = json_art {
            match serde_json::from_slice::<serde_json::Value>(&art.bytes) {
                Ok(v) => {
                    parsed_json = true;
                    crate::adapters::vitest::parse_json_report(
                        &v,
                        &ctx.root,
                        &mut outcomes,
                        &mut diagnostics,
                    );
                    let total = v
                        .get("numTotalTests")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0);
                    let failed_suites = v
                        .get("numFailedTestSuites")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0);
                    zero_tests = total == 0
                        && failed_suites == 0
                        && !diagnostics.iter().any(|d| d.origin == Origin::Collection);
                }
                Err(e) => {
                    incomplete = true;
                    push_warning(&mut warnings, "parse_error");
                    diagnostics.push(Diagnostic {
                        origin: Origin::Harness,
                        kind: DiagKind::ParseError,
                        test: None,
                        error_type: Some("jest_json_parse_error".to_owned()),
                        message: cap_message(format!("jest json parse_error: {e}")),
                        site: None,
                        frames: Vec::new(),
                        raw_span: None,
                        evidence: parsed_evidence(),
                    });
                }
            }
        }
        if !parsed_json {
            source = Evidence::Parsed;
            if json_art.is_none() {
                push_warning(&mut warnings, "artifact_missing_text_fallback");
            }
            jest_text_fallback(&out_lines, &err_lines, &mut outcomes, &mut diagnostics);
        }

        let totals = TestTotals::from_outcomes(&outcomes);
        let error_diagnostics = diagnostics
            .iter()
            .filter(|d| matches!(d.origin, Origin::Build | Origin::Lint | Origin::Collection))
            .count() as u32;
        let facts = ParsedFacts {
            failures: totals.failures(),
            error_diagnostics,
            tests_run: totals.executed(),
            incomplete,
            flaky: totals.flaky,
        };
        let (mut candidate, mut agreement) =
            ExitPolicy::Vitest.assess(ctx.exit, ctx.invocation, facts);
        if zero_tests && !incomplete && matches!(ctx.exit, ExitInfo::Code(0 | 1)) {
            candidate = Verdict::NoTests;
            agreement = ExitAgreement::Agrees;
        }
        let min_evidence = if source == Evidence::Structured {
            min_evidence_of(&diagnostics, Evidence::Structured)
        } else {
            min_evidence_of(&diagnostics, Evidence::Parsed)
        };
        let mut result = ParseResult {
            diagnostics,
            outcomes,
            totals,
            candidate_verdict: candidate,
            exit_agreement: agreement,
            min_evidence,
            doctests_complete: true,
            incomplete,
            warnings,
            lint_warnings: 0,
        };
        synthesize_contradictions(&mut result, &stderr_tail(&err_bytes, 8192));
        result
    }
}

/// Jest default-reporter text: `FAIL <file>` section headers on
/// stderr followed by indented `● <suite> › <title>` failure
/// lines (and `● Console` noise to skip). Passed tests are not
/// individually attributable from this stream.
fn jest_text_fallback(
    out_lines: &[(String, u64, u64)],
    err_lines: &[(String, u64, u64)],
    outcomes: &mut Vec<TestOutcomeRecord>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let mut file = String::new();
    for (line, _, _) in err_lines.iter().chain(out_lines.iter()) {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("FAIL ") {
            file = rest.trim().to_owned();
            continue;
        }
        let Some(rest) = t.strip_prefix('●') else {
            continue;
        };
        let rest = rest.trim();
        if rest.is_empty() || rest.starts_with("Console") {
            continue;
        }
        // `suite › title` (jest uses › U+203A); a bare title has
        // no separator.
        let parts: Vec<&str> = rest.split(" › ").collect();
        let (suite, name) = if parts.len() > 1 {
            (
                parts[..parts.len() - 1]
                    .iter()
                    .map(|s| s.trim().to_owned())
                    .collect::<Vec<_>>(),
                parts[parts.len() - 1].trim().to_owned(),
            )
        } else {
            (Vec::new(), rest.to_owned())
        };
        if name.is_empty() {
            continue;
        }
        let test = TestId {
            ecosystem: Ecosystem::Js,
            file: file.clone(),
            suite,
            name,
            params: String::new(),
        };
        outcomes.push(TestOutcomeRecord {
            test: test.clone(),
            outcome: Outcome::Failed,
            duration_ms: None,
        });
        diagnostics.push(Diagnostic {
            origin: Origin::Test,
            kind: DiagKind::TestFailure,
            test: Some(test),
            error_type: None,
            message: cap_message(format!("FAIL {file} ● {rest}")),
            site: None,
            frames: Vec::new(),
            raw_span: None,
            evidence: parsed_evidence(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::Parser as _;
    use crate::model::InvocationKind;
    use std::io::Cursor;

    #[test]
    fn text_fallback_fail_headers() {
        let p = JestParser;
        let stderr =
            "FAIL src/math.test.js\n  ● math › fails 401\n    expect(received).toBe(expected)\n";
        let mut so = Cursor::new(Vec::new());
        let mut se = Cursor::new(stderr.as_bytes().to_vec());
        let ctx = crate::adapters::ParseCtx::new(ExitInfo::Code(1), InvocationKind::Test);
        let r = p.parse(&mut so, &mut se, &ctx);
        assert_eq!(r.totals.failed, 1);
        assert_eq!(r.outcomes[0].test.file, "src/math.test.js");
        assert_eq!(r.outcomes[0].test.name, "fails 401");
        assert_eq!(r.min_evidence, Evidence::Parsed);
    }
}
