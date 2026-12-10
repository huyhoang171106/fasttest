//! VAL-HIST-001..008: deterministic SQL history suite — flaky
//! detection at the same tree+env, rerun-flips, EWMA/50 scoring,
//! regression only vs a verified ancestor, retention caps, GC
//! leases/pinned/folding/resume, and reindex equivalence.

mod common;

use common::{TempDir, must, new_run, passing_derive, sample_test_id};
use fasttest_core::{DeriveInput, Outcome, RunId, Scope, ScopeKind, TestId, Verdict};
use fasttest_store::{
    Completion, NewRun, ResultRecord, RetentionConfig, Store, Totals, new_run_id,
};

fn failing_derive() -> DeriveInput {
    let mut d = passing_derive(ScopeKind::Full);
    d.candidate_verdict = Verdict::Failed;
    d.tests_run = 0;
    d
}

fn test_named(name: &str) -> TestId {
    let mut t = sample_test_id();
    t.name = name.to_owned();
    t
}

struct Seed {
    started_at: i64,
    tree: Option<String>,
    env: String,
    head: Option<String>,
    scope_key: String,
    kind: String,
    parent: Option<RunId>,
    scope: Scope,
    derive: DeriveInput,
    records: Vec<ResultRecord>,
    raw_bytes: Option<i64>,
    write_raw: usize,
}

fn seed(store: &Store, dir: &std::path::Path, s: Seed) -> RunId {
    let mut nr: NewRun = new_run();
    nr.started_at = Some(s.started_at);
    nr.tree_hash = s.tree.clone();
    nr.env_fp = s.env.clone();
    nr.git_head = s.head.clone();
    nr.scope_key = s.scope_key.clone();
    nr.kind = s.kind.clone();
    nr.parent_run_id = s.parent.clone();
    nr.scope = s.scope.clone();
    let id = new_run_id();
    must(store.begin_run_with_id(&id, nr), "seed begin");
    if s.write_raw > 0 {
        let run_dir = dir.join("runs").join(id.as_str());
        must(
            std::fs::write(run_dir.join("stdout"), vec![b'x'; s.write_raw]),
            "seed raw",
        );
    }
    if !s.records.is_empty() {
        must(store.record_results(&id, &s.records), "seed results");
    }
    must(
        store.complete_run(
            &id,
            Completion {
                derive_input: s.derive,
                totals: Some(Totals::default()),
                ended_at: Some(s.started_at + 10),
                raw_bytes: s.raw_bytes,
                raw_limit: None,
            },
        ),
        "seed complete",
    );
    id
}

fn rec(test: &TestId, outcome: Outcome, duration: Option<i64>) -> ResultRecord {
    ResultRecord {
        test: test.clone(),
        attempt: 0,
        outcome,
        duration_ms: duration,
    }
}

fn base_seed(started_at: i64, outcome: Outcome, test: &TestId) -> Seed {
    Seed {
        started_at,
        tree: Some("tree1".to_owned()),
        env: "env1".to_owned(),
        head: Some("a1".to_owned()),
        scope_key: "scope1".to_owned(),
        kind: "run".to_owned(),
        parent: None,
        scope: Scope::full_plain(),
        derive: if outcome == Outcome::Passed {
            passing_derive(ScopeKind::Full)
        } else {
            failing_derive()
        },
        records: vec![rec(test, outcome, Some(100))],
        raw_bytes: Some(100),
        write_raw: 0,
    }
}

