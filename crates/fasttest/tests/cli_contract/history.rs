//! VAL-HIST-001/002/004/005/006/007 + failed-first (ADR-009 P6):
//! driven through the real binary on git fixture repos.

use std::path::Path;
use std::process::Command;

use super::common::{Fixture, get, get_bool, get_str, run_pytest_fixture};

fn git(fx: &Fixture, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.email=hist@test", "-c", "user.name=hist"])
        .args(args)
        .current_dir(&fx.dir)
        .output()
        .unwrap_or_else(|e| panic!("git {args:?}: {e}"));
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn commit_all(fx: &Fixture, message: &str) -> String {
    git(fx, &["add", "-A"]);
    git(fx, &["commit", "-qm", message]);
    git(fx, &["rev-parse", "HEAD"])
}

const PYPROJECT: &str = "[project]\nname = \"hist\"\nversion = \"0.1.0\"\n";
const PASSING: &str = "def test_breaks():\n    assert 1 + 1 == 2\n";
const FAILING: &str = "def test_breaks():\n    assert 1 + 1 == 3, \"broke\"\n";

#[test]
fn flaky_detected_at_same_tree() {
    let fx = Fixture::new("hist-flaky");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write(".gitignore", ".flip-marker\n");
    fx.write(
        "test_marker.py",
        "import os\n\ndef test_marker():\n    assert not os.path.exists('.flip-marker')\n\ndef test_ok():\n    assert True\n",
    );
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 0, "first run passes: {}", out.stdout);
    let tree1 = get_str(get(&out.json(), "data"), "tree_hash").to_owned();

    // Flip the outcome without touching the tracked tree (the
    // marker is gitignored, so tree_hash is unchanged).
    fx.write(".flip-marker", "1\n");
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1, "second run fails: {}", out.stdout);
    let env = out.json();
    let tree2 = get_str(get(&env, "data"), "tree_hash").to_owned();
    assert_eq!(tree1, tree2, "same tree for both runs");
    // The failing group is annotated flaky, not regression
    // (same tree baseline never counts as a regression).
    let groups = get(get(&env, "data"), "groups")
        .as_array()
        .unwrap_or_else(|| panic!("groups"));
    assert_eq!(groups.len(), 1);
    assert!(get_bool(&groups[0], "flaky"), "group flaky: {}", groups[0]);
    assert!(
        !get_bool(&groups[0], "regression"),
        "same-tree is not a regression: {}",
        groups[0]
    );

    let out = fx.ft(&["flaky", "--json"]);
    assert_eq!(out.exit, 0, "flaky: {}", out.stdout);
    let env = out.json();
    let entries = get(get(&env, "data"), "flaky")
        .as_array()
        .unwrap_or_else(|| panic!("flaky entries"));
    let entry = entries
        .iter()
        .find(|e| get_str(e, "test").contains("test_marker"))
        .unwrap_or_else(|| panic!("flaky entry missing: {entries:?}"));
    assert!(get(entry, "flaky")["flips"].as_u64().unwrap_or(0) >= 1);
    assert!(get(entry, "flaky")["window"].as_u64().unwrap_or(0) >= 2);
    assert!(entry["flaky_score"].as_f64().unwrap_or(0.0) > 0.0);
    assert!(env["data"]["history_depth"].as_u64().unwrap_or(0) >= 2);
    assert_eq!(env["data"]["aggregated"], false);

    let out = fx.ft(&["history", "--json", "--test", "test_marker"]);
    assert_eq!(out.exit, 0, "history: {}", out.stdout);
    let env = out.json();
    let hist = get(&env, "data");
    let entries = get(hist, "entries")
        .as_array()
        .unwrap_or_else(|| panic!("entries"));
    assert_eq!(entries.len(), 2, "two observations: {entries:?}");
    assert!(hist["history_depth"].as_u64().unwrap_or(0) >= 2);
    fx.cleanup();
}

