//! Exhaustive truth-table proof for `RunStatus::derive` (VAL-CORE-001):
//! a plain sweep over every finite input combination, plus the same
//! oracle under proptest. The oracle below is written directly from
//! ARCHITECTURE §2 / ADR-007 / ADR-008, independent of the implementation.

use fasttest_core::{
    Contradiction, DeriveInput, Evidence, ExitAgreement, InvocationKind, RunStatus, ScopeKind,
    Verdict,
};
use proptest::prelude::*;

const VERDICTS: [Verdict; 10] = [
    Verdict::Passed,
    Verdict::PassedWithFlaky,
    Verdict::Failed,
    Verdict::NoTests,
    Verdict::Timeout,
    Verdict::Interrupted,
    Verdict::OutputLimit,
    Verdict::InfraError,
    Verdict::Unparsed,
    Verdict::Internal,
];
const SCOPES: [ScopeKind; 5] = [
    ScopeKind::Full,
    ScopeKind::Affected,
    ScopeKind::Rerun,
    ScopeKind::Filtered,
    ScopeKind::Wrap,
];
const EVIDENCES: [Evidence; 3] = [Evidence::Heuristic, Evidence::Parsed, Evidence::Structured];
const AGREEMENTS: [ExitAgreement; 5] = [
    ExitAgreement::Agrees,
    ExitAgreement::Unknown,
    ExitAgreement::Contradicts(Contradiction::NonZeroExitWithoutParsedFailures),
    ExitAgreement::Contradicts(Contradiction::ZeroExitWithParsedFailures),
    ExitAgreement::Contradicts(Contradiction::KilledByUnsentSignal { signal: 9 }),
];
const INVOCATIONS: [InvocationKind; 3] = [
    InvocationKind::Test,
    InvocationKind::Build,
    InvocationKind::Lint,
];

/// ADR-007 V1, restated from the spec.
fn v1_holds(i: &DeriveInput) -> bool {
    let invocation_ok = if i.invocation == InvocationKind::Test {
        i.tests_run > 0
    } else {
        i.error_diagnostics == 0
    };
    i.scope_kind == ScopeKind::Full
        && i.candidate_verdict == Verdict::Passed
        && i.min_evidence >= Evidence::Parsed
        && i.exit_agreement == ExitAgreement::Agrees
        && invocation_ok
        && i.doctests_complete
        && !i.plugin_loaded
}

/// Independent oracle: ADR-008 precedence 6>3>4>1>5>7>0
/// (derive never emits 2; usage/config is the CLI layer).
fn expected(i: &DeriveInput) -> (Verdict, bool, u8) {
    let verified = v1_holds(i);
    let contradicts = matches!(i.exit_agreement, ExitAgreement::Contradicts(_));
    let build_lint_failed = i.invocation != InvocationKind::Test
        && i.error_diagnostics > 0
        && matches!(
            i.candidate_verdict,
            Verdict::Passed | Verdict::PassedWithFlaky
        );
    match i.candidate_verdict {
        Verdict::Internal => (Verdict::Internal, false, 6),
        Verdict::InfraError => (Verdict::InfraError, false, 3),
        v @ (Verdict::Timeout | Verdict::Interrupted | Verdict::OutputLimit) => (v, false, 4),
        _ if contradicts || build_lint_failed => (Verdict::Failed, false, 1),
        Verdict::Failed => (Verdict::Failed, false, 1),
        Verdict::PassedWithFlaky => {
            // Default exit 1 outranks unverifiable 5; --flaky pass zeroes
            // the 1 but never an unknown exit agreement (5).
            if i.flaky_pass && i.exit_agreement == ExitAgreement::Unknown {
                (Verdict::PassedWithFlaky, false, 5)
            } else if i.flaky_pass {
                (Verdict::PassedWithFlaky, false, 0)
            } else {
                (Verdict::PassedWithFlaky, false, 1)
            }
        }
        Verdict::NoTests => {
            if i.allow_empty
                && i.invocation == InvocationKind::Test
                && i.exit_agreement == ExitAgreement::Agrees
            {
                (Verdict::Passed, false, 7)
            } else {
                (Verdict::NoTests, false, 5)
            }
        }
        Verdict::Unparsed => (Verdict::Unparsed, false, 5),
        Verdict::Passed => {
            let zero_tests = i.invocation == InvocationKind::Test && i.tests_run == 0;
            let allow_eligible = matches!(
                i.scope_kind,
                ScopeKind::Full | ScopeKind::Affected | ScopeKind::Rerun
            );
            if verified {
                (Verdict::Passed, true, 0)
            } else if zero_tests
                && i.allow_empty
                && i.invocation == InvocationKind::Test
                && i.exit_agreement == ExitAgreement::Agrees
            {
                (Verdict::Passed, false, 7)
            } else if zero_tests || i.exit_agreement == ExitAgreement::Unknown {
                (Verdict::Passed, false, 5)
            } else if i.allow_unverified && allow_eligible {
                (Verdict::Passed, false, 0)
            } else if i.scoped_pass
                && i.scope_kind == ScopeKind::Filtered
                && i.min_evidence >= Evidence::Parsed
                && i.doctests_complete
                && !i.plugin_loaded
            {
                // ADR-031 row 13a: explicitly scoped run, exit 0, unverified.
                (Verdict::Passed, false, 0)
            } else {
                (Verdict::Passed, false, 7)
            }
        }
    }
}

