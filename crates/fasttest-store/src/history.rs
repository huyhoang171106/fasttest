//! History intelligence and retention (ADR-011, ARCHITECTURE §8,
//! VAL-HIST-001..008).
//!
//! Flaky (deterministic, recomputed from stored rows):
//! - Eligible observations are collapsed per (run, test) — the
//!   highest attempt wins — from `done` runs whose outcome is
//!   outcome-bearing (`passed|failed|errored|timeout`). Running,
//!   abandoned and non-outcome-bearing rows are ineligible.
//! - A test is flaky when outcomes disagree at the same
//!   (`tree_hash`, `env_fp`), or a rerun flips its parent's outcome
//!   at the same tree. Cross-tree disagreement alone is not flaky.
//! - A *counted flip* is a polarity change between consecutive
//!   eligible observations at the same tree with the same env (or
//!   a rerun of the previous run, whose env may legitimately
//!   differ). `flaky_score` is an EWMA (alpha 0.1, seeded 0) over
//!   the counted-flip indicators of the last 50 eligible
//!   observations. `test_stats.flips` counts counted flips over
//!   all present observations plus any folded base (see folding).
//!
//! Regression: a test regresses only when it passed in a verified
//! `done` run at a different tree whose git head is an ancestor
//! (or the same commit, for dirty trees) of the current run's
//! head. The ancestry predicate is injected so this layer stays
//! deterministic and git-free; the service supplies the real
//! `git merge-base --is-ancestor` check.
//!
//! Retention/GC: caps are `max_runs` retained runs or
//! `max_raw_bytes` retained raw bytes, whichever hits first,
//! pruning oldest unpinned first. Pinned runs (active leases,
//! baselines = last verified per `scope_key`, latest failing per
//! `scope_key`, and still-running runs) are never pruned; when
//! pinned runs alone exceed a cap, nothing pinned is deleted and
//! the report flags `pinned_exceeds_budget`. Pruning renames
//! `runs/<id>` to `.trash/<id>` under the `gc.lock` file lock,
//! marks `raw_pruned=1`, then deletes; leftovers in `.trash` from
//! an interrupted GC are resumed (marked + deleted) on the next
//! run. Results older than the newest `results_runs` runs fold
//! into `test_stats` (cumulative counters preserved via the
//! folded-base accounting in `stats_base`/`write_test_stats`).

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use fasttest_core::{Outcome, RunId, TestId};
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::Result;
use crate::store::RunRow;

/// EWMA window: at most the last 50 eligible observations.
pub const FLAKY_WINDOW: usize = 50;
/// EWMA smoothing factor for flip indicators and durations.
pub const FLAKY_ALPHA: f64 = 0.1;

/// One collapsed per-(run, test) observation with its run context.
#[derive(Debug, Clone, PartialEq)]
pub struct Obs {
    /// Owning run.
    pub run_id: RunId,
    /// Run start epoch-ms.
    pub started_at: i64,
    /// Observed outcome.
    pub outcome: Outcome,
    /// Duration ms when reported.
    pub duration_ms: Option<i64>,
    /// Content tree hash, when computed.
    pub tree_hash: Option<String>,
    /// Environment fingerprint.
    pub env_fp: String,
    /// Command kind (`run`/`verify`/`rerun`/…).
    pub kind: String,
    /// Parent run for reruns.
    pub parent_run_id: Option<RunId>,
    /// V1 verified flag of the run.
    pub verified: bool,
    /// Git head at run time.
    pub git_head: Option<String>,
}

/// Flaky summary for one test, recomputed from its observations.
#[derive(Debug, Clone, PartialEq)]
pub struct FlakyStats {
    /// Detection rule fired (same-tree disagreement or rerun-flip).
    pub is_flaky: bool,
    /// Counted flips inside the EWMA window.
    pub flips_window: i64,
    /// Window size (eligible observations scored, ≤ 50).
    pub window: usize,
    /// EWMA flip score in `[0, 1]`.
    pub flaky_score: f64,
    /// Counted flips over all eligible observations present.
    pub flips_total: i64,
    /// Eligible observations present.
    pub eligible: usize,
    /// Passed among eligible.
    pub passed: usize,
    /// Failed/errored/timeout among eligible.
    pub failed: usize,
}

/// One `test_stats` row, typed.
#[derive(Debug, Clone, PartialEq)]
pub struct TestStatsRow {
    /// Cumulative result rows (including folded).
    pub runs: i64,
    /// Cumulative failed/errored rows (including folded).
    pub fails: i64,
    /// Cumulative counted flips (including folded base).
    pub flips: i64,
    /// Last observed outcome string.
    pub last_outcome: Option<String>,
    /// Last run id.
    pub last_run_id: Option<String>,
    /// EWMA duration ms over the scored window.
    pub ewma_duration_ms: Option<f64>,
    /// EWMA flaky score over the scored window.
    pub flaky_score: Option<f64>,
}

/// One history entry for a single test (newest-first queries).
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryEntry {
    /// Run the outcome was observed in.
    pub run_id: RunId,
    /// Run start epoch-ms.
    pub started_at: i64,
    /// Observed outcome.
    pub outcome: Outcome,
    /// Duration ms when reported.
    pub duration_ms: Option<i64>,
    /// Tree hash of the run.
    pub tree_hash: Option<String>,
    /// Env fingerprint of the run.
    pub env_fp: String,
    /// Git head of the run.
    pub git_head: Option<String>,
    /// Verified flag of the run.
    pub verified: bool,
    /// Command kind of the run.
    pub kind: String,
}

