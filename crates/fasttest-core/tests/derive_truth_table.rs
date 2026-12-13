//! Golden rows for `RunStatus::derive` (ADR-007 V1, ADR-008 exits).
//! One named test per V1 conjunct flip (VAL-CORE-002), plus contradiction,
//! precedence, scope, evidence-minimum and PassedWithFlaky rows
//! (VAL-CORE-003..007).

use fasttest_core::{
    Contradiction, DeriveInput, Evidence, ExitAgreement, FieldEvidence, InvocationKind, RunStatus,
    ScopeKind, Verdict,
};

fn base() -> DeriveInput {
    DeriveInput {
        scope_kind: ScopeKind::Full,
        candidate_verdict: Verdict::Passed,
        min_evidence: Evidence::Structured,
        exit_agreement: ExitAgreement::Agrees,
        invocation: InvocationKind::Test,
        tests_run: 12,
        error_diagnostics: 0,
        doctests_complete: true,
        plugin_loaded: false,
        allow_unverified: false,
        flaky_pass: false,
        allow_empty: false,
        scoped_pass: false,
    }
}

fn check(input: &DeriveInput, verdict: Verdict, verified: bool, exit_code: u8) {
    let status = RunStatus::derive(input.clone());
    assert_eq!(status.verdict(), verdict, "verdict for {input:?}");
    assert_eq!(status.verified(), verified, "verified for {input:?}");
    assert_eq!(status.exit_code(), exit_code, "exit_code for {input:?}");
    assert_eq!(status.scope_kind(), input.scope_kind);
}

// --- exit-code goldens (ADR-008) ---

#[test]
fn exit0_verified_pass() {
    check(&base(), Verdict::Passed, true, 0);
}

#[test]
fn allow_empty_notests_is_exit7_never0() {
    // ADR-021: --allow-empty makes NoTests an acceptable pass with
    // exit 7, never 0; unknown agreement stays unverifiable (5).
    let mut i = base();
    i.candidate_verdict = Verdict::NoTests;
    i.tests_run = 0;
    check(&i, Verdict::NoTests, false, 5);
    i.allow_empty = true;
    check(&i, Verdict::Passed, false, 7);
    i.exit_agreement = ExitAgreement::Unknown;
    check(&i, Verdict::NoTests, false, 5);
    // Build invocations are untouched by the flag.
    let mut b = base();
    b.candidate_verdict = Verdict::NoTests;
    b.invocation = InvocationKind::Build;
    b.allow_empty = true;
    check(&b, Verdict::NoTests, false, 5);
    // Passed candidate with zero tests + allow-empty: 7 as well.
    let mut p = base();
    p.tests_run = 0;
    p.allow_empty = true;
    check(&p, Verdict::Passed, false, 7);
}

#[test]
fn exit1_failed() {
    let mut i = base();
    i.candidate_verdict = Verdict::Failed;
    check(&i, Verdict::Failed, false, 1);
}

#[test]
fn exit3_infra_error() {
    let mut i = base();
    i.candidate_verdict = Verdict::InfraError;
    check(&i, Verdict::InfraError, false, 3);
}

#[test]
fn exit4_timeout_family() {
    for v in [Verdict::Timeout, Verdict::Interrupted, Verdict::OutputLimit] {
        let mut i = base();
        i.candidate_verdict = v;
        check(&i, v, false, 4);
    }
}

#[test]
fn exit5_unparsed_and_no_tests() {
    for v in [Verdict::Unparsed, Verdict::NoTests] {
        let mut i = base();
        i.candidate_verdict = v;
        check(&i, v, false, 5);
    }
    // Passed candidate with zero tests run (Test) is unverifiable, not a pass.
    let mut i = base();
    i.tests_run = 0;
    check(&i, Verdict::Passed, false, 5);
}

#[test]
fn exit6_internal() {
    let mut i = base();
    i.candidate_verdict = Verdict::Internal;
    check(&i, Verdict::Internal, false, 6);
}

#[test]
fn exit7_unverified_pass_subset_scope() {
    for scope in [
        ScopeKind::Affected,
        ScopeKind::Rerun,
        ScopeKind::Filtered,
        ScopeKind::Wrap,
    ] {
        let mut i = base();
        i.scope_kind = scope;
        check(&i, Verdict::Passed, false, 7);
    }
}

// --- V1 conjunct flips (VAL-CORE-002): flipping any one defeats verified ---

#[test]
fn v1_flip_scope_defeats_verified() {
    let mut i = base();
    i.scope_kind = ScopeKind::Affected;
    check(&i, Verdict::Passed, false, 7);
}

#[test]
fn v1_flip_verdict_defeats_verified() {
    let mut i = base();
    i.candidate_verdict = Verdict::PassedWithFlaky;
    check(&i, Verdict::PassedWithFlaky, false, 1);
}

#[test]
fn v1_flip_evidence_defeats_verified() {
    let mut i = base();
    i.min_evidence = Evidence::Heuristic;
    check(&i, Verdict::Passed, false, 7);
}

