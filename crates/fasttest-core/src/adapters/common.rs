//! Shared Rust-runner parsing helpers: panic headers, doctest name
//! mapping, libtest text blocks, rustc human diagnostics (ADR-021).
//!
//! Everything here is pure and panic-free: malformed lines degrade to
//! skipped text, never to a crash.

use crate::adapters::{MAX_FRAMES, cap_message};
use crate::distill::frames::classify_frame_path;
use crate::model::{
    DiagKind, Diagnostic, Evidence, FieldEvidence, Frame, Origin, RawSpan, RawStream, Site,
};

pub fn parsed_evidence() -> FieldEvidence {
    FieldEvidence {
        outcome: Evidence::Parsed,
        message: Evidence::Parsed,
        frames: Evidence::Parsed,
        location: Evidence::Parsed,
    }
}

pub fn structured_evidence() -> FieldEvidence {
    FieldEvidence {
        outcome: Evidence::Structured,
        message: Evidence::Structured,
        frames: Evidence::Structured,
        location: Evidence::Structured,
    }
}

/// Parse `FILE:LINE:COL` / `FILE:LINE` at the tail of `text`.
/// Returns (file, line, col).
pub fn parse_location_tail(text: &str) -> Option<(String, u32, Option<u32>)> {
    let text = text.trim_end().trim_end_matches(':');
    // Split off :COL when the last segment is all digits and a
    // preceding segment is also digits (file:line:col).
    let (head, col) = match text.rfind(':') {
        Some(i)
            if text[i + 1..].chars().all(|c| c.is_ascii_digit()) && !text[i + 1..].is_empty() =>
        {
            let col: u32 = text[i + 1..].parse().ok()?;
            (&text[..i], Some(col))
        }
        _ => (text, None),
    };
    let i = head.rfind(':')?;
    let line: u32 = head[i + 1..].parse().ok()?;
    let file = &head[..i];
    if file.is_empty() {
        return None;
    }
    Some((file.to_owned(), line, col))
}

/// A parsed panic site from runner output.
#[derive(Debug, Clone, PartialEq)]
pub struct PanicSite {
    pub file: String,
    pub line: u32,
    pub col: Option<u32>,
}

/// Find `panicked at FILE:L:C` anywhere in `output`.
pub fn find_panic_site(output: &str) -> Option<PanicSite> {
    let marker = "panicked at ";
    let idx = output.find(marker)?;
    let rest = output[idx + marker.len()..].lines().next()?;
    let (file, line, col) = parse_location_tail(rest)?;
    Some(PanicSite { file, line, col })
}

/// Split a libtest/doctest name like
/// `src/lib.rs - documented (line 5)` into (file, line, item).
pub fn parse_doctest_header(name: &str) -> Option<(String, u32, String)> {
    let (path, rest) = name.split_once(" - ")?;
    let inner = rest.strip_suffix(')')?;
    let (item, line_s) = inner.rsplit_once(" (line ")?;
    let line: u32 = line_s.parse().ok()?;
    Some((path.to_owned(), line, item.to_owned()))
}

/// Whether a test name is a doctest label (`path - item (line N)`).
pub fn is_doctest_name(name: &str) -> bool {
    parse_doctest_header(name).is_some()
}

/// Map a panic file to the real source site. Edition-2024 doctests
/// panic inside `/tmp/rustdoctest*/doctest_bundle_2024.rs`; the real
/// site is the `path - item (line N)` header (ADR-021).
pub fn map_panic_site(site: PanicSite, test_name: &str) -> PanicSite {
    if site.file.contains("doctest_bundle")
        && let Some((file, line, _item)) = parse_doctest_header(test_name)
    {
        return PanicSite {
            file,
            line,
            col: None,
        };
    }
    site
}

/// Extract backtrace frames (`at FILE:L:C` lines) from runner output.
pub fn parse_backtrace_frames(output: &str, root: &str) -> Vec<Frame> {
    let mut frames = Vec::new();
    let mut last_func: Option<String> = None;
    for line in output.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("at ")
            && let Some((file, l, c)) = parse_location_tail(rest)
        {
            let origin = classify_frame_path(&file, root, &[]);
            if frames.len() < MAX_FRAMES {
                frames.push(Frame {
                    file,
                    line: l,
                    col: c,
                    func: last_func.take(),
                    origin,
                });
            }
            continue;
        }
        // `   0: rust_begin_unwind` style frame labels.
        let digits: usize = t.chars().take_while(|c| c.is_ascii_digit()).count();
        if digits > 0 && t[digits..].starts_with(": ") {
            last_func = Some(t[digits + 2..].trim().to_owned());
        }
    }
    frames
}

/// Build the failure message for a panic-bearing test output: the
/// output with the leading blank line trimmed, capped.
pub fn panic_message(output: &str) -> String {
    let mut s = output.trim_matches('\n');
    // libtest prints a leading newline before the panic header.
    s = s.strip_prefix('\n').unwrap_or(s);
    cap_message(s.trim().to_owned())
}

