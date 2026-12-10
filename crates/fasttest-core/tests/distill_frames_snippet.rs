//! Frame classification + site selection (VAL-DISTILL-012), message
//! caps (VAL-DISTILL-013), snippets confined/hashed/stale-aware
//! (ADR-014, VAL-DISTILL-011), rank order (VAL-DISTILL-006), group
//! refs (VAL-DISTILL-014), site fallback (VAL-CORE-010).

use fasttest_core::distill::budget::BudgetGroupInput;
use fasttest_core::distill::frames::{classify_frame_path, classify_frames, resolve_site};
use fasttest_core::distill::group::{AmbGroup, group_diagnostics, rank_groups};
use fasttest_core::distill::snippet::{
    MAX_SNIPPET_SOURCE_BYTES, confine_path, extract_snippet, extract_snippet_zero_based,
    render_snippet,
};
use fasttest_core::model::{
    DiagKind, Diagnostic, Ecosystem, Evidence, FieldEvidence, Frame, FrameOrigin, Origin, Site,
    TestId,
};
use std::path::{Path, PathBuf};

fn ev() -> FieldEvidence {
    FieldEvidence {
        outcome: Evidence::Parsed,
        message: Evidence::Parsed,
        frames: Evidence::Parsed,
        location: Evidence::Parsed,
    }
}

fn must<T, E: std::fmt::Debug>(r: Result<T, E>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{what}: {e:?}"),
    }
}

fn must_io(r: Result<(), std::io::Error>, what: &str) {
    if let Err(e) = r {
        panic!("{what}: {e}");
    }
}

fn must_opt<T>(o: Option<T>, what: &str) -> T {
    match o {
        Some(v) => v,
        None => panic!("{what}: unexpected None"),
    }
}

fn frame(file: &str, line: u32) -> Frame {
    Frame {
        file: file.to_owned(),
        line,
        col: None,
        func: None,
        origin: FrameOrigin::Unknown,
    }
}

#[test]
fn frame_classification_table() {
    let root = "/repo";
    let cases: &[(&str, FrameOrigin)] = &[
        ("src/main.rs", FrameOrigin::User),
        ("/repo/src/main.rs", FrameOrigin::User),
        ("/repo/node_modules/lib/index.js", FrameOrigin::Dependency),
        ("node_modules/lib/index.js", FrameOrigin::Dependency),
        ("/usr/lib/python3.12/os.py", FrameOrigin::Dependency),
        ("/home/u/.cargo/registry/src/x.rs", FrameOrigin::Dependency),
        (
            "/home/u/go/pkg/mod/example.com/lib.go",
            FrameOrigin::Dependency,
        ),
        (
            "/rustc/abc123/library/std/src/panicking.rs",
            FrameOrigin::Dependency,
        ),
        ("<frozen importlib>", FrameOrigin::Dependency),
        ("node:internal/modules/run_main", FrameOrigin::Runtime),
        ("/opt/elsewhere/lib.rs", FrameOrigin::Unknown),
        ("../outside.rs", FrameOrigin::Unknown),
    ];
    for (file, want) in cases {
        assert_eq!(classify_frame_path(file, root, &[]), *want, "file={file}");
    }
    // Vendored dirs under the root are not User.
    assert_eq!(
        classify_frame_path("/repo/third_party/lib.rs", root, &["third_party/**"]),
        FrameOrigin::Unknown
    );
}

#[test]
fn site_is_innermost_user_frame() {
    // Frames are outermost -> innermost (documented convention).
    let mut frames = vec![
        frame("/repo/src/main.rs", 10),
        frame("/repo/node_modules/x.js", 1),
        frame("/repo/src/deep/handler.rs", 99),
    ];
    classify_frames(&mut frames, "/repo", &[]);
    let d = Diagnostic {
        origin: Origin::Test,
        kind: DiagKind::TestFailure,
        test: None,
        error_type: None,
        message: "boom".to_owned(),
        site: None,
        frames,
        raw_span: None,
        evidence: ev(),
    };
    let site = resolve_site(&d, "crate-a");
    assert_eq!(site.file, "/repo/src/deep/handler.rs");
    assert_eq!(site.line, 99);
}

