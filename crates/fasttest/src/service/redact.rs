//! Self-contained redaction (T3, ADR-012): redact then sanitize
//! every derived string, once at write time and again at read time.
//!
//! Env-secret values are collected from the **producing** process
//! (`[redact] env_allowlist` names excluded) and recorded per run in
//! `runs/<ulid>/secrets.json`, so a reader in a later session (which
//! never saw those variables) still redacts every surface. The
//! collector lives here so the write path and every read front end
//! share exactly one definition.

use fasttest_core::{Diagnostic, Snippet};

/// Env-secret values for redaction, excluding the configured
/// `[redact] env_allowlist` names.
pub fn env_secrets(allowlist: &[String]) -> Vec<String> {
    let env: Vec<(String, String)> = std::env::vars_os()
        .filter(|(name, _)| {
            !allowlist
                .iter()
                .any(|allow| allow == &name.to_string_lossy())
        })
        .map(|(k, v)| {
            (
                k.to_string_lossy().into_owned(),
                v.to_string_lossy().into_owned(),
            )
        })
        .collect();
    fasttest_core::secrets_from_env(&env)
}

/// Redact + sanitize one derived string.
pub fn text(text: &str, secrets: &[String], patterns: &[&str]) -> String {
    fasttest_core::sanitize(&fasttest_core::redact_text(text, secrets, patterns))
}

/// Recursively redact + sanitize every string in a JSON value
/// (`fp_inputs`, T3/ADR-022), keys included.
pub fn json_value(
    value: &serde_json::Value,
    secrets: &[String],
    patterns: &[&str],
) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) => serde_json::Value::String(text(s, secrets, patterns)),
        serde_json::Value::Array(items) => serde_json::Value::Array(
            items
                .iter()
                .map(|v| json_value(v, secrets, patterns))
                .collect(),
        ),
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .map(|(k, v)| (text(k, secrets, patterns), json_value(v, secrets, patterns)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Redact the free-text fields of one diagnostic (message,
/// `error_type`, site symbol, frame function names). Structural
/// identity (`test`, site/frame file and line, raw spans) is kept
/// verbatim: rerun, history and snippet reads depend on it, and
/// read surfaces still redact the rendered forms.
pub fn diagnostic(d: &Diagnostic, secrets: &[String], patterns: &[&str]) -> Diagnostic {
    let mut out = d.clone();
    out.message = text(&d.message, secrets, patterns);
    out.error_type = d.error_type.as_ref().map(|e| text(e, secrets, patterns));
    if let Some(site) = &mut out.site {
        site.symbol = site.symbol.as_ref().map(|s| text(s, secrets, patterns));
    }
    frames(&mut out.frames, secrets, patterns);
    out
}

/// Redact a core [`fasttest_core::Group`]'s representative diagnostic
/// and free-text cluster discriminant (fingerprints stay untouched).
pub fn group(
    group: fasttest_core::Group,
    secrets: &[String],
    patterns: &[&str],
) -> fasttest_core::Group {
    let mut out = group;
    out.representative = diagnostic(&out.representative, secrets, patterns);
    out.cluster.discriminant = text(&out.cluster.discriminant, secrets, patterns);
    out
}

/// Redact frame function names in place (file/line stay structural).
pub fn frames(frames: &mut [fasttest_core::Frame], secrets: &[String], patterns: &[&str]) {
    for frame in frames {
        frame.func = frame.func.as_ref().map(|f| text(f, secrets, patterns));
    }
}

/// Redact the stored snippet's lines in place.
pub fn snippet(snippet: &mut Snippet, secrets: &[String], patterns: &[&str]) {
    for line in &mut snippet.lines {
        *line = text(line, secrets, patterns);
    }
}

/// Merge secret sets, first occurrence order kept, exact values
/// deduplicated.
pub fn merge(base: &[String], extra: &[String]) -> Vec<String> {
    let mut out: Vec<String> = base.to_vec();
    for secret in extra {
        if !out.contains(secret) {
            out.push(secret.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use fasttest_core::{ClusterKey, DiagKind, Evidence, FieldEvidence, Fp, Group, Origin};

    #[test]
    fn group_redacts_cluster_discriminant() {
        let secret = "Xk9token_live_ABC12345".to_owned();
        let g = Group {
            fp_strict: Fp::new("a".repeat(64)),
            fp_stable: Fp::new("b".repeat(64)),
            representative: Diagnostic {
                origin: Origin::Test,
                kind: DiagKind::TestFailure,
                test: None,
                error_type: Some("AssertionError".to_owned()),
                message: format!("failed for {secret}"),
                site: None,
                frames: Vec::new(),
                raw_span: None,
                evidence: FieldEvidence {
                    outcome: Evidence::Structured,
                    message: Evidence::Structured,
                    frames: Evidence::Structured,
                    location: Evidence::Structured,
                },
            },
            count: 1,
            cluster: ClusterKey {
                origin: Origin::Test,
                kind: DiagKind::TestFailure,
                file: "test_a.py".to_owned(),
                line: 10,
                discriminant: format!("AssertionError: bad {secret}"),
            },
            cluster_size: 1,
        };
        let redacted = group(g, std::slice::from_ref(&secret), &[]);
        assert!(
            !redacted.cluster.discriminant.contains(&secret),
            "discriminant leaked secret: {}",
            redacted.cluster.discriminant
        );
        assert!(
            !redacted.representative.message.contains(&secret),
            "message leaked secret: {}",
            redacted.representative.message
        );
    }
}
