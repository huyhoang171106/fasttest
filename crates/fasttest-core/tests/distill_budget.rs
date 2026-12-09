//! Exact-byte budget (ADR-015, VAL-DISTILL-001/002/003/007): levels
//! L0/L1/L2, counts conserved, 50 identical -> 1 group count 50,
//! 401/500 distinct groups sharing a cluster.

use fasttest_core::distill::budget::{
    BudgetGroupInput, DEFAULT_SUMMARY_MAX_BYTES, MIN_SUMMARY_MAX_BYTES, SummaryGroupView,
    Truncated, apply_budget, validate_summary_max,
};
use fasttest_core::distill::group::{group_diagnostics, rank_groups};
use fasttest_core::distill::snippet::Snippet;
use fasttest_core::model::{
    DiagKind, Diagnostic, Ecosystem, Evidence, FieldEvidence, Origin, Site, TestId,
};
use serde_json::{Value, json};

fn must<T, E: std::fmt::Debug>(r: Result<T, E>, what: &str) -> T {
    match r {
        Ok(v) => v,
        Err(e) => panic!("{what}: {e:?}"),
    }
}

fn ev() -> FieldEvidence {
    FieldEvidence {
        outcome: Evidence::Parsed,
        message: Evidence::Parsed,
        frames: Evidence::Parsed,
        location: Evidence::Parsed,
    }
}

fn diag(message: &str, test_name: &str) -> Diagnostic {
    Diagnostic {
        origin: Origin::Test,
        kind: DiagKind::TestFailure,
        test: Some(TestId {
            ecosystem: Ecosystem::Rust,
            file: "src/auth.rs".to_owned(),
            suite: Vec::new(),
            name: test_name.to_owned(),
            params: String::new(),
        }),
        error_type: None,
        message: message.to_owned(),
        site: Some(Site {
            file: "src/auth.rs".to_owned(),
            line: 42,
            col: Some(17),
            symbol: Some("login".to_owned()),
        }),
        frames: Vec::new(),
        raw_span: None,
        evidence: ev(),
    }
}

/// CONTRACTS §2-shaped envelope builder used as the exact measurement
/// closure (independent of the code under test's own rendering).
fn make_envelope(
    total_groups: usize,
    total_tests: usize,
) -> impl Fn(&[SummaryGroupView], &Truncated) -> Vec<u8> {
    move |groups: &[SummaryGroupView], truncated: &Truncated| {
        let groups_v: Vec<Value> = groups
            .iter()
            .map(|g| must(serde_json::to_value(g), "group json"))
            .collect();
        let shown_tests: u64 = groups
            .iter()
            .map(|g| match &g.tests {
                Some(t) => t.iter().filter(|x| !x.starts_with('+')).count() as u64,
                None => 0,
            })
            .sum();
        let _ = (total_tests, shown_tests);
        let v = json!({
            "schema_version": 1,
            "command": "run",
            "run_id": "01JF8Z3K000000000000000000",
            "status": {"phase":"done","verdict":"failed","scope":{"kind":"full"},"verified":false,"exit_code":1},
            "data": {
                "framework":"cargo","invocation":"test","duration_ms":1234,
                "tree_hash":"9c1e".repeat(16),
                "totals":{"passed":10,"failed":50,"errored":0,"skipped":0,"flaky":0,"xfailed":0,"xpassed":0,"timeout":0,"not_run":0},
                "diagnostics_total":0,"evidence":"parsed",
                "groups_total": total_groups,
                "groups_shown": groups.len(),
                "groups": groups_v,
                "truncated": {"groups": truncated.groups, "tests": truncated.tests},
                "raw": {"stdout_bytes": 999, "stderr_bytes": 12, "retained": true}
            },
            "warnings": [],
            "next": [{"command":"failures","args":{}},{"command":"verify","args":{}}]
        });
        must(serde_json::to_vec(&v), "envelope vec")
    }
}

fn budget_input(i: usize, message: &str, tests: Vec<String>) -> BudgetGroupInput {
    BudgetGroupInput {
        reference: format!("01JF8Z:{i:012x}"),
        origin: Origin::Test,
        kind: DiagKind::TestFailure,
        error_type: None,
        count: 1,
        is_new: false,
        is_flaky: false,
        is_regression: false,
        message: message.to_owned(),
        site: Some(format!("src/auth.rs:{}", 40 + i)),
        tests,
        snippet: Some(Snippet {
            start_line: 40,
            lines: vec![
                "line a".to_owned(),
                "line b".to_owned(),
                "line c".to_owned(),
            ],
            highlight_line: 41,
            sha256: "0".repeat(64),
            changed_since_run: false,
        }),
        cluster_id: format!("{i:06x}"),
        cluster_size: 1,
    }
}

fn assert_conserved(
    inputs: &[BudgetGroupInput],
    out: &fasttest_core::distill::budget::BudgetedSummary,
) {
    let total_groups = inputs.len() as u64;
    assert_eq!(
        out.groups.len() as u64 + out.truncated.groups,
        total_groups,
        "groups conserved"
    );
    let total_count: u64 = inputs.iter().map(|g| u64::from(g.count)).sum();
    let shown_count: u64 = out.groups.iter().map(|g| u64::from(g.count)).sum();
    let hidden_count: u64 = inputs[out.groups.len()..]
        .iter()
        .map(|g| u64::from(g.count))
        .sum();
    assert_eq!(shown_count + hidden_count, total_count, "counts conserved");
    let total_tests: u64 = inputs.iter().map(|g| g.tests.len() as u64).sum();
    let named: u64 = out
        .groups
        .iter()
        .map(|g| match &g.tests {
            Some(t) => t.iter().filter(|x| !x.starts_with('+')).count() as u64,
            None => 0,
        })
        .sum();
    assert_eq!(named + out.truncated.tests, total_tests, "tests conserved");
}