#[test]
fn regression_vs_verified_ancestor_dirty_tree() {
    let fx = Fixture::new("hist-reg");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write("test_break.py", PASSING);
    commit_all(&fx, "h1");
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 0, "verified baseline: {}", out.stdout);

    // Dirty-tree edit on the same commit breaks the test.
    fx.write("test_break.py", FAILING);
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1, "broken run: {}", out.stdout);
    let out = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(out.exit, 0, "failures: {}", out.stdout);
    let env = out.json();
    let groups = get(get(&env, "data"), "groups")
        .as_array()
        .unwrap_or_else(|| panic!("groups"));
    assert!(
        groups.iter().any(|g| get_bool(g, "regression")),
        "regression vs verified ancestor expected: {groups:?}"
    );
    // detail carries the regression flag + history shape too.
    let reference = get_str(&groups[0], "ref").to_owned();
    let out = fx.ft(&["detail", &reference, "--json"]);
    assert_eq!(out.exit, 0, "detail: {}", out.stdout);
    let env = out.json();
    let data = get(&env, "data");
    assert!(get_bool(data, "regression"), "detail regression: {data}");
    let hist = get(data, "history");
    for field in ["first_seen_run", "last_seen_run", "seen_runs", "aggregated"] {
        assert!(hist.get(field).is_some(), "history.{field} missing");
    }
    fx.cleanup();
}

#[test]
fn no_regression_divergent_or_unverified() {
    // Divergent: verified pass lives on a commit that is NOT an
    // ancestor of the failing run's head.
    let fx = Fixture::new("hist-reg-div");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write("test_break.py", PASSING);
    let h1 = commit_all(&fx, "h1-pass");
    fx.write(
        "test_break.py",
        "def test_breaks():\n    assert 1 + 1 == 2\n# v2\n",
    );
    let _h2 = commit_all(&fx, "h2-pass-side");
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 0, "side verified pass: {}", out.stdout);
    git(&fx, &["checkout", "-q", &h1]);
    fx.write("test_break.py", FAILING);
    let _h3 = commit_all(&fx, "h3-fail-divergent");
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1, "divergent fail: {}", out.stdout);
    let out = fx.ft(&["failures", "last", "--json"]);
    let env = out.json();
    let groups = get(get(&env, "data"), "groups")
        .as_array()
        .unwrap_or_else(|| panic!("groups"));
    assert!(
        groups.iter().all(|g| !get_bool(g, "regression")),
        "divergent verified pass must not regress: {groups:?}"
    );
    fx.cleanup();

    // Unverified ancestor: the only prior pass is a filtered run.
    let fx = Fixture::new("hist-reg-unv");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write("test_break.py", PASSING);
    commit_all(&fx, "h1");
    let out = fx.ft(&["run", "--json", "--", "-k", "test_breaks"]);
    assert_eq!(
        out.exit, 0,
        "filtered pass is a scoped pass: {}",
        out.stdout
    );
    assert!(!get_bool(get(&out.json(), "status"), "verified"));
    fx.write("test_break.py", FAILING);
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1, "broken run: {}", out.stdout);
    let out = fx.ft(&["failures", "last", "--json"]);
    let env = out.json();
    let groups = get(get(&env, "data"), "groups")
        .as_array()
        .unwrap_or_else(|| panic!("groups"));
    assert!(
        groups.iter().all(|g| !get_bool(g, "regression")),
        "unverified ancestor must not regress: {groups:?}"
    );
    fx.cleanup();
}

