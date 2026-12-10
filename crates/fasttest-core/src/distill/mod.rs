//! Distillation pipeline (ARCHITECTURE §5, ADR-006/014/015/022):
//! classify frames -> site -> fp1 -> group -> rank -> redact ->
//! sanitize -> budget. Pure: no I/O. Secret values and snippet bytes
//! are collected by `service` and passed in (ADR-001).

pub mod budget;
pub mod fingerprint;
pub mod frames;
pub mod group;
pub mod mask;
pub mod rank_hint;
pub mod redact;
pub mod sanitize;
pub mod snippet;

pub use budget::{
    BudgetError, BudgetGroupInput, BudgetedSummary, DEFAULT_SUMMARY_MAX_BYTES,
    MIN_SUMMARY_MAX_BYTES, SummaryGroupView, Truncated, apply_budget, validate_summary_max,
};
pub use fingerprint::{FingerprintInputs, FingerprintOutcome, cluster_id, fingerprint};
pub use frames::{classify_frame_path, classify_frames, resolve_site};
pub use group::{AmbGroup, group_diagnostics, rank_groups};
pub use mask::{MaskKind, discriminant, is_boilerplate_line, mask_message, truncate_bytes};
pub use rank_hint::{apply_rank_hint, validate_rank_hint};
pub use redact::{redact_range, redact_text, secrets_from_env};
pub use sanitize::sanitize;
pub use snippet::{
    MAX_SNIPPET_SOURCE_BYTES, MAX_STORED_SNIPPET_BYTES, Snippet, SnippetError, confine_path,
    extract_snippet, extract_snippet_zero_based, render_snippet,
};
