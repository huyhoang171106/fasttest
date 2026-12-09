//! Exact-byte budgeted summary (ADR-015, CONTRACTS §2).
//!
//! The envelope skeleton (status, counts, raw block, `truncated`,
//! `next[]`) is reserved first; then groups are filled in rank
//! order: Pass 1 adds groups at L0 (`ref`, `kind`, `count`) only
//! while the measured serialized size stays within budget, Pass 2
//! upgrades in place to L1 (+message ≤100 B, site) then L2 (message
//! ≤240 B, 3-line snippet, ≤3 tests + `+N`). Every candidate is
//! sized with an exact `serde_json` serialization of the whole
//! envelope supplied by the caller's `build` closure — never an
//! estimate. Groups beyond L0 are counted in `truncated`, never
//! silently lost.
//!
//! Invariant: `Σ(shown counts) + truncated counts == totals`,
//! `groups_shown + truncated.groups == groups_total`, and
//! `named tests shown + truncated.tests == total test names`.

use serde::Serialize;
use thiserror::Error;

use crate::distill::mask::truncate_bytes;
use crate::distill::snippet::Snippet;
use crate::model::{DiagKind, Origin};

/// Default `summary_max_bytes` (CONTRACTS §2).
pub const DEFAULT_SUMMARY_MAX_BYTES: usize = 4096;
/// Floor enforced by ADR-015 (`summary_max_bytes ≥ 1024`).
pub const MIN_SUMMARY_MAX_BYTES: usize = 1024;

/// Budget failures.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum BudgetError {
    #[error("summary_max_bytes {0} below minimum {MIN_SUMMARY_MAX_BYTES}")]
    TooSmall(usize),
    #[error("envelope alone ({0} bytes) exceeds budget {1} bytes")]
    EnvelopeTooLarge(usize, usize),
}

/// Reject (do not silently clamp) a budget below the ADR-015 floor.
pub fn validate_summary_max(max_bytes: usize) -> Result<(), BudgetError> {
    if max_bytes < MIN_SUMMARY_MAX_BYTES {
        Err(BudgetError::TooSmall(max_bytes))
    } else {
        Ok(())
    }
}

/// Counts of what the budget hid. `tests` counts test names not
/// shown by name anywhere (hidden groups' tests plus the unshown
/// tail of shown groups).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Truncated {
    pub groups: u64,
    pub tests: u64,
}

/// One group as handed to [`apply_budget`] (already ranked,
/// sanitized, redacted). `message`/`site`/`tests`/`snippet` are the
/// full L2 content; the budget pass caps them per level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetGroupInput {
    /// `<run_prefix≥6>:<fp_strict 12hex>` (store formats it).
    pub reference: String,
    pub origin: Origin,
    pub kind: DiagKind,
    pub error_type: Option<String>,
    pub count: u32,
    pub is_new: bool,
    pub is_flaky: bool,
    /// Regression annotation (ADR-011): a test here passed in the
    /// last verified run on an ancestor tree and fails now.
    pub is_regression: bool,
    pub message: String,
    pub site: Option<String>,
    pub tests: Vec<String>,
    pub snippet: Option<Snippet>,
    pub cluster_id: String,
    pub cluster_size: u32,
}

/// The 3-line snippet rendered at L2 (CONTRACTS §2 shape).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SnippetView {
    pub start: u32,
    pub lines: Vec<String>,
    pub highlight: u32,
}

/// One rendered group. Fields appear by level: L0 = `ref`, `kind`,
/// `count`; L1 adds `message` (≤100 B) and `site`; L2 also has
/// `origin`, `new`, `flaky`, `error_type`, `tests` (≤3 + `+N`),
/// `snippet` (3 lines), `cluster_id`, `cluster_size`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SummaryGroupView {
    #[serde(skip)]
    pub level: u8,
    #[serde(rename = "ref")]
    pub reference: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    pub kind: DiagKind,
    pub count: u32,
    #[serde(rename = "new", skip_serializing_if = "Option::is_none")]
    pub is_new: Option<bool>,
    #[serde(rename = "flaky", skip_serializing_if = "Option::is_none")]
    pub is_flaky: Option<bool>,
    #[serde(rename = "regression", skip_serializing_if = "Option::is_none")]
    pub is_regression: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tests: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<SnippetView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cluster_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cluster_size: Option<u32>,
}

/// Result of [`apply_budget`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BudgetedSummary {
    pub groups: Vec<SummaryGroupView>,
    pub truncated: Truncated,
    /// Exact serialized envelope size in bytes (≤ budget).
    pub serialized_bytes: usize,
}

const L1_MESSAGE_MAX: usize = 100;
const L2_MESSAGE_MAX: usize = 240;
const L2_MAX_TESTS: usize = 3;

