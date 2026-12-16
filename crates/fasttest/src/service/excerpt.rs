//! Raw-output backfill for failing text summaries (ADR-033). The
//! structured render of a failing run often uses under a third of the
//! 4 KB budget; the rest goes to verbatim raw lines ranked by failure
//! markers, plus the output tail. Text mode only: JSON envelopes,
//! groups and fingerprints are unchanged.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use fasttest_core::adapters::generic::strip_ansi;

/// Per-stream read window: the tail of a huge log is where failures
/// and summaries live.
const READ_TAIL: u64 = 1 << 20;
const LINE_CAP: usize = 240;
const TAIL_LINES: usize = 8;
const BEFORE: usize = 2;
const AFTER: usize = 8;
/// Logs smaller than this render as one contiguous run from just
/// before the first failure marker: in a short log the failure block
/// is contiguous, and marker windows would fragment it.
const SMALL_LOG: usize = 12_000;

fn read_tail(p: &Path) -> String {
    let Ok(mut f) = std::fs::File::open(p) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len > READ_TAIL {
        let _ = f.seek(SeekFrom::Start(len - READ_TAIL));
    }
    let mut buf = Vec::new();
    let _ = f.take(READ_TAIL).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// `2024-01-02T03:04:05.123Z ` (GitHub Actions) prefixes carry no signal.
fn strip_ts(l: &str) -> &str {
    let b = l.as_bytes();
    if b.len() > 20
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && let Some(z) = l[..l.len().min(40)].find('Z')
    {
        return l[z + 1..].trim_start_matches(' ');
    }
    l
}

fn score(line: &str) -> u32 {
    let low = line.to_ascii_lowercase();
    let t = line.trim_start();
    let mut s = 0;
    if t.starts_with("E ")
        || t.starts_with("FAILED")
        || t.starts_with("--- FAIL")
        || t.starts_with("thread '")
        || low.contains("error:")
        || low.contains("error[")
        || low.contains("panicked")
        || low.contains("traceback")
        || low.contains("assert")
        || low.contains("exception")
        || low.contains("expected")
        || t.starts_with("left:")
        || t.starts_with("right:")
        || line.contains('✗')
        || line.contains('×')
        || t.starts_with('●')
    {
        s += 3;
    } else if low.contains("error") || low.contains("fail") || low.contains("fatal") {
        s += 2;
    }
    if s > 0 && fasttest_core::adapters::generic::find_location(t).is_some() {
        s += 1;
    }
    s
}

/// Blank or pure gutter/underline/separator lines (`|`, `^^^`, `---`, `⎯⎯⎯`)
/// carry no evidence on their own.
fn decoration(l: &str) -> bool {
    l.chars().all(|c| {
        matches!(
            c,
            ' ' | '\t' | '|' | '^' | '-' | '=' | '~' | '+' | '⎯' | '─' | '━' | '═'
        )
    })
}

/// Skipped-test lines and runner summary banners/footers carry no failure
/// signal in `raw:` backfill.
fn is_runner_noise(l: &str) -> bool {
    let t = l.trim();
    if t.is_empty() {
        return true;
    }
    if t.starts_with("JSON report written to ") {
        return true;
    }
    if let Some(rest) = t.strip_prefix("Start at ") {
        let b = rest.trim_start().as_bytes();
        return b.len() >= 8
            && b[0].is_ascii_digit()
            && b[1].is_ascii_digit()
            && b[2] == b':'
            && b[3].is_ascii_digit()
            && b[4].is_ascii_digit()
            && b[5] == b':'
            && b[6].is_ascii_digit()
            && b[7].is_ascii_digit()
            && score(l) == 0;
    }
    if let Some(rest) = t.strip_prefix("Duration ") {
        let rest = rest.trim_start();
        let (tok, after) = match rest.find(|c: char| c.is_ascii_whitespace()) {
            Some(i) => (&rest[..i], rest[i..].trim_start()),
            None => (rest, ""),
        };
        return is_timing_token(tok)
            && (after.is_empty() || after.starts_with('('))
            && score(l) == 0;
    }
    if let Some(rest) = t.strip_prefix("Test Files ") {
        return rest
            .trim_start()
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_digit);
    }
    if let Some(rest) = t.strip_prefix("RUN  v") {
        return rest.as_bytes().first().is_some_and(u8::is_ascii_digit);
    }
    if t.starts_with("↓ ") {
        return score(l) < 3;
    }
    if t.starts_with("--- SKIP:") || t == "SKIP" {
        return true;
    }
    if t.starts_with("SKIP  ") || t.starts_with("SKIP\t") {
        return score(l) == 0;
    }
    t.ends_with("... skipped")
        && !t.starts_with(['+', '-', '|', '>'])
        && fasttest_core::adapters::generic::find_location(t).is_none()
        && score(l) == 0
}

