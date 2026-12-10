//! `go test -json` (test2json) parser (ADR-021, VAL-ADAPT2-001):
//! per-test final actions are outcomes; package-level failures
//! with no test events are build diagnostics. Live-verified on
//! go 1.27.1:
//! - A subtest's panic stack is printed under the PARENT test
//!   name (the child gets a bare `fail` event): the panic segment
//!   is re-attached to the failing child and the parent's
//!   shadowed outcome is dropped (ADR-021).
//! - A panic in a top-level test carries `panic: ...` output
//!   under that test: origin `crash`, site from the first
//!   non-runtime `.go` stack frame.
//! - Empty module: one `start`/`output`/`skip` package triple,
//!   zero tests, exit 0 -> `NoTests` via the shared exit policy.
//! - Build failure: `build-output` events under `ImportPath`,
//!   then package `fail` with `FailedBuild`.
//!
//! When no JSON events are present at all (user-forced text
//! mode, collision rule), a `--- FAIL`/`--- PASS` text fallback
//! at `parsed` evidence supplies partial results.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;

use crate::adapters::common::structured_evidence;
use crate::adapters::{
    ExitPolicy, ParseCtx, ParseResult, ParsedFacts, TestOutcomeRecord, TestTotals, cap_message,
    min_evidence_of, push_warning, read_stream_bounded, split_lines_lossy, stderr_tail,
    synthesize_contradictions,
};
use crate::distill::frames::classify_frame_path;
use crate::model::{
    DiagKind, Diagnostic, Ecosystem, Evidence, Frame, Framework, Origin, Outcome, Site, TestId,
};

/// The go test parser (`go test -json`).
#[derive(Debug, Default)]
pub struct GoParser;

fn go_test_id(pkg: &str, test: &str) -> TestId {
    TestId {
        ecosystem: Ecosystem::Go,
        file: String::new(),
        suite: vec![pkg.to_owned()],
        name: test.to_owned(),
        params: String::new(),
    }
}

/// First user `.go:line` location in `text`
/// (`    a_test.go:9: msg` t.Error-style lines, or stack path
/// lines), skipping GOROOT runtime files.
fn find_go_site(text: &str, root: &str) -> Option<Site> {
    for line in text.lines() {
        let t = line.trim();
        // Stack path lines lead with a tab in raw output; trimmed
        // here. `path/file.go:12 +0x25` or `file.go:9: message`.
        let Some((path, rest)) = t.rsplit_once(".go:") else {
            continue;
        };
        if path.contains("/src/testing/")
            || path.contains("/src/runtime/")
            || path.ends_with("testing.go")
            || path.ends_with("panic.go")
        {
            continue;
        }
        // Path may be preceded by other text on the line; take the
        // last whitespace-delimited token before `.go`.
        let file_token = path
            .rsplit(|c: char| c.is_whitespace())
            .next()
            .unwrap_or(path);
        // The token precedes `.go:` so it never contains the
        // suffix; require path-ish characters instead.
        if file_token.is_empty()
            || !file_token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))
        {
            continue;
        }
        let line_no: u32 = rest
            .trim_start()
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse()
            .ok()?;
        if line_no == 0 {
            continue;
        }
        let file = rel_go_file(&format!("{file_token}.go"), root);
        return Some(Site {
            file,
            line: line_no,
            col: None,
            symbol: None,
        });
    }
    None
}

fn rel_go_file(file: &str, root: &str) -> String {
    if !root.is_empty() {
        let prefix = format!("{}/", root.trim_end_matches('/'));
        if let Some(rel) = file.strip_prefix(&prefix) {
            return rel.to_owned();
        }
    }
    file.to_owned()
}

