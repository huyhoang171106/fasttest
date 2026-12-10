//! Pure domain core for fasttest (ARCHITECTURE §2). No I/O.
//!
//! Owns the domain model (`model`), per-field evidence, and
//! `RunStatus::derive` — the sole constructor of a terminal run
//! status, implementing V1 (ADR-007) and the ADR-008 exit table.

pub mod adapters;
pub mod derive;
pub mod distill;
pub mod model;

pub use distill::{
    AmbGroup, BudgetError, BudgetGroupInput, BudgetedSummary, DEFAULT_SUMMARY_MAX_BYTES,
    FingerprintInputs, FingerprintOutcome, MIN_SUMMARY_MAX_BYTES, MaskKind, Snippet, SnippetError,
    SummaryGroupView, Truncated, apply_budget, apply_rank_hint, classify_frame_path,
    classify_frames, cluster_id, confine_path, discriminant, extract_snippet,
    extract_snippet_zero_based, fingerprint, group_diagnostics, is_boilerplate_line, mask_message,
    rank_groups, redact_range, redact_text, render_snippet, resolve_site, sanitize,
    secrets_from_env, truncate_bytes, validate_summary_max,
};

pub use adapters::{
    ArtifactInput, ExitInfo, ExitPolicy, ParseCtx, ParseResult, ParsedFacts, Parser,
    TestOutcomeRecord, TestTotals, candidate_with_flaky, facts_of, merge_doctest_results, parsers,
};
pub use derive::{DeriveInput, RunPhase, RunStatus};
pub use model::{
    ClusterKey, Contradiction, DiagKind, Diagnostic, Ecosystem, Evidence, ExitAgreement,
    FieldEvidence, Fp, Frame, FrameOrigin, Framework, Group, InvocationKind, Origin, Outcome,
    RawSpan, RawStream, Reason, RunId, Scope, ScopeKind, Site, TestId, Verdict,
};

/// Public-contract schema version (CONTRACTS.md).
pub const SCHEMA_VERSION: u32 = 1;

#[cfg(test)]
mod tests {
    use super::SCHEMA_VERSION;

    #[test]
    fn schema_version_is_contract_v1() {
        assert_eq!(SCHEMA_VERSION, 1);
    }
}
