//! Cargo parser: `--message-format=json` compiler events plus
//! libtest text (ADR-021).
//!
//! `cargo test` merges both on stdout: compiler JSON lines first,
//! then libtest text blocks (`Running unittests …` headers ride the
//! merged stderr). Crate attribution for a libtest block comes from
//! the preceding `Running` header resolved through the
//! compiler-artifact map. When the same test name appears under two
//! crates, location evidence drops to `heuristic` (relative panic
//! paths like `src/lib.rs` are ambiguous across crates) and a
//! `duplicate_test_names` warning suggests nextest/igl (VAL-ADAPT1-001).

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use serde_json::Value;

use crate::adapters::common::{
    is_doctest_name, is_running_header, panic_diagnostic, parse_doctest_header,
    parse_failure_header, parse_human_rustc_errors, parse_running_line, parse_test_result_line,
    parse_test_result_summary, parsed_evidence, stdout_span, structured_evidence,
};
use crate::adapters::{
    ExitInfo, ExitPolicy, ParseCtx, ParseResult, ParsedFacts, TestOutcomeRecord, TestTotals,
    cap_message, min_evidence_of, push_warning, read_stream_bounded, split_lines_lossy,
    stderr_tail, synthesize_contradictions,
};
use crate::model::{
    DiagKind, Diagnostic, Ecosystem, Evidence, Framework, InvocationKind, Origin, Outcome, Site,
    TestId,
};

const POLICY: ExitPolicy = ExitPolicy::Cargo;

/// Outcome of libtest text parsing (shared with the igl/nextest
/// text fallbacks).
#[derive(Debug, Default)]
pub struct LibtestText {
    pub outcomes: Vec<TestOutcomeRecord>,
    pub diagnostics: Vec<Diagnostic>,
    /// A block was cut off (no `test result:` line) or a failure
    /// block was unterminated at EOF.
    pub incomplete: bool,
    pub doctest_outcomes: usize,
    /// `Doc-tests <crate>` section headers seen.
    pub doctest_sections: usize,
}

fn crate_of_basename<'a>(exe_map: &'a BTreeMap<String, String>, path: &str) -> Option<&'a String> {
    let base = path.rsplit('/').next()?;
    exe_map.get(base)
}

