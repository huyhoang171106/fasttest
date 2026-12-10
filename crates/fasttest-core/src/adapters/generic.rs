//! Generic/wrap parser (VAL-ADAPT1-007): arbitrary commands get
//! ANSI-stripped `file:line` heuristics at `evidence: heuristic`.
//! Scope `wrap` can never verify (derive row 14: heuristic
//! evidence + Wrap scope -> exit 7 on a pass, never 0). The MCP
//! surface never exposes this runner (CONTRACTS §3); detection
//! invocation is `Build` so the Test `tests_run == 0` row does
//! not turn a passing wrap into `NoTests`/exit 5.

use std::io::Read;

use crate::adapters::{
    ExitInfo, ExitPolicy, ParseCtx, ParseResult, ParsedFacts, TestTotals, cap_message,
    push_warning, read_stream_bounded, split_lines_lossy,
};
use crate::model::{
    Contradiction, DiagKind, Diagnostic, Evidence, ExitAgreement, FieldEvidence, Framework,
    InvocationKind, Origin, RawSpan, RawStream, Site, Verdict,
};

const POLICY: ExitPolicy = ExitPolicy::Generic;

/// Heuristic evidence for every field (the wrap ceiling).
pub fn heuristic_evidence() -> FieldEvidence {
    FieldEvidence {
        outcome: Evidence::Heuristic,
        message: Evidence::Heuristic,
        frames: Evidence::Heuristic,
        location: Evidence::Heuristic,
    }
}

/// Strip ANSI CSI sequences and carriage returns (T5-lite for
/// wrap text; the distillation sanitizer does the full job).
pub fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            i += 2;
            while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                i += 1;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'\r' {
            i += 1;
            continue;
        }
        // Copy one UTF-8 char.
        let ch_len = if bytes[i] < 0x80 {
            1
        } else if bytes[i] >> 5 == 0b110 {
            2
        } else if bytes[i] >> 4 == 0b1110 {
            3
        } else {
            4
        };
        let end = (i + ch_len).min(bytes.len());
        out.push_str(&s[i..end]);
        i = end;
    }
    out
}

/// Find the first plausible `file:line[:col]` location in a line.
/// The file token must look path-like (contains `.` or `/`) and
/// the line must be numeric — garbage like `src/x.py:abc:` is
/// not a location.
pub fn find_location(line: &str) -> Option<Site> {
    // Scan for `:digits` occurrences preceded by a file-ish token.
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b':' {
            // line number?
            let mut j = i + 1;
            let mut line_digits = String::new();
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                line_digits.push(bytes[j] as char);
                j += 1;
            }
            if !line_digits.is_empty()
                && let Ok(line_no) = line_digits.parse::<u32>()
                && line_no > 0
            {
                // Optional :col.
                let mut col = None;
                let mut k = j;
                if k < bytes.len() && bytes[k] == b':' {
                    let mut d = k + 1;
                    let mut col_digits = String::new();
                    while d < bytes.len() && bytes[d].is_ascii_digit() {
                        col_digits.push(bytes[d] as char);
                        d += 1;
                    }
                    if !col_digits.is_empty() {
                        col = col_digits.parse::<u32>().ok();
                        k = d;
                    }
                }
                // File token: walk back over non-space, non-quote
                // chars from the colon.
                let mut start = i;
                while start > 0 {
                    let c = bytes[start - 1];
                    if c == b' ' || c == b'\t' || c == b'"' || c == b'\'' || c == b'(' {
                        break;
                    }
                    start -= 1;
                }
                let file = &line[start..i];
                if file.contains('.') || file.contains('/') {
                    return Some(Site {
                        file: file.trim_matches(|c| c == ':' || c == ',').to_owned(),
                        line: line_no,
                        col,
                        symbol: None,
                    });
                }
                let _ = k;
            }
        }
        i += 1;
    }
    None
}

/// Whether a line looks like a failure signal without a location.
fn failure_word(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("--- FAIL")
        || t.starts_with("FAIL ")
        || t.starts_with("FAILED")
        || t.contains(": error")
        || t.contains(" error:")
}

/// The generic (wrap) parser.
#[derive(Debug, Default)]
pub struct GenericParser;

impl crate::adapters::Parser for GenericParser {
    fn framework(&self) -> Framework {
        Framework::Generic
    }

    fn exit_policy(&self) -> ExitPolicy {
        POLICY
    }