#[test]
fn fifty_identical_collapse_to_one_group_count_50() {
    let diags: Vec<Diagnostic> = (0..50)
        .map(|i| diag("expected status 401 but got 500", &format!("login_{i}")))
        .collect();
    let mut groups = group_diagnostics(diags, None, "crate-a");
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].group.count, 50);
    assert_eq!(groups[0].occurrences.len(), 50);
    rank_groups(&mut groups);
}

#[test]
fn literals_401_500_stay_distinct_groups_same_cluster() {
    let mut diags = Vec::new();
    for i in 0..3 {
        diags.push(diag("expected status 401 but got 500", &format!("a_{i}")));
    }
    for i in 0..2 {
        diags.push(diag("expected status 401 but got 200", &format!("b_{i}")));
    }
    let groups = group_diagnostics(diags, None, "crate-a");
    assert_eq!(groups.len(), 2);
    let total: u32 = groups.iter().map(|g| g.group.count).sum();
    assert_eq!(total, 5);
    assert_eq!(groups[0].group.cluster, groups[1].group.cluster);
    assert_eq!(groups[0].group.cluster_size, 2);
    assert_eq!(groups[1].group.cluster_size, 2);
    assert_ne!(groups[0].group.fp_strict, groups[1].group.fp_strict);
}

#[test]
fn summary_max_floor() {
    assert!(validate_summary_max(MIN_SUMMARY_MAX_BYTES - 1).is_err());
    assert!(validate_summary_max(MIN_SUMMARY_MAX_BYTES).is_ok());
    assert!(validate_summary_max(DEFAULT_SUMMARY_MAX_BYTES).is_ok());
    let inputs = vec![budget_input(0, "boom", vec!["t1".to_owned()])];
    let env = make_envelope(1, 1);
    assert!(
        apply_budget(inputs, 512, env).is_err(),
        "below-floor budget rejected"
    );
}

#[test]
fn budget_exact_at_all_sizes_for_1_10_10000_groups() {
    for n in [1usize, 10, 10_000] {
        for max in [1024usize, 4096, 65_536] {
            let inputs: Vec<BudgetGroupInput> = (0..n)
                .map(|i| {
                    budget_input(
                        i,
                        &format!("failure number {i} with a reasonably long message body here"),
                        (0..5).map(|j| format!("test_{i}_{j}")).collect(),
                    )
                })
                .collect();
            let env = make_envelope(n, n * 5);
            let out = must(apply_budget(inputs.clone(), max, env), "apply_budget");
            assert!(
                out.serialized_bytes <= max,
                "n={n} max={max} size={}",
                out.serialized_bytes
            );
            assert_conserved(&inputs, &out);
        }
    }
}

#[test]
fn levels_l0_l1_l2_caps_respected() {
    // Plenty of budget: top group reaches L2 with capped message.
    let long = "x".repeat(500);
    let inputs = vec![budget_input(
        0,
        &long,
        (0..7).map(|j| format!("test_{j}")).collect(),
    )];
    let env = make_envelope(1, 7);
    let out = must(apply_budget(inputs, 65_536, env), "apply_budget");
    assert_eq!(out.groups[0].level, 2);
    let msg = out.groups[0].message.as_deref().unwrap_or("");
    assert!(msg.len() <= 240, "L2 message {} > 240", msg.len());
    let tests = out.groups[0].tests.clone().unwrap_or_default();
    assert_eq!(tests.len(), 4, "3 names + '+4' marker: {tests:?}");
    assert_eq!(tests[3], "+4");
    assert!(out.groups[0].snippet.is_some());
    assert_eq!(out.truncated.tests, 4);

    // Tight budget: shown groups are L1 or L0, never exceeding caps,
    // and no shown group carries a message over the L1 cap.
    let inputs: Vec<BudgetGroupInput> = (0..40)
        .map(|i| budget_input(i, &long, vec![format!("test_{i}")]))
        .collect();
    let env = make_envelope(40, 40);
    let out = must(apply_budget(inputs, 4096, env), "apply_budget tight");
    assert!(out.serialized_bytes <= 4096);
    for g in &out.groups {
        assert!(g.level <= 2);
        if g.level == 1 {
            assert!(g.message.as_deref().unwrap_or("").len() <= 100);
            assert!(g.snippet.is_none());
        }
        if g.level == 0 {
            assert!(g.message.is_none());
            assert!(g.tests.is_none());
        }
    }
    assert!(out.truncated.groups > 0 || out.groups.len() == 40);
}

use proptest::prelude::*;

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]
    #[test]
    fn budget_conserved(n in 0usize..40, max in 1024usize..8192) {
        let inputs: Vec<BudgetGroupInput> = (0..n)
            .map(|i| budget_input(i, &format!("msg {i}"), vec![format!("t{i}")]))
            .collect();
        let env = make_envelope(n, n);
        let out = match apply_budget(inputs.clone(), max, env) {
            Ok(o) => o,
            Err(_) => return Ok(()),
        };
        prop_assert!(out.serialized_bytes <= max);
        prop_assert_eq!(out.groups.len() as u64 + out.truncated.groups, n as u64);
        let shown: u64 = out.groups.iter().map(|g| u64::from(g.count)).sum();
        let total: u64 = inputs.iter().map(|g| u64::from(g.count)).sum();
        prop_assert_eq!(shown + inputs[out.groups.len()..].iter().map(|g| u64::from(g.count)).sum::<u64>(), total);
    }
}
