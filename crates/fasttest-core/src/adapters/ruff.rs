//! Ruff JSON parser (VAL-ADAPT2-001): `--output-format=json`
//! report on stdout. Live-verified on ruff 0.14.0:
//! - Array of `{code, filename, location{row,column}, message}`;
//!   every entry is an error-severity violation diagnostic
//!   (`invalid-syntax` for unparseable files). Filenames are
//!   absolute; relativized against the root when possible.
//! - Clean: `[]`, exit 0. Violations: exit 1. Malformed config:
//!   exit 2, explanation on stderr, empty stdout (→ InfraError).
//!   Note: `-f` is NOT an alias for `--output-format` in ruff
//!   0.14 (clap usage error, exit 2) — the adapter injects the
//!   long form.

use std::io::Read;

use crate::adapters::common::structured_evidence;
use crate::adapters::{
    ExitPolicy, ParseCtx, ParseResult, ParsedFacts, TestTotals, cap_message, min_evidence_of,
    push_warning, read_stream_bounded, stderr_tail, synthesize_contradictions,
};
use crate::model::{
    DiagKind, Diagnostic, Ecosystem, Evidence, Framework, InvocationKind, Origin, Site, TestId,
};

/// The ruff parser (Lint invocation).
#[derive(Debug, Default)]
pub struct RuffParser;

fn rel_file(path: &str, root: &str) -> String {
    if !root.is_empty() {
        let prefix = format!("{}/", root.trim_end_matches('/'));
        if let Some(rel) = path.strip_prefix(&prefix) {
            return rel.to_owned();
        }
    }
    path.to_owned()
}

impl crate::adapters::Parser for RuffParser {
    fn framework(&self) -> Framework {
        Framework::Ruff
    }

    fn exit_policy(&self) -> ExitPolicy {
        ExitPolicy::Lint
    }

    fn parse(&self, stdout: &mut dyn Read, stderr: &mut dyn Read, ctx: &ParseCtx) -> ParseResult {
        let (out_bytes, out_over) = read_stream_bounded(stdout);
        let (err_bytes, err_over) = read_stream_bounded(stderr);
        let mut warnings: Vec<String> = Vec::new();
        let mut incomplete = out_over || err_over;
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        let mut structured = false;

        let stdout_text = String::from_utf8_lossy(&out_bytes);
        let art_text;
        let text: &str = if stdout_text.trim().is_empty() {
            match ctx
                .artifacts
                .iter()
                .find(|a| a.name.ends_with(".json") && !a.bytes.is_empty())
            {
                Some(art) => {
                    art_text = String::from_utf8_lossy(&art.bytes).into_owned();
                    &art_text
                }
                None => &stdout_text,
            }
        } else {
            &stdout_text
        };
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            match serde_json::from_str::<serde_json::Value>(trimmed) {
                Ok(serde_json::Value::Array(items)) => {
                    structured = true;
                    for item in &items {
                        let code = item
                            .get("code")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_owned();
                        let file = rel_file(
                            item.get("filename").and_then(|v| v.as_str()).unwrap_or(""),
                            &ctx.root,
                        );
                        let loc = item.get("location");
                        let line = loc
                            .and_then(|l| l.get("row"))
                            .and_then(|v| v.as_u64())
                            .unwrap_or(0);
                        let col = loc.and_then(|l| l.get("column")).and_then(|v| v.as_u64());
                        let message = item.get("message").and_then(|v| v.as_str()).unwrap_or("");
                        let code_name = if code.is_empty() {
                            "ruff".to_owned()
                        } else {
                            code.clone()
                        };
                        diagnostics.push(Diagnostic {
                            origin: Origin::Lint,
                            kind: DiagKind::LintError,
                            test: Some(TestId {
                                ecosystem: Ecosystem::Python,
                                file: file.clone(),
                                suite: Vec::new(),
                                name: code_name.clone(),
                                params: String::new(),
                            }),
                            error_type: Some(code_name),
                            message: cap_message(message.to_owned()),
                            site: (!file.is_empty() && line > 0).then(|| Site {
                                file: file.clone(),
                                line: u32::try_from(line).unwrap_or(u32::MAX),
                                col: col.and_then(|c| u32::try_from(c).ok()),
                                symbol: None,
                            }),
                            frames: Vec::new(),
                            raw_span: None,
                            evidence: structured_evidence(),
                        });
                    }
                }
                Ok(_) => {
                    incomplete = true;
                    push_warning(&mut warnings, "parse_error");
                    diagnostics.push(parse_error_diag("ruff json report is not an array"));
                }
                Err(e) => {
                    incomplete = true;
                    push_warning(&mut warnings, "parse_error");
                    diagnostics.push(parse_error_diag(&format!("ruff json parse_error: {e}")));
                }
            }
        }
        if !structured {
            let tail = stderr_tail(&err_bytes, 4096);
            if !tail.trim().is_empty() && diagnostics.is_empty() {
                diagnostics.push(Diagnostic {
                    origin: Origin::Collection,
                    kind: DiagKind::CollectionError,
                    test: None,
                    error_type: Some("ruff_config_error".to_owned()),
                    message: cap_message(tail.trim().to_owned()),
                    site: None,
                    frames: Vec::new(),
                    raw_span: None,
                    evidence: crate::adapters::common::parsed_evidence(),
                });
            }
        }

        let error_diagnostics = diagnostics
            .iter()
            .filter(|d| d.origin == Origin::Lint)
            .count() as u32;
        let facts = ParsedFacts {
            failures: 0,
            error_diagnostics,
            tests_run: 0,
            incomplete,
            flaky: 0,
        };
        let (candidate, agreement) = ExitPolicy::Lint.assess(ctx.exit, InvocationKind::Lint, facts);
        let fallback = if structured {
            Evidence::Structured
        } else {
            Evidence::Parsed
        };
        let mut result = ParseResult {
            diagnostics,
            outcomes: Vec::new(),
            totals: TestTotals::default(),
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

fn parse_error_diag(message: &str) -> Diagnostic {
    Diagnostic {
        origin: Origin::Harness,
        kind: DiagKind::ParseError,
        test: None,
        error_type: Some("ruff_json_parse_error".to_owned()),
        message: cap_message(message.to_owned()),
        site: None,
        frames: Vec::new(),
        raw_span: None,
        evidence: crate::adapters::common::parsed_evidence(),
    }
}
