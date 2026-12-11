//! Shared Tier-2 JUnit-family parser for Maven, Gradle and
//! Playwright (VAL-ADAPT2-001): all three write JUnit XML
//! (`TEST-*.xml` surefire/test-results reports, playwright's
//! junit reporter file) discovered by mtime freshness in the
//! supervisor (glob artifacts) — the shared `parse_junit`
//! reader therefore drives every one of them, so totals cannot
//! diverge between adapters.
//!
//! When no XML artifact survives (timeout kill before the
//! reporter flush, compile failure before any test ran, or a
//! user `--reporter` collision), each runner's console text is
//! the fallback at `parsed` evidence:
//! - Maven: `[ERROR] <FQCN>.<method> ... <<< FAILURE!` headers
//!   plus `path/File.java:[l,c] msg` javac lines.
//! - Gradle: `<Class> > <method>() FAILED` summary lines plus
//!   `path/File.java:N: error: msg` compiler lines.
//! - Playwright: list-reporter `✓`/`✘` markers and the closing
//!   failed-list (`path:L:C › suite › title` lines).

use std::io::Read;

use crate::adapters::common::parsed_evidence;
use crate::adapters::junit::{JunitCtx, parse_junit};
use crate::adapters::{
    ExitInfo, ExitPolicy, ParseCtx, ParseResult, ParsedFacts, TestOutcomeRecord, TestTotals,
    cap_message, min_evidence_of, push_warning, read_stream_bounded, stderr_tail,
    synthesize_contradictions,
};
use crate::model::{
    DiagKind, Diagnostic, Ecosystem, Evidence, ExitAgreement, Framework, Origin, Outcome, Site,
    TestId, Verdict,
};

/// Which JUnit-family runner a parse is for (text fallback grammar).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JunitFwKind {
    Maven,
    Gradle,
    Playwright,
}

fn dedup_artifacts(ctx: &ParseCtx) -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = Vec::new();
    for art in &ctx.artifacts {
        if art.name.ends_with(".xml") && !art.bytes.is_empty() && !out.contains(&art.bytes) {
            out.push(art.bytes.clone());
        }
    }
    out
}