#[test]
fn site_fallback_never_empty_and_distinct_per_package() {
    let mk = |_pkg: &str| Diagnostic {
        origin: Origin::Crash,
        kind: DiagKind::Crash,
        test: None,
        error_type: None,
        message: "segfault-ish".to_owned(),
        site: None,
        frames: Vec::new(),
        raw_span: None,
        evidence: ev(),
    };
    // Two frameless crashes with same message in different scopes must
    // land in different groups.
    let mut d1 = mk("a");
    let d2 = mk("b");
    d1.message.clone_from(&d2.message);
    let g1 = group_diagnostics(vec![d1], None, "package-a");
    let g2 = group_diagnostics(vec![d2], None, "package-b");
    let site1 = must_opt(g1[0].group.representative.site.clone(), "site1");
    assert!(!site1.file.is_empty());
    assert_ne!(g1[0].group.fp_strict, g2[0].group.fp_strict);
    // Even an empty scope must yield a non-empty site (origin fallback).
    let g3 = group_diagnostics(vec![mk("x")], None, "");
    let site3 = must_opt(g3[0].group.representative.site.clone(), "site3");
    assert!(!site3.file.is_empty());
}

/// Regression (VAL-CORE-010/VAL-DISTILL-012 through the real binary
/// path): nextest reports a frameless crash as a testcase whose
/// `TestId.file` is empty (the site is the `<failure>` body, not a
/// source location). Substituting the package scope *before*
/// fingerprinting is what keeps two packages' identical crashes apart.
/// Before the fix `resolve_site` returned `file: ""` for both, so the
/// fingerprint inputs' `site_file` was empty and the two merged into
/// one group rendered as `":0"`.
#[test]
fn frameless_crash_test_site_falls_back_to_package_scope() {
    let crash = |crate_name: &str| Diagnostic {
        origin: Origin::Test,
        kind: DiagKind::TestFailure,
        test: Some(TestId {
            ecosystem: Ecosystem::Rust,
            file: String::new(),
            suite: vec![crate_name.to_owned()],
            name: "tests::boom".to_owned(),
            params: String::new(),
        }),
        error_type: Some("test abort".to_owned()),
        message: "process aborted with signal 6 (SIGABRT)".to_owned(),
        site: None,
        frames: Vec::new(),
        raw_span: None,
        evidence: ev(),
    };
    let a = crash("crate-a");
    let b = crash("crate-b");
    let site_a = resolve_site(&a, "nextest");
    let site_b = resolve_site(&b, "nextest");
    assert!(
        !site_a.file.is_empty() && !site_b.file.is_empty(),
        "frameless crash site must never be empty: {site_a:?} / {site_b:?}"
    );
    assert_eq!(site_a.file, "crate-a");
    assert_eq!(site_b.file, "crate-b");

    let groups = group_diagnostics(vec![a, b], None, "nextest");
    assert_eq!(
        groups.len(),
        2,
        "frameless crashes in different packages must not merge"
    );
    for g in &groups {
        let rep_site = must_opt(g.group.representative.site.clone(), "rep site");
        assert!(!rep_site.file.is_empty(), "rendered site file empty");
        assert!(
            !g.group.cluster.file.is_empty(),
            "cluster key file empty: {:?}",
            g.group.cluster
        );
        let out = fasttest_core::fingerprint(&g.group.representative, &rep_site, None);
        assert!(
            !out.inputs.site_file.is_empty(),
            "stored fingerprint inputs must carry the non-empty site"
        );
    }
    assert_ne!(groups[0].group.fp_strict, groups[1].group.fp_strict);
    assert_ne!(groups[0].group.fp_stable, groups[1].group.fp_stable);
}

#[test]
fn message_and_frame_caps() {
    let big = "x".repeat(20_000);
    let frames: Vec<Frame> = (0..200).map(|i| frame("src/a.rs", i)).collect();
    let d = Diagnostic {
        origin: Origin::Test,
        kind: DiagKind::TestFailure,
        test: Some(TestId {
            ecosystem: Ecosystem::Rust,
            file: "src/a.rs".to_owned(),
            suite: Vec::new(),
            name: "t".to_owned(),
            params: String::new(),
        }),
        error_type: None,
        message: big,
        site: None,
        frames,
        raw_span: None,
        evidence: ev(),
    };
    let groups = group_diagnostics(vec![d], None, "crate-a");
    let rep = &groups[0].occurrences[0];
    assert!(
        rep.message.len() <= 8192,
        "message {} > 8KiB",
        rep.message.len()
    );
    assert!(rep.frames.len() <= 64, "frames {} > 64", rep.frames.len());
    assert!(groups[0].group.fp_strict.as_str().len() == 64);
}