/// One history entry for a failure group.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupHistoryEntry {
    /// Owning run.
    pub run_id: RunId,
    /// Run start epoch-ms.
    pub started_at: i64,
    /// Strict fingerprint (full).
    pub fp_strict: String,
    /// Stable fingerprint (full).
    pub fp_stable: String,
    /// Occurrence count.
    pub count: i64,
    /// Diagnostic origin.
    pub origin: String,
    /// Diagnostic kind.
    pub kind: String,
}

/// A flaky test with its identity and score.
#[derive(Debug, Clone, PartialEq)]
pub struct FlakyEntry {
    /// Numeric test id.
    pub test_id: i64,
    /// Canonical test identity.
    pub test: TestId,
    /// Score summary.
    pub stats: FlakyStats,
    /// First eligible run.
    pub first_seen_run: Option<RunId>,
    /// Last eligible run.
    pub last_seen_run: Option<RunId>,
}

/// Retention configuration (CONTRACTS §4 `[retention]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetentionConfig {
    /// Retained-run cap.
    pub max_runs: usize,
    /// Retained-raw-bytes cap.
    pub max_raw_bytes: u64,
    /// Results folding threshold (newest N runs keep result rows).
    pub results_runs: usize,
}

/// Outcome of one GC pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcReport {
    /// Runs pruned by this pass, oldest first.
    pub pruned_runs: Vec<RunId>,
    /// Raw bytes freed by pruning (effective sizes).
    pub pruned_bytes: i64,
    /// Expired leases deleted.
    pub leases_pruned: usize,
    /// Pinned runs observed.
    pub pinned_runs: usize,
    /// Pinned runs alone exceed a cap (nothing pinned deleted).
    pub pinned_exceeds_budget: bool,
    /// Result rows folded into `test_stats`.
    pub folded_results: usize,
    /// `.trash` leftovers resumed from an interrupted GC.
    pub trash_resumed: usize,
    /// Runs still retained after the pass.
    pub runs_retained: usize,
    /// Raw bytes still retained after the pass.
    pub raw_bytes_retained: i64,
}

/// Outcome-bearing eligibility for history scoring.
pub fn outcome_eligible(outcome: Outcome) -> bool {
    matches!(
        outcome,
        Outcome::Passed | Outcome::Failed | Outcome::Errored | Outcome::Timeout
    )
}

/// Polarity: `Some(true)` pass, `Some(false)` fail-ish, `None` other.
pub fn outcome_polarity(outcome: Outcome) -> Option<bool> {
    match outcome {
        Outcome::Passed => Some(true),
        Outcome::Failed | Outcome::Errored | Outcome::Timeout => Some(false),
        _ => None,
    }
}

/// Whether the transition `prev -> cur` (consecutive eligible
/// observations) is a counted flip: polarity changed at the same
/// tree, with the same env — or `cur` is a rerun of `prev`
/// (same tree; env may differ).
pub fn counted_flip(prev: &Obs, cur: &Obs) -> bool {
    let (Some(a), Some(b)) = (
        outcome_polarity(prev.outcome),
        outcome_polarity(cur.outcome),
    ) else {
        return false;
    };
    if a == b {
        return false;
    }
    match (&prev.tree_hash, &cur.tree_hash) {
        (Some(t1), Some(t2)) if t1 == t2 => {}
        _ => return false,
    }
    prev.env_fp == cur.env_fp || cur.parent_run_id.as_ref() == Some(&prev.run_id)
}

/// Recompute the flaky summary from chronological observations
/// (any input order is normalized by (started_at, run_id)).
pub fn flaky_stats(observations: &[Obs]) -> FlakyStats {
    let mut obs: Vec<&Obs> = observations
        .iter()
        .filter(|o| outcome_eligible(o.outcome))
        .collect();
    obs.sort_by(|a, b| {
        a.started_at
            .cmp(&b.started_at)
            .then_with(|| a.run_id.as_str().cmp(b.run_id.as_str()))
    });
    let passed = obs.iter().filter(|o| o.outcome == Outcome::Passed).count();
    let failed = obs.len() - passed;
    // Detection: same-(tree, env) disagreement anywhere, or a
    // rerun flipping its parent's outcome at the same tree.
    let mut groups: BTreeMap<(String, String), (bool, bool)> = BTreeMap::new();
    let mut by_run: BTreeMap<&str, &Obs> = BTreeMap::new();
    for o in &obs {
        by_run.insert(o.run_id.as_str(), o);
        if let Some(tree) = &o.tree_hash {
            let entry = groups.entry((tree.clone(), o.env_fp.clone())).or_default();
            match outcome_polarity(o.outcome) {
                Some(true) => entry.0 = true,
                Some(false) => entry.1 = true,
                None => {}
            }
        }
    }
    let mut is_flaky = groups.values().any(|(p, f)| *p && *f);
    if !is_flaky {
        for o in &obs {
            let Some(parent_id) = &o.parent_run_id else {
                continue;
            };
            let Some(parent) = by_run.get(parent_id.as_str()) else {
                continue;
            };
            if o.kind == "rerun"
                && matches!((&parent.tree_hash, &o.tree_hash), (Some(a), Some(b)) if a == b)
                && outcome_polarity(parent.outcome) != outcome_polarity(o.outcome)
                && outcome_polarity(o.outcome).is_some()
            {
                is_flaky = true;
                break;
            }
        }
    }
    let mut flips_total: i64 = 0;
    for pair in obs.windows(2) {
        if counted_flip(pair[0], pair[1]) {
            flips_total += 1;
        }
    }
    let start = obs.len().saturating_sub(FLAKY_WINDOW);
    let window_obs = &obs[start..];
    let mut score = 0.0f64;
    let mut flips_window: i64 = 0;
    for (i, o) in window_obs.iter().enumerate() {
        let ind = if i > 0 && counted_flip(window_obs[i - 1], o) {
            1.0
        } else {
            0.0
        };
        flips_window += ind as i64;
        score += FLAKY_ALPHA * (ind - score);
    }
    FlakyStats {
        is_flaky,
        flips_window,
        window: window_obs.len(),
        flaky_score: score,
        flips_total,
        eligible: obs.len(),
        passed,
        failed,
    }
}