/// Shared parse for the three JUnit-family Tier-2 adapters.
pub fn parse_junit_fw(
    kind: JunitFwKind,
    framework: Framework,
    ecosystem: Ecosystem,
    stdout: &mut dyn Read,
    stderr: &mut dyn Read,
    ctx: &ParseCtx,
) -> ParseResult {
    let (out_bytes, out_over) = read_stream_bounded(stdout);
    let (err_bytes, err_over) = read_stream_bounded(stderr);
    let mut warnings: Vec<String> = Vec::new();
    let mut incomplete = out_over || err_over;
    let mut outcomes: Vec<TestOutcomeRecord> = Vec::new();
    let mut diagnostics: Vec<Diagnostic> = Vec::new();

    let xmls = dedup_artifacts(ctx);
    let mut parsed_xml = false;
    // Retried-then-passed testcases from the shared JUnit parser
    // (`<flakyFailure>`/`<flakyError>`), VAL-CORE-007.
    let mut flaky = 0u32;
    if !xmls.is_empty() {
        parsed_xml = true;
        let jctx = JunitCtx {
            ecosystem,
            root: &ctx.root,
            ..JunitCtx::new(ecosystem)
        };
        for xml in &xmls {
            let res = parse_junit(xml, &jctx);
            flaky += res.flaky;
            incomplete |= res.incomplete;
            if res.incomplete {
                push_warning(&mut warnings, "parse_error");
            }
            if res.nameless_ignored > 0 {
                push_warning(&mut warnings, "nameless_testcase_ignored");
            }
            outcomes.extend(res.records);
            diagnostics.extend(res.diagnostics);
        }
    } else {
        push_warning(&mut warnings, "junit_missing_text_fallback");
        let text = String::from_utf8_lossy(&out_bytes).into_owned()
            + "\n"
            + &String::from_utf8_lossy(&err_bytes);
        match kind {
            JunitFwKind::Maven => maven_text(&text, &ctx.root, &mut outcomes, &mut diagnostics),
            JunitFwKind::Gradle => gradle_text(&text, &ctx.root, &mut outcomes, &mut diagnostics),
            JunitFwKind::Playwright => playwright_text(&text, &mut outcomes, &mut diagnostics),
        }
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
    let (mut candidate, mut agreement) = ExitPolicy::Junit.assess(ctx.exit, ctx.invocation, facts);
    // Playwright: an import-time throw leaves a clean empty XML
    // but an `Error:` block on stdout — a collection failure,
    // not NoTests. Only the bare `Error: No tests found`
    // report maps to NoTests (mirroring vitest/jest).
    if kind == JunitFwKind::Playwright
        && parsed_xml
        && totals.recorded() == 0
        && diagnostics.is_empty()
    {
        let combined = String::from_utf8_lossy(&out_bytes).into_owned()
            + "\n"
            + &String::from_utf8_lossy(&err_bytes);
        if let Some(message) = playwright_collection_error(&combined) {
            diagnostics.push(Diagnostic {
                origin: Origin::Collection,
                kind: DiagKind::CollectionError,
                test: None,
                error_type: Some("collection_error".to_owned()),
                message: cap_message(message),
                site: None,
                frames: Vec::new(),
                raw_span: None,
                evidence: parsed_evidence(),
            });
            candidate = Verdict::Failed;
            agreement = ExitAgreement::Agrees;
        }
    }
    if kind == JunitFwKind::Playwright
        && parsed_xml
        && !incomplete
        && totals.recorded() == 0
        && diagnostics.is_empty()
        && matches!(ctx.exit, ExitInfo::Code(_))
    {
        candidate = Verdict::NoTests;
        agreement = ExitAgreement::Agrees;
    }
    let fallback = if parsed_xml {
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
        min_evidence: min_evidence_of(&[], fallback),
        doctests_complete: true,
        incomplete,
        warnings,
        lint_warnings: 0,
    };
    result.min_evidence = min_evidence_of(&result.diagnostics, fallback);
    synthesize_contradictions(&mut result, &stderr_tail(&err_bytes, 8192));
    let _ = framework;
    result
}

fn java_test_id(ecosystem: Ecosystem, classname: &str, name: &str) -> TestId {
    // Strip a trailing `()` display suffix (gradle names) and
    // split surefire `method[params]` shapes via the junit
    // convention (name[params] with the bracket at the end).
    let name = name.strip_suffix("()").unwrap_or(name);
    let (name, params) = match name.rfind('[') {
        Some(i) if name.ends_with(']') && i + 1 < name.len() => {
            (name[..i].to_owned(), name[i + 1..name.len() - 1].to_owned())
        }
        _ => (name.to_owned(), String::new()),
    };
    TestId {
        ecosystem,
        file: String::new(),
        suite: if classname.is_empty() {
            Vec::new()
        } else {
            vec![classname.to_owned()]
        },
        name,
        params,
    }
}

/// `[ERROR] <path>.java:[l,c] message` (javac through Maven) and
/// `<path>.java:N: error: message` (through Gradle) lines.
fn javac_site(line: &str) -> Option<(String, u32, Option<u32>, String)> {
    let t = line.trim();
    // Only `[ERROR]` is an error; `[WARNING]`/`[INFO]` javac lines
    // (deprecation, unchecked) appear in passing builds.
    if t.starts_with('[') && !t.starts_with("[ERROR] ") {
        return None;
    }
    // Maven: `[ERROR] /abs/File.java:[12,5] msg`
    let body = t.strip_prefix("[ERROR] ").unwrap_or(t);
    if let Some(idx) = body.find(".java:[") {
        let (head, rest) = body.split_at(idx + ".java".len());
        let inner = rest.strip_prefix(":[")?;
        let close = inner.find(']')?;
        let mut nums = inner[..close].split(',');
        let l: u32 = nums.next()?.trim().parse().ok()?;
        let c = nums.next().and_then(|s| s.trim().parse().ok());
        let msg = inner[close + 1..].trim().trim_start_matches(':').trim();
        let file = head.split_whitespace().last().unwrap_or(head);
        return Some((file.to_owned(), l, c, msg.to_owned()));
    }
    // Gradle: `/abs/File.java:12: error: msg`
    if let Some(idx) = body.find(".java:") {
        let (head, rest) = body.split_at(idx + ".java".len());
        let rest = rest.strip_prefix(':')?;
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        let l: u32 = digits.parse().ok()?;
        let msg = rest[digits.len()..].trim().trim_start_matches(':').trim();
        if msg.starts_with("error") || body.contains("error:") {
            let file = head.split_whitespace().last().unwrap_or(head);
            return Some((file.to_owned(), l, None, msg.to_owned()));
        }
    }
    None
}

fn maven_text(
    text: &str,
    root: &str,
    outcomes: &mut Vec<TestOutcomeRecord>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let mut saw_compile = false;
    for line in text.lines() {
        if line.contains("COMPILATION ERROR") {
            saw_compile = true;
        }
        if let Some((file, l, c, msg)) = javac_site(line) {
            saw_compile = true;
            diagnostics.push(Diagnostic {
                origin: Origin::Build,
                kind: DiagKind::CompileError,
                test: None,
                error_type: Some("maven_compile_error".to_owned()),
                message: cap_message(msg),
                site: Some(Site {
                    file: rel_java(&file, root),
                    line: l,
                    col: c,
                    symbol: None,
                }),
                frames: Vec::new(),
                raw_span: None,
                evidence: parsed_evidence(),
            });
            continue;
        }
        // `[ERROR] com.example.CalcTest.fails401 -- Time elapsed: .. <<< FAILURE!`
        let t = line.trim();
        let Some(rest) = t.strip_prefix("[ERROR] ") else {
            continue;
        };
        let Some((head, _)) = rest.split_once(" -- Time elapsed:") else {
            continue;
        };
        if !(rest.contains("<<< FAILURE!") || rest.contains("<<< ERROR!")) {
            continue;
        }
        let errored = rest.contains("<<< ERROR!");
        let (classname, method) = match head.rsplit_once('.') {
            Some((c, m)) => (c.to_owned(), m.to_owned()),
            None => (String::new(), head.to_owned()),
        };
        let test = java_test_id(Ecosystem::Jvm, &classname, &method);
        outcomes.push(TestOutcomeRecord {
            test: test.clone(),
            outcome: if errored {
                Outcome::Errored
            } else {
                Outcome::Failed
            },
            duration_ms: None,
        });
        diagnostics.push(Diagnostic {
            origin: Origin::Test,
            kind: if errored {
                DiagKind::TestError
            } else {
                DiagKind::TestFailure
            },
            test: Some(test),
            error_type: None,
            message: cap_message(format!("{classname}.{method}")),
            site: None,
            frames: Vec::new(),
            raw_span: None,
            evidence: parsed_evidence(),
        });
    }
    if saw_compile && !diagnostics.iter().any(|d| d.origin == Origin::Build) {
        diagnostics.push(Diagnostic {
            origin: Origin::Build,
            kind: DiagKind::CompileError,
            test: None,
            error_type: Some("maven_compile_error".to_owned()),
            message: cap_message("maven compilation failure (see raw output)".to_owned()),
            site: None,
            frames: Vec::new(),
            raw_span: None,
            evidence: parsed_evidence(),
        });
    }
}

fn rel_java(file: &str, root: &str) -> String {
    if !root.is_empty() {
        let prefix = format!("{}/", root.trim_end_matches('/'));
        if let Some(rel) = file.strip_prefix(&prefix) {
            return rel.to_owned();
        }
    }
    file.to_owned()
}

fn gradle_text(
    text: &str,
    root: &str,
    outcomes: &mut Vec<TestOutcomeRecord>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let lines: Vec<&str> = text.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        if let Some((file, l, c, msg)) = javac_site(line) {
            diagnostics.push(Diagnostic {
                origin: Origin::Build,
                kind: DiagKind::CompileError,
                test: None,
                error_type: Some("gradle_compile_error".to_owned()),
                message: cap_message(msg),
                site: Some(Site {
                    file: rel_java(&file, root),
                    line: l,
                    col: c,
                    symbol: None,
                }),
                frames: Vec::new(),
                raw_span: None,
                evidence: parsed_evidence(),
            });
            continue;
        }
        // `CalcTest > fails401() FAILED` (gradle console summary).
        let t = line.trim();
        let Some((left, _)) = t.split_once(" FAILED") else {
            continue;
        };
        let Some((classname, method)) = parse_gradle_failure_line(left) else {
            continue;
        };
        let test = java_test_id(Ecosystem::Jvm, &classname, &method);
        if outcomes.iter().any(|o| o.test == test) {
            continue;
        }
        // Following indented lines carry the exception text.
        let mut detail: Vec<String> = Vec::new();
        for next in lines.iter().skip(i + 1).take(12) {
            let nt = next.trim();
            if nt.is_empty() {
                break;
            }
            if nt.ends_with("FAILED") || nt.starts_with("BUILD ") || nt.starts_with('*') {
                break;
            }
            detail.push(nt.to_owned());
            if detail.len() >= 4 {
                break;
            }
        }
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
            message: cap_message(if detail.is_empty() {
                format!("{classname} > {method} FAILED")
            } else {
                detail.join("\n")
            }),
            site: None,
            frames: Vec::new(),
            raw_span: None,
            evidence: parsed_evidence(),
        });
    }
    if diagnostics.is_empty()
        && text.contains("Execution failed for task")
        && text.contains("FAILED")
    {
        diagnostics.push(Diagnostic {
            origin: Origin::Build,
            kind: DiagKind::CompileError,
            test: None,
            error_type: Some("gradle_build_error".to_owned()),
            message: cap_message("gradle build failed (see raw output)".to_owned()),
            site: None,
            frames: Vec::new(),
            raw_span: None,
            evidence: parsed_evidence(),
        });
    }
}