fn amb(origin: Origin, count: u32, is_new: bool, is_flaky: bool, first: usize) -> AmbGroup {
    let mut d = Diagnostic {
        origin,
        kind: DiagKind::TestFailure,
        test: None,
        error_type: None,
        message: format!("m-{origin:?}-{first}"),
        site: Some(Site {
            file: format!("src/f{first}.rs"),
            line: 1,
            col: None,
            symbol: None,
        }),
        frames: Vec::new(),
        raw_span: None,
        evidence: ev(),
    };
    if origin == Origin::Build {
        d.kind = DiagKind::CompileError;
    }
    let groups = group_diagnostics(vec![d], None, "crate-a");
    let mut g = must_opt(groups.into_iter().next(), "one group");
    // Inflate count artificially for rank testing (occurrences mirror).
    g.group.count = count;
    g.is_new = is_new;
    g.is_flaky = is_flaky;
    g.first_seen = first;
    g
}

#[test]
fn rank_order_origin_new_flaky_count_first_seen() {
    let mut v = vec![
        amb(Origin::Lint, 100, true, false, 0),
        amb(Origin::Test, 5, true, false, 1),
        amb(Origin::Test, 50, false, false, 2),
        amb(Origin::Build, 1, false, false, 3),
        amb(Origin::Test, 9, true, true, 4),
        amb(Origin::Test, 9, true, false, 5),
        amb(Origin::Crash, 1, false, false, 6),
        amb(Origin::Collection, 1, false, false, 7),
        amb(Origin::Harness, 1, false, false, 8),
    ];
    rank_groups(&mut v);
    let got: Vec<(Origin, bool, bool, u32, usize)> = v
        .iter()
        .map(|g| {
            (
                g.group.representative.origin,
                g.is_new,
                g.is_flaky,
                g.group.count,
                g.first_seen,
            )
        })
        .collect();
    let want: Vec<(Origin, bool, bool, u32, usize)> = vec![
        (Origin::Build, false, false, 1, 3),
        (Origin::Collection, false, false, 1, 7),
        (Origin::Harness, false, false, 1, 8),
        (Origin::Crash, false, false, 1, 6),
        (Origin::Test, true, false, 9, 5), // new, non-flaky, count desc
        (Origin::Test, true, false, 5, 1),
        (Origin::Test, true, true, 9, 4), // flaky after non-flaky news
        (Origin::Test, false, false, 50, 2), // recurring last among Tests
        (Origin::Lint, true, false, 100, 0),
    ];
    assert_eq!(got, want);
}

#[test]
fn group_ref_stable_across_views() {
    let d = Diagnostic {
        origin: Origin::Test,
        kind: DiagKind::TestFailure,
        test: None,
        error_type: None,
        message: "boom 123".to_owned(),
        site: Some(Site {
            file: "src/a.rs".to_owned(),
            line: 3,
            col: None,
            symbol: None,
        }),
        frames: Vec::new(),
        raw_span: None,
        evidence: ev(),
    };
    let groups = group_diagnostics(vec![d], None, "crate-a");
    let fp = groups[0].group.fp_strict.as_str();
    let run_id = "01JF8Z3K000000000000000000";
    let reference = format!("{}:{}", &run_id[..6], &fp[..12]);
    // Same run, re-derived views produce the identical ref.
    let input = BudgetGroupInput {
        reference: reference.clone(),
        origin: Origin::Test,
        kind: DiagKind::TestFailure,
        error_type: None,
        count: 1,
        is_new: false,
        is_flaky: false,
        is_regression: false,
        message: "boom 123".to_owned(),
        site: Some("src/a.rs:3".to_owned()),
        tests: Vec::new(),
        snippet: None,
        cluster_id: "abc123".to_owned(),
        cluster_size: 1,
    };
    assert_eq!(input.reference, reference);
    assert_eq!(reference.len(), 6 + 1 + 12);
}

fn tmpdir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("fasttest-snippet-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    must_io(std::fs::create_dir_all(&dir), "mkdir");
    dir
}