/// Independent EWMA recomputation (test-side oracle): indicators
/// are same-tree+same-env polarity flips inside the last-50
/// window; alpha 0.1 seeded at 0.
fn expected_flaky(outcomes_tree_env: &[(Outcome, &str, &str)]) -> (i64, usize, f64) {
    let pass_of = |o: Outcome| match o {
        Outcome::Passed => Some(true),
        Outcome::Failed | Outcome::Errored | Outcome::Timeout => Some(false),
        _ => None,
    };
    let start = outcomes_tree_env.len().saturating_sub(50);
    let window = &outcomes_tree_env[start..];
    let mut score = 0.0f64;
    let mut flips = 0i64;
    for i in 0..window.len() {
        let ind = if i > 0 {
            let (p, pt, pe) = window[i - 1];
            let (c, ct, ce) = window[i];
            matches!((pass_of(p), pass_of(c)), (Some(a), Some(b)) if a != b) && pt == ct && pe == ce
        } else {
            false
        };
        if ind {
            flips += 1;
        }
        score += 0.1 * (f64::from(ind) - score);
    }
    (flips, window.len(), score)
}

fn must_some<T>(o: Option<T>, what: &str) -> T {
    o.unwrap_or_else(|| panic!("{what} missing"))
}

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

#[test]
fn flaky_same_tree_same_env_and_controls() {
    let tmp = TempDir::new("hist001");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    let ta = test_named("test_a_same_tree");
    let tb = test_named("test_b_diff_tree");
    let tc = test_named("test_c_diff_env");

    seed(&store, &dir, base_seed(1000, Outcome::Passed, &ta));
    seed(&store, &dir, base_seed(2000, Outcome::Failed, &ta));

    let mut s = base_seed(1000, Outcome::Passed, &tb);
    s.tree = Some("tree1".to_owned());
    seed(&store, &dir, s);
    let mut s = base_seed(2000, Outcome::Failed, &tb);
    s.tree = Some("tree2".to_owned());
    seed(&store, &dir, s);

    seed(&store, &dir, base_seed(1000, Outcome::Passed, &tc));
    let mut s = base_seed(2000, Outcome::Failed, &tc);
    s.env = "env2".to_owned();
    seed(&store, &dir, s);

    let flaky = must(store.flaky_tests(), "flaky");
    assert_eq!(flaky.len(), 1, "only same-tree+env disagreement is flaky");
    assert_eq!(flaky[0].test, ta);
    let stats = &flaky[0].stats;
    assert!(stats.is_flaky);
    assert_eq!(stats.flips_window, 1);
    assert_eq!(stats.window, 2);
    let (_, _, expected) = expected_flaky(&[
        (Outcome::Passed, "tree1", "env1"),
        (Outcome::Failed, "tree1", "env1"),
    ]);
    assert!(
        approx(stats.flaky_score, expected),
        "score {} vs {expected}",
        stats.flaky_score
    );
    assert!(flaky[0].first_seen_run.is_some());
    assert!(flaky[0].last_seen_run.is_some());
}

#[test]
fn rerun_flip_counts_once_and_stats_row() {
    let tmp = TempDir::new("hist002");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    let t = test_named("test_rerun_flip");
    let t2 = test_named("test_rerun_flip_diff_env");

    let parent = seed(&store, &dir, base_seed(1000, Outcome::Failed, &t));
    let mut s = base_seed(2000, Outcome::Passed, &t);
    s.kind = "rerun".to_owned();
    s.parent = Some(parent.clone());
    let rerun = seed(&store, &dir, s);
    let _ = rerun;
    // A later same-tree pass adds no new flip (no double count).
    seed(&store, &dir, base_seed(3000, Outcome::Passed, &t));

    // Rerun flip across differing env still counts (same tree).
    let parent2 = seed(&store, &dir, base_seed(1000, Outcome::Failed, &t2));
    let mut s = base_seed(2000, Outcome::Passed, &t2);
    s.kind = "rerun".to_owned();
    s.parent = Some(parent2);
    s.env = "envX".to_owned();
    seed(&store, &dir, s);

    for (tid, expect_flips) in [
        (must_some(must(store.test_id_of(&t), "id t"), "id t"), 1i64),
        (
            must_some(must(store.test_id_of(&t2), "id t2"), "id t2"),
            1i64,
        ),
    ] {
        let a = must(store.flaky_stats_for(tid), "stats a");
        let b = must(store.flaky_stats_for(tid), "stats b");
        assert_eq!(a, b, "recomputation must be deterministic");
        assert!(a.is_flaky);
        assert_eq!(a.flips_total, expect_flips);
        let row = must_some(must(store.test_stats_row(tid), "stats row"), "stats row");
        assert_eq!(row.flips, expect_flips);
        assert_eq!(row.last_outcome.as_deref(), Some("passed"));
    }
}

