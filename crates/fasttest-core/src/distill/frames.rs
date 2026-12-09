//! Frame classification and site selection (ARCHITECTURE §4/§5,
//! ADR-006, VAL-DISTILL-012).
//!
//! Frame order convention: parsers emit frames outermost ->
//! innermost (Python traceback order; Rust backtrace parsers reverse
//! their innermost-first print order). The site is the innermost
//! (last) `User` frame.

use crate::model::{Diagnostic, Frame, FrameOrigin, Origin, Site};

const DEPENDENCY_MARKERS: &[&str] = &[
    "node_modules",
    "site-packages",
    ".cargo/registry",
    "go/pkg/mod",
    "/rustc/",
    "<frozen",
    "/usr/lib",
];

fn normalize_slashes(p: &str) -> String {
    p.replace('\\', "/")
}

/// Classify one frame path. `root` is the repo root (absolute or
/// relative spelling); `vendored` holds configured vendored prefixes
/// (a trailing `/**` is stripped) that are never `User`.
pub fn classify_frame_path(file: &str, root: &str, vendored: &[&str]) -> FrameOrigin {
    let f = normalize_slashes(file);
    if f.starts_with("node:") {
        return FrameOrigin::Runtime;
    }
    for m in DEPENDENCY_MARKERS {
        if f.contains(m) {
            return FrameOrigin::Dependency;
        }
    }
    let root_norm = normalize_slashes(root).trim_end_matches('/').to_owned();
    let under_root = if root_norm.is_empty() {
        !f.starts_with('/') && !f.starts_with("../") && f != ".."
    } else if let Some(rest) = f.strip_prefix(&root_norm) {
        rest.is_empty() || rest.starts_with('/')
    } else {
        // Relative frame paths are resolved against the root.
        !f.starts_with('/') && !f.starts_with("../") && f != ".." && !f.contains("/../")
    };
    if !under_root {
        return FrameOrigin::Unknown;
    }
    for v in vendored {
        let v_norm = normalize_slashes(v);
        let prefix = v_norm.strip_suffix("/**").unwrap_or(&v_norm);
        let prefix = prefix.trim_end_matches('/');
        if !prefix.is_empty() && (f == prefix || f.starts_with(&format!("{prefix}/"))) {
            return FrameOrigin::Unknown;
        }
        // Vendored entries may be root-relative while frames absolute.
        let rel = f
            .strip_prefix(&format!("{root_norm}/"))
            .unwrap_or(&f)
            .to_owned();
        if !prefix.is_empty() && (rel == prefix || rel.starts_with(&format!("{prefix}/"))) {
            return FrameOrigin::Unknown;
        }
    }
    FrameOrigin::User
}

/// Classify every frame in place.
pub fn classify_frames(frames: &mut [Frame], root: &str, vendored: &[&str]) {
    for frame in frames.iter_mut() {
        frame.origin = classify_frame_path(&frame.file, root, vendored);
    }
}

fn origin_str(o: Origin) -> &'static str {
    match o {
        Origin::Build => "build",
        Origin::Lint => "lint",
        Origin::Test => "test",
        Origin::Collection => "collection",
        Origin::Crash => "crash",
        Origin::Harness => "harness",
    }
}

/// Resolve the fingerprint site for a diagnostic (ADR-006):
/// 1. innermost `User` frame;
/// 2. the parser-provided `diag.site`;
/// 3. the test's own location (`file`, suite+name as symbol);
/// 4. fallback: `(scope, origin)` — never empty, so two frameless
///    crashes in different packages/scopes never share a group.
pub fn resolve_site(diag: &Diagnostic, fallback_scope: &str) -> Site {
    if let Some(frame) = diag
        .frames
        .iter()
        .rev()
        .find(|f| f.origin == FrameOrigin::User)
    {
        return Site {
            file: frame.file.clone(),
            line: frame.line,
            col: frame.col,
            symbol: frame.func.clone(),
        };
    }
    if let Some(site) = &diag.site
        && !site.file.is_empty()
    {
        return site.clone();
    }
    if let Some(test) = &diag.test
        && (!test.file.is_empty() || !test.name.is_empty())
    {
        let mut symbol = String::new();
        for part in &test.suite {
            symbol.push_str(part);
            symbol.push_str("::");
        }
        symbol.push_str(&test.name);
        return Site {
            file: test.file.clone(),
            line: 0,
            col: None,
            symbol: Some(symbol),
        };
    }
    let file = if fallback_scope.is_empty() {
        origin_str(diag.origin).to_owned()
    } else {
        fallback_scope.to_owned()
    };
    Site {
        file,
        line: 0,
        col: None,
        symbol: Some(origin_str(diag.origin).to_owned()),
    }
}
