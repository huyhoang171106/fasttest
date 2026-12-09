//! Output sanitization against prompt injection (ADR-022, T5).
//!
//! Derived strings pass through here before they reach any surface:
//! ANSI sequences, `\r`, NUL, BiDi controls (`U+202A..U+202E`,
//! `U+2066..U+2069`) and zero-width characters are removed; other C0
//! controls (and DEL) are escaped as `\xNN` text. Untrusted text then
//! appears only inside JSON string fields, never interpolated into
//! `next[]` hints or instruction prose (ADR-012/022).

fn is_removed(c: char) -> bool {
    matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{feff}')
}

/// Strip one ANSI escape sequence starting at `chars[i]` (which is
/// ESC); returns the index just past the sequence.
fn skip_ansi(chars: &[char], mut i: usize) -> usize {
    debug_assert_eq!(chars[i], '\x1b');
    i += 1;
    if i >= chars.len() {
        return i;
    }
    match chars[i] {
        '[' => {
            // CSI: parameter/intermediate bytes until a final byte.
            i += 1;
            while i < chars.len() {
                let c = chars[i];
                i += 1;
                if ('\u{40}'..='\u{7e}').contains(&c) {
                    break;
                }
            }
            i
        }
        ']' => {
            // OSC: until BEL or ST (ESC \).
            i += 1;
            while i < chars.len() {
                if chars[i] == '\x07' {
                    return i + 1;
                }
                if chars[i] == '\x1b' && i + 1 < chars.len() && chars[i + 1] == '\\' {
                    return i + 2;
                }
                i += 1;
            }
            i
        }
        '(' | ')' | '*' | '+' | '-' | '.' | '/' | '#' => {
            // Character-set / designate sequences: ESC + X + one char.
            let mut j = i + 1;
            if j < chars.len() {
                j += 1;
            }
            j
        }
        _ => i + 1,
    }
}

/// Sanitize one derived string (ADR-022).
pub fn sanitize(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\x1b' {
            i = skip_ansi(&chars, i);
            continue;
        }
        i += 1;
        if c == '\r' || c == '\0' || is_removed(c) {
            continue;
        }
        if (c < '\u{20}' && c != '\n' && c != '\t') || c == '\u{7f}' {
            out.push_str(&format!("\\x{:02x}", c as u32));
            continue;
        }
        out.push(c);
    }
    out
}