#[test]
fn ewma_window_fifty_and_ineligible_excluded() {
    let tmp = TempDir::new("hist003");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    let t = test_named("test_ewma");
    let stable = test_named("test_stable");

    let mut seq: Vec<(Outcome, &str, &str)> = Vec::new();
    for i in 0..60i64 {
        let outcome = if i % 5 == 4 {
            Outcome::Failed
        } else {
            Outcome::Passed
        };
        let mut s = base_seed(1000 + i * 1000, outcome, &t);
        s.records = vec![rec(&t, outcome, Some(100 + i))];
        seed(&store, &dir, s);
        seq.push((outcome, "tree1", "env1"));
    }
    // Ineligible: skipped outcome in a done run.
    let mut s = base_seed(100_000, Outcome::Skipped, &t);
    s.derive = passing_derive(ScopeKind::Full);
    seed(&store, &dir, s);
    // Ineligible: a still-running run with a passing record.
    {
        let mut nr = new_run();
        nr.started_at = Some(200_000);
        let id = new_run_id();
        must(store.begin_run_with_id(&id, nr), "running begin");
        must(
            store.record_results(&id, &[rec(&t, Outcome::Passed, Some(1))]),
            "running record",
        );
    }
    for i in 0..3i64 {
        seed(
            &store,
            &dir,
            base_seed(1000 + i * 1000, Outcome::Passed, &stable),
        );
    }

    let tid = must_some(must(store.test_id_of(&t), "id"), "id");
    let stats = must(store.flaky_stats_for(tid), "stats");
    let (exp_flips, exp_window, exp_score) = expected_flaky(&seq);
    assert_eq!(stats.window, exp_window);
    assert_eq!(stats.window, 50);
    assert_eq!(stats.eligible, 60);
    assert_eq!(stats.flips_window, exp_flips);
    assert!(
        approx(stats.flaky_score, exp_score),
        "{} vs {exp_score}",
        stats.flaky_score
    );
    assert!(stats.flaky_score > 0.0);
    // Stored row agrees with the recomputation.
    let row = must_some(must(store.test_stats_row(tid), "row"), "row");
    assert!(approx(row.flaky_score.unwrap_or(-1.0), exp_score));
    // Duration EWMA: last 50 eligible durations, alpha 0.1.
    let mut ewma: Option<f64> = None;
    for d in 10i64..60 {
        let v = (100 + d) as f64;
        ewma = Some(match ewma {
            None => v,
            Some(s) => s + 0.1 * (v - s),
        });
    }
    assert!(approx(
        row.ewma_duration_ms.unwrap_or(-1.0),
        must_some(ewma, "ewma duration")
    ));

    let sid = must_some(must(store.test_id_of(&stable), "stable id"), "stable id");
    let sstats = must(store.flaky_stats_for(sid), "stable stats");
    assert!(!sstats.is_flaky);
    assert_eq!(sstats.flaky_score, 0.0);
    let flaky = must(store.flaky_tests(), "flaky list");
    assert!(flaky.iter().all(|f| f.test != stable));
}