/// Parse libtest text lines (lossy-split with byte offsets).
/// `stderr_running` holds executable basenames from `Running` lines
/// found on stderr, used by block index when streams were split.
pub fn parse_libtest_text(
    lines: &[(String, u64, u64)],
    stderr_running: &[String],
    exe_map: &BTreeMap<String, String>,
    root: &str,
) -> LibtestText {
    let mut out = LibtestText::default();
    let mut current_crate: Option<String> = None;
    let mut block_crate: Option<String> = None;
    let mut blocks_started = 0usize;
    let mut saw_result_since_running = false;
    // (name, test-id) for result lines, latest wins.
    let mut pending: Vec<(String, TestId)> = Vec::new();
    // Open failure block: (name, start_offset, body lines)
    let mut open: Option<(String, u64, Vec<String>)> = None;

    macro_rules! finalize_block {
        ($end:expr) => {
            if let Some((name, start, body)) = open.take() {
                let output = body.join("\n");
                let (message, site, frames) = panic_diagnostic(&output, &name, root);
                let test = pending
                    .iter()
                    .rev()
                    .find(|(n, _)| n == &name)
                    .map(|(_, t)| t.clone())
                    .or_else(|| {
                        block_crate.as_ref().map(|c| TestId {
                            ecosystem: Ecosystem::Rust,
                            file: String::new(),
                            suite: vec![c.clone()],
                            name: name.clone(),
                            params: String::new(),
                        })
                    });
                out.diagnostics.push(Diagnostic {
                    origin: Origin::Test,
                    kind: DiagKind::TestFailure,
                    test,
                    error_type: None,
                    message,
                    site,
                    frames,
                    raw_span: Some(stdout_span(start, $end)),
                    evidence: parsed_evidence(),
                });
            }
        };
    }

    for (line, start, end) in lines {
        let t = line.as_str();
        // Failure-block headers first (they terminate any open block).
        if let Some(name) = parse_failure_header(t) {
            finalize_block!(*start);
            open = Some((name, *start, Vec::new()));
            continue;
        }
        if open.is_some() {
            if t.trim() == "failures:" || t.starts_with("test result:") {
                finalize_block!(*start);
                if t.starts_with("test result:") {
                    saw_result_since_running = true;
                }
                continue;
            }
            if let Some((_, _, body)) = &mut open {
                body.push(t.to_owned());
            }
            continue;
        }
        if let Some(running) = parse_running_line(t) {
            match running {
                crate::adapters::common::RunningLine::Binary(path) => {
                    current_crate = crate_of_basename(exe_map, &path).cloned();
                }
                crate::adapters::common::RunningLine::DocTests(k) => {
                    current_crate = Some(k);
                    out.doctest_sections += 1;
                }
            }
            continue;
        }
        if is_running_header(t) {
            blocks_started += 1;
            saw_result_since_running = false;
            block_crate = current_crate.clone().or_else(|| {
                stderr_running
                    .get(blocks_started - 1)
                    .and_then(|base| exe_map.get(base).cloned())
            });
            continue;
        }
        if parse_test_result_summary(t).is_some() {
            saw_result_since_running = true;
            continue;
        }
        if (blocks_started > 0 || current_crate.is_some())
            && let Some((name, status)) = parse_test_result_line(t)
        {
            let outcome = match status {
                "ok" | "measured" => Outcome::Passed,
                "FAILED" => Outcome::Failed,
                _ => Outcome::Skipped,
            };
            let krate = block_crate.clone().or_else(|| current_crate.clone());
            let test = TestId {
                ecosystem: Ecosystem::Rust,
                file: String::new(),
                suite: krate.map(|c| vec![c]).unwrap_or_default(),
                name: name.clone(),
                params: String::new(),
            };
            if is_doctest_name(&name) {
                out.doctest_outcomes += 1;
            }
            pending.push((name, test.clone()));
            out.outcomes.push(TestOutcomeRecord {
                test,
                outcome,
                duration_ms: None,
            });
        }
        let _ = end;
    }
    if open.is_some() {
        out.incomplete = true;
        finalize_block!(lines.last().map(|(_, _, e)| *e).unwrap_or(0));
    }
    if blocks_started > 0 && !saw_result_since_running {
        out.incomplete = true;
    }
    out
}

/// Collect `Running` executable basenames from stderr lines (split
/// stream attribution fallback).
pub fn stderr_running_basenames(lines: &[(String, u64, u64)]) -> Vec<String> {
    let mut out = Vec::new();
    for (line, _, _) in lines {
        if let Some(crate::adapters::common::RunningLine::Binary(p)) = parse_running_line(line)
            && let Some(base) = p.rsplit('/').next()
        {
            out.push(base.to_owned());
        }
    }
    out
}

