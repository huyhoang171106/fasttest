//! Grouping and ranking (ARCHITECTURE §5, ADR-006/013).
//!
//! Group = `fp_strict`. All occurrences are kept (store persists
//! them; `detail` paginates). `cluster` is presentation-only and
//! never merges groups. Rank order (ADR-006/ARCH §5):
//! Origin `Build > Collection > Harness > Crash > Test > Lint`, then
//! new before recurring, non-flaky before flaky, count descending,
//! ties by first-seen order.

use crate::distill::fingerprint::fingerprint;
use crate::distill::frames::resolve_site;
use crate::model::{Diagnostic, Group, Origin};

/// Diagnostics per group are messages capped at 8 KiB / frames at 64
/// (VAL-DISTILL-013) before storage and fingerprinting.
pub const MAX_MESSAGE_BYTES: usize = 8192;
pub const MAX_FRAMES: usize = 64;

/// One `fp_strict` group with all its occurrences. `is_new` /
/// `is_flaky` / `is_regression` are annotations set by `service`
/// (from store history) before [`rank_groups`]; they default to
/// `false`. `is_regression` means a test in this group fails now
/// and passed in the last verified run on an ancestor tree
/// (ADR-011, VAL-HIST-004).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmbGroup {
    pub group: Group,
    pub occurrences: Vec<Diagnostic>,
    pub is_new: bool,
    pub is_flaky: bool,
    pub is_regression: bool,
    /// First-seen index in the input order (rank tiebreak).
    pub first_seen: usize,
}

fn cap_diagnostic(mut d: Diagnostic) -> Diagnostic {
    if d.message.len() > MAX_MESSAGE_BYTES {
        let mut end = MAX_MESSAGE_BYTES;
        while end > 0 && !d.message.is_char_boundary(end) {
            end -= 1;
        }
        d.message.truncate(end);
    }
    d.frames.truncate(MAX_FRAMES);
    d
}

/// Group diagnostics by `fp_strict` in first-seen order, applying
/// message/frame caps. `root_prefix` is the repo absolute path used
/// by the VOLATILE mask; `fallback_scope` is the non-empty scope
/// (crate/package/target) for frameless, test-less diagnostics.
pub fn group_diagnostics(
    diags: Vec<Diagnostic>,
    root_prefix: Option<&str>,
    fallback_scope: &str,
) -> Vec<AmbGroup> {
    let mut groups: Vec<AmbGroup> = Vec::new();
    for (idx, raw_diag) in diags.into_iter().enumerate() {
        let diag = cap_diagnostic(raw_diag);
        let site = resolve_site(&diag, fallback_scope);
        let out = fingerprint(&diag, &site, root_prefix);
        // Store the resolved site on the representative/occurrences
        // so `detail` shows the exact fingerprint site.
        let mut stored = diag.clone();
        stored.site = Some(site);
        match groups
            .iter_mut()
            .find(|g| g.group.fp_strict == out.fp_strict)
        {
            Some(existing) => {
                existing.occurrences.push(stored);
                existing.group.count += 1;
            }
            None => {
                groups.push(AmbGroup {
                    group: Group {
                        fp_strict: out.fp_strict.clone(),
                        fp_stable: out.fp_stable.clone(),
                        cluster: out.cluster.clone(),
                        cluster_size: 1,
                        representative: stored.clone(),
                        count: 1,
                    },
                    occurrences: vec![stored],
                    is_new: false,
                    is_flaky: false,
                    is_regression: false,
                    first_seen: idx,
                });
            }
        }
    }
    // cluster_size = number of fp_strict groups sharing the cluster.
    let mut sizes: Vec<(crate::model::ClusterKey, u32)> = Vec::new();
    for g in &groups {
        match sizes.iter_mut().find(|(k, _)| *k == g.group.cluster) {
            Some((_, n)) => *n += 1,
            None => sizes.push((g.group.cluster.clone(), 1)),
        }
    }
    for g in &mut groups {
        g.group.cluster_size = sizes
            .iter()
            .find(|(k, _)| *k == g.group.cluster)
            .map(|(_, n)| *n)
            .unwrap_or(1);
    }
    groups
}

fn origin_rank(o: Origin) -> u8 {
    match o {
        Origin::Build => 0,
        Origin::Collection => 1,
        Origin::Harness => 2,
        Origin::Crash => 3,
        Origin::Test => 4,
        Origin::Lint => 5,
    }
}

/// Sort groups into rank order (see module docs). Stable and total:
/// equal inputs always produce the identical order.
pub fn rank_groups(groups: &mut [AmbGroup]) {
    groups.sort_by(|a, b| {
        origin_rank(a.group.representative.origin)
            .cmp(&origin_rank(b.group.representative.origin))
            .then_with(|| b.is_new.cmp(&a.is_new))
            .then_with(|| a.is_flaky.cmp(&b.is_flaky))
            .then_with(|| b.group.count.cmp(&a.group.count))
            .then_with(|| a.first_seen.cmp(&b.first_seen))
    });
}