#[test]
fn regression_only_vs_verified_ancestor() {
    let tmp = TempDir::new("hist004");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    let is_ancestor = |base: Option<&str>, cur: Option<&str>| {
        matches!(
            (base, cur),
            (Some("a1"), Some("a2")) | (Some("a1"), Some("a1")) | (Some("a2"), Some("a2"))
        )
    };

    // (a) verified ancestor pass -> current fail: regression.
    let t = test_named("test_reg_a");
    seed(&store, &dir, base_seed(1000, Outcome::Passed, &t));
    let mut s = base_seed(2000, Outcome::Failed, &t);
    s.head = Some("a2".to_owned());
    s.tree = Some("tree2".to_owned());
    let current = seed(&store, &dir, s);
    let tid = must_some(must(store.test_id_of(&t), "id a"), "id a");
    assert!(
        must(
            store.passed_in_verified_ancestor(tid, &current, &is_ancestor),
            "regression a"
        ),
        "verified ancestor pass must count"
    );

    // (b) unverified ancestor pass -> no regression.
    let t = test_named("test_reg_b");
    let mut s = base_seed(1000, Outcome::Passed, &t);
    s.scope = Scope::affected("graph", vec![], vec![]);
    s.derive = passing_derive(ScopeKind::Affected);
    seed(&store, &dir, s);
    let mut s = base_seed(2000, Outcome::Failed, &t);
    s.head = Some("a2".to_owned());
    s.tree = Some("tree2".to_owned());
    let current = seed(&store, &dir, s);
    let tid = must_some(must(store.test_id_of(&t), "id b"), "id b");
    assert!(
        !must(
            store.passed_in_verified_ancestor(tid, &current, &is_ancestor),
            "regression b"
        ),
        "unverified ancestor must not count"
    );

    // (c) divergent-branch verified pass -> no regression.
    let t = test_named("test_reg_c");
    let mut s = base_seed(1000, Outcome::Passed, &t);
    s.head = Some("b1".to_owned());
    seed(&store, &dir, s);
    let mut s = base_seed(2000, Outcome::Failed, &t);
    s.head = Some("a2".to_owned());
    s.tree = Some("tree2".to_owned());
    let current = seed(&store, &dir, s);
    let tid = must_some(must(store.test_id_of(&t), "id c"), "id c");
    assert!(
        !must(
            store.passed_in_verified_ancestor(tid, &current, &is_ancestor),
            "regression c"
        ),
        "divergent pass must not count"
    );

    // (d) same tree verified pass -> no regression claim.
    let t = test_named("test_reg_d");
    let mut s = base_seed(1000, Outcome::Passed, &t);
    s.tree = Some("tree2".to_owned());
    seed(&store, &dir, s);
    let mut s = base_seed(2000, Outcome::Failed, &t);
    s.head = Some("a2".to_owned());
    s.tree = Some("tree2".to_owned());
    let current = seed(&store, &dir, s);
    let tid = must_some(must(store.test_id_of(&t), "id d"), "id d");
    assert!(
        !must(
            store.passed_in_verified_ancestor(tid, &current, &is_ancestor),
            "regression d"
        ),
        "same-tree pass must not count as regression baseline"
    );

    // (e) newer verified ancestor FAILURE supersedes an older pass.
    let t = test_named("test_reg_e");
    seed(&store, &dir, base_seed(1000, Outcome::Passed, &t));
    let mut s = base_seed(2000, Outcome::Passed, &t);
    // A verified run cannot have a failed outcome for this test
    // and still be verified overall in real life; simulate the
    // ordering rule with a second verified run at a2/tree2 where
    // the test now fails but the run passes overall via another
    // test record. Use a passing derive with a failed record.
    s.records = vec![rec(&t, Outcome::Failed, Some(5))];
    s.head = Some("a2".to_owned());
    s.tree = Some("tree2".to_owned());
    seed(&store, &dir, s);
    let mut s = base_seed(3000, Outcome::Failed, &t);
    s.head = Some("a2".to_owned());
    s.tree = Some("tree3".to_owned());
    let current = seed(&store, &dir, s);
    let tid = must_some(must(store.test_id_of(&t), "id e"), "id e");
    assert!(
        !must(
            store.passed_in_verified_ancestor(tid, &current, &is_ancestor),
            "regression e"
        ),
        "last verified ancestor failed: no regression"
    );
}