/// Parse a libtest result line fragment `NAME ... STATUS`.
/// Handles output glued onto the same line (non-UTF-8 writes without
/// newline): scans for a `test ` prefix whose remainder matches.
pub fn parse_test_result_line(line: &str) -> Option<(String, &'static str)> {
    let mut from = 0usize;
    while let Some(rel) = line[from..].find("test ") {
        let start = from + rel + 5;
        let rest = &line[start..];
        if let Some((name, status)) = parse_result_tail(rest) {
            return Some((name, status));
        }
        from = start;
    }
    None
}

fn parse_result_tail(rest: &str) -> Option<(String, &'static str)> {
    for (suffix, status) in [
        (" ... ok", "ok"),
        (" ... FAILED", "FAILED"),
        (" ... ignored", "ignored"),
        (" ... measured", "measured"),
    ] {
        if let Some(name) = rest.strip_suffix(suffix)
            && !name.is_empty()
        {
            return Some((name.to_owned(), status));
        }
    }
    None
}

/// Parse the `---- NAME stdout ----` failure-block header.
pub fn parse_failure_header(line: &str) -> Option<String> {
    let inner = line.strip_prefix("---- ")?.strip_suffix(" ----")?;
    let name = inner.strip_suffix(" stdout").unwrap_or(inner);
    let name = name.strip_suffix(" stderr").unwrap_or(name);
    if name.is_empty() {
        None
    } else {
        Some(name.to_owned())
    }
}

/// Parse a `test result: ok. 1 passed; 2 failed; ...` line into
/// (passed, failed, ignored, measured).
pub fn parse_test_result_summary(line: &str) -> Option<(u32, u32, u32, u32)> {
    let t = line.trim();
    if !t.starts_with("test result:") {
        return None;
    }
    let num = |label: &str| -> Option<u32> {
        // Counts precede their labels: "2 passed; 0 failed; ...".
        let idx = t.find(label)?;
        let num_s: String = t[..idx]
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        num_s.parse().ok()
    };
    Some((
        num(" passed;")?,
        num(" failed;")?,
        num(" ignored;")?,
        num(" measured;").unwrap_or(0),
    ))
}

/// Extract the executable path from a cargo `Running ... (path)` line
/// or a `Doc-tests <crate>` line.
pub enum RunningLine {
    Binary(String),
    DocTests(String),
}

pub fn parse_running_line(line: &str) -> Option<RunningLine> {
    let cleaned = if line.contains('\x1b') {
        std::borrow::Cow::Owned(crate::adapters::generic::strip_ansi(line))
    } else {
        std::borrow::Cow::Borrowed(line)
    };
    let t = cleaned.trim();
    if let Some(rest) = t.strip_prefix("Doc-tests ") {
        let name = rest.split_whitespace().next()?;
        return Some(RunningLine::DocTests(name.to_owned()));
    }
    if t.contains("Running ")
        && let Some(open) = t.rfind('(')
        && t.ends_with(')')
    {
        return Some(RunningLine::Binary(t[open + 1..t.len() - 1].to_owned()));
    }
    None
}

/// Crate (package) name from a cargo `package_id` spec string:
/// `path+file:///x#probe@0.1.0` -> `probe`,
/// `registry+https://…#serde@1.0.0` -> `serde`. Cargo shortens the
/// id to `#<version>` when the name matches the directory tail:
/// `path+file:///ws/crate-a#0.1.0` -> `crate-a`.
pub fn crate_name_from_package_id(id: &str) -> String {
    let (path, frag) = match id.rsplit_once('#') {
        Some((p, rest)) => (p, rest),
        None => (id, id),
    };
    let name_part = match frag.split_once('@') {
        Some((name, _)) => name,
        None => frag,
    };
    if !name_part.is_empty() && !name_part.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return name_part.to_owned();
    }
    // Version-only fragment: name is the path tail segment.
    match path.rsplit('/').next() {
        Some(tail) if !tail.is_empty() => tail.to_owned(),
        _ => name_part.to_owned(),
    }
}

