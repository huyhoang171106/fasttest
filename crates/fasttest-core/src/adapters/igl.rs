//! igl parser: `--message-format=json` incl. `test-suite-finished`
//! events (unit tests + doctests) as the primary structured source.
//! Fallback order (ADR-021): igl JSON -> nextest JUnit -> libtest
//! text. TestIds canonicalize to the same ecosystem identity as
//! cargo/nextest (suite crate prefix + libtest name) so history is
//! continuous across Rust runners (VAL-ADAPT1-003).

use std::collections::BTreeSet;
use std::io::Read;

use serde_json::Value;

use crate::adapters::cargo::{
    LibtestText, compiler_diag, is_clippy_warning, parse_libtest_text, stderr_running_basenames,
};
use crate::adapters::common::{is_doctest_name, panic_diagnostic, structured_evidence};
use crate::adapters::junit::{JunitCtx, parse_junit};
use crate::adapters::{
    ExitPolicy, ParseCtx, ParseResult, ParsedFacts, TestOutcomeRecord, TestTotals, min_evidence_of,
    push_warning, read_stream_bounded, split_lines_lossy,
};
use crate::model::{
    DiagKind, Diagnostic, Ecosystem, Evidence, Framework, InvocationKind, Origin, Outcome, TestId,
};

const POLICY: ExitPolicy = ExitPolicy::Igl;

/// Crate name from an igl suite label: `probe (unit tests: lib)` ->
/// `probe`; `probe (doc-tests)` -> `probe`.
fn crate_from_suite_label(label: &str) -> String {
    match label.split_once(" (") {
        Some((head, _)) => head.trim().to_owned(),
        None => label.trim().to_owned(),
    }
}

fn is_doctest_suite(label: &str) -> bool {
    label.contains("(doc-tests)")
}

/// The igl parser.
#[derive(Debug, Default)]
pub struct IglParser;

impl crate::adapters::Parser for IglParser {
    fn framework(&self) -> Framework {
        Framework::Igl
    }

    fn exit_policy(&self) -> ExitPolicy {
        POLICY
    }

