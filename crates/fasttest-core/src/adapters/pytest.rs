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
use crate::adapters::junit::{JunitCtx, parse_junit};
use crate::adapters::{
    ExitInfo, ExitPolicy, ParseCtx, ParseResult, ParsedFacts, TestOutcomeRecord, TestTotals,
    cap_message, min_evidence_of, push_warning, read_stream_bounded, split_lines_lossy,
};
use crate::model::{
    DiagKind, Diagnostic, Ecosystem, Evidence, ExitAgreement, Framework, Origin, RawSpan,
    RawStream, TestId, Verdict,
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

        let summary = parse_summary_lines(
            out_lines
                .iter()
                .chain(err_lines.iter())
                .map(|(l, _, _)| l.as_str()),
        );

        let junit = ctx
            .artifacts
            .iter()
            .find(|a| a.name.ends_with(".xml") && !a.bytes.is_empty());
        if let Some(art) = junit {
            let mut jctx = JunitCtx::new(Ecosystem::Python);
            jctx.line_zero_based = true;
            jctx.root = &ctx.root;
            let res = parse_junit(&art.bytes, &jctx);
            outcomes = res.records;
            diagnostics = res.diagnostics;
            nameless_ignored = res.nameless_ignored;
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
        // classes must keep distinct identities.
        remap_nodeids(&summary, &mut outcomes, &mut diagnostics);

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
fn remap_nodeids(
    summary: &[SummaryLine],
    outcomes: &mut [TestOutcomeRecord],
    diagnostics: &mut [Diagnostic],
) {
    for s in summary {
        if s.word != "FAILED" && s.word != "ERROR" {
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
            i += 1;
        }
    }

    // A bare site for summary failures is unknown in text mode;
    // keep `site: None` (fingerprint falls back to scope+origin).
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
    fn cancelled_is_interrupted_not_usage() {
        let p = PytestParser;
        let mut so = std::io::Cursor::new(b".\n".to_vec());
        let mut se = std::io::Cursor::new(Vec::new());
        let r = p.parse(&mut so, &mut se, &ctx(ExitInfo::Cancelled));
        assert_eq!(r.candidate_verdict, Verdict::Interrupted);
        assert_eq!(r.min_evidence, Evidence::Parsed);
    }
}
