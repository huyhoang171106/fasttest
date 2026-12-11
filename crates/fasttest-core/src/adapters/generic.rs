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

/// A `find_location` hit that names a source file, not a CI marker
/// (`travis_fold:start:x:12`), a host:port or a `k=v:n` record. A
/// linker `obj.o:src/x.h:23` prefix is dropped.
fn source_site(mut site: Site) -> Option<Site> {
    let drive = site.file.len() > 2
        && site.file.as_bytes()[1] == b':'
        && site.file.as_bytes()[0].is_ascii_alphabetic();
    if !drive && let Some((_, rest)) = site.file.rsplit_once(':') {
        site.file = rest.to_owned();
    }
    let f = site.file.as_str();
    let name = f.rsplit(['/', '\\']).next().unwrap_or(f);
    let ext_ok = name.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && (1..=6).contains(&ext.len())
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
            && ext.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && !matches!(ext, "com" | "org" | "net" | "io" | "dev")
    });
    let body = if drive { &f[2..] } else { f };
    ((ext_ok || name.starts_with("Makefile") || name.starts_with("Dockerfile"))
        && !body.is_empty()
        && !body.contains([':', '|', '=', '<', '>'])
        && !f.contains("//"))
    .then_some(site)
}

/// Failure markers for nonzero-exit context (never used to fail an
/// exit-0 wrap: that path keeps [`failure_word`]).
fn strong_marker(line: &str) -> bool {
    let low = line.to_ascii_lowercase();
    failure_word(line)
        || low.contains("error")
        || low.contains("fail")
        || low.contains("exception")
        || low.contains("traceback")
        || low.contains("fatal")
        || low.contains("panic")
        || low.contains("err!")
        || low.contains("assert")
        || low.starts_with("not ok")
        || low.starts_with("reason:")
        || line.contains('✗')
        || line.contains('×')
}