/// Present-tense aggregates for one test from current DB rows:
/// raw row counts (all outcomes, matching the pre-P6 row-count
/// semantics) plus done-run eligible scoring inputs.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PresentStats {
    pub(crate) runs_rows: i64,
    pub(crate) fails_rows: i64,
    pub(crate) flips_total: i64,
    pub(crate) last_outcome: Option<String>,
    pub(crate) last_run_id: Option<String>,
    pub(crate) ewma_duration_ms: Option<f64>,
    pub(crate) flaky_score: f64,
    pub(crate) eligible: usize,
}

const OBS_COLS: &str = "runs.id, runs.started_at, r.outcome, r.duration_ms, runs.tree_hash, \
    runs.env_fp, runs.kind, runs.parent_run_id, runs.verified, runs.git_head, runs.status, r.attempt";

fn parse_obs_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Obs> {
    let outcome_s: String = row.get(2)?;
    let outcome: Outcome = serde_json::from_str(&format!("{outcome_s:?}")).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(Obs {
        run_id: RunId::new(row.get::<_, String>(0)?),
        started_at: row.get(1)?,
        outcome,
        duration_ms: row.get(3)?,
        tree_hash: row.get(4)?,
        env_fp: row.get(5)?,
        kind: row.get(6)?,
        parent_run_id: row.get::<_, Option<String>>(7)?.map(RunId::new),
        verified: row.get::<_, i64>(8)? != 0,
        git_head: row.get(9)?,
    })
}

/// Load collapsed observations for one test from `conn`: rows
/// ordered by (started_at, run id, attempt), keeping the highest
/// attempt per run. `done_only` filters to `done` runs.
pub(crate) fn load_obs(conn: &Connection, test_id: i64, done_only: bool) -> Result<Vec<Obs>> {
    let sql = format!(
        "SELECT {OBS_COLS} FROM results r JOIN runs ON runs.id = r.run_id \
         WHERE r.test_id = ?1 {done} ORDER BY runs.started_at ASC, runs.id ASC, r.attempt ASC",
        done = if done_only {
            "AND runs.status = 'done'"
        } else {
            ""
        }
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![test_id], parse_obs_row)?;
    let mut out: Vec<Obs> = Vec::new();
    for row in rows {
        let obs = row?;
        match out.last_mut() {
            Some(last) if last.run_id == obs.run_id => *last = obs,
            _ => out.push(obs),
        }
    }
    Ok(out)
}

/// All result-row aggregates for one test (rows, not collapsed).
pub(crate) fn present_stats(conn: &Connection, test_id: i64) -> Result<PresentStats> {
    present_stats_ex(conn, test_id, None)
}

