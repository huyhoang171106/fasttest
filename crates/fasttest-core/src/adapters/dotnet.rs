//! dotnet TRX parser (VAL-ADAPT2-001): `dotnet test --logger
//! trx` results XML (`<UnitTestResult testName outcome
//! duration>` under the `VisualStudio/TeamTest/2010` default
//! namespace, usually with a UTF-8 BOM). Live-verified on
//! dotnet SDK 8.0.428 + xUnit:
//! - `testName` is fully qualified with inline parameters
//!   (`Probe.CalcTests.Adds(a: 1, b: 2, c: 3)`); the
//!   `TestDefinitions` map supplies the class name for the
//!   suite, name/params split at the parameter parens.
//! - Failure detail lives in
//!   `Output/ErrorInfo/{Message,StackTrace}`; the first
//!   `in /abs/File.cs:line N` stack line is the site.
//! - Outcomes: Passed/Failed/Error/NotExecuted/Timeout.
//! - No TRX (build failure, timeout kill): console text
//!   (`  Failed <name> [x ms]`, `error CS1234: msg` lines) at
//!   `parsed` evidence.

use std::collections::BTreeMap;
use std::io::{Cursor, Read};

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::adapters::common::{parsed_evidence, structured_evidence};
use crate::adapters::{
    ExitPolicy, ParseCtx, ParseResult, ParsedFacts, TestOutcomeRecord, TestTotals, cap_message,
    min_evidence_of, push_warning, read_stream_bounded, split_lines_lossy, stderr_tail,
    synthesize_contradictions,
};
use crate::distill::frames::classify_frame_path;
use crate::model::{
    DiagKind, Diagnostic, Ecosystem, Evidence, Frame, Framework, Origin, Outcome, Site, TestId,
};

/// The dotnet TRX parser.
#[derive(Debug, Default)]
pub struct DotnetParser;

struct ResultBuilder {
    test_name: String,
    test_id: String,
    outcome: String,
    duration: String,
    message: String,
    stack: String,
    stdout: String,
}

#[derive(Default)]
struct TrxOutcome {
    records: Vec<TestOutcomeRecord>,
    diagnostics: Vec<Diagnostic>,
    incomplete: bool,
    declared_total: Option<u64>,
}

fn strip_bom(bytes: &[u8]) -> &[u8] {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        &bytes[3..]
    } else {
        bytes
    }
}

fn local_name(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    match s.rsplit_once(':') {
        Some((_, local)) => local.to_owned(),
        None => s.into_owned(),
    }
}

fn attr(e: &quick_xml::events::BytesStart<'_>, key: &str) -> Option<String> {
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

fn xml_unescape(s: &str) -> String {
    // quick-xml hands back escaped text in this version; reuse
    // the five predefined entities plus numeric references.
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(semi) = after.find(';') else {
            out.push('&');
            rest = after;
            break;
        };
        let ent = &after[..semi];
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
        match replacement {
            Some(r) => out.push_str(&r),
            None => {
                out.push('&');
                out.push_str(ent);
                out.push(';');
            }
        }
        rest = &after[semi + 1..];
    }
    out.push_str(rest);
    out
}

/// `00:00:01.2345678` TRX duration -> milliseconds.
fn parse_duration_ms(s: &str) -> Option<u64> {
    let mut parts = s.rsplitn(3, ':');
    let secs_frac = parts.next()?;
    let mins: u64 = parts.next()?.parse().ok()?;
    let hours: u64 = parts.next().unwrap_or("0").parse().ok()?;
    let secs: f64 = secs_frac.parse().ok()?;
    if !secs.is_finite() {
        return None;
    }
    Some(((hours * 3600 + mins * 60) as f64 + secs).mul_add(1000.0, 0.0) as u64)
}

/// Split `Probe.CalcTests.Adds(a: 1, b: 2)` into
/// (classname, method, params).
fn split_test_name(test_name: &str) -> (String, String, String) {
    let (head, params) = match (test_name.find('('), test_name.rfind(')')) {
        (Some(open), Some(close)) if close > open && close == test_name.len() - 1 => {
            (&test_name[..open], test_name[open + 1..close].to_owned())
        }
        _ => (test_name, String::new()),
    };
    match head.rsplit_once('.') {
        Some((class, method)) if !class.is_empty() && !method.is_empty() => {
            (class.to_owned(), method.to_owned(), params)
        }
        _ => (String::new(), head.to_owned(), params),
    }
}

