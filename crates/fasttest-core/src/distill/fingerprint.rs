//! `fp1` fingerprints (ADR-006): `fp_strict` groups, `fp_stable`
//! keys history, `cluster` is a presentation hint that never merges.
//!
//! ```text
//! fp_strict = sha256("fp1\0" origin \0 kind \0 error_type \0
//!                    site.file:site.line [\0 site.col for build]
//!                    \0 mask(message[..8 KiB], VOLATILE))
//! fp_stable = sha256("fp1\0" origin \0 kind \0 error_type \0 site.file
//!                    \0 site.symbol_or_test_id \0 discriminant)
//! cluster   = (origin, kind, site.file, site.line, discriminant)
//! ```
//! Compiler diagnostics (`origin=build`, code in `error_type`) use
//! `file:line:col` (VAL-CORE-010). Fingerprint inputs are stored so a
//! collision can be shown; there is no rehash rule (ADR-006).

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::distill::mask::{MaskKind, discriminant, mask_message, truncate_bytes};
use crate::model::{ClusterKey, DiagKind, Diagnostic, Fp, Origin, Site};

/// Maximum message bytes fed to the fingerprint (ADR-006: ≤8 KiB).
pub const MAX_FP_MESSAGE_BYTES: usize = 8192;

/// Stored fingerprint inputs (shown on `detail`, redacted there).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FingerprintInputs {
    pub origin: Origin,
    pub kind: DiagKind,
    pub error_type: Option<String>,
    pub site_file: String,
    pub site_line: u32,
    pub site_col: Option<u32>,
    pub site_symbol: Option<String>,
    /// `mask(message[..8 KiB], VOLATILE)` — the exact fp input text.
    pub masked_message: String,
    pub discriminant: String,
    /// Bytes of the original message beyond the 8 KiB fp cap.
    pub message_overflow_bytes: usize,
}

/// Result of fingerprinting one diagnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FingerprintOutcome {
    pub fp_strict: Fp,
    pub fp_stable: Fp,
    pub cluster: ClusterKey,
    pub inputs: FingerprintInputs,
}

fn sha256_hex(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for (i, part) in parts.iter().enumerate() {
        if i > 0 {
            h.update(b"\0");
        }
        h.update(part.as_bytes());
    }
    let digest = h.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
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

fn kind_str(k: DiagKind) -> &'static str {
    match k {
        DiagKind::CompileError => "compile_error",
        DiagKind::TypeError => "type_error",
        DiagKind::CollectionError => "collection_error",
        DiagKind::TestFailure => "test_failure",
        DiagKind::TestError => "test_error",
        DiagKind::SuiteError => "suite_error",
        DiagKind::LintError => "lint_error",
        DiagKind::Crash => "crash",
        DiagKind::Timeout => "timeout",
        DiagKind::ParseError => "parse_error",
    }
}

/// `site.symbol_or_test_id` input for `fp_stable`.
fn stable_symbol(diag: &Diagnostic, site: &Site) -> String {
    if let Some(sym) = &site.symbol
        && !sym.is_empty()
    {
        return sym.clone();
    }
    if let Some(t) = &diag.test {
        let mut s = String::new();
        for part in &t.suite {
            s.push_str(part);
            s.push_str("::");
        }
        s.push_str(&t.name);
        if !t.params.is_empty() {
            s.push_str(&format!("[{}]", t.params));
        }
        return s;
    }
    String::new()
}

/// Fingerprint one diagnostic at `site` (see `frames::resolve_site`).
pub fn fingerprint(
    diag: &Diagnostic,
    site: &Site,
    root_prefix: Option<&str>,
) -> FingerprintOutcome {
    let capped = truncate_bytes(&diag.message, MAX_FP_MESSAGE_BYTES);
    let overflow = diag.message.len().saturating_sub(capped.len());
    let masked = mask_message(capped, MaskKind::Volatile, root_prefix);
    let discr = discriminant(capped, root_prefix);
    let error_type = diag.error_type.clone().unwrap_or_default();
    let site_part = if diag.origin == Origin::Build {
        match site.col {
            Some(col) => format!("{}:{}:{}", site.file, site.line, col),
            None => format!("{}:{}", site.file, site.line),
        }
    } else {
        format!("{}:{}", site.file, site.line)
    };
    let fp_strict = Fp::new(sha256_hex(&[
        "fp1",
        origin_str(diag.origin),
        kind_str(diag.kind),
        &error_type,
        &site_part,
        &masked,
    ]));
    let symbol = stable_symbol(diag, site);
    let fp_stable = Fp::new(sha256_hex(&[
        "fp1",
        origin_str(diag.origin),
        kind_str(diag.kind),
        &error_type,
        &site.file,
        &symbol,
        &discr,
    ]));
    let cluster = ClusterKey {
        origin: diag.origin,
        kind: diag.kind,
        file: site.file.clone(),
        line: site.line,
        discriminant: discr.clone(),
    };
    FingerprintOutcome {
        fp_strict,
        fp_stable,
        cluster,
        inputs: FingerprintInputs {
            origin: diag.origin,
            kind: diag.kind,
            error_type: diag.error_type.clone(),
            site_file: site.file.clone(),
            site_line: site.line,
            site_col: site.col,
            site_symbol: site.symbol.clone(),
            masked_message: masked,
            discriminant: discr,
            message_overflow_bytes: overflow,
        },
    }
}

/// Short presentation id for a cluster (CONTRACTS example: 6 hex).
/// Presentation only: siblings share it, groups stay distinct.
pub fn cluster_id(cluster: &ClusterKey) -> String {
    let text = format!(
        "{}\0{}\0{}:{}\0{}",
        origin_str(cluster.origin),
        kind_str(cluster.kind),
        cluster.file,
        cluster.line,
        cluster.discriminant
    );
    sha256_hex(&[&text])[..6].to_owned()
}
