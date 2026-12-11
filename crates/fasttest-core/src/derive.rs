//! `RunStatus::derive`: the sole constructor of a terminal run status,
//! implementing invariant V1 (ADR-007) and the ADR-008 exit table with
//! precedence `2 > 6 > 3 > 4 > 1 > 5 > 7 > 0` (derive never emits 2;
//! usage/config errors are rejected before a run exists).
//!
//! Canonical truth table (`derive` output rows, highest precedence
//! first; `candidate` = `candidate_verdict`):
//!
//! | # | condition | verdict | verified | exit |
//! |---|-----------|---------|----------|------|
//! | 1 | candidate `Internal` | Internal | false | 6 |
//! | 2 | candidate `InfraError` | InfraError | false | 3 |
//! | 3 | candidate `Timeout`/`Interrupted`/`OutputLimit` | candidate | false | 4 |
//! | 4 | `Contradicts(_)` (any candidate not above) | Failed | false | 1 |
//! | 5 | Build/Lint, error diagnostics > 0, candidate Passed/PassedWithFlaky | Failed | false | 1 |
//! | 6 | candidate `Failed` | Failed | false | 1 |
//! | 7 | candidate `PassedWithFlaky`, `flaky_pass`, agreement not Unknown | PassedWithFlaky | false | 0 |
//! | 8 | candidate `PassedWithFlaky`, `flaky_pass`, agreement Unknown | PassedWithFlaky | false | 5 |
//! | 9 | candidate `PassedWithFlaky`, not `flaky_pass` | PassedWithFlaky | false | 1 |
//! | 10 | candidate `NoTests`/`Unparsed` | candidate | false | 5 |
//! | 10a | candidate `NoTests`, `--allow-empty`, Test, agreement Agrees (ADR-021) | Passed | false | 7 |
//! | 11 | candidate `Passed`, all V1 conjuncts hold | Passed | true | 0 |
//! | 12 | candidate `Passed`, Test with `tests_run == 0`, or agreement Unknown | Passed | false | 5 |
//! | 13 | candidate `Passed`, not verified, `allow_unverified`, scope Full/Affected/Rerun | Passed | false | 0 |
//! | 13a | candidate `Passed`, `scoped_pass`, scope Filtered, every non-scope V1 conjunct holds (ADR-031) | Passed | false | 0 |
//! | 14 | candidate `Passed`, not verified (subset scope, heuristic evidence, doctests incomplete, plugin) | Passed | false | 7 |
//!
//! Rows 7, 13 and 13a are the only exit-0-without-verified outcomes;
//! 7 and 13 need an explicit opt-in flag, 13a an explicitly scoped
//! `run` invocation. All still report `verified: false`.
//! Contradictions never reach them (row 4 first).

use serde::{Deserialize, Serialize};

use crate::model::{Evidence, ExitAgreement, InvocationKind, ScopeKind, Verdict};

/// Pure input to `RunStatus::derive`: one named field per ADR-007 V1
/// condition, plus the ADR-008 modifiers (canonical table, ARCH §2).
/// Persisted verbatim in `meta.json` by fasttest-store so a terminal
/// status can be rebuilt through `derive`; `RunStatus` itself
/// deliberately has no `Deserialize`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeriveInput {
    /// Full | Affected | Rerun | Filtered | Wrap.
    pub scope_kind: ScopeKind,
    /// Adapter-computed verdict before V1/exit mapping.
    pub candidate_verdict: Verdict,
    /// Minimum over outcome-bearing `FieldEvidence` fields
    /// (`FieldEvidence::minimum`); Heuristic < Parsed < Structured.
    pub min_evidence: Evidence,
    /// Agrees | Contradicts(_) | Unknown.
    pub exit_agreement: ExitAgreement,
    /// Test | Build | Lint.
    pub invocation: InvocationKind,
    /// Test invocations only.
    pub tests_run: u32,
    /// Error-severity diagnostics (Build/Lint).
    pub error_diagnostics: u32,
    /// Coverage complete, or explicitly waived (`--no-doctests`).
    pub doctests_complete: bool,
    /// Any reporter plugin was loaded (ADR-017).
    pub plugin_loaded: bool,
    /// ADR-008 modifier; run/rerun only, never verify/status. Honored
    /// here only for Full/Affected/Rerun scopes (never Filtered/Wrap).
    pub allow_unverified: bool,
    /// `--flaky pass`; PassedWithFlaky exits 0, verified stays false.
    pub flaky_pass: bool,
    /// `--allow-empty` (ADR-021): a `NoTests` outcome on a Test
    /// invocation with agreeing exit becomes an unverified pass
    /// (exit 7, never 0). `#[serde(default)]` keeps pre-existing
    /// `meta.json` records readable.
    #[serde(default)]
    pub allow_empty: bool,
    /// ADR-031: the caller explicitly scoped a `run` with runner args
    /// (never verify/rerun/affected/wrap). A Filtered pass meeting
    /// every non-scope V1 conjunct exits 0, still `verified: false`.
    #[serde(default)]
    pub scoped_pass: bool,
}