fn rel_file(path: &str, root: &str) -> String {
    if !root.is_empty() {
        let prefix = format!("{}/", root.trim_end_matches('/'));
        if let Some(rel) = path.strip_prefix(&prefix) {
            return rel.to_owned();
        }
    }
    path.to_owned()
}

/// `   at Probe.CalcTests.Fails401() in /abs/UnitTest1.cs:line 9`
/// -> (func, file, line).
fn parse_trx_stack_line(line: &str, root: &str) -> Option<(String, String, u32)> {
    let t = line.trim();
    // Func text is everything before ` in <path>`.
    let marker = " in ";
    let idx = t.rfind(marker)?;
    let func_head = &t[..idx];
    let loc = t[idx + marker.len()..].trim();
    // loc = `path:line N` or `path:12`.
    let (path, line_no) = if let Some((p, rest)) = loc.rsplit_once(':') {
        if let Some(num) = rest.strip_prefix("line ") {
            (p, num.trim().parse::<u32>().ok()?)
        } else if let Ok(n) = rest.trim().parse::<u32>() {
            (p, n)
        } else {
            return None;
        }
    } else {
        return None;
    };
    if !path.ends_with(".cs") {
        return None;
    }
    let func = func_head.strip_prefix("at ").unwrap_or(func_head).trim();
    Some((func.to_owned(), rel_file(path, root), line_no))
}