/// Indented lines following a candidate that belong to it, at most
/// `MAX_CONTEXT`.
const MAX_CONTEXT: usize = 3;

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
        if ctx.exit != ExitInfo::Code(0) {
            diagnostics = nonzero_diagnostics(&out_bytes, &err_bytes);
        }
        for (bytes, stream) in [
            (&out_bytes, RawStream::Stdout),
            (&err_bytes, RawStream::Stderr),
        ] {
            if ctx.exit != ExitInfo::Code(0) {
                break;
            }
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

/// Nonzero exit: the failure is usually at the end of the log and
/// rarely has a location. Candidates are marker lines and plausible
/// `file:line` lines (terminal `\r` rewrites resolved), each with up
/// to [`MAX_CONTEXT`] following detail lines.
fn nonzero_diagnostics(out_bytes: &[u8], err_bytes: &[u8]) -> Vec<Diagnostic> {
    struct Cand {
        word: bool,
        head: String,
        head_end: u64,
        pos: usize,
        diag: Diagnostic,
    }
    let mut cands: Vec<Cand> = Vec::new();
    let mut pos = 0usize;
    for (bytes, stream) in [
        (out_bytes, RawStream::Stdout),
        (err_bytes, RawStream::Stderr),
    ] {
        let lines: Vec<(String, u64, u64)> = split_lines_lossy(bytes)
            .into_iter()
            .map(|(raw, s, e)| {
                let last = raw
                    .rsplit('\r')
                    .find(|seg| !seg.trim().is_empty())
                    .unwrap_or("");
                (strip_ansi(last).trim_end().to_owned(), s, e)
            })
            .collect();
        for (i, (line, start, end)) in lines.iter().enumerate() {
            pos += 1;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let site = find_location(trimmed).and_then(source_site);
            let marker = strong_marker(trimmed);
            // A lone word (`FAIL`, `ERROR`) names no cause.
            if site.is_none() && (!marker || !trimmed.contains(char::is_whitespace)) {
                continue;
            }
            let mut message = trimmed.to_owned();
            let mut span_end = *end;
            for (next, _, e) in lines[i + 1..].iter().take(MAX_CONTEXT) {
                let nt = next.trim();
                // Detail lines are indented (notes, values, frames).
                if nt.is_empty()
                    || !next.starts_with([' ', '\t'])
                    || strong_marker(nt)
                    || find_location(nt).and_then(source_site).is_some()
                {
                    break;
                }
                message.push('\n');
                message.push_str(nt);
                span_end = *e;
            }
            cands.push(Cand {
                word: failure_word(trimmed),
                head: trimmed.to_owned(),
                head_end: *end,
                pos,
                diag: Diagnostic {
                    origin: Origin::Test,
                    kind: DiagKind::TestFailure,
                    test: None,
                    error_type: None,
                    message: cap_message(message),
                    site,
                    frames: Vec::new(),
                    raw_span: Some(RawSpan {
                        stream,
                        start: *start,
                        end: span_end,
                    }),
                    evidence: heuristic_evidence(),
                },
            });
        }
    }
    // Located lines keep log order (the first compiler error is the
    // root; notes follow their error); unlocated markers follow,
    // latest first (a CI log ends at its failure).
    let located = |c: &Cand| c.diag.site.is_some();
    // Compiler/linter-shaped output (a located failure line): broad
    // markers there are progress noise that crowds out the errors.
    // Their indented followers are source carets, not detail.
    if cands.iter().any(|c| c.word && located(c)) {
        cands.retain(|c| c.word || located(c));
        for c in &mut cands {
            c.diag.message = cap_message(std::mem::take(&mut c.head));
            if let Some(span) = c.diag.raw_span.as_mut() {
                span.end = c.head_end;
            }
        }
    }
    cands.sort_by(|a, b| {
        located(b).cmp(&located(a)).then(if located(a) {
            a.pos.cmp(&b.pos)
        } else {
            b.word.cmp(&a.word).then(b.pos.cmp(&a.pos))
        })
    });
    cands.truncate(crate::adapters::MAX_JUNIT_TESTCASES);
    cands.into_iter().map(|c| c.diag).collect()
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

    /// Travis logs: fold markers looked like `file:line` and took every
    /// slot; the real failure sits at the end with no location.
    #[test]
    fn nonzero_ranks_late_markers_over_ci_noise() {
        let p = GenericParser;
        let ctx = ParseCtx::new(ExitInfo::Code(1), InvocationKind::Build);
        let log = "travis_fold:start:git.checkout\rtravis_time:start:04754b02$ git clone x\n\
https://github.com/a/b.git:443 fetched\n\
setup done\n\
inet_SUITE:t_gethostnative failed on line 696\n\
Reason: case_clause\n  {badmatch, 3}\n";
        let mut so = std::io::Cursor::new(log.as_bytes().to_vec());
        let mut se = std::io::Cursor::new(Vec::new());
        let r = p.parse(&mut so, &mut se, &ctx);
        assert_eq!(r.candidate_verdict, Verdict::Failed);
        let first = &r.diagnostics[0].message;
        assert!(first.starts_with("Reason: case_clause"), "{r:?}");
        assert!(first.contains("{badmatch, 3}"), "{first}");
        assert!(
            r.diagnostics
                .iter()
                .any(|d| d.message.contains("t_gethostnative failed")),
            "{r:?}"
        );
        assert!(
            r.diagnostics.iter().all(|d| d.site.is_none()),
            "CI markers and URLs are not sites: {r:?}"
        );
    }

    #[test]
    fn source_site_rejects_markers_and_hosts() {
        let site = |s: &str| find_location(s).and_then(source_site);
        assert!(site("src/main.py:12:5: error: boom").is_some());
        assert!(site("C:\\src\\a.cs:3: error").is_some());
        assert!(site("travis_fold:start:git.checkouttravis_time:start:4754").is_none());
        assert!(site("Connecting to x.com|1.2.3.4|:80... connected.").is_none());
        assert!(site("fetch github.com:443").is_none());
        let linker = site("/b/mesh.h.o:src/renderer/mesh.h:23: first defined here").unwrap();
        assert_eq!(
            (linker.file.as_str(), linker.line),
            ("src/renderer/mesh.h", 23)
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
