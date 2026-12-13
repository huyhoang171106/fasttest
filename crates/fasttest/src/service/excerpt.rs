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

/// Blank or pure gutter/underline lines (`|`, `^^^`, `---`) carry no
/// evidence on their own.
fn decoration(l: &str) -> bool {
    l.chars()
        .all(|c| matches!(c, ' ' | '\t' | '|' | '^' | '-' | '=' | '~' | '+'))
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
                .filter(|l| !decoration(l))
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
        let t = l.trim();
        // pytest `E   msg` is shown as `msg` in the group headline.
        let t = t.strip_prefix("E ").map_or(t, str::trim_start);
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
}