fn parse_trx(bytes: &[u8], root: &str) -> TrxOutcome {
    let bytes = strip_bom(bytes);
    let mut out = TrxOutcome::default();
    let mut reader = Reader::from_reader(Cursor::new(bytes));
    reader.config_mut().trim_text(false);
    let mut buf: Vec<u8> = Vec::new();
    // testId -> (definition name, className)
    let mut definitions: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut pending_def_id: Option<String> = None;
    let mut pending_def_name: String = String::new();
    let mut results: Vec<ResultBuilder> = Vec::new();
    let mut current: Option<ResultBuilder> = None;
    let mut text_target: Option<&'static str> = None;
    let mut text_buf = String::new();
    let mut open_results = 0usize;
    let mut errored = false;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let tag = local_name(e.name().as_ref());
                match tag.as_str() {
                    "Results" => open_results += 1,
                    "UnitTestResult" => {
                        current = Some(ResultBuilder {
                            test_name: attr(&e, "testName").unwrap_or_default(),
                            test_id: attr(&e, "testId").unwrap_or_default(),
                            outcome: attr(&e, "outcome").unwrap_or_default(),
                            duration: attr(&e, "duration").unwrap_or_default(),
                            message: String::new(),
                            stack: String::new(),
                            stdout: String::new(),
                        });
                    }
                    "UnitTest" => {
                        pending_def_id = attr(&e, "id");
                        pending_def_name = attr(&e, "name").unwrap_or_default();
                    }
                    "TestMethod" => {
                        let class = attr(&e, "className").unwrap_or_default();
                        if let Some(id) = &pending_def_id {
                            definitions.insert(id.clone(), (pending_def_name.clone(), class));
                        }
                    }
                    "Message" => {
                        text_target = Some("message");
                        text_buf.clear();
                    }
                    "StackTrace" => {
                        text_target = Some("stack");
                        text_buf.clear();
                    }
                    "StdOut" => {
                        text_target = Some("stdout");
                        text_buf.clear();
                    }
                    "Counters" => {
                        if let Some(total) =
                            attr(&e, "total").and_then(|v| v.trim().parse::<u64>().ok())
                        {
                            out.declared_total = Some(total);
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let tag = local_name(e.name().as_ref());
                if tag == "UnitTestResult" {
                    results.push(ResultBuilder {
                        test_name: attr(&e, "testName").unwrap_or_default(),
                        test_id: attr(&e, "testId").unwrap_or_default(),
                        outcome: attr(&e, "outcome").unwrap_or_default(),
                        duration: attr(&e, "duration").unwrap_or_default(),
                        message: String::new(),
                        stack: String::new(),
                        stdout: String::new(),
                    });
                } else if tag == "Counters"
                    && let Some(total) =
                        attr(&e, "total").and_then(|v| v.trim().parse::<u64>().ok())
                {
                    out.declared_total = Some(total);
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
                let tag = local_name(e.name().as_ref());
                match tag.as_str() {
                    "Results" => open_results = open_results.saturating_sub(1),
                    "UnitTestResult" => {
                        if let Some(r) = current.take() {
                            results.push(r);
                        }
                    }
                    "UnitTest" => {
                        pending_def_id = None;
                        pending_def_name.clear();
                    }
                    "Message" => {
                        if let Some(r) = &mut current {
                            r.message = std::mem::take(&mut text_buf);
                        }
                        text_target = None;
                    }
                    "StackTrace" => {
                        if let Some(r) = &mut current {
                            r.stack = std::mem::take(&mut text_buf);
                        }
                        text_target = None;
                    }
                    "StdOut" => {
                        if let Some(r) = &mut current {
                            r.stdout = std::mem::take(&mut text_buf);
                        }
                        text_target = None;
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) => {
                if open_results > 0 || current.is_some() {
                    out.incomplete = true;
                }
                break;
            }
            Ok(_) => {}
            Err(_) => {
                out.incomplete = true;
                errored = true;
                break;
            }
        }
        buf.clear();
    }
    if errored {
        out.incomplete = true;
    }
    // A result still open at EOF is truncated mid-record: drop it.
    let _ = current.take();

    for r in &results {
        let (def_class, def_name) = if r.test_id.is_empty() {
            (String::new(), String::new())
        } else {
            definitions.get(&r.test_id).cloned().unwrap_or_default()
        };
        let (class_from_name, method, params) = split_test_name(&r.test_name);
        let class = if !def_class.is_empty() {
            def_class.clone()
        } else {
            class_from_name
        };
        let method = if !def_name.is_empty() && params.is_empty() {
            // Definition name is the bare method; testName may
            // carry params the split already extracted.
            let (_, m, _) = split_test_name(&def_name);
            if m.is_empty() { method } else { m }
        } else {
            method
        };
        let test = TestId {
            ecosystem: Ecosystem::Dotnet,
            file: String::new(),
            suite: if class.is_empty() {
                Vec::new()
            } else {
                vec![class.clone()]
            },
            name: method.clone(),
            params,
        };
        let outcome = match r.outcome.as_str() {
            "Passed" => Outcome::Passed,
            "Failed" => Outcome::Failed,
            "Error" => Outcome::Errored,
            "Timeout" => Outcome::Timeout,
            "NotExecuted" | "NotRunnable" | "Inconclusive" => Outcome::Skipped,
            _ => Outcome::NotRun,
        };
        out.records.push(TestOutcomeRecord {
            test: test.clone(),
            outcome,
            duration_ms: parse_duration_ms(&r.duration),
        });
        if outcome == Outcome::Failed || outcome == Outcome::Errored {
            let mut frames: Vec<Frame> = Vec::new();
            let mut site: Option<Site> = None;
            for line in r.stack.lines() {
                if let Some((func, file, line_no)) = parse_trx_stack_line(line, root) {
                    if site.is_none() {
                        site = Some(Site {
                            file: file.clone(),
                            line: line_no,
                            col: None,
                            symbol: None,
                        });
                    }
                    if frames.len() < 64 {
                        let origin = classify_frame_path(&file, root, &[]);
                        frames.push(Frame {
                            file,
                            line: line_no,
                            col: None,
                            func: Some(cap_message(func)),
                            origin,
                        });
                    }
                }
            }
            let mut message = r.message.trim().to_owned();
            if !r.stack.trim().is_empty() {
                if !message.is_empty() {
                    message.push('\n');
                }
                message.push_str(r.stack.trim());
            }
            if message.trim().is_empty() && !r.stdout.trim().is_empty() {
                message = r.stdout.trim().to_owned();
            }
            out.diagnostics.push(Diagnostic {
                origin: Origin::Test,
                kind: if outcome == Outcome::Errored {
                    DiagKind::TestError
                } else {
                    DiagKind::TestFailure
                },
                test: Some(test),
                error_type: Some(r.outcome.clone()),
                message: cap_message(if message.trim().is_empty() {
                    format!("{method} failed")
                } else {
                    message
                }),
                site,
                frames,
                raw_span: None,
                evidence: structured_evidence(),
            });
        }
    }
    // Declared-count cross-check (clean close only), mirroring
    // the shared JUnit reader's rule.
    if !out.incomplete
        && let Some(total) = out.declared_total
        && total != out.records.len() as u64
    {
        out.incomplete = true;
        out.diagnostics.push(Diagnostic {
            origin: Origin::Harness,
            kind: DiagKind::ParseError,
            test: None,
            error_type: Some("trx_parse_error".to_owned()),
            message: cap_message(format!(
                "trx declared total={total} parsed={}",
                out.records.len()
            )),
            site: None,
            frames: Vec::new(),
            raw_span: None,
            evidence: parsed_evidence(),
        });
    }
    if out.incomplete
        && !out
            .diagnostics
            .iter()
            .any(|d| d.error_type.as_deref() == Some("trx_parse_error"))
    {
        out.diagnostics.push(Diagnostic {
            origin: Origin::Harness,
            kind: DiagKind::ParseError,
            test: None,
            error_type: Some("trx_parse_error".to_owned()),
            message: cap_message("trx parse_error: truncated document".to_owned()),
            site: None,
            frames: Vec::new(),
            raw_span: None,
            evidence: parsed_evidence(),
        });
    }
    out
}

impl crate::adapters::Parser for DotnetParser {
    fn framework(&self) -> Framework {
        Framework::Dotnet
    }

    fn exit_policy(&self) -> ExitPolicy {
        ExitPolicy::Junit
    }

    fn parse(&self, stdout: &mut dyn Read, stderr: &mut dyn Read, ctx: &ParseCtx) -> ParseResult {
        let (out_bytes, out_over) = read_stream_bounded(stdout);
        let (err_bytes, err_over) = read_stream_bounded(stderr);
        let mut warnings: Vec<String> = Vec::new();
        let mut incomplete = out_over || err_over;
        let mut outcomes: Vec<TestOutcomeRecord> = Vec::new();
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        let mut structured = false;

        let mut trxs: Vec<&Vec<u8>> = Vec::new();
        for art in &ctx.artifacts {
            if art.name.ends_with(".trx") && !art.bytes.is_empty() && !trxs.contains(&&art.bytes) {
                trxs.push(&art.bytes);
            }
        }
        for bytes in &trxs {
            let res = parse_trx(bytes, &ctx.root);
            structured = true;
            incomplete |= res.incomplete;
            if res.incomplete {
                push_warning(&mut warnings, "parse_error");
            }
            outcomes.extend(res.records);
            diagnostics.extend(res.diagnostics);
        }
        if !structured {
            push_warning(&mut warnings, "artifact_missing_text_fallback");
            dotnet_text(
                &out_bytes,
                &err_bytes,
                &ctx.root,
                &mut outcomes,
                &mut diagnostics,
            );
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
        let (candidate, agreement) = ExitPolicy::Junit.assess(ctx.exit, ctx.invocation, facts);
        let fallback = if structured {
            Evidence::Structured
        } else {
            Evidence::Parsed
        };
        let mut result = ParseResult {
            diagnostics,
            outcomes,
            totals,
            candidate_verdict: candidate,
            exit_agreement: agreement,
            min_evidence: Evidence::Structured,
            doctests_complete: true,
            incomplete,
            warnings,
            lint_warnings: 0,
        };
        result.min_evidence = min_evidence_of(&result.diagnostics, fallback);
        synthesize_contradictions(&mut result, &stderr_tail(&err_bytes, 8192));
        result
    }
}

/// Console fallback: `  Failed Probe.CalcTests.Fails401 [1 ms]`
/// lines with indented error text, and MSBuild
/// `path/File.cs(9,5): error CS1234: msg` build errors.
fn dotnet_text(
    out_bytes: &[u8],
    err_bytes: &[u8],
    root: &str,
    outcomes: &mut Vec<TestOutcomeRecord>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let lines: Vec<(String, u64, u64)> = split_lines_lossy(out_bytes)
        .into_iter()
        .chain(split_lines_lossy(err_bytes))
        .collect();
    let mut i = 0usize;
    while i < lines.len() {
        let (line, _, _) = &lines[i];
        let t = line.trim();
        // Build error: `/path/File.cs(9,5): error CS0246: ...`
        if let Some(diag) = parse_cs_error(t, root) {
            diagnostics.push(diag);
            i += 1;
            continue;
        }
        for (prefix, outcome) in [
            ("Failed ", Outcome::Failed),
            ("Passed ", Outcome::Passed),
            ("Skipped ", Outcome::Skipped),
        ] {
            if let Some(rest) = t.strip_prefix(prefix) {
                let name = rest
                    .trim()
                    .trim_end_matches(|c: char| {
                        c.is_ascii_digit()
                            || c == ' '
                            || c == '['
                            || c == ']'
                            || c == 'm'
                            || c == 's'
                            || c == '('
                            || c == ')'
                    })
                    .trim()
                    .to_owned();
                // Name ends at the ` [duration]` suffix.
                let name = name.split(" [").next().unwrap_or(&name).trim().to_owned();
                if name.is_empty() || name.contains(' ') {
                    continue;
                }
                let (class, method, params) = split_test_name(&name);
                let test = TestId {
                    ecosystem: Ecosystem::Dotnet,
                    file: String::new(),
                    suite: if class.is_empty() {
                        Vec::new()
                    } else {
                        vec![class]
                    },
                    name: method.clone(),
                    params,
                };
                outcomes.push(TestOutcomeRecord {
                    test: test.clone(),
                    outcome,
                    duration_ms: None,
                });
                if outcome == Outcome::Failed {
                    let mut detail: Vec<String> = Vec::new();
                    for (next, _, _) in lines.iter().skip(i + 1).take(8) {
                        let nt = next.trim();
                        if nt.is_empty()
                            || nt.starts_with("Failed ")
                            || nt.starts_with("Passed ")
                            || nt.starts_with("Skipped ")
                            || nt.starts_with("error ")
                        {
                            break;
                        }
                        detail.push(nt.to_owned());
                    }
                    diagnostics.push(Diagnostic {
                        origin: Origin::Test,
                        kind: DiagKind::TestFailure,
                        test: Some(test),
                        error_type: None,
                        message: cap_message(if detail.is_empty() {
                            format!("{method} failed")
                        } else {
                            detail.join("\n")
                        }),
                        site: None,
                        frames: Vec::new(),
                        raw_span: None,
                        evidence: parsed_evidence(),
                    });
                }
                break;
            }
        }
        i += 1;
    }
}

fn parse_cs_error(t: &str, root: &str) -> Option<Diagnostic> {
    // `path/File.cs(9,5): error CS0246: message`
    let open = t.find(".cs(")?;
    let head = &t[..open];
    let file = head.split_whitespace().last().unwrap_or(head);
    let rest = &t[open + 4..];
    let close = rest.find(')')?;
    let mut nums = rest[..close].split(',');
    let l: u32 = nums.next()?.trim().parse().ok()?;
    let c: Option<u32> = nums.next().and_then(|s| s.trim().parse().ok());
    let msg_part = rest[close + 1..].trim().strip_prefix(':')?.trim();
    let msg_part = msg_part.strip_prefix("error")?.trim();
    let (code, message) = match msg_part.split_once(':') {
        Some((code, msg)) => (code.trim().to_owned(), msg.trim().to_owned()),
        None => ("CS".to_owned(), msg_part.to_owned()),
    };
    Some(Diagnostic {
        origin: Origin::Build,
        kind: DiagKind::CompileError,
        test: None,
        error_type: Some(code),
        message: cap_message(message),
        site: Some(Site {
            file: rel_file(file, root),
            line: l,
            col: c,
            symbol: None,
        }),
        frames: Vec::new(),
        raw_span: None,
        evidence: parsed_evidence(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trx_duration_and_split() {
        assert_eq!(parse_duration_ms("00:00:01.2345000"), Some(1234));
        assert_eq!(parse_duration_ms("00:00:00.0001278"), Some(0));
        let (class, method, params) = split_test_name("Probe.CalcTests.Adds(a: 1, b: 2, c: 3)");
        assert_eq!(class, "Probe.CalcTests");
        assert_eq!(method, "Adds");
        assert_eq!(params, "a: 1, b: 2, c: 3");
    }
}