/// `CalcTest > fails401()` or `com.example.CalcTest > fails401()`
/// — also parameterized display names (`[2] 2, 2, 5`) which have
/// no method token: the classname then carries the whole left
/// side and the display name is the method.
fn parse_gradle_failure_line(left: &str) -> Option<(String, String)> {
    let left = left.trim();
    let (classname, method) = left.split_once(" > ")?;
    let classname = classname.trim();
    let method = method.trim();
    // Gradle prints nested suites with more `>`; first split is
    // the class, the remainder is the display name.
    if classname.is_empty() || method.is_empty() {
        return None;
    }
    // Options-reporter noise (`> Task :test FAILED`) must not
    // become a test: task lines start with `Task :`.
    if classname.starts_with("Task") || classname.contains(':') {
        return None;
    }
    Some((classname.to_owned(), method.to_owned()))
}

fn playwright_text(
    text: &str,
    outcomes: &mut Vec<TestOutcomeRecord>,
    diagnostics: &mut Vec<Diagnostic>,
) {
    let mut seen: Vec<TestId> = Vec::new();
    let push = |file: &str,
                title: &str,
                outcome: Outcome,
                outcomes: &mut Vec<TestOutcomeRecord>,
                diagnostics: &mut Vec<Diagnostic>,
                seen: &mut Vec<TestId>| {
        let parts: Vec<&str> = title.split(" › ").collect();
        let (suite, name) = if parts.len() > 1 {
            (
                parts[..parts.len() - 1]
                    .iter()
                    .map(|s| s.trim().to_owned())
                    .collect::<Vec<_>>(),
                parts[parts.len() - 1].trim().to_owned(),
            )
        } else {
            (Vec::new(), title.trim().to_owned())
        };
        let test = TestId {
            ecosystem: Ecosystem::Js,
            file: file.to_owned(),
            suite,
            name: name.clone(),
            params: String::new(),
        };
        if seen.contains(&test) {
            return;
        }
        seen.push(test.clone());
        outcomes.push(TestOutcomeRecord {
            test: test.clone(),
            outcome,
            duration_ms: None,
        });
        if outcome == Outcome::Failed {
            diagnostics.push(Diagnostic {
                origin: Origin::Test,
                kind: DiagKind::TestFailure,
                test: Some(test),
                error_type: None,
                message: cap_message(format!("{file} › {title}")),
                site: None,
                frames: Vec::new(),
                raw_span: None,
                evidence: parsed_evidence(),
            });
        }
    };
    for line in text.lines() {
        let t = line.trim();
        // List reporter: `✓  1 tests/a.spec.js:3:3 › math › adds (8ms)`
        // or `✘  2 tests/a.spec.js:4:3 › math › fails 401 (8ms)`.
        let marker = if t.starts_with('✓') {
            Some(Outcome::Passed)
        } else if t.starts_with('✘') || t.starts_with('×') {
            Some(Outcome::Failed)
        } else {
            None
        };
        if let Some(outcome) = marker {
            let rest = t.trim_start_matches(['✓', '✘', '×']).trim();
            let rest = rest
                .splitn(2, |c: char| c.is_whitespace())
                .collect::<Vec<_>>()
                .join(" ")
                .trim()
                .to_owned();
            // Drop the leading ordinal token (`1`, `2`, ...).
            let rest = match rest.split_once(char::is_whitespace) {
                Some((tok, tail)) if tok.chars().all(|c| c.is_ascii_digit()) => {
                    tail.trim().to_owned()
                }
                _ => rest,
            };
            if let Some(file) = playwright_loc_file(&rest) {
                let full = parts_title(&rest);
                push(&file, &full, outcome, outcomes, diagnostics, &mut seen);
            }
        }
    }
    // Closing failed list: indented `path:L:C › suite › title`
    // lines under the `N failed` summary (already seen via ✘
    // markers when the list reporter ran; this covers captures
    // where only the summary block survived a kill).
    for line in text.lines() {
        let t = line.trim();
        let Some(file) = playwright_loc_file(t) else {
            continue;
        };
        if file.is_empty() || !file.contains('.') {
            continue;
        }
        let full = parts_title(t);
        push(
            &file,
            &full,
            Outcome::Failed,
            outcomes,
            diagnostics,
            &mut seen,
        );
    }
}