/// ADR-007 invariant V1: every conjunct must hold.
fn v1_holds(input: &DeriveInput) -> bool {
    let invocation_ok = if input.invocation == InvocationKind::Test {
        input.tests_run > 0
    } else {
        input.error_diagnostics == 0
    };
    input.scope_kind == ScopeKind::Full
        && input.candidate_verdict == Verdict::Passed
        && input.min_evidence >= Evidence::Parsed
        && input.exit_agreement == ExitAgreement::Agrees
        && invocation_ok
        && input.doctests_complete
        && !input.plugin_loaded
}

/// ADR-031 row 13a: V1 minus its scope conjunct, on an explicitly
/// scoped (Filtered) `run`.
fn scoped_pass_holds(input: &DeriveInput) -> bool {
    input.scoped_pass
        && input.scope_kind == ScopeKind::Filtered
        && v1_holds(&DeriveInput {
            scope_kind: ScopeKind::Full,
            ..input.clone()
        })
}

/// Terminal run status. Fields are private: `derive` is the sole
/// constructor, so no caller can fabricate a verified/exit-0 status.
/// Serializes for envelopes/`meta.json`; there is deliberately no
/// `Deserialize` impl (reconstruction goes back through `derive`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunStatus {
    verdict: Verdict,
    scope_kind: ScopeKind,
    verified: bool,
    exit_code: u8,
}

impl RunStatus {
    /// The terminal verdict.
    pub fn verdict(&self) -> Verdict {
        self.verdict
    }

    /// The scope this status was derived for.
    pub fn scope_kind(&self) -> ScopeKind {
        self.scope_kind
    }

    /// True iff every V1 conjunct held (ADR-007).
    pub fn verified(&self) -> bool {
        self.verified
    }

    /// ADR-008 exit code (never 2 from derive).
    pub fn exit_code(&self) -> u8 {
        self.exit_code
    }

    /// Pure truth table over `DeriveInput` (see module docs).
    /// Property-tested exhaustively over the input enums.
    pub fn derive(input: DeriveInput) -> Self {
        let verified = v1_holds(&input);
        let contradicts = matches!(input.exit_agreement, ExitAgreement::Contradicts(_));
        let build_lint_failed = input.invocation != InvocationKind::Test
            && input.error_diagnostics > 0
            && matches!(
                input.candidate_verdict,
                Verdict::Passed | Verdict::PassedWithFlaky
            );

        // ADR-008 precedence, highest first: 6 > 3 > 4 > 1 > 5 > 7 > 0.
        let (verdict, verified, exit_code) = match input.candidate_verdict {
            Verdict::Internal => (Verdict::Internal, false, 6),
            Verdict::InfraError => (Verdict::InfraError, false, 3),
            timeout_family @ (Verdict::Timeout | Verdict::Interrupted | Verdict::OutputLimit) => {
                (timeout_family, false, 4)
            }
            // Contradiction / failed Build-Lint diagnostics: exit 1,
            // never verified, never laundered by user modifiers.
            _ if contradicts || build_lint_failed => (Verdict::Failed, false, 1),
            Verdict::Failed => (Verdict::Failed, false, 1),
            Verdict::PassedWithFlaky => {
                // Default exit 1 outranks unverifiable 5; --flaky pass
                // zeroes the 1 but never an unknown exit agreement.
                if input.flaky_pass && input.exit_agreement == ExitAgreement::Unknown {
                    (Verdict::PassedWithFlaky, false, 5)
                } else if input.flaky_pass {
                    (Verdict::PassedWithFlaky, false, 0)
                } else {
                    (Verdict::PassedWithFlaky, false, 1)
                }
            }
            Verdict::NoTests => {
                // --allow-empty (ADR-021): acceptable pass, exit 7
                // never 0; an unknown exit agreement stays 5 (5 > 7).
                if input.allow_empty
                    && input.invocation == InvocationKind::Test
                    && input.exit_agreement == ExitAgreement::Agrees
                {
                    (Verdict::Passed, false, 7)
                } else {
                    (Verdict::NoTests, false, 5)
                }
            }
            Verdict::Unparsed => (Verdict::Unparsed, false, 5),
            Verdict::Passed => {
                let zero_tests = input.invocation == InvocationKind::Test && input.tests_run == 0;
                let allow_eligible = matches!(
                    input.scope_kind,
                    ScopeKind::Full | ScopeKind::Affected | ScopeKind::Rerun
                );
                if verified {
                    (Verdict::Passed, true, 0)
                } else if zero_tests
                    && input.allow_empty
                    && input.invocation == InvocationKind::Test
                    && input.exit_agreement == ExitAgreement::Agrees
                {
                    // --allow-empty (ADR-021): exit 7, never 0.
                    (Verdict::Passed, false, 7)
                } else if zero_tests || input.exit_agreement == ExitAgreement::Unknown {
                    // Unverifiable (5) outranks unverified pass (7).
                    (Verdict::Passed, false, 5)
                } else if (input.allow_unverified && allow_eligible) || scoped_pass_holds(&input) {
                    (Verdict::Passed, false, 0)
                } else {
                    (Verdict::Passed, false, 7)
                }
            }
        };

        Self {
            verdict,
            scope_kind: input.scope_kind,
            verified,
            exit_code,
        }
    }
}

/// Lifecycle phase of a run. Running runs have no verdict; only
/// `Done` carries a `RunStatus` (CONTRACTS §2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunPhase {
    Running,
    Done(RunStatus),
    Abandoned,
}
