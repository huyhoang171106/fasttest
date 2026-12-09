//! fp1 fingerprint properties (ADR-006, VAL-CORE-008/009/010,
//! VAL-DISTILL-004/005): `fp_strict` invariant under VOLATILE rewrites,
//! sensitive to LITERAL rewrites; `cluster` invariant under LITERALS.

use fasttest_core::distill::fingerprint::fingerprint;
use fasttest_core::distill::frames::resolve_site;
use fasttest_core::model::{
    DiagKind, Diagnostic, Evidence, FieldEvidence, Frame, FrameOrigin, Origin, Site,
};
use proptest::prelude::*;

fn ev() -> FieldEvidence {
    FieldEvidence {
        outcome: Evidence::Parsed,
        message: Evidence::Parsed,
        frames: Evidence::Parsed,
        location: Evidence::Parsed,
    }
}

fn diag(message: &str) -> Diagnostic {
    Diagnostic {
        origin: Origin::Test,
        kind: DiagKind::TestFailure,
        test: None,
        error_type: None,
        message: message.to_owned(),
        site: Some(Site {
            file: "src/auth.rs".to_owned(),
            line: 42,
            col: None,
            symbol: Some("login".to_owned()),
        }),
        frames: Vec::new(),
        raw_span: None,
        evidence: ev(),
    }
}

fn strict(message: &str) -> String {
    let d = diag(message);
    let site = resolve_site(&d, "crate-a");
    fingerprint(&d, &site, Some("/repo"))
        .fp_strict
        .as_str()
        .to_owned()
}

fn cluster(message: &str) -> (String, String) {
    let d = diag(message);
    let site = resolve_site(&d, "crate-a");
    let out = fingerprint(&d, &site, Some("/repo"));
    (
        format!("{:?}", out.cluster),
        out.cluster.discriminant.clone(),
    )
}

/// One generated VOLATILE token of class `class`, parameterized by `n`.
fn volatile_token(class: u32, n: u64) -> String {
    match class {
        0 => format!("{n:08x}-1234-4abc-8def-{n:012x}"), // UUID
        1 => format!("2026-01-{:02}T10:20:30.123Z", (n % 28) + 1), // ISO-8601
        2 => format!("{}ms", n % 9000 + 100),            // duration
        3 => format!("thread 'main' ({})", n % 900 + 10), // thread id
        4 => format!("goroutine {}", n % 900 + 10),
        5 => format!("pid={}", n % 90000 + 1000),
        6 => format!("127.0.0.1:{}", 30000 + (n % 20000)), // host:ephemeral port
        7 => format!("/tmp/run{n}/out.txt"),               // temp dir
        8 => format!("\x1b[{}mRED\x1b[0m", 30 + (n % 10)), // ANSI
        _ => format!("at 0x7f{:010x} in handler", n),      // address context
    }
}

/// One generated LITERAL token of class `class`, parameterized by `n`.
fn literal_token(class: u32, n: u64) -> String {
    match class {
        0 => format!("{}", n % 90000 + 100),          // bare number
        1 => format!("\"value-{}\"", n % 90000),      // quoted string
        _ => format!("0x{:x}", 0x1000 + (n % 0xfff)), // short hex
    }
}

fn message_with(volatile: &str, literal: &str) -> String {
    format!("request failed status={literal} from {volatile} retry=/tmp/x")
        .replace("/tmp/x", "/repo/src/auth.rs")
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn fp_strict_invariant_under_volatile(
        class in 0u32..10,
        n in 0u64..1_000_000,
    ) {
        let a = volatile_token(class, n);
        let b = volatile_token(class, n + 7919);
        prop_assert!(a != b);
        let lit = literal_token(0, 401);
        prop_assert_eq!(strict(&message_with(&a, &lit)), strict(&message_with(&b, &lit)));
    }

    #[test]
    fn fp_strict_sensitive_under_literal(
        class in 0u32..3,
        n in 0u64..1_000_000,
    ) {
        let a = literal_token(class, n);
        let b = literal_token(class, n + 7919);
        prop_assert!(a != b);
        let vol = volatile_token(5, 4242);
        prop_assert_ne!(strict(&message_with(&vol, &a)), strict(&message_with(&vol, &b)));
    }

    #[test]
    fn cluster_invariant_under_literal(
        class in 0u32..3,
        n in 0u64..1_000_000,
    ) {
        let a = literal_token(class, n);
        let b = literal_token(class, n + 104729);
        prop_assert!(a != b);
        let vol = volatile_token(1, 99);
        prop_assert_eq!(cluster(&message_with(&vol, &a)), cluster(&message_with(&vol, &b)));
    }
}

