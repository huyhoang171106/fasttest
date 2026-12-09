//! `RankHint` post-validation (ADR-016, VAL-ECO-003).
//!
//! An opt-in external sidecar may *reorder or select* group ids,
//! never drop, merge or relabel groups and never change the
//! verdict. Every hint is therefore validated here as a
//! permutation or subset of the input ids before it is applied:
//! no duplicates, no invented ids, non-empty. Anything else
//! returns `None` and the caller falls back to [`super::group::rank_groups`]
//! (the `Deterministic` selector) with a `sidecar_failed` warning,
//! keeping the original groups and verdict intact.

/// Validate `hint` against `input_ids` and return the new index
/// order: hinted ids first (in hint order), then any unlisted
/// input ids in their original (deterministic) order. Groups are
/// never removed — a subset hint only reorders.
pub fn validate_rank_hint(input_ids: &[String], hint: &[String]) -> Option<Vec<usize>> {
    if hint.is_empty() {
        return None;
    }
    if hint.len() > input_ids.len() {
        return None;
    }
    let mut order: Vec<usize> = Vec::with_capacity(input_ids.len());
    for id in hint {
        // Duplicate hint ids are a contract violation.
        if hint.iter().filter(|h| *h == id).count() > 1 {
            return None;
        }
        let pos = input_ids.iter().position(|x| x == id)?;
        if order.contains(&pos) {
            return None;
        }
        order.push(pos);
    }
    // Untouched remainder keeps deterministic order (selection
    // reorders; it never drops).
    for (idx, _) in input_ids.iter().enumerate() {
        if !order.contains(&idx) {
            order.push(idx);
        }
    }
    if order.len() != input_ids.len() {
        return None;
    }
    Some(order)
}

/// Apply a validated hint order to `items` whose ids are
/// `input_ids` (parallel slices). Returns `None` (caller keeps
/// the deterministic order) when validation fails.
pub fn apply_rank_hint<T: Clone>(
    items: &[T],
    input_ids: &[String],
    hint: &[String],
) -> Option<Vec<T>> {
    if items.len() != input_ids.len() {
        return None;
    }
    let order = validate_rank_hint(input_ids, hint)?;
    Some(order.iter().map(|&i| items[i].clone()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn permutation_reorders_only() {
        let input = ids(&["a", "b", "c"]);
        let out = apply_rank_hint(&input, &input, &ids(&["c", "a", "b"]))
            .unwrap_or_else(|| panic!("valid permutation"));
        assert_eq!(out, ids(&["c", "a", "b"]));
    }

    #[test]
    fn subset_selects_then_deterministic_remainder() {
        let input = ids(&["a", "b", "c", "d"]);
        let out = apply_rank_hint(&input, &input, &ids(&["d", "b"]))
            .unwrap_or_else(|| panic!("valid subset"));
        // Selected first in hint order; the rest is NOT dropped.
        assert_eq!(out, ids(&["d", "b", "a", "c"]));
    }

    #[test]
    fn invented_duplicate_and_empty_hints_rejected() {
        let input = ids(&["a", "b"]);
        assert!(validate_rank_hint(&input, &ids(&["a", "zzz"])).is_none());
        assert!(validate_rank_hint(&input, &ids(&["a", "a"])).is_none());
        assert!(validate_rank_hint(&input, &ids(&["a", "b", "a"])).is_none());
        assert!(validate_rank_hint(&input, &[]).is_none());
        assert!(apply_rank_hint(&input, &input, &ids(&["zzz"])).is_none());
    }
}