/// First playwright `Error: ...` block that is not the bare
/// "No tests found" report (ANSI escapes ignored by matching
/// on `Error:` anywhere in the trimmed line).
fn playwright_collection_error(text: &str) -> Option<String> {
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        let t = line.trim();
        let Some(rest) = t.strip_prefix("Error:") else {
            continue;
        };
        let rest = rest.trim();
        if rest.starts_with("No tests found") {
            continue;
        }
        let mut message = format!("Error: {rest}");
        while let Some(next) = lines.peek() {
            let nt = next.trim();
            if nt.is_empty() || nt.starts_with("Error:") {
                break;
            }
            message.push('\n');
            message.push_str(nt);
            lines.next();
            if message.len() > 512 {
                break;
            }
        }
        return Some(message);
    }
    None
}

/// File part of a playwright list location `path/to/f.spec.js:3:3`
/// at the head of `s` (before the first ` › `), if the head
/// parses as `file:line:col`.
fn playwright_loc_file(s: &str) -> Option<String> {
    let head = s.split(" › ").next()?;
    let mut parts = head.rsplitn(3, ':');
    let _col: u32 = parts.next()?.trim().parse().ok()?;
    let line: u32 = parts.next()?.trim().parse().ok()?;
    let file = parts.next()?;
    if file.is_empty() || line == 0 {
        return None;
    }
    Some(file.to_owned())
}