fn snippet_view(snip: &Snippet) -> Option<SnippetView> {
    if snip.lines.is_empty() {
        return None;
    }
    let hl = (snip.highlight_line.saturating_sub(snip.start_line)) as usize;
    let from = hl.saturating_sub(1);
    let to = (from + 3).min(snip.lines.len());
    // Keep the highlight inside a 3-line window at the edges.
    let from = if hl >= from + 3 {
        (hl.saturating_sub(2)).min(snip.lines.len().saturating_sub(1))
    } else {
        from
    };
    let to = to.max(from + 1).min(snip.lines.len());
    Some(SnippetView {
        start: snip.start_line + from as u32,
        lines: snip.lines[from..to].to_vec(),
        highlight: snip.highlight_line,
    })
}

fn view_at(input: &BudgetGroupInput, level: u8) -> SummaryGroupView {
    let mut v = SummaryGroupView {
        level,
        reference: input.reference.clone(),
        origin: None,
        kind: input.kind,
        count: input.count,
        is_new: None,
        is_flaky: None,
        is_regression: None,
        error_type: None,
        message: None,
        site: None,
        tests: None,
        snippet: None,
        cluster_id: None,
        cluster_size: None,
    };
    if level >= 1 {
        let cap = if level >= 2 {
            L2_MESSAGE_MAX
        } else {
            L1_MESSAGE_MAX
        };
        v.message = Some(truncate_bytes(&input.message, cap).to_owned());
        v.site = input.site.clone();
    }
    if level >= 2 {
        v.origin = Some(input.origin);
        v.is_new = Some(input.is_new);
        v.is_flaky = Some(input.is_flaky);
        v.is_regression = Some(input.is_regression);
        v.error_type = input.error_type.clone();
        let mut tests: Vec<String> = input.tests.iter().take(L2_MAX_TESTS).cloned().collect();
        if input.tests.len() > L2_MAX_TESTS {
            tests.push(format!("+{}", input.tests.len() - L2_MAX_TESTS));
        }
        v.tests = Some(tests);
        v.snippet = input.snippet.as_ref().and_then(snippet_view);
        v.cluster_id = Some(input.cluster_id.clone());
        v.cluster_size = Some(input.cluster_size);
    }
    v
}

fn named_tests(view: &SummaryGroupView) -> u64 {
    match &view.tests {
        Some(t) => t.iter().filter(|x| !x.starts_with('+')).count() as u64,
        None => 0,
    }
}

fn truncated_for(
    inputs: &[BudgetGroupInput],
    views: &[SummaryGroupView],
    total_tests: u64,
) -> Truncated {
    // Only the shown prefix needs scanning; hidden tests are the
    // remainder of the precomputed total.
    let mut shown_input_tests: u64 = 0;
    let mut unshown_shown: u64 = 0;
    for (i, view) in views.iter().enumerate() {
        let len = inputs[i].tests.len() as u64;
        shown_input_tests += len;
        unshown_shown += len.saturating_sub(named_tests(view));
    }
    Truncated {
        groups: (inputs.len() - views.len()) as u64,
        tests: unshown_shown + total_tests.saturating_sub(shown_input_tests),
    }
}

/// Apply the exact-byte budget. `build` serializes the full
/// envelope for a candidate `(groups, truncated)` pair and returns
/// its exact bytes; it is the only measurement used.
pub fn apply_budget<F>(
    inputs: Vec<BudgetGroupInput>,
    max_bytes: usize,
    mut build: F,
) -> Result<BudgetedSummary, BudgetError>
where
    F: FnMut(&[SummaryGroupView], &Truncated) -> Vec<u8>,
{
    validate_summary_max(max_bytes)?;
    let total = inputs.len();
    let total_tests: u64 = inputs.iter().map(|g| g.tests.len() as u64).sum();
    // Reserve the envelope first (no groups shown).
    let empty: Vec<SummaryGroupView> = Vec::new();
    let reserved = build(&empty, &truncated_for(&inputs, &empty, total_tests));
    if reserved.len() > max_bytes {
        return Err(BudgetError::EnvelopeTooLarge(reserved.len(), max_bytes));
    }

    // Pass 1: add groups at L0 in rank order while within budget.
    // In-place tentatives: push, measure exactly, pop on overflow.
    let mut views: Vec<SummaryGroupView> = Vec::new();
    let mut size = reserved.len();
    for input in &inputs {
        views.push(view_at(input, 0));
        let bytes = build(&views, &truncated_for(&inputs, &views, total_tests));
        if bytes.len() > max_bytes {
            views.pop();
            break;
        }
        size = bytes.len();
    }

    // Pass 2: upgrade in place L0 -> L1 -> L2, exact-sized; a group
    // that does not fit stays at its level and later groups are tried.
    for target in [1u8, 2u8] {
        for i in 0..views.len() {
            if views[i].level >= target {
                continue;
            }
            let old = std::mem::replace(&mut views[i], view_at(&inputs[i], target));
            let bytes = build(&views, &truncated_for(&inputs, &views, total_tests));
            if bytes.len() <= max_bytes {
                size = bytes.len();
            } else {
                views[i] = old;
            }
        }
    }

    let _ = total;
    Ok(BudgetedSummary {
        truncated: truncated_for(&inputs, &views, total_tests),
        groups: views,
        serialized_bytes: size,
    })
}