fn is_timing_token(tok: &str) -> bool {
    let num = tok
        .strip_suffix("ms")
        .or_else(|| tok.strip_suffix('s'))
        .unwrap_or("");
    !num.is_empty()
        && !num.starts_with('.')
        && !num.ends_with('.')
        && num.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && num.bytes().filter(|&b| b == b'.').count() <= 1
}

fn strip_trailing_timing(s: &str, strip_bare: bool) -> &str {
    let s = s.trim_end();
    if let Some(open) = s.rfind('(')
        && s.ends_with(')')
        && is_timing_token(&s[open + 1..s.len() - 1])
    {
        return s[..open].trim_end();
    }
    if strip_bare
        && let Some(ws) = s.rfind(|c: char| c.is_ascii_whitespace())
        && is_timing_token(&s[ws + 1..])
    {
        return s[..ws].trim_end();
    }
    s
}

/// Normalize a line for deduplication against `shown`: trim whitespace,
/// strip common gutter/bullet prefixes and trailing timing tokens.
fn normalize_for_dedup(l: &str) -> &str {
    let mut s = l.trim();
    let mut has_status_prefix = false;
    loop {
        let next = if let Some(rest) = s.strip_prefix("E ") {
            rest.trim_start()
        } else if let Some(rest) = s.strip_prefix(['|', '>']) {
            rest.trim_start()
        } else if let Some(rest) = s.strip_prefix(['×', '✗', '→', '❯', '●']) {
            has_status_prefix = true;
            rest.trim_start()
        } else {
            break;
        };
        s = next;
    }
    strip_trailing_timing(s, has_status_prefix)
}

fn cap(l: &str) -> String {
    if l.len() <= LINE_CAP {
        return l.to_owned();
    }
    let mut end = LINE_CAP;
    while !l.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &l[..end])
}

/// `go test -json` events carry the human output in `Output`; the
/// event envelope itself is noise. Non-output events are dropped and
/// every other line passes through unchanged. Cargo
/// `--message-format json` lines are noise too, except a compiler
/// message, which renders as its human text.
fn go_json_output(line: &str) -> Option<String> {
    if ["{\"reason\"", "{\"executable\"", "{\"cfgs\"", "{\"error\""]
        .iter()
        .any(|p| line.starts_with(p))
    {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            return Some(line.to_owned());
        };
        return v
            .pointer("/message/rendered")
            .and_then(|r| r.as_str())
            .map(|r| r.trim_end().to_owned());
    }
    if !(line.starts_with("{\"Time\"") || line.starts_with("{\"Action\"")) {
        return Some(line.to_owned());
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return Some(line.to_owned());
    };
    let out = v
        .get("Output")
        .and_then(|o| o.as_str())?
        .trim_end_matches('\n');
    // Progress frames of passing tests drown the failure lines.
    let t = out.trim_start();
    let progress = [
        "=== RUN",
        "=== PAUSE",
        "=== CONT",
        "--- PASS",
        "--- SKIP",
        "PASS",
        "ok  ",
    ];
    if progress.iter().any(|p| t.starts_with(p)) {
        return None;
    }
    Some(out.to_owned())
}

