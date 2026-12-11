//! pytest parser (ADR-021, VAL-ADAPT1-004): JUnit xunit1 is the
//! structured source (0-based lines converted to 1-based by the
//! shared JUnit parser); rerun ids come from the `-rfE` short
//! summary (`FAILED path::id`), never from JUnit `classname`.
//!
//! Live-verified on pytest 9.1.1 (see `capture-pyjs.sh`):
//! - exit 5 = no tests collected; exit 1 = failures; exit 2 =
//!   SIGINT (`KeyboardInterrupt`, JUnit flushed with a nameless
//!   `<testcase/>`) or a collection error; usage errors exit 4.
//! - JUnit is absent after a kill/timeout: the text fallback then
//!   supplies partial results at `evidence: parsed`.
//! - A collection error surfaces in JUnit as a testcase `<error>`
//!   named after the module file stem; the `ERROR collecting …`
//!   text line reclassifies it to origin `Collection`.
//! - `faulthandler_timeout` only dumps stacks; it never ends the
//!   run (the supervisor wall timeout does), so no exit mapping
//!   depends on it.

use std::io::Read;

use crate::adapters::common::parsed_evidence;
use crate::adapters::junit::{JunitCtx, parse_junit, python_crash_site};
use crate::adapters::{
    ExitInfo, ExitPolicy, ParseCtx, ParseResult, ParsedFacts, TestOutcomeRecord, TestTotals,
    cap_message, min_evidence_of, push_warning, read_stream_bounded, split_lines_lossy,
};
use crate::model::{
    DiagKind, Diagnostic, Ecosystem, Evidence, ExitAgreement, FieldEvidence, Framework, Origin,
    RawSpan, RawStream, Site, TestId, Verdict,
};

const POLICY: ExitPolicy = ExitPolicy::Pytest;

/// One `-rfE`/`-rA` short-summary line: `FAILED path::id - msg`.
#[derive(Debug, Clone, PartialEq)]
pub struct SummaryLine {
    /// FAILED / ERROR / PASSED / SKIPPED / XFAIL / XPASS.
    pub word: String,
    /// Full node id (`path::Class::test[param]`), or a bare path
    /// for whole-file collection errors.
    pub nodeid: String,
    pub message: String,
}

/// Parse short-summary lines from text lines.
pub fn parse_summary_lines<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<SummaryLine> {
    let mut out = Vec::new();
    for line in lines {
        let t = line.trim_end();
        for word in ["FAILED", "ERROR", "PASSED", "SKIPPED", "XFAIL", "XPASS"] {
            if let Some(rest) = t.strip_prefix(word) {
                let rest = rest.trim_start();
                // A nodeid cannot contain spaces before params with
                // spaces are possible (`[a b]`); the summary puts
                // the message after ` - `, so split there first.
                let (nodeid, message) = match rest.split_once(" - ") {
                    Some((n, m)) => (n.trim(), m.trim()),
                    None => (rest.trim(), ""),
                };
                if !nodeid.is_empty() && !nodeid.contains(' ') || nodeid.contains("::") {
                    out.push(SummaryLine {
                        word: word.to_owned(),
                        nodeid: nodeid.to_owned(),
                        message: message.to_owned(),
                    });
                }
                break;
            }
        }
    }
    out
}

/// Split a node id into (file, suite, name, params).
/// `path::Class::test[param]` -> ("path", ["Class"], "test", "param").
pub fn split_nodeid(nodeid: &str) -> Option<(String, Vec<String>, String, String)> {
    let (head, params) = match (nodeid.rfind('['), nodeid.ends_with(']')) {
        (Some(open), true) if open + 1 < nodeid.len() => (
            &nodeid[..open],
            nodeid[open + 1..nodeid.len() - 1].to_owned(),
        ),
        _ => (nodeid, String::new()),
    };
    let mut parts = head.split("::");
    let file = parts.next()?.to_owned();
    let rest: Vec<&str> = parts.collect();
    let (suite, name) = match rest.split_last() {
        Some((last, suite)) => (
            suite.iter().map(|s| (*s).to_owned()).collect(),
            (*last).to_owned(),
        ),
        None => (Vec::new(), String::new()),
    };
    if file.is_empty() || name.is_empty() {
        return None;
    }
    Some((file, suite, name, params))
}

/// Rebuild the canonical node id for a stored pytest `TestId`.
pub fn nodeid_of(id: &TestId) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !id.file.is_empty() {
        parts.push(id.file.clone());
    }
    parts.extend(id.suite.iter().cloned());
    let mut last = id.name.clone();
    if !id.params.is_empty() {
        last = format!("{last}[{}]", id.params);
    }
    parts.push(last);
    parts.join("::")
}

/// pytest's own test-level total from the final terminal summary
/// (`== 4 failed, 1 passed, 2 subtests passed in 0.02s ==`), minus
/// one per `SUBFAILED` line (a failing subtest is also counted in
/// `failed`). Subtest counts are excluded. `None` without a summary.
pub fn terminal_test_total<'a>(lines: impl Iterator<Item = &'a str>) -> Option<u64> {
    let mut subfailed = 0u64;
    let mut summary: Option<&str> = None;
    for line in lines {
        let t = line.trim();
        if t.starts_with("SUBFAILED") {
            subfailed += 1;
        }
        if t.starts_with('=') && t.ends_with('=') && t.contains(" in ") {
            summary = Some(t);
        }
    }
    let words: Vec<&str> = summary?
        .split(|c: char| c == ',' || c == '=' || c.is_whitespace())
        .filter(|w| !w.is_empty())
        .collect();
    let mut total = 0u64;
    let mut seen = false;
    // `2 subtests passed` never matches: the word after the number
    // is `subtests`, not an outcome.
    for w in words.windows(2) {
        let counted = matches!(
            w[1],
            "passed" | "failed" | "error" | "errors" | "skipped" | "xfailed" | "xpassed"
        );
        if counted && let Ok(n) = w[0].parse::<u64>() {
            total += n;
            seen = true;
        }
    }
    seen.then(|| total.saturating_sub(subfailed))
}

/// Files with an `ERROR collecting <file>` text line.
fn collection_files(lines: &[(String, u64, u64)], out: &mut Vec<String>) {
    for (line, _, _) in lines {
        if let Some(rest) = line.trim().strip_prefix("ERROR collecting ") {
            let file = rest.trim().trim_end_matches('_').trim();
            if !file.is_empty() && !out.iter().any(|f| f == file) {
                out.push(file.to_owned());
            }
        }
        // Whole-file summary error: `ERROR path/to/file.py`.
        if let Some(rest) = line.trim().strip_prefix("ERROR ") {
            let path = rest.trim();
            if !path.contains("::") && path.ends_with(".py") && !out.iter().any(|f| f == path) {
                out.push(path.to_owned());
            }
        }
    }
}