#[test]
fn literals_401_vs_500_distinct_strict_same_cluster() {
    let a = diag("expected status 401 but got 500");
    let b = diag("expected status 401 but got 200");
    let site_a = resolve_site(&a, "crate-a");
    let site_b = resolve_site(&b, "crate-a");
    let fa = fingerprint(&a, &site_a, None);
    let fb = fingerprint(&b, &site_b, None);
    assert_ne!(fa.fp_strict, fb.fp_strict);
    assert_eq!(fa.cluster, fb.cluster);
}

#[test]
fn repo_absolute_prefix_is_volatile() {
    let a = strict("failed in /repo/src/auth.rs badly");
    let b = strict("failed in src/auth.rs badly");
    assert_eq!(a, b);
}

#[test]
fn epoch_timestamp_is_volatile() {
    let a = strict("failed at 1767225600 while retrying");
    let b = strict("failed at 1767229999 while retrying");
    assert_eq!(a, b);
}

#[test]
fn compiler_diag_uses_code_and_col() {
    let mut d = diag("mismatched types");
    d.origin = Origin::Build;
    d.kind = DiagKind::CompileError;
    d.error_type = Some("E0308".to_owned());
    d.site = Some(Site {
        file: "src/lib.rs".to_owned(),
        line: 7,
        col: Some(5),
        symbol: None,
    });
    let site = resolve_site(&d, "crate-a");
    let out = fingerprint(&d, &site, None);
    let inputs = &out.inputs;
    assert_eq!(inputs.origin, Origin::Build);
    assert_eq!(inputs.error_type.as_deref(), Some("E0308"));
    assert_eq!(inputs.site_col, Some(5));
    // A different diagnostic code must produce a different fp.
    let mut d2 = d.clone();
    d2.error_type = Some("E0599".to_owned());
    let out2 = fingerprint(&d2, &resolve_site(&d2, "crate-a"), None);
    assert_ne!(out.fp_strict, out2.fp_strict);
}

#[test]
fn fp_stable_survives_line_move_strict_does_not() {
    let d = diag("expected status 401 but got 500");
    let site1 = Site {
        file: "src/auth.rs".to_owned(),
        line: 42,
        col: None,
        symbol: Some("login".to_owned()),
    };
    let site2 = Site {
        line: 43,
        ..site1.clone()
    };
    let f1 = fingerprint(&d, &site1, None);
    let f2 = fingerprint(&d, &site2, None);
    assert_eq!(f1.fp_stable, f2.fp_stable);
    assert_ne!(f1.fp_strict, f2.fp_strict);
}

#[test]
fn boilerplate_first_line_uses_next_line_for_discriminant() {
    let a = diag("assertion `left == right` failed\nleft: 401\nright: 500");
    let b = diag("assertion `left == right` failed\nleft: 200\nright: 500");
    let site = resolve_site(&a, "crate-a");
    let fa = fingerprint(&a, &site, None);
    let fb = fingerprint(&b, &resolve_site(&b, "crate-a"), None);
    // Literal masking makes the discriminant (and cluster) identical,
    // and the appended non-boilerplate line is present.
    assert_eq!(fa.cluster, fb.cluster);
    assert!(fa.inputs.discriminant.contains("left:"));
    assert!(fa.inputs.discriminant.len() <= 200);
    let _frame = Frame {
        file: "src/auth.rs".to_owned(),
        line: 1,
        col: None,
        func: None,
        origin: FrameOrigin::User,
    };
}
