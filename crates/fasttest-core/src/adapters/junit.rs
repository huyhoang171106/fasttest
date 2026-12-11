//! Shared JUnit XML parser (ARCHITECTURE §4, ADR-021, VAL-ADAPT1-008).
//!
//! One parser drives every JUnit reporter (nextest now; pytest,
//! Maven, Gradle, playwright later) so totals cannot diverge between
//! adapters. Streaming via quick-xml: malformed or truncated input
//! keeps the completed testcases parsed so far, sets `incomplete`,
//! and appends a `parse_error` diagnostic carrying a byte offset and
//! tail — it never panics and never drops earlier cases. A testcase
//! still open at EOF is discarded (never counted as Passed), EOF
//! with unclosed `testsuites`/`testsuite` is incomplete, and declared
//! `tests`/`failures`/`errors`/`skipped` counts are cross-checked
//! against the parsed records on a clean close.
//!
//! Format notes handled here:
//! - `<testcase>` children `<failure>`/`<error>`/`<skipped>` carry
//!   `message`/`type` attributes and a text body; `<system-out>` and
//!   `<system-err>` are captured as fallback message sources.
//! - `<flakyFailure>`/`<flakyError>` (nextest retries) and their
//!   `<rerunFailure>`/`<rerunError>` continuation siblings record a
//!   *failed earlier attempt* of a testcase whose final outcome is
//!   `Passed`. They are counted as `flaky` (never as a failure, never
//!   as extra diagnostics) so the exit policy can produce
//!   `PassedWithFlaky` instead of a false-green `Passed`
//!   (VAL-CORE-007). Nested `<system-out>`/`<system-err>` inside them
//!   must not leak into the testcase's own fallback message.
//! - Nameless `<testcase/>` elements (pytest writes one on SIGINT)
//!   are ignored (ADR-021).
//! - Parametrized names `test_x[case-1]` split into name + params so
//!   `TestId` keeps them distinct (VAL-ADAPT1-011).
//! - xunit1 `file`/`line` attributes are 0-based; callers from
//!   pytest pass `line_zero_based: true` to convert to 1-based.

use std::io::Cursor;

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::adapters::{MAX_JUNIT_TESTCASES, cap_message, common, push_warning};
use crate::model::{
    DiagKind, Diagnostic, Ecosystem, Evidence, FieldEvidence, Origin, Outcome, Site, TestId,
};

/// Context the shared parser needs from its caller.
#[derive(Debug, Clone, Copy)]
pub struct JunitCtx<'a> {
    pub ecosystem: Ecosystem,
    /// xunit1 lines are 0-based (pytest); nextest XML has no lines.
    pub line_zero_based: bool,
    /// Repo root for frame classification.
    pub root: &'a str,
}

impl<'a> JunitCtx<'a> {
    pub fn new(ecosystem: Ecosystem) -> Self {
        Self {
            ecosystem,
            line_zero_based: false,
            root: "",
        }
    }
}

/// Result of parsing one JUnit document.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct JunitOutcome {
    pub records: Vec<crate::adapters::TestOutcomeRecord>,
    pub diagnostics: Vec<Diagnostic>,
    /// Truncated input, a read error, or the testcase cap was hit.
    pub incomplete: bool,
    /// Byte offset of the parse error, when truncated/malformed.
    pub error_offset: Option<u64>,
    /// Nameless testcase elements ignored (pytest SIGINT rule).
    pub nameless_ignored: u32,
    /// Testcases whose final outcome is `Passed` but which carry a
    /// `<flakyFailure>`/`<flakyError>` (nextest retries hid a
    /// failure). Counted in `records` as `Passed`; the adapters fold
    /// this into `TestTotals::flaky` so the exit policy yields
    /// `PassedWithFlaky` (VAL-CORE-007).
    pub flaky: u32,
    /// The document closed cleanly and its only defect is a declared
    /// count that disagrees with the parsed testcases. An adapter
    /// with an independent count authority (pytest's terminal
    /// summary, for subtests) may re-verify instead.
    pub count_mismatch_only: bool,
}