/// The pytest parser.
#[derive(Debug, Default)]
pub struct PytestParser;

impl crate::adapters::Parser for PytestParser {
    fn framework(&self) -> Framework {
        Framework::Pytest
    }

    fn exit_policy(&self) -> ExitPolicy {
        POLICY
    }

    fn parse(&self, stdout: &mut dyn Read, stderr: &mut dyn Read, ctx: &ParseCtx) -> ParseResult {
        let (out_bytes, out_over) = read_stream_bounded(stdout);
        let (err_bytes, err_over) = read_stream_bounded(stderr);
        let out_lines = split_lines_lossy(&out_bytes);
        let err_lines = split_lines_lossy(&err_bytes);
        let all_text: String = out_lines
            .iter()
            .chain(err_lines.iter())
            .map(|(l, _, _)| format!("{l}\n"))
            .collect();

        let mut warnings: Vec<String> = Vec::new();
        let mut incomplete = out_over || err_over;
        let mut outcomes: Vec<TestOutcomeRecord> = Vec::new();
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        let mut nameless_ignored = 0u32;
        let mut source = Evidence::Structured;
        // Retried-then-passed testcases from the shared JUnit parser
        // (`<flakyFailure>`/`<flakyError>`), VAL-CORE-007.
        let mut flaky = 0u32;

        let summary = parse_summary_lines(
            out_lines
                .iter()
                .chain(err_lines.iter())
                .map(|(l, _, _)| l.as_str()),
        );

        // P5 reporter plugin (ADR-017): JSONL with a `hello` record
        // is the structured source (exact node ids); without hello
        // we fall back to JUnit with identical verdict/counts
        // (VAL-PLUGIN-001).
        let plugin_records = crate::adapters::plugin_artifact(&ctx.artifacts)
            .and_then(|a| crate::adapters::plugin_jsonl_records(&a.bytes));
        let junit = ctx
            .artifacts
            .iter()
            .find(|a| a.name.ends_with(".xml") && !a.bytes.is_empty());
        if let Some(records) = &plugin_records {
            parse_plugin_records(
                records,
                &ctx.root,
                ctx.exit,
                &mut outcomes,
                &mut diagnostics,
                &mut incomplete,
            );
        } else if let Some(art) = junit {
            let mut jctx = JunitCtx::new(Ecosystem::Python);
            jctx.line_zero_based = true;
            jctx.root = &ctx.root;
            let mut res = parse_junit(&art.bytes, &jctx);
            // pytest >= 9 subtests inflate the declared totals with
            // no testcase elements. The terminal summary's
            // test-level total is an independent exact authority:
            // when it equals the parsed testcases, nothing was lost.
            if res.count_mismatch_only
                && terminal_test_total(out_lines.iter().map(|(l, _, _)| l.as_str()))
                    == Some(res.records.len() as u64)
            {
                res.incomplete = false;
                res.diagnostics
                    .retain(|d| d.error_type.as_deref() != Some("junit_parse_error"));
            }
            outcomes = res.records;
            diagnostics = res.diagnostics;
            nameless_ignored = res.nameless_ignored;
            flaky = res.flaky;
            incomplete = incomplete || res.incomplete;
            if res.incomplete {
                push_warning(&mut warnings, "parse_error");
            }
            if nameless_ignored > 0 {
                push_warning(&mut warnings, "nameless_testcase_ignored");
            }
            canonicalize_suites(&mut outcomes, &mut diagnostics);
        } else {
            // Text fallback (kill/timeout, or user-collision tier 3):
            // partial results at parsed evidence (VAL-ADAPT1-010).
            source = Evidence::Parsed;
            push_warning(&mut warnings, "junit_missing_text_fallback");
            text_fallback(
                &out_lines,
                &err_lines,
                &summary,
                &mut outcomes,
                &mut diagnostics,
            );
        }

        // Collection reclassification: the JUnit testcase named for
        // the module stem carries the collection <error>.
        let mut coll_files = Vec::new();
        collection_files(&out_lines, &mut coll_files);
        collection_files(&err_lines, &mut coll_files);
        if !coll_files.is_empty() {
            for d in &mut diagnostics {
                let is_collection_case = d.origin == Origin::Test
                    && d.kind == DiagKind::TestError
                    && d.test.as_ref().is_some_and(|t| {
                        coll_files.iter().any(|f| {
                            &t.file == f
                                && t.name
                                    == std::path::Path::new(f)
                                        .file_stem()
                                        .map(|s| s.to_string_lossy().into_owned())
                                        .unwrap_or_default()
                        })
                    });
                if is_collection_case {
                    d.origin = Origin::Collection;
                    d.kind = DiagKind::CollectionError;
                }
            }
        }

        // Rerun ids from -rfE: remap failed/errored outcomes whose
        // JUnit identity matches the summary node id (same file,
        // same suite, same trailing name+params) onto the node-id
        // TestId. Suite is required: same-name tests in two
        // classes must keep distinct identities. Plugin records
        // already carry exact node ids.
        if plugin_records.is_none() {
            remap_nodeids(&summary, &mut outcomes, &mut diagnostics);
        }

        let totals = TestTotals {
            flaky,
            ..TestTotals::from_outcomes(&outcomes)
        };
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

        // Code-2 disambiguation (ADR-021): pytest exits 2 for both
        // SIGINT and collection aborts; the supervisor's signal
        // state outranks the code when it reported Cancelled/
        // TimedOut (handled inside `assess`). With a plain code 2:
        // collection diagnostics win; KeyboardInterrupt text or a
        // nameless testcase means interrupted; a bare usage error
        // with nothing parsed is infra.
        if ctx.exit == ExitInfo::Code(2) {
            if error_diagnostics > 0 && diagnostics.iter().any(|d| d.origin == Origin::Collection) {
                candidate = Verdict::Failed;
                agreement = ExitAgreement::Agrees;
            } else if nameless_ignored == 0
                && !all_text.contains("KeyboardInterrupt")
                && !all_text.contains("Interrupted")
                && outcomes.is_empty()
                && diagnostics.is_empty()
                && all_text.contains("usage:")
            {
                candidate = Verdict::InfraError;
                agreement = ExitAgreement::Unknown;
            }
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

/// Derive an error type from a failure message's first line
/// (`ValueError: boom` -> `ValueError`; a bare `assert ...` ->
/// `AssertionError`), mirroring the plugin-side computation.
fn derive_error_type(message: &str) -> Option<String> {
    let first = message.lines().next().unwrap_or("");
    if first.starts_with("assert") {
        return Some("AssertionError".to_owned());
    }
    let (head, _) = first.split_once(':')?;
    let head = head.trim();
    if !head.is_empty()
        && head.len() <= 64
        && !head.contains(' ')
        && head
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
        && (head.ends_with("Error")
            || head.ends_with("Exception")
            || head.ends_with("Warning")
            || head.chars().next().is_some_and(|c| c.is_ascii_uppercase()))
    {
        return Some(head.to_owned());
    }
    None
}

/// Relativize a plugin crash path against the repo root.
fn plugin_rel_path(path: &str, root: &str) -> String {
    if !root.is_empty() {
        let prefix = format!("{}/", root.trim_end_matches('/'));
        if let Some(rel) = path.strip_prefix(&prefix) {
            return rel.to_owned();
        }
    }
    path.strip_prefix("./").unwrap_or(path).to_owned()
}

/// One phase record -> (outcome, precedence rank). Higher wins
/// when setup/call/teardown records combine into one outcome:
/// errored > failed > skipped > xfailed > xpassed > passed.
fn plugin_record_outcome(rec: &serde_json::Value) -> Option<(crate::model::Outcome, u8)> {
    use crate::model::Outcome;
    let outcome = rec.get("outcome")?.as_str()?;
    let when = rec
        .get("phase")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("call");
    let xfail = rec
        .get("xfail")
        .is_some_and(|v| !v.is_null() && v.as_str() != Some(""));
    Some(match outcome {
        "failed" if when == "call" => (Outcome::Failed, 4),
        "failed" => (Outcome::Errored, 5),
        "skipped" if xfail => (Outcome::XFailed, 2),
        "skipped" => (Outcome::Skipped, 3),
        "passed" if xfail => (Outcome::XPassed, 1),
        "passed" => (Outcome::Passed, 0),
        _ => return None,
    })
}

/// Build outcomes + diagnostics from reporter-plugin JSONL records
/// (ADR-017). Under xdist the controller echoes worker reports
/// with `worker: null`; when any worker records exist only those
/// count, so every test is accounted exactly once (VAL-PLUGIN-002).
#[allow(clippy::too_many_arguments)]
fn parse_plugin_records(
    records: &[serde_json::Value],
    root: &str,
    exit: ExitInfo,
    outcomes: &mut Vec<TestOutcomeRecord>,
    diagnostics: &mut Vec<Diagnostic>,
    incomplete: &mut bool,
) {
    use crate::model::Outcome;
    let rec_type = |r: &serde_json::Value| {
        r.get("type")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let is_worker_rec = |r: &serde_json::Value| {
        r.get("worker")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|w| !w.is_empty())
    };
    let any_worker = records
        .iter()
        .filter(|r| rec_type(r).as_deref() == Some("test"))
        .any(is_worker_rec);
    let in_stream = |r: &serde_json::Value| !any_worker || is_worker_rec(r);

    struct Acc {
        outcome: Outcome,
        rank: u8,
        duration_ms: u64,
        crash: Option<serde_json::Value>,
    }
    let mut order: Vec<String> = Vec::new();
    let mut by_nodeid: std::collections::HashMap<String, Acc> = std::collections::HashMap::new();
    let mut collected: Option<u64> = None;
    let mut sessionfinish = false;

    for rec in records {
        match rec_type(rec).as_deref() {
            Some("collected") => {
                if let Some(n) = rec.get("count").and_then(serde_json::Value::as_u64) {
                    collected = Some(collected.map_or(n, |c: u64| c.max(n)));
                }
            }
            Some("sessionfinish") => sessionfinish = true,
            Some("collection_error") => {
                if !in_stream(rec) {
                    continue;
                }
                let crash = rec
                    .get("reprcrash")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                let message = crash
                    .get("message")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("collection error")
                    .to_owned();
                let nodeid = rec
                    .get("nodeid")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                // Site: `<file>.py:<line>: in <module>` in the message.
                let mut site: Option<Site> = None;
                for line in message.lines() {
                    let t = line.trim();
                    let Some(head) = t.strip_suffix(": in <module>") else {
                        continue;
                    };
                    let Some(pos) = head.rfind(':') else { continue };
                    if let Ok(ln) = head[pos + 1..].parse::<u32>() {
                        let f = plugin_rel_path(&head[..pos], root);
                        if !f.is_empty() {
                            site = Some(Site {
                                file: f,
                                line: ln,
                                col: None,
                                symbol: None,
                            });
                        }
                        break;
                    }
                }
                let file = site
                    .as_ref()
                    .map(|s| s.file.clone())
                    .filter(|f| f.ends_with(".py"))
                    .unwrap_or_else(|| nodeid.to_owned());
                let stem = std::path::Path::new(&file)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let test = if file.is_empty() {
                    None
                } else {
                    Some(TestId {
                        ecosystem: Ecosystem::Python,
                        file: file.clone(),
                        suite: Vec::new(),
                        name: stem,
                        params: String::new(),
                    })
                };
                let error_type = crash
                    .get("error_type")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .or_else(|| derive_error_type(&message));
                diagnostics.push(Diagnostic {
                    origin: Origin::Collection,
                    kind: DiagKind::CollectionError,
                    test,
                    error_type,
                    message: cap_message(message),
                    site,
                    frames: Vec::new(),
                    raw_span: None,
                    evidence: crate::adapters::common::structured_evidence(),
                });
            }
            Some("test") => {
                if !in_stream(rec) {
                    continue;
                }
                let Some(nodeid) = rec.get("nodeid").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                let Some((outcome, rank)) = plugin_record_outcome(rec) else {
                    continue;
                };
                if split_nodeid(nodeid).is_none() {
                    continue;
                }
                let duration = rec
                    .get("duration_ms")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0);
                let acc = by_nodeid.entry(nodeid.to_owned()).or_insert_with(|| {
                    order.push(nodeid.to_owned());
                    Acc {
                        outcome,
                        rank,
                        duration_ms: 0,
                        crash: None,
                    }
                });
                acc.duration_ms = acc.duration_ms.saturating_add(duration);
                if rank > acc.rank {
                    acc.outcome = outcome;
                    acc.rank = rank;
                    acc.crash = rec.get("reprcrash").cloned();
                } else if acc.crash.is_none() && rec.get("reprcrash").is_some_and(|c| !c.is_null())
                {
                    acc.crash = rec.get("reprcrash").cloned();
                }
            }
            _ => {}
        }
    }

    // Clean exit but collected > accounted and no sessionfinish:
    // the plugin died mid-run; honest incompleteness.
    if !sessionfinish
        && exit == ExitInfo::Code(0)
        && collected.is_some_and(|c| c > order.len() as u64)
    {
        *incomplete = true;
    }

    for nodeid in &order {
        let Some(acc) = by_nodeid.get(nodeid) else {
            continue;
        };
        let Some((file, suite, name, params)) = split_nodeid(nodeid) else {
            continue;
        };
        let test = TestId {
            ecosystem: Ecosystem::Python,
            file,
            suite,
            name,
            params,
        };
        outcomes.push(TestOutcomeRecord {
            test: test.clone(),
            outcome: acc.outcome,
            duration_ms: Some(acc.duration_ms),
        });
        if acc.outcome != Outcome::Failed && acc.outcome != Outcome::Errored {
            continue;
        }
        let crash = acc.crash.clone().unwrap_or(serde_json::Value::Null);
        let message = crash
            .get("message")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned();
        let site = crash
            .get("path")
            .and_then(serde_json::Value::as_str)
            .and_then(|p| {
                let file = plugin_rel_path(p, root);
                let line = crash
                    .get("lineno")
                    .and_then(serde_json::Value::as_u64)
                    .filter(|n| *n > 0)
                    .map(|n| u32::try_from(n).unwrap_or(u32::MAX))?;
                if file.is_empty() {
                    None
                } else {
                    Some(Site {
                        file,
                        line,
                        col: None,
                        symbol: None,
                    })
                }
            });
        let error_type = crash
            .get("error_type")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| derive_error_type(&message));
        diagnostics.push(Diagnostic {
            origin: Origin::Test,
            kind: if acc.outcome == Outcome::Failed {
                DiagKind::TestFailure
            } else {
                DiagKind::TestError
            },
            test: Some(test),
            error_type,
            message: cap_message(if message.is_empty() {
                format!("{nodeid} failed")
            } else {
                message
            }),
            site: site.clone(),
            frames: Vec::new(),
            raw_span: None,
            evidence: if site.is_some() {
                crate::adapters::common::structured_evidence()
            } else {
                FieldEvidence {
                    outcome: Evidence::Structured,
                    message: Evidence::Structured,
                    frames: Evidence::Parsed,
                    location: Evidence::Parsed,
                }
            },
        });
    }
}

/// Canonicalize JUnit `classname` suites onto node-id shape:
/// `test_probe.TestGroup` (file stem `test_probe`) -> suite
/// `["TestGroup"]`; a bare module classname -> `[]`. Passing and
/// failing occurrences of one test must share one TestId
/// (history continuity), and `nodeid_of` must rebuild the
/// `-rfE` id from it.
fn canonicalize_suites(outcomes: &mut [TestOutcomeRecord], diagnostics: &mut [Diagnostic]) {
    let fix = |t: &mut TestId| {
        if t.file.is_empty() || t.suite.len() != 1 {
            return;
        }
        let dotted = t.suite[0].clone();
        if dotted == "pytest" {
            t.suite.clear();
            return;
        }
        let stem = std::path::Path::new(&t.file)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let parts: Vec<&str> = dotted.split('.').collect();
        if let Some(pos) = parts.iter().rposition(|p| *p == stem.as_str()) {
            t.suite = parts[pos + 1..].iter().map(|s| (*s).to_owned()).collect();
        }
    };
    for o in outcomes.iter_mut() {
        fix(&mut o.test);
    }
    for d in diagnostics.iter_mut() {
        if let Some(t) = &mut d.test {
            fix(t);
        }
    }
}

/// Remap JUnit-derived ids onto `-rfE` node ids where they match.
/// XFAIL/XPASS summary lines additionally remap the JUnit
/// `<skipped>`/passed xfail cases onto XFailed/XPassed so counts
/// match the reporter-plugin path (VAL-PLUGIN-001).
fn remap_nodeids(
    summary: &[SummaryLine],
    outcomes: &mut [TestOutcomeRecord],
    diagnostics: &mut [Diagnostic],
) {
    for s in summary {
        if s.word != "FAILED" && s.word != "ERROR" && s.word != "XFAIL" && s.word != "XPASS" {
            continue;
        }
        let Some((file, suite, name, params)) = split_nodeid(&s.nodeid) else {
            continue;
        };
        let node_test = TestId {
            ecosystem: Ecosystem::Python,
            file: file.clone(),
            suite,
            name: name.clone(),
            params: params.clone(),
        };
        for o in outcomes.iter_mut() {
            if (o.outcome == crate::model::Outcome::Failed
                || o.outcome == crate::model::Outcome::Errored)
                && o.test.suite == node_test.suite
                && o.test.name == name
                && o.test.params == params
                && (o.test.file.is_empty() || o.test.file == file)
            {
                o.test = node_test.clone();
            } else if s.word == "XFAIL"
                && o.outcome == crate::model::Outcome::Skipped
                && o.test.suite == node_test.suite
                && o.test.name == name
                && o.test.params == params
                && (o.test.file.is_empty() || o.test.file == file)
            {
                o.outcome = crate::model::Outcome::XFailed;
                o.test = node_test.clone();
            } else if s.word == "XPASS"
                && o.outcome == crate::model::Outcome::Passed
                && o.test.suite == node_test.suite
                && o.test.name == name
                && o.test.params == params
                && (o.test.file.is_empty() || o.test.file == file)
            {
                o.outcome = crate::model::Outcome::XPassed;
                o.test = node_test.clone();
            }
        }
        for d in diagnostics.iter_mut() {
            if let Some(t) = &mut d.test
                && t.suite == node_test.suite
                && t.name == name
                && t.params == params
                && (t.file.is_empty() || t.file == file)
            {
                *t = node_test.clone();
            }
        }
    }
}

/// Text fallback: outcomes + diagnostics from the `-rfE` summary,
/// collection sections, and (for timeouts) whatever lines exist.
fn text_fallback(
    out_lines: &[(String, u64, u64)],
    err_lines: &[(String, u64, u64)],
    summary: &[SummaryLine],
    outcomes: &mut Vec<TestOutcomeRecord>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    use crate::model::Outcome;
    // Summary outcomes (FAILED/ERROR/PASSED/SKIPPED/XFAIL/XPASS).
    for s in summary {
        if let Some((file, suite, name, params)) = split_nodeid(&s.nodeid) {
            let outcome = match s.word.as_str() {
                "FAILED" => Outcome::Failed,
                "ERROR" => Outcome::Errored,
                "PASSED" => Outcome::Passed,
                "SKIPPED" => Outcome::Skipped,
                "XFAIL" => Outcome::XFailed,
                "XPASS" => Outcome::XPassed,
                _ => continue,
            };
            let test = TestId {
                ecosystem: Ecosystem::Python,
                file,
                suite,
                name,
                params,
            };
            outcomes.push(TestOutcomeRecord {
                test: test.clone(),
                outcome,
                duration_ms: None,
            });
            if matches!(outcome, Outcome::Failed | Outcome::Errored) {
                diagnostics.push(Diagnostic {
                    origin: Origin::Test,
                    kind: if outcome == Outcome::Errored {
                        DiagKind::TestError
                    } else {
                        DiagKind::TestFailure
                    },
                    test: Some(test),
                    error_type: None,
                    message: cap_message(if s.message.is_empty() {
                        s.nodeid.clone()
                    } else if s.message.starts_with('-') {
                        s.message.trim_start_matches('-').trim().to_owned()
                    } else {
                        format!("{} - {}", s.nodeid, s.message)
                    }),
                    site: None,
                    frames: Vec::new(),
                    raw_span: None,
                    evidence: parsed_evidence(),
                });
            }
        }
    }

    // Collection sections from either stream: an `ERROR collecting
    // <file>` header followed by the traceback body.
    for (lines, stream) in [
        (out_lines, RawStream::Stdout),
        (err_lines, RawStream::Stderr),
    ] {
        let mut i = 0usize;
        while i < lines.len() {
            let (line, start, end) = &lines[i];
            if let Some(rest) = line.trim().strip_prefix("ERROR collecting ") {
                let file = rest.trim().trim_end_matches('_').trim().to_owned();
                let mut body: Vec<String> = vec![line.trim().to_owned()];
                let mut j = i + 1;
                let body_start = *start;
                let mut body_end = *end;
                while j < lines.len() && body.len() < 40 {
                    let l = lines[j].0.trim_end();
                    if l.starts_with("====") || l.starts_with("ERROR ") {
                        break;
                    }
                    body_end = lines[j].2;
                    body.push(l.to_owned());
                    j += 1;
                }
                diagnostics.push(Diagnostic {
                    origin: Origin::Collection,
                    kind: DiagKind::CollectionError,
                    test: None,
                    error_type: Some(file.clone()),
                    message: cap_message(body.join("\n")),
                    site: None,
                    frames: Vec::new(),
                    raw_span: Some(RawSpan {
                        stream,
                        start: body_start,
                        end: body_end,
                    }),
                    evidence: parsed_evidence(),
                });
                i = j;
                continue;
            }
            if let Some(rest) = line
                .trim()
                .strip_prefix("ImportError while loading conftest ")
            {
                let conftest = rest
                    .trim()
                    .trim_end_matches('.')
                    .trim_matches('\'')
                    .trim_matches('"')
                    .to_owned();
                let mut body: Vec<String> = vec![line.trim().to_owned()];
                let mut j = i + 1;
                let body_start = *start;
                let mut body_end = *end;
                let mut last_site: Option<Site> = None;
                let mut root_err: Option<String> = None;
                while j < lines.len() && body.len() < 40 {
                    let l = lines[j].0.trim_end();
                    if l.starts_with("====") || l.starts_with("ERROR ") {
                        break;
                    }
                    body_end = lines[j].2;
                    let trimmed = l.trim();
                    if let Some(e_msg) = trimmed
                        .strip_prefix("E   ")
                        .or_else(|| trimmed.strip_prefix("E\t"))
                    {
                        root_err = Some(e_msg.trim().to_owned());
                    } else if let Some((f, rest_line)) = trimmed.split_once(':')
                        && let Some(line_str) = rest_line.split(':').next()
                        && let Ok(line_num) = line_str.parse::<u32>()
                        && !f.is_empty()
                        && !f.contains(' ')
                    {
                        last_site = Some(Site {
                            file: f.to_owned(),
                            line: line_num,
                            col: None,
                            symbol: None,
                        });
                    }
                    body.push(l.to_owned());
                    j += 1;
                }
                let error_type = root_err
                    .as_deref()
                    .and_then(derive_error_type)
                    .or_else(|| Some("ImportError".to_owned()));
                let message = match &root_err {
                    Some(e) => format!(
                        "{e} (while loading conftest '{conftest}')\n{}",
                        body.join("\n")
                    ),
                    None => body.join("\n"),
                };
                diagnostics.push(Diagnostic {
                    origin: Origin::Collection,
                    kind: DiagKind::CollectionError,
                    test: None,
                    error_type,
                    message: cap_message(message),
                    site: last_site,
                    frames: Vec::new(),
                    raw_span: Some(RawSpan {
                        stream,
                        start: body_start,
                        end: body_end,
                    }),
                    evidence: parsed_evidence(),
                });
                i = j;
                continue;
            }
            i += 1;
        }
    }

    // FAILURES/ERRORS blocks carry the same longrepr JUnit puts in
    // `<failure>`: give summary failures their body and crash site,
    // and turn blocks with no summary line (no `-r`) into failures.
    let mut sections = failure_sections(out_lines, RawStream::Stdout);
    sections.extend(failure_sections(err_lines, RawStream::Stderr));
    let mut used = vec![false; sections.len()];
    for d in diagnostics.iter_mut().filter(|d| d.origin == Origin::Test) {
        let Some(test) = &d.test else { continue };
        if let Some(i) =
            (0..sections.len()).find(|&i| !used[i] && section_matches(&sections[i].header, test))
        {
            used[i] = true;
            apply_section(d, &sections[i]);
        }
    }
    for (sec, _) in sections.iter().zip(&used).filter(|(_, u)| !**u) {
        if let Some(file) = sec.header.strip_prefix("ERROR collecting ") {
            let file = file.trim();
            if diagnostics
                .iter()
                .any(|d| d.origin == Origin::Collection && d.error_type.as_deref() == Some(file))
            {
                continue;
            }
            let mut d = Diagnostic {
                origin: Origin::Collection,
                kind: DiagKind::CollectionError,
                test: None,
                error_type: Some(file.to_owned()),
                message: String::new(),
                site: None,
                frames: Vec::new(),
                raw_span: None,
                evidence: parsed_evidence(),
            };
            apply_section(&mut d, sec);
            d.error_type = Some(file.to_owned());
            diagnostics.push(d);
            continue;
        }
        let (errored, name) = match sec
            .header
            .strip_prefix("ERROR at setup of ")
            .or_else(|| sec.header.strip_prefix("ERROR at teardown of "))
        {
            Some(rest) => (true, rest.trim()),
            None => (false, sec.header.as_str()),
        };
        let Some(test) = section_test(name, &sec.body) else {
            continue;
        };
        let outcome = if errored {
            Outcome::Errored
        } else {
            Outcome::Failed
        };
        outcomes.push(TestOutcomeRecord {
            test: test.clone(),
            outcome,
            duration_ms: None,
        });
        let mut d = Diagnostic {
            origin: Origin::Test,
            kind: if errored {
                DiagKind::TestError
            } else {
                DiagKind::TestFailure
            },
            test: Some(test),
            error_type: None,
            message: String::new(),
            site: None,
            frames: Vec::new(),
            raw_span: None,
            evidence: parsed_evidence(),
        };
        apply_section(&mut d, sec);
        diagnostics.push(d);
    }
}

/// One `____ name ____` block of pytest's FAILURES/ERRORS sections.
struct FailureSection {
    header: String,
    body: String,
    start: u64,
    end: u64,
    stream: RawStream,
}

/// pytest prints FAILURES/ERRORS whatever `-r` says. A block body is
/// the traceback up to its `Captured ...` output (JUnit keeps that in
/// system-out, not in the failure text).
fn failure_sections(lines: &[(String, u64, u64)], stream: RawStream) -> Vec<FailureSection> {
    let mut out = Vec::new();
    let mut in_section = false;
    let mut capturing = false;
    let mut cur: Option<FailureSection> = None;
    for (line, start, end) in lines {
        let t = line.trim_end();
        if t.starts_with("====") {
            out.extend(cur.take());
            let title = t.trim_matches('=').trim();
            in_section = title == "FAILURES" || title == "ERRORS";
            continue;
        }
        if !in_section {
            continue;
        }
        if t.len() > 4 && t.starts_with("__") && t.ends_with("__") {
            let header = t.trim_matches('_').trim();
            if !header.is_empty() {
                out.extend(cur.take());
                capturing = false;
                cur = Some(FailureSection {
                    header: header.to_owned(),
                    body: String::new(),
                    start: *start,
                    end: *end,
                    stream,
                });
                continue;
            }
        }
        if t.starts_with("---") && t.contains(" Captured ") {
            capturing = true;
        }
        if let Some(s) = cur.as_mut().filter(|_| !capturing) {
            s.body.push_str(t);
            s.body.push('\n');
            s.end = *end;
        }
    }
    out.extend(cur);
    out
}

/// `name[params]`, `Class.name[params]` or `Outer.Inner.name` against a
/// test id; the header never carries the file.
fn section_matches(header: &str, test: &TestId) -> bool {
    let header = header
        .strip_prefix("ERROR at setup of ")
        .or_else(|| header.strip_prefix("ERROR at teardown of "))
        .unwrap_or(header)
        .trim();
    let leaf = if test.params.is_empty() {
        test.name.clone()
    } else {
        format!("{}[{}]", test.name, test.params)
    };
    let mut full = test.suite.join(".");
    if !full.is_empty() {
        full.push('.');
    }
    full.push_str(&leaf);
    header == full || (test.suite.is_empty() && header == leaf)
}

/// TestId for a block with no summary line: suite/name/params from the
/// header, file from the first repo-relative frame (the test's own).
fn section_test(header: &str, body: &str) -> Option<TestId> {
    let (head, params) = match (header.find('['), header.ends_with(']')) {
        (Some(open), true) => (
            &header[..open],
            header[open + 1..header.len() - 1].to_owned(),
        ),
        _ => (header, String::new()),
    };
    if head.is_empty() || head.contains(' ') {
        return None;
    }
    let mut parts: Vec<String> = head.split('.').map(ToOwned::to_owned).collect();
    let name = parts.pop()?;
    let file = body
        .lines()
        .find_map(|l| {
            let (file, rest) = l.trim().split_once(".py:")?;
            let num = rest.split(':').next()?;
            (num.parse::<u32>().is_ok()
                && !file.is_empty()
                && !file.starts_with('/')
                && !file.contains(' '))
            .then(|| format!("{file}.py"))
        })
        .unwrap_or_default();
    Some(TestId {
        ecosystem: Ecosystem::Python,
        file,
        suite: parts,
        name,
        params,
    })
}

fn apply_section(d: &mut Diagnostic, sec: &FailureSection) {
    let body = sec.body.trim();
    if body.is_empty() {
        return;
    }
    let root_err = body
        .lines()
        .find_map(|l| l.trim_start().strip_prefix("E ").map(str::trim))
        .filter(|s| !s.is_empty());
    if d.error_type.is_none() {
        d.error_type = root_err.and_then(derive_error_type);
    }
    d.message = cap_message(body.to_owned());
    d.site = python_crash_site(body).or_else(|| d.site.take());
    d.raw_span = Some(RawSpan {
        stream: sec.stream,
        start: sec.start,
        end: sec.end,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::Parser as _;
    use crate::model::InvocationKind;

    fn ctx(exit: ExitInfo) -> ParseCtx {
        ParseCtx::new(exit, InvocationKind::Test)
    }

    #[test]
    fn summary_and_nodeid_roundtrip() {
        let lines = [
            "FAILED test_x.py::TestGroup::test_param[1-2] - assert (1 + 2) == 99",
            "ERROR test_bad.py",
            "PASSED test_x.py::test_ok",
        ];
        let s = parse_summary_lines(lines.iter().copied());
        assert_eq!(s.len(), 3);
        let (file, suite, name, params) =
            split_nodeid(&s[0].nodeid).unwrap_or_else(|| panic!("nodeid"));
        assert_eq!(file, "test_x.py");
        assert_eq!(suite, vec!["TestGroup".to_owned()]);
        assert_eq!(name, "test_param");
        assert_eq!(params, "1-2");
        let id = TestId {
            ecosystem: Ecosystem::Python,
            file,
            suite,
            name,
            params,
        };
        assert_eq!(nodeid_of(&id), "test_x.py::TestGroup::test_param[1-2]");
        assert!(split_nodeid("ERROR").is_none() || split_nodeid("test_bad.py").is_none());
    }

    #[test]
    fn exit5_is_no_tests_and_sigint_code2_is_interrupted() {
        let p = PytestParser;
        let mut so = std::io::Cursor::new(b"no tests ran in 0.00s\n".to_vec());
        let mut se = std::io::Cursor::new(Vec::new());
        let r = p.parse(&mut so, &mut se, &ctx(ExitInfo::Code(5)));
        assert_eq!(r.candidate_verdict, Verdict::NoTests);

        // SIGINT: nameless testcase flushed by pytest, exit 2.
        let xml = br#"<?xml version="1.0"?><testsuites><testsuite name="pytest" tests="2"><testcase classname="test_slow" name="test_fast" file="test_slow.py" line="3" time="0.000" /><testcase time="0.000" /></testsuite></testsuites>"#;
        let mut c = ctx(ExitInfo::Code(2));
        c.artifacts.push(crate::adapters::ArtifactInput {
            name: "junit.xml".to_owned(),
            bytes: xml.to_vec(),
        });
        let mut so = std::io::Cursor::new(b".\nKeyboardInterrupt\n".to_vec());
        let mut se = std::io::Cursor::new(Vec::new());
        let r = p.parse(&mut so, &mut se, &c);
        assert_eq!(r.candidate_verdict, Verdict::Interrupted);
        assert_eq!(r.totals.passed, 1);
        assert!(r.warnings.iter().any(|w| w == "nameless_testcase_ignored"));
        // 0-based line 3 -> 1-based 4 is in the junit site; the
        // passed case has no diagnostic, so check via a failure.
        let xml2 = br#"<?xml version="1.0"?><testsuites><testsuite name="pytest"><testcase classname="test_x" name="test_f" file="test_x.py" line="5" time="0.001"><failure message="boom">traceback</failure></testcase></testsuite></testsuites>"#;
        let mut c2 = ctx(ExitInfo::Code(1));
        c2.artifacts.push(crate::adapters::ArtifactInput {
            name: "junit.xml".to_owned(),
            bytes: xml2.to_vec(),
        });
        let mut so = std::io::Cursor::new(b"FAILED test_x.py::test_f - boom\n".to_vec());
        let mut se = std::io::Cursor::new(Vec::new());
        let r2 = p.parse(&mut so, &mut se, &c2);
        assert_eq!(r2.diagnostics[0].site.as_ref().map(|s| s.line), Some(6));
    }

    #[test]
    fn plugin_jsonl_hello_exact_ids_and_fallback_without_hello() {
        use crate::model::Outcome;
        let p = PytestParser;
        // Plugin records (hello present): exact node ids win over
        // JUnit; setup/teardown phases combine; xdist controller
        // echoes (worker=null) are ignored when workers reported.
        let jsonl = concat!(
            "{\"type\":\"hello\",\"phase\":\"init\",\"version\":1,\"pid\":7,\"worker\":null}\n",
            "{\"type\":\"collected\",\"phase\":\"collection\",\"count\":3,\"worker\":null}\n",
            "{\"type\":\"test\",\"phase\":\"call\",\"nodeid\":\"tests/test_a.py::test_ok\",\"outcome\":\"passed\",\"duration_ms\":1,\"xfail\":null,\"worker\":\"gw0\"}\n",
            "{\"type\":\"test\",\"phase\":\"setup\",\"nodeid\":\"tests/test_a.py::TestG::test_bad[401]\",\"outcome\":\"passed\",\"duration_ms\":0,\"xfail\":null,\"worker\":\"gw0\"}\n",
            "{\"type\":\"test\",\"phase\":\"call\",\"nodeid\":\"tests/test_a.py::TestG::test_bad[401]\",\"outcome\":\"failed\",\"duration_ms\":2,\"xfail\":null,\"worker\":\"gw0\",\"reprcrash\":{\"path\":\"/repo/tests/test_a.py\",\"lineno\":9,\"message\":\"AssertionError: wrong\",\"error_type\":\"AssertionError\"}}\n",
            "{\"type\":\"test\",\"phase\":\"call\",\"nodeid\":\"tests/test_a.py::TestG::test_bad[401]\",\"outcome\":\"passed\",\"duration_ms\":2,\"xfail\":null,\"worker\":null}\n",
            "{\"type\":\"test\",\"phase\":\"call\",\"nodeid\":\"tests/test_a.py::test_skip\",\"outcome\":\"skipped\",\"duration_ms\":0,\"xfail\":\"reason\",\"worker\":\"gw1\"}\n",
        );
        let xml = br#"<?xml version="1.0"?><testsuites><testsuite name="pytest"><testcase classname="test_a" name="test_junit_only" file="tests/test_a.py" time="0.001"/></testsuite></testsuites>"#;
        let mut c = ctx(ExitInfo::Code(1));
        c.root = "/repo".to_owned();
        c.artifacts.push(crate::adapters::ArtifactInput {
            name: "fasttest-plugin.jsonl".to_owned(),
            bytes: jsonl.as_bytes().to_vec(),
        });
        c.artifacts.push(crate::adapters::ArtifactInput {
            name: "junit.xml".to_owned(),
            bytes: xml.to_vec(),
        });
        let mut so = std::io::Cursor::new(Vec::new());
        let mut se = std::io::Cursor::new(Vec::new());
        let r = p.parse(&mut so, &mut se, &c);
        assert_eq!(r.totals.passed, 1, "{r:?}");
        assert_eq!(r.totals.failed, 1);
        assert_eq!(r.totals.xfailed, 1);
        assert_eq!(r.outcomes.len(), 3);
        let failed = r
            .outcomes
            .iter()
            .find(|o| o.outcome == Outcome::Failed)
            .unwrap_or_else(|| panic!("failed outcome"));
        assert_eq!(failed.test.suite, vec!["TestG".to_owned()]);
        assert_eq!(failed.test.params, "401");
        assert_eq!(
            nodeid_of(&failed.test),
            "tests/test_a.py::TestG::test_bad[401]"
        );
        assert_eq!(r.diagnostics.len(), 1);
        assert_eq!(
            r.diagnostics[0].error_type.as_deref(),
            Some("AssertionError")
        );
        assert_eq!(
            r.diagnostics[0]
                .site
                .as_ref()
                .map(|s| (s.file.as_str(), s.line)),
            Some(("tests/test_a.py", 9))
        );
        assert!(crate::adapters::plugin_loaded_from_artifacts(&c.artifacts));

        // Same bytes minus hello: JUnit fallback, plugin not loaded.
        let no_hello = jsonl.replace("\"type\":\"hello\"", "\"type\":\"xello\"");
        let mut c2 = ctx(ExitInfo::Code(1));
        c2.artifacts.push(crate::adapters::ArtifactInput {
            name: "fasttest-plugin.jsonl".to_owned(),
            bytes: no_hello.as_bytes().to_vec(),
        });
        c2.artifacts.push(crate::adapters::ArtifactInput {
            name: "junit.xml".to_owned(),
            bytes: xml.to_vec(),
        });
        let mut so = std::io::Cursor::new(Vec::new());
        let mut se = std::io::Cursor::new(Vec::new());
        let r2 = p.parse(&mut so, &mut se, &c2);
        assert_eq!(r2.totals.passed, 1, "{r2:?}");
        assert_eq!(r2.outcomes.len(), 1);
        assert!(!crate::adapters::plugin_loaded_from_artifacts(
            &c2.artifacts
        ));
    }

    #[test]
    fn cancelled_is_interrupted_not_usage() {
        let p = PytestParser;
        let mut so = std::io::Cursor::new(b".\n".to_vec());
        let mut se = std::io::Cursor::new(Vec::new());
        let r = p.parse(&mut so, &mut se, &ctx(ExitInfo::Cancelled));
        assert_eq!(r.candidate_verdict, Verdict::Interrupted);
        assert_eq!(r.min_evidence, Evidence::Parsed);
    }

    #[test]
    fn conftest_import_error_emits_collection_diagnostic_with_site() {
        let p = PytestParser;
        let stderr = b"ImportError while loading conftest '/tmp/repo/tests/conftest.py'.\n\
tests/conftest.py:5: in <module>\n\
    from tests.base import Blog\n\
tests/base.py:10: in <module>\n\
    import simplejson\n\
E   ModuleNotFoundError: No module named 'simplejson'\n";
        let mut so = std::io::Cursor::new(Vec::new());
        let mut se = std::io::Cursor::new(stderr.to_vec());
        let r = p.parse(&mut so, &mut se, &ctx(ExitInfo::Code(4)));
        assert_eq!(r.diagnostics.len(), 1, "{r:?}");
        let d = &r.diagnostics[0];
        assert_eq!(d.origin, Origin::Collection);
        assert_eq!(d.kind, DiagKind::CollectionError);
        assert_eq!(d.error_type.as_deref(), Some("ModuleNotFoundError"));
        assert!(
            d.message.contains("No module named 'simplejson'"),
            "{}",
            d.message
        );
        let Some(site) = d.site.as_ref() else {
            panic!("site extracted");
        };
        assert_eq!(site.file, "tests/base.py");
        assert_eq!(site.line, 10);
    }

    /// BugsInPy-style log: pytest 3.x without `-r`, no junit. The
    /// FAILURES block is the only failure evidence (regression: it
    /// used to parse as "nonzero exit without parsed failures").
    #[test]
    fn failures_section_without_summary_yields_failure_with_crash_site() {
        let p = PytestParser;
        let stdout =
            b"============================= test session starts ==============================\n\
collected 2 items\n\
\n\
tests/test_calc.py F.                                                     [100%]\n\
\n\
=================================== FAILURES ===================================\n\
_____________________________ TestCalc.test_add[1-2] _____________________________\n\
\n\
self = <tests.test_calc.TestCalc object at 0x7f>\n\
\n\
    def test_add(self):\n\
>       assert add(1, 2) == 3\n\
\n\
tests/test_calc.py:7: \n\
_ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ \n\
\n\
    def add(a, b):\n\
>       raise ValueError(\"bad operand\")\n\
E       ValueError: bad operand\n\
\n\
calc/core.py:3: ValueError\n\
----------------------------- Captured stdout call -----------------------------\n\
noise\n\
====================== 1 failed, 1 passed in 0.05 seconds ======================\n";
        let mut so = std::io::Cursor::new(stdout.to_vec());
        let mut se = std::io::Cursor::new(Vec::new());
        let r = p.parse(&mut so, &mut se, &ctx(ExitInfo::Code(1)));
        assert_eq!(r.candidate_verdict, Verdict::Failed, "{r:?}");
        assert_eq!(r.diagnostics.len(), 1, "{r:?}");
        let d = &r.diagnostics[0];
        let t = d.test.as_ref().map(|t| {
            (
                t.file.as_str(),
                t.suite.clone(),
                t.name.as_str(),
                t.params.as_str(),
            )
        });
        assert_eq!(
            t,
            Some((
                "tests/test_calc.py",
                vec!["TestCalc".to_owned()],
                "test_add",
                "1-2"
            ))
        );
        assert_eq!(d.error_type.as_deref(), Some("ValueError"));
        assert!(
            d.message.contains("E       ValueError: bad operand"),
            "{}",
            d.message
        );
        assert!(!d.message.contains("noise"), "{}", d.message);
        let site = d.site.as_ref().map(|s| (s.file.as_str(), s.line));
        assert_eq!(site, Some(("calc/core.py", 3)));
    }

    /// With `-rfE` the summary line owns the identity; the FAILURES
    /// block only fills in body and site (no duplicate diagnostic).
    #[test]
    fn failures_section_enriches_summary_failure() {
        let p = PytestParser;
        let stdout =
            b"=================================== FAILURES ===================================\n\
__________________________________ test_div __________________________________\n\
\n\
    def test_div():\n\
>       assert div(4, 2) == 3\n\
E       assert 2 == 3\n\
\n\
tests/test_m.py:9: AssertionError\n\
=========================== short test summary info ============================\n\
FAILED tests/test_m.py::test_div - assert 2 == 3\n\
============================== 1 failed in 0.01s ===============================\n";
        let mut so = std::io::Cursor::new(stdout.to_vec());
        let mut se = std::io::Cursor::new(Vec::new());
        let r = p.parse(&mut so, &mut se, &ctx(ExitInfo::Code(1)));
        assert_eq!(r.diagnostics.len(), 1, "{r:?}");
        let d = &r.diagnostics[0];
        assert!(d.message.contains("def test_div"), "{}", d.message);
        let site = d.site.as_ref().map(|s| (s.file.as_str(), s.line));
        assert_eq!(site, Some(("tests/test_m.py", 9)));
    }
}