/// Go stack frames from a panic segment: function-signature line
/// followed by a `\tpath/file.go:N +0xoff` line.
fn parse_go_frames(segment: &str, root: &str) -> Vec<Frame> {
    let mut frames = Vec::new();
    let mut pending_func: Option<String> = None;
    for line in segment.lines() {
        let t = line.trim();
        if let Some((path, rest)) = t.rsplit_once(".go:") {
            let digits: String = rest
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if let Ok(line_no) = digits.parse::<u32>() {
                let file_token = path
                    .rsplit(|c: char| c.is_whitespace())
                    .next()
                    .unwrap_or(path)
                    .to_owned();
                // Drop GOROOT runtime/testing frames entirely:
                // noise, and their absolute paths are not portable.
                let is_goroot = path.contains("/src/testing/")
                    || path.contains("/src/runtime/")
                    || path.ends_with("testing.go")
                    || path.ends_with("panic.go");
                if line_no > 0 && !file_token.is_empty() && !is_goroot && frames.len() < 64 {
                    let file = rel_go_file(&format!("{file_token}.go"), root);
                    frames.push(Frame {
                        origin: classify_frame_path(&file, root, &[]),
                        file,
                        line: line_no,
                        col: None,
                        func: pending_func.take(),
                    });
                    continue;
                }
            }
        }
        if !t.is_empty()
            && !t.starts_with("panic")
            && !t.starts_with("goroutine")
            && !t.starts_with("created by")
        {
            pending_func = Some(cap_message(t.to_owned()));
        }
    }
    frames
}

/// The panic segment of a test's output: from the first
/// `panic:` line to the end, trimmed.
fn panic_segment(output: &str) -> Option<String> {
    let start = if output.starts_with("panic:") {
        0
    } else {
        output.find("\npanic:")? + 1
    };
    let seg = output[start..].trim();
    if seg.starts_with("panic:") {
        Some(seg.to_owned())
    } else {
        None
    }
}

impl crate::adapters::Parser for GoParser {
    fn framework(&self) -> Framework {
        Framework::GoTest
    }

    fn exit_policy(&self) -> ExitPolicy {
        ExitPolicy::Junit
    }

    fn parse(&self, stdout: &mut dyn Read, stderr: &mut dyn Read, ctx: &ParseCtx) -> ParseResult {
        let (out_bytes, out_over) = read_stream_bounded(stdout);
        let (err_bytes, err_over) = read_stream_bounded(stderr);
        let mut incomplete = out_over || err_over;
        let mut warnings: Vec<String> = Vec::new();
        let mut saw_event = false;
        let mut outcomes: BTreeMap<(String, String), (Outcome, Option<u64>)> = BTreeMap::new();
        let mut outputs: BTreeMap<(String, String), String> = BTreeMap::new();
        let mut pkg_outputs: BTreeMap<String, String> = BTreeMap::new();
        let mut pkg_failed: BTreeSet<String> = BTreeSet::new();
        let mut pkg_seen_test: BTreeSet<String> = BTreeSet::new();

        for (line, _, _) in split_lines_lossy(&out_bytes) {
            let line = line.trim();
            if line.is_empty() || !line.starts_with('{') {
                continue;
            }
            let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
                incomplete = true;
                continue;
            };
            saw_event = true;
            let pkg = value
                .get("Package")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
            let test = value
                .get("Test")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_owned();
            let action = value.get("Action").and_then(|v| v.as_str()).unwrap_or("");
            if action == "build-output" {
                let ipkg = value
                    .get("ImportPath")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                let text = value.get("Output").and_then(|v| v.as_str()).unwrap_or("");
                push_capped(pkg_outputs.entry(ipkg).or_default(), text);
                continue;
            }
            if action == "output" {
                let text = value.get("Output").and_then(|v| v.as_str()).unwrap_or("");
                if test.is_empty() {
                    push_capped(pkg_outputs.entry(pkg.clone()).or_default(), text);
                } else {
                    push_capped(
                        outputs.entry((pkg.clone(), test.clone())).or_default(),
                        text,
                    );
                }
                continue;
            }
            if !test.is_empty() {
                pkg_seen_test.insert(pkg.clone());
                let outcome = match action {
                    "pass" => Some(Outcome::Passed),
                    "fail" | "panic" => Some(Outcome::Failed),
                    "skip" => Some(Outcome::Skipped),
                    _ => None,
                };
                if let Some(outcome) = outcome {
                    let duration_ms = value
                        .get("Elapsed")
                        .and_then(|v| v.as_f64())
                        .filter(|s| s.is_finite() && *s >= 0.0)
                        .map(|s| (s * 1000.0) as u64);
                    outcomes.insert((pkg.clone(), test.clone()), (outcome, duration_ms));
                }
            } else if action == "fail" {
                pkg_failed.insert(pkg.clone());
            } else if action == "build-fail" {
                let ipkg = value
                    .get("ImportPath")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_owned();
                if !ipkg.is_empty() {
                    pkg_failed.insert(ipkg);
                }
            }
        }