#[test]
fn gc_prunes_oldest_and_raw_pruned_is_error() {
    let fx = Fixture::new("hist-gc");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write("test_ok.py", "def test_ok():\n    assert True\n");
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 0);
    let r1 = get_str(&out.json(), "run_id").to_owned();
    // An identical second run would replay r1 from the hermetic
    // cache (ADR-034); this test needs a distinct retained run.
    let out = fx.ft(&["run", "--no-cache", "--json"]);
    assert_eq!(out.exit, 0);
    let r2 = get_str(&out.json(), "run_id").to_owned();
    fx.write(
        "test_ok.py",
        "def test_ok():\n    assert False, \"broke\"\n",
    );
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1);
    let r3 = get_str(&out.json(), "run_id").to_owned();

    // Cap at 2 retained runs. Pinned: r2 (last verified baseline)
    // and r3 (latest failing per scope) — r1 must be pruned.
    fx.write("fasttest.toml", "[retention]\nmax_runs = 2\n");
    let out = fx.ft(&["gc", "--json"]);
    assert_eq!(out.exit, 0, "gc: {}", out.stdout);
    let env = out.json();
    let data = get(&env, "data");
    let pruned: Vec<&str> = data["pruned_run_ids"]
        .as_array()
        .unwrap_or_else(|| panic!("pruned_run_ids"))
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    assert!(pruned.contains(&r1.as_str()), "r1 pruned: {pruned:?}");
    assert!(!pruned.contains(&r2.as_str()) && !pruned.contains(&r3.as_str()));

    // Raw read of the pruned run is a raw_pruned error (exit 3),
    // never empty success bytes.
    let out = fx.ft(&["raw", &r1, "--stream", "stdout", "--json"]);
    assert_eq!(out.exit, 3, "raw_pruned exit: {}", out.stdout);
    let env = out.json();
    assert_eq!(get_str(get(&env, "error"), "code"), "raw_pruned");
    assert!(env.get("data").is_none(), "no data payload: {env}");
    // The latest failing run is untouched and still readable.
    let out = fx.ft(&["failures", "last", "--json"]);
    assert_eq!(out.exit, 0, "failures after gc: {}", out.stdout);
    assert_eq!(get_str(&out.json(), "run_id"), r3.as_str());
    fx.cleanup();
}

#[test]
fn failed_first_phases_and_final_full_scope() {
    let fx = run_pytest_fixture("hist-ff");
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(out.exit, 1, "seed failing run: {}", out.stdout);

    let out = fx.ft(&["run", "--strategy", "failed-first", "--json"]);
    assert_eq!(out.exit, 1, "failed-first final verdict: {}", out.stdout);
    let env = out.json();
    assert_eq!(
        env["status"]["scope"]["kind"], "full",
        "final scope full: {env}"
    );
    let phases = env["data"]["strategy"]["phases"]
        .as_array()
        .unwrap_or_else(|| panic!("strategy phases: {env}"));
    let names: Vec<&str> = phases.iter().filter_map(|p| p["phase"].as_str()).collect();
    assert_eq!(
        names,
        vec!["rerun", "affected", "full"],
        "phases: {phases:?}"
    );
    assert!(
        phases[0]["run_id"].as_str().is_some(),
        "rerun phase executed against prior failures: {}",
        phases[0]
    );
    let final_run_id = get_str(&env, "run_id").to_owned();
    assert_eq!(
        phases[2]["run_id"].as_str(),
        Some(final_run_id.as_str()),
        "envelope is the final full phase"
    );

    // Stored history shows the rerun-kind phase run.
    let out = fx.ft(&["history", "--json", "--limit", "10"]);
    assert_eq!(out.exit, 0);
    let entries = get(get(&out.json(), "data"), "entries")
        .as_array()
        .unwrap_or_else(|| panic!("entries"))
        .clone();
    assert!(
        entries.iter().any(|e| e["kind"].as_str() == Some("rerun")),
        "rerun phase stored: {entries:?}"
    );

    // No prior failures: rerun phase skips, final scope still full.
    let fx2 = Fixture::new("hist-ff-clean");
    fx2.write("pyproject.toml", PYPROJECT);
    fx2.write("test_ok.py", "def test_ok():\n    assert True\n");
    let out = fx2.ft(&["run", "--strategy", "failed-first", "--json"]);
    assert_eq!(out.exit, 0, "clean failed-first: {}", out.stdout);
    let env = out.json();
    assert_eq!(env["status"]["scope"]["kind"], "full");
    assert_eq!(
        env["data"]["strategy"]["phases"][0]["skipped"],
        "no_prior_failures"
    );
    assert_eq!(env["status"]["verified"], true);
    fx.cleanup();
    fx2.cleanup();
}