#[derive(Default)]
struct CaseBuilder {
    name: Option<String>,
    classname: String,
    file: String,
    line: Option<u32>,
    time_ms: Option<u64>,
    failure_body: String,
    failure_message: String,
    failure_type: String,
    error_body: String,
    error_message: String,
    error_type: String,
    skipped_message: String,
    system_out: String,
    system_err: String,
    has_failure: bool,
    has_error: bool,
    has_skipped: bool,
    /// A `<flakyFailure>`/`<flakyError>` child was seen: this
    /// testcase's final outcome is a pass that hides an earlier
    /// failure (nextest retries).
    has_flaky: bool,
    /// Depth of the open `<flakyFailure>`/`<flakyError>` element
    /// (>0 while inside it). Suppresses capture of its nested
    /// `<system-out>`/`<system-err>` into the testcase fields.
    flaky_depth: u32,
}

/// Unescape the five predefined XML entities plus numeric character
/// references (quick-xml 0.41 no longer unescapes text events).
fn xml_unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some(semi) = s[i..].find(';')
        {
            let ent = &s[i + 1..i + semi];
            let replacement: Option<String> = match ent {
                "lt" => Some("<".to_owned()),
                "gt" => Some(">".to_owned()),
                "quot" => Some("\"".to_owned()),
                "apos" => Some("'".to_owned()),
                "amp" => Some("&".to_owned()),
                _ => {
                    if let Some(num) = ent.strip_prefix("#x").or_else(|| ent.strip_prefix("#X")) {
                        u32::from_str_radix(num, 16)
                            .ok()
                            .and_then(char::from_u32)
                            .map(|c| c.to_string())
                    } else if let Some(num) = ent.strip_prefix('#') {
                        num.parse::<u32>()
                            .ok()
                            .and_then(char::from_u32)
                            .map(|c| c.to_string())
                    } else {
                        None
                    }
                }
            };
            if let Some(r) = replacement {
                out.push_str(&r);
                i += semi + 1;
                continue;
            }
        }
        // Push one full UTF-8 char.
        let ch_len = utf8_len(bytes[i]);
        let end = (i + ch_len).min(bytes.len());
        out.push_str(&s[i..end]);
        i = end;
    }
    out
}

fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else {
        4
    }
}

fn attr_str(e: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<String> {
    for a in e.attributes().with_checks(false) {
        let Ok(a) = a else { continue };
        if a.key.as_ref() == key.as_bytes() {
            if let Ok(v) = a.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                return Some(v.into_owned());
            }
            return Some(String::from_utf8_lossy(&a.value).into_owned());
        }
    }
    None
}

fn split_params(name: &str) -> (String, String) {
    if let Some(open) = name.rfind('[')
        && name.ends_with(']')
        && open + 1 < name.len()
    {
        return (
            name[..open].to_owned(),
            name[open + 1..name.len() - 1].to_owned(),
        );
    }
    (name.to_owned(), String::new())
}

fn parse_time_ms(s: &str) -> Option<u64> {
    let secs: f64 = s.trim().parse().ok()?;
    if secs.is_finite() && secs >= 0.0 {
        Some((secs * 1000.0).round() as u64)
    } else {
        None
    }
}

/// Declared `tests`/`failures`/`errors`/`skipped` counts from a
/// `testsuites`/`testsuite` element, cross-checked against parsed
/// records before a document is trusted as complete.
#[derive(Debug, Default, Clone, Copy)]
struct DeclaredCounts {
    tests: Option<u64>,
    failures: Option<u64>,
    errors: Option<u64>,
    skipped: Option<u64>,
}

fn declared_of(e: &quick_xml::events::BytesStart<'_>) -> DeclaredCounts {
    let count = |key: &str| attr_str(e, key).and_then(|v| v.trim().parse::<u64>().ok());
    DeclaredCounts {
        tests: count("tests"),
        failures: count("failures"),
        errors: count("errors"),
        skipped: count("skipped"),
    }
}