#[test]
fn v1_flip_exit_agreement_defeats_verified() {
    let mut c = base();
    c.exit_agreement = ExitAgreement::Contradicts(Contradiction::ZeroExitWithParsedFailures);
    check(&c, Verdict::Failed, false, 1);

    let mut u = base();
    u.exit_agreement = ExitAgreement::Unknown;
    check(&u, Verdict::Passed, false, 5);
}

#[test]
fn v1_flip_tests_run_defeats_verified_for_test() {
    let mut i = base();
    i.tests_run = 0;
    check(&i, Verdict::Passed, false, 5);
}

#[test]
fn v1_flip_error_diagnostics_defeats_verified_for_build_and_lint() {
    for inv in [InvocationKind::Build, InvocationKind::Lint] {
        let mut ok = base();
        ok.invocation = inv;
        ok.tests_run = 0; // tests_run does not apply to Build/Lint
        check(&ok, Verdict::Passed, true, 0);

        let mut bad = ok.clone();
        bad.error_diagnostics = 2;
        check(&bad, Verdict::Failed, false, 1);
    }
    // Test invocations use tests_run, not diagnostics, for this conjunct.
    let mut i = base();
    i.error_diagnostics = 3;
    check(&i, Verdict::Passed, true, 0);
}

#[test]
fn v1_flip_doctests_defeats_verified() {
    let mut i = base();
    i.doctests_complete = false;
    check(&i, Verdict::Passed, false, 7);
}

#[test]
fn v1_flip_plugin_defeats_verified() {
    let mut i = base();
    i.plugin_loaded = true;
    check(&i, Verdict::Passed, false, 7);
}

#[test]
fn parsed_evidence_is_enough_for_verified() {
    let mut i = base();
    i.min_evidence = Evidence::Parsed;
    check(&i, Verdict::Passed, true, 0);
}

// --- per-field evidence minimum (VAL-CORE-004) ---

#[test]
fn field_evidence_minimum_is_run_evidence() {
    let fields = FieldEvidence {
        outcome: Evidence::Structured,
        message: Evidence::Structured,
        frames: Evidence::Parsed,
        location: Evidence::Heuristic,
    };
    assert_eq!(fields.minimum(), Evidence::Heuristic);

    // outcome=structured alone must not verify when location is heuristic.
    let mut i = base();
    i.min_evidence = fields.minimum();
    check(&i, Verdict::Passed, false, 7);
}

// --- contradictions never pass (VAL-CORE-005) ---

#[test]
fn contradictions_exit1_never_verified() {
    for contra in [
        Contradiction::NonZeroExitWithoutParsedFailures,
        Contradiction::ZeroExitWithParsedFailures,
        Contradiction::KilledByUnsentSignal { signal: 9 },
    ] {
        let mut i = base();
        i.exit_agreement = ExitAgreement::Contradicts(contra);
        check(&i, Verdict::Failed, false, 1);
        // User modifiers cannot launder a contradiction into a pass.
        let mut flagged = i.clone();
        flagged.allow_unverified = true;
        flagged.flaky_pass = true;
        check(&flagged, Verdict::Failed, false, 1);
    }
}

#[test]
fn contradiction_group_kinds_are_stable() {
    assert_eq!(
        Contradiction::NonZeroExitWithoutParsedFailures.group_kind(),
        "nonzero_exit_without_parsed_failures"
    );
    assert_eq!(
        Contradiction::KilledByUnsentSignal { signal: 9 }.group_kind(),
        "crash"
    );
}

// --- precedence 2>6>3>4>1>5>7>0 (VAL-CORE-006; derive never emits 2) ---

#[test]
fn precedence_higher_codes_win_collisions() {
    // 6 > 1: internal beats contradiction.
    let mut i = base();
    i.candidate_verdict = Verdict::Internal;
    i.exit_agreement = ExitAgreement::Contradicts(Contradiction::ZeroExitWithParsedFailures);
    check(&i, Verdict::Internal, false, 6);

    // 3 > 1: infra beats contradiction.
    let mut i = base();
    i.candidate_verdict = Verdict::InfraError;
    i.exit_agreement = ExitAgreement::Contradicts(Contradiction::ZeroExitWithParsedFailures);
    check(&i, Verdict::InfraError, false, 3);

    // 4 > 1: timeout beats contradiction.
    let mut i = base();
    i.candidate_verdict = Verdict::Timeout;
    i.exit_agreement = ExitAgreement::Contradicts(Contradiction::ZeroExitWithParsedFailures);
    check(&i, Verdict::Timeout, false, 4);

    // 1 > 5: contradiction beats unverifiable (NoTests).
    let mut i = base();
    i.candidate_verdict = Verdict::NoTests;
    i.exit_agreement = ExitAgreement::Contradicts(Contradiction::NonZeroExitWithoutParsedFailures);
    check(&i, Verdict::Failed, false, 1);

    // 5 > 7: unknown exit agreement beats unverified-pass (subset scope).
    let mut i = base();
    i.scope_kind = ScopeKind::Affected;
    i.exit_agreement = ExitAgreement::Unknown;
    check(&i, Verdict::Passed, false, 5);

    // 1 > 5: PassedWithFlaky default beats unknown-agreement unverifiable.
    let mut i = base();
    i.candidate_verdict = Verdict::PassedWithFlaky;
    i.exit_agreement = ExitAgreement::Unknown;
    check(&i, Verdict::PassedWithFlaky, false, 1);

    // Modifiers never beat higher codes:
    // flaky-pass does not rescue Timeout; allow-unverified does not rescue Failed.
    let mut i = base();
    i.candidate_verdict = Verdict::Timeout;
    i.flaky_pass = true;
    check(&i, Verdict::Timeout, false, 4);

    let mut i = base();
    i.candidate_verdict = Verdict::Failed;
    i.allow_unverified = true;
    check(&i, Verdict::Failed, false, 1);
}

