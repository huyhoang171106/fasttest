//! VOLATILE / LITERAL masks (ADR-006 `fp1`).
//!
//! `VOLATILE` tokens are rewritten to `<volatile>` so `fp_strict` is
//! invariant under them. `LITERALS = VOLATILE + numbers + quoted
//! strings + all hex`, rewritten to `<literal>` so `cluster` (and
//! `fp_stable`) are invariant under literal rewrites while
//! `fp_strict` stays sensitive to them (over-splitting is the safe
//! direction: distinct literals never merge).

use regex::Regex;
use std::sync::OnceLock;

/// Which mask to apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskKind {
    /// VOLATILE only (used by `fp_strict`).
    Volatile,
    /// VOLATILE + all numbers + quoted strings + all hex (used by
    /// `cluster` / `fp_stable` discriminant).
    Literals,
}

const VOLATILE_TOKEN: &str = "<volatile>";

/// Compile a static pattern; a failure here is a programmer error
/// caught by the test suite, never a runtime input.
pub(crate) fn static_regex(pattern: &str) -> Regex {
    match Regex::new(pattern) {
        Ok(re) => re,
        Err(e) => panic!("static regex {pattern:?}: {e}"),
    }
}
const LITERAL_TOKEN: &str = "<literal>";

struct Patterns {
    ansi_csi: Regex,
    ansi_osc: Regex,
    ansi_esc_other: Regex,
    uuid: Regex,
    iso_ts: Regex,
    epoch: Regex,
    duration: Regex,
    thread_paren: Regex,
    thread_id: Regex,
    goroutine: Regex,
    pid: Regex,
    host_port: Regex,
    temp_pytest: Regex,
    temp_generic: Regex,
    addr_at: Regex,
    addr_in: Regex,
    quoted: Regex,
    hex_prefixed: Regex,
    number: Regex,
    bare_hex: Regex,
}

