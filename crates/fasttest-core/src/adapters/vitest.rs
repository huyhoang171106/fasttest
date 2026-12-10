//! vitest parser (ADR-021, VAL-ADAPT1-005): the JSON reporter
//! artifact (`--outputFile=<run_dir>/vitest.json`, injected by the
//! bin adapter so the repo is never polluted with
//! `.vitest/json/output.json`) is the structured source; the
//! default-reporter text stream is retained for the timeout
//! fallback.
//!
//! Live-verified on vitest 5.1.2 (see `capture-pyjs.sh`):
//! - JSON shape is Jest-like: `testResults[].assertionResults[]`
//!   with `ancestorTitles`/`fullName`/`status`/`failureMessages`.
//! - A suite-level error (broken import) is a `testResults[]`
//!   entry with `status: "failed"`, an empty `assertionResults`,
//!   and the loader message in `message` -> origin `Collection`.
//! - No test files: exit 1 with `numTotalTests: 0` and no failed
//!   suites -> `NoTests` (overrides the plain exit-1 failure).
//! - Failure stacks list absolute paths incl. `node_modules`
//!   frames; only user frames are kept (site = first of them).

use std::io::Read;

use crate::adapters::common::{parsed_evidence, structured_evidence};
use crate::adapters::{
    ExitInfo, ExitPolicy, ParseCtx, ParseResult, ParsedFacts, TestOutcomeRecord, TestTotals,
    cap_message, min_evidence_of, push_warning, read_stream_bounded, split_lines_lossy,
};
use crate::distill::frames::classify_frame_path;
use crate::model::{
    DiagKind, Diagnostic, Ecosystem, Evidence, ExitAgreement, FieldEvidence, Frame, Framework,
    Origin, Outcome, Site, TestId, Verdict,
};

const POLICY: ExitPolicy = ExitPolicy::Vitest;

/// Relativize an absolute artifact path against the repo root.
fn rel_file(path: &str, root: &str) -> String {
    let p = path.strip_prefix("file://").unwrap_or(path);
    if !root.is_empty() {
        let prefix = format!("{}/", root.trim_end_matches('/'));
        if let Some(rel) = p.strip_prefix(&prefix) {
            return rel.to_owned();
        }
    }
    p.to_owned()
}

/// Parse `at <path>:<line>:<col>` stack frames from a failure
/// message, dropping dependency/runtime frames (node_modules,
/// node: internals) so goldens stay stable and sites are user code.
pub fn parse_stack_frames(message: &str, root: &str) -> Vec<Frame> {
    let mut frames = Vec::new();
    for line in message.lines() {
        let t = line.trim();
        let Some(rest) = t.strip_prefix("at ") else {
            continue;
        };
        // `<anonymous>` / `new Promise ...` frames have no site.
        let Some((file, line_no, col)) = parse_stack_location(rest) else {
            continue;
        };
        if file.contains("node_modules/") || file.starts_with("node:") {
            continue;
        }
        let file = rel_file(&file, root);
        if frames.len() < crate::adapters::MAX_FRAMES {
            frames.push(Frame {
                file: file.clone(),
                line: line_no,
                col,
                func: None,
                origin: classify_frame_path(&file, root, &[]),
            });
        }
    }
    frames
}

/// `path:line:col` or `path:line` at the start of a stack-frame
/// tail (the tail may continue with `)` etc.).
fn parse_stack_location(rest: &str) -> Option<(String, u32, Option<u32>)> {
    let rest = if let Some((_, inner)) = rest.rsplit_once('(') {
        inner.trim_end_matches(')')
    } else {
        rest.trim_end_matches(')')
    };
    // Last two colon segments must be numbers (line, col).
    let mut segs: Vec<&str> = rest.rsplitn(3, ':').collect();
    segs.reverse();
    if segs.len() < 2 {
        return None;
    }
    let last = segs[segs.len() - 1];
    let col: u32 = last.trim().parse().ok()?;
    let line_no: u32 = segs[segs.len() - 2].trim().parse().ok()?;
    let file = segs[..segs.len() - 2].join(":");
    if file.is_empty() || file.contains(' ') {
        return None;
    }
    Some((file, line_no, Some(col)))
}

fn outcome_of(status: &str) -> Outcome {
    match status {
        "failed" => Outcome::Failed,
        "passed" => Outcome::Passed,
        "skipped" | "pending" | "todo" => Outcome::Skipped,
        _ => Outcome::Skipped,
    }
}

/// The vitest parser (JSON artifact; text fallback when absent).
#[derive(Debug, Default)]
pub struct VitestParser;

impl crate::adapters::Parser for VitestParser {
    fn framework(&self) -> Framework {
        Framework::Vitest
    }

