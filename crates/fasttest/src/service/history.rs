//! History annotation for group views (ADR-011, ARCHITECTURE §8):
//! `new` (fp_stable unseen before this run), `flaky` (any test in
//! the group passes the store flaky rule including the current
//! run), and `regression` (a test in the group fails now and
//! passed in the last verified run on an ancestor tree).
//!
//! Ancestry uses real git: `git merge-base --is-ancestor` between
//! the baseline run's recorded head and the current run's head,
//! run read-only in the workspace root (T1c: no index/filter
//! writes). Equal heads count (dirty-tree edits on the same
//! commit; the different-tree requirement in the store query
//! still excludes the same-tree case).

use std::collections::HashSet;
use std::path::Path;

use fasttest_core::{AmbGroup, RunId, TestId};
use fasttest_store::Store;

use super::ServiceError;

/// True iff `base` is `cur` or an ancestor of `cur` in `root`'s
/// git history. Missing heads or git failures are false (never
/// claim a regression on unknown ancestry).
pub fn git_is_ancestor_or_same(root: &Path, base: Option<&str>, cur: Option<&str>) -> bool {
    let (Some(base), Some(cur)) = (base, cur) else {
        return false;
    };
    if base == cur {
        return true;
    }
    std::process::Command::new("git")
        .args(["merge-base", "--is-ancestor", base, cur])
        .current_dir(root)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Whether `test` is flaky at `run_id`: the store rule over
/// observations up to and including that run. Run-scoping keeps
/// annotations of a stored run stable no matter what later runs
/// do (foreground annotation and detached reconstruction agree).
pub fn is_flaky_test_at(
    store: &Store,
    test: &TestId,
    run_id: &RunId,
) -> Result<bool, ServiceError> {
    let Some(tid) = store.test_id_of(test)? else {
        return Ok(false);
    };
    let Some(row) = store.run_row(run_id)? else {
        return Ok(false);
    };
    let obs: Vec<fasttest_store::Obs> = store
        .observations(tid)?
        .into_iter()
        .filter(|o| {
            o.started_at < row.started_at
                || (o.started_at == row.started_at && o.run_id.as_str() <= run_id.as_str())
        })
        .collect();
    Ok(fasttest_store::flaky_stats(&obs).is_flaky)
}

/// Whether `test` regressed at `run_id`: it fails in that run and
/// passed in the last verified ancestor run (store query with
/// the git ancestry predicate).
pub fn is_regression_test(
    store: &Store,
    root: &Path,
    run_id: &RunId,
    test: &TestId,
) -> Result<bool, ServiceError> {
    let Some(tid) = store.test_id_of(test)? else {
        return Ok(false);
    };
    let Some(obs) = store.observation_in_run(tid, run_id)? else {
        return Ok(false);
    };
    if fasttest_store::outcome_polarity(obs.outcome) != Some(false) {
        return Ok(false);
    }
    let predicate =
        |base: Option<&str>, cur: Option<&str>| git_is_ancestor_or_same(root, base, cur);
    Ok(store.passed_in_verified_ancestor(tid, run_id, &predicate)?)
}

/// `new` annotation (ADR-011, VAL-DISTILL-006): the group's
/// `fp_stable` appears in no run started before `run_id`. The single
/// definition behind the summary, `failures` and `detail` surfaces —
/// a surface that negates this itself is how the flag got inverted.
pub fn is_new_group(store: &Store, run_id: &RunId, fp_stable: &str) -> Result<bool, ServiceError> {
    Ok(!store.seen_fp_stable_before(fp_stable, run_id)?)
}

/// Annotate every group in place: `is_new`, `is_flaky`,
/// `is_regression` from the store (the current run must already
/// be persisted `done` for its observations to count).
pub fn annotate_groups(
    store: &Store,
    root: &Path,
    run_id: &RunId,
    groups: &mut [AmbGroup],
) -> Result<(), ServiceError> {
    if groups.is_empty() {
        return Ok(());
    }
    let mut flaky_cache: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    let mut reg_cache: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    let mut fp_cache: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    for group in groups.iter_mut() {
        let fp_stable = group.group.fp_stable.as_str().to_owned();
        group.is_new = if let Some(&v) = fp_cache.get(&fp_stable) {
            v
        } else {
            let v = is_new_group(store, run_id, &fp_stable)?;
            fp_cache.insert(fp_stable, v);
            v
        };
        // Distinct tests attached to this group.
        let mut tests: Vec<(String, TestId)> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut collect = |t: &TestId| {
            let key = format!(
                "{}|{}|{}|{}|{}",
                serde_json::to_string(&t.ecosystem).unwrap_or_default(),
                t.file,
                t.suite.join("\0"),
                t.name,
                t.params
            );
            if seen.insert(key.clone()) {
                tests.push((key, t.clone()));
            }
        };
        for occ in &group.occurrences {
            if let Some(t) = &occ.test {
                collect(t);
            }
        }
        if let Some(t) = &group.group.representative.test {
            collect(t);
        }
        group.is_flaky = false;
        group.is_regression = false;
        for (key, test) in &tests {
            let flaky = if let Some(&v) = flaky_cache.get(key) {
                v
            } else {
                let v = is_flaky_test_at(store, test, run_id)?;
                flaky_cache.insert(key.clone(), v);
                v
            };
            if flaky {
                group.is_flaky = true;
            }
            if !group.is_regression {
                let reg = if let Some(&v) = reg_cache.get(key) {
                    v
                } else {
                    let v = is_regression_test(store, root, run_id, test)?;
                    reg_cache.insert(key.clone(), v);
                    v
                };
                if reg {
                    group.is_regression = true;
                }
            }
        }
    }
    Ok(())
}