/// Sum declared counts across sibling `testsuites`/`testsuite`
/// elements (per field; absent stays absent).
fn add_declared(dst: &mut DeclaredCounts, src: DeclaredCounts) {
    let add = |slot: &mut Option<u64>, v: Option<u64>| {
        if let Some(v) = v {
            *slot = Some(slot.unwrap_or(0) + v);
        }
    };
    add(&mut dst.tests, src.tests);
    add(&mut dst.failures, src.failures);
    add(&mut dst.errors, src.errors);
    add(&mut dst.skipped, src.skipped);
}

fn structured() -> FieldEvidence {
    FieldEvidence {
        outcome: Evidence::Structured,
        message: Evidence::Structured,
        frames: Evidence::Structured,
        location: Evidence::Structured,
    }
}

/// Parse a whole JUnit document (bounded, panic-free).
pub fn parse_junit(bytes: &[u8], ctx: &JunitCtx<'_>) -> JunitOutcome {
    let mut out = JunitOutcome::default();
    let mut reader = Reader::from_reader(Cursor::new(bytes));
    let mut buf: Vec<u8> = Vec::new();
    let mut suite_name = String::new();
    let mut suite_depth_suite: Vec<String> = Vec::new();
    let mut case: Option<CaseBuilder> = None;
    // Which element's text we are accumulating into.
    let mut text_target: Option<&'static str> = None;
    let mut text_buf = String::new();
    let mut pending_error: Option<(String, String)> = None; // (message, type) for suite-level <error> outside testcase
    // Open-element tracking for EOF truncation detection, plus the
    // counts declared on `testsuites`/`testsuite` elements for the
    // post-parse cross-check (VAL-ADAPT1-008).
    let mut open_testsuites: usize = 0;
    let mut root_declared = DeclaredCounts::default();
    let mut suite_declared = DeclaredCounts::default();

    macro_rules! finish_case {
        () => {
            if let Some(mut c) = case.take() {
                emit_case(&mut out, &mut c, &suite_name, ctx);
            }
        };
    }

    loop {
        if out.records.len() >= MAX_JUNIT_TESTCASES {
            out.incomplete = true;
            out.error_offset = Some(reader.buffer_position());
            break;
        }
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                match tag.as_str() {
                    "testsuites" => {
                        open_testsuites += 1;
                        add_declared(&mut root_declared, declared_of(&e));
                    }
                    "testsuite" => {
                        suite_name = attr_str(&e, "name").unwrap_or_default();
                        suite_depth_suite.push(suite_name.clone());
                        add_declared(&mut suite_declared, declared_of(&e));
                    }
                    "testcase" => {
                        finish_case!();
                        let mut c = CaseBuilder {
                            name: attr_str(&e, "name"),
                            classname: attr_str(&e, "classname").unwrap_or_default(),
                            file: attr_str(&e, "file").unwrap_or_default(),
                            line: attr_str(&e, "line").and_then(|v| v.trim().parse().ok()),
                            time_ms: attr_str(&e, "time").and_then(|v| parse_time_ms(&v)),
                            ..CaseBuilder::default()
                        };
                        if c.name.as_deref().map(str::is_empty).unwrap_or(true) {
                            out.nameless_ignored += 1;
                            c.name = None;
                        }
                        case = Some(c);
                    }
                    "failure" => {
                        text_target = Some("failure");
                        text_buf.clear();
                        if let Some(c) = &mut case {
                            c.has_failure = true;
                            c.failure_message = attr_str(&e, "message").unwrap_or_default();
                            c.failure_type = attr_str(&e, "type").unwrap_or_default();
                        }
                    }
                    "error" => {
                        text_target = Some("error");
                        text_buf.clear();
                        let m = attr_str(&e, "message").unwrap_or_default();
                        let t = attr_str(&e, "type").unwrap_or_default();
                        if let Some(c) = &mut case {
                            c.has_error = true;
                            c.error_message = m;
                            c.error_type = t;
                        } else {
                            pending_error = Some((m, t));
                        }
                    }
                    "skipped" => {
                        text_target = Some("skipped");
                        text_buf.clear();
                        if let Some(c) = &mut case {
                            c.has_skipped = true;
                            c.skipped_message = attr_str(&e, "message").unwrap_or_default();
                        }
                    }
                    // nextest retries: a failed earlier attempt of a
                    // testcase that ultimately passed. The body and
                    // its nested `<system-out>`/`<system-err>` are
                    // *not* the testcase's failure: record the fact
                    // only (VAL-CORE-007). `<rerunFailure>`/
                    // `<rerunError>` follow a real `<failure>`/
                    // `<error>` (test still failing) and carry no new
                    // pass/fail signal, so they are marked flaky-free.
                    "flakyFailure" | "flakyError" => {
                        text_target = Some("flaky");
                        text_buf.clear();
                        if let Some(c) = &mut case {
                            c.has_flaky = true;
                            c.flaky_depth += 1;
                        }
                    }
                    "rerunFailure" | "rerunError" => {
                        text_target = Some("rerun");
                        text_buf.clear();
                        if let Some(c) = &mut case {
                            c.flaky_depth += 1;
                        }
                    }
                    "system-out" => {
                        // Inside a retry element this is the failing
                        // attempt's output, not the passing testcase's
                        // fallback message: skip it.
                        let inside_retry = case.as_ref().is_some_and(|c| c.flaky_depth > 0);
                        text_target = if inside_retry {
                            None
                        } else {
                            Some("system-out")
                        };
                        text_buf.clear();
                    }
                    "system-err" => {
                        let inside_retry = case.as_ref().is_some_and(|c| c.flaky_depth > 0);
                        text_target = if inside_retry {
                            None
                        } else {
                            Some("system-err")
                        };
                        text_buf.clear();
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                if tag == "testsuites" {
                    add_declared(&mut root_declared, declared_of(&e));
                } else if tag == "testsuite" {
                    add_declared(&mut suite_declared, declared_of(&e));
                } else if tag == "testcase" {
                    finish_case!();
                    let mut c = CaseBuilder {
                        name: attr_str(&e, "name"),
                        classname: attr_str(&e, "classname").unwrap_or_default(),
                        file: attr_str(&e, "file").unwrap_or_default(),
                        line: attr_str(&e, "line").and_then(|v| v.trim().parse().ok()),
                        time_ms: attr_str(&e, "time").and_then(|v| parse_time_ms(&v)),
                        ..CaseBuilder::default()
                    };
                    if c.name.as_deref().map(str::is_empty).unwrap_or(true) {
                        out.nameless_ignored += 1;
                        c.name = None;
                    }
                    case = Some(c);
                    finish_case!();
                } else if tag == "skipped"
                    && let Some(c) = &mut case
                {
                    c.has_skipped = true;
                } else if (tag == "flakyFailure" || tag == "flakyError")
                    && let Some(c) = &mut case
                {
                    // Self-closing retry record (no body): still a
                    // hidden failure of a passing testcase.
                    c.has_flaky = true;
                }
            }
            Ok(Event::Text(e)) => {
                if text_target.is_some() {
                    let s = e
                        .decode()
                        .map(|c| c.into_owned())
                        .unwrap_or_else(|_| String::from_utf8_lossy(e.as_ref()).into_owned());
                    text_buf.push_str(&xml_unescape(&s));
                }
            }
            Ok(Event::CData(e)) => {
                if text_target.is_some() {
                    text_buf.push_str(&String::from_utf8_lossy(e.as_ref()));
                }
            }
            Ok(Event::End(e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                match tag.as_str() {
                    "failure" => {
                        if let Some(c) = &mut case {
                            // Several `<failure>` elements in one
                            // testcase (pytest subtests): keep all,
                            // the first holds the real assertion.
                            let body = std::mem::take(&mut text_buf);
                            if c.failure_body.trim().is_empty() {
                                c.failure_body = body;
                            } else if !body.trim().is_empty() {
                                c.failure_body = format!("{}\n{}", c.failure_body, body);
                            }
                        }
                        text_target = None;
                    }
                    "error" => {
                        if let Some(c) = &mut case {
                            c.error_body = std::mem::take(&mut text_buf);
                        } else if let Some((m, t)) = pending_error.take() {
                            let body = std::mem::take(&mut text_buf);
                            let message = if body.trim().is_empty() {
                                m.clone()
                            } else {
                                body.trim().to_owned()
                            };
                            out.diagnostics.push(Diagnostic {
                                origin: Origin::Collection,
                                kind: DiagKind::CollectionError,
                                test: None,
                                error_type: if t.is_empty() { None } else { Some(t) },
                                message: cap_message(message),
                                site: None,
                                frames: Vec::new(),
                                raw_span: None,
                                evidence: structured(),
                            });
                        }
                        text_target = None;
                    }
                    "skipped" => {
                        if let Some(c) = &mut case {
                            if c.skipped_message.is_empty() {
                                c.skipped_message = std::mem::take(&mut text_buf);
                            } else {
                                text_buf.clear();
                            }
                        }
                        text_target = None;
                    }
                    "system-out" => {
                        let inside_retry = case.as_ref().is_some_and(|c| c.flaky_depth > 0);
                        if inside_retry {
                            text_buf.clear();
                        } else if let Some(c) = &mut case {
                            c.system_out = std::mem::take(&mut text_buf);
                        }
                        text_target = None;
                    }
                    "system-err" => {
                        let inside_retry = case.as_ref().is_some_and(|c| c.flaky_depth > 0);
                        if inside_retry {
                            text_buf.clear();
                        } else if let Some(c) = &mut case {
                            c.system_err = std::mem::take(&mut text_buf);
                        }
                        text_target = None;
                    }
                    "flakyFailure" | "flakyError" => {
                        // Retry body ends here; the fact was recorded
                        // when the element opened. Discard the text.
                        text_buf.clear();
                        text_target = None;
                        if let Some(c) = &mut case {
                            c.flaky_depth = c.flaky_depth.saturating_sub(1);
                        }
                    }
                    "rerunFailure" | "rerunError" => {
                        text_buf.clear();
                        text_target = None;
                        if let Some(c) = &mut case {
                            c.flaky_depth = c.flaky_depth.saturating_sub(1);
                        }
                    }
                    "testcase" => finish_case!(),
                    "testsuites" => {
                        open_testsuites = open_testsuites.saturating_sub(1);
                    }
                    "testsuite" => {
                        finish_case!();
                        suite_depth_suite.pop();
                        suite_name = suite_depth_suite.last().cloned().unwrap_or_default();
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => {
                // EOF with any element still open means the document
                // was truncated mid-stream: incomplete, and the
                // still-open testcase (if any) is dropped below —
                // never counted, in particular never as Passed.
                if open_testsuites > 0 || !suite_depth_suite.is_empty() || case.is_some() {
                    out.incomplete = true;
                    if out.error_offset.is_none() {
                        out.error_offset = Some(reader.buffer_position());
                    }
                }
                break;
            }
            Ok(_) => {}
            Err(_) => {
                out.incomplete = true;
                out.error_offset = Some(reader.buffer_position());
                break;
            }
        }
        buf.clear();
    }
    // A case still open when the stream ends (EOF, read error, or
    // the testcase cap) was truncated mid-testcase: drop it without
    // emitting any outcome. Completed earlier cases are retained
    // (VAL-ADAPT1-008). Normally-closed cases never reach here —
    // they were already finished by their end/empty event.
    drop(case.take());

    // Cross-check declared counts (where present) against parsed
    // records: a well-closed document whose declared totals disagree
    // lost cases somewhere and is incomplete, never trusted whole.
    // Truncated documents already carry the truncation diagnostic,
    // so the mismatch detail is only attached on a clean close.
    let mut count_mismatch_detail: Option<String> = None;
    if !out.incomplete {
        let actual_tests = out.records.len() as u64;
        let actual_failures = out
            .records
            .iter()
            .filter(|r| r.outcome == Outcome::Failed)
            .count() as u64;
        let actual_errors = out
            .records
            .iter()
            .filter(|r| r.outcome == Outcome::Errored)
            .count() as u64;
        let actual_skipped = out
            .records
            .iter()
            .filter(|r| r.outcome == Outcome::Skipped)
            .count() as u64;
        // Outermost declaration wins per field; otherwise fall back
        // to the sum over `testsuite` elements.
        let declared_tests = root_declared.tests.or(suite_declared.tests);
        let declared_failures = root_declared.failures.or(suite_declared.failures);
        let declared_errors = root_declared.errors.or(suite_declared.errors);
        let declared_skipped = root_declared.skipped.or(suite_declared.skipped);
        let mut mismatches: Vec<String> = Vec::new();
        let mut check = |name: &str, declared: Option<u64>, actual: u64| {
            if let Some(d) = declared
                && d != actual
            {
                mismatches.push(format!("{name} declared={d} parsed={actual}"));
            }
        };
        check("tests", declared_tests, actual_tests);
        check("failures", declared_failures, actual_failures);
        check("errors", declared_errors, actual_errors);
        check("skipped", declared_skipped, actual_skipped);
        if !mismatches.is_empty() {
            out.incomplete = true;
            if out.error_offset.is_none() {
                out.error_offset = Some(bytes.len() as u64);
            }
            count_mismatch_detail = Some(mismatches.join(" "));
            out.count_mismatch_only = true;
        }
    }

    if out.incomplete {
        let offset = out.error_offset.unwrap_or(0);
        let tail_start = (offset as usize).min(bytes.len());
        let tail: String = String::from_utf8_lossy(&bytes[tail_start..])
            .chars()
            .take(80)
            .collect();
        let mut message = format!("junit parse_error at byte {offset}: {tail}");
        if let Some(detail) = &count_mismatch_detail {
            message.push_str(&format!(" declared counts mismatch: {detail}"));
        }
        out.diagnostics.push(Diagnostic {
            origin: Origin::Harness,
            kind: DiagKind::ParseError,
            test: None,
            error_type: Some("junit_parse_error".to_owned()),
            message: cap_message(message),
            site: None,
            frames: Vec::new(),
            raw_span: None,
            evidence: common::parsed_evidence(),
        });
    }
    out
}

/// Last repo-relative `path.py:N: ...` frame of a pytest traceback
/// (the deepest frame outside site-packages/absolute paths).
pub(crate) fn python_crash_site(body: &str) -> Option<Site> {
    body.lines().rev().find_map(|line| {
        let (file, rest) = line.trim().split_once(".py:")?;
        let (num, _) = rest.split_once(':')?;
        let line_no = num.parse::<u32>().ok()?;
        if file.is_empty()
            || file.starts_with('/')
            || file.contains(' ')
            || file.contains("site-packages")
        {
            return None;
        }
        Some(Site {
            file: format!("{file}.py"),
            line: line_no,
            col: None,
            symbol: None,
        })
    })
}

/// First user frame of a JVM stack trace:
/// `at com.example.CalcTest.fails401(CalcTest.java:8)`. JDK and
/// module-prefixed frames (`at java.base@21/...`,
/// `at app//org.junit...`) are skipped; the file stays the bare
/// source name the JVM prints (no package path is invented).
fn java_stack_site(body: &str) -> Option<Site> {
    for line in body.lines() {
        let t = line.trim();
        let Some(rest) = t.strip_prefix("at ") else {
            continue;
        };
        // Strip any module prefix (`java.base/`, Gradle's `app//`)
        // then skip JDK/JUnit infrastructure frames.
        let effective = rest.rsplit('/').next().unwrap_or(rest);
        const SKIP_PREFIXES: &[&str] = &[
            "java.",
            "jdk.",
            "sun.",
            "com.sun.",
            "org.junit.",
            "org.opentest4j.",
            "org.gradle.",
            "org.apache.",
            "org.codehaus.",
        ];
        if SKIP_PREFIXES.iter().any(|p| effective.starts_with(p)) {
            continue;
        }
        // `(CalcTest.java:8)` tail.
        let open = rest.rfind('(')?;
        let tail = rest[open + 1..].strip_suffix(')')?;
        let (file, line_s) = tail.rsplit_once(':')?;
        if !file.ends_with(".java") && !file.ends_with(".kt") && !file.ends_with(".scala") {
            continue;
        }
        let line_no: u32 = line_s.trim().parse().ok()?;
        if line_no == 0 {
            continue;
        }
        return Some(Site {
            file: file.to_owned(),
            line: line_no,
            col: None,
            symbol: None,
        });
    }
    None
}

fn emit_case(out: &mut JunitOutcome, c: &mut CaseBuilder, suite_name: &str, ctx: &JunitCtx<'_>) {
    let Some(raw_name) = c.name.take() else {
        return;
    };
    if raw_name.is_empty() {
        out.nameless_ignored += 1;
        return;
    }
    let (name, params) = split_params(&raw_name);
    let suite = if !c.classname.is_empty() {
        vec![c.classname.clone()]
    } else if !suite_name.is_empty() {
        vec![suite_name.to_owned()]
    } else {
        Vec::new()
    };
    let test = TestId {
        ecosystem: ctx.ecosystem,
        file: c.file.clone(),
        suite,
        name: name.clone(),
        params,
    };
    let outcome = if c.has_error {
        Outcome::Errored
    } else if c.has_failure {
        Outcome::Failed
    } else if c.has_skipped {
        Outcome::Skipped
    } else {
        Outcome::Passed
    };
    if outcome == Outcome::Passed && c.has_flaky {
        // The runner retried a failure and the last attempt passed:
        // the testcase is recorded `Passed` but counted flaky so no
        // adapter can report a clean verified pass (VAL-CORE-007).
        out.flaky += 1;
    }
    out.records.push(crate::adapters::TestOutcomeRecord {
        test: test.clone(),
        outcome,
        duration_ms: c.time_ms,
    });

    if outcome == Outcome::Failed || outcome == Outcome::Errored {
        let (body, msg_attr, ty) = if c.has_error {
            (
                std::mem::take(&mut c.error_body),
                std::mem::take(&mut c.error_message),
                std::mem::take(&mut c.error_type),
            )
        } else {
            (
                std::mem::take(&mut c.failure_body),
                std::mem::take(&mut c.failure_message),
                std::mem::take(&mut c.failure_type),
            )
        };
        let mut message_src = if body.trim().is_empty() {
            msg_attr.clone()
        } else if ctx.ecosystem == Ecosystem::Python
            && msg_attr.trim().eq_ignore_ascii_case("collection failure")
        {
            let root_cause = body
                .lines()
                .rev()
                .find_map(|l| l.trim_start().strip_prefix("E   "))
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(rc) = root_cause {
                format!("{rc}\n{}", body.trim())
            } else {
                body.trim().to_owned()
            }
        } else {
            body.trim().to_owned()
        };
        if message_src.trim().is_empty() && !c.system_err.trim().is_empty() {
            message_src = c.system_err.trim().to_owned();
        }
        // Rust panic site (nextest bodies) + doctest bundle mapping.
        let (message, panic_site, frames) =
            common::panic_diagnostic(&message_src, &raw_name, ctx.root);
        let case_line = c.line.unwrap_or(0);
        let case_line = if ctx.line_zero_based && !c.file.is_empty() {
            case_line.saturating_add(1)
        } else {
            case_line
        };
        // pytest: the crash frame (`path.py:N: ErrType`, last in the
        // traceback) is where the agent must look; the testcase
        // line is only the `def`.
        let py_crash = if ctx.ecosystem == Ecosystem::Python {
            python_crash_site(&message_src)
        } else {
            None
        };
        let site = if let Some(site) = py_crash {
            Some(site)
        } else if !c.file.is_empty() && case_line > 0 {
            Some(Site {
                file: c.file.clone(),
                line: case_line,
                col: None,
                symbol: None,
            })
        } else if panic_site.is_some() {
            panic_site
        } else {
            // JVM/JS stack site (Maven/Gradle/Playwright bodies,
            // VAL-ADAPT2): first user frame in a Java stack
            // (`at com.example.CalcTest.fails401(CalcTest.java:8)`,
            // skipping JDK/module frames) or the first parsed
            // `at path:L:C` JS frame outside node_modules.
            java_stack_site(&message_src)
                .or_else(|| {
                    frames
                        .iter()
                        .find(|f| {
                            !f.file.contains("node_modules")
                                && (f.file.ends_with(".js")
                                    || f.file.ends_with(".ts")
                                    || f.file.ends_with(".mjs")
                                    || f.file.ends_with(".cjs"))
                        })
                        .map(|f| Site {
                            file: f.file.clone(),
                            line: f.line,
                            col: f.col,
                            symbol: None,
                        })
                })
                .or_else(|| {
                    // Declared file without a line (Gradle): keep the
                    // file rather than dropping the site entirely.
                    if c.file.is_empty() {
                        None
                    } else {
                        Some(Site {
                            file: c.file.clone(),
                            line: case_line,
                            col: None,
                            symbol: None,
                        })
                    }
                })
        };
        out.diagnostics.push(Diagnostic {
            origin: Origin::Test,
            kind: if outcome == Outcome::Errored {
                DiagKind::TestError
            } else {
                DiagKind::TestFailure
            },
            test: Some(test),
            error_type: if ty.is_empty() { None } else { Some(ty) },
            message,
            site,
            frames,
            raw_span: None,
            evidence: structured(),
        });
    }
}

/// The shared JUnit parser as a `Parser` (not a selectable runner;
/// nextest's parser delegates here with the Nextest exit policy).
#[derive(Debug, Default)]
pub struct JunitParser;

impl crate::adapters::Parser for JunitParser {
    fn framework(&self) -> crate::model::Framework {
        crate::model::Framework::Junit
    }

    fn parse(
        &self,
        stdout: &mut dyn std::io::Read,
        stderr: &mut dyn std::io::Read,
        ctx: &crate::adapters::ParseCtx,
    ) -> crate::adapters::ParseResult {
        let _ = crate::adapters::read_stream_bounded(stdout);
        let _ = crate::adapters::read_stream_bounded(stderr);
        let xml = ctx
            .artifacts
            .iter()
            .find(|a| a.name.ends_with(".xml"))
            .map(|a| a.bytes.as_slice())
            .unwrap_or(&[]);
        let res = parse_junit(xml, &JunitCtx::new(Ecosystem::Other));
        let mut warnings = Vec::new();
        if res.incomplete {
            push_warning(&mut warnings, "parse_error");
        }
        let totals = crate::adapters::TestTotals {
            flaky: res.flaky,
            ..crate::adapters::TestTotals::from_outcomes(&res.records)
        };
        let facts = crate::adapters::ParsedFacts {
            failures: totals.failures(),
            error_diagnostics: res
                .diagnostics
                .iter()
                .filter(|d| d.origin == Origin::Collection)
                .count() as u32,
            tests_run: totals.executed(),
            incomplete: res.incomplete,
            flaky: totals.flaky,
        };
        let (candidate, agreement) =
            crate::adapters::ExitPolicy::Junit.assess(ctx.exit, ctx.invocation, facts);
        let min_evidence = crate::adapters::min_evidence_of(&res.diagnostics, Evidence::Structured);
        crate::adapters::ParseResult {
            diagnostics: res.diagnostics,
            outcomes: res.records,
            totals,
            candidate_verdict: candidate,
            exit_agreement: agreement,
            min_evidence,
            doctests_complete: true,
            incomplete: res.incomplete,
            warnings,
            lint_warnings: 0,
        }
    }

    fn exit_policy(&self) -> crate::adapters::ExitPolicy {
        crate::adapters::ExitPolicy::Junit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pytest_junit_collection_failure_surfaces_root_cause_error_line() {
        let xml = br#"<?xml version="1.0" encoding="utf-8"?>
<testsuite name="pytest" tests="1" errors="1" failures="0" skipped="0">
  <testcase classname="" name="tests.test_itsdangerous.test_timed" file="tests/test_itsdangerous/test_timed.py" line="0" time="0.00">
    <error message="collection failure">ImportError while importing test module '/tmp/test_timed.py'.
tests/test_itsdangerous/test_timed.py:7: in &lt;module&gt;
    from freezegun import freeze_time
E   ModuleNotFoundError: No module named 'freezegun'</error>
  </testcase>
</testsuite>"#;
        let ctx = JunitCtx {
            ecosystem: Ecosystem::Python,
            root: "",
            line_zero_based: true,
        };
        let out = parse_junit(xml, &ctx);
        assert_eq!(out.diagnostics.len(), 1);
        let first_line = out.diagnostics[0].message.lines().next().unwrap_or("");
        assert_eq!(
            first_line,
            "ModuleNotFoundError: No module named 'freezegun'"
        );
    }
}