    fn exit_policy(&self) -> ExitPolicy {
        POLICY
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
            parse_plugin_events(records, &ctx.root, &mut outcomes, &mut diagnostics);
            zero_tests =
                outcomes.is_empty() && !diagnostics.iter().any(|d| d.origin == Origin::Collection);
        } else if let Some(art) = json_art {
            match serde_json::from_slice::<serde_json::Value>(&art.bytes) {
                Ok(v) => {
                    parsed_json = true;
                    parse_json_report(&v, &ctx.root, &mut outcomes, &mut diagnostics);
                    let total = v
                        .get("numTotalTests")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0);
                    let failed_suites = v
                        .get("numFailedTestSuites")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0);
                    // Empty run: JSON says zero tests and no failed
                    // suite (vitest still exits 1) -> NoTests.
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
                        error_type: Some("vitest_json_parse_error".to_owned()),
                        message: cap_message(format!("vitest json parse_error: {e}")),
                        site: None,
                        frames: Vec::new(),
                        raw_span: None,
                        evidence: parsed_evidence(),
                    });
                }
            }
        }
        if !parsed_json {
            if json_art.is_some() {
                // Truncated JSON (malformed case): keep outcomes
                // empty; text below still supplies partials.
                source = Evidence::Parsed;
            } else {
                source = Evidence::Parsed;
                push_warning(&mut warnings, "artifact_missing_text_fallback");
            }
            text_fallback(&out_lines, &err_lines, &mut outcomes, &mut diagnostics);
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
        let (mut candidate, mut agreement) = POLICY.assess(ctx.exit, ctx.invocation, facts);
        if zero_tests && !incomplete && matches!(ctx.exit, ExitInfo::Code(0 | 1)) {
            candidate = Verdict::NoTests;
            agreement = ExitAgreement::Agrees;
        }

        let min_evidence = if source == Evidence::Structured {
            min_evidence_of(&diagnostics, Evidence::Structured)
        } else {
            min_evidence_of(&diagnostics, Evidence::Parsed)
        };

        ParseResult {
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
        }
    }
}

