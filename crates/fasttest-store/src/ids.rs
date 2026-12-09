//! Run ids and references (ADR-010, CONTRACTS §1/§6).
//!
//! `run_id` is a ULID: sortable and collision-resistant, so rebuilds
//! need no counter. The UNIQUE PK is the backstop; generation
//! retries on collision ([`crate::Store::begin_run`]).
//!
//! CLI run refs: a unique prefix of at least 6 chars, or `last`.
//! Group refs: `<run_prefix>=6>:<fp_strict 12 hex>` — stable for as
//! long as the run is retained because the full fingerprint is
//! stored in the `groups` row it resolves against.

use fasttest_core::RunId;

use crate::error::{Result, StoreError};

/// Minimum run-prefix length accepted in references.
pub const MIN_RUN_PREFIX: usize = 6;
/// Run-prefix length emitted in group refs. Longer than the
/// 6-char minimum so back-to-back runs (which share a ULID
/// timestamp bucket and thus a 6-char prefix for minutes) stay
/// unambiguous; parsers accept any length >= 6.
pub const GROUP_REF_RUN_PREFIX: usize = 12;
/// Fingerprint hex chars in a group ref.
pub const FP12_LEN: usize = 12;

/// Mint a fresh ULID run id. Collision with an existing row is
/// handled by retry at insert time (see `begin_run`).
pub fn new_run_id() -> RunId {
    RunId::new(ulid::Ulid::new().to_string())
}

/// True when `id` is a well-formed 26-char Crockford ULID.
pub fn is_valid_run_id(id: &str) -> bool {
    id.len() == 26 && ulid::Ulid::from_string(id).is_ok()
}

/// Validate a run id string (for refs that arrive as full ids).
pub fn parse_run_id(id: &str) -> Result<RunId> {
    if is_valid_run_id(id) {
        Ok(RunId::new(id))
    } else {
        Err(StoreError::InvalidRunId { id: id.to_owned() })
    }
}

/// A parsed group reference: run prefix + 12-hex fingerprint prefix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupRef {
    /// Run id prefix (at least 6 chars, not `last`).
    pub run_prefix: String,
    /// First 12 hex chars of `fp_strict`, lowercased.
    pub fp12: String,
}

/// Format the stable group ref for a run/fingerprint pair:
/// `<run_prefix≥6>:<fp_strict 12hex>` (CONTRACTS §1), using a
/// 12-char run prefix (see [`GROUP_REF_RUN_PREFIX`]).
pub fn format_group_ref(run_id: &RunId, fp_strict: &str) -> String {
    let prefix: String = run_id.as_str().chars().take(GROUP_REF_RUN_PREFIX).collect();
    let fp: String = fp_strict.chars().take(FP12_LEN).collect();
    format!("{prefix}:{fp}")
}

/// Parse `<run_prefix>=6>:<fp_strict 12hex>`. Malformed input is a
/// usage error (`InvalidGroupRef`), never a guess.
pub fn parse_group_ref(reference: &str) -> Result<GroupRef> {
    let invalid = |reason: &str| StoreError::InvalidGroupRef {
        reference: reference.to_owned(),
        reason: reason.to_owned(),
    };
    let Some((run_prefix, fp)) = reference.split_once(':') else {
        return Err(invalid("expected <run_prefix>:<fp12>"));
    };
    if reference.matches(':').count() != 1 {
        return Err(invalid("expected exactly one ':' separator"));
    }
    if run_prefix.chars().count() < MIN_RUN_PREFIX {
        return Err(invalid("run prefix must be at least 6 characters"));
    }
    if fp.chars().count() != FP12_LEN || !fp.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(invalid("fingerprint part must be exactly 12 hex chars"));
    }
    Ok(GroupRef {
        run_prefix: run_prefix.to_owned(),
        fp12: fp.to_ascii_lowercase(),
    })
}

/// Validate a run reference's shape (not its uniqueness/existence,
/// which need the DB): `last` or a prefix of at least 6 chars.
pub fn validate_run_ref(reference: &str) -> Result<()> {
    if reference == "last" {
        return Ok(());
    }
    if reference.chars().count() < MIN_RUN_PREFIX {
        return Err(StoreError::InvalidRunRef {
            reference: reference.to_owned(),
            reason: "run prefix must be at least 6 characters (or `last`)".to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{format_group_ref, is_valid_run_id, new_run_id, parse_group_ref};

    #[test]
    fn ulids_round_trip() {
        let id = new_run_id();
        assert_eq!(id.as_str().len(), 26);
        assert!(is_valid_run_id(id.as_str()));
        assert!(!is_valid_run_id("not-a-ulid"));
        assert!(!is_valid_run_id("01ARZ3NDEKTSV4RRFFQ69G5FA")); // 25
    }

    #[test]
    fn group_ref_shape() {
        let id = new_run_id();
        let reference = format_group_ref(&id, &"abcdef0123456789".repeat(4));
        let parsed = parse_group_ref(&reference).unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(parsed.fp12, "abcdef012345");
        assert!(parse_group_ref("01ARZ3:ABCDEF012345").is_ok());
        assert_eq!(
            parse_group_ref("01ARZ3:ABCDEF012345")
                .unwrap_or_else(|e| panic!("{e:?}"))
                .fp12,
            "abcdef012345"
        );
    }
}
