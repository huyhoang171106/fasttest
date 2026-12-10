//! tsc parser (ADR-021, VAL-ADAPT1-006): `--pretty false` line
//! grammar. Diagnostics go to stdout; indented continuation lines
//! (elaborations, `The file is in the program because:` chains)
//! join onto the preceding diagnostic instead of becoming phantom
//! diagnostics. Location-less `error TSxxxx:` lines (bad options,
//! missing root files) are diagnostics with no site.
//!
//! Live-verified on TypeScript 5.9.3: exit 2 = type errors,
//! exit 1 = option errors (still `error TS…` lines), exit 0 =
//! clean. The bin adapter locates the binary by searching
//! `node_modules/.bin` upward from the root, then PATH; it never
//! invokes `npx`.

use std::io::Read;

use crate::adapters::common::parsed_evidence;
use crate::adapters::{
    ExitPolicy, ParseCtx, ParseResult, ParsedFacts, TestTotals, cap_message, min_evidence_of,
    push_warning, read_stream_bounded, split_lines_lossy,
};
use crate::model::{DiagKind, Diagnostic, Framework, Origin, RawSpan, RawStream, Site};

const POLICY: ExitPolicy = ExitPolicy::Tsc;

/// One parsed tsc diagnostic line (before continuation joining).
#[derive(Debug, Clone, PartialEq)]
pub struct TscDiag {
    pub file: Option<String>,
    pub line: Option<u32>,
    pub col: Option<u32>,
    /// `TS2322` etc.
    pub code: String,
    pub message: String,
}

/// Parse one `--pretty false` diagnostic line:
/// `path(line,col): error TS2322: message` or
/// `error TS6053: message` (no location).
pub fn parse_tsc_line(line: &str) -> Option<TscDiag> {
    let t = line.trim_end();
    if let Some(rest) = t.strip_prefix("error ") {
        let (code, message) = rest.split_once(": ")?;
        if is_ts_code(code) {
            return Some(TscDiag {
                file: None,
                line: None,
                col: None,
                code: code.to_owned(),
                message: message.to_owned(),
            });
        }
        return None;
    }
    // path(line,col): error TSxxxx: message
    let marker = "): error ";
    let idx = t.find(marker)?;
    let head = &t[..idx];
    let open = head.rfind('(')?;
    let file = &head[..open];
    let nums = &head[open + 1..];
    let (line_s, col_s) = nums.split_once(',')?;
    let line_no: u32 = line_s.trim().parse().ok()?;
    let col: u32 = col_s.trim().parse().ok()?;
    let rest = &t[idx + marker.len()..];
    let (code, message) = rest.split_once(": ")?;
    if !is_ts_code(code) {
        return None;
    }
    Some(TscDiag {
        file: Some(file.to_owned()),
        line: Some(line_no),
        col: Some(col),
        code: code.to_owned(),
        message: message.to_owned(),
    })
}

/// Pretty-format fallback grammar: `path:line:col - error TSxxxx: msg`
/// (only reachable when the user forces `--pretty` on: collision
/// rule — fasttest then does not inject `--pretty false`).
pub fn parse_pretty_line(line: &str) -> Option<TscDiag> {
    let t = line.trim();
    let (head, rest) = t.split_once(" - error ")?;
    let (code, message) = rest.split_once(": ")?;
    if !is_ts_code(code) {
        return None;
    }
    let mut parts = head.rsplitn(3, ':');
    let col: u32 = parts.next()?.trim().parse().ok()?;
    let line_no: u32 = parts.next()?.trim().parse().ok()?;
    let file = parts.next()?;
    if file.is_empty() {
        return None;
    }
    Some(TscDiag {
        file: Some(file.to_owned()),
        line: Some(line_no),
        col: Some(col),
        code: code.to_owned(),
        message: message.to_owned(),
    })
}

fn is_ts_code(s: &str) -> bool {
    (6..=7).contains(&s.len()) && s.starts_with("TS") && s[2..].chars().all(|c| c.is_ascii_digit())
}

/// The tsc parser (Build invocation; stdout grammar).
#[derive(Debug, Default)]
pub struct TscParser;

impl crate::adapters::Parser for TscParser {
    fn framework(&self) -> Framework {
        Framework::Tsc
    }

    fn exit_policy(&self) -> ExitPolicy {
        POLICY
    }