/// Shared Jest/vitest JSON report reader (jest's `--json` report
/// has the same shape; the jest parser reuses this).
pub(crate) fn parse_json_report(
    v: &serde_json::Value,
    root: &str,
    outcomes: &mut Vec<TestOutcomeRecord>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let Some(results) = v.get("testResults").and_then(|r| r.as_array()) else {
        return;
    };
    for suite in results {
        let file = rel_file(
            suite.get("name").and_then(|n| n.as_str()).unwrap_or(""),
            root,
        );
        let status = suite.get("status").and_then(|s| s.as_str()).unwrap_or("");
        let assertions = suite
            .get("assertionResults")
            .and_then(|a| a.as_array())
            .cloned()
            .unwrap_or_default();
        if assertions.is_empty() && status == "failed" {
            // Suite-level (collection) error.
            let message = suite
                .get("message")
                .and_then(|m| m.as_str())
                .unwrap_or("suite failed before any test ran");
            diagnostics.push(Diagnostic {
                origin: Origin::Collection,
                kind: DiagKind::CollectionError,
                test: None,
                error_type: Some(file.clone()),
                message: cap_message(message.to_owned()),
                site: None,
                frames: Vec::new(),
                raw_span: None,
                evidence: structured_evidence(),
            });
            continue;
        }
        for a in &assertions {
            let title = a.get("title").and_then(|t| t.as_str()).unwrap_or("");
            let suite_titles: Vec<String> = a
                .get("ancestorTitles")
                .and_then(|t| t.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let outcome = outcome_of(a.get("status").and_then(|s| s.as_str()).unwrap_or(""));
            let duration_ms = a
                .get("duration")
                .and_then(serde_json::Value::as_f64)
                .filter(|d| d.is_finite() && *d >= 0.0)
                .map(|d| d.round() as u64);
            let test = TestId {
                ecosystem: Ecosystem::Js,
                file: file.clone(),
                suite: suite_titles,
                name: title.to_owned(),
                params: String::new(),
            };
            outcomes.push(TestOutcomeRecord {
                test: test.clone(),
                outcome,
                duration_ms,
            });
            if outcome == Outcome::Failed {
                let messages: Vec<String> = a
                    .get("failureMessages")
                    .and_then(|m| m.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let message = messages.join("\n");
                let frames = parse_stack_frames(&message, root);
                let site = frames.first().map(|f| Site {
                    file: f.file.clone(),
                    line: f.line,
                    col: f.col,
                    symbol: None,
                });
                let evidence = if site.is_some() {
                    structured_evidence()
                } else {
                    FieldEvidence {
                        outcome: Evidence::Structured,
                        message: Evidence::Structured,
                        frames: Evidence::Parsed,
                        location: Evidence::Parsed,
                    }
                };
                diagnostics.push(Diagnostic {
                    origin: Origin::Test,
                    kind: DiagKind::TestFailure,
                    test: Some(test),
                    error_type: None,
                    message: cap_message(message),
                    site,
                    frames,
                    raw_span: None,
                    evidence,
                });
            }
        }
    }
}

/// Reporter-plugin JSONL events (ADR-017, shared by the vitest
/// and jest parsers): `test` records carry exact ids
/// (file/suite/name) and `collection_error` records mirror the
/// JSON readers' suite-failure diagnostics.
pub(crate) fn parse_plugin_events(
    records: &[serde_json::Value],
    root: &str,
    outcomes: &mut Vec<TestOutcomeRecord>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for rec in records {
        let rec_type = rec.get("type").and_then(serde_json::Value::as_str);
        match rec_type {
            Some("collection_error") => {
                let file = rel_file(
                    rec.get("file")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or(""),
                    root,
                );
                let message = rec
                    .get("message")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("suite failed before any test ran");
                diagnostics.push(Diagnostic {
                    origin: Origin::Collection,
                    kind: DiagKind::CollectionError,
                    test: None,
                    error_type: if file.is_empty() { None } else { Some(file) },
                    message: cap_message(message.to_owned()),
                    site: None,
                    frames: Vec::new(),
                    raw_span: None,
                    evidence: structured_evidence(),
                });
            }
            Some("test") => {
                let file = rel_file(
                    rec.get("file")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or(""),
                    root,
                );
                let suite: Vec<String> = rec
                    .get("suite")
                    .and_then(serde_json::Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let name = rec
                    .get("name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let status = rec
                    .get("status")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                let outcome = outcome_of(status);
                let duration_ms = rec
                    .get("duration_ms")
                    .and_then(serde_json::Value::as_f64)
                    .filter(|d| d.is_finite() && *d >= 0.0)
                    .map(|d| d.round() as u64);
                let test = TestId {
                    ecosystem: Ecosystem::Js,
                    file,
                    suite,
                    name,
                    params: String::new(),
                };
                outcomes.push(TestOutcomeRecord {
                    test: test.clone(),
                    outcome,
                    duration_ms,
                });
                if outcome == Outcome::Failed {
                    let messages: Vec<String> = rec
                        .get("failure_messages")
                        .and_then(serde_json::Value::as_array)
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|x| x.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    let message = messages.join("\n");
                    let frames = parse_stack_frames(&message, root);
                    let site = frames.first().map(|f| Site {
                        file: f.file.clone(),
                        line: f.line,
                        col: f.col,
                        symbol: None,
                    });
                    let evidence = if site.is_some() {
                        structured_evidence()
                    } else {
                        FieldEvidence {
                            outcome: Evidence::Structured,
                            message: Evidence::Structured,
                            frames: Evidence::Parsed,
                            location: Evidence::Parsed,
                        }
                    };
                    diagnostics.push(Diagnostic {
                        origin: Origin::Test,
                        kind: DiagKind::TestFailure,
                        test: Some(test),
                        error_type: None,
                        message: cap_message(message),
                        site,
                        frames,
                        raw_span: None,
                        evidence,
                    });
                }
            }
            _ => {}
        }
    }
}

/// Text fallback (timeout/kill, or user-collision tier 3):
/// stderr `FAIL <file> > <suite> > <title>` lines give failed ids;
/// the stdout `Tests …` summary reconciles passed/skipped totals
/// when individual lines are not attributable (vitest 5 trees).
fn text_fallback(
    out_lines: &[(String, u64, u64)],
    err_lines: &[(String, u64, u64)],
    outcomes: &mut Vec<TestOutcomeRecord>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    for (line, _, _) in err_lines.iter().chain(out_lines.iter()) {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix("FAIL ") else {
            continue;
        };
        let rest = rest.trim();
        // `FAIL tests/x.test.ts > suite > title`, or suite-level
        // `FAIL tests/x.test.ts [ tests/x.test.ts ]`: drop the
        // trailing bracketed echo.
        let rest = match rest.rfind(" [ ") {
            Some(i) if rest.ends_with(']') => rest[..i].trim_end(),
            _ => rest,
        };
        let parts: Vec<&str> = rest.split(" > ").collect();
        if parts.len() < 2 {
            // Suite-level failure without assertions.
            diagnostics.push(Diagnostic {
                origin: Origin::Collection,
                kind: DiagKind::CollectionError,
                test: None,
                error_type: Some(parts[0].to_owned()),
                message: cap_message(format!("FAIL {}", rest)),
                site: None,
                frames: Vec::new(),
                raw_span: None,
                evidence: parsed_evidence(),
            });
            continue;
        }
        let file = parts[0].trim().to_owned();
        let suite: Vec<String> = parts[1..parts.len() - 1]
            .iter()
            .map(|s| s.trim().to_owned())
            .collect();
        let name = parts[parts.len() - 1].trim().to_owned();
        let test = TestId {
            ecosystem: Ecosystem::Js,
            file,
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
            message: cap_message(format!("FAIL {rest}")),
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

    #[test]
    fn collection_suite_and_zero_tests() {
        let p = VitestParser;
        let json = br#"{"numTotalTests":0,"numFailedTestSuites":1,"success":false,"testResults":[{"name":"/r/tests/broken.test.ts","status":"failed","message":"Cannot find module './x'","assertionResults":[]}]}"#;
        let mut c = ParseCtx::new(ExitInfo::Code(1), InvocationKind::Test);
        c.root = "/r".to_owned();
        c.artifacts.push(crate::adapters::ArtifactInput {
            name: "vitest.json".to_owned(),
            bytes: json.to_vec(),
        });
        let mut so = std::io::Cursor::new(Vec::new());
        let mut se = std::io::Cursor::new(Vec::new());
        let r = p.parse(&mut so, &mut se, &c);
        assert_eq!(r.candidate_verdict, Verdict::Failed);
        assert_eq!(r.diagnostics.len(), 1);
        assert_eq!(r.diagnostics[0].origin, Origin::Collection);

        let json2 =
            br#"{"numTotalTests":0,"numFailedTestSuites":0,"success":false,"testResults":[]}"#;
        let mut c2 = ParseCtx::new(ExitInfo::Code(1), InvocationKind::Test);
        c2.artifacts.push(crate::adapters::ArtifactInput {
            name: "vitest.json".to_owned(),
            bytes: json2.to_vec(),
        });
        let mut so = std::io::Cursor::new(Vec::new());
        let mut se = std::io::Cursor::new(Vec::new());
        let r2 = p.parse(&mut so, &mut se, &c2);
        assert_eq!(r2.candidate_verdict, Verdict::NoTests);
    }

    #[test]
    fn plugin_jsonl_events_exact_ids() {
        let p = VitestParser;
        let jsonl = concat!(
            "{\"type\":\"hello\",\"phase\":\"init\",\"version\":1,\"plugin\":\"fasttest-vitest-reporter\"}\n",
            "{\"type\":\"test\",\"phase\":\"call\",\"file\":\"tests/math.test.js\",\"suite\":[\"math\"],\"name\":\"adds\",\"status\":\"passed\",\"duration_ms\":1.5,\"failure_messages\":[]}\n",
            "{\"type\":\"test\",\"phase\":\"call\",\"file\":\"tests/math.test.js\",\"suite\":[\"math\"],\"name\":\"fails\",\"status\":\"failed\",\"duration_ms\":4,\"failure_messages\":[\"AssertionError: expected 401 to be 500\\n    at /r/tests/math.test.js:4:37\"]}\n",
            "{\"type\":\"collection_error\",\"phase\":\"collection\",\"file\":\"tests/broken.test.js\",\"message\":\"Cannot find module './x'\"}\n",
        );
        let mut c = ParseCtx::new(ExitInfo::Code(1), InvocationKind::Test);
        c.root = "/r".to_owned();
        c.artifacts.push(crate::adapters::ArtifactInput {
            name: "fasttest-plugin.jsonl".to_owned(),
            bytes: jsonl.as_bytes().to_vec(),
        });
        let mut so = std::io::Cursor::new(Vec::new());
        let mut se = std::io::Cursor::new(Vec::new());
        let r = p.parse(&mut so, &mut se, &c);
        assert_eq!(r.totals.passed, 1, "{r:?}");
        assert_eq!(r.totals.failed, 1);
        assert_eq!(r.outcomes[1].test.suite, vec!["math".to_owned()]);
        assert_eq!(r.diagnostics.len(), 2);
        assert_eq!(r.diagnostics[0].origin, Origin::Test);
        assert_eq!(
            r.diagnostics[0]
                .site
                .as_ref()
                .map(|s| (s.file.as_str(), s.line)),
            Some(("tests/math.test.js", 4))
        );
        assert_eq!(r.diagnostics[1].origin, Origin::Collection);
        assert!(crate::adapters::plugin_loaded_from_artifacts(&c.artifacts));
    }

    #[test]
    fn stack_frames_drop_dependency_frames() {
        let msg = "AssertionError: expected 1 to be 99\n    at /r/tests/math.test.ts:8:19\n    at file:///r/node_modules/vitest/dist/chunk.js:1:1\n    at processTicksAndRejections (node:internal/process/task_queues:95:5)";
        let frames = parse_stack_frames(msg, "/r");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].file, "tests/math.test.ts");
        assert_eq!((frames[0].line, frames[0].col), (8, Some(19)));
    }
}
