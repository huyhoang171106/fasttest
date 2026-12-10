//! Redaction on every derived surface (ADR-012, T3).
//!
//! Core is pure: `service` collects secret values from the
//! environment once and passes them in (see [`secrets_from_env`]).
//! Raw bytes on disk stay verbatim; only derived surfaces (summary,
//! failures, detail incl. `fingerprint_inputs`, history, MCP
//! `read_raw`) are redacted. `--unredacted` is CLI-only and lives in
//! the bin layer, never here.

use regex::Regex;

/// Replacement text for a redacted span.
pub const REDACTED: &str = "[redacted]";

/// Minimum secret length collected from the environment (ADR-012).
pub const MIN_SECRET_LEN: usize = 8;

fn is_secret_name(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        "token",
        "secret",
        "key",
        "passw",
        "auth",
        "cred",
        "session",
        "cookie",
        "dsn",
        "database_url",
    ]
    .iter()
    .any(|m| n.contains(m))
        || n.ends_with("_pass")
        || n.ends_with("_pwd")
}

/// Collect env secret values: names matching
/// `(?i)token|secret|key|passw|auth|cred|session|cookie`, values
/// ≥ [`MIN_SECRET_LEN`] chars.
pub fn secrets_from_env(env: &[(String, String)]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (name, value) in env {
        if is_secret_name(name) && value.chars().count() >= MIN_SECRET_LEN && !out.contains(value) {
            out.push(value.clone());
        }
    }
    out
}

/// Known secret shapes, compiled once. `collect_spans` runs on
/// every derived string (now including each group/occurrence at
/// record time), so compiling them per call dominated the write
/// path.
fn shape_patterns() -> &'static [Regex] {
    static PATTERNS: std::sync::OnceLock<Vec<Regex>> = std::sync::OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            r"gh[opusr]_[A-Za-z0-9]{20,}",
            r"github_pat_[A-Za-z0-9_]{20,}",
            r"(?:sk|rk)_(?:live|test)_[A-Za-z0-9]{16,}",
            r"sk-[A-Za-z0-9_-]{8,}",
            r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b",
            r"\bAIza[0-9A-Za-z_-]{35}\b",
            r"\bglpat-[A-Za-z0-9_-]{20,}\b",
            r"\bnpm_[A-Za-z0-9]{20,}\b",
            r"\bpypi-[A-Za-z0-9_-]{20,}\b",
            r"xox[abprs]-[A-Za-z0-9-]{10,}",
            r"\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\b",
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----",
            r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----",
            r"(?i)\bBearer\s+[A-Za-z0-9._~+/=-]+",
            r"(?i)\bBasic\s+[A-Za-z0-9+/]{8,}={0,2}",
            r"[a-zA-Z][a-zA-Z0-9+.-]*://[^\s/:@]+:[^\s/@]+@",
        ]
        .iter()
        .map(|p| crate::distill::mask::static_regex(p))
        .collect()
    })
}

/// One redaction span in original-text coordinates.
#[derive(Debug, Clone, Copy)]
struct Span {
    start: usize,
    end: usize,
}

fn collect_spans(text: &str, secrets: &[String], extra_patterns: &[&str]) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    // Longest secrets first so overlapping values redact maximally.
    let mut sorted: Vec<&String> = secrets
        .iter()
        .filter(|s| s.chars().count() >= MIN_SECRET_LEN)
        .collect();
    sorted.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for secret in sorted {
        let mut from = 0;
        while let Some(pos) = text[from..].find(secret.as_str()) {
            let start = from + pos;
            spans.push(Span {
                start,
                end: start + secret.len(),
            });
            from = start + secret.len();
        }
    }
    for re in shape_patterns() {
        for m in re.find_iter(text) {
            spans.push(Span {
                start: m.start(),
                end: m.end(),
            });
        }
    }
    thread_local! {
        static EXTRA_RE_CACHE: std::cell::RefCell<std::collections::HashMap<String, Option<Regex>>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
    }
    for pat in extra_patterns {
        // Invalid config patterns are skipped, never a panic.
        EXTRA_RE_CACHE.with(|cache| {
            let mut map = cache.borrow_mut();
            let entry = map
                .entry((*pat).to_owned())
                .or_insert_with(|| Regex::new(pat).ok());
            if let Some(re) = entry {
                for m in re.find_iter(text) {
                    if m.start() < m.end() {
                        spans.push(Span {
                            start: m.start(),
                            end: m.end(),
                        });
                    }
                }
            }
        });
    }
    spans.sort_by_key(|s| (s.start, std::cmp::Reverse(s.end)));
    // Merge overlaps, keeping the longest span at each start.
    let mut merged: Vec<Span> = Vec::new();
    for span in spans {
        if let Some(last) = merged.last_mut()
            && span.start < last.end
        {
            if span.end > last.end {
                last.end = span.end;
            }
            continue;
        }
        merged.push(span);
    }
    merged
}