/// Raw lines from `run_dir/{stdout,stderr}` worth showing, in output
/// order with `…` between gaps, at most `budget` bytes once indented.
/// Lines already in `shown` are skipped.
pub(crate) fn raw_excerpt(run_dir: &Path, shown: &str, budget: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut raw_bytes = 0usize;
    for stream in ["stdout", "stderr"] {
        let text = strip_ansi(&read_tail(&run_dir.join(stream)));
        raw_bytes += text.len();
        lines.extend(
            text.lines()
                .filter_map(go_json_output)
                .map(|l| strip_ts(&l).trim_end().to_owned())
                .filter(|l| !decoration(l) && !is_runner_noise(l))
                .map(|l| cap(&l)),
        );
    }
    select(&lines, shown, budget, raw_bytes < SMALL_LOG)
}

/// `small`: the uncapped log is under SMALL_LOG bytes (capping long
/// progress lines must not make a big CI log look small).
fn select(lines: &[String], shown: &str, budget: usize, small: bool) -> Vec<String> {
    const INDENT: usize = 4;
    let n = lines.len();
    let dup = |l: &str| {
        let t = normalize_for_dedup(l);
        t.len() >= 12 && shown.contains(t)
    };
    if small {
        let start = (0..n)
            .find(|&i| score(&lines[i]) > 0)
            .map_or(0, |i| i.saturating_sub(BEFORE));
        let mut used = 0usize;
        let mut out = Vec::new();
        for l in &lines[start..] {
            if dup(l) {
                continue;
            }
            used += l.len() + INDENT + 1;
            if used > budget {
                break;
            }
            out.push(l.clone());
        }
        // A marker near the end leaves budget: spend it on the lines
        // just before the run.
        let mut before = Vec::new();
        for l in lines[..start].iter().rev() {
            if dup(l) {
                continue;
            }
            used += l.len() + INDENT + 1;
            if used > budget {
                break;
            }
            before.push(l.clone());
        }
        before.reverse();
        before.extend(out);
        return before;
    }
    let mut keep = vec![false; n];
    let mut used = 0usize;
    let take = |i: usize, keep: &mut Vec<bool>, used: &mut usize| -> bool {
        if keep[i] || dup(&lines[i]) {
            return true;
        }
        let cost = lines[i].len() + INDENT + 1;
        if *used + cost > budget {
            return false;
        }
        keep[i] = true;
        *used += cost;
        true
    };
    // Anchors: strongest marker first, later lines first on ties
    // (the cause usually sits near the end of a failing log).
    let mut anchors: Vec<(u32, usize)> = (0..n)
        .map(|i| (score(&lines[i]), i))
        .filter(|(s, _)| *s > 0)
        .collect();
    anchors.sort_by(|a, b| b.cmp(a));
    for i in n.saturating_sub(TAIL_LINES)..n {
        take(i, &mut keep, &mut used);
    }
    'outer: for (_, a) in anchors {
        for i in a.saturating_sub(BEFORE)..(a + AFTER + 1).min(n) {
            if !take(i, &mut keep, &mut used) {
                if i == a {
                    continue 'outer;
                }
                break;
            }
        }
        if used + 40 > budget {
            break;
        }
    }
    // Leftover budget extends the tail backwards (summaries and the
    // last failure sit there).
    for i in (0..n).rev() {
        if !take(i, &mut keep, &mut used) {
            break;
        }
    }
    let mut out = Vec::new();
    let mut last: Option<usize> = None;
    for (i, l) in lines.iter().enumerate() {
        if !keep[i] {
            continue;
        }
        if last.is_some_and(|p| p + 1 != i) {
            out.push("…".to_owned());
        }
        out.push(l.clone());
        last = Some(i);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn small_log_renders_contiguously_from_first_marker() {
        let mut ls: Vec<String> = (0..40).map(|i| format!("build step {i} ok")).collect();
        ls[10] = "src/a.py:3: error: Name \"x\" is not defined  [name-defined]".to_owned();
        ls[11] = "src/a.py:3: note: context line without a marker".to_owned();
        let out = select(&ls, "", 400, true);
        assert_eq!(out[0], "build step 8 ok", "{out:?}");
        assert!(
            out.iter().any(|l| l.contains("note: context line")),
            "{out:?}"
        );
        assert!(!out.iter().any(|l| l == "…"), "contiguous: {out:?}");
        assert!(out.iter().map(|l| l.len() + 5).sum::<usize>() <= 400);
    }

    #[test]
    fn keeps_marker_windows_and_tail_within_budget() {
        // A large log (small = false): marker windows apply.
        let mut ls: Vec<String> = (0..800).map(|i| format!("noise line number {i}")).collect();
        ls[50] = "E   assert 3 == 4".to_owned();
        ls[51] = "E    +  where 3 = add(1, 1)".to_owned();
        let out = select(&ls, "", 600, false);
        let joined = out.join("\n");
        assert!(joined.contains("E   assert 3 == 4"), "{joined}");
        assert!(joined.contains("where 3 = add"), "{joined}");
        assert!(
            joined.contains("noise line number 799"),
            "tail kept: {joined}"
        );
        assert!(joined.contains('…'));
        let bytes: usize = out.iter().map(|l| l.len() + 5).sum();
        assert!(bytes <= 600 + 5 * 4, "{bytes}");
    }

    #[test]
    fn skips_lines_already_shown() {
        let ls = v(&["E   AssertionError: boom happened", "tail"]);
        let out = select(&ls, "  AssertionError: boom happened", 4000, false);
        assert_eq!(out, v(&["tail"]));
    }

    #[test]
    fn decoration_lines_are_noise() {
        assert!(decoration("    |"));
        assert!(decoration("  ^^^^ --- "));
        assert!(!decoration("    |  ---- borrow here"));
    }

    #[test]
    fn go_json_events_render_their_output() {
        let ev = r#"{"Time":"2026-01-01T00:00:00Z","Action":"output","Package":"p","Test":"T","Output":"    x_test.go:9: want 1, got 2\n"}"#;
        assert_eq!(
            go_json_output(ev).as_deref(),
            Some("    x_test.go:9: want 1, got 2")
        );
        let pass = r#"{"Time":"2026-01-01T00:00:00Z","Action":"pass","Package":"p","Test":"T"}"#;
        assert_eq!(go_json_output(pass), None);
        let art = r#"{"reason":"compiler-artifact","executable":null}"#;
        assert_eq!(go_json_output(art), None);
        let msg = r#"{"reason":"compiler-message","message":{"rendered":"error[E0308]: bad\n"}}"#;
        assert_eq!(go_json_output(msg).as_deref(), Some("error[E0308]: bad"));
        let run = r#"{"Action":"output","Output":"=== RUN   TestX\n"}"#;
        assert_eq!(go_json_output(run), None);
        assert_eq!(go_json_output("plain line").as_deref(), Some("plain line"));
    }

    #[test]
    fn strips_github_timestamps() {
        assert_eq!(
            strip_ts("2024-01-02T03:04:05.1234567Z error: x"),
            "error: x"
        );
        assert_eq!(strip_ts("plain"), "plain");
    }

    #[test]
    fn filters_skipped_tests_and_runner_banners() {
        assert!(decoration("⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯"));
        assert!(is_runner_noise(" ↓ __tests__/base.js > skipped case"));
        assert!(is_runner_noise("--- SKIP: TestOptional (0.00s)"));
        assert!(is_runner_noise("SKIP  pkg/foo"));
        assert!(is_runner_noise("test_feature ... skipped"));
        assert!(is_runner_noise("JSON report written to /tmp/vitest.json"));
        assert!(is_runner_noise("Start at 22:05:32"));
        assert!(is_runner_noise("Duration  3.48s (transform 200ms)"));
        assert!(is_runner_noise("Test Files  4 failed | 12 passed (16)"));
        assert!(is_runner_noise("RUN  v2.1.8 /repo"));

        // Actual failure/assertion/diff/SQL lines must be kept.
        assert!(!is_runner_noise("AssertionError: expected 0 skipped"));
        assert!(!is_runner_noise("Error: unexpected nil pointer"));
        assert!(!is_runner_noise("stderr: connection refused on port 5432"));
        assert!(!is_runner_noise(
            "  Duration mismatch: expected 5s, got 10s"
        ));
        assert!(!is_runner_noise("  Start at index 5 failed: out of bounds"));
        assert!(!is_runner_noise(
            "  Test Files failed to compile: SyntaxError: bad token"
        ));
        assert!(!is_runner_noise(
            "  SKIP failed: cleanup error: connection reset"
        ));
        assert!(!is_runner_noise("    SKIP LOCKED"));
        assert!(!is_runner_noise(
            "  ↓ AssertionError: expected ↑ Ascending, got ↓ Descending"
        ));
        assert!(!is_runner_noise(
            "    parser_test.go:19: want 0, got 2 skipped"
        ));
        assert!(!is_runner_noise("- 0 skipped"));
        assert!(!is_runner_noise("+ 1 skipped"));
        assert!(!is_runner_noise("  43 |     // handle skipped"));
    }

    #[test]
    fn normalized_dedup_skips_gutter_and_timing_variants() {
        let shown = concat!(
            "    | const next = produce(base, d => {\n",
            "    > url_test.go:63: Expected \"/a/\", got \"/a\"\n",
            "    × failed to parse config\n",
        );
        let ls = v(&[
            "  > const next = produce(base, d => {",
            "      url_test.go:63: Expected \"/a/\", got \"/a\" (0.00s)",
            "  → failed to parse config 12ms",
            "  stderr: unseen diagnostic detail here",
        ]);
        let out = select(&ls, shown, 4000, false);
        assert_eq!(out, v(&["  stderr: unseen diagnostic detail here"]));
    }

    #[test]
    fn strip_trailing_timing_handles_multibyte_whitespace_and_distinct_durations() {
        // Multibyte Unicode whitespace must not panic in strip_trailing_timing.
        assert_eq!(
            normalize_for_dedup("× AssertionError: expected '10\u{00a0}USD'"),
            "AssertionError: expected '10\u{00a0}USD'"
        );
        assert_eq!(
            normalize_for_dedup("× expected 10\u{202f}items"),
            "expected 10\u{202f}items"
        );
        assert_eq!(
            normalize_for_dedup("× エラー\u{3000}詳細"),
            "エラー\u{3000}詳細"
        );
        assert!(!is_timing_token("1.2.3s"));
        assert!(!is_timing_token(".5s"));
        assert!(!is_timing_token("5.s"));

        // Distinct failure lines ending in duration literals must both survive.
        let shown = "    timeout_test.go:63: expected duration 10s\n";
        let ls = v(&[
            "    timeout_test.go:63: expected duration 10s",
            "    timeout_test.go:63: expected duration 60s",
        ]);
        let out = select(&ls, shown, 4000, false);
        assert_eq!(out, v(&["    timeout_test.go:63: expected duration 60s"]));
    }

    #[test]
    fn raw_excerpt_filters_noise_and_preserves_unseen_stderr() {
        let dir =
            std::env::temp_dir().join(format!("fasttest-excerpt-noise-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("create_dir_all: {e}"));
        std::fs::write(
            dir.join("stdout"),
            concat!(
                "RUN  v2.1.8 /repo\n",
                " ↓ __tests__/a.js > skipped one\n",
                "--- SKIP: TestSkip (0.00s)\n",
                "⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯⎯\n",
                "  × AssertionError: already shown failure 7ms\n",
                "Test Files  1 failed | 10 passed (11)\n",
                "Start at 12:00:00\n",
                "Duration  1.23s\n",
                "JSON report written to /tmp/report.json\n",
            ),
        )
        .unwrap_or_else(|e| panic!("write stdout: {e}"));
        std::fs::write(dir.join("stderr"), "fatal: unseen stderr failure line\n")
            .unwrap_or_else(|e| panic!("write stderr: {e}"));
        let shown = "  AssertionError: already shown failure\n";
        let out = raw_excerpt(&dir, shown, 2000);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(out, v(&["fatal: unseen stderr failure line"]));
    }
}
