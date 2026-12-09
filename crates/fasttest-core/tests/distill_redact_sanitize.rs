//! Redaction (T3, VAL-DISTILL-008/009) and sanitization (T5/ADR-022,
//! VAL-DISTILL-010) on derived surfaces.

use fasttest_core::distill::redact::{redact_range, redact_text, secrets_from_env};
use fasttest_core::distill::sanitize::sanitize;

#[test]
fn env_secrets_collected_by_name_pattern_and_length() {
    let env: Vec<(String, String)> = vec![
        ("API_TOKEN".to_owned(), "supersecretvalue1".to_owned()),
        ("db_password".to_owned(), "hunter2hunter2".to_owned()),
        ("MY_KEY".to_owned(), "short".to_owned()), // <8 chars: skipped
        ("HOME".to_owned(), "/home/user".to_owned()),
        ("SESSION_ID".to_owned(), "sessionvalue99".to_owned()),
    ];
    let secrets = secrets_from_env(&env);
    assert!(secrets.contains(&"supersecretvalue1".to_owned()));
    assert!(secrets.contains(&"hunter2hunter2".to_owned()));
    assert!(secrets.contains(&"sessionvalue99".to_owned()));
    assert!(!secrets.contains(&"short".to_owned()));
    assert!(!secrets.contains(&"/home/user".to_owned()));
}

#[test]
fn env_secret_values_redacted_in_text() {
    let secrets = vec!["supersecretvalue1".to_owned()];
    let out = redact_text("token is supersecretvalue1 ok", &secrets, &[]);
    assert!(!out.contains("supersecretvalue1"), "leaked: {out}");
    assert!(out.contains("[redacted]"));
}

#[test]
fn secret_shapes_redacted() {
    let cases = [
        "ghp_1234567890abcdefghijklmnopqrst",
        "github_pat_11ABCDEFG0aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789abcd",
        "sk-proj-abcdefghijklmnop",
        "AKIAIOSFODNN7EXAMPLE",
        "xoxb-123456789012-abcdefghijkl",
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.signaturepart123",
        "Bearer abcdef1234567890token",
        "-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBg==\n-----END PRIVATE KEY-----",
    ];
    for c in cases {
        let out = redact_text(&format!("prefix {c} suffix"), &[], &[]);
        assert!(!out.contains(c), "shape leaked: {c} -> {out}");
        assert!(
            out.contains("[redacted]"),
            "no redaction marker for {c}: {out}"
        );
    }
}

#[test]
fn config_extra_patterns_applied() {
    let out = redact_text("customer ACME-12345 paid", &[], &[r"ACME-\d+"]);
    assert!(!out.contains("ACME-12345"), "leaked: {out}");
}

#[test]
fn invalid_extra_pattern_ignored_not_panic() {
    let out = redact_text("hello world", &[], &[r"(unclosed"]);
    assert_eq!(out, "hello world");
}

#[test]
fn split_secret_caught_by_widened_window() {
    // Secret straddles the boundary between two adjacent raw reads.
    let raw = format!(
        "{}\nMY_SECRET_TOKEN=splitsecretvalue99\n{}\n",
        "a".repeat(600),
        "b".repeat(600)
    );
    let start = match raw.find("splitsecretvalue99") {
        Some(v) => v,
        None => panic!("seeded secret missing"),
    };
    let mid = start + 5; // cut inside the secret
    let secrets = vec!["splitsecretvalue99".to_owned()];
    let first = redact_range(raw.as_bytes(), 0, mid, &secrets, &[]);
    let second = redact_range(raw.as_bytes(), mid, raw.len() - mid, &secrets, &[]);
    let first_s = String::from_utf8_lossy(&first);
    let second_s = String::from_utf8_lossy(&second);
    assert!(
        !first_s.contains("splitsecretvalue99") && !first_s.contains("splitsecret"),
        "first slice leaked: {first_s}"
    );
    assert!(
        !second_s.contains("splitsecretvalue99") && !second_s.contains("value99"),
        "second slice leaked: {second_s}"
    );
    // Non-secret content survives both slices.
    assert!(first_s.contains(&"a".repeat(100)));
    assert!(second_s.contains(&"b".repeat(100)));
}

#[test]
fn sanitize_strips_injection_controls() {
    let dirty = "ok\x1b[31mred\x1b[0m \
        osc\u{1b}]8;;http://evil\u{07}link\u{1b}]8;;\u{07} crlf\r\n \
        nul\u{0} bidi\u{202e} zwsp\u{200b}zwj\u{200d}del\u{7f} end";
    let out = sanitize(dirty);
    assert!(!out.contains('\x1b'), "ESC survived: {out:?}");
    assert!(!out.contains('\r'), "CR survived");
    assert!(!out.contains('\0'), "NUL survived");
    assert!(!out.contains('\u{202e}'), "BiDi survived");
    assert!(!out.contains('\u{200b}'), "ZWSP survived");
    assert!(!out.contains('\u{200d}'), "ZWJ survived");
    assert!(!out.contains('\u{7f}'), "DEL survived");
    assert!(!out.contains('\u{07}'), "BEL survived");
    assert!(out.contains("okred"));
    assert!(out.contains("crlf"));
    // Tab and newline are kept.
    assert!(sanitize("a\tb\nc").contains('\t'));
}