/// One diagnostic parsed from rustc's human (`--pretty`-style)
/// output: `error[E0308]: msg` followed by `  --> file:l:c`.
/// Used for split-stream and nextest text fallbacks (evidence
/// `parsed`). Plain `error: ...` summary lines are skipped.
pub fn parse_human_rustc_errors(text: &str, root: &str) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0usize;
    while i < lines.len() {
        let line = lines[i];
        let t = line.trim_start();
        i += 1;
        let Some(rest) = t.strip_prefix("error") else {
            continue;
        };
        // `error: could not compile ...` is cargo's summary, not a diag.
        if let Some(stripped) = rest.strip_prefix(':') {
            let msg = stripped.trim();
            if msg.starts_with("could not compile")
                || msg.starts_with("test failed")
                || msg.starts_with("command ")
                || msg.starts_with("failed to")
            {
                continue;
            }
            // Bare `error: <msg>` without location: keep as a build
            // diagnostic with the following --> location if present.
            let mut site = None;
            let mut j = i;
            while j < lines.len() && j < i + 3 {
                let lt = lines[j].trim_start();
                if let Some(loc) = lt.strip_prefix("--> ").or_else(|| lt.strip_prefix("::: ")) {
                    if let Some((f, l, c)) = parse_location_tail(loc) {
                        site = Some(Site {
                            file: f,
                            line: l,
                            col: c,
                            symbol: None,
                        });
                    }
                    break;
                }
                j += 1;
            }
            out.push(build_diag(msg.to_owned(), None, site, root));
            continue;
        }
        // `error[CODE]: message`
        let Some(bracket_end) = rest.find(']') else {
            continue;
        };
        let code = &rest[1..bracket_end];
        let msg = rest[bracket_end + 1..]
            .strip_prefix(':')
            .unwrap_or("")
            .trim()
            .to_owned();
        let mut site = None;
        let mut j = i;
        while j < lines.len() && j < i + 3 {
            let lt = lines[j].trim_start();
            if let Some(loc) = lt.strip_prefix("--> ") {
                if let Some((f, l, c)) = parse_location_tail(loc) {
                    site = Some(Site {
                        file: f,
                        line: l,
                        col: c,
                        symbol: None,
                    });
                }
                break;
            }
            j += 1;
        }
        out.push(build_diag(msg, Some(code.to_owned()), site, root));
    }
    out
}

fn build_diag(
    message: String,
    code: Option<String>,
    site: Option<Site>,
    _root: &str,
) -> Diagnostic {
    let message = cap_message(message);
    Diagnostic {
        origin: Origin::Build,
        kind: DiagKind::CompileError,
        test: None,
        error_type: code,
        message,
        site,
        frames: Vec::new(),
        raw_span: None,
        evidence: parsed_evidence(),
    }
}

/// Convenience constructor for a test-failure diagnostic from panic
/// output (shared by libtest text, igl events and JUnit bodies).
pub fn panic_diagnostic(
    output: &str,
    test_name: &str,
    root: &str,
) -> (String, Option<Site>, Vec<Frame>) {
    let message = panic_message(output);
    let frames = parse_backtrace_frames(output, root);
    let site = find_panic_site(output).map(|s| map_panic_site(s, test_name));
    let site = site.map(|s| Site {
        file: s.file,
        line: s.line,
        col: s.col,
        symbol: None,
    });
    (message, site, frames)
}

/// A raw span in the primary (stdout) stream.
pub fn stdout_span(start: u64, end: u64) -> RawSpan {
    RawSpan {
        stream: RawStream::Stdout,
        start,
        end,
    }
}

/// Whether `name` looks like a libtest "running N tests" header.
pub fn is_running_header(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("running ") && (t.ends_with("tests") || t.ends_with("test"))
}

#[cfg(test)]
mod tests {
    use crate::adapters::MAX_MESSAGE_BYTES;

    use super::*;

    #[test]
    fn parse_running_line_handles_ansi_colored_cargo_headers() {
        let doc = "\x1b[1m\x1b[32m   Doc-tests\x1b[0m core";
        assert!(matches!(
            parse_running_line(doc),
            Some(RunningLine::DocTests(ref k)) if k == "core"
        ));
        let bin =
            "\x1b[1m\x1b[32m     Running\x1b[0m unittests src/lib.rs (target/debug/deps/core-123)";
        assert!(matches!(
            parse_running_line(bin),
            Some(RunningLine::Binary(ref p)) if p == "target/debug/deps/core-123"
        ));
    }

    #[test]
    fn panic_site_and_doctest_mapping() {
        let s = find_panic_site("thread 'main' (1) panicked at src/lib.rs:5:1:\nboom\n");
        assert_eq!(
            s,
            Some(PanicSite {
                file: "src/lib.rs".to_owned(),
                line: 5,
                col: Some(1)
            })
        );
        let bundle = PanicSite {
            file: "/tmp/rustdoctestAbC/doctest_bundle_2024.rs".to_owned(),
            line: 6,
            col: Some(1),
        };
        let mapped = map_panic_site(bundle, "src/lib.rs - documented (line 5)");
        assert_eq!(mapped.file, "src/lib.rs");
        assert_eq!(mapped.line, 5);
        assert_eq!(mapped.col, None);
    }

    #[test]
    fn glued_result_line() {
        let (name, st) = parse_test_result_line("raw �� bytestest tests::shared_name ... FAILED")
            .unwrap_or_else(|| panic!("no parse"));
        assert_eq!(name, "tests::shared_name");
        assert_eq!(st, "FAILED");
    }

    #[test]
    fn human_errors() {
        let text = "error[E0308]: mismatched types\n  --> src/lib.rs:37:23\n   |\nerror: could not compile `probe`\n";
        let diags = parse_human_rustc_errors(text, "");
        assert_eq!(diags.len(), 1);
        assert_eq!(diags[0].error_type.as_deref(), Some("E0308"));
        assert_eq!(diags[0].site.as_ref().map(|s| s.line), Some(37));
    }

    #[test]
    fn message_cap() {
        let big = "x".repeat(MAX_MESSAGE_BYTES + 10);
        assert_eq!(cap_message(big).len(), MAX_MESSAGE_BYTES);
    }
}