    fn parse(&self, stdout: &mut dyn Read, stderr: &mut dyn Read, ctx: &ParseCtx) -> ParseResult {
        let (out_bytes, out_over) = read_stream_bounded(stdout);
        let (err_bytes, err_over) = read_stream_bounded(stderr);
        let mut warnings = vec!["heuristic_evidence".to_owned()];
        let incomplete = out_over || err_over;
        if incomplete {
            push_warning(&mut warnings, "output_truncated");
        }

        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        for (bytes, stream) in [
            (&out_bytes, RawStream::Stdout),
            (&err_bytes, RawStream::Stderr),
        ] {
            for (raw_line, start, end) in split_lines_lossy(bytes) {
                let line = strip_ansi(&raw_line);
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let site = find_location(trimmed);
                if site.is_none() && !failure_word(trimmed) {
                    continue;
                }
                diagnostics.push(Diagnostic {
                    origin: Origin::Test,
                    kind: DiagKind::TestFailure,
                    test: None,
                    error_type: None,
                    message: cap_message(trimmed.to_owned()),
                    site,
                    frames: Vec::new(),
                    raw_span: Some(RawSpan { stream, start, end }),
                    evidence: heuristic_evidence(),
                });
                if diagnostics.len() >= crate::adapters::MAX_JUNIT_TESTCASES {
                    break;
                }
            }
        }

        let error_diagnostics = diagnostics
            .iter()
            .filter(|d| d.origin == Origin::Build)
            .count() as u32;
        let facts = ParsedFacts {
            failures: 0,
            error_diagnostics,
            tests_run: 0,
            incomplete,
            flaky: 0,
        };
        let (mut candidate, mut agreement) = POLICY.assess(ctx.exit, InvocationKind::Build, facts);
        // Wrap semantics: exit 0 with heuristic error lines is a
        // contradiction, never a pass; exit 0 clean stays Passed
        // (derive turns heuristic evidence + Wrap scope into
        // exit 7 — never verified).
        if ctx.exit == ExitInfo::Code(0) {
            if diagnostics.is_empty() && !incomplete {
                candidate = Verdict::Passed;
                agreement = ExitAgreement::Agrees;
            } else if !diagnostics.is_empty() {
                candidate = Verdict::Failed;
                agreement = ExitAgreement::Contradicts(Contradiction::ZeroExitWithParsedFailures);
            }
        }

        ParseResult {
            diagnostics,
            outcomes: Vec::new(),
            totals: TestTotals::default(),
            candidate_verdict: candidate,
            exit_agreement: agreement,
            min_evidence: Evidence::Heuristic,
            doctests_complete: true,
            incomplete,
            warnings,
            lint_warnings: 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::Parser as _;

    #[test]
    fn ansi_and_garbage_lines() {
        assert_eq!(strip_ansi("\u{1b}[31mred\u{1b}[0m plain"), "red plain");
        assert!(find_location("src/main.py:12:5: error: boom").is_some());
        assert!(find_location("src/main.py:notanumber: error: x").is_none());
        assert!(find_location("no location here").is_none());
        let site = find_location("src/main.py:12:5: error: boom").unwrap_or_else(|| panic!("site"));
        assert_eq!(
            (site.file.as_str(), site.line, site.col),
            ("src/main.py", 12, Some(5))
        );
    }

    #[test]
    fn pass_is_passed_candidate_but_heuristic() {
        let p = GenericParser;
        let ctx = ParseCtx::new(ExitInfo::Code(0), InvocationKind::Build);
        let mut so = std::io::Cursor::new(b"all good\n".to_vec());
        let mut se = std::io::Cursor::new(Vec::new());
        let r = p.parse(&mut so, &mut se, &ctx);
        assert_eq!(r.candidate_verdict, Verdict::Passed);
        assert_eq!(r.min_evidence, Evidence::Heuristic);
        assert!(r.diagnostics.is_empty());
    }

    #[test]
    fn fail_with_error_line_fails() {
        let p = GenericParser;
        let ctx = ParseCtx::new(ExitInfo::Code(1), InvocationKind::Build);
        let mut so = std::io::Cursor::new(b"src/main.py:12:5: error: boom happens\n".to_vec());
        let mut se = std::io::Cursor::new(Vec::new());
        let r = p.parse(&mut so, &mut se, &ctx);
        assert_eq!(r.candidate_verdict, Verdict::Failed);
        assert_eq!(r.diagnostics.len(), 1);
        assert_eq!(r.diagnostics[0].evidence.minimum(), Evidence::Heuristic);
    }
}
