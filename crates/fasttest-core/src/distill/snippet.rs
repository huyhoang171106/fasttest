//! Snippets (ADR-014, T4): stored with a content hash, root-jailed.
//!
//! Core is pure and never touches the filesystem (ADR-001): the
//! `service` layer canonicalizes the root and the candidate file,
//! calls [`confine_path`] on the canonical pair, and only then reads
//! bytes and hands them to [`extract_snippet`]. Canonicalizing first
//! is what makes symlink escapes land outside the root and get
//! rejected here. A stored snippet is ±5 lines, ≤2 KiB, plus the
//! sha256 of that region; a deleted/edited file renders the stored
//! text with `changed_since_run: true`.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use thiserror::Error;

/// Source files larger than this are never read for snippets.
pub const MAX_SNIPPET_SOURCE_BYTES: usize = 2 * 1024 * 1024;
/// Stored snippet region cap.
pub const MAX_STORED_SNIPPET_BYTES: usize = 2048;
/// Lines kept on each side of the highlighted line.
const SNIPPET_RADIUS: usize = 5;

/// Snippet confinement/extraction failures.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SnippetError {
    #[error("snippet path escapes the root")]
    OutsideRoot,
    #[error("snippet path is empty")]
    EmptyPath,
    #[error("snippet source too large: {size} bytes (max {max})")]
    TooLarge {
        /// Actual size in bytes.
        size: usize,
        /// Maximum accepted size in bytes.
        max: usize,
    },
    #[error("snippet highlight line {line} out of range (file has {lines} lines)")]
    HighlightOutOfRange {
        /// Requested 1-based line.
        line: u32,
        /// Lines present in the source.
        lines: usize,
    },
}

/// A stored snippet: region text plus its sha256.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    /// 1-based line number of the first stored line.
    pub start_line: u32,
    pub lines: Vec<String>,
    /// 1-based highlighted line.
    pub highlight_line: u32,
    /// sha256 hex of the stored region (`lines` joined by `\n`).
    pub sha256: String,
    pub changed_since_run: bool,
}

fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Lexically normalize a path (resolve `.`/`..` without touching the
/// filesystem). `..` at the root of an absolute path stays at the
/// root; in a relative path it is preserved.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::RootDir => out.push(Path::new("/")),
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            Component::Normal(c) => out.push(c),
            Component::Prefix(p) => out.push(p.as_os_str()),
        }
    }
    out
}

/// Confine `path` under `root`: relative paths resolve against the
/// root, absolute paths must already be inside it, and `..` escapes
/// are rejected. Callers pass canonicalized paths (service layer) so
/// symlink escapes are caught by the same check.
pub fn confine_path(root: &Path, path: &Path) -> Result<PathBuf, SnippetError> {
    if path.as_os_str().is_empty() {
        return Err(SnippetError::EmptyPath);
    }
    let root_n = normalize(root);
    let candidate = if path.is_absolute() {
        normalize(path)
    } else {
        normalize(&root_n.join(path))
    };
    if candidate == root_n || !candidate.starts_with(&root_n) {
        return Err(SnippetError::OutsideRoot);
    }
    Ok(candidate)
}

fn region_bytes(lines: &[String]) -> usize {
    lines.iter().map(|l| l.len() + 1).sum()
}

/// Extract the stored snippet (±5 lines, ≤2 KiB) around a 1-based
/// `highlight_line` from source `bytes` (lossy UTF-8, ≤2 MiB).
pub fn extract_snippet(bytes: &[u8], highlight_line: u32) -> Result<Snippet, SnippetError> {
    if bytes.len() > MAX_SNIPPET_SOURCE_BYTES {
        return Err(SnippetError::TooLarge {
            size: bytes.len(),
            max: MAX_SNIPPET_SOURCE_BYTES,
        });
    }
    let text = String::from_utf8_lossy(bytes);
    let all: Vec<String> = text.lines().map(ToOwned::to_owned).collect();
    if highlight_line == 0 || highlight_line as usize > all.len() {
        return Err(SnippetError::HighlightOutOfRange {
            line: highlight_line,
            lines: all.len(),
        });
    }
    let idx = (highlight_line - 1) as usize;
    let from = idx.saturating_sub(SNIPPET_RADIUS);
    let to = (idx + SNIPPET_RADIUS + 1).min(all.len());
    let mut lines: Vec<String> = all[from..to].to_vec();
    // Shrink to ≤2 KiB by dropping the lines farthest from highlight.
    let mut start = from;
    while region_bytes(&lines) > MAX_STORED_SNIPPET_BYTES && lines.len() > 1 {
        let hl_pos = idx - start;
        if hl_pos > 0 && hl_pos >= lines.len() - 1 - hl_pos {
            lines.remove(0);
            start += 1;
        } else {
            lines.pop();
        }
    }
    // A single remaining line can still exceed the cap (oversized
    // highlight line): truncate it on a char boundary so the stored
    // region stays ≤ MAX_STORED_SNIPPET_BYTES.
    while region_bytes(&lines) > MAX_STORED_SNIPPET_BYTES {
        let last_len = lines.last().map_or(0, |l| l.len() + 1);
        let other_bytes = region_bytes(&lines).saturating_sub(last_len);
        let Some(line) = lines.last_mut() else { break };
        let budget = MAX_STORED_SNIPPET_BYTES.saturating_sub(other_bytes);
        let allowance = budget.saturating_sub(1);
        let mut end = allowance.min(line.len());
        while end > 0 && !line.is_char_boundary(end) {
            end -= 1;
        }
        line.truncate(end);
        if end > 0 {
            break;
        }
        lines.pop();
    }
    let joined = lines.join("\n");
    Ok(Snippet {
        start_line: (start + 1) as u32,
        sha256: sha256_hex(joined.as_bytes()),
        lines,
        highlight_line,
        changed_since_run: false,
    })
}

/// Extract with a 0-based line (pytest xunit1 lines are 0-based;
/// convert to the 1-based model, ADR-014).
pub fn extract_snippet_zero_based(
    bytes: &[u8],
    line_zero_based: u32,
) -> Result<Snippet, SnippetError> {
    extract_snippet(bytes, line_zero_based.saturating_add(1))
}

/// Render a snippet for display: if a stored snippet exists it is
/// always shown; when current bytes are supplied the region hash is
/// recomputed and a mismatch (or a deleted file, `current=None`)
/// sets `changed_since_run`. With no stored snippet, a fresh one is
/// extracted from the current bytes.
pub fn render_snippet(stored: Option<Snippet>, current: Option<&[u8]>) -> Option<Snippet> {
    match stored {
        Some(mut snip) => {
            snip.changed_since_run = match current {
                None => true,
                Some(bytes) => {
                    if bytes.len() > MAX_SNIPPET_SOURCE_BYTES {
                        true
                    } else {
                        let text = String::from_utf8_lossy(bytes);
                        let all: Vec<&str> = text.lines().collect();
                        let start = (snip.start_line.saturating_sub(1)) as usize;
                        let end = start + snip.lines.len();
                        if end > all.len() {
                            true
                        } else {
                            let region = all[start..end].join("\n");
                            sha256_hex(region.as_bytes()) != snip.sha256
                        }
                    }
                }
            };
            Some(snip)
        }
        None => {
            let bytes = current?;
            // No stored highlight context: use the first line.
            extract_snippet(bytes, 1).ok()
        }
    }
}
