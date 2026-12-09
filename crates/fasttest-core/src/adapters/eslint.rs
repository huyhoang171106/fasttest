//! ESLint JSON parser (VAL-ADAPT2-001): `-f json` report on
//! stdout. Live-verified on eslint 9.39.5:
//! - Array of `{filePath, messages[], errorCount, warningCount}`;
//!   `severity: 2` messages are errors, `severity: 1` warnings
//!   (counted as `lint_warnings`, never diagnostics), `fatal:
//!   true` parse errors arrive as severity-2 messages with a
//!   null `ruleId`.
//! - No findings: `[{..., "messages": [], "errorCount": 0}]`,
//!   exit 0. Error findings: exit 1. Missing/invalid config:
//!   exit 2 with the explanation on stderr and empty stdout
//!   (→ `InfraError`, collection diagnostic from the tail).

use std::io::Read;

use crate::adapters::common::structured_evidence;
use crate::adapters::{
    ExitPolicy, ParseCtx, ParseResult, ParsedFacts, TestTotals, cap_message, min_evidence_of,
    push_warning, read_stream_bounded, stderr_tail, synthesize_contradictions,
};
use crate::model::{
    DiagKind, Diagnostic, Ecosystem, Evidence, Framework, InvocationKind, Origin, Site, TestId,
};

/// The eslint parser (Lint invocation).
#[derive(Debug, Default)]
pub struct EslintParser;

fn rel_file(path: &str, root: &str) -> String {
    if !root.is_empty() {
        let prefix = format!("{}/", root.trim_end_matches('/'));
        if let Some(rel) = path.strip_prefix(&prefix) {
            return rel.to_owned();
        }
    }
    path.to_owned()
}

impl crate::adapters::Parser for EslintParser {
    fn framework(&self) -> Framework {
        Framework::Eslint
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
        let mut lint_warnings: u32 = 0;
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
                Ok(serde_json::Value::Array(files)) => {
                    structured = true;
                    for f in &files {
                        let file = rel_file(
                            f.get("filePath").and_then(|v| v.as_str()).unwrap_or(""),
                            &ctx.root,
                        );
                        let messages = f
                            .get("messages")
                            .and_then(|m| m.as_array())
                            .cloned()
                            .unwrap_or_default();
                        for m in &messages {
                            let severity = m.get("severity").and_then(|v| v.as_u64()).unwrap_or(0);
                            let message = m.get("message").and_then(|v| v.as_str()).unwrap_or("");
                            if severity == 1 {
                                lint_warnings += 1;
                                continue;
                            }
                            if severity != 2 {
                                continue;
                            }
                            let fatal = m.get("fatal").and_then(|v| v.as_bool()).unwrap_or(false);
                            let rule_id = m
                                .get("ruleId")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_owned();
                            let line = m.get("line").and_then(|v| v.as_u64()).unwrap_or(0);
                            let col = m.get("column").and_then(|v| v.as_u64());
                            let error_type_name = if fatal {
                                "fatal".to_owned()
                            } else if rule_id.is_empty() {
                                "eslint".to_owned()
                            } else {
                                rule_id.clone()
                            };
                            diagnostics.push(Diagnostic {
                                origin: Origin::Lint,
                                kind: DiagKind::LintError,
                                test: Some(TestId {
                                    ecosystem: Ecosystem::Js,
                                    file: file.clone(),
                                    suite: Vec::new(),
                                    name: error_type_name.clone(),
                                    params: String::new(),
                                }),
                                error_type: Some(if fatal {
                                    "fatal".to_owned()
                                } else if rule_id.is_empty() {
                                    "eslint".to_owned()
                                } else {
                                    rule_id
                                }),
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
                        // A file entry with errorCount but no
                        // parseable messages still counts via the
                        // diagnostics above; suppressed messages
                        // and warnings never become diagnostics.
                        if let Some(w) = f.get("warningCount").and_then(|v| v.as_u64())
                            && messages
                                .iter()
                                .all(|m| m.get("severity").and_then(|v| v.as_u64()) != Some(1))
                        {
                            lint_warnings += u32::try_from(w).unwrap_or(u32::MAX);
                        }
                    }
                }
                Ok(_) => {
                    incomplete = true;
                    push_warning(&mut warnings, "parse_error");
                    diagnostics.push(parse_error_diag("eslint json report is not an array"));
                }
                Err(e) => {
                    incomplete = true;
                    push_warning(&mut warnings, "parse_error");
                    diagnostics.push(parse_error_diag(&format!("eslint json parse_error: {e}")));
                }
            }
        }
        if !structured {
            // Config/usage crash (exit 2): stderr explains. Keep
            // one collection diagnostic from the tail so the run
            // is attributable; the Lint exit policy maps the
            // exit code to InfraError regardless.
            let tail = stderr_tail(&err_bytes, 4096);
            if !tail.trim().is_empty() && diagnostics.is_empty() {
                diagnostics.push(Diagnostic {
                    origin: Origin::Collection,
                    kind: DiagKind::CollectionError,
                    test: None,
                    error_type: Some("eslint_config_error".to_owned()),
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
            min_evidence: min_evidence_of(&[], fallback),
            doctests_complete: true,
            incomplete,
            warnings,
            lint_warnings,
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
        error_type: Some("eslint_json_parse_error".to_owned()),
        message: cap_message(message.to_owned()),
        site: None,
        frames: Vec::new(),
        raw_span: None,
        evidence: crate::adapters::common::parsed_evidence(),
    }
}