#[test]
fn retention_caps_count_and_bytes() {
    let tmp = TempDir::new("hist006");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    let t = test_named("test_retention");
    let mut ids = Vec::new();
    for i in 0..5i64 {
        let mut s = base_seed(1000 + i * 1000, Outcome::Passed, &t);
        s.write_raw = 100;
        ids.push(seed(&store, &dir, s));
    }
    // Count cap: keep newest 3.
    let report = must(
        store.run_gc(
            &RetentionConfig {
                max_runs: 3,
                max_raw_bytes: 1 << 30,
                results_runs: 1000,
            },
            1_000_000,
        ),
        "gc count",
    );
    assert_eq!(report.pruned_runs, vec![ids[0].clone(), ids[1].clone()]);
    assert_eq!(report.runs_retained, 3);
    assert!(!report.pinned_exceeds_budget);
    for id in &ids[2..] {
        assert!(dir.join("runs").join(id.as_str()).is_dir());
    }
    assert!(!dir.join("runs").join(ids[0].as_str()).exists());
    let row = must_some(must(store.run_row(&ids[0]), "pruned row"), "pruned row");
    assert!(row.raw_pruned);
}

#[test]
fn retention_raw_cap_first_hit() {
    let tmp = TempDir::new("hist006b");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    let t = test_named("test_retention_raw");
    let mut ids = Vec::new();
    for i in 0..5i64 {
        let mut s = base_seed(1000 + i * 1000, Outcome::Passed, &t);
        s.write_raw = 100;
        ids.push(seed(&store, &dir, s));
    }
    // Byte cap: 500 retained > 250 -> prune oldest until ≤ 250,
    // even though the count cap (100) is nowhere near hit.
    let report = must(
        store.run_gc(
            &RetentionConfig {
                max_runs: 100,
                max_raw_bytes: 250,
                results_runs: 1000,
            },
            1_000_000,
        ),
        "gc raw",
    );
    assert_eq!(
        report.pruned_runs,
        vec![ids[0].clone(), ids[1].clone(), ids[2].clone()]
    );
    assert_eq!(report.raw_bytes_retained, 200);
    assert!(report.raw_bytes_retained <= 250);
}

#[test]
fn gc_respects_leases_and_pinned_and_resumes() {
    let tmp = TempDir::new("hist007");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    let t = test_named("test_pinned");
    let now = 10_000_000i64;
    let r1 = seed(&store, &dir, base_seed(1000, Outcome::Passed, &t));
    let r2 = seed(&store, &dir, base_seed(2000, Outcome::Passed, &t));
    let r3 = seed(&store, &dir, base_seed(3000, Outcome::Failed, &t));
    let r4 = seed(&store, &dir, base_seed(4000, Outcome::Passed, &t));
    // Lease the oldest run; r3 is latest failing per scope, r4 is
    // the baseline (last verified per scope). Only r2 is prunable.
    must(store.acquire_lease(&r1, 4242, now + 60_000), "lease r1");
    let report = must(
        store.run_gc(
            &RetentionConfig {
                max_runs: 2,
                max_raw_bytes: 1 << 30,
                results_runs: 1000,
            },
            now,
        ),
        "gc pinned",
    );
    assert_eq!(report.pruned_runs, vec![r2.clone()]);
    assert!(
        report.pinned_exceeds_budget,
        "pinned alone exceed the count cap"
    );
    for id in [&r1, &r3, &r4] {
        assert!(
            dir.join("runs").join(id.as_str()).is_dir(),
            "pinned run {id} must survive"
        );
        assert!(!must_some(must(store.run_row(id), "row"), "row").raw_pruned);
    }
    assert!(must_some(must(store.run_row(&r2), "row2"), "row2").raw_pruned);

    // Resume: simulate a crash after rename to .trash, before the
    // row mark. The next GC must finish the job.
    let victim = seed(&store, &dir, base_seed(5000, Outcome::Passed, &t));
    let run_dir = dir.join("runs").join(victim.as_str());
    let trash = dir.join(".trash").join(victim.as_str());
    std::fs::rename(&run_dir, &trash).unwrap_or_else(|e| panic!("rename: {e}"));
    let report = must(
        store.run_gc(
            &RetentionConfig {
                max_runs: 100,
                max_raw_bytes: 1 << 30,
                results_runs: 1000,
            },
            now,
        ),
        "gc resume",
    );
    assert!(report.trash_resumed >= 1, "resume counts the leftover");
    assert!(!trash.exists());
    assert!(must_some(must(store.run_row(&victim), "victim row"), "victim row").raw_pruned);
}