/// `present_stats` optionally excluding one run's rows (the
/// completion-time refresh snapshots its folded base before the
/// just-completed run joins the done set).
pub(crate) fn present_stats_ex(
    conn: &Connection,
    test_id: i64,
    exclude_run: Option<&str>,
) -> Result<PresentStats> {
    // Row counts and last-* are done-only too, matching the
    // eligible scoring set: a still-running run's recorded rows
    // join `test_stats` only when the run completes (see
    // `refresh_test_stats_at_completion`).
    let (runs_rows, fails_rows): (i64, i64) = match exclude_run {
        None => conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(CASE WHEN r.outcome IN ('failed','errored') \
             THEN 1 ELSE 0 END), 0) FROM results r JOIN runs ON runs.id = r.run_id \
             WHERE r.test_id = ?1 AND runs.status = 'done'",
            params![test_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?,
        Some(run_id) => conn.query_row(
            "SELECT COUNT(*), COALESCE(SUM(CASE WHEN r.outcome IN ('failed','errored') \
             THEN 1 ELSE 0 END), 0) FROM results r JOIN runs ON runs.id = r.run_id \
             WHERE r.test_id = ?1 AND runs.status = 'done' AND r.run_id != ?2",
            params![test_id, run_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?,
    };
    let last: Option<(String, String)> = match exclude_run {
        None => conn
            .query_row(
                "SELECT r.outcome, r.run_id FROM results r JOIN runs ON runs.id = r.run_id \
                 WHERE r.test_id = ?1 AND runs.status = 'done' \
                 ORDER BY runs.started_at DESC, runs.id DESC, r.attempt DESC LIMIT 1",
                params![test_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?,
        Some(run_id) => conn
            .query_row(
                "SELECT r.outcome, r.run_id FROM results r JOIN runs ON runs.id = r.run_id \
                 WHERE r.test_id = ?1 AND runs.status = 'done' AND r.run_id != ?2 \
                 ORDER BY runs.started_at DESC, runs.id DESC, r.attempt DESC LIMIT 1",
                params![test_id, run_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?,
    };
    let mut obs = load_obs(conn, test_id, true)?;
    if let Some(run_id) = exclude_run {
        obs.retain(|o| o.run_id.as_str() != run_id);
    }
    let stats = flaky_stats(&obs);
    // EWMA duration over eligible observations that reported one.
    let mut ewma: Option<f64> = None;
    let mut durations: Vec<f64> = obs
        .iter()
        .filter(|o| outcome_eligible(o.outcome))
        .filter_map(|o| o.duration_ms.map(|d| d as f64))
        .collect();
    if durations.len() > FLAKY_WINDOW {
        durations.drain(..durations.len() - FLAKY_WINDOW);
    }
    for d in durations {
        ewma = Some(match ewma {
            None => d,
            Some(s) => s + FLAKY_ALPHA * (d - s),
        });
    }
    Ok(PresentStats {
        runs_rows,
        fails_rows,
        flips_total: stats.flips_total,
        last_outcome: last.as_ref().map(|(o, _)| o.clone()),
        last_run_id: last.map(|(_, r)| r),
        ewma_duration_ms: ewma,
        flaky_score: stats.flaky_score,
        eligible: stats.eligible,
    })
}

/// Folded base for one test: stored cumulative counters minus
/// what the currently-present rows recompute to. After folding
/// deletes old result rows, this base keeps `test_stats`
/// cumulative across later refreshes (see module docs).
pub(crate) fn stats_base(conn: &Connection, test_id: i64) -> Result<(i64, i64, i64)> {
    stats_base_ex(conn, test_id, None)
}

/// `stats_base` against present rows excluding one run.
pub(crate) fn stats_base_ex(
    conn: &Connection,
    test_id: i64,
    exclude_run: Option<&str>,
) -> Result<(i64, i64, i64)> {
    let stored: Option<(Option<i64>, Option<i64>, Option<i64>)> = conn
        .query_row(
            "SELECT runs, fails, flips FROM test_stats WHERE test_id = ?1",
            params![test_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((runs, fails, flips)) = stored else {
        return Ok((0, 0, 0));
    };
    let present = present_stats_ex(conn, test_id, exclude_run)?;
    Ok((
        (runs.unwrap_or(0) - present.runs_rows).max(0),
        (fails.unwrap_or(0) - present.fails_rows).max(0),
        (flips.unwrap_or(0) - present.flips_total).max(0),
    ))
}

/// Write cumulative stats = base + present. EWMA/flaky keep the
/// stored values when no eligible observations remain present.
pub(crate) fn write_test_stats(
    conn: &Connection,
    test_id: i64,
    base: (i64, i64, i64),
    present: &PresentStats,
) -> Result<()> {
    let stored: Option<(Option<f64>, Option<f64>)> = conn
        .query_row(
            "SELECT ewma_duration_ms, flaky_score FROM test_stats WHERE test_id = ?1",
            params![test_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (stored_ewma, stored_score) = stored.unwrap_or((None, None));
    let ewma = present.ewma_duration_ms.or(stored_ewma);
    let score = if present.eligible > 0 {
        Some(present.flaky_score)
    } else {
        stored_score
    };
    conn.execute(
        "INSERT INTO test_stats(test_id, runs, fails, flips, last_outcome, last_run_id, \
         ewma_duration_ms, flaky_score) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
         ON CONFLICT(test_id) DO UPDATE SET runs = excluded.runs, fails = excluded.fails, \
         flips = excluded.flips, last_outcome = excluded.last_outcome, \
         last_run_id = excluded.last_run_id, ewma_duration_ms = excluded.ewma_duration_ms, \
         flaky_score = excluded.flaky_score",
        params![
            test_id,
            base.0 + present.runs_rows,
            base.1 + present.fails_rows,
            base.2 + present.flips_total,
            present.last_outcome,
            present.last_run_id,
            ewma,
            score,
        ],
    )?;
    Ok(())
}

impl crate::Store {
    /// Collapsed observations for one test from `done` runs,
    /// chronological.
    pub fn observations(&self, test_id: i64) -> Result<Vec<Obs>> {
        let conn = self.lock()?;
        load_obs(&conn, test_id, true)
    }

    /// All test identities with numeric ids, ordered by id.
    pub fn all_tests(&self) -> Result<Vec<(i64, TestId)>> {
        let conn = self.lock()?;
        let mut stmt =
            conn.prepare("SELECT id, ecosystem, file, suite, name, params FROM tests ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            let ecosystem_s: String = r.get(1)?;
            let ecosystem: fasttest_core::Ecosystem =
                serde_json::from_str(&format!("{ecosystem_s:?}")).map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        1,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?;
            let suite_s: String = r.get(3)?;
            let suite: Vec<String> = serde_json::from_str(&suite_s).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    3,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?;
            Ok((
                r.get::<_, i64>(0)?,
                TestId {
                    ecosystem,
                    file: r.get(2)?,
                    suite,
                    name: r.get(4)?,
                    params: r.get(5)?,
                },
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Numeric id for a canonical test identity, when recorded.
    pub fn test_id_of(&self, test: &TestId) -> Result<Option<i64>> {
        let conn = self.lock()?;
        let ecosystem = serde_json::to_string(&test.ecosystem)
            .map(|s| s.trim_matches('"').to_owned())
            .unwrap_or_default();
        let suite_json = serde_json::to_string(&test.suite)?;
        let id: Option<i64> = conn
            .query_row(
                "SELECT id FROM tests WHERE ecosystem = ?1 AND file = ?2 AND suite = ?3 \
                 AND name = ?4 AND params = ?5",
                params![ecosystem, test.file, suite_json, test.name, test.params],
                |r| r.get(0),
            )
            .optional()?;
        Ok(id)
    }

    /// Flaky summary for one test, recomputed from stored rows.
    pub fn flaky_stats_for(&self, test_id: i64) -> Result<FlakyStats> {
        Ok(flaky_stats(&self.observations(test_id)?))
    }

    /// All tests passing the flaky detection rule, sorted by
    /// window flips descending then test id ascending (the
    /// service re-sorts by label for display).
    pub fn flaky_tests(&self) -> Result<Vec<FlakyEntry>> {
        let mut out = Vec::new();
        for (test_id, test) in self.all_tests()? {
            let obs = self.observations(test_id)?;
            let stats = flaky_stats(&obs);
            if !stats.is_flaky {
                continue;
            }
            let eligible: Vec<&Obs> = obs.iter().filter(|o| outcome_eligible(o.outcome)).collect();
            out.push(FlakyEntry {
                test_id,
                test,
                stats,
                first_seen_run: eligible.first().map(|o| o.run_id.clone()),
                last_seen_run: eligible.last().map(|o| o.run_id.clone()),
            });
        }
        out.sort_by(|a, b| {
            b.stats
                .flips_window
                .cmp(&a.stats.flips_window)
                .then_with(|| a.test_id.cmp(&b.test_id))
        });
        Ok(out)
    }

    /// Newest-first history for one test (done runs, collapsed),
    /// at most `limit` entries.
    pub fn test_history(&self, test_id: i64, limit: usize) -> Result<Vec<HistoryEntry>> {
        let mut obs = self.observations(test_id)?;
        obs.reverse();
        Ok(obs
            .into_iter()
            .take(limit)
            .map(|o| HistoryEntry {
                run_id: o.run_id,
                started_at: o.started_at,
                outcome: o.outcome,
                duration_ms: o.duration_ms,
                tree_hash: o.tree_hash,
                env_fp: o.env_fp,
                git_head: o.git_head,
                verified: o.verified,
                kind: o.kind,
            })
            .collect())
    }

    /// History for groups whose `fp_strict` or `fp_stable` starts
    /// with `fp_prefix` (case-insensitive), newest first.
    pub fn group_history(&self, fp_prefix: &str, limit: usize) -> Result<Vec<GroupHistoryEntry>> {
        let needle = fp_prefix.to_ascii_lowercase();
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT groups.run_id, runs.started_at, groups.fp_strict, groups.fp_stable, \
             groups.count, groups.origin, groups.kind \
             FROM groups JOIN runs ON runs.id = groups.run_id \
             WHERE substr(lower(groups.fp_strict), 1, ?1) = ?2 \
                OR substr(lower(groups.fp_stable), 1, ?1) = ?2 \
             ORDER BY runs.started_at DESC, runs.id DESC, groups.rank ASC LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![
                i64::try_from(needle.len()).unwrap_or(i64::MAX),
                needle,
                i64::try_from(limit).unwrap_or(i64::MAX),
            ],
            |r| {
                Ok(GroupHistoryEntry {
                    run_id: RunId::new(r.get::<_, String>(0)?),
                    started_at: r.get(1)?,
                    fp_strict: r.get(2)?,
                    fp_stable: r.get(3)?,
                    count: r.get(4)?,
                    origin: r.get(5)?,
                    kind: r.get(6)?,
                })
            },
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Most recent runs (any status), newest first.
    pub fn recent_runs(&self, limit: usize) -> Result<Vec<RunRow>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(&format!(
            "SELECT {} FROM runs ORDER BY started_at DESC, id DESC LIMIT ?1",
            crate::store::run_cols()
        ))?;
        let rows = stmt.query_map(
            params![i64::try_from(limit).unwrap_or(i64::MAX)],
            crate::store::parse_run_row_pub,
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// History depth: number of done runs in the store.
    pub fn history_depth(&self) -> Result<i64> {
        let conn = self.lock()?;
        Ok(
            conn.query_row("SELECT COUNT(*) FROM runs WHERE status = 'done'", [], |r| {
                r.get(0)
            })?,
        )
    }

    /// True when any test's cumulative `test_stats.runs` exceeds
    /// its present result rows (folding has happened).
    pub fn has_folded_results(&self) -> Result<bool> {
        let conn = self.lock()?;
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM test_stats ts \
             WHERE COALESCE(ts.runs, 0) > (SELECT COUNT(*) FROM results r \
             JOIN runs ON runs.id = r.run_id \
             WHERE r.test_id = ts.test_id AND runs.status = 'done'))",
            [],
            |r| r.get::<_, bool>(0),
        )?)
    }

    /// One `test_stats` row by numeric test id.
    pub fn test_stats_row(&self, test_id: i64) -> Result<Option<TestStatsRow>> {
        let conn = self.lock()?;
        let row = conn
            .query_row(
                "SELECT runs, fails, flips, last_outcome, last_run_id, ewma_duration_ms, \
                 flaky_score FROM test_stats WHERE test_id = ?1",
                params![test_id],
                |r| {
                    Ok(TestStatsRow {
                        runs: r.get::<_, Option<i64>>(0)?.unwrap_or(0),
                        fails: r.get::<_, Option<i64>>(1)?.unwrap_or(0),
                        flips: r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                        last_outcome: r.get(3)?,
                        last_run_id: r.get(4)?,
                        ewma_duration_ms: r.get(5)?,
                        flaky_score: r.get(6)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    /// Whether `fp_stable` appears in any run started before
    /// `current` (the `new` annotation).
    pub fn seen_fp_stable_before(&self, fp_stable: &str, current: &RunId) -> Result<bool> {
        let cur_started: Option<i64> = {
            let conn = self.lock()?;
            conn.query_row(
                "SELECT started_at FROM runs WHERE id = ?1",
                params![current.as_str()],
                |r| r.get(0),
            )
            .optional()?
        };
        let Some(started) = cur_started else {
            return Ok(false);
        };
        let conn = self.lock()?;
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM groups JOIN runs ON runs.id = groups.run_id \
             WHERE groups.fp_stable = ?1 AND runs.id != ?2 \
             AND (runs.started_at < ?3 OR (runs.started_at = ?3 AND runs.id < ?2)))",
            params![fp_stable, current.as_str(), started],
            |r| r.get::<_, bool>(0),
        )?)
    }

    /// The collapsed observation of `test_id` in `run_id`, when any.
    pub fn observation_in_run(&self, test_id: i64, run_id: &RunId) -> Result<Option<Obs>> {
        let mut obs: Vec<Obs> = self
            .observations(test_id)?
            .into_iter()
            .filter(|o| &o.run_id == run_id)
            .collect();
        Ok(if obs.is_empty() {
            None
        } else {
            Some(obs.remove(0))
        })
    }

    /// Regression core (VAL-HIST-004): true iff `test_id` passed
    /// in some verified `done` run before `current` at a different
    /// tree whose git head satisfies `is_ancestor(base_head,
    /// current_head)`. The most recent such pass wins; divergent
    /// or unverified passes never count.
    pub fn passed_in_verified_ancestor(
        &self,
        test_id: i64,
        current: &RunId,
        is_ancestor: &dyn Fn(Option<&str>, Option<&str>) -> bool,
    ) -> Result<bool> {
        let (cur_started, cur_tree, cur_head): (i64, Option<String>, Option<String>) = {
            let conn = self.lock()?;
            conn.query_row(
                "SELECT started_at, tree_hash, git_head FROM runs WHERE id = ?1",
                params![current.as_str()],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| crate::StoreError::RunNotFound {
                reference: current.as_str().to_owned(),
            })?
        };
        let Some(cur_tree_ref) = cur_tree.as_deref() else {
            return Ok(false);
        };
        // Last verified ancestor run wins: scan newest-first and
        // answer from the first run that is verified, at a
        // different tree, and on an ancestor head. An older pass
        // superseded by a newer ancestor failure does not count.
        let mut obs = self.observations(test_id)?;
        obs.reverse();
        for o in &obs {
            if o.run_id == *current
                || !o.verified
                || o.started_at > cur_started
                || (o.started_at == cur_started && o.run_id.as_str() >= current.as_str())
            {
                continue;
            }
            match &o.tree_hash {
                Some(t) if t != cur_tree_ref => {}
                _ => continue,
            }
            if is_ancestor(o.git_head.as_deref(), cur_head.as_deref()) {
                return Ok(o.outcome == Outcome::Passed);
            }
        }
        Ok(false)
    }

    /// Retention GC (ADR-011): see module docs. Takes the
    /// exclusive `gc.lock` file lock for the whole pass.
    pub fn run_gc(&self, cfg: &RetentionConfig, now_ms: i64) -> Result<GcReport> {
        self.ensure_writable()?;
        let _lock = acquire_gc_lock(self.dir())?;
        // Resume interrupted pruning first: anything already in
        // .trash was renamed aside; mark its row (if the crash
        // beat the UPDATE) and finish the delete.
        let mut trash_resumed = 0usize;
        let trash_dir = self.dir().join(".trash");
        if let Ok(entries) = std::fs::read_dir(&trash_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let id = entry.file_name().to_string_lossy().into_owned();
                {
                    let conn = self.lock()?;
                    conn.execute("UPDATE runs SET raw_pruned = 1 WHERE id = ?1", params![id])?;
                }
                std::fs::remove_dir_all(&path)?;
                trash_resumed += 1;
            }
        }
        let leases_pruned = self.prune_expired_leases(now_ms)?;
        // Retained set, oldest first.
        let mut retained: Vec<RunRow> = {
            let conn = self.lock()?;
            let mut stmt = conn.prepare(&format!(
                "SELECT {} FROM runs WHERE raw_pruned = 0 \
                 ORDER BY started_at ASC, id ASC",
                crate::store::run_cols()
            ))?;
            let rows = stmt.query_map([], crate::store::parse_run_row_pub)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            out
        };
        let pinned = self.pinned_runs(now_ms)?;
        let pinned_set: HashSet<&str> = pinned.iter().map(|r| r.as_str()).collect();
        let mut retained_raw: i64 = retained.iter().map(|r| self.effective_raw_bytes(r)).sum();
        let mut pruned_runs: Vec<RunId> = Vec::new();
        let mut pruned_bytes: i64 = 0;
        while retained.len() > cfg.max_runs
            || retained_raw > i64::try_from(cfg.max_raw_bytes).unwrap_or(i64::MAX)
        {
            let Some(pos) = retained
                .iter()
                .position(|r| !pinned_set.contains(r.id.as_str()))
            else {
                break;
            };
            let row = retained.remove(pos);
            let eff = self.effective_raw_bytes(&row);
            self.prune_run(&row.id)?;
            pruned_bytes += eff;
            retained_raw -= eff;
            pruned_runs.push(row.id.clone());
        }
        // Raw bytes retained after pruning (recompute: effective
        // sizes do not change, but rows removed above already
        // subtracted; pinned survivors keep theirs).
        let raw_bytes_retained = retained_raw.max(0);
        let pinned_exceeds_budget = retained.len() > cfg.max_runs
            || raw_bytes_retained > i64::try_from(cfg.max_raw_bytes).unwrap_or(i64::MAX);
        // Fold results older than the newest `results_runs` runs
        // into test_stats (counters already cumulative there; the
        // folded base in later refreshes preserves them).
        let folded_results = self.fold_results(cfg.results_runs)?;
        Ok(GcReport {
            pruned_runs,
            pruned_bytes,
            leases_pruned,
            pinned_runs: pinned.len(),
            pinned_exceeds_budget,
            folded_results,
            trash_resumed,
            runs_retained: retained.len(),
            raw_bytes_retained,
        })
    }

    /// Effective retained raw size: the recorded column, or the
    /// on-disk stdout+stderr size when larger (seeded fixtures
    /// may set either).
    fn effective_raw_bytes(&self, row: &RunRow) -> i64 {
        let col = row.raw_bytes.unwrap_or(0);
        let run_dir = self.dir().join("runs").join(row.id.as_str());
        let disk = ["stdout", "stderr"]
            .iter()
            .map(|f| {
                std::fs::metadata(run_dir.join(f))
                    .map(|m| m.len())
                    .unwrap_or(0)
            })
            .sum::<u64>();
        let disk_i = i64::try_from(disk).unwrap_or(i64::MAX);
        col.max(disk_i)
    }

    /// Pinned run ids: active leases, last verified per
    /// `scope_key` (baselines), latest failing per `scope_key`,
    /// and still-running runs.
    fn pinned_runs(&self, now_ms: i64) -> Result<HashSet<RunId>> {
        let mut pinned: HashSet<RunId> = HashSet::new();
        let conn = self.lock()?;
        {
            let mut stmt =
                conn.prepare("SELECT DISTINCT run_id FROM leases WHERE expires_at > ?1")?;
            let rows = stmt.query_map(params![now_ms], |r| r.get::<_, String>(0))?;
            for row in rows {
                pinned.insert(RunId::new(row?));
            }
        }
        let mut stmt = conn.prepare(
            "SELECT id, scope_key, status, verdict, verified FROM runs \
             ORDER BY started_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?;
        let mut baseline_done: HashSet<String> = HashSet::new();
        let mut failing_done: HashSet<String> = HashSet::new();
        for row in rows {
            let (id, scope_key, status, verdict, verified) = row?;
            if status == "running" {
                pinned.insert(RunId::new(id));
                continue;
            }
            if status != "done" {
                continue;
            }
            if verified != 0 && baseline_done.insert(scope_key.clone()) {
                pinned.insert(RunId::new(id));
                continue;
            }
            if matches!(verdict.as_deref(), Some("failed" | "passed_with_flaky"))
                && failing_done.insert(scope_key)
            {
                pinned.insert(RunId::new(id));
            }
        }
        Ok(pinned)
    }

    /// Rename `runs/<id>` to `.trash/<id>`, mark the row pruned,
    /// then delete the trash copy (resumable at each step).
    fn prune_run(&self, id: &RunId) -> Result<()> {
        let run_dir = self.dir().join("runs").join(id.as_str());
        let trash = self.dir().join(".trash").join(id.as_str());
        if run_dir.is_dir() {
            if trash.exists() {
                std::fs::remove_dir_all(&trash)?;
            }
            std::fs::rename(&run_dir, &trash)?;
        }
        {
            let conn = self.lock()?;
            conn.execute(
                "UPDATE runs SET raw_pruned = 1 WHERE id = ?1",
                params![id.as_str()],
            )?;
        }
        if trash.is_dir() {
            std::fs::remove_dir_all(&trash)?;
        }
        Ok(())
    }

    /// Delete result rows of all but the newest `keep_runs` runs.
    fn fold_results(&self, keep_runs: usize) -> Result<usize> {
        let conn = self.lock()?;
        let total: i64 = conn.query_row("SELECT COUNT(*) FROM runs", [], |r| r.get(0))?;
        let keep_i64 = i64::try_from(keep_runs).unwrap_or(i64::MAX);
        if keep_i64 >= total {
            return Ok(0);
        }
        let deleted = if keep_runs == 0 {
            conn.execute("DELETE FROM results", [])?
        } else {
            conn.execute(
                "DELETE FROM results WHERE run_id NOT IN \
                 (SELECT id FROM runs ORDER BY started_at DESC, id DESC LIMIT ?1)",
                params![keep_i64],
            )?
        };
        Ok(deleted)
    }
}

/// Take the exclusive `gc.lock` file lock (held for one GC pass).
fn acquire_gc_lock(dir: &Path) -> Result<std::fs::File> {
    let path = dir.join("gc.lock");
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    file.lock()?;
    Ok(file)
}

/// Refresh `test_stats` for every test recorded in `run_id` at
/// completion time. The run has just flipped to `done` inside the
/// caller's transaction, so the done-only present recompute now
/// includes it; the base is snapshotted against present rows
/// excluding this run (what the record-time refresh stored).
///
/// Bulk-loads existing `test_stats` and all `done` result rows for the
/// affected tests in two queries instead of O(T) per-test queries.
pub(crate) fn refresh_test_stats_at_completion(conn: &Connection, run_id: &str) -> Result<()> {
    type StoredStats = (
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<f64>,
        Option<f64>,
    );
    let mut stored_map: std::collections::HashMap<i64, StoredStats> =
        std::collections::HashMap::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT ts.test_id, ts.runs, ts.fails, ts.flips, ts.ewma_duration_ms, ts.flaky_score \
             FROM test_stats ts \
             WHERE ts.test_id IN (SELECT DISTINCT test_id FROM results WHERE run_id = ?1)",
        )?;
        let rows = stmt.query_map(params![run_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                (
                    r.get::<_, Option<i64>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, Option<f64>>(4)?,
                    r.get::<_, Option<f64>>(5)?,
                ),
            ))
        })?;
        for row in rows {
            let (tid, val) = row?;
            stored_map.insert(tid, val);
        }
    }

    let sql = format!(
        "SELECT r.test_id, {OBS_COLS} FROM results r JOIN runs ON runs.id = r.run_id \
         WHERE r.test_id IN (SELECT DISTINCT test_id FROM results WHERE run_id = ?1) \
           AND runs.status = 'done' \
         ORDER BY r.test_id ASC, runs.started_at ASC, runs.id ASC, r.attempt ASC"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut upsert = conn.prepare_cached(
        "INSERT INTO test_stats(test_id, runs, fails, flips, last_outcome, last_run_id, \
         ewma_duration_ms, flaky_score) VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
         ON CONFLICT(test_id) DO UPDATE SET runs = excluded.runs, fails = excluded.fails, \
         flips = excluded.flips, last_outcome = excluded.last_outcome, \
         last_run_id = excluded.last_run_id, ewma_duration_ms = excluded.ewma_duration_ms, \
         flaky_score = excluded.flaky_score",
    )?;

    let flush_test = |upsert: &mut rusqlite::CachedStatement<'_>,
                      test_id: i64,
                      runs_rows: i64,
                      fails_rows: i64,
                      runs_rows_ex: i64,
                      fails_rows_ex: i64,
                      last_outcome: Option<String>,
                      last_run_id: Option<String>,
                      obs_all: &[Obs],
                      obs_ex: &[Obs]|
     -> Result<()> {
        let stats_all = flaky_stats(obs_all);
        let mut ewma: Option<f64> = None;
        let mut durations: Vec<f64> = obs_all
            .iter()
            .filter(|o| outcome_eligible(o.outcome))
            .filter_map(|o| o.duration_ms.map(|d| d as f64))
            .collect();
        if durations.len() > FLAKY_WINDOW {
            durations.drain(..durations.len() - FLAKY_WINDOW);
        }
        for d in durations {
            ewma = Some(match ewma {
                None => d,
                Some(s) => s + FLAKY_ALPHA * (d - s),
            });
        }
        let stored = stored_map.get(&test_id).copied();
        let base = if let Some((s_runs, s_fails, s_flips, _, _)) = stored {
            let ex_flips = flaky_stats(obs_ex).flips_total;
            (
                (s_runs.unwrap_or(0) - runs_rows_ex).max(0),
                (s_fails.unwrap_or(0) - fails_rows_ex).max(0),
                (s_flips.unwrap_or(0) - ex_flips).max(0),
            )
        } else {
            (0, 0, 0)
        };
        let (stored_ewma, stored_score) =
            stored.map(|(_, _, _, e, s)| (e, s)).unwrap_or((None, None));
        let final_ewma = ewma.or(stored_ewma);
        let final_score = if stats_all.eligible > 0 {
            Some(stats_all.flaky_score)
        } else {
            stored_score
        };
        upsert.execute(params![
            test_id,
            base.0 + runs_rows,
            base.1 + fails_rows,
            base.2 + stats_all.flips_total,
            last_outcome,
            last_run_id,
            final_ewma,
            final_score,
        ])?;
        Ok(())
    };

    let mut cur_tid: Option<i64> = None;
    let mut runs_rows: i64 = 0;
    let mut fails_rows: i64 = 0;
    let mut runs_rows_ex: i64 = 0;
    let mut fails_rows_ex: i64 = 0;
    let mut last_outcome: Option<String> = None;
    let mut last_run_id: Option<String> = None;
    let mut obs_all: Vec<Obs> = Vec::new();
    let mut obs_ex: Vec<Obs> = Vec::new();

    let rows = stmt.query_map(params![run_id], |row| {
        let tid: i64 = row.get(0)?;
        let r_id: String = row.get(1)?;
        let started_at: i64 = row.get(2)?;
        let outcome_s: String = row.get(3)?;
        let outcome: Outcome = serde_json::from_str(&format!("{outcome_s:?}")).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e))
        })?;
        let obs = Obs {
            run_id: RunId::new(r_id.clone()),
            started_at,
            outcome,
            duration_ms: row.get(4)?,
            tree_hash: row.get(5)?,
            env_fp: row.get(6)?,
            kind: row.get(7)?,
            parent_run_id: row.get::<_, Option<String>>(8)?.map(RunId::new),
            verified: row.get::<_, i64>(9)? != 0,
            git_head: row.get(10)?,
        };
        Ok((tid, outcome_s, r_id, obs))
    })?;

    for row in rows {
        let (tid, outcome_s, r_id, obs) = row?;
        if cur_tid != Some(tid) {
            if let Some(prev_tid) = cur_tid {
                flush_test(
                    &mut upsert,
                    prev_tid,
                    runs_rows,
                    fails_rows,
                    runs_rows_ex,
                    fails_rows_ex,
                    last_outcome.take(),
                    last_run_id.take(),
                    &obs_all,
                    &obs_ex,
                )?;
            }
            cur_tid = Some(tid);
            runs_rows = 0;
            fails_rows = 0;
            runs_rows_ex = 0;
            fails_rows_ex = 0;
            obs_all.clear();
            obs_ex.clear();
        }
        let is_fail = matches!(obs.outcome, Outcome::Failed | Outcome::Errored);
        runs_rows += 1;
        if is_fail {
            fails_rows += 1;
        }
        last_outcome = Some(outcome_s);
        last_run_id = Some(r_id.clone());

        let is_excluded = r_id == run_id;
        if !is_excluded {
            runs_rows_ex += 1;
            if is_fail {
                fails_rows_ex += 1;
            }
            match obs_ex.last_mut() {
                Some(last) if last.run_id == obs.run_id => *last = obs.clone(),
                _ => obs_ex.push(obs.clone()),
            }
        }
        match obs_all.last_mut() {
            Some(last) if last.run_id == obs.run_id => *last = obs,
            _ => obs_all.push(obs),
        }
    }
    if let Some(prev_tid) = cur_tid {
        flush_test(
            &mut upsert,
            prev_tid,
            runs_rows,
            fails_rows,
            runs_rows_ex,
            fails_rows_ex,
            last_outcome,
            last_run_id,
            &obs_all,
            &obs_ex,
        )?;
    }
    Ok(())
}

/// Refresh `test_stats` for the given tests after `record_results`
/// inserted their newest rows: folded base (pre-insert counters
/// minus pre-insert present recompute) + post-insert present.
pub(crate) fn refresh_test_stats(
    conn: &Connection,
    test_ids: &[i64],
    bases: &std::collections::HashMap<i64, (i64, i64, i64)>,
) -> Result<()> {
    for test_id in test_ids {
        let base = bases.get(test_id).copied().unwrap_or((0, 0, 0));
        let present = present_stats(conn, *test_id)?;
        write_test_stats(conn, *test_id, base, &present)?;
    }
    Ok(())
}