fn assert_matches_oracle(i: &DeriveInput) {
    let (want_verdict, want_verified, want_exit) = expected(i);
    let got = RunStatus::derive(i.clone());
    assert_eq!(got.verdict(), want_verdict, "verdict for {i:?}");
    assert_eq!(got.verified(), want_verified, "verified for {i:?}");
    assert_eq!(got.exit_code(), want_exit, "exit_code for {i:?}");
    assert_eq!(got.scope_kind(), i.scope_kind, "scope for {i:?}");
    // Invariants that must hold for every row.
    if got.verified() {
        assert_eq!(got.exit_code(), 0, "verified implies exit 0: {i:?}");
        assert!(v1_holds(i), "verified implies V1: {i:?}");
    }
    assert_eq!(got.verified(), v1_holds(i), "verified iff V1: {i:?}");
    if matches!(i.exit_agreement, ExitAgreement::Contradicts(_)) {
        assert!(!got.verified(), "contradiction never verified: {i:?}");
        assert_ne!(got.exit_code(), 0, "contradiction never exit 0: {i:?}");
    }
    assert!(matches!(got.exit_code(), 0 | 1 | 3 | 4 | 5 | 6 | 7));
}

#[test]
fn derive_exhaustive_sweep_all_input_combinations() {
    let mut checked: u64 = 0;
    for &candidate_verdict in &VERDICTS {
        for &scope_kind in &SCOPES {
            for &min_evidence in &EVIDENCES {
                for &exit_agreement in &AGREEMENTS {
                    for &invocation in &INVOCATIONS {
                        for tests_run in [0u32, 1] {
                            for error_diagnostics in [0u32, 1] {
                                for &doctests_complete in &[false, true] {
                                    for &plugin_loaded in &[false, true] {
                                        for &allow_unverified in &[false, true] {
                                            for &flaky_pass in &[false, true] {
                                                for &allow_empty in &[false, true] {
                                                    for &scoped_pass in &[false, true] {
                                                        let input = DeriveInput {
                                                            candidate_verdict,
                                                            scope_kind,
                                                            min_evidence,
                                                            exit_agreement,
                                                            invocation,
                                                            tests_run,
                                                            error_diagnostics,
                                                            doctests_complete,
                                                            plugin_loaded,
                                                            allow_unverified,
                                                            flaky_pass,
                                                            allow_empty,
                                                            scoped_pass,
                                                        };
                                                        assert_matches_oracle(&input);
                                                        checked += 1;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    // 10*5*3*5*3*2*2*2*2*2*2*2*2: the sweep really covered the full space.
    assert_eq!(checked, 576_000);
}

fn verdict_strategy() -> impl Strategy<Value = Verdict> {
    prop_oneof![
        Just(Verdict::Passed),
        Just(Verdict::PassedWithFlaky),
        Just(Verdict::Failed),
        Just(Verdict::NoTests),
        Just(Verdict::Timeout),
        Just(Verdict::Interrupted),
        Just(Verdict::OutputLimit),
        Just(Verdict::InfraError),
        Just(Verdict::Unparsed),
        Just(Verdict::Internal),
    ]
}

fn derive_input_strategy() -> impl Strategy<Value = DeriveInput> {
    (
        verdict_strategy(),
        prop_oneof![
            Just(ScopeKind::Full),
            Just(ScopeKind::Affected),
            Just(ScopeKind::Rerun),
            Just(ScopeKind::Filtered),
            Just(ScopeKind::Wrap),
        ],
        prop_oneof![
            Just(Evidence::Heuristic),
            Just(Evidence::Parsed),
            Just(Evidence::Structured),
        ],
        prop_oneof![
            Just(ExitAgreement::Agrees),
            Just(ExitAgreement::Unknown),
            Just(ExitAgreement::Contradicts(
                Contradiction::NonZeroExitWithoutParsedFailures
            )),
            Just(ExitAgreement::Contradicts(
                Contradiction::ZeroExitWithParsedFailures
            )),
            (0i32..64).prop_map(|signal| {
                ExitAgreement::Contradicts(Contradiction::KilledByUnsentSignal { signal })
            }),
        ],
        prop_oneof![
            Just(InvocationKind::Test),
            Just(InvocationKind::Build),
            Just(InvocationKind::Lint),
        ],
        0u32..3,
        0u32..3,
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        (any::<bool>(), any::<bool>()),
    )
        .prop_map(
            |(
                candidate_verdict,
                scope_kind,
                min_evidence,
                exit_agreement,
                invocation,
                tests_run,
                error_diagnostics,
                doctests_complete,
                plugin_loaded,
                allow_unverified,
                flaky_pass,
                (allow_empty, scoped_pass),
            )| DeriveInput {
                candidate_verdict,
                scope_kind,
                min_evidence,
                exit_agreement,
                invocation,
                tests_run,
                error_diagnostics,
                doctests_complete,
                plugin_loaded,
                allow_unverified,
                flaky_pass,
                allow_empty,
                scoped_pass,
            },
        )
}

proptest! {
    #[test]
    fn derive_matches_truth_table_under_proptest(input in derive_input_strategy()) {
        assert_matches_oracle(&input);
    }
}