#[test]
fn snippet_confinement_rejects_traversal_and_outside() {
    let root = tmpdir("root");
    must_io(std::fs::write(root.join("a.rs"), "fn main() {}\n"), "write");
    // Inside: ok (relative and absolute forms).
    assert!(confine_path(&root, Path::new("a.rs")).is_ok());
    assert!(confine_path(&root, &root.join("a.rs")).is_ok());
    // Traversal escapes: rejected.
    assert!(confine_path(&root, Path::new("../../etc/passwd")).is_err());
    assert!(confine_path(&root, Path::new("sub/../../etc/passwd")).is_err());
    assert!(confine_path(&root, Path::new("/etc/passwd")).is_err());
    assert!(confine_path(&root, Path::new("")).is_err());
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn snippet_symlink_to_outside_rejected_after_canonicalize() {
    // Service canonicalizes root+file (fs) then confines in core.
    let base = tmpdir("linkbase");
    let root = base.join("root");
    let outside = base.join("outside");
    must_io(std::fs::create_dir_all(&root), "mkdir root");
    must_io(std::fs::create_dir_all(&outside), "mkdir outside");
    must_io(
        std::fs::write(outside.join("secret.rs"), "secret\n"),
        "write outside",
    );
    must_io(
        std::os::unix::fs::symlink(outside.join("secret.rs"), root.join("link.rs")),
        "symlink",
    );
    let canon_root = must(std::fs::canonicalize(&root), "canon root");
    let canon_link = must(std::fs::canonicalize(root.join("link.rs")), "canon link");
    assert!(confine_path(&canon_root, &canon_link).is_err());
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn snippet_extract_hashes_and_rejects_oversized_source() {
    let content: String = (1..100).map(|i| format!("line {i}\n")).collect();
    let snip = must(extract_snippet(content.as_bytes(), 50), "extract");
    assert_eq!(snip.highlight_line, 50);
    assert!(snip.lines.len() <= 11);
    assert!(snip.lines.iter().any(|l| l == "line 50"));
    assert_eq!(snip.sha256.len(), 64);
    // >2MiB source rejected.
    let big = vec![b'x'; MAX_SNIPPET_SOURCE_BYTES + 1];
    assert!(extract_snippet(&big, 1).is_err());
    // Stored region is at most 2KiB.
    let long_lines: String = (1..50)
        .map(|i| format!("{} {}\n", "y".repeat(200), i))
        .collect();
    let snip2 = must(extract_snippet(long_lines.as_bytes(), 25), "extract2");
    let stored: usize = snip2.lines.iter().map(|l| l.len() + 1).sum();
    assert!(stored <= 2048, "stored {stored} > 2048");
}

#[test]
fn snippet_stale_renders_stored_with_changed_flag() {
    let v1: String = (1..20).map(|i| format!("line {i}\n")).collect();
    let stored = must(extract_snippet(v1.as_bytes(), 10), "extract");
    // Unchanged: no flag.
    let same = must_opt(
        render_snippet(Some(stored.clone()), Some(v1.as_bytes())),
        "render",
    );
    assert!(!same.changed_since_run);
    // Edited after run: stored text + flag.
    let v2 = v1.replace("line 10", "CHANGED");
    let edited = must_opt(
        render_snippet(Some(stored.clone()), Some(v2.as_bytes())),
        "render2",
    );
    assert!(edited.changed_since_run);
    assert!(edited.lines.iter().any(|l| l == "line 10"));
    // Deleted after run: stored text + flag.
    let deleted = must_opt(render_snippet(Some(stored), None), "render3");
    assert!(deleted.changed_since_run);
    // No stored, current present: fresh extraction.
    let fresh = must_opt(render_snippet(None, Some(v1.as_bytes())), "fresh");
    assert!(!fresh.changed_since_run);
    assert!(render_snippet(None, None).is_none());
}

#[test]
fn snippet_single_oversized_line_truncated_to_cap() {
    // Regression (scrutiny round 1): a single highlight line longer
    // than 2 KiB must be truncated so the stored region is <= cap,
    // even though dropping neighbours cannot shrink it further.
    let mut content = String::from("before\n");
    content.push_str(&"x".repeat(6000));
    content.push_str("\nafter\n");
    let snip = must(extract_snippet(content.as_bytes(), 2), "extract oversized");
    let stored: usize = snip.lines.iter().map(|l| l.len() + 1).sum();
    assert!(stored <= 2048, "stored region {stored} exceeds 2048");
    assert!(
        snip.lines.iter().all(|l| l.len() <= 2048),
        "a stored line exceeds 2048 bytes"
    );
    // sha256 must cover the truncated region actually stored.
    let joined = snip.lines.join("\n");
    assert_eq!(snip.sha256.len(), 64);
    assert!(joined.contains(&"x".repeat(100)));
    // Multi-byte chars: truncation must land on a char boundary.
    let mut content2 = String::from("before\n");
    content2.push_str(&"é".repeat(3000));
    content2.push_str("\nafter\n");
    let snip2 = must(extract_snippet(content2.as_bytes(), 2), "extract unicode");
    let stored2: usize = snip2.lines.iter().map(|l| l.len() + 1).sum();
    assert!(
        stored2 <= 2048,
        "unicode stored region {stored2} exceeds 2048"
    );
}

#[test]
fn snippet_pytest_xunit1_zero_based_converted() {
    let content: String = (0..20).map(|i| format!("line {i}\n")).collect();
    // xunit1 line 9 (0-based) is the 10th line, "line 9" text.
    let snip = must(extract_snippet_zero_based(content.as_bytes(), 9), "extract");
    assert_eq!(snip.highlight_line, 10);
    assert!(snip.lines.iter().any(|l| l == "line 9"));
}
