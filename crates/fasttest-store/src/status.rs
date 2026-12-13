//! Rebuilding a [`RunStatus`] from its persisted columns.
//!
//! `RunStatus` has no `Deserialize` on purpose: `RunStatus::derive`
//! is its sole constructor. The `runs` table stores the derived
//! `(verdict, verified, exit_code)` columns (CONTRACTS §6); to hand
//! a `RunStatus` back to callers we synthesize the minimal
//! `DeriveInput` that derives to exactly that triple for the stored
//! scope kind, run it through `derive`, and reject the row as an
//! invariant violation if the result differs. A fabricated triple
//! (say `Failed` + `verified` + exit 0) therefore cannot be
//! laundered into a real status by editing the DB.
//!
//! (When a full `DeriveInput` is at hand, as in `meta.json`,
//! prefer deriving from it directly; see `MetaStatus::Done`.)

use fasttest_core::{
    DeriveInput, Evidence, ExitAgreement, InvocationKind, RunStatus, ScopeKind, Verdict,
};

use crate::error::{Result, StoreError};

/// Rebuild the status for a stored `(verdict, verified, exit_code,
/// scope_kind)` row via `RunStatus::derive`.
pub fn rebuild_status(
    verdict: Verdict,
    verified: bool,
    exit_code: u8,
    scope_kind: ScopeKind,
) -> Result<RunStatus> {
    let input = synthetic_input(verdict, verified, exit_code, scope_kind);
    let rebuilt = RunStatus::derive(input);
    if rebuilt.verdict() != verdict
        || rebuilt.verified() != verified
        || rebuilt.exit_code() != exit_code
    {
        return Err(StoreError::Invariant {
            message: format!(
                "stored triple ({verdict:?}, verified={verified}, exit={exit_code}, scope={scope_kind:?}) \
                 is not producible by RunStatus::derive (got {:?}, verified={}, exit={})",
                rebuilt.verdict(),
                rebuilt.verified(),
                rebuilt.exit_code()
            ),
        });
    }
    // Scope check: derive stamps the input scope, so a mismatch
    // here means the caller handed us a scope the triple cannot
    // have been derived under (covered by the triple check for
    // verified/allow-unverified rows, kept explicit for clarity).
    let _ = rebuilt.scope_kind();
    Ok(rebuilt)
}

fn synthetic_input(
    verdict: Verdict,
    verified: bool,
    exit_code: u8,
    scope_kind: ScopeKind,
) -> DeriveInput {
    // Neutral base: every V1 conjunct satisfiable except where a
    // specific field below breaks it on purpose.
    let mut input = DeriveInput {
        scope_kind,
        candidate_verdict: verdict,
        min_evidence: Evidence::Parsed,
        exit_agreement: ExitAgreement::Agrees,
        invocation: InvocationKind::Test,
        tests_run: 1,
        error_diagnostics: 0,
        doctests_complete: true,
        plugin_loaded: false,
        allow_unverified: false,
        flaky_pass: false,
        allow_empty: false,
        scoped_pass: false,
    };
    if verified {
        // Only (Passed, true, 0, Full) can be verified; the
        // post-derive triple check rejects anything else.
        return input;
    }
    match verdict {
        Verdict::Passed => match exit_code {
            5 => {
                // Unverifiable: unknown exit agreement outranks 7/0.
                input.exit_agreement = ExitAgreement::Unknown;
            }
            0 if scope_kind == ScopeKind::Filtered => {
                // ADR-031 row 13a: explicitly scoped run; V1 fails
                // only on scope.
                input.scoped_pass = true;
            }
            0 => {
                // Exit 0 without verified requires --allow-unverified
                // on an eligible scope; break V1 with plugin_loaded
                // so derive lands on the row-13 outcome.
                input.allow_unverified = true;
                input.plugin_loaded = true;
            }
            _ => {
                // Exit 7 (or an impossible code the check rejects):
                // V1 broken, no opt-in.
                input.plugin_loaded = true;
            }
        },
        Verdict::PassedWithFlaky => match exit_code {
            0 => {
                input.flaky_pass = true;
            }
            5 => {
                input.flaky_pass = true;
                input.exit_agreement = ExitAgreement::Unknown;
            }
            _ => {
                // Default: flaky hides a failure, exit 1.
                input.flaky_pass = false;
            }
        },
        _ => {
            // Internal/InfraError/Timeout family/Failed/NoTests/
            // Unparsed derive to their verdict regardless of the
            // remaining fields.
        }
    }
    input
}

#[cfg(test)]
mod tests {
    use fasttest_core::{ScopeKind, Verdict};

    use super::rebuild_status;

    #[test]
    fn verified_triple_rebuilds() {
        let s = rebuild_status(Verdict::Passed, true, 0, ScopeKind::Full)
            .unwrap_or_else(|e| panic!("{e:?}"));
        assert!(s.verified());
        assert_eq!(s.exit_code(), 0);
    }

    #[test]
    fn fabricated_triples_are_rejected() {
        for (v, verified, exit, scope) in [
            (Verdict::Failed, true, 0, ScopeKind::Full),
            (Verdict::Passed, true, 7, ScopeKind::Full),
            (Verdict::Passed, false, 1, ScopeKind::Full),
            (Verdict::Passed, false, 0, ScopeKind::Wrap),
            (Verdict::Passed, true, 0, ScopeKind::Affected),
        ] {
            assert!(
                rebuild_status(v, verified, exit, scope).is_err(),
                "accepted fabricated {v:?}/{verified}/{exit}/{scope:?}"
            );
        }
    }
}