pub(crate) fn compiler_diag(msg: &Value, invocation: InvocationKind) -> Option<Diagnostic> {
    let level = msg.get("level")?.as_str()?;
    if level != "error" {
        return None;
    }
    let code = msg
        .get("code")
        .and_then(|c| c.get("code"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let rendered = msg
        .get("rendered")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let plain = msg.get("message").and_then(Value::as_str).unwrap_or("");
    // rustc's trailing summary pseudo-diagnostic duplicates the real
    // error; dropping it keeps one build group per real error.
    if plain.starts_with("aborting due to") {
        return None;
    }
    let message = cap_message(
        rendered
            .unwrap_or_else(|| plain.to_owned())
            .trim()
            .to_owned(),
    );
    let site = msg
        .get("spans")
        .and_then(Value::as_array)
        .and_then(|spans| {
            let span = spans
                .iter()
                .find(|s| s.get("is_primary").and_then(Value::as_bool) == Some(true))
                .or_else(|| spans.first())?;
            let file = span.get("file_name")?.as_str()?;
            let line = span.get("line_start")?.as_u64()? as u32;
            let col = span
                .get("column_start")
                .and_then(Value::as_u64)
                .map(|c| c as u32);
            Some(Site {
                file: file.to_owned(),
                line,
                col,
                symbol: None,
            })
        });
    let (origin, kind) = if invocation == InvocationKind::Lint {
        (Origin::Lint, DiagKind::LintError)
    } else {
        (Origin::Build, DiagKind::CompileError)
    };
    Some(Diagnostic {
        origin,
        kind,
        test: None,
        error_type: code,
        message,
        site,
        frames: Vec::new(),
        raw_span: None,
        evidence: structured_evidence(),
    })
}

/// Whether a compiler-message is a warning-severity clippy lint.
pub(crate) fn is_clippy_warning(msg: &Value) -> bool {
    if msg.get("level").and_then(Value::as_str) != Some("warning") {
        return false;
    }
    msg.get("code")
        .and_then(|c| c.get("code"))
        .and_then(Value::as_str)
        .is_some_and(|c| c.starts_with("clippy::"))
}

/// The cargo parser (test/build/check/clippy share it; `ctx.invocation`
/// selects the diagnostic origins).
#[derive(Debug, Default)]
pub struct CargoParser;

impl crate::adapters::Parser for CargoParser {
    fn framework(&self) -> Framework {
        Framework::Cargo
    }

    fn exit_policy(&self) -> ExitPolicy {
        POLICY
    }

    fn parse(&self, stdout: &mut dyn Read, stderr: &mut dyn Read, ctx: &ParseCtx) -> ParseResult {
        let (out_bytes, out_over) = read_stream_bounded(stdout);
        let (err_bytes, err_over) = read_stream_bounded(stderr);
        let out_lines = split_lines_lossy(&out_bytes);
        let err_lines = split_lines_lossy(&err_bytes);

        let mut exe_map: BTreeMap<String, String> = BTreeMap::new();
        let mut doctest_capable_crates: BTreeSet<String> = BTreeSet::new();
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        let mut lint_warnings = 0u32;
        let mut warnings: Vec<String> = Vec::new();
        let mut incomplete = out_over || err_over;
        let mut json_build_diags = 0usize;
        let mut saw_json_events = false;

        let mut text_lines: Vec<(String, u64, u64)> = Vec::new();
        for (line, start, end) in &out_lines {
            let trimmed = line.trim_start();
            if trimmed.starts_with('{') {
                match serde_json::from_str::<Value>(trimmed) {
                    Ok(v) if v.get("reason").is_some() => {
                        saw_json_events = true;
                        match v.get("reason").and_then(Value::as_str) {
                            Some("compiler-message") => {
                                if let Some(msg) = v.get("message") {
                                    if ctx.invocation == InvocationKind::Lint
                                        && is_clippy_warning(msg)
                                    {
                                        lint_warnings += 1;
                                    } else if let Some(d) = compiler_diag(msg, ctx.invocation) {
                                        diagnostics.push(d);
                                        json_build_diags += 1;
                                    }
                                }
                            }
                            Some("compiler-artifact") => {
                                let pkg = v
                                    .get("package_id")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_owned();
                                let krate =
                                    crate::adapters::common::crate_name_from_package_id(&pkg);
                                if let Some(exe) = v.get("executable").and_then(Value::as_str)
                                    && let Some(base) = exe.rsplit('/').next()
                                {
                                    exe_map.insert(base.to_owned(), krate.clone());
                                }
                                let target = v.get("target");
                                let doctest = target
                                    .and_then(|t| t.get("doctest"))
                                    .and_then(Value::as_bool)
                                    == Some(true);
                                let is_test =
                                    target.and_then(|t| t.get("test")).and_then(Value::as_bool)
                                        == Some(true);
                                if doctest && is_test {
                                    doctest_capable_crates.insert(krate);
                                }
                            }
                            _ => {}
                        }
                        continue;
                    }
                    Ok(_) => {}
                    Err(_) => {
                        if trimmed.contains("\"reason\"") {
                            incomplete = true;
                            push_warning(&mut warnings, "parse_error");
                        }
                    }
                }
            }
            text_lines.push((line.clone(), *start, *end));
        }

        let stderr_running = stderr_running_basenames(&err_lines);
        let libtest = if ctx.invocation == InvocationKind::Test {
            parse_libtest_text(&text_lines, &stderr_running, &exe_map, &ctx.root)
        } else {
            LibtestText::default()
        };
        incomplete = incomplete || libtest.incomplete;
        diagnostics.extend(libtest.diagnostics);

        // Human rustc fallback (split streams / user format collision)
        // when JSON produced no build diagnostics.
        if json_build_diags == 0 && ctx.invocation != InvocationKind::Lint {
            let err_text = err_lines
                .iter()
                .map(|(l, _, _)| l.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let human = parse_human_rustc_errors(&err_text, &ctx.root);
            if !human.is_empty() && (ctx.exit != ExitInfo::Code(0) || !saw_json_events) {
                diagnostics.extend(human);
            }
        }

        // Duplicate-name heuristic (merged stream ambiguity).
        let mut dup_names: BTreeSet<String> = BTreeSet::new();
        {
            let mut by_name: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for o in &libtest.outcomes {
                let krate = o.test.suite.first().cloned().unwrap_or_default();
                by_name
                    .entry(o.test.name.clone())
                    .or_default()
                    .insert(krate);
            }
            for (name, crates) in &by_name {
                if crates.len() > 1 && !is_doctest_name(name) {
                    dup_names.insert(name.clone());
                }
            }
        }
        let mut heuristic_location = false;
        if !dup_names.is_empty() {
            push_warning(&mut warnings, "duplicate_test_names");
            heuristic_location = true;
            for d in &mut diagnostics {
                if let Some(t) = &d.test
                    && dup_names.contains(&t.name)
                {
                    d.evidence.location = Evidence::Heuristic;
                }
            }
        }

        // Doctests (Test invocations only; VAL-ADAPT1-002 gap rule).
        let mut doctests_complete = true;
        if ctx.invocation == InvocationKind::Test {
            let capable = ctx
                .doctest_capable
                .unwrap_or(!doctest_capable_crates.is_empty());
            let ran = libtest.doctest_outcomes > 0 || libtest.doctest_sections > 0;
            doctests_complete = !capable || ran;
            if !doctests_complete {
                push_warning(&mut warnings, "doctests_not_run");
            }
        }

        let totals = TestTotals::from_outcomes(&libtest.outcomes);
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

        let fallback = if saw_json_events
            && libtest.outcomes.is_empty()
            && diagnostics
                .iter()
                .all(|d| d.evidence.outcome == Evidence::Structured)
        {
            Evidence::Structured
        } else {
            Evidence::Parsed
        };
        let mut min_ev = min_evidence_of(&diagnostics, fallback);
        if heuristic_location {
            min_ev = Evidence::Heuristic;
        }

        let mut result = ParseResult {
            diagnostics,
            outcomes: libtest.outcomes,
            totals,
            candidate_verdict: candidate,
            exit_agreement: agreement,
            min_evidence: min_ev,
            doctests_complete,
            incomplete,
            warnings,
            lint_warnings,
        };
        // P4 follow-up: like the Tier-2 parsers, a nonzero exit with
        // no parsed failures (or an unsent-signal kill) gets a
        // synthetic harness/crash diagnostic carrying the stderr
        // tail. Clippy delegates here, so both paths are covered.
        let tail = if err_bytes.is_empty() {
            stderr_tail(&out_bytes, 8192)
        } else {
            stderr_tail(&err_bytes, 8192)
        };
        synthesize_contradictions(&mut result, &tail);
        result
    }
}

/// Super-category of a doctest test id for site symbol naming.
pub fn doctest_symbol(name: &str) -> Option<String> {
    parse_doctest_header(name).map(|(_, _, item)| item)
}