/// `path:L:C › a › b` -> `a › b` (title part only), with the
/// list reporter's trailing duration (` (8ms)`) removed.
fn parts_title(s: &str) -> String {
    let title = match s.find(" › ") {
        Some(i) => s[i + " › ".len()..].trim(),
        None => s.trim(),
    };
    if let Some(open) = title.rfind(" (")
        && title.ends_with(')')
    {
        let inner = &title[open + 2..title.len() - 1];
        let digits = inner.trim_end_matches(['m', 's']);
        if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit() || c == '.') {
            return title[..open].trim().to_owned();
        }
    }
    title.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::ExitInfo;
    use crate::model::InvocationKind;

    fn maven(out: &str, code: i32) -> ParseResult {
        let ctx = ParseCtx::new(ExitInfo::Code(code), InvocationKind::Test);
        parse_junit_fw(
            JunitFwKind::Maven,
            Framework::Maven,
            Ecosystem::Jvm,
            &mut out.as_bytes(),
            &mut &b""[..],
            &ctx,
        )
    }

    #[test]
    fn maven_javac_warning_is_not_a_compile_error() {
        let r = maven(
            "[WARNING] /b/src/main/java/A.java:[7,20] Foo in a.b has been deprecated\n\
             [INFO] BUILD SUCCESS\n",
            0,
        );
        assert!(r.diagnostics.is_empty(), "{:?}", r.diagnostics);
    }

    #[test]
    fn maven_javac_error_still_reported() {
        let r = maven(
            "[ERROR] /b/src/main/java/A.java:[7,20] cannot find symbol\n\
             [INFO] BUILD FAILURE\n",
            1,
        );
        assert!(
            r.diagnostics
                .iter()
                .any(|d| d.kind == DiagKind::CompileError)
        );
    }
}