fn patterns() -> &'static Patterns {
    static P: OnceLock<Patterns> = OnceLock::new();
    P.get_or_init(|| Patterns {
        ansi_csi: static_regex("\x1b\\[[0-9;?]*[ -/]*[@-~]"),
        ansi_osc: static_regex("\x1b\\][^\x07\x1b]*(\x07|\x1b\\\\)?"),
        ansi_esc_other: static_regex("\x1b[@-Z\\-_]"),
        uuid: static_regex(
            "(?i)\\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\\b",
        ),
        iso_ts: static_regex(
            r"\b\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?)?\b",
        ),
        // Epoch seconds (2020-2029) and milliseconds; narrower than
        // "all numbers" so literal numbers stay literal.
        epoch: static_regex(r"\b1[6-9]\d{8}(?:\.\d+)?\b|\b1[6-9]\d{11}\b"),
        duration: static_regex(
            r"\b\d+(?:\.\d+)?\s*(?:ms|µs|us|ns|seconds|second|sec|minutes|minute|min|s|m|h)\b",
        ),
        thread_paren: static_regex(r"thread '[^']*'\s*\(\d+\)"),
        thread_id: static_regex(r"(?i)\bThreadId\(\d+\)|\bthread\s*#\d+"),
        goroutine: static_regex(r"\bgoroutine\s+\d+"),
        pid: static_regex(r"(?i)\bpid\s*[= ]\s*\d+"),
        host_port: static_regex(r"\b(?:localhost|(?:\d{1,3}\.){3}\d{1,3}|\[::1\]):\d+\b"),
        temp_pytest: static_regex(
            r#"(?:/tmp/|/private/tmp/)[^\s:'"]*pytest-of-[^\s/'"]+(?:/[^\s/'"]+)*"#,
        ),
        temp_generic: static_regex(r#"(?:/tmp/|/private/tmp/|/var/folders/[^\s/'"]+/T/)[^\s/'"]+"#),
        addr_at: static_regex(r"(\bat\s+)0x[0-9a-fA-F]{6,}"),
        addr_in: static_regex(r"0x[0-9a-fA-F]{6,}(\s+in\b)"),
        quoted: static_regex(r#"'[^'\n]+'|"[^"\n]+"#),
        hex_prefixed: static_regex(r"(?i)\b0x[0-9a-f]+\b"),
        number: static_regex(r"\b\d+(?:\.\d+)?\b"),
        bare_hex: static_regex(r"(?i)\b[0-9a-f]{6,}\b"),
    })
}

fn strip_root_prefix(text: &str, root: &str) -> String {
    let root = root.trim_end_matches('/');
    if root.is_empty() {
        return text.to_owned();
    }
    let with_slash = format!("{root}/");
    let mut out = text.replace(&with_slash, "");
    // Only strip bare `root` when followed by a path/token boundary
    // (never turn `/apple` into `le` when `root == "/app"`).
    let mut result = String::with_capacity(out.len());
    let bytes = out.as_bytes();
    let mut i = 0;
    while let Some(pos) = out[i..].find(root) {
        let abs = i + pos;
        let after = abs + root.len();
        let next_is_boundary = bytes.get(after).is_none_or(|&b| {
            b.is_ascii_whitespace() || matches!(b, b':' | b'\'' | b'"' | b')' | b']' | b',' | b';')
        });
        result.push_str(&out[i..abs]);
        if !next_is_boundary {
            result.push_str(root);
        }
        i = after;
    }
    result.push_str(&out[i..]);
    out = result;
    out
}

fn apply_volatile(text: &str, root_prefix: Option<&str>) -> String {
    let p = patterns();
    let mut out = text.to_owned();
    // Strip ANSI escapes first so colored paths relativize cleanly.
    out = p.ansi_osc.replace_all(&out, "").into_owned();
    out = p.ansi_csi.replace_all(&out, "").into_owned();
    out = p.ansi_esc_other.replace_all(&out, "").into_owned();
    // Repo-absolute prefix before other patterns can partially mask it.
    if let Some(root) = root_prefix
        && !root.is_empty()
    {
        out = strip_root_prefix(&out, root);
    }
    out = p.uuid.replace_all(&out, VOLATILE_TOKEN).into_owned();
    out = p.iso_ts.replace_all(&out, VOLATILE_TOKEN).into_owned();
    out = p.epoch.replace_all(&out, VOLATILE_TOKEN).into_owned();
    out = p
        .thread_paren
        .replace_all(&out, "thread '<volatile>' (<volatile>)")
        .into_owned();
    out = p.thread_id.replace_all(&out, VOLATILE_TOKEN).into_owned();
    out = p
        .goroutine
        .replace_all(&out, "goroutine <volatile>")
        .into_owned();
    out = p.pid.replace_all(&out, "pid=<volatile>").into_owned();
    out = p.host_port.replace_all(&out, VOLATILE_TOKEN).into_owned();
    out = p.temp_pytest.replace_all(&out, VOLATILE_TOKEN).into_owned();
    out = p
        .temp_generic
        .replace_all(&out, VOLATILE_TOKEN)
        .into_owned();
    out = p.duration.replace_all(&out, VOLATILE_TOKEN).into_owned();
    out = p
        .addr_at
        .replace_all(&out, format!("${{1}}{VOLATILE_TOKEN}"))
        .into_owned();
    out = p
        .addr_in
        .replace_all(&out, format!("{VOLATILE_TOKEN}${{1}}"))
        .into_owned();
    out
}

fn apply_literals(text: &str) -> String {
    let p = patterns();
    let mut out = text.to_owned();
    out = p.quoted.replace_all(&out, LITERAL_TOKEN).into_owned();
    out = p.hex_prefixed.replace_all(&out, LITERAL_TOKEN).into_owned();
    out = p.number.replace_all(&out, LITERAL_TOKEN).into_owned();
    out = p.bare_hex.replace_all(&out, LITERAL_TOKEN).into_owned();
    out
}

/// Mask `message` under `kind`. `root_prefix` (the repo absolute path,
/// when known) is VOLATILE: it is stripped so absolute and relative
/// spellings of the same message fingerprint identically.
pub fn mask_message(message: &str, kind: MaskKind, root_prefix: Option<&str>) -> String {
    let vol = apply_volatile(message, root_prefix);
    match kind {
        MaskKind::Volatile => vol,
        MaskKind::Literals => apply_literals(&vol),
    }
}

/// Truncate `s` to at most `max_bytes` bytes on a char boundary.
pub fn truncate_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Truncate to at most `max_bytes` bytes on a char boundary.
fn truncate_string(s: &str, max_bytes: usize) -> String {
    truncate_bytes(s, max_bytes).to_owned()
}

/// Is this line boilerplate (carries no discriminant information of
/// its own)? Rust `assert_eq!` failures and pytest `assert` rewrites
/// put the interesting values on the following lines (ADR-006).
pub fn is_boilerplate_line(line: &str) -> bool {
    let t = line.trim();
    t.starts_with("assertion `left == right` failed")
        || t.starts_with("assert ")
        || t.starts_with("assert(")
        || t == "assertion failed"
}

/// The cluster/`fp_stable` discriminant: `mask(first_line, LITERALS)`,
/// with the first non-boilerplate line appended (total ≤200 B) when
/// the first line is boilerplate (ADR-006, A2 L-H4).
pub fn discriminant(message: &str, root_prefix: Option<&str>) -> String {
    let mut lines = message.lines();
    let first = lines.next().unwrap_or("");
    let mut out = mask_message(first, MaskKind::Literals, root_prefix);
    if is_boilerplate_line(first) {
        for line in lines {
            if !line.trim().is_empty() && !is_boilerplate_line(line) {
                let extra = mask_message(line, MaskKind::Literals, root_prefix);
                out = format!("{out}\n{extra}");
                break;
            }
        }
    }
    truncate_string(&out, 200)
}