// --- PassedWithFlaky (VAL-CORE-007) ---

#[test]
fn passed_with_flaky_fails_by_default_passes_only_with_flag() {
    let mut i = base();
    i.candidate_verdict = Verdict::PassedWithFlaky;
    check(&i, Verdict::PassedWithFlaky, false, 1);

    i.flaky_pass = true;
    check(&i, Verdict::PassedWithFlaky, false, 0);

    // --flaky fail is flaky_pass=false: exit 1 again.
    i.flaky_pass = false;
    check(&i, Verdict::PassedWithFlaky, false, 1);
}

// --- allow_unverified (VAL-CORE-003; ADR-008) ---

#[test]
fn allow_unverified_zeroes_only_eligible_scopes() {
    // Eligible: Full (unverified for another reason), Affected, Rerun.
    let mut full = base();
    full.min_evidence = Evidence::Heuristic;
    full.allow_unverified = true;
    check(&full, Verdict::Passed, false, 0);

    for scope in [ScopeKind::Affected, ScopeKind::Rerun] {
        let mut i = base();
        i.scope_kind = scope;
        i.allow_unverified = true;
        check(&i, Verdict::Passed, false, 0);
    }

    // Never Wrap; Filtered is likewise not an eligible scope.
    for scope in [ScopeKind::Filtered, ScopeKind::Wrap] {
        let mut i = base();
        i.scope_kind = scope;
        i.allow_unverified = true;
        check(&i, Verdict::Passed, false, 7);
    }

    // allow-unverified must not launder exit 5 (zero tests) or 1.
    let mut i = base();
    i.tests_run = 0;
    i.allow_unverified = true;
    check(&i, Verdict::Passed, false, 5);

    // Nor PassedWithFlaky: that needs --flaky pass, not this flag.
    let mut i = base();
    i.candidate_verdict = Verdict::PassedWithFlaky;
    i.allow_unverified = true;
    check(&i, Verdict::PassedWithFlaky, false, 1);
}

// --- model basics ---

#[test]
fn evidence_ordering_is_heuristic_parsed_structured() {
    assert!(Evidence::Heuristic < Evidence::Parsed);
    assert!(Evidence::Parsed < Evidence::Structured);
    assert_eq!(
        [Evidence::Structured, Evidence::Heuristic, Evidence::Parsed]
            .iter()
            .min()
            .copied(),
        Some(Evidence::Heuristic)
    );
}

// --- ADR-031 row 13a: explicitly scoped run ---

#[test]
fn scoped_pass_filtered_exits_0_unverified() {
    let mut i = base();
    i.scope_kind = ScopeKind::Filtered;
    check(&i, Verdict::Passed, false, 7);
    i.scoped_pass = true;
    check(&i, Verdict::Passed, false, 0);
}

#[test]
fn scoped_pass_never_launders_weak_evidence_or_other_scopes() {
    let mut i = base();
    i.scope_kind = ScopeKind::Filtered;
    i.scoped_pass = true;
    for (name, mutate) in [
        (
            "heuristic",
            (|i: &mut DeriveInput| i.min_evidence = Evidence::Heuristic) as fn(&mut DeriveInput),
        ),
        ("doctests", |i| i.doctests_complete = false),
        ("plugin", |i| i.plugin_loaded = true),
    ] {
        let mut j = i.clone();
        mutate(&mut j);
        let s = RunStatus::derive(j);
        assert_eq!(s.exit_code(), 7, "{name}");
    }
    let mut j = i.clone();
    j.tests_run = 0;
    check(&j, Verdict::Passed, false, 5);
    let mut j = i.clone();
    j.exit_agreement = ExitAgreement::Unknown;
    check(&j, Verdict::Passed, false, 5);
    let mut j = i.clone();
    j.candidate_verdict = Verdict::Failed;
    check(&j, Verdict::Failed, false, 1);
    for scope in [ScopeKind::Affected, ScopeKind::Rerun, ScopeKind::Wrap] {
        let mut j = i.clone();
        j.scope_kind = scope;
        check(&j, Verdict::Passed, false, 7);
    }
}