#[test]
fn history_redacts_secret_in_test_params() {
    let fx = Fixture::new("hist-redact");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write(
        "test_tok.py",
        "import pytest\n\n@pytest.mark.parametrize('tok', ['ghp_plantedvalue99'])\ndef test_tok(tok):\n    assert tok == 'x'\n",
    );
    let state = fx.state.to_string_lossy().into_owned();
    let dir: &Path = &fx.dir;
    let out = fx.run(
        &["run", "--state-dir", &state, "--json"],
        dir,
        &[("MY_SECRET_TOKEN", "ghp_plantedvalue99")],
    );
    assert_eq!(out.exit, 1, "seed run: {}", out.stdout);
    let out = fx.run(
        &[
            "history",
            "--state-dir",
            &state,
            "--json",
            "--test",
            "test_tok",
        ],
        dir,
        &[("MY_SECRET_TOKEN", "ghp_plantedvalue99")],
    );
    assert_eq!(out.exit, 0, "history: {}", out.stdout);
    assert!(
        !out.stdout.contains("ghp_plantedvalue99"),
        "secret leaked on history surface: {}",
        out.stdout
    );
    let env = out.json();
    let entries = get(get(&env, "data"), "entries")
        .as_array()
        .unwrap_or_else(|| panic!("entries"));
    assert!(!entries.is_empty(), "history found the test");
    fx.cleanup();
}

/// ADR-034: the hermetic cache is on by default (an unchanged pass
/// replays the stored run), a gitignored input the test reads is part
/// of the key, and `--no-cache` / `FASTTEST_CACHE=0` always re-run.
#[test]
fn hermetic_cache_default_on_keys_ignored_inputs_and_opts_out() {
    let fx = Fixture::new("cache-default");
    fx.write("pyproject.toml", PYPROJECT);
    fx.write(".gitignore", "data.txt\n");
    fx.write("data.txt", "ok\n");
    fx.write(
        "test_data.py",
        "def test_data():\n    assert open('data.txt').read() == 'ok\\n'\n",
    );
    commit_all(&fx, "c1");
    let run_id = |out: &super::common::Out| get_str(&out.json(), "run_id").to_owned();

    let first = fx.ft(&["run", "--json"]);
    assert_eq!(first.exit, 0, "first run: {}", first.stdout);
    let hit = fx.ft(&["run", "--json"]);
    assert_eq!(hit.exit, 0, "cached run: {}", hit.stdout);
    assert_eq!(
        run_id(&hit),
        run_id(&first),
        "unchanged pass replays the stored run"
    );

    let forced = fx.ft(&["run", "--no-cache", "--json"]);
    assert_eq!(forced.exit, 0, "--no-cache: {}", forced.stdout);
    assert_ne!(run_id(&forced), run_id(&first), "--no-cache re-runs");
    let state = fx.state.to_string_lossy().into_owned();
    let off = fx.run(
        &["run", "--state-dir", &state, "--json"],
        &fx.dir,
        &[("FASTTEST_CACHE", "0")],
    );
    assert_eq!(off.exit, 0, "FASTTEST_CACHE=0: {}", off.stdout);
    assert_ne!(run_id(&off), run_id(&first), "FASTTEST_CACHE=0 re-runs");

    // The tracked tree is unchanged; only the gitignored input flips.
    fx.write("data.txt", "broken\n");
    let out = fx.ft(&["run", "--json"]);
    assert_eq!(
        out.exit, 1,
        "gitignored input change must re-run: {}",
        out.stdout
    );
    fx.cleanup();
}