/// Redact `text`: planted env-secret values (≥8 chars), known secret
/// shapes, and config `extra_patterns` become [`REDACTED`].
pub fn redact_text(text: &str, secrets: &[String], extra_patterns: &[&str]) -> String {
    let spans = collect_spans(text, secrets, extra_patterns);
    if spans.is_empty() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    for span in &spans {
        out.push_str(&text[cursor..span.start]);
        out.push_str(REDACTED);
        cursor = span.end;
    }
    out.push_str(&text[cursor..]);
    out
}

/// Bytes of padding widened on each side of a raw read (ADR-012).
const WIDEN_PAD: usize = 4096;

fn line_start(bytes: &[u8], mut idx: usize) -> usize {
    if idx > bytes.len() {
        idx = bytes.len();
    }
    while idx > 0 && bytes[idx - 1] != b'\n' {
        idx -= 1;
    }
    idx
}

fn line_end(bytes: &[u8], mut idx: usize) -> usize {
    if idx > bytes.len() {
        idx = bytes.len();
    }
    while idx < bytes.len() && bytes[idx] != b'\n' {
        idx += 1;
    }
    idx
}

/// Redact the raw range `[offset, offset+len)` the ADR-012 way: the
/// window is widened to line boundaries plus [`WIDEN_PAD`] bytes each
/// side, redacted as lossy text, and only then sliced — so a secret
/// split across two adjacent reads is still caught. Replacement
/// spans straddling a slice cut are snapped outside the slice.
pub fn redact_range(
    raw: &[u8],
    offset: usize,
    len: usize,
    secrets: &[String],
    extra_patterns: &[&str],
) -> Vec<u8> {
    let start = offset.min(raw.len());
    let end = offset.saturating_add(len).min(raw.len());
    let win_start = line_start(raw, start.saturating_sub(WIDEN_PAD));
    let win_end = line_end(raw, end.saturating_add(WIDEN_PAD).min(raw.len()));
    let window = String::from_utf8_lossy(&raw[win_start..win_end]).into_owned();
    let spans = collect_spans(&window, secrets, extra_patterns);
    // Build redacted window + per-span redacted coordinates.
    let mut redacted = String::with_capacity(window.len());
    let mut cursor = 0;
    let mut placed: Vec<(usize, usize, usize, usize)> = Vec::new(); // orig s/e, red s/e
    for span in &spans {
        redacted.push_str(&window[cursor..span.start]);
        let rs = redacted.len();
        redacted.push_str(REDACTED);
        let re = redacted.len();
        placed.push((span.start, span.end, rs, re));
        cursor = span.end;
    }
    redacted.push_str(&window[cursor..]);

    // Map raw byte offsets into `window` (lossy UTF-8) coordinates so
    // invalid UTF-8 bytes in the prefix never shift the slice.
    let cut_start_orig = String::from_utf8_lossy(&raw[win_start..start]).len();
    let cut_end_orig = String::from_utf8_lossy(&raw[win_start..end]).len();
    let map_cut = |orig: usize, is_start: bool| -> usize {
        let mut delta: isize = 0;
        for &(os, oe, rs, re) in &placed {
            if orig <= os {
                break;
            }
            if orig < oe {
                // Cut inside a redacted span: snap out of the slice.
                return if is_start { re } else { rs };
            }
            delta += re as isize - rs as isize - (oe - os) as isize;
        }
        let mut mapped = (orig as isize + delta).clamp(0, redacted.len() as isize) as usize;
        if is_start {
            while mapped < redacted.len() && !redacted.is_char_boundary(mapped) {
                mapped += 1;
            }
        } else {
            while mapped > 0 && !redacted.is_char_boundary(mapped) {
                mapped -= 1;
            }
        }
        mapped
    };
    let rs = map_cut(cut_start_orig, true);
    let re = map_cut(cut_end_orig, false);
    if rs >= re {
        return Vec::new();
    }
    redacted.as_bytes()[rs..re].to_vec()
}