        let mut records: Vec<TestOutcomeRecord> = Vec::new();
        let mut diagnostics: Vec<Diagnostic> = Vec::new();
        let mut fallback_evidence = Evidence::Structured;

        if saw_event {
            // Keys whose outcome is shadowed by a subtest outcome
            // (go reports a final parent pass/fail after subtests).
            // Precompute shadowed parents and direct children in O(N)
            // instead of O(N^2) scanning over all keys.
            let keys: Vec<(String, String)> = outcomes.keys().cloned().collect();
            let mut shadowed: BTreeSet<(String, String)> = BTreeSet::new();
            let mut direct_children: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
            for (pkg, test) in &keys {
                if let Some(last_slash) = test.rfind('/') {
                    let parent = &test[..last_slash];
                    direct_children
                        .entry((pkg.clone(), parent.to_owned()))
                        .or_default()
                        .push(test.clone());
                }
                for (idx, b) in test.bytes().enumerate() {
                    if b == b'/' {
                        shadowed.insert((pkg.clone(), test[..idx].to_owned()));
                    }
                }
            }
            let is_shadowed = |pkg: &str, test: &str| -> bool {
                shadowed.contains(&(pkg.to_owned(), test.to_owned()))
            };
            // Panic segments printed under a parent are re-attached
            // to the first failing direct child (ADR-021).
            let mut attached_panic: BTreeMap<(String, String), String> = BTreeMap::new();
            for (pkg, test) in &keys {
                let Some(raw) = outputs.get(&(pkg.clone(), test.clone())) else {
                    continue;
                };
                let Some(segment) = panic_segment(raw) else {
                    continue;
                };
                if !is_shadowed(pkg, test) {
                    continue;
                }
                let child =
                    direct_children
                        .get(&(pkg.clone(), test.clone()))
                        .and_then(|children| {
                            children.iter().find(|t| {
                                outcomes[&(pkg.clone(), (*t).clone())].0 == Outcome::Failed
                            })
                        });
                if let Some(child) = child {
                    attached_panic.insert((pkg.clone(), child.clone()), segment);
                }
            }

            for (pkg, test) in &keys {
                if is_shadowed(pkg, test) {
                    continue;
                }
                let (outcome, duration_ms) = outcomes[&(pkg.clone(), test.clone())];
                records.push(TestOutcomeRecord {
                    test: go_test_id(pkg, test),
                    outcome,
                    duration_ms,
                });
                if outcome != Outcome::Failed {
                    continue;
                }
                let raw = outputs
                    .get(&(pkg.clone(), test.clone()))
                    .cloned()
                    .unwrap_or_default();
                let panic_seg = panic_segment(&raw)
                    .or_else(|| attached_panic.get(&(pkg.clone(), test.clone())).cloned());
                let is_panic = panic_seg.is_some() || raw.contains("\npanic:");
                let (message, site, frames) = if let Some(seg) = &panic_seg {
                    let frames = parse_go_frames(seg, &ctx.root);
                    let site = find_go_site(seg, &ctx.root).or_else(|| {
                        frames
                            .iter()
                            .find(|f| !f.file.starts_with('/'))
                            .or_else(|| frames.first())
                            .map(|f| Site {
                                file: f.file.clone(),
                                line: f.line,
                                col: f.col,
                                symbol: None,
                            })
                    });
                    (cap_message(seg.clone()), site, frames)
                } else {
                    let message = raw
                        .lines()
                        .filter(|l| {
                            !l.starts_with("=== RUN")
                                && !l.starts_with("--- FAIL")
                                && !l.starts_with("=== PAUSE")
                                && !l.starts_with("=== CONT")
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    (
                        cap_message(if message.trim().is_empty() {
                            format!("{test} failed")
                        } else {
                            message
                        }),
                        find_go_site(&raw, &ctx.root),
                        Vec::new(),
                    )
                };
                diagnostics.push(Diagnostic {
                    origin: if is_panic {
                        Origin::Crash
                    } else {
                        Origin::Test
                    },
                    kind: if is_panic {
                        DiagKind::Crash
                    } else {
                        DiagKind::TestFailure
                    },
                    test: Some(go_test_id(pkg, test)),
                    error_type: Some(test.clone()),
                    message,
                    site,
                    frames,
                    raw_span: None,
                    evidence: structured_evidence(),
                });
            }
            // Package failures with no test events: build/setup error.
            for pkg in &pkg_failed {
                if pkg_seen_test.contains(pkg) {
                    continue;
                }
                push_build_diagnostic(&mut diagnostics, pkg, &pkg_outputs, &ctx.root);
            }
        } else {
            // Text fallback (`--- FAIL` blocks, parsed evidence).
            fallback_evidence = Evidence::Parsed;
            push_warning(&mut warnings, "text_fallback");
            text_fallback(
                &out_bytes,
                &err_bytes,
                &mut records,
                &mut diagnostics,
                &pkg_outputs,
                &ctx.root,
            );
            if records.is_empty() && diagnostics.is_empty() {
                // Nothing attributable: let the exit policy +
                // synthetic contradiction describe the run.
            }
        }

        let totals = TestTotals::from_outcomes(&records);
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
        let fallback = if saw_event {
            Evidence::Structured
        } else {
            fallback_evidence
        };
        let min_ev = min_evidence_of(&diagnostics, fallback);
        let mut result = ParseResult {
            diagnostics,
            outcomes: records,
            totals,
            candidate_verdict: candidate,
            exit_agreement: agreement,
            min_evidence: min_ev,
            doctests_complete: true,
            incomplete,
            warnings,
            lint_warnings: 0,
        };
        if !saw_event {
            result.min_evidence = result.min_evidence.min(Evidence::Parsed);
        }
        synthesize_contradictions(&mut result, &stderr_tail(&err_bytes, 8192));
        result
    }
}

fn push_capped(slot: &mut String, text: &str) {
    slot.push_str(text);
    const MAX_CAP: usize = 64 * 1024;
    const HIGH_WATER: usize = 128 * 1024;
    if slot.len() > HIGH_WATER {
        let mut excess = slot.len() - MAX_CAP;
        while excess < slot.len() && !slot.is_char_boundary(excess) {
            excess += 1;
        }
        slot.drain(..excess);
    }
}

fn push_build_diagnostic(
    diagnostics: &mut Vec<Diagnostic>,
    pkg: &str,
    pkg_outputs: &BTreeMap<String, String>,
    root: &str,
) {
    let raw = pkg_outputs.get(pkg).cloned().unwrap_or_default();
    let tail: Vec<&str> = raw
        .lines()
        .rev()
        .take(40)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    diagnostics.push(Diagnostic {
        origin: Origin::Build,
        kind: DiagKind::CompileError,
        test: None,
        error_type: Some(pkg.to_owned()),
        message: cap_message(if tail.is_empty() {
            format!("package {pkg} failed before any test ran")
        } else {
            tail.join("\n")
        }),
        site: find_go_site(&raw, root),
        frames: Vec::new(),
        raw_span: None,
        evidence: structured_evidence(),
    });
}

/// `go test` without `-json`: `=== RUN`/`--- FAIL` blocks per test.
fn text_fallback(
    out_bytes: &[u8],
    err_bytes: &[u8],
    records: &mut Vec<TestOutcomeRecord>,
    diagnostics: &mut Vec<Diagnostic>,
    pkg_outputs: &BTreeMap<String, String>,
    root: &str,
) {
    let _ = pkg_outputs;
    let mut current: Option<(String, String)> = None; // (pkg?, test) - pkg unknown in text mode
    let mut buf: Vec<String> = Vec::new();
    let flush = |records: &mut Vec<TestOutcomeRecord>,
                 diagnostics: &mut Vec<Diagnostic>,
                 current: &mut Option<(String, String)>,
                 buf: &mut Vec<String>,
                 outcome: Outcome,
                 root: &str| {
        if let Some((_, test)) = current.take() {
            let raw = buf.join("\n");
            buf.clear();
            records.push(TestOutcomeRecord {
                test: go_test_id("", &test),
                outcome,
                duration_ms: None,
            });
            if outcome == Outcome::Failed {
                let is_panic = raw.contains("panic:");
                let site = find_go_site(&raw, root);
                diagnostics.push(Diagnostic {
                    origin: if is_panic {
                        Origin::Crash
                    } else {
                        Origin::Test
                    },
                    kind: if is_panic {
                        DiagKind::Crash
                    } else {
                        DiagKind::TestFailure
                    },
                    test: Some(go_test_id("", &test)),
                    error_type: Some(test.clone()),
                    message: cap_message(if raw.trim().is_empty() {
                        format!("{test} failed")
                    } else {
                        raw
                    }),
                    site,
                    frames: Vec::new(),
                    raw_span: None,
                    evidence: crate::adapters::common::parsed_evidence(),
                });
            }
        }
    };
    for (line, _, _) in split_lines_lossy(out_bytes)
        .into_iter()
        .chain(split_lines_lossy(err_bytes))
    {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("=== RUN") {
            let name = rest.trim().to_owned();
            flush(
                records,
                diagnostics,
                &mut current,
                &mut buf,
                Outcome::Passed,
                root,
            );
            current = Some((String::new(), name));
            continue;
        }
        if let Some((name, outcome)) = parse_text_result(t) {
            if current.as_ref().is_some_and(|(_, cur)| cur == &name) {
                flush(records, diagnostics, &mut current, &mut buf, outcome, root);
            }
            continue;
        }
        if current.is_some() {
            buf.push(line.clone());
        }
    }
    flush(
        records,
        diagnostics,
        &mut current,
        &mut buf,
        Outcome::Passed,
        root,
    );
}

fn parse_text_result(t: &str) -> Option<(String, Outcome)> {
    for (prefix, outcome) in [
        ("--- FAIL:", Outcome::Failed),
        ("--- PASS:", Outcome::Passed),
        ("--- SKIP:", Outcome::Skipped),
    ] {
        if let Some(rest) = t.strip_prefix(prefix) {
            let name = rest.split_whitespace().next().unwrap_or("").to_owned();
            if !name.is_empty() {
                return Some((name, outcome));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::Parser as _;
    use crate::{ExitInfo, InvocationKind};
    use std::io::Cursor;

    fn parse(stdout: &str, code: i32) -> ParseResult {
        let parser = GoParser;
        let mut so = Cursor::new(stdout.as_bytes().to_vec());
        let mut se = Cursor::new(Vec::new());
        let ctx = ParseCtx::new(ExitInfo::Code(code), InvocationKind::Test);
        parser.parse(&mut so, &mut se, &ctx)
    }

    #[test]
    fn subtest_panic_attaches_to_child() {
        let stdout = concat!(
            "{\"Action\":\"run\",\"Package\":\"ex/a\",\"Test\":\"TestP\"}\n",
            "{\"Action\":\"run\",\"Package\":\"ex/a\",\"Test\":\"TestP/kid\"}\n",
            "{\"Action\":\"output\",\"Package\":\"ex/a\",\"Test\":\"TestP/kid\",\"Output\":\"--- FAIL: TestP/kid (0.00s)\\n\"}\n",
            "{\"Action\":\"fail\",\"Package\":\"ex/a\",\"Test\":\"TestP/kid\",\"Elapsed\":0}\n",
            "{\"Action\":\"output\",\"Package\":\"ex/a\",\"Test\":\"TestP\",\"Output\":\"panic: boom [recovered, repanicked]\\n\"}\n",
            "{\"Action\":\"output\",\"Package\":\"ex/a\",\"Test\":\"TestP\",\"Output\":\"goroutine 8 [running]:\\n\"}\n",
            "{\"Action\":\"output\",\"Package\":\"ex/a\",\"Test\":\"TestP\",\"Output\":\"panic({0x1})\\n\"}\n",
            "{\"Action\":\"output\",\"Package\":\"ex/a\",\"Test\":\"TestP\",\"Output\":\"\\t/usr/local/go/src/runtime/panic.go:859 +0x125\\n\"}\n",
            "{\"Action\":\"output\",\"Package\":\"ex/a\",\"Test\":\"TestP\",\"Output\":\"ex/a.TestP.func1()\\n\"}\n",
            "{\"Action\":\"output\",\"Package\":\"ex/a\",\"Test\":\"TestP\",\"Output\":\"\\t/home/x/proj/a_test.go:6 +0x25\\n\"}\n",
            "{\"Action\":\"fail\",\"Package\":\"ex/a\",\"Test\":\"TestP\",\"Elapsed\":0}\n",
            "{\"Action\":\"fail\",\"Package\":\"ex/a\",\"Elapsed\":0.01}\n",
        );
        let r = parse(stdout, 1);
        assert_eq!(r.totals.failed, 1, "parent shadowed: {:?}", r.outcomes);
        assert_eq!(r.diagnostics.len(), 1);
        let d = &r.diagnostics[0];
        assert_eq!(d.test.as_ref().map(|t| t.name.as_str()), Some("TestP/kid"));
        assert_eq!(d.origin, Origin::Crash);
        assert!(d.message.contains("panic: boom"), "{}", d.message);
        assert_eq!(
            d.site.as_ref().map(|s| (s.file.as_str(), s.line)),
            Some(("/home/x/proj/a_test.go", 6))
        );
    }

    #[test]
    fn empty_module_no_tests() {
        let stdout = concat!(
            "{\"Action\":\"start\",\"Package\":\"ex/e\"}\n",
            "{\"Action\":\"output\",\"Package\":\"ex/e\",\"Output\":\"?   \\tex/e\\t[no test files]\\n\"}\n",
            "{\"Action\":\"skip\",\"Package\":\"ex/e\",\"Elapsed\":0}\n",
        );
        let r = parse(stdout, 0);
        assert_eq!(r.candidate_verdict, crate::model::Verdict::NoTests);
        assert_eq!(r.tests_run(), 0);
    }

    #[test]
    fn build_error_extracts_file_and_line_site() {
        let stdout = concat!(
            "{\"Action\":\"build-output\",\"ImportPath\":\"ex/a\",\"Output\":\"# ex/a\\n\"}\n",
            "{\"Action\":\"build-output\",\"ImportPath\":\"ex/a\",\"Output\":\"gjson.go:23:2: undefined: foo\\n\"}\n",
            "{\"Action\":\"build-fail\",\"ImportPath\":\"ex/a\"}\n",
        );
        let r = parse(stdout, 1);
        assert_eq!(r.diagnostics.len(), 1);
        let d = &r.diagnostics[0];
        assert_eq!(d.kind, DiagKind::CompileError);
        assert_eq!(
            d.site.as_ref().map(|s| (s.file.as_str(), s.line)),
            Some(("gjson.go", 23))
        );
    }
}