    fn parse(&self, stdout: &mut dyn Read, stderr: &mut dyn Read, ctx: &ParseCtx) -> ParseResult {
        let (out_bytes, out_over) = read_stream_bounded(stdout);
        let (err_bytes, err_over) = read_stream_bounded(stderr);
        let out_lines = split_lines_lossy(&out_bytes);
        let err_lines = split_lines_lossy(&err_bytes);
        // tsc prints diagnostics on stdout; fall back to stderr
        // only when stdout carried none (defensive).
        let (lines, stream) = if out_lines
            .iter()
            .any(|(l, _, _)| parse_diag_any(l).is_some())
        {
            (&out_lines, RawStream::Stdout)
        } else {
            (&err_lines, RawStream::Stderr)
        };

        let mut warnings: Vec<String> = Vec::new();
        let incomplete = out_over || err_over;
        if incomplete {
            push_warning(&mut warnings, "output_truncated");
        }
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        let mut cur_start: Option<u64> = None;
        let mut cur_end: u64 = 0;

        for (line, start, end) in lines.iter() {
            if line.starts_with([' ', '\t'])
                && !line.trim().is_empty()
                && let Some(d) = diagnostics.last_mut()
            {
                // Continuation (elaboration): join, never a new
                // phantom diagnostic (VAL-ADAPT1-006).
                let joined = format!("{} {}", d.message, line.trim());
                d.message = cap_message(joined);
                cur_end = *end;
                continue;
            }
            if let Some(diag) = parse_diag_any(line) {
                cur_start = Some(*start);
                cur_end = *end;
                diagnostics.push(Diagnostic {
                    origin: Origin::Build,
                    kind: DiagKind::TypeError,
                    test: None,
                    error_type: Some(diag.code),
                    message: cap_message(diag.message),
                    site: diag.file.map(|f| Site {
                        file: f,
                        line: diag.line.unwrap_or(0),
                        col: diag.col,
                        symbol: None,
                    }),
                    frames: Vec::new(),
                    raw_span: Some(RawSpan {
                        stream,
                        start: *start,
                        end: *end,
                    }),
                    evidence: parsed_evidence(),
                });
            }
        }
        if let (Some(s), Some(d)) = (cur_start, diagnostics.last_mut()) {
            let _ = s;
            if d.raw_span.is_some() {
                d.raw_span = Some(RawSpan {
                    stream,
                    start: d.raw_span.map(|r| r.start).unwrap_or(0),
                    end: cur_end,
                });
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
        let (candidate, agreement) = POLICY.assess(ctx.exit, ctx.invocation, facts);

        ParseResult {
            diagnostics: diagnostics.clone(),
            outcomes: Vec::new(),
            totals: TestTotals::default(),
            candidate_verdict: candidate,
            exit_agreement: agreement,
            min_evidence: min_evidence_of(&diagnostics, crate::model::Evidence::Parsed),
            doctests_complete: true,
            incomplete,
            warnings,
            lint_warnings: 0,
        }
    }
}

fn parse_diag_any(line: &str) -> Option<TscDiag> {
    parse_tsc_line(line).or_else(|| parse_pretty_line(line))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::{ExitInfo, Parser as _};
    use crate::model::{InvocationKind, Verdict};

    #[test]
    fn continuations_join_no_phantoms() {
        let text = "error TS6053: File 'missing.ts' not found.\n  The file is in the program because:\n    Root file specified for compilation\nsrc/good.ts(1,7): error TS2322: Type 'string' is not assignable to type 'number'.\n";
        let p = TscParser;
        let mut so = std::io::Cursor::new(text.as_bytes().to_vec());
        let mut se = std::io::Cursor::new(Vec::new());
        let ctx = ParseCtx::new(ExitInfo::Code(2), InvocationKind::Build);
        let r = p.parse(&mut so, &mut se, &ctx);
        assert_eq!(
            r.diagnostics.len(),
            2,
            "continuations must not phantom: {:?}",
            r.diagnostics
        );
        assert!(
            r.diagnostics[0]
                .message
                .contains("Root file specified for compilation"),
            "{}",
            r.diagnostics[0].message
        );
        assert_eq!(r.candidate_verdict, Verdict::Failed);
        assert_eq!(r.error_diagnostics(), 2);
        let site = r.diagnostics[1]
            .site
            .clone()
            .unwrap_or_else(|| panic!("site"));
        assert_eq!(
            (site.file.as_str(), site.line, site.col),
            ("src/good.ts", 1, Some(7))
        );
    }

    #[test]
    fn clean_run_passes_and_zero_exit_with_errors_contradicts() {
        let p = TscParser;
        let ctx = ParseCtx::new(ExitInfo::Code(0), InvocationKind::Build);
        let mut so = std::io::Cursor::new(Vec::new());
        let mut se = std::io::Cursor::new(Vec::new());
        let r = p.parse(&mut so, &mut se, &ctx);
        assert_eq!(r.candidate_verdict, Verdict::Passed);

        let mut so = std::io::Cursor::new(b"a.ts(1,1): error TS2322: x.\n".to_vec());
        let mut se = std::io::Cursor::new(Vec::new());
        let r2 = p.parse(&mut so, &mut se, &ctx);
        assert_eq!(r2.candidate_verdict, Verdict::Failed);
        assert!(matches!(
            r2.exit_agreement,
            crate::model::ExitAgreement::Contradicts(
                crate::model::Contradiction::ZeroExitWithParsedFailures
            )
        ));
    }
}