#[test]
fn folding_preserves_cumulative_stats() {
    let tmp = TempDir::new("hist007b");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    let t = test_named("test_fold");
    let mut ids = Vec::new();
    for i in 0..4i64 {
        ids.push(seed(
            &store,
            &dir,
            base_seed(1000 + i * 1000, Outcome::Passed, &t),
        ));
    }
    let tid = must_some(must(store.test_id_of(&t), "id"), "id");
    let report = must(
        store.run_gc(
            &RetentionConfig {
                max_runs: 100,
                max_raw_bytes: 1 << 30,
                results_runs: 2,
            },
            1_000_000,
        ),
        "gc fold",
    );
    assert_eq!(report.folded_results, 2);
    assert_eq!(must(store.results(&ids[0]), "old results").len(), 0);
    assert_eq!(must(store.results(&ids[3]), "new results").len(), 1);
    assert!(must(store.has_folded_results(), "folded flag"));
    let row = must_some(must(store.test_stats_row(tid), "stats"), "stats");
    assert_eq!(row.runs, 4, "cumulative runs preserved across folding");
    // Recording a newer run after folding keeps the cumulative.
    seed(&store, &dir, base_seed(9000, Outcome::Passed, &t));
    let row = must_some(must(store.test_stats_row(tid), "stats2"), "stats2");
    assert_eq!(row.runs, 5);
}

#[test]
fn reindex_roundtrip_preserves_history() {
    let tmp = TempDir::new("hist008");
    let dir = tmp.join("state");
    let store = must(Store::open_writer(&dir), "open");
    let t = test_named("test_reindex_hist");
    seed(&store, &dir, base_seed(1000, Outcome::Passed, &t));
    seed(&store, &dir, base_seed(2000, Outcome::Failed, &t));
    seed(&store, &dir, base_seed(3000, Outcome::Passed, &t));
    let before_flaky = must(store.flaky_tests(), "before flaky");
    let tid = must_some(must(store.test_id_of(&t), "id"), "id");
    let before_hist = must(store.test_history(tid, 10), "before hist");
    let before_stats = must_some(
        must(store.test_stats_row(tid), "before stats"),
        "before stats",
    );
    drop(store);

    // Deletion variant.
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(dir.join(format!("state.db{suffix}")));
    }
    let report = must(Store::reindex(&dir), "reindex delete");
    assert_eq!(report.runs_indexed, 3);
    let store = must(Store::open_reader(&dir), "reopen");
    let after_flaky = must(store.flaky_tests(), "after flaky");
    assert_eq!(before_flaky, after_flaky);
    let tid2 = must_some(must(store.test_id_of(&t), "id2"), "id2");
    let after_hist = must(store.test_history(tid2, 10), "after hist");
    assert_eq!(before_hist, after_hist);
    let after_stats = must_some(
        must(store.test_stats_row(tid2), "after stats"),
        "after stats",
    );
    assert_eq!(before_stats, after_stats);
    drop(store);

    // Corruption variant: garbage DB is renamed aside, not deleted.
    must(
        std::fs::write(dir.join("state.db"), b"not a database at all"),
        "corrupt",
    );
    let report = must(Store::reindex(&dir), "reindex corrupt");
    assert!(report.corrupt_backup.is_some(), "corrupt DB renamed aside");
    let backup = must_some(report.corrupt_backup.clone(), "corrupt backup");
    assert!(backup.is_file());
    let store = must(Store::open_reader(&dir), "reopen2");
    assert_eq!(must(store.flaky_tests(), "flaky2"), before_flaky);
}