    #[allow(clippy::too_many_lines)]
    fn parse(&self, stdout: &mut dyn Read, stderr: &mut dyn Read, ctx: &ParseCtx) -> ParseResult {
        let (out_bytes, out_over) = read_stream_bounded(stdout);
        let (err_bytes, err_over) = read_stream_bounded(stderr);
        let out_lines = split_lines_lossy(&out_bytes);
        let err_lines = split_lines_lossy(&err_bytes);

        let mut warnings: Vec<String> = Vec::new();
        let mut incomplete = out_over || err_over;
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        let mut lint_warnings = 0u32;
        let mut outcomes: Vec<TestOutcomeRecord> = Vec::new();
        let mut ignored_diff = 0u32;
        let mut doctest_capable_crates: BTreeSet<String> = BTreeSet::new();
        let mut doc_suite_seen = false;
        let mut suites_seen = 0usize;
        let mut text_lines: Vec<(String, u64, u64)> = Vec::new();
        let mut saw_json = false;
        // Retried-then-passed testcases from the JUnit fallback
        // (`<flakyFailure>`/`<flakyError>`), VAL-CORE-007.
        let mut flaky = 0u32;

        for (line, start, end) in &out_lines {
            let trimmed = line.trim_start();
            if !trimmed.starts_with('{') {
                text_lines.push((line.clone(), *start, *end));
                continue;
            }
            let v: Value = match serde_json::from_str::<Value>(trimmed) {
                Ok(v) if v.get("reason").is_some() => v,
                Ok(_) => {
                    text_lines.push((line.clone(), *start, *end));
                    continue;
                }
                Err(_) => {
                    if trimmed.contains("\"reason\"") {
                        incomplete = true;
                        push_warning(&mut warnings, "parse_error");
                    } else {
                        text_lines.push((line.clone(), *start, *end));
                    }
                    continue;
                }
            };
            saw_json = true;
            match v.get("reason").and_then(Value::as_str) {
                Some("compiler-message") => {
                    if let Some(msg) = v.get("message") {
                        if ctx.invocation == InvocationKind::Lint && is_clippy_warning(msg) {
                            lint_warnings += 1;
                        } else if let Some(d) = compiler_diag(msg, ctx.invocation) {
                            diagnostics.push(d);
                        }
                    }
                }
                Some("compiler-artifact") => {
                    let pkg = v
                        .get("package_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let krate = crate::adapters::common::crate_name_from_package_id(&pkg);
                    let target = v.get("target");
                    let doctest = target
                        .and_then(|t| t.get("doctest"))
                        .and_then(Value::as_bool)
                        == Some(true);
                    let is_test =
                        target.and_then(|t| t.get("test")).and_then(Value::as_bool) == Some(true);
                    if doctest && is_test {
                        doctest_capable_crates.insert(krate);
                    }
                }
                Some("test-suite-finished") => {
                    suites_seen += 1;
                    let label = v.get("suite").and_then(Value::as_str).unwrap_or_default();
                    let krate = crate_from_suite_label(label);
                    if is_doctest_suite(label) {
                        doc_suite_seen = true;
                    }
                    let tests = v
                        .get("tests")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    // Cross-check runner counts when present. igl can
                    // omit ignored tests from `tests[]` while still
                    // counting them (observed in capture); reconcile
                    // the ignored diff into totals below. Passed/failed
                    // diffs are real data loss -> incomplete.
                    let declared = ["passed", "failed", "ignored"]
                        .iter()
                        .filter_map(|k| v.get(*k).and_then(Value::as_u64))
                        .sum::<u64>() as usize;
                    if v.get("passed").is_some() && declared != tests.len() {
                        let listed_pf = tests
                            .iter()
                            .filter(|t| {
                                t.get("status").and_then(Value::as_str) != Some("ignored")
                                    && t.get("status").and_then(Value::as_str) != Some("skipped")
                            })
                            .count();
                        let declared_pf = (v.get("passed").and_then(Value::as_u64).unwrap_or(0)
                            + v.get("failed").and_then(Value::as_u64).unwrap_or(0))
                            as usize;
                        if declared_pf != listed_pf {
                            incomplete = true;
                        }
                        let listed_ignored = tests
                            .iter()
                            .filter(|t| {
                                matches!(
                                    t.get("status").and_then(Value::as_str),
                                    Some("ignored" | "skipped")
                                )
                            })
                            .count();
                        let declared_ignored =
                            v.get("ignored").and_then(Value::as_u64).unwrap_or(0) as usize;
                        ignored_diff +=
                            u32::try_from(declared_ignored.saturating_sub(listed_ignored))
                                .unwrap_or(u32::MAX);
                    }
                    for t in &tests {
                        let name = t
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned();
                        let status = t.get("status").and_then(Value::as_str).unwrap_or_default();
                        let outcome = match status {
                            "passed" => Outcome::Passed,
                            "failed" => Outcome::Failed,
                            "ignored" | "skipped" => Outcome::Skipped,
                            _ => Outcome::Errored,
                        };
                        let test = TestId {
                            ecosystem: Ecosystem::Rust,
                            file: String::new(),
                            suite: if krate.is_empty() {
                                Vec::new()
                            } else {
                                vec![krate.clone()]
                            },
                            name: name.clone(),
                            params: String::new(),
                        };
                        outcomes.push(TestOutcomeRecord {
                            test: test.clone(),
                            outcome,
                            duration_ms: None,
                        });
                        if outcome == Outcome::Failed || outcome == Outcome::Errored {
                            let output =
                                t.get("output").and_then(Value::as_str).unwrap_or_default();
                            let (message, site, frames) =
                                panic_diagnostic(output, &name, &ctx.root);
                            diagnostics.push(Diagnostic {
                                origin: Origin::Test,
                                kind: DiagKind::TestFailure,
                                test: Some(test),
                                error_type: None,
                                message,
                                site,
                                frames,
                                raw_span: None,
                                evidence: structured_evidence(),
                            });
                        }
                    }
                }
                _ => {}
            }
        }

        // Fallbacks, in ADR-021 order: igl JSON (done) -> JUnit ->
        // libtest text. Only used when no suite events were parsed.
        let mut source_evidence = Evidence::Structured;
        if suites_seen == 0 && ctx.invocation == InvocationKind::Test {
            if let Some(art) = ctx.artifacts.iter().find(|a| a.name.ends_with(".xml")) {
                let res = parse_junit(&art.bytes, &JunitCtx::new(Ecosystem::Rust));
                outcomes = res.records;
                diagnostics.extend(res.diagnostics);
                flaky += res.flaky;
                incomplete = incomplete || res.incomplete;
                if res.incomplete {
                    push_warning(&mut warnings, "parse_error");
                }
            } else {
                source_evidence = Evidence::Parsed;
                let stderr_running = stderr_running_basenames(&err_lines);
                let exe_map = std::collections::BTreeMap::new();
                let lib: LibtestText =
                    parse_libtest_text(&text_lines, &stderr_running, &exe_map, &ctx.root);
                incomplete = incomplete || lib.incomplete;
                outcomes = lib.outcomes;
                diagnostics.extend(lib.diagnostics);
                if lib.doctest_sections > 0 {
                    doc_suite_seen = true;
                }
            }
        }

        // Human rustc fallback for build/lint when no JSON diags.
        if diagnostics.is_empty() && ctx.invocation != InvocationKind::Test && !saw_json {
            let err_text = err_lines
                .iter()
                .map(|(l, _, _)| l.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            diagnostics.extend(crate::adapters::common::parse_human_rustc_errors(
                &err_text, &ctx.root,
            ));
        }

        // Doctests: igl emits a doc-tests suite only for targets that
        // actually contain doctests (discovery semantics, verified
        // against workspace captures with none). So an absent suite
        // means "no doctests here", not a gap — unlike cargo, whose
        // Doc-tests sections always appear. Known tradeoff: an
        // explicit `--no-doc` run is indistinguishable at parse time;
        // the bin adapter can override via `ctx.doctest_capable`
        // when it has stronger evidence.
        let mut doctests_complete = true;
        if ctx.invocation == InvocationKind::Test {
            let doc_outcomes = outcomes.iter().any(|o| is_doctest_name(&o.test.name));
            // Explicit external evidence (`Some(true)`, e.g. a doctest
            // listing) requires a doc suite; artifact-derived
            // capability alone does not (see comment above).
            doctests_complete = match ctx.doctest_capable {
                Some(true) => doc_suite_seen || doc_outcomes,
                _ => true,
            };
            if !doctests_complete {
                push_warning(&mut warnings, "doctests_not_run");
            }
        }

        let mut totals = TestTotals {
            flaky,
            ..TestTotals::from_outcomes(&outcomes)
        };
        totals.skipped += ignored_diff;
        let facts = ParsedFacts {
            failures: totals.failures(),
            error_diagnostics: diagnostics
                .iter()
                .filter(|d| matches!(d.origin, Origin::Build | Origin::Lint | Origin::Collection))
                .count() as u32,
            tests_run: totals.executed(),
            incomplete,
            flaky: totals.flaky,
        };
        let (candidate, agreement) = POLICY.assess(ctx.exit, ctx.invocation, facts);
        let min_ev = if source_evidence == Evidence::Structured && suites_seen > 0 {
            min_evidence_of(&diagnostics, Evidence::Structured)
        } else {
            min_evidence_of(&diagnostics, source_evidence)
        };

        ParseResult {
            diagnostics,
            outcomes,
            totals,
            candidate_verdict: candidate,
            exit_agreement: agreement,
            min_evidence: min_ev,
            doctests_complete,
            incomplete,
            warnings,
            lint_warnings,
        }
    }
}
